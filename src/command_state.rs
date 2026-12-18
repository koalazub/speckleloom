mod observation;
pub(crate) mod recording_destination;
mod supervisor;

use crate::{capture_protocol, capture_protocol::Source};
use std::fmt;

use capture_protocol::wire::{RecordingOutcome, RecordingPhase, VisualizationPhase};
use observation::{SessionLifecycle, SessionObservation};
use recording_destination::recording_destination_matches;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandTransitionError {
    AlreadyPending,
    InvalidPhase,
    NotAttached,
    SessionEnded,
}

impl fmt::Display for CommandTransitionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyPending => formatter.write_str("the command is already pending"),
            Self::InvalidPhase => {
                formatter.write_str("the command is invalid in the current phase")
            }
            Self::NotAttached => formatter.write_str("no worker session is attached"),
            Self::SessionEnded => formatter.write_str("the worker session has ended"),
        }
    }
}

impl std::error::Error for CommandTransitionError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandDeliveryCause {
    Closed,
    TimedOut,
    Failure(String),
}

impl CommandDeliveryCause {
    pub fn from_control_error(error: &std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::BrokenPipe => Self::Closed,
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => Self::TimedOut,
            _ => Self::Failure(error.to_string()),
        }
    }
}

impl fmt::Display for CommandDeliveryCause {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => formatter.write_str("the worker control pipe is closed"),
            Self::TimedOut => formatter.write_str("the worker control pipe timed out"),
            Self::Failure(reason) => formatter.write_str(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlDeliveryFailure {
    pub command: capture_protocol::UiCommand,
    pub cause: CommandDeliveryCause,
}

impl ControlDeliveryFailure {
    pub fn new(command: capture_protocol::UiCommand, error: &std::io::Error) -> Self {
        Self {
            command,
            cause: CommandDeliveryCause::from_control_error(error),
        }
    }
}

#[cfg(test)]
use app_service_core::ServiceStateView;
use app_service_core::{
    AppService, CommandRejection, CommandRequest, CommandSequence, CommandSource,
    FrozenRecordingContext, HardwareObservation, Notice, NoticeCode, NoticeSurface, RecordingError,
    ServiceEffect, ServiceInput, ServiceRejection, ServiceResult, ServiceSource,
    SessionGeneration as CoreSessionGeneration, SessionLifecycle as CoreSessionLifecycle,
};
pub use app_service_core::{NoticeSeverity, NoticeTopic};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandProblem {
    pub severity: NoticeSeverity,
    pub topic: NoticeTopic,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CriticalError {
    topic: NoticeTopic,
    message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandNotice {
    notice: Notice,
}

impl CommandNotice {
    fn progress(topic: NoticeTopic, text: impl Into<String>) -> Self {
        Self::new(topic, text, NoticeSeverity::Progress)
    }

    fn warning(topic: NoticeTopic, text: impl Into<String>) -> Self {
        Self::new(topic, text, NoticeSeverity::Warning)
    }

    fn failure(topic: NoticeTopic, text: impl Into<String>) -> Self {
        Self::new(topic, text, NoticeSeverity::Failure)
    }

    fn new(topic: NoticeTopic, text: impl Into<String>, severity: NoticeSeverity) -> Self {
        let code = match severity {
            NoticeSeverity::Progress => NoticeCode::CommandPending,
            NoticeSeverity::Warning => NoticeCode::CommandRejected,
            NoticeSeverity::Failure => match topic {
                NoticeTopic::Recording => NoticeCode::RecordingFailed,
                NoticeTopic::Session => NoticeCode::SessionRejected,
                NoticeTopic::Preview | NoticeTopic::Rerun => NoticeCode::CommandRejected,
            },
        };
        Self {
            notice: Notice::new(severity, topic, code, text),
        }
    }

    fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.notice = self.notice.with_detail(detail);
        self
    }

    fn text(&self) -> &str {
        &self.notice.message
    }

    fn severity(&self) -> NoticeSeverity {
        self.notice.severity
    }

    fn alert(&self) -> &str {
        self.notice
            .detail
            .as_deref()
            .unwrap_or(&self.notice.message)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum CommandStatus {
    #[default]
    Clear,
    Notice(CommandNotice),
    Critical(CriticalError),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PreviewReading {
    #[default]
    Unreported,
    Paused,
    Resumed,
}

impl PreviewReading {
    fn paused(self) -> Option<bool> {
        match self {
            Self::Unreported => None,
            Self::Paused => Some(true),
            Self::Resumed => Some(false),
        }
    }

    fn from_paused(paused: bool) -> Self {
        if paused { Self::Paused } else { Self::Resumed }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewTarget {
    Pause,
    Resume,
}

impl PreviewTarget {
    fn from_paused(paused: bool) -> Self {
        if paused { Self::Pause } else { Self::Resume }
    }

    fn paused(self) -> bool {
        matches!(self, Self::Pause)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewCommand {
    Reported(PreviewReading),
    Requested {
        target: PreviewTarget,
        applied: PreviewReading,
        after_sequence: CommandSequence,
    },
}

impl Default for PreviewCommand {
    fn default() -> Self {
        Self::Reported(PreviewReading::Unreported)
    }
}

impl PreviewCommand {
    fn paused(self) -> Option<bool> {
        match self {
            Self::Reported(reading) => reading.paused(),
            Self::Requested { applied, .. } => applied.paused(),
        }
    }

    fn pending(self) -> bool {
        matches!(self, Self::Requested { .. })
    }

    fn reading(self) -> PreviewReading {
        match self {
            Self::Reported(reading) => reading,
            Self::Requested { applied, .. } => applied,
        }
    }

    fn request(
        self,
        paused: bool,
        sequence: CommandSequence,
    ) -> Result<Self, CommandTransitionError> {
        if self.pending() {
            return Err(CommandTransitionError::AlreadyPending);
        }
        Ok(Self::Requested {
            target: PreviewTarget::from_paused(paused),
            applied: self.reading(),
            after_sequence: sequence,
        })
    }

    fn reject(self) -> Self {
        match self {
            Self::Requested { applied, .. } => Self::Reported(applied),
            Self::Reported(_) => self,
        }
    }

    fn confirmed(self, paused: bool, sequence: CommandSequence) -> (Self, bool) {
        match self {
            Self::Requested {
                target,
                after_sequence,
                ..
            } if sequence > after_sequence && target.paused() == paused => {
                (Self::Reported(PreviewReading::from_paused(paused)), true)
            }
            Self::Requested {
                target,
                after_sequence,
                ..
            } => (
                Self::Requested {
                    target,
                    applied: PreviewReading::from_paused(paused),
                    after_sequence,
                },
                false,
            ),
            Self::Reported(_) => (Self::Reported(PreviewReading::from_paused(paused)), false),
        }
    }

    fn cancel_pending(self) -> (Self, bool) {
        match self {
            Self::Requested { applied, .. } => (Self::Reported(applied), true),
            Self::Reported(_) => (self, false),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordingReport {
    phase: RecordingPhase,
    outcome: RecordingOutcome,
    path: Option<String>,
}

impl RecordingReport {
    fn active(&self) -> bool {
        matches!(
            self.phase,
            RecordingPhase::Starting | RecordingPhase::Recording | RecordingPhase::Flushing
        )
    }

    fn retryable(&self) -> bool {
        self.phase == RecordingPhase::Failed && self.outcome == RecordingOutcome::Rejected
    }

    fn startable(&self) -> bool {
        matches!(self.phase, RecordingPhase::Idle | RecordingPhase::Completed) || self.retryable()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum RecordingBaseline {
    #[default]
    Unreported,
    Reported(RecordingReport),
}

impl RecordingBaseline {
    fn report(&self) -> Option<&RecordingReport> {
        match self {
            Self::Unreported => None,
            Self::Reported(report) => Some(report),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecordingRequest {
    Start {
        path: String,
        after_sequence: CommandSequence,
    },
    Stop {
        path: String,
        after_sequence: CommandSequence,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecordingCommand {
    Settled(RecordingBaseline),
    Pending {
        request: RecordingRequest,
        prior: RecordingBaseline,
    },
}

impl Default for RecordingCommand {
    fn default() -> Self {
        Self::Settled(RecordingBaseline::Unreported)
    }
}

impl RecordingCommand {
    fn report(&self) -> Option<&RecordingReport> {
        let baseline = match self {
            Self::Settled(baseline) => baseline,
            Self::Pending { prior, .. } => prior,
        };
        baseline.report()
    }

    fn phase(&self) -> Option<RecordingPhase> {
        self.report().map(|report| report.phase)
    }

    fn path(&self) -> Option<&str> {
        self.report().and_then(|report| report.path.as_deref())
    }

    fn pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    fn baseline(&self) -> RecordingBaseline {
        match self {
            Self::Settled(baseline) => baseline.clone(),
            Self::Pending { prior, .. } => prior.clone(),
        }
    }

    fn request_start(
        &self,
        path: String,
        sequence: CommandSequence,
    ) -> Result<Self, CommandTransitionError> {
        if self.pending() {
            return Err(CommandTransitionError::AlreadyPending);
        }
        if self.report().is_some_and(|report| !report.startable()) {
            return Err(CommandTransitionError::InvalidPhase);
        }
        Ok(Self::Pending {
            request: RecordingRequest::Start {
                path,
                after_sequence: sequence,
            },
            prior: self.baseline(),
        })
    }

    fn request_stop(
        &self,
        path: String,
        sequence: CommandSequence,
    ) -> Result<Self, CommandTransitionError> {
        if self.pending() {
            return Err(CommandTransitionError::AlreadyPending);
        }
        if self.phase() != Some(RecordingPhase::Recording) {
            return Err(CommandTransitionError::InvalidPhase);
        }
        Ok(Self::Pending {
            request: RecordingRequest::Stop {
                path,
                after_sequence: sequence,
            },
            prior: self.baseline(),
        })
    }

    fn reject(&self) -> Self {
        match self {
            Self::Pending { prior, .. } => Self::Settled(prior.clone()),
            Self::Settled(_) => self.clone(),
        }
    }

    fn observe(
        self,
        report: RecordingReport,
        finalized: bool,
        error: Option<&str>,
        sequence: CommandSequence,
    ) -> (Self, Option<CommandNotice>) {
        let record_path = report.path.clone();
        let matched = |path: &str, after_sequence: CommandSequence| {
            recording_destination_matches(record_path.as_deref(), path) && sequence > after_sequence
        };
        match self {
            Self::Pending {
                request:
                    RecordingRequest::Start {
                        path,
                        after_sequence,
                    },
                ..
            } if matched(&path, after_sequence) => match report.phase {
                RecordingPhase::Recording => (
                    Self::Settled(RecordingBaseline::Reported(report)),
                    Some(CommandNotice::progress(
                        NoticeTopic::Recording,
                        format!("Recording to {path}."),
                    )),
                ),
                RecordingPhase::Failed if report.outcome == RecordingOutcome::Rejected => {
                    let reason = error.unwrap_or("the worker rejected the request without details");
                    let notice = CommandNotice::failure(
                        NoticeTopic::Recording,
                        format!("Could not start recording at {path}: {reason}"),
                    )
                    .with_detail(reason);
                    (
                        Self::Settled(RecordingBaseline::Reported(report)),
                        Some(notice),
                    )
                }
                RecordingPhase::Failed => {
                    let reason = error.unwrap_or("the worker reported failure without details");
                    let notice = CommandNotice::failure(
                        NoticeTopic::Recording,
                        format!("Could not start recording at {path}: {reason}"),
                    )
                    .with_detail(reason);
                    (
                        Self::Settled(RecordingBaseline::Reported(report)),
                        Some(notice),
                    )
                }
                RecordingPhase::Idle if !finalized => {
                    if let Some(reason) = error.filter(|reason| !reason.trim().is_empty()) {
                        let notice = CommandNotice::failure(
                            NoticeTopic::Recording,
                            format!("Could not start recording at {path}: {reason}"),
                        )
                        .with_detail(reason);
                        (
                            Self::Settled(RecordingBaseline::Reported(report)),
                            Some(notice),
                        )
                    } else {
                        (
                            Self::Pending {
                                request: RecordingRequest::Start {
                                    path,
                                    after_sequence,
                                },
                                prior: RecordingBaseline::Reported(report),
                            },
                            None,
                        )
                    }
                }
                _ => (
                    Self::Pending {
                        request: RecordingRequest::Start {
                            path,
                            after_sequence,
                        },
                        prior: RecordingBaseline::Reported(report),
                    },
                    None,
                ),
            },
            Self::Pending {
                request:
                    RecordingRequest::Start {
                        path,
                        after_sequence,
                    },
                ..
            } => (
                Self::Pending {
                    request: RecordingRequest::Start {
                        path,
                        after_sequence,
                    },
                    prior: RecordingBaseline::Reported(report),
                },
                None,
            ),
            Self::Pending {
                request:
                    RecordingRequest::Stop {
                        path,
                        after_sequence,
                    },
                ..
            } if matched(&path, after_sequence) => {
                if finalized
                    && matches!(
                        report.phase,
                        RecordingPhase::Idle | RecordingPhase::Completed
                    )
                {
                    (
                        Self::Settled(RecordingBaseline::Reported(report)),
                        Some(CommandNotice::progress(
                            NoticeTopic::Recording,
                            format!("Recording saved: {path}"),
                        )),
                    )
                } else if report.phase == RecordingPhase::Failed {
                    let reason = error.unwrap_or("the worker reported failure without details");
                    let notice = CommandNotice::failure(
                        NoticeTopic::Recording,
                        format!("Could not save recording at {path}: {reason}"),
                    )
                    .with_detail(reason);
                    (
                        Self::Settled(RecordingBaseline::Reported(report)),
                        Some(notice),
                    )
                } else {
                    (
                        Self::Pending {
                            request: RecordingRequest::Stop {
                                path,
                                after_sequence,
                            },
                            prior: RecordingBaseline::Reported(report),
                        },
                        None,
                    )
                }
            }
            Self::Pending {
                request:
                    RecordingRequest::Stop {
                        path,
                        after_sequence,
                    },
                ..
            } => (
                Self::Pending {
                    request: RecordingRequest::Stop {
                        path,
                        after_sequence,
                    },
                    prior: RecordingBaseline::Reported(report),
                },
                None,
            ),
            Self::Settled(_) => (Self::Settled(RecordingBaseline::Reported(report)), None),
        }
    }

    fn cancel_pending(&self) -> (Self, bool) {
        match self {
            Self::Pending { prior, .. } => (Self::Settled(prior.clone()), true),
            Self::Settled(_) => (self.clone(), false),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RerunTarget {
    Connect,
    Disconnect,
}

impl RerunTarget {
    fn from_connected(connected: bool) -> Self {
        if connected {
            Self::Connect
        } else {
            Self::Disconnect
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RerunReading {
    #[default]
    Unreported,
    Reported(VisualizationPhase),
}

impl RerunReading {
    fn phase(self) -> Option<VisualizationPhase> {
        match self {
            Self::Unreported => None,
            Self::Reported(phase) => Some(phase),
        }
    }

    fn from_phase(phase: VisualizationPhase) -> Self {
        Self::Reported(phase)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RerunCommand {
    Settled(RerunReading),
    Requested {
        target: RerunTarget,
        observed: RerunReading,
        after_sequence: CommandSequence,
    },
}

impl Default for RerunCommand {
    fn default() -> Self {
        Self::Settled(RerunReading::Unreported)
    }
}

impl RerunCommand {
    fn phase(self) -> Option<VisualizationPhase> {
        match self {
            Self::Settled(reading) => reading.phase(),
            Self::Requested { observed, .. } => observed.phase(),
        }
    }

    fn pending(self) -> bool {
        matches!(self, Self::Requested { .. })
    }

    fn request(
        self,
        connected: bool,
        sequence: CommandSequence,
    ) -> Result<Self, CommandTransitionError> {
        if self.pending() {
            return Err(CommandTransitionError::AlreadyPending);
        }
        let target = RerunTarget::from_connected(connected);
        let valid = matches!(
            (target, self.phase()),
            (
                RerunTarget::Connect,
                None | Some(VisualizationPhase::Disabled | VisualizationPhase::Failed)
            ) | (
                RerunTarget::Disconnect,
                Some(VisualizationPhase::Connecting | VisualizationPhase::Connected)
            )
        );
        if !valid {
            return Err(CommandTransitionError::InvalidPhase);
        }
        let reading = match self {
            Self::Settled(reading) => reading,
            Self::Requested { observed, .. } => observed,
        };
        Ok(Self::Requested {
            target,
            observed: reading,
            after_sequence: sequence,
        })
    }

    fn reject(self) -> Self {
        match self {
            Self::Requested { observed, .. } => Self::Settled(observed),
            Self::Settled(_) => self,
        }
    }

    fn observe(
        self,
        phase: VisualizationPhase,
        sequence: CommandSequence,
        error: Option<&str>,
    ) -> (Self, Option<CommandNotice>, Option<String>) {
        let failed = |phase: VisualizationPhase| {
            let reason = error.unwrap_or("worker diagnostics did not provide details");
            let notice =
                CommandNotice::failure(NoticeTopic::Rerun, format!("Rerun failed: {reason}"));
            let critical = error.map(|error| format!("Rerun backend failure: {error}"));
            (
                Self::Settled(RerunReading::from_phase(phase)),
                Some(notice),
                critical,
            )
        };
        match self {
            Self::Requested {
                target: RerunTarget::Connect,
                after_sequence,
                ..
            } if sequence > after_sequence => match phase {
                VisualizationPhase::Connecting => (
                    Self::Settled(RerunReading::from_phase(phase)),
                    Some(CommandNotice::progress(
                        NoticeTopic::Rerun,
                        "Rerun request accepted. Viewer connection is unconfirmed.",
                    )),
                    None,
                ),
                VisualizationPhase::Connected => (
                    Self::Settled(RerunReading::from_phase(phase)),
                    Some(CommandNotice::progress(
                        NoticeTopic::Rerun,
                        "Rerun connection confirmed by visualization diagnostics.",
                    )),
                    None,
                ),
                VisualizationPhase::Failed => failed(phase),
                _ => (
                    Self::Requested {
                        target: RerunTarget::Connect,
                        observed: RerunReading::from_phase(phase),
                        after_sequence,
                    },
                    None,
                    None,
                ),
            },
            Self::Requested {
                target: RerunTarget::Disconnect,
                after_sequence,
                ..
            } if sequence > after_sequence => match phase {
                VisualizationPhase::Disabled => (
                    Self::Settled(RerunReading::from_phase(phase)),
                    Some(CommandNotice::progress(
                        NoticeTopic::Rerun,
                        "Rerun disabled by worker diagnostics.",
                    )),
                    None,
                ),
                VisualizationPhase::Failed => failed(phase),
                _ => (
                    Self::Requested {
                        target: RerunTarget::Disconnect,
                        observed: RerunReading::from_phase(phase),
                        after_sequence,
                    },
                    None,
                    None,
                ),
            },
            Self::Requested {
                target,
                after_sequence,
                ..
            } => (
                Self::Requested {
                    target,
                    observed: RerunReading::from_phase(phase),
                    after_sequence,
                },
                None,
                None,
            ),
            Self::Settled(_) => {
                if phase == VisualizationPhase::Failed {
                    failed(phase)
                } else {
                    (Self::Settled(RerunReading::from_phase(phase)), None, None)
                }
            }
        }
    }

    fn cancel_pending(self) -> (Self, bool) {
        match self {
            Self::Requested { observed, .. } => (Self::Settled(observed), true),
            Self::Settled(_) => (self, false),
        }
    }

    fn command_target(self) -> Option<(capture_protocol::UiCommand, bool)> {
        use capture_protocol::UiCommand;
        if self.pending() {
            return None;
        }
        match self.phase() {
            Some(VisualizationPhase::Disabled | VisualizationPhase::Failed) => {
                Some((UiCommand::EnableRerun, true))
            }
            Some(VisualizationPhase::Connecting | VisualizationPhase::Connected) => {
                Some((UiCommand::DisableRerun, false))
            }
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Requested {
                target: RerunTarget::Connect,
                ..
            } => "Rerun request pending…",
            Self::Requested {
                target: RerunTarget::Disconnect,
                ..
            } => "Cancelling Rerun…",
            Self::Settled(_) => match self.phase() {
                Some(VisualizationPhase::Connected) => "Stop Rerun Stream",
                Some(VisualizationPhase::Disabled) => "Start Rerun Stream",
                Some(VisualizationPhase::Connecting) => "Cancel Rerun Connection",
                Some(VisualizationPhase::Failed) => "Retry Rerun Stream",
                None => "Rerun Unavailable",
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SessionSource {
    #[default]
    Unknown,
    Selected(Source),
}

impl SessionSource {
    fn from_option(source: Option<Source>) -> Self {
        source.map_or(Self::Unknown, Self::Selected)
    }

    fn get(self) -> Option<Source> {
        match self {
            Self::Unknown => None,
            Self::Selected(source) => Some(source),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SessionGeneration {
    #[default]
    Unknown,
    Known(u64),
}

impl SessionGeneration {
    fn from_option(generation: Option<u64>) -> Self {
        generation.map_or(Self::Unknown, Self::Known)
    }

    fn get(self) -> Option<u64> {
        match self {
            Self::Unknown => None,
            Self::Known(generation) => Some(generation),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DiagnosticTag {
    #[default]
    Untagged,
    Tagged(CommandSequence),
}

impl DiagnosticTag {
    fn sequence(self) -> Option<CommandSequence> {
        match self {
            Self::Untagged => None,
            Self::Tagged(sequence) => Some(sequence),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionCore {
    source: SessionSource,
    generation: SessionGeneration,
    phase: SessionLifecycle,
    diagnostic_tag: DiagnosticTag,
    preview: PreviewCommand,
    recording: RecordingCommand,
    rerun: RerunCommand,
    frozen_recording_context: Option<FrozenRecordingContext>,
}

impl SessionCore {
    fn new(source: Option<Source>, generation: Option<u64>, phase: SessionLifecycle) -> Self {
        Self {
            source: SessionSource::from_option(source),
            generation: SessionGeneration::from_option(generation),
            phase,
            diagnostic_tag: DiagnosticTag::default(),
            preview: PreviewCommand::default(),
            recording: RecordingCommand::default(),
            rerun: RerunCommand::default(),
            frozen_recording_context: None,
        }
    }

    fn set_recording_context(&mut self, context: Option<FrozenRecordingContext>) {
        self.frozen_recording_context = context;
    }

    fn with_resolved(
        mut self,
        source: SessionSource,
        generation: SessionGeneration,
        phase: SessionLifecycle,
    ) -> Self {
        self.source = source;
        self.generation = generation;
        self.phase = phase;
        self
    }

    fn at_phase(mut self, source: SessionSource, phase: SessionLifecycle) -> Self {
        self.source = source;
        self.phase = phase;
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum WorkerSession {
    #[default]
    Detached,
    Starting {
        source: SessionSource,
    },
    Attached(SessionCore),
    Terminal(SessionCore),
}

impl WorkerSession {
    fn start(source: Option<Source>, generation: Option<u64>, phase: SessionLifecycle) -> Self {
        if phase == SessionLifecycle::Idle {
            return Self::Detached;
        }
        if phase == SessionLifecycle::Starting {
            return Self::Starting {
                source: SessionSource::from_option(source),
            };
        }
        if phase.is_terminal() {
            return Self::Terminal(SessionCore::new(source, generation, phase));
        }
        if generation.is_some() {
            return Self::Attached(SessionCore::new(source, generation, phase));
        }
        Self::Starting {
            source: SessionSource::from_option(source),
        }
    }

    fn advanced(
        self,
        incoming_source: Option<Source>,
        phase: SessionLifecycle,
        generation: Option<u64>,
    ) -> Self {
        let source = incoming_source.or(self.source());
        match self {
            Self::Detached | Self::Starting { .. } => Self::start(source, generation, phase),
            Self::Attached(core) => {
                let resolved_source =
                    SessionSource::from_option(incoming_source.or(core.source.get()));
                if phase.is_terminal() {
                    Self::Terminal(core.at_phase(resolved_source, phase))
                } else {
                    Self::Attached(core.at_phase(resolved_source, phase))
                }
            }
            Self::Terminal(core) => {
                let resolved_source =
                    SessionSource::from_option(incoming_source.or(core.source.get()));
                let resolved_generation =
                    SessionGeneration::from_option(generation.or(core.generation.get()));
                if phase == SessionLifecycle::Idle {
                    return Self::Detached;
                }
                if phase == SessionLifecycle::Starting {
                    return Self::Starting {
                        source: resolved_source,
                    };
                }
                if phase.is_terminal() {
                    return Self::Terminal(core.with_resolved(
                        resolved_source,
                        resolved_generation,
                        phase,
                    ));
                }
                match resolved_generation.get() {
                    Some(_) => Self::Attached(core.with_resolved(
                        resolved_source,
                        resolved_generation,
                        phase,
                    )),
                    None => Self::Starting {
                        source: resolved_source,
                    },
                }
            }
        }
    }

    fn source(&self) -> Option<Source> {
        match self {
            Self::Detached => None,
            Self::Starting { source } => source.get(),
            Self::Attached(core) | Self::Terminal(core) => core.source.get(),
        }
    }

    fn generation(&self) -> Option<u64> {
        match self {
            Self::Attached(core) | Self::Terminal(core) => core.generation.get(),
            Self::Detached | Self::Starting { .. } => None,
        }
    }

    fn phase(&self) -> Option<SessionLifecycle> {
        match self {
            Self::Detached => None,
            Self::Starting { .. } => Some(SessionLifecycle::Starting),
            Self::Attached(core) | Self::Terminal(core) => Some(core.phase),
        }
    }

    fn diagnostics_sequence(&self) -> Option<CommandSequence> {
        match self {
            Self::Attached(core) | Self::Terminal(core) => core.diagnostic_tag.sequence(),
            Self::Detached | Self::Starting { .. } => None,
        }
    }

    fn set_diagnostics_sequence(&mut self, sequence: CommandSequence) {
        match self {
            Self::Attached(core) | Self::Terminal(core) => {
                core.diagnostic_tag = DiagnosticTag::Tagged(sequence);
            }
            Self::Detached | Self::Starting { .. } => {}
        }
    }

    fn core(&self) -> Option<&SessionCore> {
        match self {
            Self::Attached(core) | Self::Terminal(core) => Some(core),
            Self::Detached | Self::Starting { .. } => None,
        }
    }

    fn core_mut(&mut self) -> Option<&mut SessionCore> {
        match self {
            Self::Attached(core) | Self::Terminal(core) => Some(core),
            Self::Detached | Self::Starting { .. } => None,
        }
    }

    fn preview(&self) -> Option<&PreviewCommand> {
        self.core().map(|core| &core.preview)
    }

    fn preview_mut(&mut self) -> Option<&mut PreviewCommand> {
        self.core_mut().map(|core| &mut core.preview)
    }

    fn recording(&self) -> Option<&RecordingCommand> {
        self.core().map(|core| &core.recording)
    }

    fn recording_mut(&mut self) -> Option<&mut RecordingCommand> {
        self.core_mut().map(|core| &mut core.recording)
    }

    fn rerun(&self) -> Option<&RerunCommand> {
        self.core().map(|core| &core.rerun)
    }

    fn rerun_mut(&mut self) -> Option<&mut RerunCommand> {
        self.core_mut().map(|core| &mut core.rerun)
    }

    fn cancel_preview(&mut self) -> bool {
        let Some(preview) = self.preview_mut() else {
            return false;
        };
        let (next, pending) = preview.cancel_pending();
        *preview = next;
        pending
    }

    fn cancel_recording(&mut self) -> bool {
        let Some(recording) = self.recording_mut() else {
            return false;
        };
        let (next, pending) = recording.cancel_pending();
        *recording = next;
        pending
    }

    fn cancel_rerun(&mut self) -> bool {
        let Some(rerun) = self.rerun_mut() else {
            return false;
        };
        let (next, pending) = rerun.cancel_pending();
        *rerun = next;
        pending
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ServiceTicket {
    generation: CoreSessionGeneration,
    sequence: CommandSequence,
    command: app_service_core::ServiceCommand,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ServiceTickets {
    preview: Option<ServiceTicket>,
    rerun: Option<ServiceTicket>,
    recording: Option<ServiceTicket>,
}

impl ServiceTickets {
    fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CalibrationSignature {
    status: crate::process_supervisor::HotPixelCalibrationStatus,
    pre_mask_generation: Option<u64>,
    applied_session_generation: Option<u64>,
    configuration_request_id: Option<u64>,
    reopened_session_generation: Option<u64>,
    verification_floor_generation: Option<u64>,
    selected_slots: usize,
    applied_mask_words: Vec<u64>,
    post_mask_generation: Option<u64>,
}

impl CalibrationSignature {
    fn from_state(state: &crate::process_supervisor::HotPixelCalibrationState) -> Self {
        let record = state.record();
        Self {
            status: state.status(),
            pre_mask_generation: record.map(|record| record.pre_mask_generation),
            applied_session_generation: record.map(|record| record.applied_session_generation),
            configuration_request_id: record.map(|record| record.configuration_request_id),
            reopened_session_generation: record
                .and_then(|record| record.reopened_session_generation),
            verification_floor_generation: record
                .map(|record| record.verification_floor_generation),
            selected_slots: record.map_or(0, |record| record.selected_slots.len()),
            applied_mask_words: record
                .map(|record| record.applied_mask_words.clone())
                .unwrap_or_default(),
            post_mask_generation: state
                .current_post_mask_report()
                .map(|report| report.generation),
        }
    }
}

pub struct CommandState {
    session: WorkerSession,
    status: CommandStatus,
    service: AppService,
    service_tickets: ServiceTickets,
    last_core_settings: app_service_core::Settings,
    last_calibration: Option<CalibrationSignature>,
    calibration_revision: u64,
    last_destination: Option<String>,
    destination_revision: u64,
    last_preparation_stage: Option<crate::process_supervisor::RecordingPreparationStage>,
}

impl Default for CommandState {
    fn default() -> Self {
        Self {
            session: WorkerSession::default(),
            status: CommandStatus::default(),
            service: AppService::new(app_service_core::Settings::default()),
            service_tickets: ServiceTickets::default(),
            last_core_settings: app_service_core::Settings::default(),
            last_calibration: None,
            calibration_revision: 1,
            last_destination: None,
            destination_revision: 1,
            last_preparation_stage: None,
        }
    }
}

impl CommandState {
    #[cfg(test)]
    pub(crate) fn service(&self) -> &AppService {
        &self.service
    }

    #[cfg(test)]
    pub(crate) fn service_state(&self) -> ServiceStateView {
        self.service.state_view()
    }

    fn apply_service_result(&mut self, result: &ServiceResult) {
        for effect in &result.effects {
            if let ServiceEffect::ContextInvalidated {
                cause,
                destination,
                pending_sequence,
            } = effect
            {
                self.service_tickets.recording = None;
                if let Some(recording) = self.session.recording_mut() {
                    let (next, _) = recording.cancel_pending();
                    *recording = next;
                }
                let detail = destination
                    .as_ref()
                    .map(|destination| destination.as_str().to_owned())
                    .unwrap_or_else(|| "no active destination".to_owned());
                let message = match pending_sequence {
                    Some(sequence) => format!(
                        "Recording context invalidated: {}. Pending command {} cancelled.",
                        cause.name(),
                        sequence.raw()
                    ),
                    None => format!("Recording context invalidated: {}.", cause.name()),
                };
                self.set_status_notice(
                    CommandNotice::failure(NoticeTopic::Recording, message).with_detail(detail),
                );
            }
        }
        self.sync_recording_context_from_service();
    }

    fn run_service(&mut self, input: ServiceInput) -> ServiceResult {
        let result = self.service.handle(input);
        self.apply_service_result(&result);
        result
    }

    fn run_service_best_effort(&mut self, input: ServiceInput) {
        let result = self.run_service(input);
        if let Some(rejection) = result.rejection {
            eprintln!(
                "command state service update rejected ({}): {rejection:?}",
                rejection.category()
            );
        }
    }

    fn sync_recording_context_from_service(&mut self) {
        let frozen = self.service.state_view().frozen_context;
        if let Some(core) = self.session.core_mut() {
            core.set_recording_context(frozen);
        }
    }

    fn service_dispatch_ticket(
        &self,
        result: &ServiceResult,
        expected: app_service_core::ServiceCommand,
    ) -> Option<ServiceTicket> {
        result.effects.iter().find_map(|effect| match effect {
            ServiceEffect::Dispatch {
                generation,
                sequence,
                command,
                ..
            } if *command == expected => Some(ServiceTicket {
                generation: *generation,
                sequence: *sequence,
                command: *command,
            }),
            _ => None,
        })
    }

    fn map_service_rejection(&self, rejection: ServiceRejection) -> CommandTransitionError {
        match rejection {
            ServiceRejection::Command(CommandRejection::AlreadyPending { .. }) => {
                CommandTransitionError::AlreadyPending
            }
            ServiceRejection::Recording(RecordingError::AlreadyPending { .. }) => {
                CommandTransitionError::AlreadyPending
            }
            ServiceRejection::Command(CommandRejection::SessionEnded) => {
                CommandTransitionError::SessionEnded
            }
            ServiceRejection::Command(CommandRejection::InvalidGeneration) => {
                CommandTransitionError::NotAttached
            }
            ServiceRejection::Command(CommandRejection::StaleGeneration { .. }) => {
                match self.session.phase() {
                    Some(SessionLifecycle::Completed | SessionLifecycle::Error) => {
                        CommandTransitionError::SessionEnded
                    }
                    Some(SessionLifecycle::Starting) | None => CommandTransitionError::NotAttached,
                    Some(
                        SessionLifecycle::Idle
                        | SessionLifecycle::Running
                        | SessionLifecycle::Stopping,
                    ) => CommandTransitionError::InvalidPhase,
                }
            }
            ServiceRejection::Command(CommandRejection::SessionNotRunning { lifecycle }) => {
                match lifecycle {
                    CoreSessionLifecycle::Completed | CoreSessionLifecycle::Failed => {
                        CommandTransitionError::SessionEnded
                    }
                    CoreSessionLifecycle::Detached | CoreSessionLifecycle::Starting => {
                        CommandTransitionError::NotAttached
                    }
                    CoreSessionLifecycle::Running | CoreSessionLifecycle::Stopping => {
                        CommandTransitionError::InvalidPhase
                    }
                }
            }
            _ => CommandTransitionError::InvalidPhase,
        }
    }

    pub(crate) fn sync_core_settings(&mut self, settings: app_service_core::Settings) {
        if self.last_core_settings == settings {
            return;
        }
        self.last_core_settings = settings.clone();
        self.run_service_best_effort(ServiceInput::LoadSettings {
            settings: Box::new(settings),
            recovered_corrupt: false,
        });
    }

    pub(crate) fn sync_preferences(&mut self, preferences: &crate::settings::Settings) {
        self.sync_core_settings(preferences.core_settings());
    }

    pub(crate) fn observe_source(&mut self, source: ServiceSource) {
        self.run_service_best_effort(ServiceInput::ObserveSource { source });
    }

    pub(crate) fn observe_hardware(&mut self, observation: HardwareObservation) {
        self.run_service_best_effort(ServiceInput::ObserveHardware { observation });
    }

    pub(crate) fn observe_destination(&mut self, destination: Option<String>) {
        let Some(destination) = destination
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        else {
            return;
        };
        if self.last_destination.is_none() {
            self.last_destination = Some(destination);
            self.destination_revision = 1;
            self.run_service_best_effort(ServiceInput::ObserveDestination {
                revision: self.destination_revision,
            });
            return;
        }
        if self.last_destination.as_deref() == Some(destination.as_str()) {
            return;
        }
        self.last_destination = Some(destination);
        self.destination_revision = self.destination_revision.wrapping_add(1).max(1);
        let revision = self.destination_revision;
        self.run_service_best_effort(ServiceInput::ObserveDestination { revision });
    }

    #[cfg(test)]
    pub(crate) fn observe_calibration_revision(&mut self, revision: u64) {
        let result = self.run_service(ServiceInput::ObserveCalibration { revision });
        if result.rejection.is_none() {
            self.calibration_revision = revision;
        }
    }

    fn observe_calibration_state(
        &mut self,
        state: &crate::process_supervisor::HotPixelCalibrationState,
    ) {
        let signature = CalibrationSignature::from_state(state);
        if self.last_calibration.is_none() {
            self.last_calibration = Some(signature);
            return;
        }
        if self.last_calibration.as_ref() == Some(&signature) {
            return;
        }
        self.last_calibration = Some(signature);
        let revision = self.calibration_revision.wrapping_add(1).max(1);
        let result = self.run_service(ServiceInput::ObserveCalibration { revision });
        if result.rejection.is_none() {
            self.calibration_revision = revision;
        }
    }

    fn complete_all_preparation(&mut self) {
        self.run_service_best_effort(ServiceInput::PreparationRetry);
        loop {
            let next = self.service.preparation().next_step();
            let Some(step) = next else {
                break;
            };
            let result = self.run_service(ServiceInput::PreparationStep { step });
            if result.rejection.is_some() {
                break;
            }
        }
    }

    pub(crate) fn retry_preparation(&mut self) {
        self.run_service_best_effort(ServiceInput::PreparationRetry);
    }

    pub(crate) fn complete_preparation_ready(&mut self) {
        self.complete_all_preparation();
    }

    pub(crate) fn observe_recording_preparation(
        &mut self,
        snapshot: &crate::process_supervisor::RecordingPreparationSnapshot,
    ) {
        use crate::process_supervisor::{RecordingPreparationSnapshot, RecordingPreparationStage};
        use app_service_core::PreparationStep;
        let stage = snapshot.stage();
        if snapshot.is_active() {
            if matches!(
                self.last_preparation_stage,
                Some(RecordingPreparationStage::Failed | RecordingPreparationStage::Cancelled)
            ) {
                self.run_service_best_effort(ServiceInput::PreparationRetry);
            }
            self.last_preparation_stage = Some(stage);
            return;
        }
        let previous = self.last_preparation_stage.replace(stage);
        match snapshot {
            RecordingPreparationSnapshot::Idle => {
                if previous.is_some_and(|previous| previous.is_active()) {
                    self.complete_all_preparation();
                }
            }
            RecordingPreparationSnapshot::Failed { stage, message } => {
                let step = match stage {
                    RecordingPreparationStage::CalibratingHotPixels => {
                        Some(PreparationStep::CalibrateHotPixels)
                    }
                    RecordingPreparationStage::DarkeningDisplays => {
                        Some(PreparationStep::DarkenDisplays)
                    }
                    RecordingPreparationStage::ArmingBench => Some(PreparationStep::ArmBench),
                    RecordingPreparationStage::Idle
                    | RecordingPreparationStage::Failed
                    | RecordingPreparationStage::Cancelled => None,
                };
                if let Some(step) = step {
                    self.run_service_best_effort(ServiceInput::PreparationRetry);
                    loop {
                        let next = self.service.preparation().next_step();
                        match next {
                            Some(next) if next != step => {
                                let result =
                                    self.run_service(ServiceInput::PreparationStep { step: next });
                                if result.rejection.is_some() {
                                    break;
                                }
                            }
                            Some(_) => {
                                self.run_service_best_effort(ServiceInput::PreparationFailed {
                                    step,
                                    reason: message.clone(),
                                });
                                break;
                            }
                            None => break,
                        }
                    }
                }
            }
            RecordingPreparationSnapshot::Cancelled { .. } => {}
            RecordingPreparationSnapshot::CalibratingHotPixels { .. }
            | RecordingPreparationSnapshot::DarkeningDisplays { .. }
            | RecordingPreparationSnapshot::ArmingBench { .. } => {}
        }
    }

    pub fn begin_source(&mut self, source: Source) {
        self.run_service_best_effort(ServiceInput::ResetSession);
        self.service_tickets.clear();
        self.last_preparation_stage = None;
        self.session = WorkerSession::Starting {
            source: SessionSource::Selected(source),
        };
        self.status = CommandStatus::Clear;
    }

    pub fn source_generation(&self) -> Option<u64> {
        self.session.generation()
    }

    pub fn preview_paused(&self) -> Option<bool> {
        self.session.preview().and_then(|preview| preview.paused())
    }

    pub fn recording_phase(&self) -> Option<RecordingPhase> {
        self.session
            .recording()
            .and_then(|recording| recording.phase())
    }

    pub fn recording_path(&self) -> Option<&str> {
        self.session
            .recording()
            .and_then(|recording| recording.path())
    }

    #[cfg(test)]
    pub fn recording_outcome(&self) -> RecordingOutcome {
        self.session
            .recording()
            .and_then(|recording| recording.report())
            .map_or(RecordingOutcome::Unknown, |report| report.outcome)
    }

    #[cfg(test)]
    pub fn diagnostic_sequence(&self) -> Option<u64> {
        self.session
            .diagnostics_sequence()
            .map(CommandSequence::raw)
    }

    #[cfg(test)]
    pub fn rerun_phase(&self) -> Option<VisualizationPhase> {
        self.session.rerun().and_then(|rerun| rerun.phase())
    }

    pub fn preview_pending(&self) -> bool {
        self.session
            .preview()
            .is_some_and(|preview| preview.pending())
    }

    pub fn recording_pending(&self) -> bool {
        self.session
            .recording()
            .is_some_and(|recording| recording.pending())
    }

    #[cfg(test)]
    pub fn rerun_pending(&self) -> bool {
        self.session.rerun().is_some_and(|rerun| rerun.pending())
    }

    pub fn message(&self) -> Option<&str> {
        match &self.status {
            CommandStatus::Clear => None,
            CommandStatus::Notice(notice) => Some(notice.text()),
            CommandStatus::Critical(critical) => Some(&critical.message),
        }
    }

    #[cfg(test)]
    pub fn notice_severity(&self) -> Option<NoticeSeverity> {
        match &self.status {
            CommandStatus::Clear => None,
            CommandStatus::Notice(notice) => Some(notice.severity()),
            CommandStatus::Critical(_) => Some(NoticeSeverity::Failure),
        }
    }

    pub fn problem(&self) -> Option<CommandProblem> {
        match &self.status {
            CommandStatus::Clear => None,
            CommandStatus::Critical(critical) => Some(CommandProblem {
                severity: NoticeSeverity::Failure,
                topic: critical.topic,
                message: critical.message.clone(),
            }),
            CommandStatus::Notice(notice) if notice.severity().is_problem() => {
                Some(CommandProblem {
                    severity: notice.severity(),
                    topic: notice.notice.topic,
                    message: notice.alert().to_owned(),
                })
            }
            CommandStatus::Notice(_) => None,
        }
    }

    #[cfg(test)]
    pub fn has_error(&self) -> bool {
        self.notice_severity() == Some(NoticeSeverity::Failure)
    }

    pub fn preview_label(&self) -> &'static str {
        match self.session.preview() {
            Some(PreviewCommand::Requested {
                target: PreviewTarget::Pause,
                ..
            }) => "Pausing Preview…",
            Some(PreviewCommand::Requested {
                target: PreviewTarget::Resume,
                ..
            }) => "Resuming Preview…",
            Some(PreviewCommand::Reported(PreviewReading::Paused)) => "Resume Preview",
            Some(PreviewCommand::Reported(PreviewReading::Resumed)) => "Pause Preview",
            Some(PreviewCommand::Reported(PreviewReading::Unreported)) | None => {
                "Preview Unavailable"
            }
        }
    }

    pub fn recording_label(&self) -> &'static str {
        let Some(recording) = self.session.recording() else {
            return "Recording Unavailable";
        };
        match recording {
            RecordingCommand::Pending {
                request: RecordingRequest::Start { .. },
                ..
            } => "Starting Recording…",
            RecordingCommand::Pending {
                request: RecordingRequest::Stop { .. },
                ..
            } => "Saving Recording…",
            RecordingCommand::Settled(RecordingBaseline::Unreported) => "Recording Unavailable",
            RecordingCommand::Settled(RecordingBaseline::Reported(report)) => match report.phase {
                RecordingPhase::Starting => "Starting Recording…",
                RecordingPhase::Recording => "Stop Recording",
                RecordingPhase::Flushing => "Saving Recording…",
                RecordingPhase::Failed if report.retryable() => "Start Recording",
                RecordingPhase::Failed => "Recording Failed",
                RecordingPhase::Idle | RecordingPhase::Completed => "Start Recording",
            },
        }
    }

    pub fn recording_active(&self) -> Option<bool> {
        let recording = self.session.recording()?;
        recording.phase().map(|_| {
            self.session_is_running() && recording.report().is_some_and(RecordingReport::active)
        })
    }

    pub fn recording_can_start(&self) -> bool {
        self.session_is_running()
            && self.session.recording().is_some_and(|recording| {
                !recording.pending() && recording.report().is_some_and(RecordingReport::startable)
            })
    }

    pub fn recording_can_stop(&self) -> bool {
        self.session_is_running()
            && self.session.recording().is_some_and(|recording| {
                !recording.pending() && recording.phase() == Some(RecordingPhase::Recording)
            })
    }

    fn session_is_running(&self) -> bool {
        self.session
            .phase()
            .is_some_and(SessionLifecycle::is_running)
    }

    pub fn preview_action_available(&self) -> bool {
        self.session
            .preview()
            .is_some_and(|preview| preview.paused().is_some() && !preview.pending())
    }

    pub fn rerun_action_available(&self) -> bool {
        self.rerun_command_target().is_some()
    }

    pub fn rerun_command_target(&self) -> Option<(capture_protocol::UiCommand, bool)> {
        self.session
            .rerun()
            .and_then(|rerun| rerun.command_target())
    }

    pub fn rerun_label(&self) -> &'static str {
        self.session
            .rerun()
            .map_or("Rerun Unavailable", |rerun| rerun.label())
    }

    fn attached_core_mut(&mut self) -> Result<&mut SessionCore, CommandTransitionError> {
        match &mut self.session {
            WorkerSession::Attached(core) => Ok(core),
            WorkerSession::Terminal(_) => Err(CommandTransitionError::SessionEnded),
            WorkerSession::Detached | WorkerSession::Starting { .. } => {
                Err(CommandTransitionError::NotAttached)
            }
        }
    }

    fn set_status_notice(&mut self, notice: CommandNotice) {
        if !matches!(&self.status, CommandStatus::Critical(_)) {
            self.status = CommandStatus::Notice(notice);
        }
    }

    fn set_notice(&mut self, notice: CommandNotice) {
        self.set_status_notice(notice);
        let published = match &self.status {
            CommandStatus::Notice(notice) => Some(notice.notice.clone()),
            CommandStatus::Clear | CommandStatus::Critical(_) => None,
        };
        if let Some(notice) = published {
            self.run_service_best_effort(ServiceInput::PublishNotice {
                notice,
                surface: NoticeSurface::Toolbar,
            });
        }
    }

    fn publish_critical_service_notice(&mut self, topic: NoticeTopic, message: &str) {
        let notice = Notice::new(
            NoticeSeverity::Failure,
            topic,
            NoticeCode::SessionRejected,
            message,
        );
        self.run_service_best_effort(ServiceInput::PublishNotice {
            notice,
            surface: NoticeSurface::Diagnostics,
        });
    }

    pub fn request_preview(&mut self, paused: bool) -> Result<(), CommandTransitionError> {
        let sequence = self
            .session
            .diagnostics_sequence()
            .unwrap_or(CommandSequence::new(0));
        let next_preview = {
            let core = self.attached_core_mut()?;
            core.preview.request(paused, sequence)?
        };
        let generation = self.service.state_view().session_generation;
        let service_sequence =
            CommandSequence::new(self.service.state_view().last_sequence.saturating_add(1));
        let command = if paused {
            app_service_core::ServiceCommand::PausePreview
        } else {
            app_service_core::ServiceCommand::ResumePreview
        };
        let result = self.run_service(ServiceInput::AdmitCommand {
            request: CommandRequest::Preview {
                sequence: service_sequence,
                generation,
                source: CommandSource::Ui,
                paused,
            },
        });
        if let Some(rejection) = &result.rejection {
            return Err(self.map_service_rejection(rejection.clone()));
        }
        let Some(ticket) = self.service_dispatch_ticket(&result, command) else {
            return Err(CommandTransitionError::InvalidPhase);
        };
        let core = self.attached_core_mut()?;
        core.preview = next_preview;
        self.service_tickets.preview = Some(ticket);
        self.set_notice(CommandNotice::progress(
            NoticeTopic::Preview,
            if paused {
                "Pausing preview. Waiting for confirmation."
            } else {
                "Resuming preview. Waiting for confirmation."
            },
        ));
        Ok(())
    }

    pub fn reject_preview(&mut self, error: &str) {
        if let Some(ticket) = self.service_tickets.preview.take() {
            self.run_service_best_effort(ServiceInput::RejectCommand {
                generation: ticket.generation,
                sequence: ticket.sequence,
                reason: error.to_owned(),
            });
        }
        if let Some(preview) = self.session.preview_mut() {
            *preview = preview.reject();
        }
        self.set_notice(
            CommandNotice::failure(
                NoticeTopic::Preview,
                format!("Preview command rejected: {error}. Preview state is unchanged."),
            )
            .with_detail(error),
        );
    }

    pub fn request_recording_start(&mut self, path: String) -> Result<(), CommandTransitionError> {
        let sequence = self
            .session
            .diagnostics_sequence()
            .unwrap_or(CommandSequence::new(0));
        let next_recording = {
            let core = self.attached_core_mut()?;
            core.recording.request_start(path.clone(), sequence)?
        };
        self.observe_destination(Some(path.clone()));
        let generation = self.service.state_view().session_generation;
        let service_sequence =
            CommandSequence::new(self.service.state_view().last_sequence.saturating_add(1));
        let destination = match app_service_core::RecordingDestination::new(path) {
            Ok(destination) => destination,
            Err(error) => {
                return Err(self.map_service_rejection(ServiceRejection::Recording(error)));
            }
        };
        let result = self.run_service(ServiceInput::AdmitCommand {
            request: CommandRequest::RecordingStart {
                sequence: service_sequence,
                generation,
                source: CommandSource::Ui,
                destination,
            },
        });
        if let Some(rejection) = &result.rejection {
            return Err(self.map_service_rejection(rejection.clone()));
        }
        let Some(ticket) =
            self.service_dispatch_ticket(&result, app_service_core::ServiceCommand::StartRecording)
        else {
            return Err(CommandTransitionError::InvalidPhase);
        };
        let core = self.attached_core_mut()?;
        core.recording = next_recording;
        self.service_tickets.recording = Some(ticket);
        self.sync_recording_context_from_service();
        self.set_notice(CommandNotice::progress(
            NoticeTopic::Recording,
            "Starting recording. Waiting for confirmation.",
        ));
        Ok(())
    }

    pub fn request_recording_stop(&mut self, path: String) -> Result<(), CommandTransitionError> {
        let sequence = self
            .session
            .diagnostics_sequence()
            .unwrap_or(CommandSequence::new(0));
        let next_recording = {
            let core = self.attached_core_mut()?;
            core.recording.request_stop(path.clone(), sequence)?
        };
        self.observe_destination(Some(path));
        let generation = self.service.state_view().session_generation;
        let service_sequence =
            CommandSequence::new(self.service.state_view().last_sequence.saturating_add(1));
        let result = self.run_service(ServiceInput::AdmitCommand {
            request: CommandRequest::RecordingStop {
                sequence: service_sequence,
                generation,
                source: CommandSource::Ui,
            },
        });
        if let Some(rejection) = &result.rejection {
            return Err(self.map_service_rejection(rejection.clone()));
        }
        let Some(ticket) =
            self.service_dispatch_ticket(&result, app_service_core::ServiceCommand::StopRecording)
        else {
            return Err(CommandTransitionError::InvalidPhase);
        };
        let core = self.attached_core_mut()?;
        core.recording = next_recording;
        self.service_tickets.recording = Some(ticket);
        self.set_notice(CommandNotice::progress(
            NoticeTopic::Recording,
            "Saving recording. Waiting for confirmation.",
        ));
        Ok(())
    }

    fn sync_recording_context(&mut self) {
        self.sync_recording_context_from_service();
    }

    pub fn reject_recording(&mut self, error: &str) {
        if let Some(ticket) = self.service_tickets.recording.take() {
            self.run_service_best_effort(ServiceInput::RejectCommand {
                generation: ticket.generation,
                sequence: ticket.sequence,
                reason: error.to_owned(),
            });
        }
        if let Some(recording) = self.session.recording_mut() {
            *recording = recording.reject();
        }
        self.sync_recording_context();
        self.set_notice(
            CommandNotice::failure(
                NoticeTopic::Recording,
                format!("Recording command rejected: {error}. Recording state is unchanged."),
            )
            .with_detail(error),
        );
    }

    pub fn request_rerun(&mut self, connected: bool) -> Result<(), CommandTransitionError> {
        let sequence = self
            .session
            .diagnostics_sequence()
            .unwrap_or(CommandSequence::new(0));
        let next_rerun = {
            let core = self.attached_core_mut()?;
            core.rerun.request(connected, sequence)?
        };
        let generation = self.service.state_view().session_generation;
        let service_sequence =
            CommandSequence::new(self.service.state_view().last_sequence.saturating_add(1));
        let command = if connected {
            app_service_core::ServiceCommand::StartRerunStream
        } else {
            app_service_core::ServiceCommand::StopRerunStream
        };
        let result = self.run_service(ServiceInput::AdmitCommand {
            request: CommandRequest::Rerun {
                sequence: service_sequence,
                generation,
                source: CommandSource::Ui,
                enable: connected,
            },
        });
        if let Some(rejection) = &result.rejection {
            return Err(self.map_service_rejection(rejection.clone()));
        }
        let Some(ticket) = self.service_dispatch_ticket(&result, command) else {
            return Err(CommandTransitionError::InvalidPhase);
        };
        let core = self.attached_core_mut()?;
        core.rerun = next_rerun;
        self.service_tickets.rerun = Some(ticket);
        self.set_notice(CommandNotice::progress(
            NoticeTopic::Rerun,
            if connected {
                "Rerun request queued. Viewer connection is unconfirmed."
            } else {
                "Rerun cancellation queued. Waiting for disable diagnostics."
            },
        ));
        Ok(())
    }

    pub fn reject_rerun(&mut self, error: &str) {
        if let Some(ticket) = self.service_tickets.rerun.take() {
            self.run_service_best_effort(ServiceInput::RejectCommand {
                generation: ticket.generation,
                sequence: ticket.sequence,
                reason: error.to_owned(),
            });
        }
        if let Some(rerun) = self.session.rerun_mut() {
            *rerun = rerun.reject();
        }
        self.set_notice(
            CommandNotice::failure(
                NoticeTopic::Rerun,
                format!("Rerun command rejected: {error}. Rerun state is unchanged."),
            )
            .with_detail(error),
        );
    }

    pub fn observe_control_delivery_failure(&mut self, failure: &ControlDeliveryFailure) {
        use capture_protocol::UiCommand;
        let topic = match failure.command {
            UiCommand::PausePreview | UiCommand::ResumePreview => NoticeTopic::Preview,
            UiCommand::StartRecording | UiCommand::StopRecording => NoticeTopic::Recording,
            UiCommand::EnableRerun | UiCommand::DisableRerun => NoticeTopic::Rerun,
            UiCommand::Shutdown
            | UiCommand::StartHotPixelBaseline
            | UiCommand::StopHotPixelBaseline
            | UiCommand::ReconnectPiezo => NoticeTopic::Session,
        };
        let reason = failure.cause.to_string();
        match failure.command {
            UiCommand::PausePreview | UiCommand::ResumePreview => {
                if let Some(ticket) = self.service_tickets.preview.take() {
                    self.run_service_best_effort(ServiceInput::RejectCommand {
                        generation: ticket.generation,
                        sequence: ticket.sequence,
                        reason,
                    });
                }
            }
            UiCommand::StartRecording | UiCommand::StopRecording => {
                if let Some(ticket) = self.service_tickets.recording.take() {
                    self.run_service_best_effort(ServiceInput::RejectCommand {
                        generation: ticket.generation,
                        sequence: ticket.sequence,
                        reason,
                    });
                }
            }
            UiCommand::EnableRerun | UiCommand::DisableRerun => {
                if let Some(ticket) = self.service_tickets.rerun.take() {
                    self.run_service_best_effort(ServiceInput::RejectCommand {
                        generation: ticket.generation,
                        sequence: ticket.sequence,
                        reason,
                    });
                }
            }
            UiCommand::Shutdown
            | UiCommand::StartHotPixelBaseline
            | UiCommand::StopHotPixelBaseline
            | UiCommand::ReconnectPiezo => {}
        }
        let pending = match failure.command {
            UiCommand::PausePreview | UiCommand::ResumePreview => self.session.cancel_preview(),
            UiCommand::StartRecording | UiCommand::StopRecording => self.session.cancel_recording(),
            UiCommand::EnableRerun | UiCommand::DisableRerun => self.session.cancel_rerun(),
            UiCommand::Shutdown
            | UiCommand::StartHotPixelBaseline
            | UiCommand::StopHotPixelBaseline
            | UiCommand::ReconnectPiezo => false,
        };
        self.latch_critical(
            topic,
            &format!(
                "{} command failed: {}",
                failure.command.label(),
                failure.cause
            ),
        );
        if pending {
            self.set_notice(
                CommandNotice::failure(
                    topic,
                    format!(
                        "{} delivery failed. Applied state is unknown.",
                        failure.command.label()
                    ),
                )
                .with_detail(format!(
                    "{} command could not be delivered.",
                    failure.command.label()
                )),
            );
        }
        self.sync_recording_context();
    }

    fn settle_recording_service_ticket(
        &mut self,
        ticket: ServiceTicket,
        diagnostics: &capture_protocol::RecordingDiagnostics,
    ) {
        use app_service_core::ServiceCommand;
        match ticket.command {
            ServiceCommand::StartRecording => match diagnostics.phase {
                Some(RecordingPhase::Recording) => {
                    self.run_service_best_effort(ServiceInput::ConfirmCommand {
                        generation: ticket.generation,
                        sequence: ticket.sequence,
                    });
                }
                _ => {
                    let reason = diagnostics
                        .error
                        .clone()
                        .unwrap_or_else(|| "worker rejected recording start".to_owned());
                    self.run_service_best_effort(ServiceInput::RejectCommand {
                        generation: ticket.generation,
                        sequence: ticket.sequence,
                        reason,
                    });
                }
            },
            ServiceCommand::StopRecording => match diagnostics.phase {
                Some(RecordingPhase::Completed | RecordingPhase::Idle) if diagnostics.finalized => {
                    self.run_service_best_effort(ServiceInput::ConfirmCommand {
                        generation: ticket.generation,
                        sequence: ticket.sequence,
                    });
                }
                Some(RecordingPhase::Failed) => {
                    let reason = diagnostics
                        .error
                        .clone()
                        .unwrap_or_else(|| "worker rejected recording stop".to_owned());
                    self.run_service_best_effort(ServiceInput::RejectCommand {
                        generation: ticket.generation,
                        sequence: ticket.sequence,
                        reason,
                    });
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn sync_service_observation(&mut self, observation: &SessionObservation<'_>) {
        if let Some(source) = observation.source {
            let source = match source {
                Source::Camera => ServiceSource::Camera,
                Source::Synthetic => ServiceSource::Synthetic,
                Source::Replay => ServiceSource::Replay,
            };
            self.observe_source(source);
        }
        if let Some(raw_generation) = self
            .session
            .generation()
            .filter(|generation| *generation > 0)
        {
            let generation = CoreSessionGeneration::new(raw_generation);
            let lifecycle = observation.phase.to_core();
            let result = self.run_service(ServiceInput::ObserveSession {
                generation,
                lifecycle,
            });
            if observation.phase.is_terminal() || result.rejection.is_some() {
                self.service_tickets.clear();
            }
        }
        self.observe_calibration_state(observation.hot_pixel_calibration);
    }

    fn observe_session(
        &mut self,
        observation: SessionObservation<'_>,
        failure: Option<&ControlDeliveryFailure>,
    ) {
        if !self.reconcile_session(&observation) {
            return;
        }
        self.sync_service_observation(&observation);
        if observation.session_errors_empty && observation.phase == SessionLifecycle::Error {
            self.latch_critical(NoticeTopic::Session, observation.message);
        }
        if let Some(failure) = failure {
            self.observe_control_delivery_failure(failure);
        }
        let Some(diagnostics) = observation.diagnostics else {
            self.resolve_pending_on_terminal(observation.message);
            return;
        };
        if !self.accept_diagnostics(diagnostics) {
            self.resolve_pending_on_terminal(observation.message);
            return;
        }

        let diagnostic_sequence = CommandSequence::new(diagnostics.diagnostic_sequence);
        let recording_diagnostics = &diagnostics.recording;
        let recording_pending_before = self
            .session
            .recording()
            .is_some_and(|recording| recording.pending());
        let service_invalidated = matches!(
            &self.service.state_view().recording_phase,
            app_service_core::RecordingPhase::Failed(
                app_service_core::RecordingFailure::Invalidated { .. }
            )
        );
        let stale_recording_report = service_invalidated
            && !recording_pending_before
            && recording_diagnostics.phase == Some(RecordingPhase::Recording);
        if !stale_recording_report
            && let Some(phase) = recording_diagnostics.phase
            && let Some(recording) = self.session.recording_mut()
        {
            let current = std::mem::take(recording);
            let (next, notice) = current.observe(
                RecordingReport {
                    phase,
                    outcome: recording_diagnostics.outcome,
                    path: recording_diagnostics.path.clone(),
                },
                recording_diagnostics.finalized,
                recording_diagnostics.error.as_deref(),
                diagnostic_sequence,
            );
            *recording = next;
            if let Some(notice) = notice {
                self.set_notice(notice);
            }
        }
        let recording_pending_after = self
            .session
            .recording()
            .is_some_and(|recording| recording.pending());
        if recording_pending_before && !recording_pending_after {
            if let Some(ticket) = self.service_tickets.recording.take() {
                self.settle_recording_service_ticket(ticket, recording_diagnostics);
            }
        } else if self.service_tickets.recording.is_none()
            && matches!(recording_diagnostics.phase, Some(RecordingPhase::Recording))
            && let Some(path) = recording_diagnostics.path.as_deref()
            && let Ok(destination) = app_service_core::RecordingDestination::new(path)
        {
            self.run_service_best_effort(ServiceInput::ObserveRecordingActive { destination });
        }
        self.sync_recording_context();

        let preview_pending_before = self
            .session
            .preview()
            .is_some_and(|preview| preview.pending());
        let mut preview_acknowledged = false;
        if let Some(preview) = self.session.preview_mut() {
            let (next, acknowledged) =
                preview.confirmed(diagnostics.preview.paused, diagnostic_sequence);
            *preview = next;
            preview_acknowledged = acknowledged;
            if acknowledged {
                self.set_notice(CommandNotice::progress(
                    NoticeTopic::Preview,
                    if diagnostics.preview.paused {
                        "Preview paused."
                    } else {
                        "Preview resumed."
                    },
                ));
            }
        }
        if preview_pending_before
            && preview_acknowledged
            && let Some(ticket) = self.service_tickets.preview.take()
        {
            self.run_service_best_effort(ServiceInput::ConfirmCommand {
                generation: ticket.generation,
                sequence: ticket.sequence,
            });
        }

        if let Some(phase) = diagnostics.visualization.phase
            && let Some(rerun) = self.session.rerun_mut()
        {
            let current = *rerun;
            let rerun_pending_before = current.pending();
            let (next, notice, critical) = current.observe(
                phase,
                diagnostic_sequence,
                diagnostics.visualization.error.as_deref(),
            );
            *rerun = next;
            let rerun_pending_after = next.pending();
            if let Some(notice) = notice {
                self.set_notice(notice);
            }
            if let Some(critical) = critical {
                self.latch_critical(NoticeTopic::Rerun, &critical);
            }
            if rerun_pending_before
                && !rerun_pending_after
                && let Some(ticket) = self.service_tickets.rerun.take()
            {
                self.run_service_best_effort(ServiceInput::ConfirmCommand {
                    generation: ticket.generation,
                    sequence: ticket.sequence,
                });
            }
        }
        if let Some(error) = recording_diagnostics.error.as_deref() {
            let category = recording_diagnostics
                .error_category
                .as_deref()
                .map(crate::session_diagnostics::DiagnosticCategory::from_wire);
            let raw_failure = recording_diagnostics.raw_evidence.error.is_some()
                || recording_diagnostics
                    .raw_evidence
                    .error_category
                    .as_deref()
                    .is_some_and(|category| {
                        matches!(
                            crate::session_diagnostics::DiagnosticCategory::from_wire(category),
                            crate::session_diagnostics::DiagnosticCategory::RecordingRawFinalize
                                | crate::session_diagnostics::DiagnosticCategory::RecordingAbort
                        )
                    });
            let derived_only = !raw_failure
                && (matches!(
                    category,
                    Some(crate::session_diagnostics::DiagnosticCategory::RecordingDerivedOutput)
                ) || (recording_diagnostics.raw_evidence.path.is_some()
                    && matches!(
                        category,
                        Some(
                            crate::session_diagnostics::DiagnosticCategory::RecordingSubmit
                                | crate::session_diagnostics::DiagnosticCategory::RecordingOverflow
                                | crate::session_diagnostics::DiagnosticCategory::PiezoSpool
                                | crate::session_diagnostics::DiagnosticCategory::RecordingFinish
                        )
                    ))
                    || (recording_diagnostics.phase == Some(RecordingPhase::Completed)
                        && recording_diagnostics.outcome == RecordingOutcome::Completed));
            let start_rejected = matches!(
                category,
                Some(crate::session_diagnostics::DiagnosticCategory::RecordingStart)
            ) || recording_diagnostics.phase == Some(RecordingPhase::Idle)
                || (recording_diagnostics.phase == Some(RecordingPhase::Failed)
                    && recording_diagnostics.outcome == RecordingOutcome::Rejected);
            if derived_only {
                self.set_notice(CommandNotice::warning(
                    NoticeTopic::Recording,
                    format!("Raw EVT3 recording saved. Derived MCAP unavailable: {error}"),
                ));
            } else if start_rejected {
                self.latch_critical(
                    NoticeTopic::Recording,
                    &format!("Recording start rejected: {error}"),
                );
            } else {
                self.latch_critical(
                    NoticeTopic::Recording,
                    &format!("Recording backend failure: {error}"),
                );
            }
        }
        self.resolve_pending_on_terminal(observation.message);
    }

    fn reconcile_session(&mut self, observation: &SessionObservation<'_>) -> bool {
        let incoming_generation = observation.incoming_generation;
        let diagnostics_generation = observation
            .diagnostics
            .map(|diagnostics| diagnostics.session_generation)
            .filter(|generation| *generation != 0);
        let current_generation = self.session.generation();
        if incoming_generation
            .zip(current_generation)
            .is_some_and(|(incoming, current)| incoming < current)
        {
            return false;
        }
        let source_changed =
            observation.source.is_some() && observation.source != self.session.source();
        let restarted_without_generation = current_generation.is_some()
            && incoming_generation.is_none()
            && observation.diagnostics.is_none()
            && matches!(
                observation.phase,
                SessionLifecycle::Starting | SessionLifecycle::Running
            );
        let generation = incoming_generation.or(diagnostics_generation);
        if source_changed || restarted_without_generation {
            self.session = WorkerSession::start(observation.source, generation, observation.phase);
            return true;
        }
        if observation.phase == SessionLifecycle::Starting
            && self.session.phase() != Some(SessionLifecycle::Starting)
        {
            self.session = WorkerSession::start(
                observation.source.or(self.session.source()),
                generation,
                observation.phase,
            );
            return true;
        }
        if let Some(incoming) = incoming_generation
            && current_generation.is_some_and(|current| current != incoming)
        {
            self.session = WorkerSession::start(
                observation.source.or(self.session.source()),
                Some(incoming),
                observation.phase,
            );
            return true;
        }
        self.session = std::mem::take(&mut self.session).advanced(
            observation.source,
            observation.phase,
            generation,
        );
        true
    }

    fn accept_diagnostics(&mut self, diagnostics: &capture_protocol::Diagnostics) -> bool {
        let generation = diagnostics.session_generation;
        let sequence = CommandSequence::new(diagnostics.diagnostic_sequence);
        if generation == 0 || sequence.raw() == 0 {
            return false;
        }
        if self.session.generation() != Some(generation) {
            return false;
        }
        if self
            .session
            .diagnostics_sequence()
            .is_some_and(|current| sequence <= current)
        {
            return false;
        }
        self.session.set_diagnostics_sequence(sequence);
        true
    }

    fn resolve_pending_on_terminal(&mut self, session_message: &str) {
        let WorkerSession::Terminal(core) = &mut self.session else {
            return;
        };
        let (next_preview, preview_pending) = core.preview.cancel_pending();
        core.preview = next_preview;
        let (next_recording, recording_pending) = core.recording.cancel_pending();
        core.recording = next_recording;
        let (next_rerun, rerun_pending) = core.rerun.cancel_pending();
        core.rerun = next_rerun;
        if preview_pending || recording_pending || rerun_pending {
            let message = format!(
                "Worker session ended before command state was confirmed: {session_message}"
            );
            self.set_notice(CommandNotice::failure(NoticeTopic::Session, message));
            self.latch_critical(NoticeTopic::Session, session_message);
        }
        self.service_tickets.clear();
        self.sync_recording_context_from_service();
    }

    fn latch_critical(&mut self, topic: NoticeTopic, message: &str) {
        let message = message.trim();
        if message.is_empty() {
            return;
        }
        match &mut self.status {
            CommandStatus::Critical(current) => {
                if current.message == message {
                    return;
                }
                current.message.push_str(". ");
                current.message.push_str(message);
            }
            CommandStatus::Clear | CommandStatus::Notice(_) => {
                self.status = CommandStatus::Critical(CriticalError {
                    topic,
                    message: message.to_owned(),
                });
            }
        }
        self.publish_critical_service_notice(topic, message);
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandState, CommandTransitionError};
    use crate::{
        capture_protocol,
        capture_protocol::Source,
        process_supervisor::{Phase, Snapshot},
    };

    fn rerun_snapshot(
        generation: u64,
        phase: capture_protocol::wire::VisualizationPhase,
    ) -> Snapshot {
        let mut value = snapshot(
            generation,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        );
        value
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .visualization
            .phase = Some(phase);
        value
    }

    #[test]
    fn rerun_unconfirmed_connection_can_be_cancelled_without_claiming_connected() {
        use capture_protocol::{UiCommand, wire::VisualizationPhase};
        let mut state = CommandState::default();
        assert_eq!(state.rerun_command_target(), None);
        state.reconcile(&rerun_snapshot(61, VisualizationPhase::Disabled));
        assert_eq!(
            state.rerun_command_target(),
            Some((UiCommand::EnableRerun, true))
        );
        state
            .request_rerun(true)
            .expect("command state test operation");
        assert!(!state.rerun_action_available());
        state.reconcile(&rerun_snapshot(61, VisualizationPhase::Connecting));
        assert!(!state.rerun_pending());
        assert_eq!(state.rerun_phase(), Some(VisualizationPhase::Connecting));
        assert_eq!(
            state.rerun_command_target(),
            Some((UiCommand::DisableRerun, false))
        );
        state
            .request_rerun(false)
            .expect("command state test operation");
        state.reconcile(&rerun_snapshot(61, VisualizationPhase::Disabled));
        assert!(!state.rerun_pending());
        assert_eq!(
            state.rerun_command_target(),
            Some((UiCommand::EnableRerun, true))
        );
        assert_eq!(state.preview_paused(), Some(false));
        assert_eq!(
            state.recording_phase(),
            Some(capture_protocol::wire::RecordingPhase::Idle)
        );
    }

    #[test]
    fn rerun_failure_can_retry_and_stale_diagnostics_cannot_acknowledge_it() {
        use capture_protocol::{UiCommand, wire::VisualizationPhase};
        let mut state = CommandState::default();
        let mut failed = rerun_snapshot(62, VisualizationPhase::Failed);
        failed
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .visualization
            .error = Some("viewer unavailable".into());
        state.reconcile(&failed);
        assert!(state.has_error());
        assert_eq!(
            state.rerun_command_target(),
            Some((UiCommand::EnableRerun, true))
        );
        state
            .request_rerun(true)
            .expect("command state test operation");
        state.reconcile(&rerun_snapshot(61, VisualizationPhase::Connecting));
        assert!(state.rerun_pending());
        assert!(!state.rerun_action_available());
        state.reconcile(&rerun_snapshot(62, VisualizationPhase::Connecting));
        assert_eq!(state.rerun_phase(), Some(VisualizationPhase::Connecting));
        assert_eq!(
            state.rerun_command_target(),
            Some((UiCommand::DisableRerun, false))
        );
        assert!(state.has_error());
    }

    #[test]
    fn rerun_stream_request_never_starts_a_recording() {
        use capture_protocol::wire::{RecordingPhase, VisualizationPhase};
        let mut state = CommandState::default();
        state.reconcile(&rerun_snapshot(63, VisualizationPhase::Disabled));
        state
            .request_rerun(true)
            .expect("command state test operation");
        assert!(state.rerun_pending());
        assert!(!state.recording_pending());
        assert_eq!(state.recording_phase(), Some(RecordingPhase::Idle));
        state.reconcile(&rerun_snapshot(63, VisualizationPhase::Connected));
        assert!(!state.rerun_pending());
        assert_eq!(state.rerun_phase(), Some(VisualizationPhase::Connected));
        assert_eq!(state.rerun_label(), "Stop Rerun Stream");
        assert!(!state.recording_pending());
        assert_eq!(state.recording_phase(), Some(RecordingPhase::Idle));
        assert_eq!(state.recording_label(), "Start Recording");
    }

    #[test]
    fn command_enqueue_stays_pending_and_rejection_preserves_applied_preview() {
        let mut state = CommandState::default();
        let snapshot = snapshot(41, capture_protocol::wire::RecordingPhase::Idle, false);
        state.reconcile(&snapshot);
        assert_eq!(state.preview_paused(), Some(false));
        state
            .request_preview(true)
            .expect("command state test operation");
        assert!(state.preview_pending());
        assert_eq!(state.preview_paused(), Some(false));
        state.reject_preview("capture command queue is full");
        assert!(!state.preview_pending());
        assert_eq!(state.preview_paused(), Some(false));
        assert!(
            state
                .message()
                .expect("command state test operation")
                .contains("rejected")
        );
        assert!(state.has_error());
    }

    #[test]
    fn pending_commands_reject_duplicate_and_unsolicited_transitions() {
        use capture_protocol::wire::RecordingPhase;
        let mut state = CommandState::default();
        state.reconcile(&snapshot(45, RecordingPhase::Idle, false));

        state
            .request_preview(true)
            .expect("command state test operation");
        assert_eq!(
            state.request_preview(false),
            Err(CommandTransitionError::AlreadyPending)
        );
        assert!(state.preview_pending());
        assert_eq!(state.preview_paused(), Some(false));
        state.reject_preview("queue full");
        state.reject_preview("queue full");
        assert!(!state.preview_pending());
        assert_eq!(state.preview_paused(), Some(false));

        state
            .request_recording_start("/scratch/one.mcap".into())
            .expect("command state test operation");
        assert_eq!(
            state.request_recording_start("/scratch/two.mcap".into()),
            Err(CommandTransitionError::AlreadyPending)
        );
        assert_eq!(
            state.request_recording_stop("/scratch/one.mcap".into()),
            Err(CommandTransitionError::AlreadyPending)
        );
        assert!(state.recording_pending());
        state.reject_recording("not writable");
        state.reject_recording("not writable");
        assert!(!state.recording_pending());
        assert_eq!(state.recording_phase(), Some(RecordingPhase::Idle));
        assert!(state.has_error());
    }

    #[test]
    fn recording_start_and_stop_reject_the_wrong_phase() {
        use capture_protocol::wire::RecordingPhase;
        let mut state = CommandState::default();
        state.reconcile(&snapshot(46, RecordingPhase::Idle, false));
        assert_eq!(
            state.request_recording_stop("/scratch/idle.mcap".into()),
            Err(CommandTransitionError::InvalidPhase)
        );
        assert!(!state.recording_pending());

        state.reconcile(&snapshot(46, RecordingPhase::Recording, false));
        assert_eq!(
            state.request_recording_start("/scratch/active.mcap".into()),
            Err(CommandTransitionError::InvalidPhase)
        );
        state
            .request_recording_stop("/scratch/active.mcap".into())
            .expect("command state test operation");
        assert!(state.recording_pending());
    }

    #[test]
    fn rerun_requests_follow_the_reported_phase() {
        use capture_protocol::wire::VisualizationPhase;
        let mut state = CommandState::default();
        state.reconcile(&rerun_snapshot(47, VisualizationPhase::Disabled));
        assert_eq!(
            state.request_rerun(false),
            Err(CommandTransitionError::InvalidPhase)
        );
        state
            .request_rerun(true)
            .expect("command state test operation");
        assert_eq!(
            state.request_rerun(true),
            Err(CommandTransitionError::AlreadyPending)
        );
        state.reject_rerun("viewer unavailable");
        state.reject_rerun("viewer unavailable");
        assert!(!state.rerun_pending());
        assert_eq!(state.rerun_phase(), Some(VisualizationPhase::Disabled));
        state.reconcile(&rerun_snapshot(47, VisualizationPhase::Connecting));
        assert_eq!(
            state.request_rerun(true),
            Err(CommandTransitionError::InvalidPhase)
        );
        state
            .request_rerun(false)
            .expect("command state test operation");
        assert!(state.rerun_pending());
    }

    #[test]
    fn stale_source_generation_diagnostics_do_not_replace_current_state() {
        let mut state = CommandState::default();
        state.reconcile(&snapshot(
            90,
            capture_protocol::wire::RecordingPhase::Recording,
            true,
        ));
        state.reconcile(&snapshot(
            89,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        ));
        assert_eq!(state.source_generation(), Some(90));
        assert_eq!(
            state.recording_phase(),
            Some(capture_protocol::wire::RecordingPhase::Recording)
        );
        assert_eq!(state.preview_paused(), Some(true));
        let mut stale_new_source =
            snapshot(89, capture_protocol::wire::RecordingPhase::Idle, false);
        stale_new_source.source = Some(Source::Camera);
        state.reconcile(&stale_new_source);
        assert_eq!(state.source_generation(), Some(90));
        assert_eq!(state.preview_paused(), Some(true));
        assert_eq!(
            state.recording_phase(),
            Some(capture_protocol::wire::RecordingPhase::Recording)
        );
    }

    #[test]
    fn explicit_launch_accepts_fresh_generations_without_a_starting_snapshot() {
        let mut state = CommandState::default();
        state.reconcile(&snapshot(
            90,
            capture_protocol::wire::RecordingPhase::Recording,
            true,
        ));
        state
            .request_preview(false)
            .expect("command state test operation");
        state.begin_source(Source::Synthetic);
        state.reconcile(&snapshot(
            1,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        ));
        assert_eq!(state.source_generation(), Some(1));
        assert_eq!(state.preview_paused(), Some(false));
        assert!(!state.preview_pending());
        assert_eq!(
            state.recording_phase(),
            Some(capture_protocol::wire::RecordingPhase::Idle)
        );
        state.reconcile(&snapshot(
            0,
            capture_protocol::wire::RecordingPhase::Recording,
            true,
        ));
        assert_eq!(state.source_generation(), Some(1));
        assert_eq!(state.preview_paused(), Some(false));
    }

    #[test]
    fn recording_is_not_finalized_until_current_path_reports_finalized() {
        let mut state = CommandState::default();
        state.reconcile(&snapshot(
            44,
            capture_protocol::wire::RecordingPhase::Recording,
            false,
        ));
        state
            .request_recording_stop("/scratch/current.mcap".into())
            .expect("command state test operation");
        let mut unrelated = snapshot(44, capture_protocol::wire::RecordingPhase::Completed, true);
        unrelated
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording
            .path = Some("/scratch/old.mcap".into());
        state.reconcile(&unrelated);
        assert!(state.recording_pending());
        assert!(
            !state
                .message()
                .expect("command state test operation")
                .contains("finalized:")
        );
        let mut current = snapshot(44, capture_protocol::wire::RecordingPhase::Completed, true);
        current
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording
            .path = Some("/scratch/current.mcap".into());
        state.reconcile(&current);
        assert!(!state.recording_pending());
        assert_eq!(
            state.message(),
            Some("Recording saved: /scratch/current.mcap")
        );
    }

    #[test]
    fn recorded_failure_is_terminal_and_critical_error_survives_later_status_updates() {
        let mut state = CommandState::default();
        state.reconcile(&snapshot(
            52,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        ));
        state
            .request_recording_start("/scratch/active.mcap".into())
            .expect("command state test operation");
        let mut failed = snapshot(52, capture_protocol::wire::RecordingPhase::Failed, false);
        failed
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording
            .error = Some("disk write failed".into());
        state.reconcile(&failed);
        assert!(!state.recording_pending());
        assert!(
            state
                .message()
                .expect("command state test operation")
                .contains("disk write failed")
        );
        assert!(state.has_error());
        assert!(!state.recording_can_start());
        state.reconcile(&snapshot(
            52,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        ));
        assert!(
            state
                .message()
                .expect("command state test operation")
                .contains("disk write failed")
        );
    }

    #[test]
    fn terminal_session_cannot_report_an_active_or_stoppable_recording() {
        let mut state = CommandState::default();
        let mut active = snapshot(63, capture_protocol::wire::RecordingPhase::Recording, false);
        state.reconcile(&active);
        assert_eq!(state.recording_active(), Some(true));
        assert!(state.recording_can_stop());

        active.phase = Phase::Error;
        active.message = "worker exited while recording".into();
        state.reconcile(&active);
        assert_eq!(state.recording_active(), Some(false));
        assert!(!state.recording_can_stop());
        assert!(!state.recording_can_start());
    }

    #[test]
    fn explicit_idle_start_rejection_clears_only_the_matching_pending_start() {
        use capture_protocol::wire::{RecordingPhase, VisualizationPhase};
        let mut current = snapshot(91, RecordingPhase::Idle, false);
        current
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .visualization
            .phase = Some(VisualizationPhase::Connected);
        current
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .acquisition
            .sensor_clock_us = Some(987_654);
        let mut state = CommandState::default();
        state.reconcile(&current);
        state
            .request_recording_start("/scratch/active.mcap".into())
            .expect("command state test operation");
        state.reconcile(&current);
        assert!(state.recording_pending());

        let mut rejected = current.clone();
        let recording = &mut rejected
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording;
        recording.path = Some("/scratch/other.mcap".into());
        recording.error = Some("live sensor update has no hardware-completion barrier".into());
        state.reconcile(&rejected);
        assert!(state.recording_pending());
        rejected
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording
            .path = Some("/scratch/active.mcap".into());
        rejected
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .diagnostic_sequence += 1;
        state.reconcile(&rejected);
        assert!(!state.recording_pending());
        assert!(state.recording_can_start());
        assert_eq!(state.recording_active(), Some(false));
        assert_eq!(state.recording_phase(), Some(RecordingPhase::Idle));
        assert_eq!(state.preview_paused(), Some(false));
        assert_eq!(state.rerun_phase(), Some(VisualizationPhase::Connected));
        assert_eq!(state.source_generation(), Some(91));
        assert!(
            state
                .message()
                .expect("command state test operation")
                .contains("no hardware-completion barrier")
        );
        assert!(
            !state
                .message()
                .expect("command state test operation")
                .contains("finalized")
        );
        assert_eq!(
            rejected
                .diagnostics
                .as_ref()
                .expect("command state test operation")
                .acquisition
                .sensor_clock_us,
            Some(987_654)
        );
        state.reconcile(&rejected);
        assert!(!state.recording_pending());
    }

    #[test]
    fn stale_diagnostics_sequence_or_generation_cannot_acknowledge_newer_commands() {
        use capture_protocol::wire::{RecordingPhase, VisualizationPhase};
        let mut state = CommandState::default();
        state.reconcile(&snapshot(120, RecordingPhase::Idle, false));
        state
            .request_preview(true)
            .expect("command state test operation");
        let baseline = state
            .diagnostic_sequence()
            .expect("accepted diagnostics tag");
        let mut stale_preview = snapshot(120, RecordingPhase::Idle, true);
        stale_preview
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .diagnostic_sequence = baseline;
        state.reconcile(&stale_preview);
        assert!(state.preview_pending());
        assert_eq!(state.preview_paused(), Some(false));
        let mut stale_generation = snapshot(119, RecordingPhase::Idle, true);
        stale_generation
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .diagnostic_sequence = baseline + 1;
        state.reconcile(&stale_generation);
        assert!(state.preview_pending());
        assert_eq!(state.source_generation(), Some(120));
        state.reconcile(&snapshot(120, RecordingPhase::Idle, true));
        assert!(!state.preview_pending());
        assert_eq!(state.preview_paused(), Some(true));

        state
            .request_recording_start("/scratch/next.mcap".into())
            .expect("command state test operation");
        let mut stale_recording = snapshot(120, RecordingPhase::Recording, false);
        stale_recording
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording
            .path = Some("/scratch/next.mcap".into());
        stale_recording
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .diagnostic_sequence = state
            .diagnostic_sequence()
            .expect("accepted diagnostics tag");
        state.reconcile(&stale_recording);
        assert!(state.recording_pending());
        assert_eq!(state.recording_phase(), Some(RecordingPhase::Idle));
        let mut started = snapshot(120, RecordingPhase::Recording, false);
        started
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording
            .path = Some("/scratch/next.mcap".into());
        state.reconcile(&started);
        assert!(!state.recording_pending());
        assert_eq!(state.recording_active(), Some(true));

        state
            .request_rerun(true)
            .expect("command state test operation");
        let mut stale_rerun = snapshot(120, RecordingPhase::Recording, false);
        stale_rerun
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .visualization
            .phase = Some(VisualizationPhase::Connected);
        stale_rerun
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .diagnostic_sequence = state
            .diagnostic_sequence()
            .expect("accepted diagnostics tag");
        state.reconcile(&stale_rerun);
        assert!(state.rerun_pending());
        state.reconcile(&rerun_snapshot(120, VisualizationPhase::Connected));
        assert!(!state.rerun_pending());
    }

    #[test]
    fn rejected_start_allows_retry_but_incomplete_terminal_outcomes_do_not() {
        use capture_protocol::wire::{RecordingOutcome, RecordingPhase};
        let mut state = CommandState::default();
        state.reconcile(&snapshot(130, RecordingPhase::Idle, false));
        state
            .request_recording_start("/scratch/rejected.mcap".into())
            .expect("command state test operation");
        let mut rejected = snapshot(130, RecordingPhase::Failed, false);
        {
            let recording = &mut rejected
                .diagnostics
                .as_mut()
                .expect("command state test operation")
                .recording;
            recording.path = Some("/scratch/rejected.mcap".into());
            recording.outcome = RecordingOutcome::Rejected;
            recording.error = Some("destination is not writable".into());
        }
        state.reconcile(&rejected);
        assert!(!state.recording_pending());
        assert_eq!(state.recording_phase(), Some(RecordingPhase::Failed));
        assert_eq!(state.recording_outcome(), RecordingOutcome::Rejected);
        assert!(state.recording_can_start());
        assert_eq!(state.recording_active(), Some(false));

        state
            .request_recording_start("/scratch/retry.mcap".into())
            .expect("command state test operation");
        let mut incomplete = snapshot(130, RecordingPhase::Failed, false);
        {
            let recording = &mut incomplete
                .diagnostics
                .as_mut()
                .expect("command state test operation")
                .recording;
            recording.path = Some("/scratch/retry.mcap".into());
            recording.outcome = RecordingOutcome::FailedIncomplete;
            recording.error = Some("writer failed after admission".into());
        }
        state.reconcile(&incomplete);
        assert!(!state.recording_pending());
        assert_eq!(
            state.recording_outcome(),
            RecordingOutcome::FailedIncomplete
        );
        assert!(!state.recording_can_start());
    }

    #[gpui::test]
    async fn native_worker_pipe_acknowledges_preview_and_recording_without_stopping_preview(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            backend_paths,
            capture_protocol::UiCommand,
            process_supervisor::{Launch, Supervisor},
        };
        use std::{
            path::PathBuf,
            time::{Duration, Instant, SystemTime, UNIX_EPOCH},
        };

        cx.executor().allow_parking();
        let deadline = Instant::now() + Duration::from_secs(30);
        let supervisor = Supervisor::new();
        let executor = cx.background_executor.clone();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                Launch {
                    program: backend_paths::native_replay_worker(),
                    args: vec![
                        "synthetic".into(),
                        "--accumulation-ms".into(),
                        "50".into(),
                        "--preview-fps".into(),
                        "30".into(),
                    ],
                    output: PathBuf::new(),
                    telemetry: true,
                },
                Some(Source::Synthetic),
            )
            .expect("command state test operation");
        let mut command_state = CommandState::default();
        let mut snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "worker session ready",
            |snapshot| {
                snapshot.phase == Phase::Running
                    && snapshot.frame.is_some()
                    && snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                        diagnostics.recording.phase
                            == Some(capture_protocol::wire::RecordingPhase::Idle)
                    })
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert_eq!(command_state.preview_paused(), Some(false));

        supervisor
            .command(UiCommand::PausePreview, String::new(), 0)
            .expect("command state test operation");
        command_state
            .request_preview(true)
            .expect("command state test operation");
        snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "preview pause diagnostics",
            |snapshot| {
                snapshot
                    .diagnostics
                    .as_ref()
                    .is_some_and(|diagnostics| diagnostics.preview.paused)
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert!(!command_state.preview_pending());
        assert_eq!(command_state.preview_paused(), Some(true));

        supervisor
            .command(UiCommand::ResumePreview, String::new(), 0)
            .expect("command state test operation");
        command_state
            .request_preview(false)
            .expect("command state test operation");
        snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "preview resume diagnostics",
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    !diagnostics.preview.paused && diagnostics.preview.sequence.is_some()
                })
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert_eq!(command_state.preview_paused(), Some(false));

        let scratch = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("command state test operation")
            .as_nanos();
        let output = scratch.join(format!(
            "capture-command-state-{}-{nonce}.mcap",
            std::process::id()
        ));
        let output_text = output.display().to_string();
        supervisor
            .command(UiCommand::StartRecording, output_text.clone(), 50)
            .expect("command state test operation");
        command_state
            .request_recording_start(output_text.clone())
            .expect("command state test operation");
        snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "recording start diagnostics",
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.phase
                        == Some(capture_protocol::wire::RecordingPhase::Recording)
                        && diagnostics.recording.path.as_deref() == Some(output_text.as_str())
                })
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert!(!command_state.recording_pending());
        assert_eq!(command_state.recording_active(), Some(true));

        supervisor
            .command(UiCommand::StopRecording, String::new(), 0)
            .expect("command state test operation");
        command_state
            .request_recording_stop(output_text.clone())
            .expect("command state test operation");
        snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "recording finalization diagnostics",
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.finalized
                        && diagnostics.recording.path.as_deref() == Some(output_text.as_str())
                        && matches!(
                            diagnostics.recording.phase,
                            Some(capture_protocol::wire::RecordingPhase::Idle)
                                | Some(capture_protocol::wire::RecordingPhase::Completed)
                        )
                })
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert!(!command_state.recording_pending());
        assert!(
            command_state
                .message()
                .expect("command state test operation")
                .contains(&format!("Recording saved: {output_text}")),
            "unexpected command state message: {:?}",
            command_state.message()
        );
        assert_eq!(command_state.preview_paused(), Some(false));

        let inactive_supervisor = Supervisor::new();
        let error = inactive_supervisor
            .command(UiCommand::PausePreview, String::new(), 0)
            .unwrap_err();
        command_state
            .request_preview(true)
            .expect("command state test operation");
        command_state.reject_preview(&error);
        assert_eq!(command_state.preview_paused(), Some(false));
        assert!(!command_state.preview_pending());
        supervisor.stop();
        let _ = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "worker shutdown completion",
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        )
        .await;
    }

    async fn wait_for_snapshot(
        supervisor: &crate::process_supervisor::Supervisor,
        subscription: &crate::process_supervisor::SnapshotSubscription,
        executor: &gpui::BackgroundExecutor,
        deadline: std::time::Instant,
        stage: &'static str,
        predicate: impl Fn(&Snapshot) -> bool,
    ) -> Snapshot {
        use std::{
            future::{Future, poll_fn},
            task::Poll,
        };

        loop {
            let snapshot = supervisor.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let mut changed = Box::pin(subscription.changed());
            let mut timeout = Box::pin(executor.timer(remaining));
            let changed = poll_fn(|context| {
                if let Poll::Ready(changed) = changed.as_mut().poll(context) {
                    Poll::Ready(changed)
                } else if timeout.as_mut().poll(context).is_ready() {
                    Poll::Ready(false)
                } else {
                    Poll::Pending
                }
            })
            .await;
            let evidence = supervisor.snapshot();
            assert!(
                changed,
                "worker watchdog expired at {stage}: phase={:?}, message={}, source={:?}, stderr={}, frame_sequence={:?}, configuration_generation={:?}, diagnostics={:?}",
                evidence.phase,
                evidence.message,
                evidence.source,
                evidence.stderr,
                evidence.frame.as_ref().map(|frame| frame.sequence),
                evidence
                    .configuration_state
                    .as_ref()
                    .map(|state| state.session_generation),
                evidence.diagnostics
            );
        }
    }

    fn snapshot(
        generation: u64,
        recording_phase: capture_protocol::wire::RecordingPhase,
        preview_paused: bool,
    ) -> Snapshot {
        use capture_protocol::{
            AcquisitionDiagnostics, Diagnostics, PreviewDiagnostics, RecordingDiagnostics,
            VisualizationDiagnostics,
        };
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQUENCE: AtomicU64 = AtomicU64::new(1);
        let diagnostic_sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut snapshot = Snapshot {
            phase: Phase::Running,
            source: Some(Source::Synthetic),
            ..Snapshot::default()
        };
        let configuration = crate::capture_protocol::configuration::ConfigurationState {
            session_generation: generation,
            request_id: 1,
            requested: Default::default(),
            current: None,
            current_origin: capture_protocol::wire::ValueOrigin::Unknown,
            applied: None,
            applied_origin: capture_protocol::wire::ValueOrigin::Unknown,
            apply_status: capture_protocol::wire::ApplyStatus::NotRequested,
            readback_mode: capture_protocol::wire::ReadbackMode::Unavailable,
            acknowledged_request_id: 0,
            transport: Default::default(),
            visualization: Default::default(),
            recording: crate::capture_protocol::configuration::RecordingState {
                session_generation: generation,
                ..Default::default()
            },
            error: None,
        };
        snapshot.configuration_state = Some(configuration);
        snapshot.diagnostics = Some(Diagnostics {
            acquisition: AcquisitionDiagnostics {
                sensor_clock_us: None,
                total_events: None,
                positive_events: None,
                negative_events: None,
                total_rate_hz: None,
                positive_rate_hz: None,
                negative_rate_hz: None,
                backlog: None,
                dropped_packets: None,
                dropped_packets_available: false,
                delivery_latency_ms: None,
                driver_status_available: false,
                representative_window: None,
            },
            recording: RecordingDiagnostics {
                phase: Some(recording_phase),
                path: Some("/scratch/active.mcap".into()),
                bytes_written: Some(0),
                events_written: Some(0),
                triggers_written: Some(0),
                queue_bytes: Some(0),
                finalized: recording_phase == capture_protocol::wire::RecordingPhase::Completed,
                error: None,
                error_category: None,
                outcome: capture_protocol::wire::RecordingOutcome::Unknown,
                raw_evidence: Default::default(),
                derived_mcap: Default::default(),
            },
            preview: PreviewDiagnostics {
                display_adjustment: None,
                sequence: Some(1),
                fps: Some(30.0),
                accumulation_ms: Some(50),
                paused: preview_paused,
                skipped_batches: Some(0),
                processing_ms: Some(0.0),
            },
            visualization: VisualizationDiagnostics {
                phase: Some(capture_protocol::wire::VisualizationPhase::Disabled),
                sampled_events: Some(0),
                skipped_batches: Some(0),
                queue_bytes: Some(0),
                error: None,
            },
            session_generation: generation,
            diagnostic_sequence,
            piezo: Default::default(),
        });
        snapshot
    }

    #[test]
    fn raw_evidence_path_confirms_recording_and_derived_failure_stays_noncritical() {
        use capture_protocol::wire::{RecordingOutcome, RecordingPhase};
        let mut state = CommandState::default();
        state.begin_source(capture_protocol::Source::Synthetic);
        state.reconcile(&snapshot(71, RecordingPhase::Idle, false));
        state
            .request_recording_start("/scratch/trial.mcap".into())
            .expect("command state test operation");
        let mut starting = snapshot(71, RecordingPhase::Recording, false);
        starting
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording
            .path = Some("/scratch/trial.evt3".into());
        state.reconcile(&starting);
        assert!(!state.recording_pending());
        assert_eq!(state.recording_phase(), Some(RecordingPhase::Recording));
        assert!(
            state
                .message()
                .expect("command state test operation")
                .contains("Recording to"),
            "{:?}",
            state.message()
        );

        state
            .request_recording_stop("/scratch/trial.mcap".into())
            .expect("command state test operation");
        let mut completed = snapshot(71, RecordingPhase::Completed, false);
        {
            let recording = &mut completed
                .diagnostics
                .as_mut()
                .expect("command state test operation")
                .recording;
            recording.path = Some("/scratch/trial.evt3".into());
            recording.finalized = true;
            recording.outcome = RecordingOutcome::Completed;
            recording.error = Some("writer failed".into());
        }
        state.reconcile(&completed);
        assert!(!state.recording_pending());
        assert!(!state.has_error());
        assert!(
            state
                .message()
                .expect("command state test operation")
                .contains("Derived MCAP unavailable")
        );
    }

    #[test]
    fn commands_require_an_attached_session_and_end_with_a_terminal_session() {
        use capture_protocol::wire::RecordingPhase;
        let mut state = CommandState::default();
        for result in [
            state.request_preview(true),
            state.request_recording_start("/scratch/idle.mcap".into()),
            state.request_recording_stop("/scratch/idle.mcap".into()),
            state.request_rerun(true),
        ] {
            assert_eq!(result, Err(CommandTransitionError::NotAttached));
        }
        state.begin_source(Source::Synthetic);
        assert_eq!(
            state.request_preview(true),
            Err(CommandTransitionError::NotAttached)
        );
        state.reconcile(&snapshot(64, RecordingPhase::Idle, false));
        assert!(state.request_preview(true).is_ok());
        assert!(state.preview_pending());

        let mut terminal = snapshot(64, RecordingPhase::Idle, true);
        terminal.phase = Phase::Error;
        terminal.message = "worker exited".into();
        state.reconcile(&terminal);
        assert!(!state.preview_pending());
        assert_eq!(state.source_generation(), Some(64));
        assert_eq!(
            state.request_preview(false),
            Err(CommandTransitionError::SessionEnded)
        );
        assert_eq!(
            state.request_recording_start("/scratch/next.mcap".into()),
            Err(CommandTransitionError::SessionEnded)
        );
        assert_eq!(
            state.request_rerun(true),
            Err(CommandTransitionError::SessionEnded)
        );
    }

    #[test]
    fn typed_control_delivery_failure_cancels_only_the_matching_pending_command() {
        use super::{CommandDeliveryCause, ControlDeliveryFailure};
        use capture_protocol::UiCommand;
        use capture_protocol::wire::RecordingPhase;
        let mut state = CommandState::default();
        state.reconcile(&snapshot(65, RecordingPhase::Idle, false));
        state
            .request_preview(true)
            .expect("command state test operation");
        state
            .request_rerun(true)
            .expect("command state test operation");

        let preview_failure = ControlDeliveryFailure {
            command: UiCommand::PausePreview,
            cause: CommandDeliveryCause::Closed,
        };
        state.reconcile_with_delivery(
            &snapshot(65, RecordingPhase::Idle, false),
            Some(&preview_failure),
        );
        assert!(!state.preview_pending());
        assert!(state.rerun_pending());
        assert!(state.has_error());
        assert!(
            state
                .message()
                .expect("command state test operation")
                .contains("Pause preview command failed: the worker control pipe is closed")
        );

        let rerun_failure = ControlDeliveryFailure {
            command: UiCommand::EnableRerun,
            cause: CommandDeliveryCause::TimedOut,
        };
        state.observe_control_delivery_failure(&rerun_failure);
        assert!(!state.rerun_pending());
        assert!(
            state
                .message()
                .expect("command state test operation")
                .contains("Open in Rerun command failed: the worker control pipe timed out")
        );
    }

    #[test]
    fn detached_session_cannot_report_commands_or_stale_generations() {
        use capture_protocol::wire::RecordingPhase;
        let mut state = CommandState::default();
        assert_eq!(state.source_generation(), None);
        assert_eq!(state.preview_paused(), None);
        assert_eq!(state.recording_phase(), None);
        assert_eq!(state.recording_active(), None);
        assert!(!state.recording_can_start());
        assert!(!state.recording_can_stop());
        assert_eq!(state.rerun_command_target(), None);
        assert_eq!(state.recording_label(), "Recording Unavailable");
        assert_eq!(state.preview_label(), "Preview Unavailable");
        assert_eq!(state.rerun_label(), "Rerun Unavailable");

        state.reconcile(&snapshot(66, RecordingPhase::Recording, false));
        assert_eq!(state.recording_active(), Some(true));
        state.reconcile(&snapshot(65, RecordingPhase::Idle, false));
        assert_eq!(state.source_generation(), Some(66));
        assert_eq!(state.recording_active(), Some(true));
    }

    #[test]
    fn command_problems_expose_typed_severity_and_topic() {
        use super::{NoticeSeverity, NoticeTopic};
        let mut state = CommandState::default();
        assert_eq!(state.notice_severity(), None);
        assert!(state.problem().is_none());

        state.reject_recording("Recording is blocked until the bench displays are darkened.");
        let problem = state.problem().expect("recording rejection problem");
        assert_eq!(problem.severity, NoticeSeverity::Failure);
        assert_eq!(problem.topic, NoticeTopic::Recording);
        assert_eq!(
            problem.message,
            "Recording is blocked until the bench displays are darkened."
        );
        assert_eq!(state.notice_severity(), Some(NoticeSeverity::Failure));
        assert!(state.has_error());

        let mut preview = CommandState::default();
        preview.reconcile(&snapshot(
            69,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        ));
        preview
            .request_recording_start("/scratch/trial.mcap".into())
            .expect("command state test operation");
        assert_eq!(preview.notice_severity(), Some(NoticeSeverity::Progress));
        assert!(preview.problem().is_none());
        preview.reject_preview("worker busy");
        let problem = preview.problem().expect("preview rejection problem");
        assert_eq!(problem.severity, NoticeSeverity::Failure);
        assert_eq!(problem.topic, NoticeTopic::Preview);
        assert_eq!(problem.message, "worker busy");
        let notice = match &preview.status {
            super::CommandStatus::Notice(notice) => &notice.notice,
            other => panic!("expected command notice, got {other:?}"),
        };
        assert_eq!(
            notice.severity.placement(),
            app_service_core::NoticePlacement::SideTray
        );
        assert!(!notice.severity.placement().layout_shift());
        let mut center = app_service_core::NotificationCenter::default();
        let admission = center
            .publish(
                app_service_core::Notice::new(
                    notice.severity,
                    notice.topic,
                    notice.code,
                    notice.message.clone(),
                )
                .with_detail(notice.detail.clone().unwrap_or_default()),
                app_service_core::NoticeSurface::Diagnostics,
            )
            .expect("publish command problem");
        assert_eq!(
            admission.id(),
            center
                .publish(
                    app_service_core::Notice::new(
                        notice.severity,
                        notice.topic,
                        notice.code,
                        notice.message.clone(),
                    ),
                    app_service_core::NoticeSurface::Toolbar,
                )
                .expect("deduplicate command problem")
                .id()
        );
        assert_eq!(center.total_deduplicated(), 1);
        assert!(center.all_layout_neutral());
    }

    #[test]
    fn live_derived_failure_is_noncritical_while_raw_finalize_failure_is_trial_critical() {
        use capture_protocol::wire::{
            DerivedMcapPhase, RawEvidencePhase, RecordingOutcome, RecordingPhase,
        };
        let mut state = CommandState::default();
        state.begin_source(capture_protocol::Source::Synthetic);
        let mut live = snapshot(74, RecordingPhase::Recording, false);
        {
            let recording = &mut live
                .diagnostics
                .as_mut()
                .expect("command state test operation")
                .recording;
            recording.path = Some("/scratch/live.mcap".into());
            recording.error = Some("derived event MCAP: live MCAP write failed".into());
            recording.error_category = Some("recording_submit".into());
            recording.raw_evidence.phase = Some(RawEvidencePhase::Recording);
            recording.raw_evidence.path = Some("/scratch/live.evt3".into());
            recording.derived_mcap.phase = Some(DerivedMcapPhase::LiveUnavailable);
            recording.derived_mcap.path = Some("/scratch/live.mcap".into());
            recording.derived_mcap.error = Some("live MCAP write failed".into());
            recording.derived_mcap.error_category = Some("recording_submit".into());
        }
        state.reconcile(&live);
        assert!(!state.has_error(), "{:?}", state.message());
        assert!(
            state
                .message()
                .is_some_and(|message| message.contains("Derived MCAP unavailable")),
            "{:?}",
            state.message()
        );

        let mut raw = CommandState::default();
        raw.begin_source(capture_protocol::Source::Synthetic);
        let mut failed = snapshot(75, RecordingPhase::Failed, false);
        {
            let recording = &mut failed
                .diagnostics
                .as_mut()
                .expect("command state test operation")
                .recording;
            recording.path = Some("/scratch/live.mcap".into());
            recording.outcome = RecordingOutcome::FailedIncomplete;
            recording.error = Some("raw finalize failed".into());
            recording.error_category = Some("recording_raw_finalize".into());
            recording.raw_evidence.phase = Some(RawEvidencePhase::Failed);
            recording.raw_evidence.path = Some("/scratch/live.evt3".into());
            recording.raw_evidence.error = Some("raw finalize failed".into());
            recording.raw_evidence.error_category = Some("recording_raw_finalize".into());
        }
        raw.reconcile(&failed);
        assert!(raw.has_error(), "{:?}", raw.message());
        assert!(
            raw.message()
                .is_some_and(|message| message.contains("raw finalize failed")),
            "{:?}",
            raw.message()
        );
    }

    #[test]
    fn production_command_state_tracks_real_revisions_invalidates_and_rejects_stale_confirmation() {
        use app_service_core::{
            HardwareObservation, HardwarePresence, RecordingFailure,
            RecordingPhase as CoreRecordingPhase, SessionGeneration as CoreSessionGeneration,
            ThemeMode,
        };
        use capture_protocol::wire::RecordingPhase;
        let mut state = CommandState::default();
        assert!(state.service().notices().all_layout_neutral());
        let settings = app_service_core::Settings::default();
        state.sync_core_settings(settings.clone());
        state.reconcile(&snapshot(81, RecordingPhase::Idle, false));
        state.observe_destination(Some("/scratch/one.mcap".into()));
        state
            .request_recording_start("/scratch/one.mcap".into())
            .expect("command state test operation");
        let frozen = state
            .session
            .core()
            .expect("attached core")
            .frozen_recording_context
            .expect("frozen start context");
        assert_eq!(frozen.session_generation(), CoreSessionGeneration::new(81));
        assert_eq!(frozen.calibration_revision(), 1);
        assert_eq!(frozen.settings_revision(), 1);
        assert_eq!(frozen.destination_revision(), 1);
        let mut changed = settings;
        changed.theme = ThemeMode::Light;
        state.sync_core_settings(changed);
        assert!(
            state
                .session
                .core()
                .expect("attached core")
                .frozen_recording_context
                .is_none()
        );
        assert!(!state.recording_pending());
        assert!(matches!(
            &state.service_state().recording_phase,
            CoreRecordingPhase::Failed(RecordingFailure::Invalidated { .. })
        ));
        let mut stale = snapshot(81, RecordingPhase::Recording, false);
        stale
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording
            .path = Some("/scratch/one.mcap".into());
        state.reconcile(&stale);
        assert!(
            state
                .session
                .core()
                .expect("attached core")
                .frozen_recording_context
                .is_none()
        );
        assert!(matches!(
            &state.service_state().recording_phase,
            CoreRecordingPhase::Failed(RecordingFailure::Invalidated { .. })
        ));
        state.observe_destination(Some("/scratch/two.mcap".into()));
        state
            .request_recording_start("/scratch/two.mcap".into())
            .expect("command state test operation");
        let frozen = state
            .session
            .core()
            .expect("attached core")
            .frozen_recording_context
            .expect("frozen after real settings and destination changes");
        assert_eq!(frozen.settings_revision(), 2);
        assert_eq!(frozen.destination_revision(), 2);
        state.observe_calibration_revision(2);
        assert!(
            state
                .session
                .core()
                .expect("attached core")
                .frozen_recording_context
                .is_none()
        );
        assert!(!state.recording_pending());
        assert!(matches!(
            &state.service_state().recording_phase,
            CoreRecordingPhase::Failed(RecordingFailure::Invalidated { .. })
        ));
        state.observe_destination(Some("/scratch/three.mcap".into()));
        state
            .request_recording_start("/scratch/three.mcap".into())
            .expect("command state test operation");
        let frozen = state
            .session
            .core()
            .expect("attached core")
            .frozen_recording_context
            .expect("frozen after calibration change");
        assert_eq!(frozen.calibration_revision(), 2);
        assert_eq!(frozen.settings_revision(), 2);
        assert_eq!(frozen.destination_revision(), 3);
        let mut confirmed = snapshot(81, RecordingPhase::Recording, false);
        confirmed
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording
            .path = Some("/scratch/three.mcap".into());
        state.reconcile(&confirmed);
        assert!(!state.recording_pending());
        assert!(state.service_state().frozen_context.is_some());
        state.observe_hardware(HardwareObservation {
            piezo: HardwarePresence::Available,
            ..HardwareObservation::default()
        });
        assert!(
            state
                .session
                .core()
                .expect("attached core")
                .frozen_recording_context
                .is_none()
        );
        assert!(matches!(
            &state.service_state().recording_phase,
            CoreRecordingPhase::Failed(RecordingFailure::Invalidated {
                cause: app_service_core::InvalidationCause::HardwareTopologyChanged,
                ..
            })
        ));
    }

    #[test]
    fn recording_context_freezes_and_invalidates_with_shared_policy() {
        use app_service_core::{
            ContextChange, InvalidationCause, SessionGeneration as CoreSessionGeneration,
        };
        use capture_protocol::wire::RecordingPhase;
        let mut state = CommandState::default();
        state.reconcile(&snapshot(71, RecordingPhase::Idle, false));
        assert!(
            state
                .session
                .core()
                .expect("attached core")
                .frozen_recording_context
                .is_none()
        );
        state
            .request_recording_start("/scratch/trial.mcap".into())
            .expect("command state test operation");
        let frozen = state
            .session
            .core()
            .expect("attached core")
            .frozen_recording_context
            .expect("frozen start context");
        assert_eq!(frozen.session_generation(), CoreSessionGeneration::new(71));
        assert_eq!(frozen.calibration_revision(), 1);
        assert_eq!(frozen.settings_revision(), 1);
        assert_eq!(frozen.destination_revision(), 1);
        assert_eq!(
            frozen.drift(ContextChange::Session(CoreSessionGeneration::new(71))),
            None
        );
        assert_eq!(
            frozen.drift(ContextChange::Session(CoreSessionGeneration::new(72))),
            Some(InvalidationCause::SessionGenerationChanged)
        );
        assert_eq!(
            frozen.drift(ContextChange::Settings(2)),
            Some(InvalidationCause::SettingsChanged)
        );
        let mut recording = snapshot(71, RecordingPhase::Recording, false);
        recording
            .diagnostics
            .as_mut()
            .expect("command state test operation")
            .recording
            .path = Some("/scratch/trial.mcap".into());
        state.reconcile(&recording);
        assert!(!state.recording_pending());
        assert_eq!(
            state
                .session
                .core()
                .expect("attached core")
                .frozen_recording_context
                .expect("frozen active context")
                .session_generation(),
            CoreSessionGeneration::new(71)
        );
        let mut terminal = recording;
        terminal.phase = Phase::Error;
        terminal.message = "worker exited".into();
        state.reconcile(&terminal);
        assert!(
            state
                .session
                .core()
                .expect("terminal core")
                .frozen_recording_context
                .is_none()
        );
        assert_eq!(state.recording_active(), Some(false));

        let mut rejected = CommandState::default();
        rejected.reconcile(&snapshot(72, RecordingPhase::Idle, false));
        rejected
            .request_recording_start("/scratch/rejected.mcap".into())
            .expect("command state test operation");
        rejected.reject_recording("worker busy");
        assert!(
            rejected
                .session
                .core()
                .expect("attached core")
                .frozen_recording_context
                .is_none()
        );
    }
}
