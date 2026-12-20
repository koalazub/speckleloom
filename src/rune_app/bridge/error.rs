use std::fmt::{Display, Formatter};
use std::sync::Arc;

use app_service_core::bridge::QueueRejection;
use app_service_core::{
    BridgeIntentError, PreparationError, RecordingError, ServiceRejection, SettingsError,
    SettingsSaveError, SettingsStorageError,
};
use capture_protocol_core::ProtocolError;
use capture_protocol_core::recording_context::RecordingContextCodecError;
use native_instruments::InstrumentError;
use native_stream_types::recording_context::RecordingContextError;
use supervisor_core::FramingFault;

use super::discovery::DiscoveryError;
use super::event_job::EventJobError;
use super::replay::ReplayAnalysisError;
use super::rerun::RerunLinkError;
use super::voice::VoiceError;

#[derive(Debug)]
pub enum SupervisorError {
    AlreadyActive,
    NotActive,
    NotRunning {
        phase: super::supervisor::SupervisorPhase,
    },
    EmptyProgram,
    ControlQueueFull,
    ControlClosed,
    Thread {
        source: std::io::Error,
    },
    Spawn {
        source: std::io::Error,
    },
    Write {
        source: std::io::Error,
    },
    Read {
        source: std::io::Error,
    },
    Wait {
        source: std::io::Error,
    },
    Signal {
        source: std::io::Error,
    },
    InvalidLaunch {
        reason: &'static str,
    },
    Protocol {
        source: ProtocolError,
    },
    Framing {
        source: FramingFault,
    },
    RecordingContext {
        source: RecordingContextCodecError,
    },
    CommandEncoding {
        source: ProtocolError,
    },
    CleanupTimeout {
        pid: u32,
    },
}

impl Display for SupervisorError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyActive => formatter.write_str("capture is already active"),
            Self::NotActive => formatter.write_str("capture is not active"),
            Self::NotRunning { phase } => {
                write!(
                    formatter,
                    "capture is {} and not accepting commands",
                    phase.name()
                )
            }
            Self::EmptyProgram => formatter.write_str("capture worker program is empty"),
            Self::ControlQueueFull => formatter.write_str("capture command queue is full"),
            Self::ControlClosed => formatter.write_str("capture control is closed"),
            Self::Thread { source } => {
                write!(formatter, "could not start supervisor thread: {source}")
            }
            Self::Spawn { source } => write!(formatter, "could not start capture worker: {source}"),
            Self::Write { source } => {
                write!(formatter, "capture control pipe write failed: {source}")
            }
            Self::Read { source } => write!(formatter, "capture output read failed: {source}"),
            Self::Wait { source } => write!(formatter, "capture child wait failed: {source}"),
            Self::Signal { source } => {
                write!(formatter, "capture cleanup signal failed: {source}")
            }
            Self::InvalidLaunch { reason } => write!(formatter, "invalid capture launch: {reason}"),
            Self::Protocol { source } => write!(formatter, "capture protocol failure: {source}"),
            Self::Framing { source } => write!(formatter, "capture pipe framing failed: {source}"),
            Self::RecordingContext { source } => {
                write!(
                    formatter,
                    "recording start command encoding failed: {source}"
                )
            }
            Self::CommandEncoding { source } => {
                write!(formatter, "capture command encoding failed: {source}")
            }
            Self::CleanupTimeout { pid } => {
                write!(
                    formatter,
                    "capture worker {pid} did not exit after forced termination"
                )
            }
        }
    }
}

impl std::error::Error for SupervisorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Thread { source }
            | Self::Spawn { source }
            | Self::Write { source }
            | Self::Read { source }
            | Self::Wait { source }
            | Self::Signal { source } => Some(source),
            Self::Protocol { source } | Self::CommandEncoding { source } => Some(source),
            Self::Framing { source } => Some(source),
            Self::RecordingContext { source } => Some(source),
            Self::AlreadyActive
            | Self::NotActive
            | Self::NotRunning { .. }
            | Self::EmptyProgram
            | Self::ControlQueueFull
            | Self::ControlClosed
            | Self::InvalidLaunch { .. }
            | Self::CleanupTimeout { .. } => None,
        }
    }
}

#[derive(Debug)]
pub enum AgentBridgeError {
    EmptySocketPath,
    AlreadyRunning,
    QueueFull,
    Closed,
    FrameTooLarge {
        bytes: usize,
        limit: usize,
    },
    Io {
        operation: &'static str,
        source: std::io::Error,
    },
    Encode {
        source: serde_json::Error,
    },
}

impl Display for AgentBridgeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptySocketPath => formatter.write_str("agent bridge socket path is empty"),
            Self::AlreadyRunning => formatter.write_str("agent bridge is already running"),
            Self::QueueFull => formatter.write_str("agent bridge request queue is full"),
            Self::Closed => formatter.write_str("agent bridge is closed"),
            Self::FrameTooLarge { bytes, limit } => {
                write!(
                    formatter,
                    "agent bridge frame of {bytes} bytes exceeds limit {limit}"
                )
            }
            Self::Io { operation, source } => write!(formatter, "{operation} failed: {source}"),
            Self::Encode { source } => write!(formatter, "agent bridge encode failed: {source}"),
        }
    }
}

impl std::error::Error for AgentBridgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Encode { source } => Some(source),
            Self::EmptySocketPath
            | Self::AlreadyRunning
            | Self::QueueFull
            | Self::Closed
            | Self::FrameTooLarge { .. } => None,
        }
    }
}

#[derive(Debug)]
pub enum BridgeError {
    ShuttingDown { generation: u64 },
    ShutdownRejected,
    Supervisor(SupervisorError),
    Replay(ReplayAnalysisError),
    ReplayWire(crate::replay_analysis_wire::ReplayWireError),
    Discovery(DiscoveryError),
    EventJob(EventJobError),
    Agent(AgentBridgeError),
    Voice(VoiceError),
    Rerun(RerunLinkError),
    Settings(SettingsError),
    SettingsStorage(SettingsStorageError),
    SettingsSave(SettingsSaveError),
    SettingsQueueFull,
    SettingsClosed,
    SettingsWorker { source: std::io::Error },
    RecordingContextValidation { source: RecordingContextError },
    Recording(RecordingError),
    Preparation(PreparationError),
    BenchInstrument(InstrumentError),
    BridgeIntent(BridgeIntentError),
    BridgeQueue(QueueRejection),
    VoiceDisabled,
    Service(ServiceRejection),
    PreviewUnavailable,
    SourceBusyRecording,
    InvalidInput(&'static str),
    InternalFault(Arc<SupervisorError>),
}

impl Display for BridgeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ShuttingDown { generation } => {
                write!(formatter, "capture is closing (generation {generation})")
            }
            Self::ShutdownRejected => {
                formatter.write_str("shutdown cleanup did not finish in time")
            }
            Self::Supervisor(error) => error.fmt(formatter),
            Self::Replay(error) => error.fmt(formatter),
            Self::ReplayWire(error) => error.fmt(formatter),
            Self::Discovery(error) => error.fmt(formatter),
            Self::EventJob(error) => error.fmt(formatter),
            Self::Agent(error) => error.fmt(formatter),
            Self::Voice(error) => error.fmt(formatter),
            Self::Rerun(error) => error.fmt(formatter),
            Self::Settings(error) => error.fmt(formatter),
            Self::SettingsStorage(error) => error.fmt(formatter),
            Self::SettingsSave(error) => error.fmt(formatter),
            Self::SettingsQueueFull => formatter.write_str("settings persistence queue is full"),
            Self::SettingsClosed => formatter.write_str("settings persistence is closed"),
            Self::SettingsWorker { source } => {
                write!(formatter, "could not start settings worker: {source}")
            }
            Self::RecordingContextValidation { source } => {
                write!(formatter, "recording context is invalid: {source}")
            }
            Self::Recording(error) => error.fmt(formatter),
            Self::Preparation(error) => error.fmt(formatter),
            Self::BenchInstrument(error) => error.fmt(formatter),
            Self::BridgeIntent(error) => error.fmt(formatter),
            Self::BridgeQueue(error) => write!(formatter, "{}", error.message()),
            Self::VoiceDisabled => formatter.write_str("voice commands are disabled"),
            Self::Service(rejection) => {
                write!(
                    formatter,
                    "service rejected input: {}",
                    rejection.category()
                )
            }
            Self::PreviewUnavailable => formatter.write_str("preview status is not available yet"),
            Self::SourceBusyRecording => {
                formatter.write_str("stop recording before switching sources")
            }
            Self::InvalidInput(reason) => formatter.write_str(reason),
            Self::InternalFault(error) => error.as_ref().fmt(formatter),
        }
    }
}

impl std::error::Error for BridgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Supervisor(error) => Some(error),
            Self::Replay(error) => Some(error),
            Self::ReplayWire(error) => Some(error),
            Self::Discovery(error) => Some(error),
            Self::EventJob(error) => Some(error),
            Self::Agent(error) => Some(error),
            Self::Voice(error) => Some(error),
            Self::Rerun(error) => Some(error),
            Self::Settings(error) => Some(error),
            Self::SettingsStorage(error) => Some(error),
            Self::SettingsSave(error) => Some(error),
            Self::SettingsWorker { source } => Some(source),
            Self::RecordingContextValidation { source } => Some(source),
            Self::Recording(error) => Some(error),
            Self::Preparation(error) => Some(error),
            Self::BenchInstrument(error) => Some(error),
            Self::BridgeIntent(error) => Some(error),
            Self::InternalFault(error) => Some(error.as_ref()),
            Self::ShuttingDown { .. }
            | Self::ShutdownRejected
            | Self::SettingsQueueFull
            | Self::SettingsClosed
            | Self::BridgeQueue(_)
            | Self::VoiceDisabled
            | Self::Service(_)
            | Self::PreviewUnavailable
            | Self::SourceBusyRecording
            | Self::InvalidInput(_) => None,
        }
    }
}

impl From<SupervisorError> for BridgeError {
    fn from(error: SupervisorError) -> Self {
        Self::Supervisor(error)
    }
}

impl From<ReplayAnalysisError> for BridgeError {
    fn from(error: ReplayAnalysisError) -> Self {
        Self::Replay(error)
    }
}

impl From<crate::replay_analysis_wire::ReplayWireError> for BridgeError {
    fn from(error: crate::replay_analysis_wire::ReplayWireError) -> Self {
        Self::ReplayWire(error)
    }
}

impl From<DiscoveryError> for BridgeError {
    fn from(error: DiscoveryError) -> Self {
        Self::Discovery(error)
    }
}

impl From<EventJobError> for BridgeError {
    fn from(error: EventJobError) -> Self {
        Self::EventJob(error)
    }
}

impl From<AgentBridgeError> for BridgeError {
    fn from(error: AgentBridgeError) -> Self {
        Self::Agent(error)
    }
}

impl From<VoiceError> for BridgeError {
    fn from(error: VoiceError) -> Self {
        Self::Voice(error)
    }
}

impl From<InstrumentError> for BridgeError {
    fn from(error: InstrumentError) -> Self {
        Self::BenchInstrument(error)
    }
}

impl From<RerunLinkError> for BridgeError {
    fn from(error: RerunLinkError) -> Self {
        Self::Rerun(error)
    }
}
