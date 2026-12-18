use capture_protocol_core::configuration::ConfigurationState;
use capture_protocol_core::wire;
use native_stream_types::NativeRecordingConfiguration;

use crate::category::FailureCategory;

pub mod channel {
    use std::collections::BTreeMap;

    use crate::category::FailureCategory;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub enum ChannelId {
        RawEvidence,
        DerivedMcap,
        PiezoSpool,
        Preview,
        Rerun,
        Diagnostics,
        Output,
        PiezoInput,
    }

    impl ChannelId {
        pub const ALL: [Self; 8] = [
            Self::RawEvidence,
            Self::DerivedMcap,
            Self::PiezoSpool,
            Self::Preview,
            Self::Rerun,
            Self::Diagnostics,
            Self::Output,
            Self::PiezoInput,
        ];

        pub const fn name(self) -> &'static str {
            match self {
                Self::RawEvidence => "raw_evidence",
                Self::DerivedMcap => "derived_mcap",
                Self::PiezoSpool => "piezo_spool",
                Self::Preview => "preview",
                Self::Rerun => "rerun",
                Self::Diagnostics => "diagnostics",
                Self::Output => "output",
                Self::PiezoInput => "piezo_input",
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ChannelHealthState {
        Healthy,
        Failed,
        Unavailable,
        Recovering,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct FailureRecord {
        pub category: FailureCategory,
        pub message: String,
        pub generation: u64,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ChannelHealth {
        pub state: ChannelHealthState,
        pub failure: Option<FailureRecord>,
    }

    impl ChannelHealth {
        pub fn healthy() -> Self {
            Self {
                state: ChannelHealthState::Healthy,
                failure: None,
            }
        }

        pub fn failed(
            category: FailureCategory,
            message: impl Into<String>,
            generation: u64,
        ) -> Self {
            Self {
                state: ChannelHealthState::Failed,
                failure: Some(FailureRecord {
                    category,
                    message: message.into(),
                    generation,
                }),
            }
        }
    }

    pub struct ChannelRegistry {
        channels: BTreeMap<ChannelId, ChannelHealth>,
        generations: BTreeMap<ChannelId, u64>,
    }

    impl Default for ChannelRegistry {
        fn default() -> Self {
            Self::new()
        }
    }

    impl ChannelRegistry {
        pub fn new() -> Self {
            let mut channels = BTreeMap::new();
            for channel in ChannelId::ALL {
                channels.insert(channel, ChannelHealth::healthy());
            }
            Self {
                channels,
                generations: BTreeMap::new(),
            }
        }

        pub fn health(&self, channel: ChannelId) -> &ChannelHealth {
            self.channels.get(&channel).unwrap_or(&EMPTY_HEALTH)
        }

        pub fn is_failed(&self, channel: ChannelId) -> bool {
            self.health(channel).state == ChannelHealthState::Failed
        }

        pub fn latch_failure(
            &mut self,
            channel: ChannelId,
            category: FailureCategory,
            message: impl Into<String>,
        ) -> FailureRecord {
            let generation = self.generation(channel);
            let record = FailureRecord {
                category,
                message: message.into(),
                generation,
            };
            let health = self
                .channels
                .entry(channel)
                .or_insert_with(ChannelHealth::healthy);
            if health.failure.is_none() {
                *health = ChannelHealth {
                    state: ChannelHealthState::Failed,
                    failure: Some(record.clone()),
                };
            }
            record
        }

        pub fn mark_unavailable(&mut self, channel: ChannelId) {
            self.channels.insert(
                channel,
                ChannelHealth {
                    state: ChannelHealthState::Unavailable,
                    failure: None,
                },
            );
        }

        pub fn reset_for_new_recording(&mut self, channel: ChannelId) {
            let generation = self.generations.entry(channel).or_insert(0);
            *generation = generation.saturating_add(1);
            self.channels.insert(channel, ChannelHealth::healthy());
        }

        pub fn generation(&self, channel: ChannelId) -> u64 {
            self.generations.get(&channel).copied().unwrap_or(0)
        }

        pub fn failure(&self, channel: ChannelId) -> Option<&FailureRecord> {
            self.health(channel).failure.as_ref()
        }
    }

    static EMPTY_HEALTH: ChannelHealth = ChannelHealth {
        state: ChannelHealthState::Healthy,
        failure: None,
    };
}

pub mod ledger {
    use std::collections::BTreeMap;

    use crate::recording::RecordEpoch;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct LedgerSummary {
        pub events_admitted: u64,
        pub triggers_admitted: u64,
        pub piezo_samples_admitted: u64,
        pub raw_blocks_admitted: u64,
        pub raw_bytes_admitted: u64,
        pub mcap_events_written: u64,
        pub mcap_triggers_written: u64,
        pub mcap_piezo_written: u64,
        pub piezo_spool_samples: u64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum LedgerViolation {
        MissingAdmittedData,
        RawExceededAdmitted {
            raw_blocks: u64,
            admitted_blocks: u64,
        },
        McapEventsMismatch {
            expected: u64,
            actual: u64,
        },
        McapTriggersMismatch {
            expected: u64,
            actual: u64,
        },
        McapPiezoMismatch {
            expected: u64,
            actual: u64,
        },
        SpoolMismatch {
            expected: u64,
            actual: u64,
        },
    }

    #[derive(Clone, Debug, Default)]
    pub struct TrialLedger {
        pub epoch: Option<RecordEpoch>,
        pub summary: LedgerSummary,
        pub raw_complete: bool,
        pub mcap_complete: bool,
    }

    #[derive(Clone, Debug, Default)]
    pub struct LosslessLedger {
        trials: BTreeMap<u64, TrialLedger>,
        current_epoch: Option<RecordEpoch>,
    }

    impl LosslessLedger {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn begin_trial(&mut self, epoch: RecordEpoch) {
            self.current_epoch = Some(epoch);
            self.trials
                .entry(epoch.sequence())
                .or_insert_with(|| TrialLedger {
                    epoch: Some(epoch),
                    ..TrialLedger::default()
                });
        }

        pub fn end_trial(&mut self) {
            self.current_epoch = None;
        }

        pub fn trial(&self, epoch: RecordEpoch) -> Option<&TrialLedger> {
            self.trials.get(&epoch.sequence())
        }

        fn current_trial_mut(&mut self, epoch: Option<RecordEpoch>) -> Option<&mut TrialLedger> {
            let epoch = epoch.or(self.current_epoch)?;
            self.trials.get_mut(&epoch.sequence())
        }

        pub fn record_batch(&mut self, epoch: Option<RecordEpoch>, events: u64, triggers: u64) {
            if let Some(trial) = self.current_trial_mut(epoch) {
                trial.summary.events_admitted =
                    trial.summary.events_admitted.saturating_add(events);
                trial.summary.triggers_admitted =
                    trial.summary.triggers_admitted.saturating_add(triggers);
            }
        }

        pub fn record_piezo(&mut self, epoch: Option<RecordEpoch>, samples: u64) {
            if let Some(trial) = self.current_trial_mut(epoch) {
                trial.summary.piezo_samples_admitted =
                    trial.summary.piezo_samples_admitted.saturating_add(samples);
            }
        }

        pub fn record_raw_block(&mut self, epoch: RecordEpoch, bytes: u64) {
            if let Some(trial) = self.trials.get_mut(&epoch.sequence()) {
                trial.summary.raw_blocks_admitted =
                    trial.summary.raw_blocks_admitted.saturating_add(1);
                trial.summary.raw_bytes_admitted =
                    trial.summary.raw_bytes_admitted.saturating_add(bytes);
            }
        }

        pub fn record_mcap(&mut self, epoch: RecordEpoch, events: u64, triggers: u64, piezo: u64) {
            if let Some(trial) = self.trials.get_mut(&epoch.sequence()) {
                trial.summary.mcap_events_written =
                    trial.summary.mcap_events_written.saturating_add(events);
                trial.summary.mcap_triggers_written =
                    trial.summary.mcap_triggers_written.saturating_add(triggers);
                trial.summary.mcap_piezo_written =
                    trial.summary.mcap_piezo_written.saturating_add(piezo);
            }
        }

        pub fn record_spool(&mut self, epoch: RecordEpoch, samples: u64) {
            if let Some(trial) = self.trials.get_mut(&epoch.sequence()) {
                trial.summary.piezo_spool_samples =
                    trial.summary.piezo_spool_samples.saturating_add(samples);
            }
        }

        pub fn mark_raw_complete(&mut self, epoch: RecordEpoch) {
            if let Some(trial) = self.trials.get_mut(&epoch.sequence()) {
                trial.raw_complete = true;
            }
        }

        pub fn mark_mcap_complete(&mut self, epoch: RecordEpoch) {
            if let Some(trial) = self.trials.get_mut(&epoch.sequence()) {
                trial.mcap_complete = true;
            }
        }

        pub fn verify_trial(&self, epoch: RecordEpoch) -> Result<LedgerSummary, LedgerViolation> {
            let trial = self
                .trials
                .get(&epoch.sequence())
                .ok_or(LedgerViolation::MissingAdmittedData)?;
            let summary = trial.summary;
            if trial.raw_complete
                && summary.raw_blocks_admitted != 0
                && summary.events_admitted == 0
            {
                return Err(LedgerViolation::MissingAdmittedData);
            }
            if trial.mcap_complete {
                if summary.mcap_events_written != summary.events_admitted {
                    return Err(LedgerViolation::McapEventsMismatch {
                        expected: summary.events_admitted,
                        actual: summary.mcap_events_written,
                    });
                }
                if summary.mcap_triggers_written != summary.triggers_admitted {
                    return Err(LedgerViolation::McapTriggersMismatch {
                        expected: summary.triggers_admitted,
                        actual: summary.mcap_triggers_written,
                    });
                }
                if summary.mcap_piezo_written != summary.piezo_samples_admitted {
                    return Err(LedgerViolation::McapPiezoMismatch {
                        expected: summary.piezo_samples_admitted,
                        actual: summary.mcap_piezo_written,
                    });
                }
            }
            Ok(summary)
        }
    }
}

pub mod mcap {
    use crate::category::FailureCategory;
    use crate::ports::McapStorageReceipt;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum DerivedMcapPhase {
        #[default]
        Idle,
        Starting,
        Live,
        LiveUnavailable,
        Finalizing,
        DerivingFromRaw,
        Complete,
        Unavailable,
        Failed {
            outcome: capture_protocol_core::wire::RecordingOutcome,
        },
    }

    impl DerivedMcapPhase {
        pub fn wire_phase(self) -> capture_protocol_core::wire::DerivedMcapPhase {
            use capture_protocol_core::wire::DerivedMcapPhase as Wire;
            match self {
                Self::Idle => Wire::Idle,
                Self::Starting | Self::Live | Self::Failed { .. } => Wire::Live,
                Self::LiveUnavailable => Wire::LiveUnavailable,
                Self::Finalizing => Wire::Live,
                Self::DerivingFromRaw => Wire::DerivingFromRaw,
                Self::Complete => Wire::Complete,
                Self::Unavailable => Wire::Unavailable,
            }
        }

        pub fn summary_label(self) -> &'static str {
            match self {
                Self::Idle => "idle",
                Self::Starting => "starting",
                Self::Live => "live",
                Self::LiveUnavailable => "live_unavailable",
                Self::Finalizing => "finalizing",
                Self::DerivingFromRaw => "deriving_from_raw",
                Self::Complete => "complete",
                Self::Unavailable => "unavailable",
                Self::Failed { .. } => "failed",
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum DerivedOutputFailureKind {
        Start,
        Submit,
        AdmissionOverflow,
        Finalize,
        Recovery,
        PiezoSpool,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct DerivedOutputFailure {
        pub kind: DerivedOutputFailureKind,
        pub message: String,
    }

    impl DerivedOutputFailure {
        pub fn new(kind: DerivedOutputFailureKind, message: impl Into<String>) -> Self {
            Self {
                kind,
                message: message.into(),
            }
        }

        pub fn finish(message: impl Into<String>) -> Self {
            Self::new(DerivedOutputFailureKind::Finalize, message)
        }

        pub fn recovery(message: impl Into<String>) -> Self {
            Self::new(DerivedOutputFailureKind::Recovery, message)
        }

        pub fn piezo_spool(message: impl Into<String>) -> Self {
            Self::new(DerivedOutputFailureKind::PiezoSpool, message)
        }

        pub fn is_admission(&self) -> bool {
            self.kind == DerivedOutputFailureKind::AdmissionOverflow
        }

        pub fn message(&self) -> &str {
            &self.message
        }

        pub fn category(&self) -> FailureCategory {
            match self.kind {
                DerivedOutputFailureKind::Start => FailureCategory::RecordingStart,
                DerivedOutputFailureKind::Submit => FailureCategory::RecordingSubmit,
                DerivedOutputFailureKind::AdmissionOverflow => FailureCategory::RecordingOverflow,
                DerivedOutputFailureKind::Finalize => FailureCategory::RecordingFinish,
                DerivedOutputFailureKind::Recovery => FailureCategory::RecordingDerivedOutput,
                DerivedOutputFailureKind::PiezoSpool => FailureCategory::PiezoSpool,
            }
        }
    }

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct DerivedMcapStats {
        pub phase: DerivedMcapPhase,
        pub path: Option<String>,
        pub events_written: u64,
        pub triggers_written: u64,
        pub bytes_written: u64,
        pub queue_bytes: usize,
        pub high_water_bytes: usize,
        pub live_failures: u64,
        pub admission_failures: u64,
        pub recovery_attempts: u32,
        pub derivation_elapsed_ms: u64,
        pub failure: Option<DerivedOutputFailure>,
        pub piezo_samples_written: u64,
    }

    impl DerivedMcapStats {
        pub fn live_progress(&mut self, receipt: &McapStorageReceipt, failed: Option<&str>) {
            self.events_written = receipt.events_written;
            self.triggers_written = receipt.triggers_written;
            self.piezo_samples_written = receipt.piezo_samples_written;
            self.bytes_written = receipt.bytes_written;
            self.queue_bytes = 0;
            if let Some(message) = failed {
                self.live_unavailable(DerivedOutputFailure::finish(message));
            }
        }

        pub fn live_unavailable(&mut self, failure: DerivedOutputFailure) {
            if !matches!(
                self.phase,
                DerivedMcapPhase::LiveUnavailable
                    | DerivedMcapPhase::DerivingFromRaw
                    | DerivedMcapPhase::Complete
                    | DerivedMcapPhase::Unavailable
            ) {
                self.live_failures = self.live_failures.saturating_add(1);
                if failure.is_admission() {
                    self.admission_failures = self.admission_failures.saturating_add(1);
                }
            }
            self.phase = DerivedMcapPhase::LiveUnavailable;
            self.failure = Some(failure);
            self.queue_bytes = 0;
        }

        pub fn begin_derivation(&mut self) {
            self.phase = DerivedMcapPhase::DerivingFromRaw;
            self.recovery_attempts = self.recovery_attempts.saturating_add(1);
            self.failure = None;
            self.queue_bytes = 0;
        }

        pub fn derivation_complete(&mut self, receipt: &McapStorageReceipt) {
            self.phase = DerivedMcapPhase::Complete;
            self.events_written = receipt.events_written;
            self.triggers_written = receipt.triggers_written;
            self.bytes_written = receipt.bytes_written;
            self.piezo_samples_written = receipt.piezo_samples_written;
            self.queue_bytes = 0;
            self.failure = None;
        }

        pub fn derivation_failed(&mut self, failure: DerivedOutputFailure) {
            self.phase = DerivedMcapPhase::Unavailable;
            self.failure = Some(failure);
        }

        pub fn error(&self) -> Option<&str> {
            self.failure.as_ref().map(DerivedOutputFailure::message)
        }

        pub fn is_complete(&self) -> bool {
            self.phase == DerivedMcapPhase::Complete
        }

        pub fn is_unavailable(&self) -> bool {
            matches!(
                self.phase,
                DerivedMcapPhase::LiveUnavailable | DerivedMcapPhase::Unavailable
            )
        }
    }
}

pub mod raw {
    use capture_protocol_core::wire;

    use crate::category::FailureCategory;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RawTrialPhase {
        Absent,
        Active,
        Complete,
        Incomplete,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RawFinalizeFailureKind {
        OperatorAbort,
        ExecutionAbort,
        AdmissionFailure,
        SinkDetached,
        WriterUnavailable,
        IncompleteEvidence,
        MissingEvidencePath,
        FinalizationPanic,
        PiezoSpool,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct RawFinalizeFailure {
        pub kind: RawFinalizeFailureKind,
        pub outcome: wire::RecordingOutcome,
        pub message: String,
    }

    impl RawFinalizeFailure {
        pub fn new(
            kind: RawFinalizeFailureKind,
            outcome: wire::RecordingOutcome,
            message: impl Into<String>,
        ) -> Self {
            Self {
                kind,
                outcome,
                message: message.into(),
            }
        }

        pub fn outcome(&self) -> wire::RecordingOutcome {
            self.outcome
        }

        pub fn message(&self) -> &str {
            &self.message
        }

        pub fn category(&self) -> FailureCategory {
            match self.kind {
                RawFinalizeFailureKind::OperatorAbort => FailureCategory::RecordingAbort,
                _ => FailureCategory::RecordingRawFinalize,
            }
        }
    }

    #[derive(Clone, Debug, Default, PartialEq)]
    pub enum RawTrialState {
        #[default]
        Absent,
        Active {
            path: String,
        },
        Complete {
            path: String,
            bytes_written: u64,
            blocks_admitted: u64,
            blocks_written: u64,
        },
        Incomplete {
            path: String,
            bytes_written: u64,
            blocks_admitted: u64,
            blocks_written: u64,
            outcome: wire::RecordingOutcome,
            failure: RawFinalizeFailure,
        },
    }

    impl RawTrialState {
        pub fn active(path: String) -> Self {
            Self::Active { path }
        }

        pub fn phase(&self) -> RawTrialPhase {
            match self {
                Self::Absent => RawTrialPhase::Absent,
                Self::Active { .. } => RawTrialPhase::Active,
                Self::Complete { .. } => RawTrialPhase::Complete,
                Self::Incomplete { .. } => RawTrialPhase::Incomplete,
            }
        }

        pub fn path(&self) -> Option<&str> {
            match self {
                Self::Absent => None,
                Self::Active { path }
                | Self::Complete { path, .. }
                | Self::Incomplete { path, .. } => Some(path),
            }
        }

        pub fn bytes_written(&self) -> u64 {
            match self {
                Self::Absent | Self::Active { .. } => 0,
                Self::Complete { bytes_written, .. } | Self::Incomplete { bytes_written, .. } => {
                    *bytes_written
                }
            }
        }

        pub fn blocks_admitted(&self) -> u64 {
            match self {
                Self::Absent | Self::Active { .. } => 0,
                Self::Complete {
                    blocks_admitted, ..
                }
                | Self::Incomplete {
                    blocks_admitted, ..
                } => *blocks_admitted,
            }
        }

        pub fn blocks_written(&self) -> u64 {
            match self {
                Self::Absent | Self::Active { .. } => 0,
                Self::Complete { blocks_written, .. } | Self::Incomplete { blocks_written, .. } => {
                    *blocks_written
                }
            }
        }

        pub fn outcome(&self) -> wire::RecordingOutcome {
            match self {
                Self::Absent | Self::Active { .. } => wire::RecordingOutcome::Unknown,
                Self::Complete { .. } => wire::RecordingOutcome::Completed,
                Self::Incomplete { outcome, .. } => *outcome,
            }
        }

        pub fn failure(&self) -> Option<&RawFinalizeFailure> {
            match self {
                Self::Incomplete { failure, .. } => Some(failure),
                Self::Absent | Self::Active { .. } | Self::Complete { .. } => None,
            }
        }

        pub fn error(&self) -> Option<&str> {
            self.failure().map(RawFinalizeFailure::message)
        }

        pub fn finalized(&self) -> bool {
            matches!(self, Self::Complete { .. })
        }

        pub fn wire_phase(&self) -> wire::RawEvidencePhase {
            match self.phase() {
                RawTrialPhase::Absent => wire::RawEvidencePhase::Idle,
                RawTrialPhase::Active => wire::RawEvidencePhase::Recording,
                RawTrialPhase::Complete => wire::RawEvidencePhase::Complete,
                RawTrialPhase::Incomplete => wire::RawEvidencePhase::Failed,
            }
        }

        pub fn fail_finalization(&mut self, failure: RawFinalizeFailure) -> bool {
            let (path, bytes_written, blocks_admitted, blocks_written) = match self {
                Self::Absent => return false,
                Self::Active { path } => (path.clone(), 0, 0, 0),
                Self::Complete {
                    path,
                    bytes_written,
                    blocks_admitted,
                    blocks_written,
                }
                | Self::Incomplete {
                    path,
                    bytes_written,
                    blocks_admitted,
                    blocks_written,
                    ..
                } => (
                    path.clone(),
                    *bytes_written,
                    *blocks_admitted,
                    *blocks_written,
                ),
            };
            let outcome = failure.outcome();
            *self = Self::Incomplete {
                path,
                bytes_written,
                blocks_admitted,
                blocks_written,
                outcome,
                failure,
            };
            true
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum RawAbortReason {
        Operator(String),
        Failure(String),
    }

    impl RawAbortReason {
        pub fn message(&self) -> &str {
            match self {
                Self::Operator(message) | Self::Failure(message) => message,
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordEpoch(u64);

impl RecordEpoch {
    pub const fn from_sequence(sequence: u64) -> Self {
        Self(sequence)
    }

    pub const fn sequence(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecordingLifecycle {
    #[default]
    Idle,
    Starting,
    Recording,
    Flushing,
    Completed,
    Failed {
        outcome: wire::RecordingOutcome,
    },
}

impl RecordingLifecycle {
    pub fn phase(self) -> wire::RecordingPhase {
        match self {
            Self::Idle => wire::RecordingPhase::Idle,
            Self::Starting => wire::RecordingPhase::Starting,
            Self::Recording => wire::RecordingPhase::Recording,
            Self::Flushing => wire::RecordingPhase::Flushing,
            Self::Completed => wire::RecordingPhase::Completed,
            Self::Failed { .. } => wire::RecordingPhase::Failed,
        }
    }

    pub fn outcome(self) -> wire::RecordingOutcome {
        match self {
            Self::Flushing | Self::Completed => wire::RecordingOutcome::Completed,
            Self::Failed { outcome } => outcome,
            Self::Idle | Self::Starting | Self::Recording => wire::RecordingOutcome::Unknown,
        }
    }

    pub fn finalized(self) -> bool {
        self == Self::Completed
    }
}

pub fn recording_lifecycle_transition_legal(
    from: RecordingLifecycle,
    to: RecordingLifecycle,
) -> bool {
    matches!(
        (from, to),
        (RecordingLifecycle::Idle, RecordingLifecycle::Idle)
            | (RecordingLifecycle::Idle, RecordingLifecycle::Starting)
            | (RecordingLifecycle::Starting, RecordingLifecycle::Recording)
            | (
                RecordingLifecycle::Starting,
                RecordingLifecycle::Failed { .. }
            )
            | (RecordingLifecycle::Recording, RecordingLifecycle::Recording)
            | (RecordingLifecycle::Recording, RecordingLifecycle::Flushing)
            | (
                RecordingLifecycle::Recording,
                RecordingLifecycle::Failed { .. }
            )
            | (RecordingLifecycle::Flushing, RecordingLifecycle::Completed)
            | (
                RecordingLifecycle::Flushing,
                RecordingLifecycle::Failed { .. }
            )
            | (RecordingLifecycle::Completed, RecordingLifecycle::Idle)
            | (RecordingLifecycle::Completed, RecordingLifecycle::Starting)
            | (RecordingLifecycle::Failed { .. }, RecordingLifecycle::Idle)
            | (
                RecordingLifecycle::Failed { .. },
                RecordingLifecycle::Starting
            )
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingStartFailure {
    pub kind: RecordingStartFailureKind,
    pub message: String,
}

impl RecordingStartFailure {
    pub fn new(kind: RecordingStartFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn category(&self) -> FailureCategory {
        FailureCategory::RecordingStart
    }
}

impl std::fmt::Display for RecordingStartFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingStartFailureKind {
    CameraConfiguration,
    RecordingPhase,
    Destination,
    RawEvidence,
    DerivedStart,
    CaptureAdmission,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordingStats {
    pub path: Option<String>,
    pub failure: Option<String>,
    pub raw: raw::RawTrialState,
    pub derived: mcap::DerivedMcapStats,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordingStatsProjection {
    pub raw: raw::RawTrialPhase,
    pub derived: mcap::DerivedMcapPhase,
}

impl RecordingStats {
    pub fn lifecycle(&self) -> RecordingLifecycle {
        match self.raw.phase() {
            raw::RawTrialPhase::Absent => match self.derived.phase {
                mcap::DerivedMcapPhase::Idle => RecordingLifecycle::Idle,
                mcap::DerivedMcapPhase::Starting => RecordingLifecycle::Starting,
                mcap::DerivedMcapPhase::Live | mcap::DerivedMcapPhase::DerivingFromRaw => {
                    RecordingLifecycle::Recording
                }
                mcap::DerivedMcapPhase::Finalizing => RecordingLifecycle::Flushing,
                mcap::DerivedMcapPhase::Complete => RecordingLifecycle::Completed,
                mcap::DerivedMcapPhase::LiveUnavailable | mcap::DerivedMcapPhase::Unavailable => {
                    RecordingLifecycle::Failed {
                        outcome: wire::RecordingOutcome::FailedIncomplete,
                    }
                }
                mcap::DerivedMcapPhase::Failed { outcome } => {
                    RecordingLifecycle::Failed { outcome }
                }
            },
            raw::RawTrialPhase::Active => RecordingLifecycle::Recording,
            raw::RawTrialPhase::Incomplete => RecordingLifecycle::Failed {
                outcome: self.raw.outcome(),
            },
            raw::RawTrialPhase::Complete => match self.derived.phase {
                mcap::DerivedMcapPhase::Idle
                | mcap::DerivedMcapPhase::Complete
                | mcap::DerivedMcapPhase::Unavailable => RecordingLifecycle::Completed,
                mcap::DerivedMcapPhase::Starting
                | mcap::DerivedMcapPhase::Live
                | mcap::DerivedMcapPhase::LiveUnavailable
                | mcap::DerivedMcapPhase::Finalizing
                | mcap::DerivedMcapPhase::DerivingFromRaw
                | mcap::DerivedMcapPhase::Failed { .. } => RecordingLifecycle::Flushing,
            },
        }
    }

    pub fn phase(&self) -> wire::RecordingPhase {
        self.lifecycle().phase()
    }

    pub fn outcome(&self) -> wire::RecordingOutcome {
        self.lifecycle().outcome()
    }

    pub fn finalized(&self) -> bool {
        self.lifecycle().finalized()
    }

    pub fn note_derived_failure(&mut self, failure: mcap::DerivedOutputFailure) {
        self.derived.live_unavailable(failure.clone());
        self.failure = Some(failure.message);
    }

    pub fn record_start_rejection(&mut self, failure: RecordingStartFailure) {
        self.failure = Some(failure.message);
    }

    pub fn clear_failure(&mut self) {
        self.failure = None;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecordingRequestState {
    #[default]
    Inactive,
    Active,
}

impl RecordingRequestState {
    pub const fn is_requested(self) -> bool {
        matches!(self, Self::Active)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RawSlotState {
    #[default]
    Idle,
    Active {
        epoch: RecordEpoch,
    },
    Stopping {
        epoch: RecordEpoch,
    },
    Finalizing {
        epoch: RecordEpoch,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawRecordingSlot {
    state: RawSlotState,
    next_epoch: u64,
}

impl RawRecordingSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> RawSlotState {
        self.state
    }

    pub fn active_epoch(&self) -> Option<RecordEpoch> {
        match self.state {
            RawSlotState::Active { epoch } => Some(epoch),
            _ => None,
        }
    }

    fn recording_epoch(&self) -> Option<RecordEpoch> {
        match self.state {
            RawSlotState::Active { epoch } | RawSlotState::Stopping { epoch } => Some(epoch),
            RawSlotState::Idle | RawSlotState::Finalizing { .. } => None,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state, RawSlotState::Active { .. })
    }

    pub fn is_finalizing(&self) -> bool {
        matches!(
            self.state,
            RawSlotState::Stopping { .. } | RawSlotState::Finalizing { .. }
        )
    }

    pub fn begin(&mut self) -> RecordEpoch {
        let epoch = RecordEpoch::from_sequence(self.next_epoch.saturating_add(1));
        self.next_epoch = epoch.sequence();
        self.state = RawSlotState::Active { epoch };
        epoch
    }

    pub fn begin_at(&mut self, epoch: RecordEpoch) -> RecordEpoch {
        self.next_epoch = self.next_epoch.max(epoch.sequence());
        self.state = RawSlotState::Active { epoch };
        epoch
    }

    pub fn detach(&mut self) -> Option<RecordEpoch> {
        match self.state {
            RawSlotState::Active { epoch } => {
                self.state = RawSlotState::Stopping { epoch };
                Some(epoch)
            }
            _ => None,
        }
    }

    pub fn begin_finalization(&mut self) -> bool {
        match self.state {
            RawSlotState::Stopping { epoch } => {
                self.state = RawSlotState::Finalizing { epoch };
                true
            }
            _ => false,
        }
    }

    pub fn complete_finalization(&mut self) {
        if matches!(self.state, RawSlotState::Finalizing { .. }) {
            self.state = RawSlotState::Idle;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordingRuntimeCore {
    request: RecordingRequestState,
    raw: RawRecordingSlot,
}

impl RecordingRuntimeCore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn request(&self) -> RecordingRequestState {
        self.request
    }

    pub fn is_requested(&self) -> bool {
        self.request.is_requested()
    }

    pub fn activate_request(&mut self) {
        self.request = RecordingRequestState::Active;
    }

    pub fn deactivate_request(&mut self) {
        self.request = RecordingRequestState::Inactive;
    }

    pub fn raw(&self) -> &RawRecordingSlot {
        &self.raw
    }

    pub fn raw_mut(&mut self) -> &mut RawRecordingSlot {
        &mut self.raw
    }

    pub fn active_raw_epoch(&self) -> Option<RecordEpoch> {
        self.raw.active_epoch()
    }

    pub fn raw_is_active(&self) -> bool {
        self.raw.is_active()
    }

    pub fn raw_is_finalizing(&self) -> bool {
        self.raw.is_finalizing()
    }

    pub fn accepts_membership(&self, membership: Option<RecordEpoch>) -> bool {
        match membership {
            None => self.is_requested(),
            Some(epoch) => self.is_requested() && self.raw.recording_epoch() == Some(epoch),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingConfigurationError {
    EmptyDestination,
    Evt3Destination,
    MissingMcapExtension,
    ReopenRequired,
    PendingConfiguration,
    UnconfiguredReopen,
    Configuration(String),
    PacketTooLarge,
    Protocol(capture_protocol_core::configuration::ConfigurationError),
}

impl std::fmt::Display for RecordingConfigurationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyDestination => formatter.write_str("recording destination path is empty"),
            Self::Evt3Destination => formatter.write_str(
                "the recording destination already uses the raw EVT3 evidence extension; choose an MCAP destination",
            ),
            Self::MissingMcapExtension => {
                formatter.write_str("the recording destination must use the .mcap extension")
            }
            Self::ReopenRequired => formatter.write_str(
                "Recording is blocked after an unverified live sensor update. Use Reconnect camera to re-establish the requested settings before recording.",
            ),
            Self::PendingConfiguration => {
                formatter.write_str("camera configuration request has not returned")
            }
            Self::UnconfiguredReopen => formatter.write_str(
                "recording requires a completed configured camera reopen after a live SDK submission",
            ),
            Self::Configuration(message) => formatter.write_str(message),
            Self::PacketTooLarge => {
                formatter.write_str("recording configuration packet exceeds the 4 MiB envelope limit")
            }
            Self::Protocol(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for RecordingConfigurationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Protocol(error) => Some(error),
            _ => None,
        }
    }
}

pub fn validate_recording_destination(path: &str) -> Result<(), RecordingConfigurationError> {
    if path.is_empty() {
        return Err(RecordingConfigurationError::EmptyDestination);
    }
    if path.to_ascii_lowercase().ends_with(".evt3") {
        return Err(RecordingConfigurationError::Evt3Destination);
    }
    if !path.to_ascii_lowercase().ends_with(".mcap") {
        return Err(RecordingConfigurationError::MissingMcapExtension);
    }
    Ok(())
}

pub fn recording_start_configuration(
    path: &str,
    pending_sensor: bool,
    state: Option<&ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    recording_requires_reopen: bool,
) -> Result<NativeRecordingConfiguration, RecordingConfigurationError> {
    validate_recording_destination(path)?;
    if recording_requires_reopen {
        return Err(RecordingConfigurationError::ReopenRequired);
    }
    if pending_sensor {
        return Err(RecordingConfigurationError::PendingConfiguration);
    }
    if let Some(state) = state
        && (state.apply_status == wire::ApplyStatus::DriverCallReturned
            || state.applied.as_ref() != Some(&state.requested))
    {
        return Err(RecordingConfigurationError::UnconfiguredReopen);
    }
    if let Some(state) = state
        && let Some(error) = state.error.as_ref()
    {
        return Err(RecordingConfigurationError::Configuration(error.clone()));
    }
    let mut metadata = Vec::new();
    if let Some(state) = state {
        metadata.push((
            "recording.session_generation".into(),
            state.session_generation.to_string(),
        ));
        metadata.push(("recording.request_id".into(), state.request_id.to_string()));
    }
    let mut attachments = Vec::new();
    if let Some(state) = state {
        let packet = capture_protocol_core::configuration::encode_configuration_state(state)
            .map_err(RecordingConfigurationError::Protocol)?;
        if capture_protocol_core::validate_packet_size(&packet).is_err() {
            return Err(RecordingConfigurationError::PacketTooLarge);
        }
        attachments.push((
            "configuration-state.pcapmsg".to_owned(),
            "application/x-flatbuffers".to_owned(),
            packet,
        ));
    }
    if let Some(packet) = capabilities_packet {
        if capture_protocol_core::validate_packet_size(packet).is_err() {
            return Err(RecordingConfigurationError::PacketTooLarge);
        }
        attachments.push((
            "device-capabilities.pcapmsg".to_owned(),
            "application/x-flatbuffers".to_owned(),
            packet.to_vec(),
        ));
    }
    Ok(NativeRecordingConfiguration {
        attachments,
        metadata,
    })
}

pub fn recording_requires_reopen(state: Option<&ConfigurationState>, pending_sensor: bool) -> bool {
    pending_sensor
        || state.is_some_and(|state| {
            state.apply_status == wire::ApplyStatus::DriverCallReturned
                || state.applied.as_ref() != Some(&state.requested)
        })
}

#[cfg(test)]
mod tests {
    use super::{
        RawSlotState, RecordEpoch, RecordingLifecycle, RecordingRuntimeCore, RecordingStartFailure,
        RecordingStartFailureKind, RecordingStats, recording_lifecycle_transition_legal,
        validate_recording_destination,
    };
    use crate::recording::channel::{ChannelHealthState, ChannelId, ChannelRegistry};
    use crate::recording::ledger::LosslessLedger;
    use crate::recording::mcap::{DerivedMcapPhase, DerivedOutputFailure};
    use crate::recording::raw::{RawTrialPhase, RawTrialState};

    #[test]
    fn runtime_fences_epochs_and_rejects_stale_after_detach() {
        let mut runtime = RecordingRuntimeCore::new();
        runtime.activate_request();
        let epoch = runtime.raw_mut().begin();
        assert!(runtime.accepts_membership(Some(epoch)));
        assert!(!runtime.accepts_membership(Some(RecordEpoch::from_sequence(99))));
        assert!(runtime.raw().is_active());
        assert_eq!(runtime.raw_mut().detach(), Some(epoch));
        assert_eq!(runtime.raw().state(), RawSlotState::Stopping { epoch });
        assert!(runtime.raw_mut().begin_finalization());
        runtime.raw_mut().complete_finalization();
        assert_eq!(runtime.raw().state(), RawSlotState::Idle);
    }

    #[test]
    fn lifecycle_projection_keeps_failed_derived_independent_from_complete_raw() {
        let mut stats = RecordingStats {
            raw: RawTrialState::Complete {
                path: "trial.evt3".into(),
                bytes_written: 100,
                blocks_admitted: 4,
                blocks_written: 4,
            },
            ..RecordingStats::default()
        };
        assert_eq!(
            stats.phase(),
            capture_protocol_core::wire::RecordingPhase::Completed
        );
        stats.derived.phase = DerivedMcapPhase::LiveUnavailable;
        stats.derived.failure = Some(DerivedOutputFailure::finish("mcap failed"));
        assert_eq!(stats.raw.phase(), RawTrialPhase::Complete);
        assert_eq!(
            stats.raw.outcome(),
            capture_protocol_core::wire::RecordingOutcome::Completed
        );
        assert_eq!(
            stats.phase(),
            capture_protocol_core::wire::RecordingPhase::Flushing
        );
        stats
            .derived
            .derivation_failed(DerivedOutputFailure::recovery("unavailable"));
        assert_eq!(stats.lifecycle(), RecordingLifecycle::Completed);
        assert!(recording_lifecycle_transition_legal(
            RecordingLifecycle::Idle,
            RecordingLifecycle::Starting
        ));
        assert!(!recording_lifecycle_transition_legal(
            RecordingLifecycle::Idle,
            RecordingLifecycle::Completed
        ));
        let mut rejected = RecordingStats::default();
        rejected.record_start_rejection(RecordingStartFailure::new(
            RecordingStartFailureKind::Destination,
            "exists",
        ));
        assert!(rejected.failure.is_some());
        assert!(validate_recording_destination("trial.evt3").is_err());
        assert!(validate_recording_destination("trial.mcap").is_ok());
    }

    #[test]
    fn channel_failures_are_independent_and_ledger_verifies_lossless_counts() {
        let mut channels = ChannelRegistry::new();
        channels.latch_failure(
            ChannelId::DerivedMcap,
            crate::FailureCategory::RecordingOverflow,
            "mcap queue overflow",
        );
        assert!(channels.is_failed(ChannelId::DerivedMcap));
        assert!(!channels.is_failed(ChannelId::RawEvidence));
        assert!(channels.failure(ChannelId::Preview).is_none());
        channels.mark_unavailable(ChannelId::Rerun);
        assert_eq!(
            channels.health(ChannelId::Rerun).state,
            ChannelHealthState::Unavailable
        );

        let epoch = RecordEpoch::from_sequence(1);
        let mut ledger = LosslessLedger::new();
        ledger.begin_trial(epoch);
        ledger.record_batch(Some(epoch), 10, 2);
        ledger.record_piezo(Some(epoch), 3);
        ledger.record_raw_block(epoch, 32);
        ledger.record_mcap(epoch, 10, 2, 3);
        ledger.record_spool(epoch, 3);
        ledger.mark_raw_complete(epoch);
        ledger.mark_mcap_complete(epoch);
        let summary = ledger.verify_trial(epoch).unwrap();
        assert_eq!(summary.events_admitted, 10);
        assert_eq!(summary.triggers_admitted, 2);
        assert_eq!(summary.mcap_piezo_written, 3);
        assert_eq!(summary.piezo_spool_samples, 3);
        assert_eq!(summary.raw_blocks_admitted, 1);
    }
}
