use crate::mcp_server::MCP_SERVER_FLAG;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fmt,
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
pub(super) const MAX_LINE_BYTES: u64 = 1_048_576;

#[derive(Debug)]
pub(super) enum McpClientError {
    Spawn {
        executable: PathBuf,
        source: std::io::Error,
    },
    StdioUnavailable {
        executable: PathBuf,
    },
    StdioCleanup {
        executable: PathBuf,
        source: McpCleanupError,
    },
    Parse {
        method: &'static str,
        source: serde_json::Error,
    },
    MissingId {
        method: &'static str,
    },
    BothResultAndError {
        method: &'static str,
    },
    MissingResult {
        method: &'static str,
    },
    IdMismatch {
        method: &'static str,
        expected: u64,
    },
    Rpc(McpError),
    MissingProtocolVersion,
    Encode {
        source: serde_json::Error,
    },
    Write {
        source: std::io::Error,
    },
    Flush {
        source: std::io::Error,
    },
    Read {
        source: std::io::Error,
    },
    Closed,
    LineTooLong(u64),
    RequestIdExhausted,
    ToolUnspecifiedError,
    ToolReported(String),
}

#[derive(Debug)]
pub(super) struct McpCleanupError {
    failures: Vec<(&'static str, std::io::Error)>,
}

impl McpCleanupError {
    fn new() -> Self {
        Self {
            failures: Vec::new(),
        }
    }

    fn push(&mut self, operation: &'static str, source: std::io::Error) {
        self.failures.push((operation, source));
    }

    fn is_empty(&self) -> bool {
        self.failures.is_empty()
    }
}

impl fmt::Display for McpCleanupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, (operation, source)) in self.failures.iter().enumerate() {
            if index > 0 {
                formatter.write_str("; ")?;
            }
            write!(formatter, "{operation}: {source}")?;
        }
        Ok(())
    }
}

impl std::error::Error for McpCleanupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.failures
            .first()
            .map(|(_, source)| source as &(dyn std::error::Error + 'static))
    }
}

impl fmt::Display for McpClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { executable, source } => write!(
                formatter,
                "failed to start MCP server {}: {source}",
                executable.display()
            ),
            Self::StdioUnavailable { executable } => write!(
                formatter,
                "failed to pipe MCP server {} stdio",
                executable.display()
            ),
            Self::StdioCleanup { executable, source } => write!(
                formatter,
                "failed to stop unusable MCP server {}: {source}",
                executable.display()
            ),
            Self::Parse { method, source } => {
                write!(formatter, "failed to parse MCP {method} response: {source}")
            }
            Self::MissingId { method } => write!(formatter, "MCP {method} response missing id"),
            Self::BothResultAndError { method } => {
                write!(
                    formatter,
                    "MCP {method} response contains both result and error"
                )
            }
            Self::MissingResult { method } => {
                write!(formatter, "MCP {method} response missing result")
            }
            Self::IdMismatch { method, expected } => {
                write!(
                    formatter,
                    "MCP {method} response id mismatch: expected {expected}"
                )
            }
            Self::Rpc(error) => formatter.write_str(&error.message()),
            Self::MissingProtocolVersion => {
                formatter.write_str("MCP initialize response missing protocol version")
            }
            Self::Encode { source } => {
                write!(formatter, "failed to encode MCP message: {source}")
            }
            Self::Write { source } => {
                write!(formatter, "failed to write to MCP server: {source}")
            }
            Self::Flush { source } => {
                write!(formatter, "failed to flush MCP server input: {source}")
            }
            Self::Read { source } => {
                write!(formatter, "failed to read MCP server response: {source}")
            }
            Self::Closed => formatter
                .write_str("MCP server closed the connection while a response was expected"),
            Self::LineTooLong(bound) => {
                write!(
                    formatter,
                    "MCP server response line exceeds the {bound} byte bound"
                )
            }
            Self::RequestIdExhausted => formatter.write_str("MCP request id overflow"),
            Self::ToolUnspecifiedError => {
                formatter.write_str("MCP tool returned an unspecified error")
            }
            Self::ToolReported(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for McpClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. }
            | Self::Write { source }
            | Self::Flush { source }
            | Self::Read { source } => Some(source),
            Self::Parse { source, .. } | Self::Encode { source } => Some(source),
            Self::StdioCleanup { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct RpcReply<T> {
    pub(super) id: u64,
    pub(super) outcome: Result<T, McpError>,
}

#[derive(Deserialize)]
struct RawRpcReply<T> {
    id: Option<u64>,
    result: Option<T>,
    error: Option<McpError>,
}

fn parse_rpc_reply<T: DeserializeOwned>(
    line: &str,
    method: &'static str,
) -> Result<RpcReply<T>, McpClientError> {
    let raw: RawRpcReply<T> =
        serde_json::from_str(line).map_err(|source| McpClientError::Parse { method, source })?;
    let id = raw.id.ok_or(McpClientError::MissingId { method })?;
    match (raw.result, raw.error) {
        (Some(result), None) => Ok(RpcReply {
            id,
            outcome: Ok(result),
        }),
        (None, Some(error)) => Ok(RpcReply {
            id,
            outcome: Err(error),
        }),
        (Some(_), Some(_)) => Err(McpClientError::BothResultAndError { method }),
        (None, None) => Err(McpClientError::MissingResult { method }),
    }
}

pub(super) fn parse_initialize_reply(
    line: &str,
) -> Result<RpcReply<McpInitializeResult>, McpClientError> {
    parse_rpc_reply(line, "initialize")
}

pub(super) fn parse_tool_reply(line: &str) -> Result<RpcReply<McpCallResult>, McpClientError> {
    parse_rpc_reply(line, "tools/call")
}

fn validate_initialize_result(result: McpInitializeResult) -> Result<(), McpClientError> {
    if result.protocol_version.trim().is_empty() {
        return Err(McpClientError::MissingProtocolVersion);
    }
    Ok(())
}

pub(super) fn interpret_tool_result(result: McpCallResult) -> Result<String, McpClientError> {
    let joined = result.joined_texts();
    if result.is_error {
        if joined.is_empty() {
            Err(McpClientError::ToolUnspecifiedError)
        } else {
            Err(McpClientError::ToolReported(joined))
        }
    } else if joined.is_empty() {
        Ok("ok".to_string())
    } else {
        Ok(joined)
    }
}

fn validate_response_line(line: &str) -> Result<(), McpClientError> {
    if (line.len() as u64) >= MAX_LINE_BYTES && !line.ends_with('\n') {
        return Err(McpClientError::LineTooLong(MAX_LINE_BYTES));
    }
    Ok(())
}

fn initialize_request(id: u64) -> Value {
    json!({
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
    })
}

fn initialized_notification() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    })
}

fn tool_call_request(id: u64, name: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": {}
        }
    })
}

enum McpRequestIds {
    Next(u64),
    Exhausted,
}

impl McpRequestIds {
    fn new() -> Self {
        Self::Next(1)
    }

    fn allocate(&mut self) -> Result<u64, McpClientError> {
        match std::mem::replace(self, Self::Exhausted) {
            Self::Next(id) if id < u64::MAX => {
                *self = Self::Next(id + 1);
                Ok(id)
            }
            Self::Next(_) | Self::Exhausted => Err(McpClientError::RequestIdExhausted),
        }
    }
}

pub(super) struct McpStdioClient {
    child: Child,
    writer: BufWriter<ChildStdin>,
    reader: BufReader<ChildStdout>,
    request_ids: McpRequestIds,
}

fn stop_child(child: &mut Child) -> Result<(), McpCleanupError> {
    let mut errors = McpCleanupError::new();
    match child.try_wait() {
        Ok(Some(_)) => return Ok(()),
        Ok(None) => {}
        Err(error) => errors.push("cannot inspect MCP child", error),
    }
    if let Err(error) = child.kill()
        && error.kind() != std::io::ErrorKind::NotFound
    {
        errors.push("cannot kill MCP child", error);
    }
    if let Err(error) = child.wait() {
        errors.push("cannot reap MCP child", error);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

impl McpStdioClient {
    pub(super) fn connect(server_bin: &Path) -> Result<Self, McpClientError> {
        let mut child = Command::new(server_bin)
            .arg(MCP_SERVER_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|source| McpClientError::Spawn {
                executable: server_bin.to_path_buf(),
                source,
            })?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(match stop_child(&mut child) {
                Ok(()) => McpClientError::StdioUnavailable {
                    executable: server_bin.to_path_buf(),
                },
                Err(source) => McpClientError::StdioCleanup {
                    executable: server_bin.to_path_buf(),
                    source,
                },
            });
        };
        let mut client = Self {
            child,
            writer: BufWriter::new(stdin),
            reader: BufReader::new(stdout),
            request_ids: McpRequestIds::new(),
        };
        client.initialize()?;
        Ok(client)
    }

    fn initialize(&mut self) -> Result<(), McpClientError> {
        let id = self.request_ids.allocate()?;
        self.write_message(&initialize_request(id))?;
        let line = self.read_bounded_line()?;
        let reply = parse_initialize_reply(&line)?;
        if reply.id != id {
            return Err(McpClientError::IdMismatch {
                method: "initialize",
                expected: id,
            });
        }
        match reply.outcome {
            Ok(result) => validate_initialize_result(result)?,
            Err(error) => return Err(McpClientError::Rpc(error)),
        }
        self.write_message(&initialized_notification())
    }

    pub(super) fn call_tool(&mut self, name: &str) -> Result<String, McpClientError> {
        let id = self.request_ids.allocate()?;
        self.write_message(&tool_call_request(id, name))?;
        let line = self.read_bounded_line()?;
        let reply = parse_tool_reply(&line)?;
        if reply.id != id {
            return Err(McpClientError::IdMismatch {
                method: "tools/call",
                expected: id,
            });
        }
        match reply.outcome {
            Ok(result) => interpret_tool_result(result),
            Err(error) => Err(McpClientError::Rpc(error)),
        }
    }

    fn write_message(&mut self, message: &Value) -> Result<(), McpClientError> {
        let mut line =
            serde_json::to_string(message).map_err(|source| McpClientError::Encode { source })?;
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .map_err(|source| McpClientError::Write { source })?;
        self.writer
            .flush()
            .map_err(|source| McpClientError::Flush { source })
    }

    fn read_bounded_line(&mut self) -> Result<String, McpClientError> {
        let mut line = String::new();
        let mut limited = self.reader.by_ref().take(MAX_LINE_BYTES);
        let read = limited
            .read_line(&mut line)
            .map_err(|source| McpClientError::Read { source })?;
        if read == 0 {
            return Err(McpClientError::Closed);
        }
        validate_response_line(&line)?;
        Ok(line)
    }
}

impl Drop for McpStdioClient {
    fn drop(&mut self) {
        if let Err(error) = stop_child(&mut self.child) {
            eprintln!("voice commands: {error}");
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(super) struct McpCallResult {
    #[serde(default, rename = "isError")]
    is_error: bool,
    #[serde(default)]
    content: Vec<McpContent>,
}

impl McpCallResult {
    fn joined_texts(&self) -> String {
        let mut joined = String::new();
        let mut first = true;
        for content in &self.content {
            if content.content_type != "text" {
                continue;
            }
            let Some(text) = content.text.as_deref() else {
                continue;
            };
            if !first {
                joined.push('\n');
            }
            joined.push_str(text);
            first = false;
        }
        joined
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct McpContent {
    #[serde(rename = "type")]
    content_type: String,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(super) struct McpError {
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

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(super) struct McpInitializeResult {
    #[serde(rename = "protocolVersion")]
    protocol_version: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn initialize_reply_parsing_requires_unique_id_and_protocol_version() {
        let reply = parse_initialize_reply(
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#,
        )
        .expect("valid initialize reply");
        assert_eq!(reply.id, 1);
        let result = reply.outcome.expect("result");
        assert_eq!(result.protocol_version, "2025-06-18");
        validate_initialize_result(result).expect("protocol version present");
        assert!(matches!(
            validate_initialize_result(McpInitializeResult {
                protocol_version: "   ".to_string()
            }),
            Err(McpClientError::MissingProtocolVersion)
        ));
        assert!(matches!(
            parse_initialize_reply(r#"{"jsonrpc":"2.0","result":{"protocolVersion":"x"}}"#),
            Err(McpClientError::MissingId {
                method: "initialize"
            })
        ));
        assert!(matches!(
            parse_initialize_reply(
                r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"x"},"error":{"message":"bad"}}"#
            ),
            Err(McpClientError::BothResultAndError {
                method: "initialize"
            })
        ));
        assert!(matches!(
            parse_initialize_reply(r#"{"jsonrpc":"2.0","id":1}"#),
            Err(McpClientError::MissingResult {
                method: "initialize"
            })
        ));
        assert!(matches!(
            parse_initialize_reply(
                r#"{"jsonrpc":"2.0","id":1,"id":2,"result":{"protocolVersion":"x"}}"#
            ),
            Err(McpClientError::Parse {
                method: "initialize",
                ..
            })
        ));
        let error = parse_initialize_reply(
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"bad request"}}"#,
        )
        .expect("rpc error reply")
        .outcome
        .expect_err("rpc error");
        assert_eq!(error.message(), "bad request");
    }

    #[test]
    fn tool_reply_join_borrows_text_and_preserves_error_semantics() {
        let result: McpCallResult = serde_json::from_str(
            r#"{"content":[{"type":"text","text":"first"},{"type":"image"},{"type":"text","text":"second"}]}"#,
        )
        .expect("tool result");
        assert_eq!(result.joined_texts(), "first\nsecond");
        assert_eq!(
            interpret_tool_result(result).expect("MCP client test operation"),
            "first\nsecond"
        );
        let empty_entry: McpCallResult = serde_json::from_str(
            r#"{"content":[{"type":"text","text":""},{"type":"text","text":"second"}]}"#,
        )
        .expect("empty text result");
        assert_eq!(empty_entry.joined_texts(), "\nsecond");
        let empty_result: McpCallResult =
            serde_json::from_str(r#"{"isError":false,"content":[]}"#).expect("empty result");
        assert_eq!(
            interpret_tool_result(empty_result).expect("ok fallback"),
            "ok"
        );
        let error_result: McpCallResult =
            serde_json::from_str(r#"{"isError":true,"content":[]}"#).expect("error result");
        assert!(matches!(
            interpret_tool_result(error_result),
            Err(McpClientError::ToolUnspecifiedError)
        ));
        let reported: McpCallResult = serde_json::from_str(
            r#"{"isError":true,"content":[{"type":"text","text":"command rejected"}]}"#,
        )
        .expect("reported error");
        assert!(matches!(
            interpret_tool_result(reported),
            Err(McpClientError::ToolReported(message)) if message == "command rejected"
        ));
        let reply = parse_tool_reply(
            r#"{"jsonrpc":"2.0","id":7,"result":{"isError":false,"content":[{"type":"text","text":"queued"}]}}"#,
        )
        .expect("tool reply");
        assert_eq!(reply.id, 7);
        assert_eq!(
            interpret_tool_result(reply.outcome.expect("MCP client test operation"))
                .expect("MCP client test operation"),
            "queued"
        );
    }

    #[test]
    fn request_ids_exhaust_without_repeating_or_panicking() {
        let mut ids = McpRequestIds::new();
        assert_eq!(ids.allocate().expect("MCP client test operation"), 1);
        assert_eq!(ids.allocate().expect("MCP client test operation"), 2);
        let mut edge = McpRequestIds::Next(u64::MAX - 1);
        assert_eq!(
            edge.allocate().expect("MCP client test operation"),
            u64::MAX - 1
        );
        assert!(matches!(
            edge.allocate(),
            Err(McpClientError::RequestIdExhausted)
        ));
        assert!(matches!(
            edge.allocate(),
            Err(McpClientError::RequestIdExhausted)
        ));
        assert_eq!(
            McpClientError::RequestIdExhausted.to_string(),
            "MCP request id overflow"
        );
    }

    #[test]
    fn request_builders_shape_json_rpc_messages() {
        let initialize = initialize_request(3);
        assert_eq!(initialize["method"], "initialize");
        assert_eq!(initialize["id"], 3);
        assert_eq!(
            initialize["params"]["protocolVersion"],
            MCP_PROTOCOL_VERSION
        );
        assert_eq!(
            initialized_notification()["method"],
            "notifications/initialized"
        );
        let call = tool_call_request(4, "start_recording");
        assert_eq!(call["method"], "tools/call");
        assert_eq!(call["params"]["name"], "start_recording");
        assert_eq!(call["params"]["arguments"], json!({}));
    }

    #[test]
    fn response_line_bound_rejects_unterminated_maximum_length() {
        assert!(validate_response_line("{\"id\":1}\n").is_ok());
        let oversized = "a".repeat(MAX_LINE_BYTES as usize);
        assert!(matches!(
            validate_response_line(&oversized),
            Err(McpClientError::LineTooLong(bound)) if bound == MAX_LINE_BYTES
        ));
        let terminated = format!("{}\n", "a".repeat(MAX_LINE_BYTES as usize - 1));
        assert!(validate_response_line(&terminated).is_ok());
    }

    #[test]
    fn parse_errors_preserve_the_json_source_and_method() {
        let error = parse_initialize_reply("not json").expect_err("malformed reply must fail");
        match &error {
            McpClientError::Parse { method, .. } => assert_eq!(*method, "initialize"),
            other => std::panic::panic_any(format!("expected parse error, got {other:?}")),
        }
        assert!(std::error::Error::source(&error).is_some());
        assert!(
            error
                .to_string()
                .contains("failed to parse MCP initialize response")
        );
    }
}
