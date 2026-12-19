use crate::rune_app::bridge::{
    AgentCommand, AgentCommandOutcome, AgentReadTool, AgentSnapshotEnvelope, AgentWireMessage,
    MAX_AGENT_MESSAGE_BYTES,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug)]
pub(super) enum BridgeError {
    SocketPathNotConfigured,
    Connection {
        socket_path: PathBuf,
        source: std::io::Error,
    },
    Io {
        operation: &'static str,
        source: std::io::Error,
    },
    TimedOut {
        timeout: Duration,
        source: tokio::time::error::Elapsed,
    },
    Reported(String),
    Protocol {
        context: String,
    },
    ProtocolSource {
        context: String,
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

impl BridgeError {
    pub(super) fn connection(socket_path: &Path, source: std::io::Error) -> Self {
        Self::Connection {
            socket_path: socket_path.to_path_buf(),
            source,
        }
    }

    pub(super) fn operation(operation: &'static str, source: std::io::Error) -> Self {
        Self::Io { operation, source }
    }

    pub(super) fn protocol(context: impl Into<String>) -> Self {
        Self::Protocol {
            context: context.into(),
        }
    }

    pub(super) fn protocol_source(
        context: impl Into<String>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self::ProtocolSource {
            context: context.into(),
            source: Box::new(source),
        }
    }

    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::SocketPathNotConfigured => "bridge_socket_not_configured",
            Self::Connection { .. } | Self::Io { .. } | Self::TimedOut { .. } => {
                "bridge_unreachable"
            }
            Self::Reported(_) => "bridge_reported_error",
            Self::Protocol { .. } | Self::ProtocolSource { .. } => "bridge_protocol",
        }
    }

    pub(super) fn message(&self) -> String {
        self.to_string()
    }

    pub(super) fn tool_error_value(&self, socket_path: Option<&Path>) -> Value {
        json!({
            "error_kind": self.kind(),
            "message": self.message(),
            "socket_path": socket_path.map(|path| path.display().to_string()),
        })
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SocketPathNotConfigured => {
                formatter.write_str("agent bridge socket path is not configured")
            }
            Self::Connection {
                socket_path,
                source,
            } => write!(
                formatter,
                "connect to agent bridge at {} failed: {source}",
                socket_path.display()
            ),
            Self::Io { operation, source } => write!(formatter, "{operation} failed: {source}"),
            Self::TimedOut { timeout, .. } => {
                write!(
                    formatter,
                    "agent bridge request timed out after {timeout:?}"
                )
            }
            Self::Reported(message) => formatter.write_str(message),
            Self::Protocol { context } => formatter.write_str(context),
            Self::ProtocolSource { context, source } => write!(formatter, "{context}: {source}"),
        }
    }
}

impl std::error::Error for BridgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connection { source, .. } | Self::Io { source, .. } => Some(source),
            Self::TimedOut { source, .. } => Some(source),
            Self::ProtocolSource { source, .. } => {
                Some(source.as_ref() as &(dyn std::error::Error + 'static))
            }
            Self::SocketPathNotConfigured | Self::Reported(_) | Self::Protocol { .. } => None,
        }
    }
}

pub(super) struct BridgeCommandReply {
    pub(super) accepted: bool,
    pub(super) structured: Value,
}

pub(super) fn frame_header(payload_len: usize) -> Result<[u8; 4], BridgeError> {
    if payload_len > MAX_AGENT_MESSAGE_BYTES {
        return Err(BridgeError::protocol(format!(
            "bridge frame length {payload_len} exceeds the {MAX_AGENT_MESSAGE_BYTES} byte bound"
        )));
    }
    let context = format!("bridge frame length {payload_len} is too large");
    let len = u32::try_from(payload_len)
        .map_err(|source| BridgeError::protocol_source(context, source))?;
    Ok(len.to_le_bytes())
}

pub(super) fn response_payload_len(header: [u8; 4]) -> Result<usize, BridgeError> {
    let payload_len = u32::from_le_bytes(header) as usize;
    if payload_len > MAX_AGENT_MESSAGE_BYTES {
        return Err(BridgeError::protocol(format!(
            "agent bridge frame length {payload_len} exceeds the {MAX_AGENT_MESSAGE_BYTES} byte bound"
        )));
    }
    Ok(payload_len)
}

pub(super) fn encode_request(message: &AgentWireMessage) -> Result<Vec<u8>, BridgeError> {
    serde_json::to_vec(message)
        .map_err(|source| BridgeError::protocol_source("encode bridge request", source))
}

pub(super) fn decode_response(payload: &[u8]) -> Result<AgentWireMessage, BridgeError> {
    serde_json::from_slice(payload)
        .map_err(|source| BridgeError::protocol_source("decode agent bridge response", source))
}

pub(super) fn decode_tool_response(
    response: AgentWireMessage,
    request_id: u64,
) -> Result<AgentSnapshotEnvelope, BridgeError> {
    match response {
        AgentWireMessage::Response {
            id: response_id,
            result,
        } => {
            if response_id != request_id {
                return Err(BridgeError::protocol(format!(
                    "agent bridge response id {response_id} does not match request id {request_id}"
                )));
            }
            (*result).map_err(BridgeError::Reported)
        }
        _ => Err(BridgeError::protocol(
            "agent bridge returned an unexpected message for a tool request",
        )),
    }
}

pub(super) fn decode_command_response(
    response: AgentWireMessage,
    request_id: u64,
    command: AgentCommand,
) -> Result<AgentCommandOutcome, BridgeError> {
    match response {
        AgentWireMessage::CommandResult {
            id: response_id,
            outcome,
        } => {
            if response_id != request_id {
                return Err(BridgeError::protocol(format!(
                    "agent bridge response id {response_id} does not match request id {request_id}"
                )));
            }
            if outcome.command != command {
                return Err(BridgeError::protocol(format!(
                    "agent bridge outcome command {:?} does not match request command {command:?}",
                    outcome.command
                )));
            }
            Ok(outcome)
        }
        _ => Err(BridgeError::protocol(
            "agent bridge returned an unexpected message for a command request",
        )),
    }
}

pub(super) fn command_reply(
    outcome: AgentCommandOutcome,
) -> Result<BridgeCommandReply, BridgeError> {
    let accepted = outcome.accepted;
    let structured = serde_json::to_value(&outcome)
        .map_err(|source| BridgeError::protocol_source("encode bridge command outcome", source))?;
    Ok(BridgeCommandReply {
        accepted,
        structured,
    })
}

pub(super) fn section_value(
    envelope: &AgentSnapshotEnvelope,
    tool: AgentReadTool,
) -> Result<Value, BridgeError> {
    let snapshot = &envelope.snapshot;
    let value = match tool {
        AgentReadTool::Snapshot => serde_json::to_value(envelope),
        AgentReadTool::Acquisition => serde_json::to_value(&snapshot.acquisition),
        AgentReadTool::Recording => serde_json::to_value(&snapshot.recording),
        AgentReadTool::Preview => serde_json::to_value(&snapshot.preview),
        AgentReadTool::Piezo => serde_json::to_value(&snapshot.piezo),
        AgentReadTool::Discovery => serde_json::to_value(&snapshot.discovery),
        AgentReadTool::Configuration => serde_json::to_value(&snapshot.configuration),
        AgentReadTool::RecentDiagnostics => serde_json::to_value(&snapshot.recent_diagnostics),
        AgentReadTool::Replay => serde_json::to_value(&snapshot.replay),
        AgentReadTool::HotPixel => serde_json::to_value(&snapshot.hot_pixel),
    };
    let context = format!("encode bridge section for {tool:?}");
    value.map_err(|source| BridgeError::protocol_source(context, source))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_boundaries_reject_oversized_lengths() {
        assert!(frame_header(MAX_AGENT_MESSAGE_BYTES).is_ok());
        let header_error = frame_header(MAX_AGENT_MESSAGE_BYTES + 1).expect_err("oversized");
        assert_eq!(header_error.kind(), "bridge_protocol");
        assert!(header_error.message().contains("exceeds the"));
        let header = (MAX_AGENT_MESSAGE_BYTES as u32 + 1).to_le_bytes();
        let response_error = response_payload_len(header).expect_err("oversized response");
        assert_eq!(response_error.kind(), "bridge_protocol");
    }

    #[test]
    fn protocol_decode_errors_preserve_the_source_chain() {
        let error = decode_response(b"{").expect_err("malformed response must fail");
        assert_eq!(error.kind(), "bridge_protocol");
        assert!(error.message().contains("decode agent bridge response"));
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn command_response_validation_rejects_mismatched_id_and_command() {
        let outcome = AgentCommandOutcome {
            command: AgentCommand::PausePreview,
            accepted: false,
            message: "denied".to_string(),
        };
        let response = AgentWireMessage::CommandResult {
            id: 8,
            outcome: outcome.clone(),
        };
        let error = decode_command_response(response.clone(), 9, AgentCommand::PausePreview)
            .expect_err("id mismatch");
        assert_eq!(error.kind(), "bridge_protocol");
        assert!(error.message().contains("does not match request id 9"));
        let error = decode_command_response(response, 8, AgentCommand::ResumePreview)
            .expect_err("command mismatch");
        assert!(error.message().contains("does not match request command"));
        let wrong_kind = AgentWireMessage::Response {
            id: 8,
            result: Box::new(Err("unexpected".to_string())),
        };
        let error = decode_command_response(wrong_kind, 8, AgentCommand::PausePreview)
            .expect_err("unexpected message");
        assert!(
            error
                .message()
                .contains("unexpected message for a command request")
        );
        let reply = command_reply(outcome).expect("command reply");
        assert!(!reply.accepted);
        assert_eq!(reply.structured["accepted"], json!(false));
        assert_eq!(reply.structured["command"], json!("PausePreview"));
    }

    #[test]
    fn tool_response_rejects_mismatched_id_and_wrong_direction() {
        let response = AgentWireMessage::Response {
            id: 3,
            result: Box::new(Err("worker error".to_string())),
        };
        let error = decode_tool_response(response.clone(), 4).expect_err("id mismatch");
        assert!(error.message().contains("does not match request id 4"));
        let error = decode_tool_response(response, 3).expect_err("reported error");
        assert_eq!(error.kind(), "bridge_reported_error");
        assert_eq!(error.message(), "worker error");
        let wrong_kind = AgentWireMessage::Command {
            id: 3,
            command: AgentCommand::PausePreview,
            destination: None,
        };
        let error = decode_tool_response(wrong_kind, 3).expect_err("unexpected message");
        assert!(
            error
                .message()
                .contains("unexpected message for a tool request")
        );
    }
}
