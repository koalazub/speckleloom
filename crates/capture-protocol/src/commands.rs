use std::num::NonZeroU64;

use flatbuffers::FlatBufferBuilder;

use crate::recording_context::{RecordingContext, RecordingContextCodecError};
use crate::{ProtocolError, UnknownWireEnum, recording_context, wire};

const MAX_RECORDING_PATH_BYTES: usize = 4096;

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
    ReconnectPiezo,
}

impl PartialEq<wire::CommandKind> for CommandKind {
    fn eq(&self, other: &wire::CommandKind) -> bool {
        self.wire_kind() == *other
    }
}

impl PartialEq<CommandKind> for wire::CommandKind {
    fn eq(&self, other: &CommandKind) -> bool {
        *self == other.wire_kind()
    }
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
            Self::ReconnectPiezo => wire::CommandKind::ReconnectPiezo,
        }
    }

    pub fn from_wire(kind: wire::CommandKind) -> Option<Self> {
        match Self::try_from(kind) {
            Ok(kind) => Some(kind),
            Err(_) => None,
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
            Self::ReconnectPiezo => "Reconnect piezo",
        }
    }
}

impl TryFrom<wire::CommandKind> for CommandKind {
    type Error = UnknownWireEnum;

    fn try_from(kind: wire::CommandKind) -> Result<Self, Self::Error> {
        let kind = crate::closed::CommandKind::try_from(kind)?;
        Ok(match kind {
            crate::closed::CommandKind::StartRecording => Self::StartRecording,
            crate::closed::CommandKind::StopRecording => Self::StopRecording,
            crate::closed::CommandKind::PausePreview => Self::PausePreview,
            crate::closed::CommandKind::ResumePreview => Self::ResumePreview,
            crate::closed::CommandKind::Shutdown => Self::Shutdown,
            crate::closed::CommandKind::EnableRerun => Self::EnableRerun,
            crate::closed::CommandKind::DisableRerun => Self::DisableRerun,
            crate::closed::CommandKind::StartHotPixelBaseline => Self::StartHotPixelBaseline,
            crate::closed::CommandKind::StopHotPixelBaseline => Self::StopHotPixelBaseline,
            crate::closed::CommandKind::ReconnectPiezo => Self::ReconnectPiezo,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StartRecordingCommand {
    pub path: String,
    pub accumulation_ms: u32,
    pub recording_context: Option<RecordingContext>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CommandSpec {
    StartRecording(Box<StartRecordingCommand>),
    StopRecording,
    PausePreview,
    ResumePreview,
    Shutdown,
    EnableRerun,
    DisableRerun,
    StartHotPixelBaseline { generation: NonZeroU64 },
    StopHotPixelBaseline { generation: NonZeroU64 },
    ReconnectPiezo,
}

impl CommandSpec {
    pub fn kind(&self) -> CommandKind {
        match self {
            Self::StartRecording(_) => CommandKind::StartRecording,
            Self::StopRecording => CommandKind::StopRecording,
            Self::PausePreview => CommandKind::PausePreview,
            Self::ResumePreview => CommandKind::ResumePreview,
            Self::Shutdown => CommandKind::Shutdown,
            Self::EnableRerun => CommandKind::EnableRerun,
            Self::DisableRerun => CommandKind::DisableRerun,
            Self::StartHotPixelBaseline { .. } => CommandKind::StartHotPixelBaseline,
            Self::StopHotPixelBaseline { .. } => CommandKind::StopHotPixelBaseline,
            Self::ReconnectPiezo => CommandKind::ReconnectPiezo,
        }
    }

    fn from_parts(
        kind: CommandKind,
        path: String,
        accumulation_ms: u32,
        recording_context: Option<RecordingContext>,
        baseline_generation: u64,
    ) -> Result<Self, ProtocolError> {
        let invalid = || ProtocolError::InvalidCommand;
        match kind {
            CommandKind::StartRecording => {
                if path.is_empty()
                    || path.len() > MAX_RECORDING_PATH_BYTES
                    || baseline_generation != 0
                {
                    return Err(invalid());
                }
                Ok(Self::StartRecording(Box::new(StartRecordingCommand {
                    path,
                    accumulation_ms,
                    recording_context,
                })))
            }
            CommandKind::StartHotPixelBaseline | CommandKind::StopHotPixelBaseline => {
                if !path.is_empty() || accumulation_ms != 0 || recording_context.is_some() {
                    return Err(invalid());
                }
                let generation = NonZeroU64::new(baseline_generation).ok_or_else(invalid)?;
                Ok(if kind == CommandKind::StartHotPixelBaseline {
                    Self::StartHotPixelBaseline { generation }
                } else {
                    Self::StopHotPixelBaseline { generation }
                })
            }
            CommandKind::StopRecording
            | CommandKind::PausePreview
            | CommandKind::ResumePreview
            | CommandKind::Shutdown
            | CommandKind::EnableRerun
            | CommandKind::DisableRerun
            | CommandKind::ReconnectPiezo => {
                if !path.is_empty()
                    || accumulation_ms != 0
                    || recording_context.is_some()
                    || baseline_generation != 0
                {
                    return Err(invalid());
                }
                Ok(match kind {
                    CommandKind::StopRecording => Self::StopRecording,
                    CommandKind::PausePreview => Self::PausePreview,
                    CommandKind::ResumePreview => Self::ResumePreview,
                    CommandKind::Shutdown => Self::Shutdown,
                    CommandKind::EnableRerun => Self::EnableRerun,
                    CommandKind::DisableRerun => Self::DisableRerun,
                    CommandKind::ReconnectPiezo => Self::ReconnectPiezo,
                    CommandKind::StartRecording
                    | CommandKind::StartHotPixelBaseline
                    | CommandKind::StopHotPixelBaseline => return Err(invalid()),
                })
            }
        }
    }
}

impl TryFrom<wire::Command<'_>> for CommandSpec {
    type Error = ProtocolError;

    fn try_from(command: wire::Command<'_>) -> Result<Self, Self::Error> {
        let kind = CommandKind::from_wire(command.kind()).ok_or(ProtocolError::InvalidCommand)?;
        let path = match command.path() {
            Some(path) => path,
            None => "",
        }
        .to_owned();
        let recording_context = command
            .recording_context()
            .is_some()
            .then(|| recording_context::command_context_typed(command))
            .transpose()
            .map_err(ProtocolError::InvalidRecordingContext)?;
        Self::from_parts(
            kind,
            path,
            command.accumulation_ms(),
            recording_context,
            command.baseline_generation(),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub kind: CommandKind,
    pub path: String,
    pub accumulation_ms: u32,
    pub recording_context: Option<RecordingContext>,
    pub baseline_generation: u64,
}

impl Command {
    pub fn semantic_kind(&self) -> Option<CommandKind> {
        Some(self.kind)
    }

    pub fn wire_kind(&self) -> wire::CommandKind {
        self.kind.wire_kind()
    }

    pub fn spec(&self) -> Result<CommandSpec, ProtocolError> {
        CommandSpec::try_from(self)
    }
}

impl From<CommandSpec> for Command {
    fn from(spec: CommandSpec) -> Self {
        match spec {
            CommandSpec::StartRecording(command) => Self {
                kind: CommandKind::StartRecording,
                path: command.path,
                accumulation_ms: command.accumulation_ms,
                recording_context: command.recording_context,
                baseline_generation: 0,
            },
            CommandSpec::StopRecording => Self {
                kind: CommandKind::StopRecording,
                path: String::new(),
                accumulation_ms: 0,
                recording_context: None,
                baseline_generation: 0,
            },
            CommandSpec::PausePreview => Self {
                kind: CommandKind::PausePreview,
                path: String::new(),
                accumulation_ms: 0,
                recording_context: None,
                baseline_generation: 0,
            },
            CommandSpec::ResumePreview => Self {
                kind: CommandKind::ResumePreview,
                path: String::new(),
                accumulation_ms: 0,
                recording_context: None,
                baseline_generation: 0,
            },
            CommandSpec::Shutdown => Self {
                kind: CommandKind::Shutdown,
                path: String::new(),
                accumulation_ms: 0,
                recording_context: None,
                baseline_generation: 0,
            },
            CommandSpec::EnableRerun => Self {
                kind: CommandKind::EnableRerun,
                path: String::new(),
                accumulation_ms: 0,
                recording_context: None,
                baseline_generation: 0,
            },
            CommandSpec::DisableRerun => Self {
                kind: CommandKind::DisableRerun,
                path: String::new(),
                accumulation_ms: 0,
                recording_context: None,
                baseline_generation: 0,
            },
            CommandSpec::StartHotPixelBaseline { generation } => Self {
                kind: CommandKind::StartHotPixelBaseline,
                path: String::new(),
                accumulation_ms: 0,
                recording_context: None,
                baseline_generation: generation.get(),
            },
            CommandSpec::StopHotPixelBaseline { generation } => Self {
                kind: CommandKind::StopHotPixelBaseline,
                path: String::new(),
                accumulation_ms: 0,
                recording_context: None,
                baseline_generation: generation.get(),
            },
            CommandSpec::ReconnectPiezo => Self {
                kind: CommandKind::ReconnectPiezo,
                path: String::new(),
                accumulation_ms: 0,
                recording_context: None,
                baseline_generation: 0,
            },
        }
    }
}

impl TryFrom<&Command> for CommandSpec {
    type Error = ProtocolError;

    fn try_from(command: &Command) -> Result<Self, Self::Error> {
        Self::from_parts(
            command.kind,
            command.path.clone(),
            command.accumulation_ms,
            command.recording_context.clone(),
            command.baseline_generation,
        )
    }
}

impl TryFrom<Command> for CommandSpec {
    type Error = ProtocolError;

    fn try_from(command: Command) -> Result<Self, Self::Error> {
        Self::try_from(&command)
    }
}

pub fn decode_command(command: wire::Command<'_>) -> Result<Command, ProtocolError> {
    CommandSpec::try_from(command).map(Command::from)
}

pub(crate) fn encode_wire_command(
    kind: wire::CommandKind,
    path: Option<&str>,
    accumulation_ms: u32,
    recording_context: Option<&RecordingContext>,
    baseline_generation: u64,
) -> Result<Vec<u8>, RecordingContextCodecError> {
    let mut builder = FlatBufferBuilder::new();
    let path = path.map(|path| builder.create_string(path));
    let context = recording_context
        .map(|context| recording_context::encode_context(&mut builder, context))
        .transpose()?;
    let command = wire::Command::create(
        &mut builder,
        &wire::CommandArgs {
            kind,
            path,
            accumulation_ms,
            recording_context: context,
            baseline_generation,
        },
    );
    crate::envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::Command,
        command.as_union_value(),
    )
    .map_err(|error| RecordingContextCodecError::PacketTooLarge(Box::new(error)))
}

pub fn encode_command(
    kind: CommandKind,
    path: &str,
    accumulation_ms: u32,
) -> Result<Vec<u8>, ProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let path = (!path.is_empty()).then(|| builder.create_string(path));
    let command = wire::Command::create(
        &mut builder,
        &wire::CommandArgs {
            kind: kind.wire_kind(),
            path,
            accumulation_ms,
            recording_context: None,
            baseline_generation: 0,
        },
    );
    crate::envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::Command,
        command.as_union_value(),
    )
}

pub(crate) fn encode_command_spec(spec: &CommandSpec) -> Result<Vec<u8>, ProtocolError> {
    let (kind, path, accumulation_ms, context, generation) = match spec {
        CommandSpec::StartRecording(command) => (
            CommandKind::StartRecording,
            Some(command.path.as_str()),
            command.accumulation_ms,
            command.recording_context.as_ref(),
            0,
        ),
        CommandSpec::StopRecording => (CommandKind::StopRecording, None, 0, None, 0),
        CommandSpec::PausePreview => (CommandKind::PausePreview, None, 0, None, 0),
        CommandSpec::ResumePreview => (CommandKind::ResumePreview, None, 0, None, 0),
        CommandSpec::Shutdown => (CommandKind::Shutdown, None, 0, None, 0),
        CommandSpec::EnableRerun => (CommandKind::EnableRerun, None, 0, None, 0),
        CommandSpec::DisableRerun => (CommandKind::DisableRerun, None, 0, None, 0),
        CommandSpec::StartHotPixelBaseline { generation } => (
            CommandKind::StartHotPixelBaseline,
            None,
            0,
            None,
            generation.get(),
        ),
        CommandSpec::StopHotPixelBaseline { generation } => (
            CommandKind::StopHotPixelBaseline,
            None,
            0,
            None,
            generation.get(),
        ),
        CommandSpec::ReconnectPiezo => (CommandKind::ReconnectPiezo, None, 0, None, 0),
    };
    encode_wire_command(kind.wire_kind(), path, accumulation_ms, context, generation)
        .map_err(ProtocolError::InvalidRecordingContext)
}
