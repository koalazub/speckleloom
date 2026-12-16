use crate::agent_bridge::{
    BridgeCommand, BridgeCommandOutcome, BridgeMessage, BridgeSnapshotEnvelope, BridgeTool,
    MAX_BRIDGE_MESSAGE_BYTES,
};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug)]
pub(super) enum BridgeError {
    SocketPathNotConfigured,
    Unreachable(String),
    Reported(String),
    Protocol(String),
}

impl BridgeError {
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::SocketPathNotConfigured => "bridge_socket_not_configured",
            Self::Unreachable(_) => "bridge_unreachable",
            Self::Reported(_) => "bridge_reported_error",
            Self::Protocol(_) => "bridge_protocol",
        }
    }

    pub(super) fn message(&self) -> String {
        match self {
            Self::SocketPathNotConfigured => {
                "agent bridge socket path is not configured".to_string()
            }
            Self::Unreachable(message) | Self::Reported(message) | Self::Protocol(message) => {
                message.clone()
            }
        }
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
        write!(formatter, "{}: {}", self.kind(), self.message())
    }
}

impl std::error::Error for BridgeError {}

pub(super) struct BridgeCommandReply {
    pub(super) accepted: bool,
    pub(super) structured: Value,
}

pub(super) fn frame_header(payload_len: usize) -> Result<[u8; 4], BridgeError> {
    if payload_len > MAX_BRIDGE_MESSAGE_BYTES {
        return Err(BridgeError::Protocol(format!(
            "bridge frame length {payload_len} exceeds the {MAX_BRIDGE_MESSAGE_BYTES} byte bound"
        )));
    }
    let len = u32::try_from(payload_len).map_err(|_| {
        BridgeError::Protocol(format!("bridge frame length {payload_len} is too large"))
    })?;
    Ok(len.to_le_bytes())
}

pub(super) fn response_payload_len(header: [u8; 4]) -> Result<usize, BridgeError> {
    let payload_len = u32::from_le_bytes(header) as usize;
    if payload_len > MAX_BRIDGE_MESSAGE_BYTES {
        return Err(BridgeError::Protocol(format!(
            "agent bridge frame length {payload_len} exceeds the {MAX_BRIDGE_MESSAGE_BYTES} byte bound"
        )));
    }
    Ok(payload_len)
}

pub(super) fn encode_request(message: &BridgeMessage) -> Result<Vec<u8>, BridgeError> {
    serde_json::to_vec(message)
        .map_err(|error| BridgeError::Protocol(format!("encode bridge request: {error}")))
}

pub(super) fn decode_response(payload: &[u8]) -> Result<BridgeMessage, BridgeError> {
    serde_json::from_slice(payload)
        .map_err(|error| BridgeError::Protocol(format!("decode agent bridge response: {error}")))
}

pub(super) fn decode_tool_response(
    response: BridgeMessage,
    request_id: u64,
) -> Result<BridgeSnapshotEnvelope, BridgeError> {
    match response {
        BridgeMessage::Response {
            id: response_id,
            result,
        } => {
            if response_id != request_id {
                return Err(BridgeError::Protocol(format!(
                    "agent bridge response id {response_id} does not match request id {request_id}"
                )));
            }
            (*result).map_err(BridgeError::Reported)
        }
        _ => Err(BridgeError::Protocol(
            "agent bridge returned an unexpected message for a tool request".to_string(),
        )),
    }
}

pub(super) fn decode_command_response(
    response: BridgeMessage,
    request_id: u64,
    command: BridgeCommand,
) -> Result<BridgeCommandOutcome, BridgeError> {
    match response {
        BridgeMessage::CommandResult {
            id: response_id,
            outcome,
        } => {
            if response_id != request_id {
                return Err(BridgeError::Protocol(format!(
                    "agent bridge response id {response_id} does not match request id {request_id}"
                )));
            }
            if outcome.command != command {
                return Err(BridgeError::Protocol(format!(
                    "agent bridge outcome command {:?} does not match request command {command:?}",
                    outcome.command
                )));
            }
            Ok(outcome)
        }
        _ => Err(BridgeError::Protocol(
            "agent bridge returned an unexpected message for a command request".to_string(),
        )),
    }
}

pub(super) fn command_reply(
    outcome: BridgeCommandOutcome,
) -> Result<BridgeCommandReply, BridgeError> {
    let accepted = outcome.accepted;
    let structured = serde_json::to_value(&outcome).map_err(|error| {
        BridgeError::Protocol(format!("encode bridge command outcome: {error}"))
    })?;
    Ok(BridgeCommandReply {
        accepted,
        structured,
    })
}

pub(super) fn section_value(
    envelope: &BridgeSnapshotEnvelope,
    tool: BridgeTool,
) -> Result<Value, BridgeError> {
    let snapshot = &envelope.snapshot;
    let value = match tool {
        BridgeTool::Snapshot => serde_json::to_value(envelope),
        BridgeTool::Acquisition => serde_json::to_value(&snapshot.acquisition),
        BridgeTool::Recording => serde_json::to_value(&snapshot.recording),
        BridgeTool::Preview => serde_json::to_value(&snapshot.preview),
        BridgeTool::Piezo => serde_json::to_value(&snapshot.piezo),
        BridgeTool::Discovery => serde_json::to_value(&snapshot.discovery),
        BridgeTool::Configuration => serde_json::to_value(&snapshot.configuration),
        BridgeTool::RecentDiagnostics => serde_json::to_value(&snapshot.recent_diagnostics),
        BridgeTool::Replay => serde_json::to_value(&snapshot.replay),
        BridgeTool::HotPixel => serde_json::to_value(&snapshot.hot_pixel),
    };
    value.map_err(|error| {
        BridgeError::Protocol(format!("encode bridge section for {tool:?}: {error}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_boundaries_reject_oversized_lengths() {
        assert!(frame_header(MAX_BRIDGE_MESSAGE_BYTES).is_ok());
        let header_error = frame_header(MAX_BRIDGE_MESSAGE_BYTES + 1).expect_err("oversized");
        assert_eq!(header_error.kind(), "bridge_protocol");
        assert!(header_error.message().contains("exceeds the"));
        let header = (MAX_BRIDGE_MESSAGE_BYTES as u32 + 1).to_le_bytes();
        let response_error = response_payload_len(header).expect_err("oversized response");
        assert_eq!(response_error.kind(), "bridge_protocol");
    }

    #[test]
    fn command_response_validation_rejects_mismatched_id_and_command() {
        let outcome = BridgeCommandOutcome {
            command: BridgeCommand::PausePreview,
            accepted: false,
            message: "denied".to_string(),
        };
        let response = BridgeMessage::CommandResult {
            id: 8,
            outcome: outcome.clone(),
        };
        let error = decode_command_response(response.clone(), 9, BridgeCommand::PausePreview)
            .expect_err("id mismatch");
        assert_eq!(error.kind(), "bridge_protocol");
        assert!(error.message().contains("does not match request id 9"));
        let error = decode_command_response(response, 8, BridgeCommand::ResumePreview)
            .expect_err("command mismatch");
        assert!(error.message().contains("does not match request command"));
        let wrong_kind = BridgeMessage::Response {
            id: 8,
            result: Box::new(Err("unexpected".to_string())),
        };
        let error = decode_command_response(wrong_kind, 8, BridgeCommand::PausePreview)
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
        let response = BridgeMessage::Response {
            id: 3,
            result: Box::new(Err("worker error".to_string())),
        };
        let error = decode_tool_response(response.clone(), 4).expect_err("id mismatch");
        assert!(error.message().contains("does not match request id 4"));
        let error = decode_tool_response(response, 3).expect_err("reported error");
        assert_eq!(error.kind(), "bridge_reported_error");
        assert_eq!(error.message(), "worker error");
        let wrong_kind = BridgeMessage::Command {
            id: 3,
            command: BridgeCommand::PausePreview,
        };
        let error = decode_tool_response(wrong_kind, 3).expect_err("unexpected message");
        assert!(
            error
                .message()
                .contains("unexpected message for a tool request")
        );
    }
}
