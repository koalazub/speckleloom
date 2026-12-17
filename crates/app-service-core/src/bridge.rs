use std::collections::VecDeque;
use std::fmt;

use crate::command::{CommandSource, ServiceCommand};
use crate::recording::RecordingDestination;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeIntentError {
    UnknownTool,
    UnexpectedDestination,
    InvalidDestination,
}

impl BridgeIntentError {
    pub const fn code(self) -> u32 {
        match self {
            Self::UnknownTool => 1,
            Self::UnexpectedDestination => 2,
            Self::InvalidDestination => 3,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::UnknownTool => "unknown_tool",
            Self::UnexpectedDestination => "unexpected_destination",
            Self::InvalidDestination => "invalid_destination",
        }
    }
}

impl fmt::Display for BridgeIntentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTool => formatter.write_str("unknown bridge tool"),
            Self::UnexpectedDestination => {
                formatter.write_str("recording destination is not accepted by this tool")
            }
            Self::InvalidDestination => formatter.write_str("recording destination is invalid"),
        }
    }
}

impl std::error::Error for BridgeIntentError {}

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
        match tool {
            "snapshot" | "get_snapshot" | "capture_snapshot" => {
                if destination.is_some() {
                    return Err(BridgeIntentError::UnexpectedDestination);
                }
                Ok(Self::Snapshot)
            }
            name => {
                let Some(command) = ServiceCommand::from_tool_name(name) else {
                    return Err(BridgeIntentError::UnknownTool);
                };
                if command == ServiceCommand::StartRecording {
                    let destination = match destination {
                        Some(value) => match RecordingDestination::new(value) {
                            Ok(destination) => Some(destination),
                            Err(_) => return Err(BridgeIntentError::InvalidDestination),
                        },
                        None => None,
                    };
                    Ok(Self::Command {
                        command,
                        destination,
                    })
                } else {
                    if destination.is_some() {
                        return Err(BridgeIntentError::UnexpectedDestination);
                    }
                    Ok(Self::Command {
                        command,
                        destination: None,
                    })
                }
            }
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
        BoundedCommandQueue, BridgeIntent, BridgeIntentError, BridgeQueuePolicy, QueueDecision,
        QueueRejection, VoiceIntent, bounded_display_transcript, normalize_transcript,
    };
    use crate::command::{CommandSource, ServiceCommand};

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
        assert_eq!(
            BridgeIntent::parse_tool_call("start_recording", Some(" ")),
            Err(BridgeIntentError::InvalidDestination)
        );
        assert_eq!(
            BridgeIntent::parse_tool_call("start_recording", Some("a\nb")),
            Err(BridgeIntentError::InvalidDestination)
        );
        assert_eq!(BridgeIntentError::UnknownTool.name(), "unknown_tool");
        assert_ne!(
            BridgeIntentError::UnknownTool.code(),
            BridgeIntentError::UnexpectedDestination.code()
        );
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
