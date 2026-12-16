use std::{io, path::PathBuf, sync::mpsc::SyncSender, thread};

use capture_protocol_core::{configuration, read_packet, recording_context, wire};

#[derive(Clone, Debug)]
pub(super) enum WorkerCommand {
    StartRecording(PathBuf, u32, recording_context::RecordingContext),
    StopRecording,
    PausePreview,
    ResumePreview,
    EnableRerun,
    #[cfg(test)]
    RecordRerun(PathBuf),
    DisableRerun,
    Configure(configuration::ConfigurationState),
    Reconnect(configuration::ConfigurationState),
    StartHotPixelBaseline(u64),
    StopHotPixelBaseline(u64),
    ReconnectPiezo,
    Shutdown,
    Unsupported(String),
    Fatal(String),
}

pub(super) fn decode_control(packet: &[u8]) -> Result<WorkerCommand, String> {
    if packet.len() < 8 || packet.len() > super::MAX_ENVELOPE_BYTES + std::mem::size_of::<u32>() {
        return Err("control packet length is outside the version 1 bounds".into());
    }
    if !flatbuffers::buffer_has_identifier(packet, "PCAP", true) {
        return Err("control packet identifier is not PCAP".into());
    }
    let envelope = capture_protocol_core::decode_envelope(packet)
        .map_err(|error| format!("invalid control packet: {error}"))?;
    if envelope.payload_type() == wire::Payload::ConfigurationState {
        return configuration::decode_configuration_state_request(packet)
            .map(WorkerCommand::Configure)
            .map_err(|error| error.to_string());
    }
    if envelope.payload_type() == wire::Payload::CameraReconnectRequest {
        return configuration::decode_camera_reconnect_request(packet)
            .map(WorkerCommand::Reconnect)
            .map_err(|error| error.to_string());
    }
    if envelope.payload_type() != wire::Payload::Command {
        return Ok(WorkerCommand::Unsupported(format!(
            "native live capture does not support {:?} control payloads",
            envelope.payload_type()
        )));
    }
    let command = envelope
        .payload_as_command()
        .ok_or_else(|| "command payload is missing".to_owned())?;
    let path = command.path().unwrap_or_default();
    let context = match recording_context::command_context(command) {
        Ok(context) => context,
        Err(error) => return Ok(WorkerCommand::Unsupported(error)),
    };
    if path.len() > super::MAX_CONTROL_PATH_BYTES {
        return Ok(WorkerCommand::Unsupported(format!(
            "recording path exceeds {} bytes",
            super::MAX_CONTROL_PATH_BYTES
        )));
    }
    match command.kind() {
        wire::CommandKind::StartRecording if !path.is_empty() => Ok(WorkerCommand::StartRecording(
            PathBuf::from(path),
            command.accumulation_ms(),
            context,
        )),
        wire::CommandKind::StartRecording => Ok(WorkerCommand::Unsupported(
            "recording start requires a destination path".into(),
        )),
        wire::CommandKind::StopRecording => Ok(WorkerCommand::StopRecording),
        wire::CommandKind::PausePreview => Ok(WorkerCommand::PausePreview),
        wire::CommandKind::ResumePreview => Ok(WorkerCommand::ResumePreview),
        wire::CommandKind::Shutdown => Ok(WorkerCommand::Shutdown),
        wire::CommandKind::EnableRerun if path.is_empty() => Ok(WorkerCommand::EnableRerun),
        wire::CommandKind::EnableRerun => Ok(WorkerCommand::Unsupported(
            "Rerun stream start is view-only and must not carry a recording path".into(),
        )),
        wire::CommandKind::DisableRerun => Ok(WorkerCommand::DisableRerun),
        wire::CommandKind::StartHotPixelBaseline if command.baseline_generation() > 0 => Ok(
            WorkerCommand::StartHotPixelBaseline(command.baseline_generation()),
        ),
        wire::CommandKind::StartHotPixelBaseline => Ok(WorkerCommand::Unsupported(
            "hot-pixel baseline start requires a nonzero generation".into(),
        )),
        wire::CommandKind::StopHotPixelBaseline if command.baseline_generation() > 0 => Ok(
            WorkerCommand::StopHotPixelBaseline(command.baseline_generation()),
        ),
        wire::CommandKind::StopHotPixelBaseline => Ok(WorkerCommand::Unsupported(
            "hot-pixel baseline stop requires a nonzero generation".into(),
        )),
        wire::CommandKind::ReconnectPiezo if path.is_empty() => Ok(WorkerCommand::ReconnectPiezo),
        wire::CommandKind::ReconnectPiezo => Ok(WorkerCommand::Unsupported(
            "piezo reconnect must not carry a path".into(),
        )),
        other => Ok(WorkerCommand::Unsupported(format!(
            "unknown native control command {other:?}"
        ))),
    }
}

pub(super) fn start_control_reader(
    sender: SyncSender<WorkerCommand>,
    cancel: impl Fn() + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        loop {
            let command = match read_packet(&mut input) {
                Ok(Some(packet)) => match decode_control(&packet) {
                    Ok(command) => command,
                    Err(error) => WorkerCommand::Fatal(error),
                },
                Ok(None) => WorkerCommand::Shutdown,
                Err(error) => WorkerCommand::Fatal(error.to_string()),
            };
            let shutdown = matches!(command, WorkerCommand::Shutdown | WorkerCommand::Fatal(_));
            if sender.send(command).is_err() {
                return;
            }
            cancel();
            if shutdown {
                return;
            }
        }
    })
}
