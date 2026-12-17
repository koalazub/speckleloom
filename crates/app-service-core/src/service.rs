use crate::bridge::{
    BoundedCommandQueue, BridgeIntent, BridgeIntentError, BridgeQueuePolicy,
    MAX_BRIDGE_QUEUE_COMMANDS, QueueRejection, VoiceIntent, bounded_display_transcript,
};
use crate::command::{
    CommandRejection, CommandRequest, CommandSequence, CommandSource, ServiceCommand,
    ServiceSource, SessionGeneration, SessionLifecycle,
};
use crate::hardware::{
    HardwareBlockReason, HardwareObservation, HardwareRequirements, ReconcilePlan, reconcile,
};
use crate::notification::{
    MAX_ACTIVE_NOTICES, Notice, NoticeAdmission, NoticeCode, NoticePlacement, NoticePublishError,
    NoticeSeverity, NoticeSurface, NoticeTopic, NotificationCenter,
};
use crate::recording::{
    ContextChange, ContextInvalidation, FrozenRecordingContext, InvalidationCause,
    PreparationError, PreparationStep, PreparationTracker, RecordingDestination, RecordingError,
    RecordingPhase, RecordingPolicy,
};
use crate::settings::{Settings, SettingsCommand, SettingsError, SettingsPolicy};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppServiceConfig {
    pub bridge_capacity: usize,
    pub notice_capacity: usize,
    pub destination_revision: u64,
}

impl Default for AppServiceConfig {
    fn default() -> Self {
        Self {
            bridge_capacity: MAX_BRIDGE_QUEUE_COMMANDS,
            notice_capacity: MAX_ACTIVE_NOTICES,
            destination_revision: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingSlotCommand {
    command: ServiceCommand,
    sequence: CommandSequence,
    generation: SessionGeneration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandSlot {
    pending: Option<PendingSlotCommand>,
    last_command: Option<ServiceCommand>,
}

impl CommandSlot {
    fn new() -> Self {
        Self {
            pending: None,
            last_command: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceInput {
    ObserveSession {
        generation: SessionGeneration,
        lifecycle: SessionLifecycle,
    },
    ObserveSource {
        source: ServiceSource,
    },
    ObserveCalibration {
        revision: u64,
    },
    ObserveDestination {
        revision: u64,
    },
    ObserveRecordingActive {
        destination: RecordingDestination,
    },
    ObserveHardware {
        observation: HardwareObservation,
    },
    ApplySettings {
        commands: Vec<SettingsCommand>,
    },
    LoadSettings {
        settings: Box<Settings>,
        recovered_corrupt: bool,
    },
    AdmitCommand {
        request: CommandRequest,
    },
    SubmitCommand {
        command: ServiceCommand,
        source: CommandSource,
    },
    BridgeToolCall {
        tool: String,
        destination: Option<String>,
    },
    VoiceTranscript {
        transcript: String,
    },
    DrainBridgeQueue,
    ConfirmCommand {
        generation: SessionGeneration,
        sequence: CommandSequence,
    },
    RejectCommand {
        generation: SessionGeneration,
        sequence: CommandSequence,
        reason: String,
    },
    PreparationStep {
        step: PreparationStep,
    },
    PreparationFailed {
        step: PreparationStep,
        reason: String,
    },
    PreparationRetry,
    PublishNotice {
        notice: Notice,
        surface: NoticeSurface,
    },
    DismissNotice {
        id: u64,
    },
    ResetSession,
    BridgeClosed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceEffect {
    Dispatch {
        generation: SessionGeneration,
        sequence: CommandSequence,
        command: ServiceCommand,
        source: CommandSource,
        destination: Option<RecordingDestination>,
    },
    CommandSettled {
        command: ServiceCommand,
        sequence: CommandSequence,
    },
    CommandRejected {
        command: ServiceCommand,
        sequence: CommandSequence,
    },
    RecordingStarted {
        destination: RecordingDestination,
        frozen: FrozenRecordingContext,
    },
    RecordingStopped {
        destination: RecordingDestination,
    },
    ContextInvalidated {
        cause: InvalidationCause,
        destination: Option<RecordingDestination>,
        pending_sequence: Option<CommandSequence>,
    },
    HardwareReconcile {
        plan: ReconcilePlan,
    },
    SettingsChanged {
        revision: u64,
    },
    CommandQueued {
        command: ServiceCommand,
        source: CommandSource,
    },
    BridgeClosed {
        dropped: usize,
    },
    BridgeSnapshotRequested,
    VoiceIgnored {
        displayed: String,
    },
    NoticePublished {
        id: u64,
        severity: NoticeSeverity,
        placement: NoticePlacement,
    },
    NoticeDeduplicated {
        id: u64,
    },
    NoticeDismissed {
        id: u64,
    },
    NoticeRejected {
        code: u32,
    },
    PreparationAdvanced {
        step: PreparationStep,
        ready: bool,
    },
    PreparationFailed {
        step: PreparationStep,
    },
    PreparationRetried,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceRejection {
    Command(CommandRejection),
    Recording(RecordingError),
    BridgeIntent(BridgeIntentError),
    BridgeQueue(QueueRejection),
    VoiceDisabled,
    Preparation(PreparationError),
    StaleCalibration {
        current: u64,
        observed: u64,
    },
    StaleSession {
        current: SessionGeneration,
        observed: SessionGeneration,
    },
    StaleDestination {
        current: u64,
        observed: u64,
    },
    Notice(NoticePublishError),
    NoticeMissing(u64),
    Settings(SettingsError),
    UnknownCompletion {
        sequence: CommandSequence,
    },
    InvalidInput,
}

impl ServiceRejection {
    pub const fn code(&self) -> u32 {
        match self {
            Self::Command(rejection) => rejection.code(),
            Self::Recording(error) => 20 + error.code(),
            Self::BridgeIntent(error) => 30 + error.code(),
            Self::BridgeQueue(rejection) => 40 + rejection.code(),
            Self::VoiceDisabled => 45,
            Self::Preparation(error) => 50 + error.code(),
            Self::StaleCalibration { .. } => 61,
            Self::StaleSession { .. } => 62,
            Self::Notice(error) => 63 + error.code(),
            Self::NoticeMissing(_) => 66,
            Self::Settings(_) => 67,
            Self::UnknownCompletion { .. } => 68,
            Self::InvalidInput => 69,
            Self::StaleDestination { .. } => 70,
        }
    }

    pub fn category(&self) -> &'static str {
        match self {
            Self::Command(_) => "command",
            Self::Recording(_) => "recording",
            Self::BridgeIntent(_) => "bridge_intent",
            Self::BridgeQueue(_) => "bridge_queue",
            Self::VoiceDisabled => "voice_disabled",
            Self::Preparation(_) => "preparation",
            Self::StaleCalibration { .. } => "stale_calibration",
            Self::StaleSession { .. } => "stale_session",
            Self::Notice(_) => "notice",
            Self::NoticeMissing(_) => "notice_missing",
            Self::Settings(_) => "settings",
            Self::UnknownCompletion { .. } => "unknown_completion",
            Self::InvalidInput => "invalid_input",
            Self::StaleDestination { .. } => "stale_destination",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceResult {
    pub effects: Vec<ServiceEffect>,
    pub rejection: Option<ServiceRejection>,
}

impl ServiceResult {
    pub fn ok(effects: Vec<ServiceEffect>) -> Self {
        Self {
            effects,
            rejection: None,
        }
    }

    pub fn rejected(rejection: ServiceRejection) -> Self {
        Self {
            effects: Vec::new(),
            rejection: Some(rejection),
        }
    }

    pub fn is_ok(&self) -> bool {
        self.rejection.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceStateView {
    pub session_generation: SessionGeneration,
    pub lifecycle: SessionLifecycle,
    pub source: ServiceSource,
    pub calibration_revision: u64,
    pub settings_revision: u64,
    pub destination_revision: u64,
    pub hardware_generation: u64,
    pub hardware_blocking: Option<HardwareBlockReason>,
    pub hardware_ready: bool,
    pub preparation_ready: bool,
    pub recording_phase: RecordingPhase,
    pub frozen_context: Option<FrozenRecordingContext>,
    pub preview_pending: bool,
    pub rerun_pending: bool,
    pub last_sequence: u64,
    pub bridge_closed: bool,
    pub bridge_queue_len: usize,
    pub active_notices: usize,
}

pub struct AppService {
    session_generation: SessionGeneration,
    lifecycle: SessionLifecycle,
    source: ServiceSource,
    calibration_revision: u64,
    destination_revision: u64,
    settings: SettingsPolicy,
    requirements: HardwareRequirements,
    hardware_observation: Option<HardwareObservation>,
    reconcile_plan: ReconcilePlan,
    next_reconcile_generation: u64,
    preparation: PreparationTracker,
    recording: RecordingPolicy,
    preview: CommandSlot,
    rerun: CommandSlot,
    last_sequence: u64,
    notices: NotificationCenter,
    bridge_queue: BoundedCommandQueue,
    voice_unmatched_count: u64,
}

impl AppService {
    pub fn new(settings: Settings) -> Self {
        Self::with_config(settings, AppServiceConfig::default())
    }

    pub fn with_config(settings: Settings, config: AppServiceConfig) -> Self {
        let requirements = settings.hardware_requirements();
        let preparation = PreparationTracker::new(requirements.preparation());
        let reconcile_plan = reconcile(requirements, HardwareObservation::default(), 1);
        Self {
            session_generation: SessionGeneration::default(),
            lifecycle: SessionLifecycle::Detached,
            source: ServiceSource::Camera,
            calibration_revision: 1,
            destination_revision: config.destination_revision.max(1),
            settings: SettingsPolicy::new(settings),
            requirements,
            hardware_observation: None,
            reconcile_plan,
            next_reconcile_generation: 2,
            preparation,
            recording: RecordingPolicy::new(),
            preview: CommandSlot::new(),
            rerun: CommandSlot::new(),
            last_sequence: 0,
            notices: NotificationCenter::new(config.notice_capacity),
            bridge_queue: BoundedCommandQueue::new(BridgeQueuePolicy::new(config.bridge_capacity)),
            voice_unmatched_count: 0,
        }
    }

    pub fn state_view(&self) -> ServiceStateView {
        ServiceStateView {
            session_generation: self.session_generation,
            lifecycle: self.lifecycle,
            source: self.source,
            calibration_revision: self.calibration_revision,
            settings_revision: self.settings.revision(),
            destination_revision: self.destination_revision,
            hardware_generation: self.reconcile_plan.generation,
            hardware_blocking: self.reconcile_plan.blocking,
            hardware_ready: self.reconcile_plan.recording_ready(),
            preparation_ready: self.preparation.is_ready(),
            recording_phase: self.recording.phase().clone(),
            frozen_context: self.recording.frozen_context(),
            preview_pending: self.preview.pending.is_some(),
            rerun_pending: self.rerun.pending.is_some(),
            last_sequence: self.last_sequence,
            bridge_closed: self.bridge_queue.is_closed(),
            bridge_queue_len: self.bridge_queue.len(),
            active_notices: self.notices.len(),
        }
    }

    pub fn settings(&self) -> &Settings {
        self.settings.settings()
    }

    pub fn reconcile_plan(&self) -> &ReconcilePlan {
        &self.reconcile_plan
    }

    pub fn recording(&self) -> &RecordingPolicy {
        &self.recording
    }

    pub fn preparation(&self) -> &PreparationTracker {
        &self.preparation
    }

    pub fn notices(&self) -> &NotificationCenter {
        &self.notices
    }

    pub fn bridge_queue(&self) -> &BoundedCommandQueue {
        &self.bridge_queue
    }

    pub const fn voice_unmatched_count(&self) -> u64 {
        self.voice_unmatched_count
    }

    fn publish_effect(
        &mut self,
        notice: Notice,
        surface: NoticeSurface,
        effects: &mut Vec<ServiceEffect>,
    ) {
        match self.notices.publish(notice, surface) {
            Ok(NoticeAdmission::Published(id)) => {
                if let Some((severity, placement)) = self
                    .notices
                    .record(id)
                    .map(|record| (record.severity, record.placement))
                {
                    effects.push(ServiceEffect::NoticePublished {
                        id,
                        severity,
                        placement,
                    });
                }
            }
            Ok(NoticeAdmission::Deduplicated(id)) => {
                effects.push(ServiceEffect::NoticeDeduplicated { id });
            }
            Err(error) => {
                effects.push(ServiceEffect::NoticeRejected { code: error.code() });
            }
        }
    }

    fn reject_with_notice(
        &mut self,
        rejection: ServiceRejection,
        notice: Notice,
        surface: NoticeSurface,
    ) -> ServiceResult {
        let mut effects = Vec::new();
        self.publish_effect(notice, surface, &mut effects);
        ServiceResult {
            effects,
            rejection: Some(rejection),
        }
    }

    fn apply_invalidation(
        &mut self,
        invalidation: Option<ContextInvalidation>,
        effects: &mut Vec<ServiceEffect>,
    ) {
        let Some(invalidation) = invalidation else {
            return;
        };
        let cause = invalidation.cause;
        let pending_sequence = invalidation.pending_sequence;
        let destination = invalidation.destination;
        effects.push(ServiceEffect::ContextInvalidated {
            cause,
            destination: destination.clone(),
            pending_sequence,
        });
        let detail = destination
            .map(|destination| destination.as_str().to_owned())
            .unwrap_or_else(|| "no active destination".to_owned());
        let notice = Notice::new(
            NoticeSeverity::Failure,
            NoticeTopic::Recording,
            NoticeCode::ContextInvalidated,
            format!("Recording context invalidated: {}.", cause.name()),
        )
        .with_detail(detail);
        self.publish_effect(notice, NoticeSurface::Tray, effects);
    }

    fn recompute_hardware(&mut self, effects: &mut Vec<ServiceEffect>) {
        let observation = self.hardware_observation.unwrap_or_default();
        let generation = self.next_reconcile_generation;
        self.next_reconcile_generation = self.next_reconcile_generation.saturating_add(1).max(1);
        self.reconcile_plan = reconcile(self.requirements, observation, generation);
        effects.push(ServiceEffect::HardwareReconcile {
            plan: self.reconcile_plan.clone(),
        });
        if let Some(blocking) = self.reconcile_plan.blocking {
            let (severity, code, message) = match blocking {
                HardwareBlockReason::Missing(domain) => (
                    NoticeSeverity::Failure,
                    NoticeCode::HardwareBlocked,
                    format!("Required hardware is unavailable: {}.", domain.name()),
                ),
                HardwareBlockReason::Ambiguous(domain) => (
                    NoticeSeverity::Warning,
                    NoticeCode::HardwareAmbiguous,
                    format!("Hardware identity is ambiguous: {}.", domain.name()),
                ),
                HardwareBlockReason::Unknown(domain) => (
                    NoticeSeverity::Warning,
                    NoticeCode::HardwareBlocked,
                    format!("Hardware status is unknown: {}.", domain.name()),
                ),
            };
            let notice = Notice::new(severity, NoticeTopic::Session, code, message)
                .with_detail(blocking.name());
            self.publish_effect(notice, NoticeSurface::Tray, effects);
        }
    }

    fn cancel_pending_slots(&mut self) -> bool {
        let preview = self.preview.pending.take().is_some();
        let rerun = self.rerun.pending.take().is_some();
        preview || rerun
    }

    fn effective_requirements(&self) -> HardwareRequirements {
        let mut requirements = self.settings.settings().hardware_requirements();
        match self.source {
            ServiceSource::Camera => {}
            ServiceSource::Synthetic => {
                requirements.auto_connect_camera = false;
                requirements.calibrate_hot_pixels = false;
            }
            ServiceSource::Replay => {
                requirements = HardwareRequirements::default();
            }
        }
        requirements
    }

    fn observe_source(&mut self, source: ServiceSource) -> ServiceResult {
        if self.source == source {
            return ServiceResult::ok(Vec::new());
        }
        self.source = source;
        let mut effects = Vec::new();
        if self.recording.is_active() {
            let invalidation = self
                .recording
                .observe_context(ContextChange::HardwareTopology);
            self.apply_invalidation(invalidation, &mut effects);
        }
        self.requirements = self.effective_requirements();
        self.preparation
            .set_requirements(self.requirements.preparation());
        self.recompute_hardware(&mut effects);
        ServiceResult::ok(effects)
    }

    fn observe_destination(&mut self, revision: u64) -> ServiceResult {
        if revision == self.destination_revision {
            return ServiceResult::ok(Vec::new());
        }
        if revision < self.destination_revision {
            return ServiceResult::rejected(ServiceRejection::StaleDestination {
                current: self.destination_revision,
                observed: revision,
            });
        }
        self.destination_revision = revision;
        let mut effects = Vec::new();
        let invalidation = self
            .recording
            .observe_context(ContextChange::Destination(revision));
        self.apply_invalidation(invalidation, &mut effects);
        ServiceResult::ok(effects)
    }

    fn observe_recording_active(&mut self, destination: RecordingDestination) -> ServiceResult {
        if !self.session_generation.is_valid() || !self.lifecycle.is_running() {
            return ServiceResult::ok(Vec::new());
        }
        if self.recording.is_active() || self.recording.pending_sequence().is_some() {
            return ServiceResult::ok(Vec::new());
        }
        let frozen = FrozenRecordingContext::new(
            self.session_generation,
            self.calibration_revision,
            self.settings.revision(),
            self.destination_revision,
        );
        if self
            .recording
            .observe_active(self.session_generation, frozen, destination)
            .is_err()
        {
            return ServiceResult::ok(Vec::new());
        }
        ServiceResult::ok(Vec::new())
    }

    fn reset_session(&mut self) -> ServiceResult {
        let mut effects = Vec::new();
        let invalidation = self
            .recording
            .observe_context(ContextChange::Session(SessionGeneration::default()));
        self.apply_invalidation(invalidation, &mut effects);
        self.cancel_pending_slots();
        self.session_generation = SessionGeneration::default();
        self.lifecycle = SessionLifecycle::Detached;
        self.last_sequence = 0;
        self.preparation = PreparationTracker::new(self.requirements.preparation());
        ServiceResult::ok(effects)
    }

    fn observe_session(
        &mut self,
        generation: SessionGeneration,
        lifecycle: SessionLifecycle,
    ) -> ServiceResult {
        if !generation.is_valid() {
            let notice = Notice::new(
                NoticeSeverity::Failure,
                NoticeTopic::Session,
                NoticeCode::SessionRejected,
                "Worker session generation is invalid.",
            );
            return self.reject_with_notice(
                ServiceRejection::Command(CommandRejection::InvalidGeneration),
                notice,
                NoticeSurface::Tray,
            );
        }
        if generation < self.session_generation {
            return ServiceResult::rejected(ServiceRejection::StaleSession {
                current: self.session_generation,
                observed: generation,
            });
        }
        if generation != self.session_generation {
            let mut effects = Vec::new();
            let invalidation = self
                .recording
                .observe_context(ContextChange::Session(generation));
            self.apply_invalidation(invalidation, &mut effects);
            let had_pending = self.cancel_pending_slots();
            if had_pending {
                self.publish_effect(
                    Notice::new(
                        NoticeSeverity::Warning,
                        NoticeTopic::Session,
                        NoticeCode::SessionEnded,
                        "Pending commands were cancelled because the worker session changed.",
                    ),
                    NoticeSurface::Toolbar,
                    &mut effects,
                );
            }
            self.session_generation = generation;
            self.lifecycle = lifecycle;
            self.last_sequence = 0;
            self.preparation = PreparationTracker::new(self.requirements.preparation());
            self.recompute_hardware(&mut effects);
            if lifecycle.is_terminal()
                && let Some(invalidation) =
                    self.recording.observe_context(ContextChange::SessionEnded)
            {
                self.apply_invalidation(Some(invalidation), &mut effects);
            }
            return ServiceResult::ok(effects);
        }
        if lifecycle == self.lifecycle {
            return ServiceResult::ok(Vec::new());
        }
        let mut effects = Vec::new();
        self.lifecycle = lifecycle;
        if lifecycle.is_terminal() {
            let had_recording_pending = self.recording.pending_sequence().is_some();
            let invalidation = self.recording.observe_context(ContextChange::SessionEnded);
            self.apply_invalidation(invalidation, &mut effects);
            let had_pending = self.cancel_pending_slots();
            if had_recording_pending || had_pending {
                self.publish_effect(
                    Notice::new(
                        NoticeSeverity::Warning,
                        NoticeTopic::Session,
                        NoticeCode::SessionEnded,
                        "Pending commands were cancelled because the session ended.",
                    ),
                    NoticeSurface::Toolbar,
                    &mut effects,
                );
            }
            self.preparation = PreparationTracker::new(self.requirements.preparation());
        }
        ServiceResult::ok(effects)
    }

    fn observe_calibration(&mut self, revision: u64) -> ServiceResult {
        if revision == self.calibration_revision {
            return ServiceResult::ok(Vec::new());
        }
        if revision < self.calibration_revision {
            return ServiceResult::rejected(ServiceRejection::StaleCalibration {
                current: self.calibration_revision,
                observed: revision,
            });
        }
        self.calibration_revision = revision;
        let mut effects = Vec::new();
        let invalidation = self
            .recording
            .observe_context(ContextChange::Calibration(revision));
        self.apply_invalidation(invalidation, &mut effects);
        self.preparation = PreparationTracker::new(self.requirements.preparation());
        ServiceResult::ok(effects)
    }

    fn observe_hardware(&mut self, observation: HardwareObservation) -> ServiceResult {
        if self.hardware_observation == Some(observation) {
            return ServiceResult::ok(Vec::new());
        }
        self.hardware_observation = Some(observation);
        let mut effects = Vec::new();
        if self.recording.is_active() {
            let invalidation = self
                .recording
                .observe_context(ContextChange::HardwareTopology);
            self.apply_invalidation(invalidation, &mut effects);
        }
        self.recompute_hardware(&mut effects);
        ServiceResult::ok(effects)
    }

    fn apply_settings(&mut self, commands: &[SettingsCommand]) -> ServiceResult {
        if commands.is_empty() {
            return ServiceResult::ok(Vec::new());
        }
        let revision = match self.settings.apply(commands) {
            Ok(revision) => revision,
            Err(error) => {
                let notice = Notice::new(
                    NoticeSeverity::Failure,
                    NoticeTopic::Session,
                    NoticeCode::SettingsInvalid,
                    "Settings change was rejected.",
                )
                .with_detail(error.to_string());
                return self.reject_with_notice(
                    ServiceRejection::Settings(error),
                    notice,
                    NoticeSurface::Tray,
                );
            }
        };
        let mut effects = vec![ServiceEffect::SettingsChanged { revision }];
        self.requirements = self.effective_requirements();
        self.preparation
            .set_requirements(self.requirements.preparation());
        if self.recording.is_active() {
            let invalidation = self
                .recording
                .observe_context(ContextChange::Settings(revision));
            self.apply_invalidation(invalidation, &mut effects);
        }
        self.recompute_hardware(&mut effects);
        ServiceResult::ok(effects)
    }

    fn load_settings(&mut self, settings: Settings, recovered_corrupt: bool) -> ServiceResult {
        if let Err(error) = settings.validate() {
            let notice = Notice::new(
                NoticeSeverity::Failure,
                NoticeTopic::Session,
                NoticeCode::SettingsInvalid,
                "Loaded settings are invalid.",
            )
            .with_detail(error.to_string());
            return self.reject_with_notice(
                ServiceRejection::Settings(error),
                notice,
                NoticeSurface::Tray,
            );
        }
        if settings == *self.settings.settings() {
            if !recovered_corrupt {
                return ServiceResult::ok(Vec::new());
            }
            let mut effects = Vec::new();
            self.publish_effect(
                Notice::new(
                    NoticeSeverity::Warning,
                    NoticeTopic::Session,
                    NoticeCode::SettingsRecovered,
                    "Settings recovered from invalid persisted data.",
                ),
                NoticeSurface::Tray,
                &mut effects,
            );
            return ServiceResult::ok(effects);
        }
        let revision = self.settings.replace(settings);
        let mut effects = vec![ServiceEffect::SettingsChanged { revision }];
        if recovered_corrupt {
            self.publish_effect(
                Notice::new(
                    NoticeSeverity::Warning,
                    NoticeTopic::Session,
                    NoticeCode::SettingsRecovered,
                    "Settings recovered from invalid persisted data.",
                ),
                NoticeSurface::Tray,
                &mut effects,
            );
        }
        self.requirements = self.effective_requirements();
        self.preparation = PreparationTracker::new(self.requirements.preparation());
        if self.recording.is_active() {
            let invalidation = self
                .recording
                .observe_context(ContextChange::Settings(revision));
            self.apply_invalidation(invalidation, &mut effects);
        }
        self.recompute_hardware(&mut effects);
        ServiceResult::ok(effects)
    }

    fn reject_command(
        &mut self,
        generation: SessionGeneration,
        sequence: CommandSequence,
        reason: String,
    ) -> ServiceResult {
        if !generation.is_valid() {
            return ServiceResult::rejected(ServiceRejection::Command(
                CommandRejection::InvalidGeneration,
            ));
        }
        if generation != self.session_generation {
            return ServiceResult::rejected(ServiceRejection::Command(
                CommandRejection::StaleGeneration {
                    current: self.session_generation,
                    requested: generation,
                },
            ));
        }
        if let Some(pending) = self.preview.pending
            && pending.sequence == sequence
            && pending.generation == generation
        {
            self.preview.pending = None;
            let mut effects = vec![ServiceEffect::CommandRejected {
                command: pending.command,
                sequence,
            }];
            let notice = Notice::new(
                NoticeSeverity::Warning,
                NoticeTopic::Preview,
                NoticeCode::CommandRejected,
                format!("Preview command rejected: {reason}"),
            )
            .with_detail(reason);
            self.publish_effect(notice, NoticeSurface::Overlay, &mut effects);
            return ServiceResult::ok(effects);
        }
        if let Some(pending) = self.rerun.pending
            && pending.sequence == sequence
            && pending.generation == generation
        {
            self.rerun.pending = None;
            let mut effects = vec![ServiceEffect::CommandRejected {
                command: pending.command,
                sequence,
            }];
            let notice = Notice::new(
                NoticeSeverity::Warning,
                NoticeTopic::Rerun,
                NoticeCode::CommandRejected,
                format!("Rerun command rejected: {reason}"),
            )
            .with_detail(reason);
            self.publish_effect(notice, NoticeSurface::Overlay, &mut effects);
            return ServiceResult::ok(effects);
        }
        if self.recording.pending_sequence() == Some(sequence) {
            let phase = self.recording.phase().clone();
            match phase {
                RecordingPhase::Starting { .. } => {
                    match self
                        .recording
                        .reject_start(generation, sequence, reason.clone())
                    {
                        Ok(_) => {
                            let mut effects = vec![ServiceEffect::CommandRejected {
                                command: ServiceCommand::StartRecording,
                                sequence,
                            }];
                            let notice = Notice::new(
                                NoticeSeverity::Failure,
                                NoticeTopic::Recording,
                                NoticeCode::RecordingFailed,
                                format!("Could not start recording: {reason}"),
                            )
                            .with_detail(reason);
                            self.publish_effect(notice, NoticeSurface::Tray, &mut effects);
                            return ServiceResult::ok(effects);
                        }
                        Err(error) => {
                            return ServiceResult::rejected(ServiceRejection::Recording(error));
                        }
                    }
                }
                RecordingPhase::Stopping { .. } => {
                    match self.recording.reject_stop(generation, sequence) {
                        Ok(_) => {
                            let mut effects = vec![ServiceEffect::CommandRejected {
                                command: ServiceCommand::StopRecording,
                                sequence,
                            }];
                            let notice = Notice::new(
                                NoticeSeverity::Warning,
                                NoticeTopic::Recording,
                                NoticeCode::CommandRejected,
                                "Stop recording was rejected. Recording continues.",
                            )
                            .with_detail(reason);
                            self.publish_effect(notice, NoticeSurface::Overlay, &mut effects);
                            return ServiceResult::ok(effects);
                        }
                        Err(error) => {
                            return ServiceResult::rejected(ServiceRejection::Recording(error));
                        }
                    }
                }
                other => {
                    return ServiceResult::rejected(ServiceRejection::Recording(
                        RecordingError::InvalidPhase { phase: other },
                    ));
                }
            }
        }
        self.unexpected_completion(sequence)
    }

    fn unexpected_completion(&self, sequence: CommandSequence) -> ServiceResult {
        if sequence.raw() <= self.last_sequence {
            ServiceResult::rejected(ServiceRejection::Command(CommandRejection::StaleSequence {
                last: self.last_sequence,
                requested: sequence.raw(),
            }))
        } else {
            ServiceResult::rejected(ServiceRejection::UnknownCompletion { sequence })
        }
    }

    fn confirm_command(
        &mut self,
        generation: SessionGeneration,
        sequence: CommandSequence,
    ) -> ServiceResult {
        if !generation.is_valid() {
            return ServiceResult::rejected(ServiceRejection::Command(
                CommandRejection::InvalidGeneration,
            ));
        }
        if generation != self.session_generation {
            return ServiceResult::rejected(ServiceRejection::Command(
                CommandRejection::StaleGeneration {
                    current: self.session_generation,
                    requested: generation,
                },
            ));
        }
        if let Some(pending) = self.preview.pending
            && pending.sequence == sequence
            && pending.generation == generation
        {
            self.preview.pending = None;
            self.preview.last_command = Some(pending.command);
            let mut effects = vec![ServiceEffect::CommandSettled {
                command: pending.command,
                sequence,
            }];
            let message = if pending.command == ServiceCommand::PausePreview {
                "Preview paused."
            } else {
                "Preview resumed."
            };
            self.publish_effect(
                Notice::new(
                    NoticeSeverity::Progress,
                    NoticeTopic::Preview,
                    NoticeCode::CommandSettled,
                    message,
                ),
                NoticeSurface::Toolbar,
                &mut effects,
            );
            return ServiceResult::ok(effects);
        }
        if let Some(pending) = self.rerun.pending
            && pending.sequence == sequence
            && pending.generation == generation
        {
            self.rerun.pending = None;
            self.rerun.last_command = Some(pending.command);
            let mut effects = vec![ServiceEffect::CommandSettled {
                command: pending.command,
                sequence,
            }];
            let message = if pending.command == ServiceCommand::StartRerunStream {
                "Rerun stream started."
            } else {
                "Rerun stream stopped."
            };
            self.publish_effect(
                Notice::new(
                    NoticeSeverity::Progress,
                    NoticeTopic::Rerun,
                    NoticeCode::CommandSettled,
                    message,
                ),
                NoticeSurface::Toolbar,
                &mut effects,
            );
            return ServiceResult::ok(effects);
        }
        if self.recording.pending_sequence() == Some(sequence) {
            let phase = self.recording.phase().clone();
            match phase {
                RecordingPhase::Starting { destination } => {
                    match self.recording.confirm_start(generation, sequence) {
                        Ok(frozen) => {
                            let mut effects = vec![ServiceEffect::RecordingStarted {
                                destination,
                                frozen,
                            }];
                            self.publish_effect(
                                Notice::new(
                                    NoticeSeverity::Progress,
                                    NoticeTopic::Recording,
                                    NoticeCode::RecordingStarted,
                                    "Recording started.",
                                ),
                                NoticeSurface::Toolbar,
                                &mut effects,
                            );
                            return ServiceResult::ok(effects);
                        }
                        Err(error) => {
                            return ServiceResult::rejected(ServiceRejection::Recording(error));
                        }
                    }
                }
                RecordingPhase::Stopping { .. } => {
                    match self.recording.confirm_stop(generation, sequence) {
                        Ok(destination) => {
                            let mut effects = vec![ServiceEffect::RecordingStopped { destination }];
                            self.publish_effect(
                                Notice::new(
                                    NoticeSeverity::Progress,
                                    NoticeTopic::Recording,
                                    NoticeCode::RecordingStopped,
                                    "Recording saved.",
                                ),
                                NoticeSurface::Toolbar,
                                &mut effects,
                            );
                            return ServiceResult::ok(effects);
                        }
                        Err(error) => {
                            return ServiceResult::rejected(ServiceRejection::Recording(error));
                        }
                    }
                }
                other => {
                    return ServiceResult::rejected(ServiceRejection::Recording(
                        RecordingError::InvalidPhase { phase: other },
                    ));
                }
            }
        }
        self.unexpected_completion(sequence)
    }

    fn admit_request(&mut self, request: CommandRequest) -> ServiceResult {
        let sequence = request.sequence();
        let generation = request.generation();
        let source = request.source();
        let command = request.command();
        if !generation.is_valid() {
            let notice = Notice::new(
                NoticeSeverity::Failure,
                NoticeTopic::Session,
                NoticeCode::SessionRejected,
                "Command generation is invalid.",
            );
            return self.reject_with_notice(
                ServiceRejection::Command(CommandRejection::InvalidGeneration),
                notice,
                NoticeSurface::Tray,
            );
        }
        if generation != self.session_generation {
            let notice = Notice::new(
                NoticeSeverity::Warning,
                command.topic(),
                NoticeCode::CommandRejected,
                format!(
                    "Command rejected: stale session generation {}.",
                    generation.raw()
                ),
            )
            .with_detail(format!(
                "requested generation {} does not match current generation {}",
                generation.raw(),
                self.session_generation.raw()
            ));
            return self.reject_with_notice(
                ServiceRejection::Command(CommandRejection::StaleGeneration {
                    current: self.session_generation,
                    requested: generation,
                }),
                notice,
                NoticeSurface::Toolbar,
            );
        }
        if self.lifecycle.is_terminal() {
            let notice = Notice::new(
                NoticeSeverity::Failure,
                command.topic(),
                NoticeCode::CommandRejected,
                "Command rejected: worker session ended.",
            );
            return self.reject_with_notice(
                ServiceRejection::Command(CommandRejection::SessionEnded),
                notice,
                NoticeSurface::Toolbar,
            );
        }
        if !self.lifecycle.is_running() {
            let notice = Notice::new(
                NoticeSeverity::Warning,
                command.topic(),
                NoticeCode::CommandRejected,
                format!(
                    "Command rejected: worker session is {}.",
                    self.lifecycle.name()
                ),
            );
            return self.reject_with_notice(
                ServiceRejection::Command(CommandRejection::SessionNotRunning {
                    lifecycle: self.lifecycle,
                }),
                notice,
                NoticeSurface::Toolbar,
            );
        }
        if sequence.raw() == 0 || sequence.raw() <= self.last_sequence {
            let notice = Notice::new(
                NoticeSeverity::Warning,
                command.topic(),
                NoticeCode::CommandRejected,
                "Command rejected: stale command sequence.",
            );
            return self.reject_with_notice(
                ServiceRejection::Command(CommandRejection::StaleSequence {
                    last: self.last_sequence,
                    requested: sequence.raw(),
                }),
                notice,
                NoticeSurface::Toolbar,
            );
        }
        match request {
            CommandRequest::Preview { paused, .. } => {
                self.admit_preview(sequence, generation, source, paused)
            }
            CommandRequest::Rerun { enable, .. } => {
                self.admit_rerun(sequence, generation, source, enable)
            }
            CommandRequest::RecordingStart { destination, .. } => {
                self.admit_recording_start(sequence, generation, source, destination)
            }
            CommandRequest::RecordingStop { .. } => {
                self.admit_recording_stop(sequence, generation, source)
            }
        }
    }

    fn admit_preview(
        &mut self,
        sequence: CommandSequence,
        generation: SessionGeneration,
        source: CommandSource,
        paused: bool,
    ) -> ServiceResult {
        let command = if paused {
            ServiceCommand::PausePreview
        } else {
            ServiceCommand::ResumePreview
        };
        if self.preview.pending.is_some() {
            let notice = Notice::new(
                NoticeSeverity::Warning,
                NoticeTopic::Preview,
                NoticeCode::CommandRejected,
                "Command rejected: preview command is already pending.",
            );
            return self.reject_with_notice(
                ServiceRejection::Command(CommandRejection::AlreadyPending { command }),
                notice,
                NoticeSurface::Overlay,
            );
        }
        self.preview.pending = Some(PendingSlotCommand {
            command,
            sequence,
            generation,
        });
        self.last_sequence = sequence.raw();
        let mut effects = vec![ServiceEffect::Dispatch {
            generation,
            sequence,
            command,
            source,
            destination: None,
        }];
        let message = if paused {
            "Pausing preview. Waiting for confirmation."
        } else {
            "Resuming preview. Waiting for confirmation."
        };
        self.publish_effect(
            Notice::new(
                NoticeSeverity::Progress,
                NoticeTopic::Preview,
                NoticeCode::CommandPending,
                message,
            ),
            NoticeSurface::Toolbar,
            &mut effects,
        );
        ServiceResult::ok(effects)
    }

    fn admit_rerun(
        &mut self,
        sequence: CommandSequence,
        generation: SessionGeneration,
        source: CommandSource,
        enable: bool,
    ) -> ServiceResult {
        let command = if enable {
            ServiceCommand::StartRerunStream
        } else {
            ServiceCommand::StopRerunStream
        };
        if self.rerun.pending.is_some() {
            let notice = Notice::new(
                NoticeSeverity::Warning,
                NoticeTopic::Rerun,
                NoticeCode::CommandRejected,
                "Command rejected: rerun command is already pending.",
            );
            return self.reject_with_notice(
                ServiceRejection::Command(CommandRejection::AlreadyPending { command }),
                notice,
                NoticeSurface::Overlay,
            );
        }
        self.rerun.pending = Some(PendingSlotCommand {
            command,
            sequence,
            generation,
        });
        self.last_sequence = sequence.raw();
        let mut effects = vec![ServiceEffect::Dispatch {
            generation,
            sequence,
            command,
            source,
            destination: None,
        }];
        let message = if enable {
            "Starting Rerun stream. Waiting for confirmation."
        } else {
            "Stopping Rerun stream. Waiting for confirmation."
        };
        self.publish_effect(
            Notice::new(
                NoticeSeverity::Progress,
                NoticeTopic::Rerun,
                NoticeCode::CommandPending,
                message,
            ),
            NoticeSurface::Toolbar,
            &mut effects,
        );
        ServiceResult::ok(effects)
    }

    fn admit_recording_start(
        &mut self,
        sequence: CommandSequence,
        generation: SessionGeneration,
        source: CommandSource,
        destination: RecordingDestination,
    ) -> ServiceResult {
        if !self.recording.phase().can_start() {
            let phase = self.recording.phase().clone();
            let rejection = if self.recording.pending_sequence().is_some() || phase.is_pending() {
                ServiceRejection::Recording(RecordingError::AlreadyPending { phase })
            } else {
                ServiceRejection::Command(CommandRejection::RecordingInvalidPhase { phase })
            };
            let notice = Notice::new(
                NoticeSeverity::Warning,
                NoticeTopic::Recording,
                NoticeCode::CommandRejected,
                "Command rejected: recording is already active.",
            );
            return self.reject_with_notice(rejection, notice, NoticeSurface::Toolbar);
        }
        if let Some(blocking) = self.reconcile_plan.blocking {
            let (rejection, severity, code, message) = match blocking {
                HardwareBlockReason::Missing(domain) => (
                    ServiceRejection::Command(CommandRejection::HardwareBlocked(domain)),
                    NoticeSeverity::Failure,
                    NoticeCode::HardwareBlocked,
                    format!(
                        "Recording is blocked: {} hardware is missing.",
                        domain.name()
                    ),
                ),
                HardwareBlockReason::Ambiguous(domain) => (
                    ServiceRejection::Command(CommandRejection::HardwareAmbiguous(domain)),
                    NoticeSeverity::Warning,
                    NoticeCode::HardwareAmbiguous,
                    format!(
                        "Recording is blocked: {} hardware identity is ambiguous.",
                        domain.name()
                    ),
                ),
                HardwareBlockReason::Unknown(domain) => (
                    ServiceRejection::Command(CommandRejection::HardwareUnknown(domain)),
                    NoticeSeverity::Warning,
                    NoticeCode::HardwareBlocked,
                    format!(
                        "Recording is blocked: {} hardware status is unknown.",
                        domain.name()
                    ),
                ),
            };
            let notice = Notice::new(severity, NoticeTopic::Recording, code, message)
                .with_detail(blocking.name());
            return self.reject_with_notice(rejection, notice, NoticeSurface::Tray);
        }
        if !self.preparation.is_ready() {
            if let Some(failure) = self.preparation.failure().cloned() {
                let notice = Notice::new(
                    NoticeSeverity::Failure,
                    NoticeTopic::Recording,
                    NoticeCode::PreparationFailed,
                    format!("Recording preparation failed at {}.", failure.step.name()),
                )
                .with_detail(failure.reason);
                return self.reject_with_notice(
                    ServiceRejection::Command(CommandRejection::PreparationFailed),
                    notice,
                    NoticeSurface::Tray,
                );
            }
            let next = self
                .preparation
                .next_step()
                .map(|step| step.name().to_owned())
                .unwrap_or_else(|| "preparation".to_owned());
            let notice = Notice::new(
                NoticeSeverity::Warning,
                NoticeTopic::Recording,
                NoticeCode::CommandRejected,
                "Command rejected: recording preparation is not complete.",
            )
            .with_detail(next);
            return self.reject_with_notice(
                ServiceRejection::Command(CommandRejection::PreparationRequired),
                notice,
                NoticeSurface::Overlay,
            );
        }
        let frozen = FrozenRecordingContext::new(
            self.session_generation,
            self.calibration_revision,
            self.settings.revision(),
            self.destination_revision,
        );
        match self
            .recording
            .request_start(generation, sequence, frozen, destination.clone())
        {
            Ok(()) => {
                self.last_sequence = sequence.raw();
                let mut effects = vec![ServiceEffect::Dispatch {
                    generation,
                    sequence,
                    command: ServiceCommand::StartRecording,
                    source,
                    destination: Some(destination),
                }];
                self.publish_effect(
                    Notice::new(
                        NoticeSeverity::Progress,
                        NoticeTopic::Recording,
                        NoticeCode::CommandPending,
                        "Starting recording. Waiting for confirmation.",
                    ),
                    NoticeSurface::Toolbar,
                    &mut effects,
                );
                ServiceResult::ok(effects)
            }
            Err(error) => {
                let notice = Notice::new(
                    NoticeSeverity::Warning,
                    NoticeTopic::Recording,
                    NoticeCode::CommandRejected,
                    format!("Command rejected: {error}."),
                )
                .with_detail(error.to_string());
                self.reject_with_notice(
                    ServiceRejection::Recording(error),
                    notice,
                    NoticeSurface::Toolbar,
                )
            }
        }
    }

    fn admit_recording_stop(
        &mut self,
        sequence: CommandSequence,
        generation: SessionGeneration,
        source: CommandSource,
    ) -> ServiceResult {
        if !self.recording.phase().is_recording() {
            let phase = self.recording.phase().clone();
            let rejection = if self.recording.pending_sequence().is_some() || phase.is_pending() {
                ServiceRejection::Recording(RecordingError::AlreadyPending { phase })
            } else {
                ServiceRejection::Command(CommandRejection::RecordingInvalidPhase { phase })
            };
            let notice = Notice::new(
                NoticeSeverity::Warning,
                NoticeTopic::Recording,
                NoticeCode::CommandRejected,
                "Command rejected: no recording is active.",
            );
            return self.reject_with_notice(rejection, notice, NoticeSurface::Toolbar);
        }
        match self.recording.request_stop(generation, sequence) {
            Ok(()) => {
                self.last_sequence = sequence.raw();
                let mut effects = vec![ServiceEffect::Dispatch {
                    generation,
                    sequence,
                    command: ServiceCommand::StopRecording,
                    source,
                    destination: None,
                }];
                self.publish_effect(
                    Notice::new(
                        NoticeSeverity::Progress,
                        NoticeTopic::Recording,
                        NoticeCode::CommandPending,
                        "Saving recording. Waiting for confirmation.",
                    ),
                    NoticeSurface::Toolbar,
                    &mut effects,
                );
                ServiceResult::ok(effects)
            }
            Err(error) => {
                let notice = Notice::new(
                    NoticeSeverity::Warning,
                    NoticeTopic::Recording,
                    NoticeCode::CommandRejected,
                    format!("Command rejected: {error}."),
                )
                .with_detail(error.to_string());
                self.reject_with_notice(
                    ServiceRejection::Recording(error),
                    notice,
                    NoticeSurface::Toolbar,
                )
            }
        }
    }

    fn submit_command_with_destination(
        &mut self,
        command: ServiceCommand,
        source: CommandSource,
        destination_override: Option<RecordingDestination>,
    ) -> ServiceResult {
        let generation = self.session_generation;
        let sequence = CommandSequence::new(self.last_sequence.saturating_add(1));
        let destination = match destination_override {
            Some(destination) => Some(destination),
            None => {
                if command == ServiceCommand::StartRecording {
                    match RecordingDestination::new(self.settings.settings().output_dir.clone()) {
                        Ok(destination) => Some(destination),
                        Err(error) => {
                            let notice = Notice::new(
                                NoticeSeverity::Failure,
                                NoticeTopic::Recording,
                                NoticeCode::CommandRejected,
                                "Command rejected: recording destination is invalid.",
                            )
                            .with_detail(error.to_string());
                            return self.reject_with_notice(
                                ServiceRejection::Command(CommandRejection::Recording(error)),
                                notice,
                                NoticeSurface::Tray,
                            );
                        }
                    }
                } else {
                    None
                }
            }
        };
        let request = match command {
            ServiceCommand::PausePreview => CommandRequest::Preview {
                sequence,
                generation,
                source,
                paused: true,
            },
            ServiceCommand::ResumePreview => CommandRequest::Preview {
                sequence,
                generation,
                source,
                paused: false,
            },
            ServiceCommand::StartRerunStream => CommandRequest::Rerun {
                sequence,
                generation,
                source,
                enable: true,
            },
            ServiceCommand::StopRerunStream => CommandRequest::Rerun {
                sequence,
                generation,
                source,
                enable: false,
            },
            ServiceCommand::StartRecording => match destination {
                Some(destination) => CommandRequest::RecordingStart {
                    sequence,
                    generation,
                    source,
                    destination,
                },
                None => {
                    return ServiceResult::rejected(ServiceRejection::Command(
                        CommandRejection::Recording(RecordingError::InvalidDestination),
                    ));
                }
            },
            ServiceCommand::StopRecording => CommandRequest::RecordingStop {
                sequence,
                generation,
                source,
            },
        };
        self.admit_request(request)
    }

    fn enqueue_bridge_command(
        &mut self,
        command: ServiceCommand,
        source: CommandSource,
        destination: Option<RecordingDestination>,
    ) -> ServiceResult {
        match self.bridge_queue.enqueue(command, source, destination) {
            Ok(()) => ServiceResult::ok(vec![ServiceEffect::CommandQueued { command, source }]),
            Err(rejection) => {
                let code = match rejection {
                    QueueRejection::Closed => NoticeCode::BridgeClosed,
                    QueueRejection::Full => NoticeCode::BridgeRejected,
                };
                let notice = Notice::new(
                    NoticeSeverity::Failure,
                    NoticeTopic::Session,
                    code,
                    rejection.message(),
                )
                .with_detail(format!("source {}", source.name()));
                self.reject_with_notice(
                    ServiceRejection::BridgeQueue(rejection),
                    notice,
                    NoticeSurface::Tray,
                )
            }
        }
    }

    fn bridge_tool_call(&mut self, tool: &str, destination: Option<&str>) -> ServiceResult {
        match BridgeIntent::parse_tool_call(tool, destination) {
            Err(error) => {
                let notice = Notice::new(
                    NoticeSeverity::Failure,
                    NoticeTopic::Session,
                    NoticeCode::BridgeRejected,
                    format!("Bridge request rejected: {}.", error.name()),
                )
                .with_detail(error.to_string());
                self.reject_with_notice(
                    ServiceRejection::BridgeIntent(error),
                    notice,
                    NoticeSurface::Tray,
                )
            }
            Ok(BridgeIntent::Snapshot) => {
                ServiceResult::ok(vec![ServiceEffect::BridgeSnapshotRequested])
            }
            Ok(BridgeIntent::Command {
                command,
                destination,
            }) => self.enqueue_bridge_command(command, CommandSource::Mcp, destination),
        }
    }

    fn voice_transcript(&mut self, transcript: &str) -> ServiceResult {
        if !self.settings.settings().voice_commands {
            let notice = Notice::new(
                NoticeSeverity::Warning,
                NoticeTopic::Session,
                NoticeCode::VoiceDisabled,
                "Voice commands are disabled.",
            );
            return self.reject_with_notice(
                ServiceRejection::VoiceDisabled,
                notice,
                NoticeSurface::Toolbar,
            );
        }
        match VoiceIntent::from_transcript(transcript) {
            None => {
                self.voice_unmatched_count = self.voice_unmatched_count.saturating_add(1);
                ServiceResult::ok(vec![ServiceEffect::VoiceIgnored {
                    displayed: bounded_display_transcript(transcript.trim()),
                }])
            }
            Some(intent) => {
                self.enqueue_bridge_command(intent.bridge_command(), CommandSource::Voice, None)
            }
        }
    }

    fn drain_bridge_queue(&mut self) -> ServiceResult {
        let Some(queued) = self.bridge_queue.pop() else {
            return ServiceResult::ok(Vec::new());
        };
        self.submit_command_with_destination(queued.command, queued.source, queued.destination)
    }

    fn bridge_closed(&mut self) -> ServiceResult {
        if self.bridge_queue.is_closed() {
            return ServiceResult::ok(Vec::new());
        }
        let drained = self.bridge_queue.close();
        let dropped = drained.len();
        let mut effects = vec![ServiceEffect::BridgeClosed { dropped }];
        self.publish_effect(
            Notice::new(
                NoticeSeverity::Failure,
                NoticeTopic::Session,
                NoticeCode::BridgeClosed,
                "Bridge is closed.",
            ),
            NoticeSurface::Tray,
            &mut effects,
        );
        ServiceResult::ok(effects)
    }

    fn preparation_step(&mut self, step: PreparationStep) -> ServiceResult {
        if !self.lifecycle.is_running() {
            return ServiceResult::rejected(ServiceRejection::Command(
                CommandRejection::SessionNotRunning {
                    lifecycle: self.lifecycle,
                },
            ));
        }
        match self.preparation.complete(step) {
            Ok(()) => {
                let ready = self.preparation.is_ready();
                let mut effects = vec![ServiceEffect::PreparationAdvanced { step, ready }];
                if ready {
                    self.publish_effect(
                        Notice::new(
                            NoticeSeverity::Progress,
                            NoticeTopic::Recording,
                            NoticeCode::CommandPending,
                            "Recording preparation is ready.",
                        ),
                        NoticeSurface::Toolbar,
                        &mut effects,
                    );
                }
                ServiceResult::ok(effects)
            }
            Err(error) => {
                let notice = Notice::new(
                    NoticeSeverity::Warning,
                    NoticeTopic::Recording,
                    NoticeCode::CommandRejected,
                    format!("Preparation step {} was not next.", step.name()),
                )
                .with_detail(format!("error code {}", error.code()));
                self.reject_with_notice(
                    ServiceRejection::Preparation(error),
                    notice,
                    NoticeSurface::Overlay,
                )
            }
        }
    }

    fn preparation_failed(&mut self, step: PreparationStep, reason: String) -> ServiceResult {
        match self.preparation.fail(step, reason.clone()) {
            Ok(()) => {
                let _ = self.recording.fail_preparation(step, reason.clone());
                let mut effects = vec![ServiceEffect::PreparationFailed { step }];
                let notice = Notice::new(
                    NoticeSeverity::Failure,
                    NoticeTopic::Recording,
                    NoticeCode::PreparationFailed,
                    format!("Recording preparation failed at {}.", step.name()),
                )
                .with_detail(reason);
                self.publish_effect(notice, NoticeSurface::Tray, &mut effects);
                ServiceResult::ok(effects)
            }
            Err(error) => {
                let notice = Notice::new(
                    NoticeSeverity::Warning,
                    NoticeTopic::Recording,
                    NoticeCode::CommandRejected,
                    format!("Preparation step {} was not next.", step.name()),
                )
                .with_detail(format!("error code {}", error.code()));
                self.reject_with_notice(
                    ServiceRejection::Preparation(error),
                    notice,
                    NoticeSurface::Overlay,
                )
            }
        }
    }

    fn preparation_retry(&mut self) -> ServiceResult {
        if self.preparation.failure().is_none() {
            return ServiceResult::ok(Vec::new());
        }
        self.preparation.retry();
        ServiceResult::ok(vec![ServiceEffect::PreparationRetried])
    }

    fn publish_notice(&mut self, notice: Notice, surface: NoticeSurface) -> ServiceResult {
        match self.notices.publish(notice, surface) {
            Ok(NoticeAdmission::Published(id)) => {
                let Some((severity, placement)) = self
                    .notices
                    .record(id)
                    .map(|record| (record.severity, record.placement))
                else {
                    return ServiceResult::rejected(ServiceRejection::InvalidInput);
                };
                ServiceResult::ok(vec![ServiceEffect::NoticePublished {
                    id,
                    severity,
                    placement,
                }])
            }
            Ok(NoticeAdmission::Deduplicated(id)) => {
                ServiceResult::ok(vec![ServiceEffect::NoticeDeduplicated { id }])
            }
            Err(error) => ServiceResult::rejected(ServiceRejection::Notice(error)),
        }
    }

    fn dismiss_notice(&mut self, id: u64) -> ServiceResult {
        match self.notices.dismiss(id) {
            crate::notification::NoticeActionOutcome::Applied(id) => {
                ServiceResult::ok(vec![ServiceEffect::NoticeDismissed { id }])
            }
            crate::notification::NoticeActionOutcome::Missing(id)
            | crate::notification::NoticeActionOutcome::AlreadyDismissed(id) => {
                ServiceResult::rejected(ServiceRejection::NoticeMissing(id))
            }
        }
    }

    pub fn handle(&mut self, input: ServiceInput) -> ServiceResult {
        match input {
            ServiceInput::ObserveSession {
                generation,
                lifecycle,
            } => self.observe_session(generation, lifecycle),
            ServiceInput::ObserveSource { source } => self.observe_source(source),
            ServiceInput::ObserveCalibration { revision } => self.observe_calibration(revision),
            ServiceInput::ObserveDestination { revision } => self.observe_destination(revision),
            ServiceInput::ObserveRecordingActive { destination } => {
                self.observe_recording_active(destination)
            }
            ServiceInput::ObserveHardware { observation } => self.observe_hardware(observation),
            ServiceInput::ApplySettings { commands } => self.apply_settings(&commands),
            ServiceInput::LoadSettings {
                settings,
                recovered_corrupt,
            } => self.load_settings(*settings, recovered_corrupt),
            ServiceInput::AdmitCommand { request } => self.admit_request(request),
            ServiceInput::SubmitCommand { command, source } => {
                self.submit_command_with_destination(command, source, None)
            }
            ServiceInput::BridgeToolCall { tool, destination } => {
                self.bridge_tool_call(&tool, destination.as_deref())
            }
            ServiceInput::VoiceTranscript { transcript } => self.voice_transcript(&transcript),
            ServiceInput::DrainBridgeQueue => self.drain_bridge_queue(),
            ServiceInput::ConfirmCommand {
                generation,
                sequence,
            } => self.confirm_command(generation, sequence),
            ServiceInput::RejectCommand {
                generation,
                sequence,
                reason,
            } => self.reject_command(generation, sequence, reason),
            ServiceInput::PreparationStep { step } => self.preparation_step(step),
            ServiceInput::PreparationFailed { step, reason } => {
                self.preparation_failed(step, reason)
            }
            ServiceInput::PreparationRetry => self.preparation_retry(),
            ServiceInput::PublishNotice { notice, surface } => self.publish_notice(notice, surface),
            ServiceInput::DismissNotice { id } => self.dismiss_notice(id),
            ServiceInput::ResetSession => self.reset_session(),
            ServiceInput::BridgeClosed => self.bridge_closed(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AppService, AppServiceConfig, ServiceEffect, ServiceInput, ServiceRejection,
        ServiceStateView,
    };
    use crate::command::{
        CommandRejection, CommandRequest, CommandSequence, CommandSource, ServiceCommand,
        SessionGeneration, SessionLifecycle,
    };
    use crate::hardware::{
        HardwareBlockReason, HardwareDomain, HardwareObservation, HardwarePresence,
    };
    use crate::notification::{
        Notice, NoticeCode, NoticePlacement, NoticeSeverity, NoticeSurface, NoticeTopic,
    };
    use crate::recording::{
        FrozenRecordingContext, InvalidationCause, RecordingDestination, RecordingError,
        RecordingPhase,
    };
    use crate::settings::{Settings, SettingsCommand};

    fn available_hardware() -> HardwareObservation {
        HardwareObservation {
            camera: HardwarePresence::Available,
            piezo: HardwarePresence::Available,
            oscilloscope: HardwarePresence::Available,
            waveform_generator: HardwarePresence::Available,
            display: HardwarePresence::Available,
        }
    }

    fn running_service(generation: u64) -> AppService {
        let mut service = AppService::new(Settings::default());
        let result = service.handle(ServiceInput::ObserveSession {
            generation: SessionGeneration::new(generation),
            lifecycle: SessionLifecycle::Running,
        });
        assert!(result.is_ok());
        let result = service.handle(ServiceInput::ObserveHardware {
            observation: available_hardware(),
        });
        assert!(result.is_ok());
        service
    }

    fn typed_request(service_sequence: u64, generation: u64, paused: bool) -> ServiceInput {
        ServiceInput::AdmitCommand {
            request: CommandRequest::Preview {
                sequence: CommandSequence::new(service_sequence),
                generation: SessionGeneration::new(generation),
                source: CommandSource::Ui,
                paused,
            },
        }
    }

    fn recording_start(service: &mut AppService, generation: u64) -> super::ServiceResult {
        let sequence = CommandSequence::new(service.state_view().last_sequence.saturating_add(1));
        service.handle(ServiceInput::AdmitCommand {
            request: CommandRequest::RecordingStart {
                sequence,
                generation: SessionGeneration::new(generation),
                source: CommandSource::Ui,
                destination: RecordingDestination::new("capture/trial").unwrap(),
            },
        })
    }

    #[test]
    fn typed_command_admission_orders_settles_and_rejects_busy_duplicates() {
        let mut service = running_service(7);
        let first = service.handle(typed_request(1, 7, true));
        assert!(first.is_ok());
        assert!(matches!(
            &first.effects[0],
            ServiceEffect::Dispatch {
                sequence,
                command: ServiceCommand::PausePreview,
                ..
            } if *sequence == CommandSequence::new(1)
        ));
        assert!(service.state_view().preview_pending);
        let busy = service.handle(typed_request(2, 7, false));
        assert_eq!(
            busy.rejection,
            Some(ServiceRejection::Command(
                CommandRejection::AlreadyPending {
                    command: ServiceCommand::ResumePreview
                }
            ))
        );
        assert_eq!(service.state_view().last_sequence, 1);
        let settled = service.handle(ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(7),
            sequence: CommandSequence::new(1),
        });
        assert!(settled.is_ok());
        assert!(
            settled
                .effects
                .iter()
                .any(|effect| matches!(effect, ServiceEffect::CommandSettled { .. }))
        );
        assert!(!service.state_view().preview_pending);
        let duplicate = service.handle(ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(7),
            sequence: CommandSequence::new(1),
        });
        assert_eq!(
            duplicate.rejection,
            Some(ServiceRejection::Command(CommandRejection::StaleSequence {
                last: 1,
                requested: 1
            }))
        );
        let next = service.handle(typed_request(2, 7, false));
        assert!(next.is_ok());
        assert_eq!(service.state_view().last_sequence, 2);
        let notice_count = service.notices().len();
        assert!(service.notices().all_layout_neutral());
        let _state: ServiceStateView = service.state_view();
        assert!(notice_count >= 1);
    }

    #[test]
    fn stale_generation_session_and_sequence_commands_are_rejected_without_mutation() {
        let mut service = running_service(7);
        let stale_generation = service.handle(typed_request(1, 6, true));
        assert_eq!(
            stale_generation.rejection,
            Some(ServiceRejection::Command(
                CommandRejection::StaleGeneration {
                    current: SessionGeneration::new(7),
                    requested: SessionGeneration::new(6)
                }
            ))
        );
        let zero_generation = service.handle(typed_request(1, 0, true));
        assert_eq!(
            zero_generation.rejection,
            Some(ServiceRejection::Command(
                CommandRejection::InvalidGeneration
            ))
        );
        let before = service.state_view();
        let stale_session = service.handle(ServiceInput::ObserveSession {
            generation: SessionGeneration::new(6),
            lifecycle: SessionLifecycle::Running,
        });
        assert_eq!(
            stale_session.rejection,
            Some(ServiceRejection::StaleSession {
                current: SessionGeneration::new(7),
                observed: SessionGeneration::new(6)
            })
        );
        assert_eq!(service.state_view(), before);
        let mut not_running = AppService::new(Settings::default());
        let rejected = not_running.handle(typed_request(1, 0, true));
        assert!(rejected.rejection.is_some());
        not_running.handle(ServiceInput::ObserveSession {
            generation: SessionGeneration::new(3),
            lifecycle: SessionLifecycle::Starting,
        });
        let rejected = not_running.handle(typed_request(1, 3, false));
        assert_eq!(
            rejected.rejection,
            Some(ServiceRejection::Command(
                CommandRejection::SessionNotRunning {
                    lifecycle: SessionLifecycle::Starting
                }
            ))
        );
        assert!(service.handle(typed_request(1, 7, false)).is_ok());
        let stale_sequence = service.handle(typed_request(1, 7, true));
        assert_eq!(
            stale_sequence.rejection,
            Some(ServiceRejection::Command(CommandRejection::StaleSequence {
                last: 1,
                requested: 1
            }))
        );
    }

    #[test]
    fn recording_freezes_context_settles_and_invalidates_on_calibration_or_settings_or_session() {
        let mut service = running_service(7);
        let started = recording_start(&mut service, 7);
        assert!(started.is_ok());
        let frozen = service.recording().frozen_context().unwrap();
        assert_eq!(
            frozen,
            FrozenRecordingContext::new(SessionGeneration::new(7), 1, 1, 1)
        );
        assert!(!service.state_view().preview_pending);
        let stale_confirm = service.handle(ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(6),
            sequence: CommandSequence::new(1),
        });
        assert_eq!(
            stale_confirm.rejection,
            Some(ServiceRejection::Command(
                CommandRejection::StaleGeneration {
                    current: SessionGeneration::new(7),
                    requested: SessionGeneration::new(6)
                }
            ))
        );
        assert_eq!(service.recording().frozen_context(), Some(frozen));
        let confirmed = service.handle(ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(7),
            sequence: CommandSequence::new(1),
        });
        assert!(confirmed.is_ok());
        assert!(matches!(
            &confirmed.effects[0],
            ServiceEffect::RecordingStarted { .. }
        ));
        assert!(service.recording().is_recording());
        assert_eq!(service.recording().frozen_context(), Some(frozen));
        let duplicate_stop = service.handle(ServiceInput::AdmitCommand {
            request: CommandRequest::RecordingStop {
                sequence: CommandSequence::new(2),
                generation: SessionGeneration::new(7),
                source: CommandSource::Ui,
            },
        });
        assert!(duplicate_stop.is_ok());
        let second_stop = service.handle(ServiceInput::AdmitCommand {
            request: CommandRequest::RecordingStop {
                sequence: CommandSequence::new(3),
                generation: SessionGeneration::new(7),
                source: CommandSource::Ui,
            },
        });
        assert_eq!(
            second_stop.rejection,
            Some(ServiceRejection::Recording(
                RecordingError::AlreadyPending {
                    phase: RecordingPhase::Stopping {
                        destination: RecordingDestination::new("capture/trial").unwrap()
                    }
                }
            ))
        );
        let rejected_stop = service.handle(ServiceInput::RejectCommand {
            generation: SessionGeneration::new(7),
            sequence: CommandSequence::new(2),
            reason: "worker busy".into(),
        });
        assert!(rejected_stop.is_ok());
        assert!(service.recording().is_recording());
        assert!(
            service
                .handle(ServiceInput::AdmitCommand {
                    request: CommandRequest::RecordingStop {
                        sequence: CommandSequence::new(3),
                        generation: SessionGeneration::new(7),
                        source: CommandSource::Ui,
                    },
                })
                .is_ok()
        );
        let invalidated = service.handle(ServiceInput::ObserveCalibration { revision: 2 });
        assert!(invalidated.is_ok());
        assert!(invalidated.effects.iter().any(|effect| matches!(
            effect,
            ServiceEffect::ContextInvalidated { cause, .. }
                if *cause == InvalidationCause::CalibrationChanged
        )));
        assert!(matches!(
            &service.state_view().recording_phase,
            RecordingPhase::Failed(crate::recording::RecordingFailure::Invalidated { cause, .. })
                if *cause == InvalidationCause::CalibrationChanged
        ));
        assert_eq!(service.recording().frozen_context(), None);
        assert!(
            invalidated
                .effects
                .iter()
                .any(|effect| matches!(effect, ServiceEffect::NoticePublished { .. }))
        );
        let stale_stop_confirm = service.handle(ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(7),
            sequence: CommandSequence::new(3),
        });
        assert!(stale_stop_confirm.rejection.is_some());
    }

    #[test]
    fn settings_change_while_recording_invalidates_context_and_revision_tracks() {
        let mut service = running_service(7);
        assert!(recording_start(&mut service, 7).is_ok());
        assert!(
            service
                .handle(ServiceInput::ConfirmCommand {
                    generation: SessionGeneration::new(7),
                    sequence: CommandSequence::new(1),
                })
                .is_ok()
        );
        let before = service.state_view();
        let result = service.handle(ServiceInput::ApplySettings {
            commands: vec![
                SettingsCommand::SetAccumulationMs(0),
                SettingsCommand::SetTheme(crate::settings::ThemeMode::Light),
            ],
        });
        assert!(matches!(
            result.rejection,
            Some(ServiceRejection::Settings(_))
        ));
        let mut expected_after_rejection = before.clone();
        expected_after_rejection.active_notices += 1;
        assert_eq!(service.state_view(), expected_after_rejection);
        assert!(
            result
                .effects
                .iter()
                .any(|effect| matches!(effect, ServiceEffect::NoticePublished { .. }))
        );
        let result = service.handle(ServiceInput::ApplySettings {
            commands: vec![
                SettingsCommand::SetAutoSetupBench(true),
                SettingsCommand::SetAutoSetupHotPixelCalibration(true),
                SettingsCommand::SetAutoSetupWavegen(true),
                SettingsCommand::SetAutoSetupScope(true),
            ],
        });
        assert!(result.is_ok());
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            ServiceEffect::ContextInvalidated { cause, .. }
                if *cause == InvalidationCause::SettingsChanged
        )));
        let state = service.state_view();
        assert_eq!(state.settings_revision, before.settings_revision + 1);
        assert!(state.recording_phase.name() == "failed");
        assert!(!state.preparation_ready);
        assert!(state.hardware_ready);
        let blocked = recording_start(&mut service, 7);
        assert_eq!(
            blocked.rejection,
            Some(ServiceRejection::Command(
                CommandRejection::PreparationRequired
            ))
        );
    }

    #[test]
    fn partial_hardware_blocks_recording_and_optional_devices_do_not() {
        let mut service = AppService::new(Settings::default());
        service.handle(ServiceInput::ObserveSession {
            generation: SessionGeneration::new(7),
            lifecycle: SessionLifecycle::Running,
        });
        let absent_camera = HardwareObservation {
            camera: HardwarePresence::Absent,
            piezo: HardwarePresence::Absent,
            oscilloscope: HardwarePresence::Absent,
            waveform_generator: HardwarePresence::Absent,
            display: HardwarePresence::Available,
        };
        let result = service.handle(ServiceInput::ObserveHardware {
            observation: absent_camera,
        });
        assert!(result.is_ok());
        assert_eq!(
            service.state_view().hardware_blocking,
            Some(HardwareBlockReason::Missing(HardwareDomain::Camera))
        );
        let blocked = recording_start(&mut service, 7);
        assert_eq!(
            blocked.rejection,
            Some(ServiceRejection::Command(
                CommandRejection::HardwareBlocked(HardwareDomain::Camera)
            ))
        );
        let ambiguous = HardwareObservation {
            camera: HardwarePresence::Ambiguous,
            ..absent_camera
        };
        let result = service.handle(ServiceInput::ObserveHardware {
            observation: ambiguous,
        });
        assert!(result.is_ok());
        assert_eq!(
            service.state_view().hardware_blocking,
            Some(HardwareBlockReason::Ambiguous(HardwareDomain::Camera))
        );
        let blocked = recording_start(&mut service, 7);
        assert_eq!(
            blocked.rejection,
            Some(ServiceRejection::Command(
                CommandRejection::HardwareAmbiguous(HardwareDomain::Camera)
            ))
        );
        let unchanged = service.handle(ServiceInput::ObserveHardware {
            observation: ambiguous,
        });
        assert!(unchanged.is_ok());
        assert!(unchanged.effects.is_empty());
        let available = service.handle(ServiceInput::ObserveHardware {
            observation: available_hardware(),
        });
        assert!(available.is_ok());
        assert!(service.state_view().hardware_ready);
        assert!(recording_start(&mut service, 7).is_ok());
    }

    #[test]
    fn preparation_requires_ordered_steps_and_failure_retry() {
        let mut service = running_service(7);
        assert!(
            service
                .handle(ServiceInput::ApplySettings {
                    commands: vec![
                        SettingsCommand::SetAutoSetupBench(true),
                        SettingsCommand::SetAutoSetupHotPixelCalibration(true),
                        SettingsCommand::SetDarkenBenchDisplays(true),
                    ],
                })
                .is_ok()
        );
        let out_of_order = service.handle(ServiceInput::PreparationStep {
            step: crate::recording::PreparationStep::DarkenDisplays,
        });
        assert!(matches!(
            out_of_order.rejection,
            Some(ServiceRejection::Preparation(_))
        ));
        let step = service.handle(ServiceInput::PreparationStep {
            step: crate::recording::PreparationStep::CalibrateHotPixels,
        });
        assert!(step.is_ok());
        let failed = service.handle(ServiceInput::PreparationFailed {
            step: crate::recording::PreparationStep::DarkenDisplays,
            reason: "display unreachable".into(),
        });
        assert!(failed.is_ok());
        let blocked = recording_start(&mut service, 7);
        assert_eq!(
            blocked.rejection,
            Some(ServiceRejection::Command(
                CommandRejection::PreparationFailed
            ))
        );
        let retry = service.handle(ServiceInput::PreparationRetry);
        assert!(retry.is_ok());
        assert!(
            service
                .handle(ServiceInput::PreparationStep {
                    step: crate::recording::PreparationStep::DarkenDisplays,
                })
                .is_ok()
        );
        let last = service.handle(ServiceInput::PreparationStep {
            step: crate::recording::PreparationStep::ArmBench,
        });
        assert!(last.is_ok());
        assert!(service.state_view().preparation_ready);
        assert!(recording_start(&mut service, 7).is_ok());
    }

    #[test]
    fn bridge_queue_orders_drains_backpressures_and_rejects_after_close() {
        let mut service = AppService::with_config(
            Settings::default(),
            AppServiceConfig {
                bridge_capacity: 2,
                notice_capacity: 8,
                destination_revision: 1,
            },
        );
        service.handle(ServiceInput::ObserveSession {
            generation: SessionGeneration::new(7),
            lifecycle: SessionLifecycle::Running,
        });
        service.handle(ServiceInput::ObserveHardware {
            observation: available_hardware(),
        });
        let snapshot = service.handle(ServiceInput::BridgeToolCall {
            tool: "snapshot".into(),
            destination: None,
        });
        assert_eq!(
            snapshot.effects,
            vec![ServiceEffect::BridgeSnapshotRequested]
        );
        let malformed = service.handle(ServiceInput::BridgeToolCall {
            tool: "unknown_tool".into(),
            destination: None,
        });
        assert!(matches!(
            malformed.rejection,
            Some(ServiceRejection::BridgeIntent(_))
        ));
        let queued = service.handle(ServiceInput::BridgeToolCall {
            tool: "pause_preview".into(),
            destination: None,
        });
        assert!(queued.is_ok());
        assert_eq!(service.state_view().bridge_queue_len, 1);
        let queued_recording = service.handle(ServiceInput::BridgeToolCall {
            tool: "start_recording".into(),
            destination: Some("bridge/trial".into()),
        });
        assert!(queued_recording.is_ok());
        let full = service.handle(ServiceInput::BridgeToolCall {
            tool: "stop_recording".into(),
            destination: None,
        });
        assert_eq!(
            full.rejection,
            Some(ServiceRejection::BridgeQueue(
                crate::bridge::QueueRejection::Full
            ))
        );
        let drained = service.handle(ServiceInput::DrainBridgeQueue);
        assert!(drained.is_ok());
        assert!(drained.effects.iter().any(|effect| matches!(
            effect,
            ServiceEffect::Dispatch {
                command: ServiceCommand::PausePreview,
                ..
            }
        )));
        assert_eq!(service.state_view().bridge_queue_len, 1);
        let closed = service.handle(ServiceInput::BridgeClosed);
        assert!(closed.is_ok());
        assert!(
            closed
                .effects
                .contains(&ServiceEffect::BridgeClosed { dropped: 1 })
        );
        assert!(service.state_view().bridge_closed);
        let after_close = service.handle(ServiceInput::BridgeToolCall {
            tool: "snapshot".into(),
            destination: None,
        });
        assert_eq!(
            after_close.effects,
            vec![ServiceEffect::BridgeSnapshotRequested]
        );
        let rejected = service.handle(ServiceInput::BridgeToolCall {
            tool: "start_rerun_stream".into(),
            destination: None,
        });
        assert_eq!(
            rejected.rejection,
            Some(ServiceRejection::BridgeQueue(
                crate::bridge::QueueRejection::Closed
            ))
        );
        let idempotent = service.handle(ServiceInput::BridgeClosed);
        assert!(idempotent.is_ok());
        assert!(idempotent.effects.is_empty());
    }

    #[test]
    fn voice_transcripts_match_exact_phrases_enqueue_and_ignore_extra_speech() {
        let mut service = running_service(7);
        let unmatched = service.handle(ServiceInput::VoiceTranscript {
            transcript: "please start recording now".into(),
        });
        assert!(unmatched.is_ok());
        assert!(unmatched.effects.iter().any(|effect| matches!(
            effect,
            ServiceEffect::VoiceIgnored { displayed } if displayed == "please start recording now"
        )));
        assert_eq!(service.voice_unmatched_count(), 1);
        let matched = service.handle(ServiceInput::VoiceTranscript {
            transcript: "Capture, start recording!".into(),
        });
        assert!(matched.is_ok());
        assert_eq!(
            matched.effects,
            vec![ServiceEffect::CommandQueued {
                command: ServiceCommand::StartRecording,
                source: CommandSource::Voice,
            }]
        );
        let drained = service.handle(ServiceInput::DrainBridgeQueue);
        assert!(drained.is_ok());
        assert!(drained.effects.iter().any(|effect| matches!(
            effect,
            ServiceEffect::Dispatch {
                command: ServiceCommand::StartRecording,
                source: CommandSource::Voice,
                destination: Some(destination),
                ..
            } if destination.as_str() == "recordings"
        )));
        assert!(
            service
                .handle(ServiceInput::ApplySettings {
                    commands: vec![SettingsCommand::SetVoiceCommands(false)],
                })
                .is_ok()
        );
        let disabled = service.handle(ServiceInput::VoiceTranscript {
            transcript: "stop recording".into(),
        });
        assert_eq!(disabled.rejection, Some(ServiceRejection::VoiceDisabled));
    }

    #[test]
    fn notices_deduplicate_across_surfaces_and_never_shift_layout() {
        let mut service = running_service(7);
        let notice = Notice::new(
            NoticeSeverity::Warning,
            NoticeTopic::Session,
            NoticeCode::HardwareAmbiguous,
            "Two cameras match",
        );
        let first = service.handle(ServiceInput::PublishNotice {
            notice: notice.clone(),
            surface: NoticeSurface::Toolbar,
        });
        assert!(first.is_ok());
        let id = match &first.effects[0] {
            ServiceEffect::NoticePublished { id, placement, .. } => {
                assert_eq!(*placement, NoticePlacement::Overlay);
                *id
            }
            _ => panic!("expected notice publication"),
        };
        let second = service.handle(ServiceInput::PublishNotice {
            notice: Notice::new(
                NoticeSeverity::Failure,
                NoticeTopic::Session,
                NoticeCode::HardwareAmbiguous,
                "Two cameras match",
            )
            .with_detail("devices 1 and 2"),
            surface: NoticeSurface::Diagnostics,
        });
        assert_eq!(
            second.effects,
            vec![ServiceEffect::NoticeDeduplicated { id }]
        );
        let record = service.notices().record(id).unwrap();
        assert_eq!(record.severity, NoticeSeverity::Failure);
        assert_eq!(record.placement, NoticePlacement::SideTray);
        assert!(!record.layout_shift);
        assert_eq!(record.surfaces.len(), 2);
        assert!(service.notices().all_layout_neutral());
        let empty = service.handle(ServiceInput::PublishNotice {
            notice: Notice::new(
                NoticeSeverity::Progress,
                NoticeTopic::Preview,
                NoticeCode::CommandPending,
                " ",
            ),
            surface: NoticeSurface::Toolbar,
        });
        assert!(matches!(empty.rejection, Some(ServiceRejection::Notice(_))));
        let dismissed = service.handle(ServiceInput::DismissNotice { id });
        assert_eq!(
            dismissed.effects,
            vec![ServiceEffect::NoticeDismissed { id }]
        );
        let missing = service.handle(ServiceInput::DismissNotice { id });
        assert_eq!(missing.rejection, Some(ServiceRejection::NoticeMissing(id)));
    }

    #[test]
    fn calibration_changes_and_session_transitions_invalidate_and_cancel_pending() {
        let mut service = running_service(7);
        assert!(service.handle(typed_request(1, 7, true)).is_ok());
        let invalidation = service.handle(ServiceInput::ObserveSession {
            generation: SessionGeneration::new(8),
            lifecycle: SessionLifecycle::Running,
        });
        assert!(invalidation.is_ok());
        assert!(invalidation.effects.iter().any(|effect| matches!(
            effect,
            ServiceEffect::HardwareReconcile { plan } if plan.generation == 4
        )));
        let state = service.state_view();
        assert_eq!(state.session_generation, SessionGeneration::new(8));
        assert!(!state.preview_pending);
        assert_eq!(state.last_sequence, 0);
        let stale_calibration = service.handle(ServiceInput::ObserveCalibration { revision: 1 });
        let current_calibration = service.state_view().calibration_revision;
        assert!(stale_calibration.rejection.is_none() || current_calibration == 1);
        assert!(
            service
                .handle(ServiceInput::ObserveCalibration { revision: 3 })
                .is_ok()
        );
        let stale = service.handle(ServiceInput::ObserveCalibration { revision: 2 });
        assert_eq!(
            stale.rejection,
            Some(ServiceRejection::StaleCalibration {
                current: 3,
                observed: 2
            })
        );
        assert!(recording_start(&mut service, 8).is_ok());
        let ended = service.handle(ServiceInput::ObserveSession {
            generation: SessionGeneration::new(8),
            lifecycle: SessionLifecycle::Completed,
        });
        assert!(ended.is_ok());
        assert!(matches!(
            &service.state_view().recording_phase,
            RecordingPhase::Failed(crate::recording::RecordingFailure::Invalidated { cause, .. })
                if *cause == InvalidationCause::SessionEnded
        ));
        let ended_command = service.handle(ServiceInput::SubmitCommand {
            command: ServiceCommand::PausePreview,
            source: CommandSource::Mcp,
        });
        assert_eq!(
            ended_command.rejection,
            Some(ServiceRejection::Command(CommandRejection::SessionEnded))
        );
    }

    #[test]
    fn real_destination_calibration_settings_and_hardware_changes_invalidate_and_reject_stale_confirmation()
     {
        let mut service = running_service(7);
        let observed = service.handle(ServiceInput::ObserveDestination { revision: 2 });
        assert!(observed.is_ok());
        assert_eq!(service.state_view().destination_revision, 2);
        let stale = service.handle(ServiceInput::ObserveDestination { revision: 1 });
        assert_eq!(
            stale.rejection,
            Some(ServiceRejection::StaleDestination {
                current: 2,
                observed: 1
            })
        );
        assert!(recording_start(&mut service, 7).is_ok());
        let frozen = service.recording().frozen_context().unwrap();
        assert_eq!(frozen.destination_revision(), 2);
        assert_eq!(frozen.calibration_revision(), 1);
        assert_eq!(frozen.settings_revision(), 1);
        let invalidated = service.handle(ServiceInput::ObserveCalibration { revision: 2 });
        assert!(invalidated.effects.iter().any(|effect| matches!(
            effect,
            ServiceEffect::ContextInvalidated { cause, pending_sequence, .. }
                if *cause == InvalidationCause::CalibrationChanged
                    && *pending_sequence == Some(CommandSequence::new(1))
        )));
        assert_eq!(service.recording().frozen_context(), None);
        let stale_confirmation = service.handle(ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(7),
            sequence: CommandSequence::new(1),
        });
        assert!(stale_confirmation.rejection.is_some());

        let settings = service.handle(ServiceInput::ApplySettings {
            commands: vec![SettingsCommand::SetTheme(crate::settings::ThemeMode::Light)],
        });
        assert!(settings.is_ok());
        assert_eq!(service.state_view().settings_revision, 2);
        let started = recording_start(&mut service, 7);
        assert!(started.is_ok());
        let frozen = service.recording().frozen_context().unwrap();
        assert_eq!(frozen.calibration_revision(), 2);
        assert_eq!(frozen.settings_revision(), 2);
        assert_eq!(frozen.destination_revision(), 2);
        assert!(
            service
                .handle(ServiceInput::ConfirmCommand {
                    generation: SessionGeneration::new(7),
                    sequence: CommandSequence::new(2),
                })
                .is_ok()
        );
        let destination = service.handle(ServiceInput::ObserveDestination { revision: 3 });
        assert!(destination.effects.iter().any(|effect| matches!(
            effect,
            ServiceEffect::ContextInvalidated { cause, .. }
                if *cause == InvalidationCause::DestinationChanged
        )));
        assert_eq!(service.recording().frozen_context(), None);

        let started = recording_start(&mut service, 7);
        assert!(started.is_ok());
        assert_eq!(
            service
                .recording()
                .frozen_context()
                .unwrap()
                .destination_revision(),
            3
        );
        let topology = service.handle(ServiceInput::ObserveHardware {
            observation: HardwareObservation {
                piezo: HardwarePresence::Absent,
                ..available_hardware()
            },
        });
        assert!(topology.effects.iter().any(|effect| matches!(
            effect,
            ServiceEffect::ContextInvalidated { cause, .. }
                if *cause == InvalidationCause::HardwareTopologyChanged
        )));
        assert_eq!(service.recording().frozen_context(), None);
    }

    #[test]
    fn source_scope_adopts_external_recording_and_reset_fences_stale_generation() {
        let mut service = AppService::new(Settings::default());
        assert!(
            service
                .handle(ServiceInput::ObserveSource {
                    source: crate::command::ServiceSource::Synthetic,
                })
                .is_ok()
        );
        assert!(
            !service
                .reconcile_plan()
                .requirements
                .required_for(HardwareDomain::Camera)
        );
        assert!(
            service
                .handle(ServiceInput::ObserveSession {
                    generation: SessionGeneration::new(4),
                    lifecycle: SessionLifecycle::Running,
                })
                .is_ok()
        );
        assert!(
            service
                .handle(ServiceInput::ObserveRecordingActive {
                    destination: RecordingDestination::new("capture/external").unwrap(),
                })
                .is_ok()
        );
        assert!(service.recording().is_recording());
        let frozen = service.recording().frozen_context().unwrap();
        assert_eq!(frozen.session_generation(), SessionGeneration::new(4));
        let stop = service.handle(ServiceInput::AdmitCommand {
            request: CommandRequest::RecordingStop {
                sequence: CommandSequence::new(1),
                generation: SessionGeneration::new(4),
                source: CommandSource::Ui,
            },
        });
        assert!(stop.is_ok());
        assert!(
            service
                .handle(ServiceInput::ConfirmCommand {
                    generation: SessionGeneration::new(4),
                    sequence: CommandSequence::new(1),
                })
                .is_ok()
        );
        assert!(matches!(
            service.state_view().recording_phase,
            RecordingPhase::Completed { .. }
        ));
        let reset = service.handle(ServiceInput::ResetSession);
        assert!(reset.is_ok());
        assert_eq!(
            service.state_view().session_generation,
            SessionGeneration::default()
        );
        assert_eq!(service.state_view().lifecycle, SessionLifecycle::Detached);
        let fresh = service.handle(ServiceInput::ObserveSession {
            generation: SessionGeneration::new(1),
            lifecycle: SessionLifecycle::Running,
        });
        assert!(fresh.is_ok());
        assert_eq!(
            service.state_view().session_generation,
            SessionGeneration::new(1)
        );
    }
}
