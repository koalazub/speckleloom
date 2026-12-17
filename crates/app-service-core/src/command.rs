use crate::hardware::HardwareDomain;
use crate::notification::NoticeTopic;
use crate::recording::{InvalidationCause, RecordingDestination, RecordingError, RecordingPhase};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ServiceCommand {
    PausePreview,
    ResumePreview,
    StartRerunStream,
    StopRerunStream,
    StartRecording,
    StopRecording,
}

impl ServiceCommand {
    pub const ALL: [Self; 6] = [
        Self::PausePreview,
        Self::ResumePreview,
        Self::StartRerunStream,
        Self::StopRerunStream,
        Self::StartRecording,
        Self::StopRecording,
    ];

    pub const fn tool_name(self) -> &'static str {
        match self {
            Self::PausePreview => "pause_preview",
            Self::ResumePreview => "resume_preview",
            Self::StartRerunStream => "start_rerun_stream",
            Self::StopRerunStream => "stop_rerun_stream",
            Self::StartRecording => "start_recording",
            Self::StopRecording => "stop_recording",
        }
    }

    pub const fn from_tool_name(name: &str) -> Option<Self> {
        match name.as_bytes() {
            b"pause_preview" => Some(Self::PausePreview),
            b"resume_preview" => Some(Self::ResumePreview),
            b"start_rerun_stream" => Some(Self::StartRerunStream),
            b"stop_rerun_stream" => Some(Self::StopRerunStream),
            b"start_recording" => Some(Self::StartRecording),
            b"stop_recording" => Some(Self::StopRecording),
            _ => None,
        }
    }

    pub const fn topic(self) -> NoticeTopic {
        match self {
            Self::PausePreview | Self::ResumePreview => NoticeTopic::Preview,
            Self::StartRerunStream | Self::StopRerunStream => NoticeTopic::Rerun,
            Self::StartRecording | Self::StopRecording => NoticeTopic::Recording,
        }
    }

    pub const fn requires_running_session(self) -> bool {
        true
    }

    pub const fn code(self) -> u32 {
        match self {
            Self::PausePreview => 1,
            Self::ResumePreview => 2,
            Self::StartRerunStream => 3,
            Self::StopRerunStream => 4,
            Self::StartRecording => 5,
            Self::StopRecording => 6,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionGeneration(u64);

impl SessionGeneration {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }

    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommandSequence(u64);

impl CommandSequence {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }

    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionLifecycle {
    Detached,
    Starting,
    Running,
    Stopping,
    Completed,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ServiceSource {
    #[default]
    Camera,
    Synthetic,
    Replay,
}

impl ServiceSource {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Synthetic => "synthetic",
            Self::Replay => "replay",
        }
    }
}

impl SessionLifecycle {
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Detached => "detached",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandSource {
    Ui,
    Mcp,
    Voice,
    Supervisor,
}

impl CommandSource {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ui => "ui",
            Self::Mcp => "mcp",
            Self::Voice => "voice",
            Self::Supervisor => "supervisor",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandRequest {
    Preview {
        sequence: CommandSequence,
        generation: SessionGeneration,
        source: CommandSource,
        paused: bool,
    },
    Rerun {
        sequence: CommandSequence,
        generation: SessionGeneration,
        source: CommandSource,
        enable: bool,
    },
    RecordingStart {
        sequence: CommandSequence,
        generation: SessionGeneration,
        source: CommandSource,
        destination: RecordingDestination,
    },
    RecordingStop {
        sequence: CommandSequence,
        generation: SessionGeneration,
        source: CommandSource,
    },
}

impl CommandRequest {
    pub const fn sequence(&self) -> CommandSequence {
        match self {
            Self::Preview { sequence, .. }
            | Self::Rerun { sequence, .. }
            | Self::RecordingStart { sequence, .. }
            | Self::RecordingStop { sequence, .. } => *sequence,
        }
    }

    pub const fn generation(&self) -> SessionGeneration {
        match self {
            Self::Preview { generation, .. }
            | Self::Rerun { generation, .. }
            | Self::RecordingStart { generation, .. }
            | Self::RecordingStop { generation, .. } => *generation,
        }
    }

    pub const fn source(&self) -> CommandSource {
        match self {
            Self::Preview { source, .. }
            | Self::Rerun { source, .. }
            | Self::RecordingStart { source, .. }
            | Self::RecordingStop { source, .. } => *source,
        }
    }

    pub const fn command(&self) -> ServiceCommand {
        match self {
            Self::Preview { paused: true, .. } => ServiceCommand::PausePreview,
            Self::Preview { paused: false, .. } => ServiceCommand::ResumePreview,
            Self::Rerun { enable: true, .. } => ServiceCommand::StartRerunStream,
            Self::Rerun { enable: false, .. } => ServiceCommand::StopRerunStream,
            Self::RecordingStart { .. } => ServiceCommand::StartRecording,
            Self::RecordingStop { .. } => ServiceCommand::StopRecording,
        }
    }

    pub fn destination(&self) -> Option<RecordingDestination> {
        match self {
            Self::RecordingStart { destination, .. } => Some(destination.clone()),
            Self::Preview { .. } | Self::Rerun { .. } | Self::RecordingStop { .. } => None,
        }
    }

    pub fn with_sequence(&self, sequence: CommandSequence) -> Self {
        match self {
            Self::Preview {
                generation,
                source,
                paused,
                ..
            } => Self::Preview {
                sequence,
                generation: *generation,
                source: *source,
                paused: *paused,
            },
            Self::Rerun {
                generation,
                source,
                enable,
                ..
            } => Self::Rerun {
                sequence,
                generation: *generation,
                source: *source,
                enable: *enable,
            },
            Self::RecordingStart {
                generation,
                source,
                destination,
                ..
            } => Self::RecordingStart {
                sequence,
                generation: *generation,
                source: *source,
                destination: destination.clone(),
            },
            Self::RecordingStop {
                generation, source, ..
            } => Self::RecordingStop {
                sequence,
                generation: *generation,
                source: *source,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandRejection {
    InvalidGeneration,
    StaleGeneration {
        current: SessionGeneration,
        requested: SessionGeneration,
    },
    SessionNotRunning {
        lifecycle: SessionLifecycle,
    },
    SessionEnded,
    StaleSequence {
        last: u64,
        requested: u64,
    },
    AlreadyPending {
        command: ServiceCommand,
    },
    RecordingInvalidPhase {
        phase: RecordingPhase,
    },
    RecordingBusy {
        phase: RecordingPhase,
    },
    HardwareBlocked(HardwareDomain),
    HardwareAmbiguous(HardwareDomain),
    HardwareUnknown(HardwareDomain),
    PreparationRequired,
    PreparationFailed,
    ContextInvalidated(InvalidationCause),
    Recording(RecordingError),
}

impl CommandRejection {
    pub const fn code(&self) -> u32 {
        match self {
            Self::InvalidGeneration => 1,
            Self::StaleGeneration { .. } => 2,
            Self::SessionNotRunning { .. } => 3,
            Self::SessionEnded => 4,
            Self::StaleSequence { .. } => 5,
            Self::AlreadyPending { .. } => 6,
            Self::RecordingInvalidPhase { .. } => 7,
            Self::RecordingBusy { .. } => 8,
            Self::HardwareBlocked(_) => 9,
            Self::HardwareAmbiguous(_) => 10,
            Self::HardwareUnknown(_) => 11,
            Self::PreparationRequired => 12,
            Self::PreparationFailed => 13,
            Self::ContextInvalidated(_) => 14,
            Self::Recording(_) => 15,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CommandRequest, CommandSequence, CommandSource, ServiceCommand, SessionGeneration,
    };

    #[test]
    fn tool_names_round_trip_for_every_command() {
        for command in ServiceCommand::ALL {
            assert_eq!(
                ServiceCommand::from_tool_name(command.tool_name()),
                Some(command)
            );
        }
        assert_eq!(ServiceCommand::from_tool_name("start"), None);
        assert_eq!(ServiceCommand::from_tool_name("restart_recording"), None);
        assert_eq!(ServiceCommand::from_tool_name(""), None);
    }

    #[test]
    fn typed_request_derives_command_and_payload_without_conflicts() {
        let generation = SessionGeneration::new(7);
        let sequence = CommandSequence::new(3);
        let request = CommandRequest::Preview {
            sequence,
            generation,
            source: CommandSource::Ui,
            paused: true,
        };
        assert_eq!(request.command(), ServiceCommand::PausePreview);
        assert_eq!(request.destination(), None);
        let rerun = CommandRequest::Rerun {
            sequence,
            generation,
            source: CommandSource::Mcp,
            enable: false,
        };
        assert_eq!(rerun.command(), ServiceCommand::StopRerunStream);
        let recording = CommandRequest::RecordingStart {
            sequence,
            generation,
            source: CommandSource::Voice,
            destination: crate::recording::RecordingDestination::new("capture").unwrap(),
        };
        assert_eq!(recording.command(), ServiceCommand::StartRecording);
        assert_eq!(recording.destination().unwrap().as_str(), "capture");
        let rewound = request.with_sequence(CommandSequence::new(4));
        assert_eq!(rewound.sequence(), CommandSequence::new(4));
        assert_eq!(rewound.command(), ServiceCommand::PausePreview);
    }
}
