use std::collections::VecDeque;

use crate::command::{CommandSource, ServiceCommand};
use crate::recording::{RecordingDestination, RecordingError};

pub const MAX_BRIDGE_QUEUE_COMMANDS: usize = 64;
const DISPLAY_TRANSCRIPT_MAX_CHARS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VoiceIntent {
    StartRecording,
    StopRecording,
    PausePreview,
    ResumePreview,
    StartRerunStream,
    StopRerunStream,
}

impl VoiceIntent {
    pub const ALL: [Self; 6] = [
        Self::StartRecording,
        Self::StopRecording,
        Self::PausePreview,
        Self::ResumePreview,
        Self::StartRerunStream,
        Self::StopRerunStream,
    ];

    pub const fn bridge_command(self) -> ServiceCommand {
        match self {
            Self::StartRecording => ServiceCommand::StartRecording,
            Self::StopRecording => ServiceCommand::StopRecording,
            Self::PausePreview => ServiceCommand::PausePreview,
            Self::ResumePreview => ServiceCommand::ResumePreview,
            Self::StartRerunStream => ServiceCommand::StartRerunStream,
            Self::StopRerunStream => ServiceCommand::StopRerunStream,
        }
    }

    pub const fn tool_name(self) -> &'static str {
        self.bridge_command().tool_name()
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::StartRecording => "start_recording",
            Self::StopRecording => "stop_recording",
            Self::PausePreview => "pause_preview",
            Self::ResumePreview => "resume_preview",
            Self::StartRerunStream => "start_rerun_stream",
            Self::StopRerunStream => "stop_rerun_stream",
        }
    }

    pub fn from_transcript(transcript: &str) -> Option<Self> {
        match normalize_transcript(transcript).as_str() {
            "start recording" | "begin recording" | "start the recording" => {
                Some(Self::StartRecording)
            }
            "stop recording" | "end recording" | "stop the recording" => Some(Self::StopRecording),
            "pause preview" | "pause the preview" => Some(Self::PausePreview),
            "resume preview" | "resume the preview" => Some(Self::ResumePreview),
            "start rerun" | "start rerun stream" => Some(Self::StartRerunStream),
            "stop rerun" | "stop rerun stream" => Some(Self::StopRerunStream),
            _ => None,
        }
    }
}

pub fn normalize_transcript(transcript: &str) -> String {
    let mut normalized = String::with_capacity(transcript.len());
    let mut pending_space = false;
    for character in transcript.chars() {
        if character.is_whitespace() {
            if !normalized.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            normalized.push(' ');
            pending_space = false;
        }
        normalized.extend(character.to_lowercase());
    }
    if let Some(rest) = normalized.strip_prefix("capture, ") {
        normalized = rest.to_string();
    } else if let Some(rest) = normalized.strip_prefix("capture ") {
        normalized = rest.to_string();
    }
    loop {
        let trimmed_len = normalized.trim_end().len();
        normalized.truncate(trimmed_len);
        if matches!(normalized.chars().last(), Some('.' | '!' | '?')) {
            normalized.pop();
            continue;
        }
        break;
    }
    normalized
}

pub fn bounded_display_transcript(transcript: &str) -> String {
    transcript
        .chars()
        .take(DISPLAY_TRANSCRIPT_MAX_CHARS)
        .collect()
}

const WRITE_TOOL_SUFFIX: &str = " Routes through the in-app supervisor gates; this server never opens hardware, writes files, or bypasses interlocks, and returns the supervisor outcome verbatim.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BridgeReadTool {
    Snapshot,
    Acquisition,
    Recording,
    Preview,
    Piezo,
    Discovery,
    Configuration,
    RecentDiagnostics,
    Replay,
    HotPixel,
}

impl BridgeReadTool {
    pub const ALL: [Self; 10] = [
        Self::Snapshot,
        Self::Acquisition,
        Self::Recording,
        Self::Preview,
        Self::Piezo,
        Self::Discovery,
        Self::Configuration,
        Self::RecentDiagnostics,
        Self::Replay,
        Self::HotPixel,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Snapshot => "get_app_snapshot",
            Self::Acquisition => "get_acquisition_diagnostics",
            Self::Recording => "get_recording_status",
            Self::Preview => "get_preview_status",
            Self::Piezo => "get_piezo_latest",
            Self::Discovery => "get_camera_discovery",
            Self::Configuration => "get_device_configuration",
            Self::RecentDiagnostics => "get_recent_diagnostics",
            Self::Replay => "get_replay_status",
            Self::HotPixel => "get_hot_pixel_status",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Snapshot => {
                "Full application snapshot envelope including generation and staleness metadata and every section; nulls are preserved and unknown values are never fabricated as zero."
            }
            Self::Acquisition => {
                "Acquisition diagnostics grouped by device identity and health, with units in field names; null means unknown."
            }
            Self::Recording => {
                "Recording state and health. A recording is finalized only after flush, MCAP finalization, sync and close complete; an accepted stop request is not yet finalized."
            }
            Self::Preview => "Preview state including pause state and latest frame sequence.",
            Self::Piezo => {
                "Latest piezo/contact sample as uncalibrated pin millivolts on the piezo device clock, not sensor aligned and not calibrated force or contact timing; null when no sample is available."
            }
            Self::Discovery => {
                "Cached camera discovery results only; this tool never opens hardware to search for cameras."
            }
            Self::Configuration => {
                "Device configuration with its origin; shadow values are locally retained state and are not hardware readback, and nulls mean unknown."
            }
            Self::RecentDiagnostics => {
                "Most recent typed diagnostics grouped by device, acquisition health, recording, preview and visualization."
            }
            Self::Replay => {
                "Replay and Rerun stream state for derived views; the MCAP event record remains authoritative."
            }
            Self::HotPixel => "Hot-pixel detection and mask status.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BridgeToolKind {
    Read(BridgeReadTool),
    Write(ServiceCommand),
}

impl BridgeToolKind {
    pub const ALL: [Self; 16] = [
        Self::Read(BridgeReadTool::Snapshot),
        Self::Read(BridgeReadTool::Acquisition),
        Self::Read(BridgeReadTool::Recording),
        Self::Read(BridgeReadTool::Preview),
        Self::Read(BridgeReadTool::Piezo),
        Self::Read(BridgeReadTool::Discovery),
        Self::Read(BridgeReadTool::Configuration),
        Self::Read(BridgeReadTool::RecentDiagnostics),
        Self::Read(BridgeReadTool::Replay),
        Self::Read(BridgeReadTool::HotPixel),
        Self::Write(ServiceCommand::PausePreview),
        Self::Write(ServiceCommand::ResumePreview),
        Self::Write(ServiceCommand::StartRerunStream),
        Self::Write(ServiceCommand::StopRerunStream),
        Self::Write(ServiceCommand::StartRecording),
        Self::Write(ServiceCommand::StopRecording),
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Read(tool) => tool.name(),
            Self::Write(command) => command.tool_name(),
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        if let Some(command) = ServiceCommand::from_tool_name(name) {
            return Some(Self::Write(command));
        }
        BridgeReadTool::from_name(name).map(Self::Read)
    }

    pub const fn read_only(self) -> bool {
        matches!(self, Self::Read(_))
    }

    pub const fn read_tool(self) -> Option<BridgeReadTool> {
        match self {
            Self::Read(tool) => Some(tool),
            Self::Write(_) => None,
        }
    }

    pub const fn command(self) -> Option<ServiceCommand> {
        match self {
            Self::Read(_) => None,
            Self::Write(command) => Some(command),
        }
    }

    const fn base_description(self) -> &'static str {
        match self {
            Self::Read(tool) => tool.description(),
            Self::Write(ServiceCommand::PausePreview) => {
                "Pause live preview rendering without stopping acquisition or recording."
            }
            Self::Write(ServiceCommand::ResumePreview) => {
                "Resume live preview rendering after pause_preview."
            }
            Self::Write(ServiceCommand::StartRerunStream) => "Start the derived Rerun stream view.",
            Self::Write(ServiceCommand::StopRerunStream) => "Stop the derived Rerun stream view.",
            Self::Write(ServiceCommand::StartRecording) => {
                "Start recording through the supervisor recording gate."
            }
            Self::Write(ServiceCommand::StopRecording) => {
                "Request recording stop; the recording is finalized only after flush, MCAP finalization, sync and close complete, as reported by get_recording_status."
            }
        }
    }

    pub fn description(self) -> String {
        let base = self.base_description();
        if self.read_only() {
            base.to_string()
        } else {
            format!("{base}{WRITE_TOOL_SUFFIX}")
        }
    }

    pub fn parse_call(
        self,
        destination: Option<&str>,
    ) -> Result<BridgeToolCall, BridgeIntentError> {
        match self {
            Self::Read(tool) => {
                if destination.is_some() {
                    return Err(BridgeIntentError::UnexpectedDestination);
                }
                Ok(BridgeToolCall::Read(tool))
            }
            Self::Write(ServiceCommand::StartRecording) => {
                let parsed_destination = match destination {
                    Some(value) => Some(
                        RecordingDestination::new(value)
                            .map_err(|source| BridgeIntentError::InvalidDestination { source })?,
                    ),
                    None => None,
                };
                Ok(BridgeToolCall::Command {
                    command: ServiceCommand::StartRecording,
                    destination: parsed_destination,
                })
            }
            Self::Write(command) => {
                if destination.is_some() {
                    return Err(BridgeIntentError::UnexpectedDestination);
                }
                Ok(BridgeToolCall::Command {
                    command,
                    destination: None,
                })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeToolCall {
    Read(BridgeReadTool),
    Command {
        command: ServiceCommand,
        destination: Option<RecordingDestination>,
    },
}

impl BridgeToolCall {
    pub fn parse(tool: &str, destination: Option<&str>) -> Result<Self, BridgeIntentError> {
        let kind = match tool {
            "snapshot" | "get_snapshot" | "capture_snapshot" => {
                BridgeToolKind::Read(BridgeReadTool::Snapshot)
            }
            name => BridgeToolKind::from_name(name).ok_or(BridgeIntentError::UnknownTool)?,
        };
        kind.parse_call(destination)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BridgeIntentError {
    #[error("unknown bridge tool")]
    UnknownTool,
    #[error("recording destination is not accepted by this tool")]
    UnexpectedDestination,
    #[error("recording destination is invalid: {source}")]
    InvalidDestination {
        #[source]
        source: RecordingError,
    },
}

impl BridgeIntentError {
    pub const fn code(&self) -> u32 {
        match self {
            Self::UnknownTool => 1,
            Self::UnexpectedDestination => 2,
            Self::InvalidDestination { .. } => 3,
        }
    }

    pub const fn name(&self) -> &'static str {
        match self {
            Self::UnknownTool => "unknown_tool",
            Self::UnexpectedDestination => "unexpected_destination",
            Self::InvalidDestination { .. } => "invalid_destination",
        }
    }

    pub const fn is_retryable(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeIntent {
    Snapshot,
    Command {
        command: ServiceCommand,
        destination: Option<RecordingDestination>,
    },
}

impl BridgeIntent {
    pub fn parse_tool_call(
        tool: &str,
        destination: Option<&str>,
    ) -> Result<Self, BridgeIntentError> {
        match BridgeToolCall::parse(tool, destination)? {
            BridgeToolCall::Read(_) => Ok(Self::Snapshot),
            BridgeToolCall::Command {
                command,
                destination: parsed_destination,
            } => Ok(Self::Command {
                command,
                destination: parsed_destination,
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueRejection {
    Closed,
    Full,
}

impl QueueRejection {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Closed => "bridge unavailable",
            Self::Full => "command queue full",
        }
    }

    pub const fn code(self) -> u32 {
        match self {
            Self::Closed => 1,
            Self::Full => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueDecision {
    Accept,
    Reject(QueueRejection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BridgeQueuePolicy {
    capacity: usize,
}

impl BridgeQueuePolicy {
    pub const fn new(capacity: usize) -> Self {
        Self {
            capacity: if capacity == 0 { 1 } else { capacity },
        }
    }

    pub const fn capacity(self) -> usize {
        self.capacity
    }

    pub fn admission(self, length: usize, closed: bool) -> QueueDecision {
        if closed {
            QueueDecision::Reject(QueueRejection::Closed)
        } else if length >= self.capacity {
            QueueDecision::Reject(QueueRejection::Full)
        } else {
            QueueDecision::Accept
        }
    }

    pub const fn close_message(self) -> &'static str {
        "bridge stopped"
    }
}

impl Default for BridgeQueuePolicy {
    fn default() -> Self {
        Self::new(MAX_BRIDGE_QUEUE_COMMANDS)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedCommand {
    pub command: ServiceCommand,
    pub source: CommandSource,
    pub destination: Option<RecordingDestination>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedCommandQueue {
    policy: BridgeQueuePolicy,
    entries: VecDeque<QueuedCommand>,
    closed: bool,
}

impl BoundedCommandQueue {
    pub fn new(policy: BridgeQueuePolicy) -> Self {
        Self {
            policy,
            entries: VecDeque::with_capacity(policy.capacity()),
            closed: false,
        }
    }

    pub fn policy(&self) -> BridgeQueuePolicy {
        self.policy
    }

    pub fn enqueue(
        &mut self,
        command: ServiceCommand,
        source: CommandSource,
        destination: Option<RecordingDestination>,
    ) -> Result<(), QueueRejection> {
        match self.policy.admission(self.entries.len(), self.closed) {
            QueueDecision::Accept => {
                self.entries.push_back(QueuedCommand {
                    command,
                    source,
                    destination,
                });
                Ok(())
            }
            QueueDecision::Reject(rejection) => Err(rejection),
        }
    }

    pub fn pop(&mut self) -> Option<QueuedCommand> {
        self.entries.pop_front()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn close(&mut self) -> Vec<QueuedCommand> {
        if self.closed {
            return Vec::new();
        }
        self.closed = true;
        self.entries.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BoundedCommandQueue, BridgeIntent, BridgeIntentError, BridgeQueuePolicy, BridgeReadTool,
        BridgeToolCall, BridgeToolKind, QueueDecision, QueueRejection, VoiceIntent,
        bounded_display_transcript, normalize_transcript,
    };
    use crate::command::{CommandSource, ServiceCommand};
    use crate::recording::RecordingError;

    #[test]
    fn voice_matcher_accepts_exact_phrases_and_rejects_extra_speech() {
        let expected = [
            (VoiceIntent::StartRecording, "start recording"),
            (VoiceIntent::StartRecording, "begin recording"),
            (VoiceIntent::StartRecording, "start the recording"),
            (VoiceIntent::StopRecording, "stop recording"),
            (VoiceIntent::StopRecording, "end recording"),
            (VoiceIntent::StopRecording, "stop the recording"),
            (VoiceIntent::PausePreview, "pause preview"),
            (VoiceIntent::PausePreview, "pause the preview"),
            (VoiceIntent::ResumePreview, "resume preview"),
            (VoiceIntent::ResumePreview, "resume the preview"),
            (VoiceIntent::StartRerunStream, "start rerun"),
            (VoiceIntent::StartRerunStream, "start rerun stream"),
            (VoiceIntent::StopRerunStream, "stop rerun"),
            (VoiceIntent::StopRerunStream, "stop rerun stream"),
        ];
        for (intent, phrase) in expected {
            assert_eq!(
                VoiceIntent::from_transcript(phrase),
                Some(intent),
                "{phrase}"
            );
        }
        assert_eq!(
            VoiceIntent::from_transcript("  START   RECORDING!  "),
            Some(VoiceIntent::StartRecording)
        );
        assert_eq!(
            VoiceIntent::from_transcript("Capture, stop recording"),
            Some(VoiceIntent::StopRecording)
        );
        assert_eq!(
            VoiceIntent::from_transcript("capture,  pause preview??"),
            Some(VoiceIntent::PausePreview)
        );
        assert_eq!(
            VoiceIntent::from_transcript("CAPTURE RESUME THE PREVIEW."),
            Some(VoiceIntent::ResumePreview)
        );
        for transcript in [
            "",
            "   ",
            "...",
            "please start recording when the sensor is ready",
            "start recording now",
            "restart recording",
            "start",
            "recording",
            "begin playback",
            "capture capture start recording",
        ] {
            assert_eq!(
                VoiceIntent::from_transcript(transcript),
                None,
                "{transcript}"
            );
        }
        assert_eq!(
            normalize_transcript("  Capture,   START\tTHE  Recording!! "),
            "start the recording"
        );
        assert_eq!(normalize_transcript("stop recording !"), "stop recording");
        let long = "a".repeat(250);
        assert_eq!(bounded_display_transcript(&long).chars().count(), 200);
        for intent in VoiceIntent::ALL {
            assert_eq!(intent.tool_name(), intent.bridge_command().tool_name());
            assert_eq!(
                ServiceCommand::from_tool_name(intent.tool_name()),
                Some(intent.bridge_command())
            );
        }
    }

    #[test]
    fn bridge_tool_call_parsing_is_typed_and_rejects_malformed_intents() {
        assert_eq!(
            BridgeIntent::parse_tool_call("snapshot", None),
            Ok(BridgeIntent::Snapshot)
        );
        assert_eq!(
            BridgeIntent::parse_tool_call("pause_preview", None),
            Ok(BridgeIntent::Command {
                command: ServiceCommand::PausePreview,
                destination: None,
            })
        );
        let expected = BridgeIntent::Command {
            command: ServiceCommand::StartRecording,
            destination: None,
        };
        assert_eq!(
            BridgeIntent::parse_tool_call("start_recording", None),
            Ok(expected)
        );
        let destination =
            BridgeIntent::parse_tool_call("start_recording", Some(" trial/a ")).unwrap();
        assert_eq!(
            destination,
            BridgeIntent::Command {
                command: ServiceCommand::StartRecording,
                destination: Some(crate::recording::RecordingDestination::new("trial/a").unwrap()),
            }
        );
        assert_eq!(
            BridgeIntent::parse_tool_call("unknown_tool", None),
            Err(BridgeIntentError::UnknownTool)
        );
        assert_eq!(
            BridgeIntent::parse_tool_call("snapshot", Some("x")),
            Err(BridgeIntentError::UnexpectedDestination)
        );
        assert_eq!(
            BridgeIntent::parse_tool_call("stop_recording", Some("x")),
            Err(BridgeIntentError::UnexpectedDestination)
        );
        assert!(matches!(
            BridgeIntent::parse_tool_call("start_recording", Some(" ")),
            Err(BridgeIntentError::InvalidDestination {
                source: RecordingError::EmptyDestination
            })
        ));
        assert!(matches!(
            BridgeIntent::parse_tool_call("start_recording", Some("a\nb")),
            Err(BridgeIntentError::InvalidDestination {
                source: RecordingError::InvalidDestination
            })
        ));
        assert_eq!(BridgeIntentError::UnknownTool.name(), "unknown_tool");
        assert_ne!(
            BridgeIntentError::UnknownTool.code(),
            BridgeIntentError::UnexpectedDestination.code()
        );
    }

    #[test]
    fn bridge_tool_catalog_round_trips_every_tool_and_preserves_description_policy() {
        let expected_names = [
            "get_app_snapshot",
            "get_acquisition_diagnostics",
            "get_recording_status",
            "get_preview_status",
            "get_piezo_latest",
            "get_camera_discovery",
            "get_device_configuration",
            "get_recent_diagnostics",
            "get_replay_status",
            "get_hot_pixel_status",
            "pause_preview",
            "resume_preview",
            "start_rerun_stream",
            "stop_rerun_stream",
            "start_recording",
            "stop_recording",
        ];
        assert_eq!(BridgeToolKind::ALL.map(|kind| kind.name()), expected_names);
        let mut names = std::collections::BTreeSet::new();
        for kind in BridgeToolKind::ALL {
            let name = kind.name();
            assert!(names.insert(name), "duplicate tool name {name}");
            assert_eq!(BridgeToolKind::from_name(name), Some(kind));
            assert_eq!(kind.read_only(), matches!(kind, BridgeToolKind::Read(_)));
            let description = kind.description();
            assert!(!description.is_empty());
            if kind.read_only() {
                assert!(kind.read_tool().is_some());
                assert_eq!(kind.command(), None);
            } else {
                assert_eq!(kind.read_tool(), None);
                assert!(kind.command().is_some());
                assert!(description.contains("supervisor gates"));
                assert!(description.contains("never opens hardware"));
            }
        }
        assert_eq!(BridgeToolKind::ALL.len(), 16);
        assert_eq!(BridgeReadTool::ALL.len(), 10);
        for read_tool in BridgeReadTool::ALL {
            assert_eq!(BridgeReadTool::from_name(read_tool.name()), Some(read_tool));
            assert_eq!(
                BridgeToolKind::from_name(read_tool.name()),
                Some(BridgeToolKind::Read(read_tool))
            );
        }
        for command in ServiceCommand::ALL {
            assert_eq!(
                BridgeToolKind::from_name(command.tool_name()),
                Some(BridgeToolKind::Write(command))
            );
        }
        assert_eq!(BridgeToolKind::from_name("unknown"), None);
        assert_eq!(BridgeReadTool::from_name("unknown"), None);
        let piezo = BridgeReadTool::Piezo.description();
        assert!(piezo.contains("uncalibrated pin millivolts"));
        assert!(piezo.contains("not calibrated force or contact timing"));
        let configuration = BridgeReadTool::Configuration.description();
        assert!(configuration.contains("shadow values"));
        assert!(configuration.contains("not hardware readback"));
        let recording = BridgeReadTool::Recording.description();
        assert!(recording.contains("finalized only after"));
        assert!(recording.contains("flush"));
        let stop_recording = BridgeToolKind::Write(ServiceCommand::StopRecording).description();
        assert!(stop_recording.contains("finalized only after"));
        assert!(stop_recording.contains("get_recording_status"));
    }

    #[test]
    fn bridge_tool_call_parsing_covers_every_tool_and_malformed_arguments() {
        for read_tool in BridgeReadTool::ALL {
            assert_eq!(
                BridgeToolCall::parse(read_tool.name(), None),
                Ok(BridgeToolCall::Read(read_tool))
            );
            assert_eq!(
                BridgeToolCall::parse(read_tool.name(), Some("trial")),
                Err(BridgeIntentError::UnexpectedDestination)
            );
            assert_eq!(
                BridgeIntent::parse_tool_call(read_tool.name(), None),
                Ok(BridgeIntent::Snapshot)
            );
            assert_eq!(
                BridgeIntent::parse_tool_call(read_tool.name(), Some("trial")),
                Err(BridgeIntentError::UnexpectedDestination)
            );
        }
        for alias in ["snapshot", "get_snapshot", "capture_snapshot"] {
            assert_eq!(
                BridgeToolCall::parse(alias, None),
                Ok(BridgeToolCall::Read(BridgeReadTool::Snapshot))
            );
            assert_eq!(
                BridgeToolCall::parse(alias, Some("trial")),
                Err(BridgeIntentError::UnexpectedDestination)
            );
        }
        for command in ServiceCommand::ALL {
            assert_eq!(
                BridgeToolCall::parse(command.tool_name(), None),
                Ok(BridgeToolCall::Command {
                    command,
                    destination: None,
                })
            );
            assert_eq!(
                BridgeIntent::parse_tool_call(command.tool_name(), None),
                Ok(BridgeIntent::Command {
                    command,
                    destination: None,
                })
            );
            if command == ServiceCommand::StartRecording {
                assert_eq!(
                    BridgeToolCall::parse(command.tool_name(), Some(" trial/a ")),
                    Ok(BridgeToolCall::Command {
                        command,
                        destination: Some(
                            crate::recording::RecordingDestination::new("trial/a").unwrap()
                        ),
                    })
                );
                assert!(matches!(
                    BridgeToolCall::parse(command.tool_name(), Some(" ")),
                    Err(BridgeIntentError::InvalidDestination {
                        source: RecordingError::EmptyDestination
                    })
                ));
                assert!(matches!(
                    BridgeToolCall::parse(command.tool_name(), Some("a\nb")),
                    Err(BridgeIntentError::InvalidDestination {
                        source: RecordingError::InvalidDestination
                    })
                ));
                assert!(matches!(
                    BridgeIntent::parse_tool_call(command.tool_name(), Some("a\nb")),
                    Err(BridgeIntentError::InvalidDestination {
                        source: RecordingError::InvalidDestination
                    })
                ));
            } else {
                assert_eq!(
                    BridgeToolCall::parse(command.tool_name(), Some("trial")),
                    Err(BridgeIntentError::UnexpectedDestination)
                );
                assert_eq!(
                    BridgeIntent::parse_tool_call(command.tool_name(), Some("trial")),
                    Err(BridgeIntentError::UnexpectedDestination)
                );
            }
        }
        for tool in [
            "",
            "unknown_tool",
            "restart_recording",
            "start",
            "get_app_snapshot ",
        ] {
            assert_eq!(
                BridgeToolCall::parse(tool, None),
                Err(BridgeIntentError::UnknownTool),
                "{tool}"
            );
            assert_eq!(
                BridgeIntent::parse_tool_call(tool, None),
                Err(BridgeIntentError::UnknownTool),
                "{tool}"
            );
        }
    }

    #[test]
    fn voice_agent_and_bridge_catalog_share_commands() {
        let mut voice_commands = VoiceIntent::ALL.map(|intent| intent.bridge_command());
        voice_commands.sort_by_key(|command| command.code());
        assert_eq!(voice_commands, ServiceCommand::ALL);
        for intent in VoiceIntent::ALL {
            let command = intent.bridge_command();
            assert_eq!(
                BridgeToolKind::from_name(intent.tool_name()),
                Some(BridgeToolKind::Write(command))
            );
            assert_eq!(
                BridgeToolCall::parse(intent.tool_name(), None),
                Ok(BridgeToolCall::Command {
                    command,
                    destination: None,
                })
            );
            assert_eq!(
                BridgeIntent::parse_tool_call(intent.tool_name(), None),
                Ok(BridgeIntent::Command {
                    command,
                    destination: None,
                })
            );
        }
    }

    #[test]
    fn bounded_queue_enforces_capacity_and_closed_state() {
        let policy = BridgeQueuePolicy::new(2);
        assert_eq!(policy.capacity(), 2);
        assert_eq!(policy.admission(0, false), QueueDecision::Accept);
        assert_eq!(
            policy.admission(2, false),
            QueueDecision::Reject(QueueRejection::Full)
        );
        assert_eq!(
            policy.admission(0, true),
            QueueDecision::Reject(QueueRejection::Closed)
        );
        assert_eq!(QueueRejection::Full.message(), "command queue full");
        assert_eq!(QueueRejection::Closed.message(), "bridge unavailable");
        assert_eq!(BridgeQueuePolicy::new(0).capacity(), 1);
        let mut queue = BoundedCommandQueue::new(policy);
        queue
            .enqueue(ServiceCommand::PausePreview, CommandSource::Mcp, None)
            .unwrap();
        queue
            .enqueue(ServiceCommand::ResumePreview, CommandSource::Voice, None)
            .unwrap();
        assert_eq!(
            queue.enqueue(ServiceCommand::StopRecording, CommandSource::Mcp, None),
            Err(QueueRejection::Full)
        );
        let first = queue.pop().unwrap();
        assert_eq!(first.command, ServiceCommand::PausePreview);
        assert_eq!(first.source, CommandSource::Mcp);
        assert_eq!(first.destination, None);
        queue
            .enqueue(ServiceCommand::StopRecording, CommandSource::Mcp, None)
            .unwrap();
        let drained = queue.close();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].source, CommandSource::Voice);
        assert!(queue.is_closed());
        assert!(queue.pop().is_none());
        assert_eq!(
            queue.enqueue(ServiceCommand::PausePreview, CommandSource::Ui, None),
            Err(QueueRejection::Closed)
        );
        assert!(queue.close().is_empty());
    }
}
