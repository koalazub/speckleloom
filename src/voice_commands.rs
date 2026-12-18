mod intent;
mod listener;
mod mcp_client;

pub(crate) use intent::VoiceIntent;
pub(crate) use listener::{
    VoiceListenerContext, VoiceListenerStatus, VoiceWake, VoiceWindowGate, hex_binary,
    kill_child_in_slot, listen_loop, new_voice_window_gate, set_voice_window_active,
    wake_voice_listener,
};

use intent::bounded_display_transcript;
use mcp_client::McpStdioClient;
use std::{
    env,
    ffi::OsString,
    io::Write,
    path::PathBuf,
    sync::{Mutex, atomic::AtomicBool},
};

pub(crate) const VOICE_COMMANDS_FLAG: &str = "--voice-commands";

pub(crate) fn invocation_requests_voice_commands(args: &[OsString]) -> bool {
    args.iter()
        .any(|arg| arg.to_str() == Some(VOICE_COMMANDS_FLAG))
}

pub(crate) fn run() -> i32 {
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
    println!(
        "Turn off Voice commands in the Recording pane first. Dictation cannot be shared by two listeners."
    );
    println!("Ctrl+C to stop.");
    println!(
        "Commands: start recording, stop recording, pause preview, resume preview, start rerun, stop rerun."
    );
    flush_stdout();
    let stop = AtomicBool::new(false);
    let status = Mutex::new(VoiceListenerStatus::Stopped);
    let child_pid = Mutex::new(None);
    let mut mcp_client: Option<McpStdioClient> = None;
    let window_gate = new_voice_window_gate(true);
    let result = listen_loop(
        VoiceListenerContext {
            hex_bin: &hex_binary,
            stop: &stop,
            status: &status,
            window_gate: &window_gate,
            child_pid: &child_pid,
            wake: None,
        },
        |intent| {
            if mcp_client.is_none() {
                match McpStdioClient::connect(&server_binary) {
                    Ok(client) => mcp_client = Some(client),
                    Err(error) => {
                        let message = error.to_string();
                        eprintln!("Command {intent:?} failed: {message}");
                        return Err(message);
                    }
                }
            }
            let Some(client) = mcp_client.as_mut() else {
                let message = "MCP client unavailable".to_string();
                eprintln!("Command {intent:?} failed: {message}");
                return Err(message);
            };
            match client.call_tool(intent.tool_name()) {
                Ok(summary) => {
                    println!("Executed {intent:?} -> {}", summary.trim());
                    flush_stdout();
                    Ok(summary)
                }
                Err(error) => {
                    let message = error.to_string();
                    eprintln!("Command {intent:?} failed: {message}");
                    mcp_client = None;
                    Err(message)
                }
            }
        },
        |transcript| {
            println!(
                "Heard: {} (no command matched)",
                bounded_display_transcript(transcript.trim())
            );
            flush_stdout();
        },
    );
    if result != 0 {
        match status.lock() {
            Ok(status) => match &*status {
                VoiceListenerStatus::HexUnavailable => {
                    eprintln!(
                        "Hex is not running. Start Hex (hex start), then re-run --voice-commands."
                    );
                }
                VoiceListenerStatus::Failed(message) => {
                    eprintln!("{message}");
                }
                VoiceListenerStatus::Listening
                | VoiceListenerStatus::Stopped
                | VoiceListenerStatus::Paused => {}
            },
            Err(poisoned) => {
                eprintln!("voice listener status lock was poisoned: {poisoned}");
            }
        }
    }
    result
}

fn flush_stdout() {
    if let Err(error) = std::io::stdout().flush() {
        eprintln!("failed to flush voice command output: {error}");
    }
}

#[derive(Debug)]
struct VoiceCommandError {
    source: std::io::Error,
}

impl std::fmt::Display for VoiceCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "failed to resolve current executable: {}",
            self.source
        )
    }
}

impl std::error::Error for VoiceCommandError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn mcp_server_binary() -> Result<PathBuf, VoiceCommandError> {
    if let Some(value) = env::var_os("PROPHESEE_MCP_SERVER_BIN").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(value));
    }
    env::current_exe().map_err(|source| VoiceCommandError { source })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocation_flag_detection() {
        let args = vec![
            OsString::from("prophesee-capture"),
            OsString::from(VOICE_COMMANDS_FLAG),
        ];
        assert!(invocation_requests_voice_commands(&args));
        assert!(!invocation_requests_voice_commands(&[OsString::from(
            "prophesee-capture"
        )]));
        assert!(!invocation_requests_voice_commands(&[OsString::from(
            "--voice-command"
        )]));
    }

    #[test]
    fn voice_commands_setting_defaults_on_and_round_trips_through_persistence() {
        use crate::settings::{Settings, SettingsChanges};
        assert!(Settings::default().voice_commands());
        let path = std::env::temp_dir().join(format!(
            "prophesee-voice-settings-{}.conf",
            std::process::id()
        ));
        let stored = Settings::default()
            .changed(SettingsChanges {
                voice_commands: Some(false),
                ..Default::default()
            })
            .expect("voice command test operation");
        assert!(!stored.voice_commands());
        stored.save_to(&path).expect("voice command test operation");
        let loaded = Settings::load_from(&path).expect("persisted voice setting");
        assert!(!loaded.voice_commands());
        if let Err(error) = std::fs::remove_file(path) {
            eprintln!("could not remove voice settings fixture: {error}");
        }
    }
}
