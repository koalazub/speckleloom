use crate::mcp_server::MCP_SERVER_FLAG;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

pub const VOICE_COMMANDS_FLAG: &str = "--voice-commands";
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
const MAX_LINE_BYTES: u64 = 1_048_576;
const MAX_TRANSCRIPT_BYTES: usize = 1_048_576;
const HEX_NOT_RUNNING_EXIT_CODE: i32 = 3;
const HEX_NO_SPEECH_EXIT_CODE: i32 = 4;
const DISPLAY_TRANSCRIPT_MAX_CHARS: usize = 200;

pub fn invocation_requests_voice_commands(args: &[OsString]) -> bool {
    args.iter()
        .any(|arg| arg.to_str() == Some(VOICE_COMMANDS_FLAG))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceIntent {
    StartRecording,
    StopRecording,
    PausePreview,
    ResumePreview,
    StartRerunStream,
    StopRerunStream,
}

impl VoiceIntent {
    pub fn tool_name(self) -> &'static str {
        match self {
            Self::StartRecording => "start_recording",
            Self::StopRecording => "stop_recording",
            Self::PausePreview => "pause_preview",
            Self::ResumePreview => "resume_preview",
            Self::StartRerunStream => "start_rerun_stream",
            Self::StopRerunStream => "stop_rerun_stream",
        }
    }

    pub fn from_transcript(transcript: &str) -> Option<Self> {
        match normalize_transcript(transcript).as_str() {
            "start recording" | "begin recording" | "start the recording" => {
                Some(Self::StartRecording)
            }
            "stop recording" | "end recording" | "stop the recording" => Some(Self::StopRecording),
            "pause preview" | "pause the preview" => Some(Self::PausePreview),
            "resume preview" | "resume the preview" => Some(Self::ResumePreview),
            "start rerun" | "start rerun stream" => Some(Self::StartRerunStream),
            "stop rerun" | "stop rerun stream" => Some(Self::StopRerunStream),
            _ => None,
        }
    }
}

pub fn run() -> i32 {
    let hex_binary = hex_binary();
    let server_binary = match mcp_server_binary() {
        Ok(server_binary) => server_binary,
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    println!(
        "Listening for voice commands. Speak a command phrase, then finish with your Hex shortcut."
    );
    println!(
        "While listening, dictation is consumed by commands: unmatched speech is ignored, not pasted."
    );
    println!("Ctrl+C to stop.");
    println!(
        "Commands: start recording, stop recording, pause preview, resume preview, start rerun, stop rerun."
    );
    flush_stdout();
    let mut mcp_client: Option<McpStdioClient> = None;
    loop {
        let mut hex_child = match Command::new(&hex_binary)
            .args(["dictation", "start", "--print"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                eprintln!("failed to start hex dictation: {error}");
                return 1;
            }
        };
        let Some(mut hex_stdout) = hex_child.stdout.take() else {
            eprintln!("hex dictation stdout was not piped");
            let _ = hex_child.kill();
            let _ = hex_child.wait();
            return 1;
        };
        let transcript_bytes = match read_bounded_transcript(&mut hex_stdout) {
            Ok(bytes) => bytes,
            Err(message) => {
                eprintln!("{message}");
                let _ = hex_child.kill();
                let _ = hex_child.wait();
                return 1;
            }
        };
        let status = match hex_child.wait() {
            Ok(status) => status,
            Err(error) => {
                eprintln!("failed to wait for hex dictation: {error}");
                return 1;
            }
        };
        match status.code() {
            Some(0) => {}
            Some(HEX_NO_SPEECH_EXIT_CODE) => continue,
            Some(HEX_NOT_RUNNING_EXIT_CODE) => {
                eprintln!(
                    "Hex is not running. Start Hex (hex start), then re-run --voice-commands."
                );
                return 1;
            }
            Some(code) => {
                eprintln!("hex dictation exited with code {code}");
                return 1;
            }
            None => {
                eprintln!("hex dictation terminated by signal");
                return 1;
            }
        }
        let transcript = String::from_utf8_lossy(&transcript_bytes).into_owned();
        let Some(intent) = VoiceIntent::from_transcript(&transcript) else {
            println!(
                "Heard: {} (no command matched)",
                bounded_display_transcript(transcript.trim())
            );
            flush_stdout();
            continue;
        };
        if mcp_client.is_none() {
            match McpStdioClient::connect(&server_binary) {
                Ok(client) => mcp_client = Some(client),
                Err(message) => {
                    eprintln!("Command {intent:?} failed: {message}");
                    continue;
                }
            }
        }
        let outcome = mcp_client
            .as_mut()
            .expect("MCP client connected")
            .call_tool(intent.tool_name());
        match outcome {
            Ok(summary) => {
                println!("Executed {intent:?} -> {}", summary.trim());
                flush_stdout();
            }
            Err(message) => {
                eprintln!("Command {intent:?} failed: {message}");
                mcp_client = None;
            }
        }
    }
}

fn flush_stdout() {
    let _ = std::io::stdout().flush();
}

fn hex_binary() -> PathBuf {
    env::var_os("PROPHESEE_VOICE_HEX")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("hex"))
}

fn mcp_server_binary() -> Result<PathBuf, String> {
    if let Some(value) = env::var_os("PROPHESEE_MCP_SERVER_BIN").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(value));
    }
    env::current_exe().map_err(|error| format!("failed to resolve current executable: {error}"))
}

fn normalize_transcript(transcript: &str) -> String {
    let mut normalized = String::with_capacity(transcript.len());
    let mut pending_space = false;
    for character in transcript.chars() {
        if character.is_whitespace() {
            if !normalized.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            normalized.push(' ');
            pending_space = false;
        }
        normalized.extend(character.to_lowercase());
    }
    if let Some(rest) = normalized.strip_prefix("capture, ") {
        normalized = rest.to_string();
    } else if let Some(rest) = normalized.strip_prefix("capture ") {
        normalized = rest.to_string();
    }
    loop {
        let trimmed_len = normalized.trim_end().len();
        normalized.truncate(trimmed_len);
        if matches!(normalized.chars().last(), Some('.' | '!' | '?')) {
            normalized.pop();
            continue;
        }
        break;
    }
    normalized
}

fn bounded_display_transcript(transcript: &str) -> String {
    transcript
        .chars()
        .take(DISPLAY_TRANSCRIPT_MAX_CHARS)
        .collect()
}

fn read_bounded_transcript(stdout: &mut ChildStdout) -> Result<Vec<u8>, String> {
    let mut transcript = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let read = stdout
            .read(&mut chunk)
            .map_err(|error| format!("failed to read hex dictation output: {error}"))?;
        if read == 0 {
            break;
        }
        let bytes = &chunk[..read];
        if transcript.len() < MAX_TRANSCRIPT_BYTES {
            let retained = bytes.len().min(MAX_TRANSCRIPT_BYTES - transcript.len());
            transcript.extend_from_slice(&bytes[..retained]);
        }
    }
    Ok(transcript)
}

struct McpStdioClient {
    child: Child,
    writer: BufWriter<ChildStdin>,
    reader: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpStdioClient {
    fn connect(server_bin: &Path) -> Result<Self, String> {
        let mut child = Command::new(server_bin)
            .arg(MCP_SERVER_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| {
                format!(
                    "failed to start MCP server {}: {error}",
                    server_bin.display()
                )
            })?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "failed to pipe MCP server {} stdio",
                server_bin.display()
            ));
        };
        let mut client = Self {
            child,
            writer: BufWriter::new(stdin),
            reader: BufReader::new(stdout),
            next_id: 1,
        };
        client.initialize()?;
        Ok(client)
    }

    fn initialize(&mut self) -> Result<(), String> {
        let id = self.allocate_id()?;
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": "prophesee-voice-commands",
                    "version": "0.1.0"
                }
            }
        });
        self.write_message(&request)?;
        let line = self.read_bounded_line()?;
        let response: McpInitializeResponse = serde_json::from_str(&line)
            .map_err(|error| format!("failed to parse MCP initialize response: {error}"))?;
        if response.id.is_some_and(|response_id| response_id != id) {
            return Err(format!(
                "MCP initialize response id mismatch: expected {id}"
            ));
        }
        if let Some(error) = response.error {
            return Err(error.message());
        }
        let result = response
            .result
            .ok_or_else(|| "MCP initialize response missing result".to_string())?;
        if result.protocol_version.trim().is_empty() {
            return Err("MCP initialize response missing protocol version".to_string());
        }
        let notification = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        self.write_message(&notification)
    }

    fn call_tool(&mut self, name: &str) -> Result<String, String> {
        let id = self.allocate_id()?;
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": {}
            }
        });
        self.write_message(&request)?;
        let line = self.read_bounded_line()?;
        let response: McpResponse = serde_json::from_str(&line)
            .map_err(|error| format!("failed to parse MCP tools/call response: {error}"))?;
        if response.id.is_some_and(|response_id| response_id != id) {
            return Err(format!(
                "MCP tools/call response id mismatch: expected {id}"
            ));
        }
        if let Some(error) = response.error {
            return Err(error.message());
        }
        let result = response
            .result
            .ok_or_else(|| "MCP tools/call response missing result".to_string())?;
        let joined = result.joined_texts();
        if result.is_error {
            if joined.is_empty() {
                Err("MCP tool returned an unspecified error".to_string())
            } else {
                Err(joined)
            }
        } else if joined.is_empty() {
            Ok("ok".to_string())
        } else {
            Ok(joined)
        }
    }

    fn allocate_id(&mut self) -> Result<u64, String> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| "MCP request id overflow".to_string())?;
        Ok(id)
    }

    fn write_message(&mut self, message: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(message)
            .map_err(|error| format!("failed to encode MCP message: {error}"))?;
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .map_err(|error| format!("failed to write to MCP server: {error}"))?;
        self.writer
            .flush()
            .map_err(|error| format!("failed to flush MCP server input: {error}"))
    }

    fn read_bounded_line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        let mut limited = self.reader.by_ref().take(MAX_LINE_BYTES);
        let read = limited
            .read_line(&mut line)
            .map_err(|error| format!("failed to read MCP server response: {error}"))?;
        if read == 0 {
            return Err(
                "MCP server closed the connection while a response was expected".to_string(),
            );
        }
        if (line.len() as u64) >= MAX_LINE_BYTES && !line.ends_with('\n') {
            return Err(format!(
                "MCP server response line exceeds the {MAX_LINE_BYTES} byte bound"
            ));
        }
        Ok(line)
    }
}

impl Drop for McpStdioClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Deserialize)]
struct McpResponse {
    id: Option<u64>,
    result: Option<McpCallResult>,
    error: Option<McpError>,
}

#[derive(Deserialize)]
struct McpCallResult {
    #[serde(default, rename = "isError")]
    is_error: bool,
    #[serde(default)]
    content: Vec<McpContent>,
}

impl McpCallResult {
    fn joined_texts(&self) -> String {
        self.content
            .iter()
            .filter(|content| content.content_type == "text")
            .filter_map(|content| content.text.clone())
            .collect::<Vec<String>>()
            .join("\n")
    }
}

#[derive(Deserialize)]
struct McpContent {
    #[serde(rename = "type")]
    content_type: String,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize)]
struct McpError {
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    data: Option<Value>,
}

impl McpError {
    fn message(&self) -> String {
        let message = self.message.as_ref().filter(|message| !message.is_empty());
        if let Some(message) = message {
            return message.clone();
        }
        if let Some(data) = &self.data {
            return format!("MCP server returned an error: {data}");
        }
        if let Some(code) = self.code {
            return format!("MCP server returned JSON-RPC error {code}");
        }
        "MCP server returned a JSON-RPC error".to_string()
    }
}

#[derive(Deserialize)]
struct McpInitializeResponse {
    id: Option<u64>,
    result: Option<McpInitializeResult>,
    error: Option<McpError>,
}

#[derive(Deserialize)]
struct McpInitializeResult {
    #[serde(rename = "protocolVersion")]
    protocol_version: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocation_flag_detection() {
        let args = vec![
            OsString::from("prophesee-gpui"),
            OsString::from(VOICE_COMMANDS_FLAG),
        ];
        assert!(invocation_requests_voice_commands(&args));
        assert!(!invocation_requests_voice_commands(&[OsString::from(
            "prophesee-gpui"
        )]));
        assert!(!invocation_requests_voice_commands(&[OsString::from(
            "--voice-command"
        )]));
    }

    #[test]
    fn tool_name_mapping_for_every_variant() {
        let expected = [
            (VoiceIntent::StartRecording, "start_recording"),
            (VoiceIntent::StopRecording, "stop_recording"),
            (VoiceIntent::PausePreview, "pause_preview"),
            (VoiceIntent::ResumePreview, "resume_preview"),
            (VoiceIntent::StartRerunStream, "start_rerun_stream"),
            (VoiceIntent::StopRerunStream, "stop_rerun_stream"),
        ];
        for (intent, tool_name) in expected {
            assert_eq!(intent.tool_name(), tool_name, "{intent:?}");
        }
    }

    #[test]
    fn matcher_matches_every_phrase_in_the_table() {
        let expected = [
            (VoiceIntent::StartRecording, "start recording"),
            (VoiceIntent::StartRecording, "begin recording"),
            (VoiceIntent::StartRecording, "start the recording"),
            (VoiceIntent::StopRecording, "stop recording"),
            (VoiceIntent::StopRecording, "end recording"),
            (VoiceIntent::StopRecording, "stop the recording"),
            (VoiceIntent::PausePreview, "pause preview"),
            (VoiceIntent::PausePreview, "pause the preview"),
            (VoiceIntent::ResumePreview, "resume preview"),
            (VoiceIntent::ResumePreview, "resume the preview"),
            (VoiceIntent::StartRerunStream, "start rerun"),
            (VoiceIntent::StartRerunStream, "start rerun stream"),
            (VoiceIntent::StopRerunStream, "stop rerun"),
            (VoiceIntent::StopRerunStream, "stop rerun stream"),
        ];
        for (intent, phrase) in expected {
            assert_eq!(
                VoiceIntent::from_transcript(phrase),
                Some(intent),
                "{phrase}"
            );
        }
    }

    #[test]
    fn matcher_handles_case_punctuation_and_whitespace_variants() {
        assert_eq!(
            VoiceIntent::from_transcript("  START   RECORDING!  "),
            Some(VoiceIntent::StartRecording)
        );
        assert_eq!(
            VoiceIntent::from_transcript("Stop\trecording."),
            Some(VoiceIntent::StopRecording)
        );
        assert_eq!(
            VoiceIntent::from_transcript("PAUSE   PREVIEW?"),
            Some(VoiceIntent::PausePreview)
        );
        assert_eq!(
            VoiceIntent::from_transcript("resume\nthe preview"),
            Some(VoiceIntent::ResumePreview)
        );
        assert_eq!(
            VoiceIntent::from_transcript("Start Rerun Stream!!"),
            Some(VoiceIntent::StartRerunStream)
        );
        assert_eq!(
            VoiceIntent::from_transcript("STOP RERUN."),
            Some(VoiceIntent::StopRerunStream)
        );
    }

    #[test]
    fn matcher_handles_one_wake_prefix() {
        assert_eq!(
            VoiceIntent::from_transcript("capture start recording"),
            Some(VoiceIntent::StartRecording)
        );
        assert_eq!(
            VoiceIntent::from_transcript("Capture, stop recording"),
            Some(VoiceIntent::StopRecording)
        );
        assert_eq!(
            VoiceIntent::from_transcript("capture,  pause preview??"),
            Some(VoiceIntent::PausePreview)
        );
        assert_eq!(
            VoiceIntent::from_transcript("CAPTURE RESUME THE PREVIEW."),
            Some(VoiceIntent::ResumePreview)
        );
        assert_eq!(
            VoiceIntent::from_transcript("capture capture start recording"),
            None
        );
    }

    #[test]
    fn matcher_rejects_non_matches() {
        assert_eq!(VoiceIntent::from_transcript(""), None);
        assert_eq!(VoiceIntent::from_transcript("   "), None);
        assert_eq!(VoiceIntent::from_transcript("..."), None);
        assert_eq!(
            VoiceIntent::from_transcript("please start recording when the sensor is ready"),
            None
        );
        assert_eq!(VoiceIntent::from_transcript("start recording now"), None);
        assert_eq!(VoiceIntent::from_transcript("restart recording"), None);
        assert_eq!(VoiceIntent::from_transcript("start"), None);
        assert_eq!(VoiceIntent::from_transcript("recording"), None);
        assert_eq!(VoiceIntent::from_transcript("begin playback"), None);
    }

    #[test]
    fn normalize_handles_wake_prefix_and_trailing_punctuation() {
        assert_eq!(
            normalize_transcript("  Capture,   START\tTHE  Recording!! "),
            "start the recording"
        );
        assert_eq!(normalize_transcript(""), "");
        assert_eq!(normalize_transcript("   "), "");
        assert_eq!(normalize_transcript("Pause preview..."), "pause preview");
        assert_eq!(
            normalize_transcript("capture capture start recording"),
            "capture start recording"
        );
        assert_eq!(
            normalize_transcript("capture,stop recording"),
            "capture,stop recording"
        );
        assert_eq!(normalize_transcript("stop recording !"), "stop recording");
        assert_eq!(
            normalize_transcript("start recording !?."),
            "start recording"
        );
    }

    #[test]
    fn bounded_display_truncates_to_two_hundred_chars() {
        let long = "a".repeat(250);
        let displayed = bounded_display_transcript(&long);
        assert_eq!(displayed.chars().count(), 200);
        assert_eq!(displayed, "a".repeat(200));
        assert_eq!(
            bounded_display_transcript("start recording"),
            "start recording"
        );
    }
}
