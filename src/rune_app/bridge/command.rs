use std::fmt::{Display, Formatter};
use std::path::Path;

use app_service_core::ServiceCommand;
use capture_protocol_core::recording_context::{self, RecordingContext};
use capture_protocol_core::{CommandKind, ProtocolError, encode_command};

#[derive(Debug)]
pub(super) enum WorkerEncodeError {
    Protocol {
        source: ProtocolError,
    },
    RecordingContext {
        source: recording_context::RecordingContextCodecError,
    },
}

impl Display for WorkerEncodeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Protocol { source } => source.fmt(formatter),
            Self::RecordingContext { source } => source.fmt(formatter),
        }
    }
}

impl std::error::Error for WorkerEncodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Protocol { source } => Some(source),
            Self::RecordingContext { source } => Some(source),
        }
    }
}

pub(super) fn resolve_recording_path(destination: &str, timestamp_millis: u128) -> String {
    let trimmed = destination.trim();
    if trimmed.is_empty() {
        return format!("capture-{timestamp_millis}.mcap");
    }
    if trimmed.to_ascii_lowercase().ends_with(".mcap") {
        return trimmed.to_owned();
    }
    Path::new(trimmed)
        .join(format!("capture-{timestamp_millis}.mcap"))
        .to_string_lossy()
        .into_owned()
}

pub(super) fn encode_service_command(
    command: ServiceCommand,
    destination: Option<&str>,
    accumulation_ms: u32,
    context: &RecordingContext,
) -> Result<Vec<u8>, WorkerEncodeError> {
    let simple = |kind: CommandKind| -> Result<Vec<u8>, WorkerEncodeError> {
        encode_command(kind, "", 0).map_err(|source| WorkerEncodeError::Protocol { source })
    };
    match command {
        ServiceCommand::PausePreview => simple(CommandKind::PausePreview),
        ServiceCommand::ResumePreview => simple(CommandKind::ResumePreview),
        ServiceCommand::StartRerunStream => simple(CommandKind::EnableRerun),
        ServiceCommand::StopRerunStream => simple(CommandKind::DisableRerun),
        ServiceCommand::StopRecording => simple(CommandKind::StopRecording),
        ServiceCommand::StartRecording => {
            let path = destination.unwrap_or("");
            recording_context::encode_start_recording(path, accumulation_ms, context)
                .map_err(|source| WorkerEncodeError::RecordingContext { source })
        }
    }
}

pub(super) fn encode_simple_command(kind: CommandKind) -> Result<Vec<u8>, ProtocolError> {
    encode_command(kind, "", 0)
}

#[cfg(test)]
mod tests {
    use super::resolve_recording_path;
    use app_service_core::ServiceCommand;
    use capture_protocol_core::recording_context::RecordingContext;
    use capture_protocol_core::{Command, CommandKind, CommonMessage, decode_size_prefixed};

    fn decode_command(bytes: &[u8]) -> Result<Command, String> {
        let mut sequence = 0_u64;
        let message =
            decode_size_prefixed(bytes, &mut sequence).map_err(|error| error.to_string())?;
        match message {
            CommonMessage::Command(command) => Ok(command),
            _ => Err("decoded message was not a command".to_owned()),
        }
    }

    #[test]
    fn preview_rerun_and_stop_commands_encode_typed_wire_kinds() -> Result<(), String> {
        let context = RecordingContext::default();
        let cases = [
            (ServiceCommand::PausePreview, CommandKind::PausePreview),
            (ServiceCommand::ResumePreview, CommandKind::ResumePreview),
            (ServiceCommand::StartRerunStream, CommandKind::EnableRerun),
            (ServiceCommand::StopRerunStream, CommandKind::DisableRerun),
            (ServiceCommand::StopRecording, CommandKind::StopRecording),
        ];
        for (service, expected) in cases {
            let bytes = super::encode_service_command(service, None, 0, &context)
                .map_err(|error| error.to_string())?;
            let decoded = decode_command(&bytes)?;
            assert_eq!(decoded.kind, expected);
            assert!(decoded.path.is_empty());
        }
        Ok(())
    }

    #[test]
    fn start_recording_encodes_destination_accumulation_and_context() -> Result<(), String> {
        let bytes = super::encode_service_command(
            ServiceCommand::StartRecording,
            Some("/tmp/trial.mcap"),
            50,
            &RecordingContext::default(),
        )
        .map_err(|error| error.to_string())?;
        let decoded = decode_command(&bytes)?;
        assert_eq!(decoded.kind, CommandKind::StartRecording);
        assert_eq!(decoded.path, "/tmp/trial.mcap");
        assert_eq!(decoded.accumulation_ms, 50);
        assert!(decoded.recording_context.is_some());
        Ok(())
    }

    #[test]
    fn recording_destination_resolution_appends_mcap_for_directory_targets() {
        assert_eq!(
            resolve_recording_path("/tmp/trials.mcap", 42),
            "/tmp/trials.mcap"
        );
        assert_eq!(
            resolve_recording_path("/tmp/trials", 42),
            "/tmp/trials/capture-42.mcap"
        );
        assert_eq!(resolve_recording_path("  ", 42), "capture-42.mcap");
    }
}
