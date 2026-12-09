use crate::{ProtocolError, recording_context, wire};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandKind {
    StartRecording,
    StopRecording,
    PausePreview,
    ResumePreview,
    Shutdown,
    EnableRerun,
    DisableRerun,
    StartHotPixelBaseline,
    StopHotPixelBaseline,
}

impl CommandKind {
    pub fn wire_kind(self) -> wire::CommandKind {
        match self {
            Self::StartRecording => wire::CommandKind::StartRecording,
            Self::StopRecording => wire::CommandKind::StopRecording,
            Self::PausePreview => wire::CommandKind::PausePreview,
            Self::ResumePreview => wire::CommandKind::ResumePreview,
            Self::Shutdown => wire::CommandKind::Shutdown,
            Self::EnableRerun => wire::CommandKind::EnableRerun,
            Self::DisableRerun => wire::CommandKind::DisableRerun,
            Self::StartHotPixelBaseline => wire::CommandKind::StartHotPixelBaseline,
            Self::StopHotPixelBaseline => wire::CommandKind::StopHotPixelBaseline,
        }
    }

    pub fn from_wire(kind: wire::CommandKind) -> Option<Self> {
        match kind {
            wire::CommandKind::StartRecording => Some(Self::StartRecording),
            wire::CommandKind::StopRecording => Some(Self::StopRecording),
            wire::CommandKind::PausePreview => Some(Self::PausePreview),
            wire::CommandKind::ResumePreview => Some(Self::ResumePreview),
            wire::CommandKind::Shutdown => Some(Self::Shutdown),
            wire::CommandKind::EnableRerun => Some(Self::EnableRerun),
            wire::CommandKind::DisableRerun => Some(Self::DisableRerun),
            wire::CommandKind::StartHotPixelBaseline => Some(Self::StartHotPixelBaseline),
            wire::CommandKind::StopHotPixelBaseline => Some(Self::StopHotPixelBaseline),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::StartRecording => "Start recording",
            Self::StopRecording => "Stop recording",
            Self::PausePreview => "Pause preview",
            Self::ResumePreview => "Resume preview",
            Self::Shutdown => "Shutdown",
            Self::EnableRerun => "Open in Rerun",
            Self::DisableRerun => "Disconnect Rerun",
            Self::StartHotPixelBaseline => "Measure hot pixels",
            Self::StopHotPixelBaseline => "Finish hot-pixel measurement",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub kind: wire::CommandKind,
    pub path: String,
    pub accumulation_ms: u32,
    pub recording_context: Option<recording_context::RecordingContext>,
    pub baseline_generation: u64,
}

impl Command {
    pub fn semantic_kind(&self) -> Option<CommandKind> {
        CommandKind::from_wire(self.kind)
    }
}

pub fn decode_command(command: wire::Command<'_>) -> Result<Command, ProtocolError> {
    let recording_context = command
        .recording_context()
        .is_some()
        .then(|| recording_context::command_context(command).map_err(ProtocolError::Configuration))
        .transpose()?;
    Ok(Command {
        kind: command.kind(),
        path: command.path().unwrap_or_default().to_owned(),
        accumulation_ms: command.accumulation_ms(),
        recording_context,
        baseline_generation: command.baseline_generation(),
    })
}
