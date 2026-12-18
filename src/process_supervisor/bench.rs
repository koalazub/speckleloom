use super::*;
use crate::hardware_requirements::BenchRequirements;
#[cfg(test)]
use std::sync::atomic::AtomicBool;

pub fn validate_bench_preset_for_targets(
    targets: native_instruments::BenchInstrumentTargets,
    preset: &native_instruments::BenchPreset,
) -> Result<(), String> {
    if targets.includes_wavegen() {
        preset.wavegen.validate()?;
    }
    if targets.includes_scope() {
        preset.scope.validate()?;
    }
    Ok(())
}

pub fn bench_preset_matches_for_targets(
    targets: native_instruments::BenchInstrumentTargets,
    left: &native_instruments::BenchPreset,
    right: &native_instruments::BenchPreset,
) -> bool {
    let wavegen_match = !targets.includes_wavegen()
        || native_instruments::BenchPreset {
            wavegen: left.wavegen,
            scope: native_instruments::ScopePreset::default(),
        }
        .approx_eq(&native_instruments::BenchPreset {
            wavegen: right.wavegen,
            scope: native_instruments::ScopePreset::default(),
        });
    let scope_match = !targets.includes_scope()
        || native_instruments::BenchPreset {
            wavegen: native_instruments::WavegenPreset::default(),
            scope: left.scope,
        }
        .approx_eq(&native_instruments::BenchPreset {
            wavegen: native_instruments::WavegenPreset::default(),
            scope: right.scope,
        });
    wavegen_match && scope_match
}

pub fn bench_preset_summary(
    targets: native_instruments::BenchInstrumentTargets,
    preset: &native_instruments::BenchPreset,
) -> String {
    match targets {
        native_instruments::BenchInstrumentTargets::None => "No bench instruments".to_owned(),
        native_instruments::BenchInstrumentTargets::WavegenOnly => preset.wavegen.summary(),
        native_instruments::BenchInstrumentTargets::ScopeOnly => preset.scope.summary(),
        native_instruments::BenchInstrumentTargets::Both => {
            format!("{} · {}", preset.wavegen.summary(), preset.scope.summary())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchDesired {
    Off,
    On,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BenchSetupDesired {
    Off {
        preset: native_instruments::BenchPreset,
    },
    Stage {
        targets: native_instruments::BenchInstrumentTargets,
        preset: native_instruments::BenchPreset,
    },
    Arm {
        request_id: u64,
        targets: native_instruments::BenchInstrumentTargets,
        preset: native_instruments::BenchPreset,
    },
}

impl Default for BenchSetupDesired {
    fn default() -> Self {
        Self::Off {
            preset: native_instruments::BenchPreset::default(),
        }
    }
}

impl BenchSetupDesired {
    pub(super) fn targets(self) -> native_instruments::BenchInstrumentTargets {
        match self {
            Self::Off { .. } => native_instruments::BenchInstrumentTargets::None,
            Self::Stage { targets, .. } | Self::Arm { targets, .. } => targets,
        }
    }

    pub(super) fn preset(self) -> native_instruments::BenchPreset {
        match self {
            Self::Off { preset } | Self::Stage { preset, .. } | Self::Arm { preset, .. } => preset,
        }
    }

    pub(super) fn is_enabled(self) -> bool {
        !self.targets().is_empty()
    }

    pub(super) fn validate(self) -> Result<(), String> {
        match self {
            Self::Off { .. } => Ok(()),
            Self::Stage { targets, preset } => {
                if targets.is_empty() {
                    return Err("bench stage setup requires at least one target".to_owned());
                }
                validate_bench_preset_for_targets(targets, &preset)
            }
            Self::Arm {
                request_id,
                targets,
                preset,
            } => {
                if request_id == 0 {
                    return Err("bench arm request id must be nonzero".to_owned());
                }
                if targets.is_empty() {
                    return Err("bench arm setup requires at least one target".to_owned());
                }
                validate_bench_preset_for_targets(targets, &preset)
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BenchArmSubmission {
    #[default]
    Idle,
    Pending {
        request_id: u64,
    },
    Submitted {
        request_id: u64,
        generation: u64,
    },
    Failed {
        request_id: u64,
        message: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BenchStageSubmission {
    #[default]
    Idle,
    Submitted {
        generation: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayReconcileState {
    Idle,
    Armed,
    Attempted {
        wavegen: native_instruments::InstrumentDisplayState,
        scope: native_instruments::InstrumentDisplayState,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayConfirmationRequirement {
    None,
    DarkAtLeast { generation: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BenchUpdateWatermark {
    observed_display_generation: u64,
    display_confirmation: DisplayConfirmationRequirement,
}

impl BenchUpdateWatermark {
    pub(super) fn new() -> Self {
        Self {
            observed_display_generation: 0,
            display_confirmation: DisplayConfirmationRequirement::None,
        }
    }

    pub(super) fn note_displays_off(&mut self, generation: u64) {
        self.display_confirmation = match self.display_confirmation {
            DisplayConfirmationRequirement::None => {
                DisplayConfirmationRequirement::DarkAtLeast { generation }
            }
            DisplayConfirmationRequirement::DarkAtLeast {
                generation: current,
            } => DisplayConfirmationRequirement::DarkAtLeast {
                generation: current.max(generation),
            },
        };
    }

    pub(super) fn note_displays_on(&mut self) {
        self.display_confirmation = DisplayConfirmationRequirement::None;
    }

    pub(super) fn required_display_generation(&self) -> u64 {
        match self.display_confirmation {
            DisplayConfirmationRequirement::None => 0,
            DisplayConfirmationRequirement::DarkAtLeast { generation } => generation,
        }
    }

    pub(super) fn observe_update(&mut self, display_generation: u64) {
        self.observed_display_generation = self.observed_display_generation.max(display_generation);
    }

    pub(super) fn is_displays_off_settled(&self) -> bool {
        match self.display_confirmation {
            DisplayConfirmationRequirement::None => true,
            DisplayConfirmationRequirement::DarkAtLeast { generation } => {
                self.observed_display_generation >= generation
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchRecordingPhase {
    Standby,
    DarkenedForRecording,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistedCapture {
    NotYetSynced,
    Empty,
    Present(native_instruments::CapturedDisplaySettings),
}

impl PersistedCapture {
    pub(super) fn from_captures(captured: native_instruments::CapturedDisplaySettings) -> Self {
        if captured.any() {
            PersistedCapture::Present(captured)
        } else {
            PersistedCapture::Empty
        }
    }

    pub(super) fn captures(self) -> native_instruments::CapturedDisplaySettings {
        match self {
            PersistedCapture::Present(captured) => captured,
            PersistedCapture::NotYetSynced | PersistedCapture::Empty => {
                native_instruments::CapturedDisplaySettings::default()
            }
        }
    }

    pub(super) fn is_present(self) -> bool {
        matches!(self, PersistedCapture::Present(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BenchEffect {
    SpawnStart,
    SetDisplaysOff,
    SetDisplaysOn,
    QueryState,
    SeedCaptures(native_instruments::CapturedDisplaySettings),
    ReconcileDisplaysOff,
    ReconcileDisplaysOn,
    PersistCaptures(native_instruments::CapturedDisplaySettings),
    StageSetup {
        targets: native_instruments::BenchInstrumentTargets,
        preset: native_instruments::BenchPreset,
    },
    ArmForRecording {
        request_id: u64,
        targets: native_instruments::BenchInstrumentTargets,
        preset: native_instruments::BenchPreset,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BenchTransitionEffects {
    steps: Vec<BenchEffect>,
}

impl BenchTransitionEffects {
    pub(super) fn none() -> Self {
        BenchTransitionEffects::default()
    }

    pub(super) fn one(effect: BenchEffect) -> Self {
        BenchTransitionEffects {
            steps: vec![effect],
        }
    }

    pub(super) fn many(steps: Vec<BenchEffect>) -> Self {
        BenchTransitionEffects { steps }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchTransitionError {
    state: &'static str,
    event: &'static str,
}

impl Display for BenchTransitionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "invalid bench lifecycle transition: {} while {}",
            self.event, self.state
        )
    }
}

impl std::error::Error for BenchTransitionError {}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BenchStartFailure {
    DiscoveryPanicked(String),
    WorkerSpawnFailed(String),
    UpdaterSpawnFailed(String),
    InstallRejected(String),
}

impl BenchStartFailure {
    fn message(&self) -> String {
        match self {
            Self::DiscoveryPanicked(detail) => format!(
                "Bench instrument discovery panicked: {detail}. Reconnect the USB hub and instruments, then choose Recheck USB."
            ),
            Self::WorkerSpawnFailed(error) => format!(
                "The bench instrument worker could not start: {error}. Restart Prophesee Capture, then choose Recheck USB."
            ),
            Self::UpdaterSpawnFailed(error) => format!(
                "The bench status updater could not start: {error}. Restart Prophesee Capture, then choose Recheck USB."
            ),
            Self::InstallRejected(error) => format!(
                "The bench instrument state could not be installed: {error}. Restart Prophesee Capture, then choose Recheck USB."
            ),
        }
    }
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    let message = if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else {
        "unknown panic payload".into()
    };
    message.chars().take(256).collect()
}

pub enum BenchEvent {
    SetDesired(BenchDesired),
    SetSetup(BenchSetupDesired),
    ArmSubmitted { request_id: u64, generation: u64 },
    ArmFailed { request_id: u64, message: String },
    StageSubmitted { generation: u64 },
    RecheckState,
    UpdateObserved,
    StartSpawned,
    StartInstalled(native_instruments::BenchInstruments),
    StartFailed(String),
    RecordingStarted,
    RecordingFinished,
    RecordingFinishedUndarkened,
    CapturesChanged(native_instruments::CapturedDisplaySettings),
    PersistedWriteCompleted(native_instruments::CapturedDisplaySettings),
    PersistWriteFailed(String),
    CommandFailed(String),
    CommandCompleted,
}

impl BenchEvent {
    pub(super) fn name(&self) -> &'static str {
        match self {
            BenchEvent::SetDesired(BenchDesired::Off) => "set-desired-off",
            BenchEvent::SetDesired(BenchDesired::On) => "set-desired-on",
            BenchEvent::SetSetup(BenchSetupDesired::Off { .. }) => "set-setup-off",
            BenchEvent::SetSetup(BenchSetupDesired::Stage { .. }) => "set-setup-stage",
            BenchEvent::SetSetup(BenchSetupDesired::Arm { .. }) => "set-setup-arm",
            BenchEvent::ArmSubmitted { .. } => "arm-submitted",
            BenchEvent::ArmFailed { .. } => "arm-failed",
            BenchEvent::StageSubmitted { .. } => "stage-submitted",
            BenchEvent::RecheckState => "recheck-state",
            BenchEvent::UpdateObserved => "update-observed",
            BenchEvent::StartSpawned => "start-spawned",
            BenchEvent::StartInstalled(_) => "start-installed",
            BenchEvent::StartFailed(_) => "start-failed",
            BenchEvent::RecordingStarted => "recording-started",
            BenchEvent::RecordingFinished => "recording-finished",
            BenchEvent::RecordingFinishedUndarkened => "recording-finished-undarkened",
            BenchEvent::CapturesChanged(_) => "captures-changed",
            BenchEvent::PersistedWriteCompleted(_) => "persisted-write-completed",
            BenchEvent::PersistWriteFailed(_) => "persist-write-failed",
            BenchEvent::CommandFailed(_) => "command-failed",
            BenchEvent::CommandCompleted => "command-completed",
        }
    }
}

pub enum BenchLifecycle {
    Stopped {
        persisted: PersistedCapture,
        setup_preset: native_instruments::BenchPreset,
    },
    Starting {
        desired: BenchDesired,
        setup: BenchSetupDesired,
        arm_submission: BenchArmSubmission,
        persisted: PersistedCapture,
    },
    Active {
        handle: native_instruments::BenchInstruments,
        desired: BenchDesired,
        setup: BenchSetupDesired,
        arm_submission: BenchArmSubmission,
        stage_submission: BenchStageSubmission,
        display_reconcile: DisplayReconcileState,
        recording: BenchRecordingPhase,
        persisted: PersistedCapture,
        last_failure: Option<String>,
        watermark: BenchUpdateWatermark,
    },
    Failed {
        message: String,
        desired: BenchDesired,
        setup: BenchSetupDesired,
        arm_submission: BenchArmSubmission,
        persisted: PersistedCapture,
    },
}

impl BenchLifecycle {
    pub(super) fn stopped(persisted: PersistedCapture) -> Self {
        BenchLifecycle::Stopped {
            persisted,
            setup_preset: native_instruments::BenchPreset::default(),
        }
    }

    pub(super) fn desired(&self) -> BenchDesired {
        match self {
            BenchLifecycle::Stopped { .. } => BenchDesired::Off,
            BenchLifecycle::Starting { desired, .. }
            | BenchLifecycle::Active { desired, .. }
            | BenchLifecycle::Failed { desired, .. } => *desired,
        }
    }

    pub(super) fn setup(&self) -> BenchSetupDesired {
        match self {
            BenchLifecycle::Stopped { setup_preset, .. } => BenchSetupDesired::Off {
                preset: *setup_preset,
            },
            BenchLifecycle::Starting { setup, .. }
            | BenchLifecycle::Active { setup, .. }
            | BenchLifecycle::Failed { setup, .. } => *setup,
        }
    }

    pub(super) fn persisted(&self) -> PersistedCapture {
        match self {
            BenchLifecycle::Stopped { persisted, .. }
            | BenchLifecycle::Starting { persisted, .. }
            | BenchLifecycle::Active { persisted, .. }
            | BenchLifecycle::Failed { persisted, .. } => *persisted,
        }
    }

    pub(super) fn state_name(&self) -> &'static str {
        match self {
            BenchLifecycle::Stopped { .. } => "stopped",
            BenchLifecycle::Starting { .. } => "starting",
            BenchLifecycle::Active { .. } => "active",
            BenchLifecycle::Failed { .. } => "failed",
        }
    }

    pub(super) fn transition(
        &mut self,
        event: BenchEvent,
    ) -> Result<BenchTransitionEffects, BenchTransitionError> {
        let state_name = self.state_name();
        let event_name = event.name();
        let invalid = || BenchTransitionError {
            state: state_name,
            event: event_name,
        };
        match event {
            BenchEvent::SetDesired(desired) => match self {
                BenchLifecycle::Stopped {
                    persisted,
                    setup_preset,
                } => {
                    let persisted = *persisted;
                    let setup_preset = *setup_preset;
                    match desired {
                        BenchDesired::On => {
                            *self = BenchLifecycle::Starting {
                                desired: BenchDesired::On,
                                setup: BenchSetupDesired::Off {
                                    preset: setup_preset,
                                },
                                arm_submission: BenchArmSubmission::Idle,
                                persisted,
                            };
                            Ok(BenchTransitionEffects::one(BenchEffect::SpawnStart))
                        }
                        BenchDesired::Off => {
                            if persisted.is_present() {
                                *self = BenchLifecycle::Starting {
                                    desired: BenchDesired::Off,
                                    setup: BenchSetupDesired::Off {
                                        preset: setup_preset,
                                    },
                                    arm_submission: BenchArmSubmission::Idle,
                                    persisted,
                                };
                                Ok(BenchTransitionEffects::one(BenchEffect::SpawnStart))
                            } else {
                                Ok(BenchTransitionEffects::none())
                            }
                        }
                    }
                }
                BenchLifecycle::Starting {
                    desired: current, ..
                } => {
                    *current = desired;
                    Ok(BenchTransitionEffects::none())
                }
                BenchLifecycle::Active {
                    desired: current,
                    display_reconcile,
                    ..
                } => {
                    let previous = *current;
                    *current = desired;
                    *display_reconcile = match (previous, desired) {
                        (BenchDesired::Off, BenchDesired::On)
                        | (BenchDesired::On, BenchDesired::On) => DisplayReconcileState::Armed,
                        (BenchDesired::On, BenchDesired::Off)
                        | (BenchDesired::Off, BenchDesired::Off) => DisplayReconcileState::Idle,
                    };
                    Ok(BenchTransitionEffects::one(match (previous, desired) {
                        (BenchDesired::Off, BenchDesired::On) => BenchEffect::SetDisplaysOff,
                        (BenchDesired::On, BenchDesired::On) => BenchEffect::ReconcileDisplaysOff,
                        (BenchDesired::On, BenchDesired::Off) => BenchEffect::SetDisplaysOn,
                        (BenchDesired::Off, BenchDesired::Off) => BenchEffect::ReconcileDisplaysOn,
                    }))
                }
                BenchLifecycle::Failed {
                    desired: current,
                    setup,
                    persisted,
                    ..
                } => {
                    let setup = *setup;
                    let persisted = *persisted;
                    match desired {
                        BenchDesired::On => {
                            let arm_submission = match setup {
                                BenchSetupDesired::Arm { request_id, .. } => {
                                    BenchArmSubmission::Pending { request_id }
                                }
                                BenchSetupDesired::Off { .. } | BenchSetupDesired::Stage { .. } => {
                                    BenchArmSubmission::Idle
                                }
                            };
                            *self = BenchLifecycle::Starting {
                                desired: BenchDesired::On,
                                setup,
                                arm_submission,
                                persisted,
                            };
                            Ok(BenchTransitionEffects::one(BenchEffect::SpawnStart))
                        }
                        BenchDesired::Off => {
                            if !setup.is_enabled() {
                                *self = BenchLifecycle::Stopped {
                                    persisted,
                                    setup_preset: setup.preset(),
                                };
                            } else {
                                *current = BenchDesired::Off;
                            }
                            Ok(BenchTransitionEffects::none())
                        }
                    }
                }
            },
            BenchEvent::SetSetup(new_setup) => {
                if new_setup.validate().is_err() {
                    return Err(invalid());
                }
                match self {
                    BenchLifecycle::Stopped {
                        persisted,
                        setup_preset,
                    } => {
                        let persisted = *persisted;
                        match new_setup {
                            BenchSetupDesired::Off { preset } => {
                                *setup_preset = preset;
                                Ok(BenchTransitionEffects::none())
                            }
                            BenchSetupDesired::Stage { targets, preset } => {
                                *self = BenchLifecycle::Starting {
                                    desired: BenchDesired::Off,
                                    setup: BenchSetupDesired::Stage { targets, preset },
                                    arm_submission: BenchArmSubmission::Idle,
                                    persisted,
                                };
                                Ok(BenchTransitionEffects::one(BenchEffect::SpawnStart))
                            }
                            BenchSetupDesired::Arm {
                                request_id,
                                targets,
                                preset,
                            } => {
                                *self = BenchLifecycle::Starting {
                                    desired: BenchDesired::Off,
                                    setup: BenchSetupDesired::Arm {
                                        request_id,
                                        targets,
                                        preset,
                                    },
                                    arm_submission: BenchArmSubmission::Pending { request_id },
                                    persisted,
                                };
                                Ok(BenchTransitionEffects::one(BenchEffect::SpawnStart))
                            }
                        }
                    }
                    BenchLifecycle::Starting {
                        setup,
                        arm_submission,
                        ..
                    } => {
                        *setup = new_setup;
                        *arm_submission = match new_setup {
                            BenchSetupDesired::Arm { request_id, .. } => {
                                BenchArmSubmission::Pending { request_id }
                            }
                            BenchSetupDesired::Off { .. } | BenchSetupDesired::Stage { .. } => {
                                BenchArmSubmission::Idle
                            }
                        };
                        Ok(BenchTransitionEffects::none())
                    }
                    BenchLifecycle::Active {
                        desired,
                        setup,
                        arm_submission,
                        stage_submission,
                        display_reconcile,
                        recording,
                        last_failure,
                        ..
                    } => {
                        let desired = *desired;
                        if *recording == BenchRecordingPhase::DarkenedForRecording {
                            match new_setup {
                                BenchSetupDesired::Off { preset } => {
                                    *setup = BenchSetupDesired::Off { preset };
                                    *arm_submission = BenchArmSubmission::Idle;
                                    *stage_submission = BenchStageSubmission::Idle;
                                    *display_reconcile = DisplayReconcileState::Idle;
                                    Ok(BenchTransitionEffects::none())
                                }
                                BenchSetupDesired::Stage { .. } | BenchSetupDesired::Arm { .. } => {
                                    Err(invalid())
                                }
                            }
                        } else {
                            match new_setup {
                                BenchSetupDesired::Off { preset } => {
                                    *setup = BenchSetupDesired::Off { preset };
                                    *arm_submission = BenchArmSubmission::Idle;
                                    *stage_submission = BenchStageSubmission::Idle;
                                    *display_reconcile = DisplayReconcileState::Idle;
                                    Ok(BenchTransitionEffects::none())
                                }
                                BenchSetupDesired::Stage { targets, preset } => {
                                    *setup = BenchSetupDesired::Stage { targets, preset };
                                    *arm_submission = BenchArmSubmission::Idle;
                                    *stage_submission = BenchStageSubmission::Idle;
                                    *display_reconcile = if desired == BenchDesired::On {
                                        DisplayReconcileState::Armed
                                    } else {
                                        DisplayReconcileState::Idle
                                    };
                                    *last_failure = None;
                                    Ok(BenchTransitionEffects::one(BenchEffect::StageSetup {
                                        targets,
                                        preset,
                                    }))
                                }
                                BenchSetupDesired::Arm {
                                    request_id,
                                    targets,
                                    preset,
                                } => {
                                    *setup = BenchSetupDesired::Arm {
                                        request_id,
                                        targets,
                                        preset,
                                    };
                                    *arm_submission = BenchArmSubmission::Pending { request_id };
                                    *stage_submission = BenchStageSubmission::Idle;
                                    *display_reconcile = if desired == BenchDesired::On {
                                        DisplayReconcileState::Armed
                                    } else {
                                        DisplayReconcileState::Idle
                                    };
                                    *last_failure = None;
                                    Ok(BenchTransitionEffects::one(BenchEffect::ArmForRecording {
                                        request_id,
                                        targets,
                                        preset,
                                    }))
                                }
                            }
                        }
                    }
                    BenchLifecycle::Failed {
                        desired,
                        setup,
                        arm_submission,
                        persisted,
                        ..
                    } => {
                        let desired = *desired;
                        let persisted = *persisted;
                        match new_setup {
                            BenchSetupDesired::Off { preset } => {
                                if desired == BenchDesired::Off {
                                    *self = BenchLifecycle::Stopped {
                                        persisted,
                                        setup_preset: preset,
                                    };
                                } else {
                                    *setup = BenchSetupDesired::Off { preset };
                                    *arm_submission = BenchArmSubmission::Idle;
                                }
                                Ok(BenchTransitionEffects::none())
                            }
                            BenchSetupDesired::Stage { targets, preset } => {
                                *self = BenchLifecycle::Starting {
                                    desired,
                                    setup: BenchSetupDesired::Stage { targets, preset },
                                    arm_submission: BenchArmSubmission::Idle,
                                    persisted,
                                };
                                Ok(BenchTransitionEffects::one(BenchEffect::SpawnStart))
                            }
                            BenchSetupDesired::Arm {
                                request_id,
                                targets,
                                preset,
                            } => {
                                *self = BenchLifecycle::Starting {
                                    desired,
                                    setup: BenchSetupDesired::Arm {
                                        request_id,
                                        targets,
                                        preset,
                                    },
                                    arm_submission: BenchArmSubmission::Pending { request_id },
                                    persisted,
                                };
                                Ok(BenchTransitionEffects::one(BenchEffect::SpawnStart))
                            }
                        }
                    }
                }
            }
            BenchEvent::ArmSubmitted {
                request_id,
                generation,
            } => {
                if request_id == 0 || generation == 0 {
                    return Err(invalid());
                }
                match self {
                    BenchLifecycle::Active {
                        arm_submission,
                        last_failure,
                        ..
                    } => {
                        if matches!(
                            arm_submission,
                            BenchArmSubmission::Pending {
                                request_id: pending
                            } if *pending == request_id
                        ) {
                            *arm_submission = BenchArmSubmission::Submitted {
                                request_id,
                                generation,
                            };
                            *last_failure = None;
                            Ok(BenchTransitionEffects::none())
                        } else {
                            Err(invalid())
                        }
                    }
                    _ => Err(invalid()),
                }
            }
            BenchEvent::ArmFailed {
                request_id,
                message,
            } => {
                if request_id == 0 {
                    return Err(invalid());
                }
                match self {
                    BenchLifecycle::Active {
                        arm_submission,
                        last_failure,
                        ..
                    } => {
                        if matches!(
                            arm_submission,
                            BenchArmSubmission::Pending {
                                request_id: pending
                            } if *pending == request_id
                        ) {
                            *arm_submission = BenchArmSubmission::Failed {
                                request_id,
                                message: message.clone(),
                            };
                            *last_failure = Some(message);
                            Ok(BenchTransitionEffects::none())
                        } else {
                            Err(invalid())
                        }
                    }
                    _ => Err(invalid()),
                }
            }
            BenchEvent::StageSubmitted { generation } => {
                if generation == 0 {
                    return Err(invalid());
                }
                match self {
                    BenchLifecycle::Active {
                        stage_submission, ..
                    } => {
                        *stage_submission = BenchStageSubmission::Submitted { generation };
                        Ok(BenchTransitionEffects::none())
                    }
                    _ => Err(invalid()),
                }
            }
            BenchEvent::RecheckState => match self {
                BenchLifecycle::Active {
                    desired,
                    display_reconcile,
                    ..
                } => {
                    *display_reconcile = if *desired == BenchDesired::On {
                        DisplayReconcileState::Armed
                    } else {
                        DisplayReconcileState::Idle
                    };
                    Ok(BenchTransitionEffects::one(BenchEffect::QueryState))
                }
                _ => Err(invalid()),
            },
            BenchEvent::UpdateObserved => {
                if let BenchLifecycle::Active {
                    handle,
                    desired,
                    stage_submission,
                    display_reconcile,
                    watermark,
                    ..
                } = self
                {
                    let state = handle.state();
                    watermark.observe_update(state.display_generation);
                    if let BenchStageSubmission::Submitted { generation } = *stage_submission
                        && state.setup_generation >= generation
                    {
                        *stage_submission = BenchStageSubmission::Idle;
                    }
                    let confirmed = state.display_generation
                        >= watermark.required_display_generation()
                        && state.wavegen_display
                            == native_instruments::InstrumentDisplayState::DarkConfirmed
                        && state.scope_display
                            == native_instruments::InstrumentDisplayState::BlankedConfirmed;
                    if confirmed {
                        *display_reconcile = DisplayReconcileState::Idle;
                    } else if *desired == BenchDesired::On
                        && (BenchSharedArcs::display_needs_off(&state.wavegen_display)
                            || BenchSharedArcs::display_needs_off(&state.scope_display))
                    {
                        let should_reconcile = match &*display_reconcile {
                            DisplayReconcileState::Armed => true,
                            DisplayReconcileState::Attempted { wavegen, scope } => {
                                *wavegen != state.wavegen_display || *scope != state.scope_display
                            }
                            DisplayReconcileState::Idle => false,
                        };
                        if should_reconcile {
                            *display_reconcile = DisplayReconcileState::Attempted {
                                wavegen: state.wavegen_display.clone(),
                                scope: state.scope_display.clone(),
                            };
                            return Ok(BenchTransitionEffects::one(
                                BenchEffect::ReconcileDisplaysOff,
                            ));
                        }
                    }
                }
                Ok(BenchTransitionEffects::none())
            }
            BenchEvent::StartSpawned => match self {
                BenchLifecycle::Starting { .. } => Ok(BenchTransitionEffects::none()),
                _ => Err(invalid()),
            },
            BenchEvent::StartInstalled(handle) => match self {
                BenchLifecycle::Starting {
                    desired,
                    setup,
                    persisted,
                    ..
                } => {
                    let desired = *desired;
                    let setup = *setup;
                    let persisted = *persisted;
                    let arm_submission = match setup {
                        BenchSetupDesired::Arm { request_id, .. } => {
                            BenchArmSubmission::Pending { request_id }
                        }
                        BenchSetupDesired::Off { .. } | BenchSetupDesired::Stage { .. } => {
                            BenchArmSubmission::Idle
                        }
                    };
                    let mut steps = Vec::new();
                    if let PersistedCapture::Present(captured) = persisted {
                        steps.push(BenchEffect::SeedCaptures(captured));
                    }
                    if desired == BenchDesired::On {
                        steps.push(BenchEffect::SetDisplaysOff);
                    }
                    match setup {
                        BenchSetupDesired::Off { .. } => {}
                        BenchSetupDesired::Stage { targets, preset } => {
                            steps.push(BenchEffect::StageSetup { targets, preset });
                        }
                        BenchSetupDesired::Arm {
                            request_id,
                            targets,
                            preset,
                        } => {
                            steps.push(BenchEffect::ArmForRecording {
                                request_id,
                                targets,
                                preset,
                            });
                        }
                    }
                    if desired == BenchDesired::Off && persisted.is_present() {
                        steps.push(BenchEffect::SetDisplaysOn);
                    }
                    *self = BenchLifecycle::Active {
                        handle,
                        desired,
                        setup,
                        arm_submission,
                        stage_submission: BenchStageSubmission::Idle,
                        display_reconcile: if desired == BenchDesired::On {
                            DisplayReconcileState::Armed
                        } else {
                            DisplayReconcileState::Idle
                        },
                        recording: BenchRecordingPhase::Standby,
                        persisted,
                        last_failure: None,
                        watermark: BenchUpdateWatermark::new(),
                    };
                    Ok(BenchTransitionEffects::many(steps))
                }
                _ => Err(invalid()),
            },
            BenchEvent::StartFailed(message) => match self {
                BenchLifecycle::Starting {
                    desired,
                    setup,
                    persisted,
                    ..
                } => {
                    let desired = *desired;
                    let setup = *setup;
                    let persisted = *persisted;
                    let arm_submission = match setup {
                        BenchSetupDesired::Arm { request_id, .. } => BenchArmSubmission::Failed {
                            request_id,
                            message: message.clone(),
                        },
                        BenchSetupDesired::Off { .. } | BenchSetupDesired::Stage { .. } => {
                            BenchArmSubmission::Idle
                        }
                    };
                    *self = BenchLifecycle::Failed {
                        message,
                        desired,
                        setup,
                        arm_submission,
                        persisted,
                    };
                    Ok(BenchTransitionEffects::none())
                }
                BenchLifecycle::Failed {
                    message: current,
                    setup,
                    arm_submission,
                    ..
                } => {
                    if let BenchSetupDesired::Arm { request_id, .. } = *setup {
                        *arm_submission = BenchArmSubmission::Failed {
                            request_id,
                            message: message.clone(),
                        };
                    }
                    *current = message;
                    Ok(BenchTransitionEffects::none())
                }
                _ => Err(invalid()),
            },
            BenchEvent::RecordingStarted => match self {
                BenchLifecycle::Active {
                    desired, recording, ..
                } if *desired == BenchDesired::On && *recording == BenchRecordingPhase::Standby => {
                    *recording = BenchRecordingPhase::DarkenedForRecording;
                    Ok(BenchTransitionEffects::none())
                }
                _ => Err(invalid()),
            },
            BenchEvent::RecordingFinished => match self {
                BenchLifecycle::Active {
                    recording,
                    display_reconcile,
                    ..
                } if *recording == BenchRecordingPhase::DarkenedForRecording => {
                    *recording = BenchRecordingPhase::Standby;
                    *display_reconcile = DisplayReconcileState::Idle;
                    Ok(BenchTransitionEffects::one(BenchEffect::SetDisplaysOn))
                }
                _ => Err(invalid()),
            },
            BenchEvent::RecordingFinishedUndarkened => match self {
                BenchLifecycle::Active {
                    desired,
                    recording,
                    display_reconcile,
                    ..
                } if *desired == BenchDesired::On && *recording == BenchRecordingPhase::Standby => {
                    *display_reconcile = DisplayReconcileState::Idle;
                    Ok(BenchTransitionEffects::one(BenchEffect::SetDisplaysOn))
                }
                _ => Err(invalid()),
            },
            BenchEvent::CapturesChanged(captured) => {
                let persisted = self.persisted();
                match persisted {
                    PersistedCapture::Present(previous) if previous == captured => {
                        Ok(BenchTransitionEffects::none())
                    }
                    PersistedCapture::Empty if !captured.any() => {
                        Ok(BenchTransitionEffects::none())
                    }
                    _ => Ok(BenchTransitionEffects::one(BenchEffect::PersistCaptures(
                        captured,
                    ))),
                }
            }
            BenchEvent::PersistedWriteCompleted(captured) => {
                let next = PersistedCapture::from_captures(captured);
                match self {
                    BenchLifecycle::Stopped { persisted, .. }
                    | BenchLifecycle::Starting { persisted, .. }
                    | BenchLifecycle::Active { persisted, .. }
                    | BenchLifecycle::Failed { persisted, .. } => {
                        *persisted = next;
                    }
                }
                Ok(BenchTransitionEffects::none())
            }
            BenchEvent::PersistWriteFailed(message) | BenchEvent::CommandFailed(message) => {
                match self {
                    BenchLifecycle::Active {
                        last_failure,
                        stage_submission,
                        ..
                    } => {
                        *last_failure = Some(message);
                        if matches!(*stage_submission, BenchStageSubmission::Submitted { .. }) {
                            *stage_submission = BenchStageSubmission::Idle;
                        }
                        Ok(BenchTransitionEffects::none())
                    }
                    BenchLifecycle::Starting {
                        desired,
                        setup,
                        persisted,
                        ..
                    } => {
                        let desired = *desired;
                        let setup = *setup;
                        let persisted = *persisted;
                        let arm_submission = match setup {
                            BenchSetupDesired::Arm { request_id, .. } => {
                                BenchArmSubmission::Failed {
                                    request_id,
                                    message: message.clone(),
                                }
                            }
                            BenchSetupDesired::Off { .. } | BenchSetupDesired::Stage { .. } => {
                                BenchArmSubmission::Idle
                            }
                        };
                        *self = BenchLifecycle::Failed {
                            message,
                            desired,
                            setup,
                            arm_submission,
                            persisted,
                        };
                        Ok(BenchTransitionEffects::none())
                    }
                    BenchLifecycle::Stopped {
                        persisted,
                        setup_preset,
                    } => {
                        let persisted = *persisted;
                        let setup_preset = *setup_preset;
                        *self = BenchLifecycle::Failed {
                            message,
                            desired: BenchDesired::Off,
                            setup: BenchSetupDesired::Off {
                                preset: setup_preset,
                            },
                            arm_submission: BenchArmSubmission::Idle,
                            persisted,
                        };
                        Ok(BenchTransitionEffects::none())
                    }
                    BenchLifecycle::Failed {
                        message: current,
                        setup,
                        arm_submission,
                        ..
                    } => {
                        if let BenchSetupDesired::Arm { request_id, .. } = *setup {
                            *arm_submission = BenchArmSubmission::Failed {
                                request_id,
                                message: message.clone(),
                            };
                        }
                        *current = message;
                        Ok(BenchTransitionEffects::none())
                    }
                }
            }
            BenchEvent::CommandCompleted => {
                if let BenchLifecycle::Active { last_failure, .. } = self {
                    *last_failure = None;
                }
                Ok(BenchTransitionEffects::none())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PendingBenchSetup {
    None,
    Desired {
        targets: native_instruments::BenchInstrumentTargets,
        preset: native_instruments::BenchPreset,
        darken_displays: bool,
    },
}

pub fn load_persisted_capture(path: &std::path::Path) -> PersistedCapture {
    let seeded = read_bench_captures(path);
    if seeded.any() {
        PersistedCapture::Present(seeded)
    } else if path.exists() {
        PersistedCapture::Empty
    } else {
        PersistedCapture::NotYetSynced
    }
}

pub fn bench_display_state_path() -> PathBuf {
    if let Some(path) = std::env::var_os("PROPHESEE_BENCH_STATE_PATH") {
        return PathBuf::from(path);
    }
    #[cfg(test)]
    {
        return std::env::temp_dir().join(format!(
            "prophesee-bench-state-test-{}.state",
            std::process::id()
        ));
    }
    #[allow(unreachable_code)]
    {
        let home = match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home),
            None => PathBuf::from("."),
        };
        home.join("Library/Application Support/Prophesee Capture/bench-displays.state")
    }
}

pub fn read_bench_captures(path: &std::path::Path) -> native_instruments::CapturedDisplaySettings {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return native_instruments::CapturedDisplaySettings::default();
        }
        Err(error) => {
            eprintln!("bench display capture state could not be read: {error}");
            return native_instruments::CapturedDisplaySettings::default();
        }
    };
    let mut captured = native_instruments::CapturedDisplaySettings::default();
    for line in contents.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "wavegen_display_on" => {
                captured.wavegen_display_on = match value.parse() {
                    Ok(value) => Some(value),
                    Err(error) => {
                        eprintln!("bench display capture state has invalid {key}: {error}");
                        None
                    }
                };
            }
            "scope_waveform_intensity" => {
                captured.scope_waveform_intensity = match value.parse() {
                    Ok(value) => Some(value),
                    Err(error) => {
                        eprintln!("bench display capture state has invalid {key}: {error}");
                        None
                    }
                };
            }
            "scope_labels_on" => {
                captured.scope_labels_on = match value.parse() {
                    Ok(value) => Some(value),
                    Err(error) => {
                        eprintln!("bench display capture state has invalid {key}: {error}");
                        None
                    }
                };
            }
            "scope_ch4_display_on" => {
                captured.scope_ch4_display_on = match value.parse() {
                    Ok(value) => Some(value),
                    Err(error) => {
                        eprintln!("bench display capture state has invalid {key}: {error}");
                        None
                    }
                };
            }
            _ => {}
        }
    }
    captured
}

pub fn write_bench_captures(
    path: &std::path::Path,
    captured: &native_instruments::CapturedDisplaySettings,
) -> Result<(), std::io::Error> {
    let mut body = String::new();
    if let Some(value) = captured.wavegen_display_on {
        body.push_str(&format!("wavegen_display_on={value}\n"));
    }
    if let Some(value) = captured.scope_waveform_intensity {
        body.push_str(&format!("scope_waveform_intensity={value}\n"));
    }
    if let Some(value) = captured.scope_labels_on {
        body.push_str(&format!("scope_labels_on={value}\n"));
    }
    if let Some(value) = captured.scope_ch4_display_on {
        body.push_str(&format!("scope_ch4_display_on={value}\n"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        BENCH_CAPTURE_TEMP_SEQUENCE.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::write(&temp, body)?;
    std::fs::rename(&temp, path)
}

pub static BENCH_CAPTURE_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchReconcileTrigger {
    OperatorRecheck,
    UsbTopologyChanged,
}

pub enum BenchHandleCommand {
    SetOff,
    SetOn,
    QueryState,
    Seed(native_instruments::CapturedDisplaySettings),
    StageSetup {
        targets: native_instruments::BenchInstrumentTargets,
        preset: native_instruments::BenchPreset,
    },
}

pub enum WorkerUpdatePosition {
    Initial,
    Subsequent,
}

pub struct WorkerCaptureForwarder {
    position: WorkerUpdatePosition,
}

impl WorkerCaptureForwarder {
    pub(super) fn new() -> Self {
        Self {
            position: WorkerUpdatePosition::Initial,
        }
    }

    pub(super) fn accepts_captures(&mut self) -> bool {
        match self.position {
            WorkerUpdatePosition::Initial => {
                self.position = WorkerUpdatePosition::Subsequent;
                false
            }
            WorkerUpdatePosition::Subsequent => true,
        }
    }
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct BenchStartTestHooks {
    pub(super) panic_message: Mutex<Option<String>>,
    pub(super) use_links_start: AtomicBool,
    pub(super) fail_worker_spawn: AtomicBool,
    pub(super) fail_updater_spawn: AtomicBool,
}

struct BenchForwarderMonitor {
    forwarder: Mutex<Option<thread::JoinHandle<()>>>,
}

#[cfg(test)]
fn trigger_bench_start_panic(message: String) -> ! {
    std::panic::panic_any(message)
}

impl Default for BenchForwarderMonitor {
    fn default() -> Self {
        Self {
            forwarder: Mutex::new(None),
        }
    }
}

impl BenchForwarderMonitor {
    fn install(&self, handle: thread::JoinHandle<()>) {
        *self
            .forwarder
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle);
    }

    fn join(&self) {
        let handle = self
            .forwarder
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle
            && handle.thread().id() != thread::current().id()
            && handle.join().is_err()
        {
            eprintln!("bench update forwarder thread panicked during shutdown");
        }
    }

    #[cfg(test)]
    fn is_installed(&self) -> bool {
        self.forwarder
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }
}

impl Drop for BenchForwarderMonitor {
    fn drop(&mut self) {
        let handle = self
            .forwarder
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle
            && handle.thread().id() != thread::current().id()
            && handle.join().is_err()
        {
            eprintln!("bench update forwarder thread panicked during drop");
        }
    }
}

#[derive(Clone)]
struct BenchForwarderContext {
    lifecycle: Weak<Mutex<BenchLifecycle>>,
    state_path: PathBuf,
    state_timestamp_unix_ms: Arc<std::sync::atomic::AtomicU64>,
    last_observed_update: Arc<Mutex<Option<native_instruments::BenchInstrumentsUpdate>>>,
    forwarder: Arc<BenchForwarderMonitor>,
    #[cfg(test)]
    spawn_suppressed: Arc<AtomicBool>,
    #[cfg(test)]
    start_hooks: Arc<BenchStartTestHooks>,
}

impl BenchForwarderContext {
    fn shared(&self) -> Option<BenchSharedArcs> {
        let lifecycle = self.lifecycle.upgrade()?;
        Some(BenchSharedArcs {
            lifecycle,
            state_path: self.state_path.clone(),
            state_timestamp_unix_ms: Arc::clone(&self.state_timestamp_unix_ms),
            last_observed_update: Arc::clone(&self.last_observed_update),
            #[cfg(test)]
            spawn_suppressed: Arc::clone(&self.spawn_suppressed),
            #[cfg(test)]
            start_hooks: Arc::clone(&self.start_hooks),
            forwarder: Arc::clone(&self.forwarder),
        })
    }
}

#[derive(Clone)]
pub struct BenchSupervisor {
    pub(super) lifecycle: Arc<Mutex<BenchLifecycle>>,
    pub(super) updates: Arc<Mutex<Option<Receiver<native_instruments::BenchInstrumentsUpdate>>>>,
    pub(super) state_path: PathBuf,
    pub(super) pending_setup: Arc<Mutex<PendingBenchSetup>>,
    pub(super) pending_reconcile: Arc<Mutex<Option<BenchReconcileTrigger>>>,
    pub(super) state_timestamp_unix_ms: Arc<std::sync::atomic::AtomicU64>,
    pub(super) last_observed_update: Arc<Mutex<Option<native_instruments::BenchInstrumentsUpdate>>>,
    pub(super) next_arm_request_id: Arc<AtomicU64>,
    #[cfg(test)]
    pub(super) spawn_suppressed: Arc<AtomicBool>,
    #[cfg(test)]
    pub(super) start_hooks: Arc<BenchStartTestHooks>,
    forwarder: Arc<BenchForwarderMonitor>,
}

impl BenchSupervisor {
    pub(super) fn state_timestamp_unix_ms(&self) -> u64 {
        self.state_timestamp_unix_ms.load(Ordering::SeqCst)
    }

    pub fn new(state_path: PathBuf, persisted: PersistedCapture) -> Self {
        Self {
            lifecycle: Arc::new(Mutex::new(BenchLifecycle::stopped(persisted))),
            updates: Arc::new(Mutex::new(None)),
            state_path,
            pending_setup: Arc::new(Mutex::new(PendingBenchSetup::None)),
            pending_reconcile: Arc::new(Mutex::new(None)),
            state_timestamp_unix_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_observed_update: Arc::new(Mutex::new(None)),
            next_arm_request_id: Arc::new(AtomicU64::new(1)),
            #[cfg(test)]
            spawn_suppressed: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            start_hooks: Arc::new(BenchStartTestHooks::default()),
            forwarder: Arc::new(BenchForwarderMonitor::default()),
        }
    }
}

#[derive(Clone)]
pub struct BenchSharedArcs {
    lifecycle: Arc<Mutex<BenchLifecycle>>,
    state_path: PathBuf,
    state_timestamp_unix_ms: Arc<std::sync::atomic::AtomicU64>,
    last_observed_update: Arc<Mutex<Option<native_instruments::BenchInstrumentsUpdate>>>,
    #[cfg(test)]
    spawn_suppressed: Arc<AtomicBool>,
    #[cfg(test)]
    start_hooks: Arc<BenchStartTestHooks>,
    forwarder: Arc<BenchForwarderMonitor>,
}

fn bench_update_changed(
    previous: &native_instruments::BenchInstrumentsUpdate,
    current: &native_instruments::BenchInstrumentsUpdate,
) -> bool {
    previous.wavegen_display != current.wavegen_display
        || previous.scope_display != current.scope_display
        || previous.display_generation != current.display_generation
        || previous.wavegen_setup != current.wavegen_setup
        || previous.scope_setup != current.scope_setup
        || previous.setup_generation != current.setup_generation
        || previous.applied_targets != current.applied_targets
        || previous.applied_preset != current.applied_preset
        || previous.wavegen_snapshot != current.wavegen_snapshot
        || previous.scope_snapshot != current.scope_snapshot
        || previous.lvdt != current.lvdt
        || previous.lvdt_channel != current.lvdt_channel
}

impl BenchSharedArcs {
    pub(super) fn darkened_for_recording(&self) -> bool {
        let lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        matches!(
            &*lifecycle,
            BenchLifecycle::Active {
                recording: BenchRecordingPhase::DarkenedForRecording,
                ..
            }
        )
    }

    fn transition_locked(
        &self,
        lifecycle: &mut BenchLifecycle,
        event: BenchEvent,
    ) -> Result<BenchTransitionEffects, BenchTransitionError> {
        let previous_state = lifecycle.state_name();
        let worker_update = matches!(&event, BenchEvent::UpdateObserved);
        let active_failure = matches!(
            &event,
            BenchEvent::CommandFailed(_)
                | BenchEvent::PersistWriteFailed(_)
                | BenchEvent::ArmFailed { .. }
        );
        let result = lifecycle.transition(event);
        if result.is_ok() {
            let after_state = lifecycle.state_name();
            let mut advances_timestamp = previous_state != "failed" && after_state == "failed";
            if let BenchLifecycle::Active { handle, .. } = &*lifecycle {
                let mut last = self
                    .last_observed_update
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if previous_state != "active" {
                    *last = Some(handle.state());
                } else if worker_update {
                    let observed = handle.state();
                    match last.as_mut() {
                        Some(previous) => {
                            if bench_update_changed(previous, &observed) {
                                *previous = observed;
                                advances_timestamp = true;
                            }
                        }
                        None => *last = Some(observed),
                    }
                } else if active_failure {
                    advances_timestamp = true;
                } else if last.is_none() {
                    *last = Some(handle.state());
                }
            } else if after_state != "active" {
                *self
                    .last_observed_update
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            }
            if advances_timestamp {
                let now = native_instruments::now_unix_ms();
                let previous = self.state_timestamp_unix_ms.load(Ordering::SeqCst);
                self.state_timestamp_unix_ms
                    .store(now.max(previous.saturating_add(1)), Ordering::SeqCst);
            }
        }
        result
    }

    pub(super) fn apply(
        &self,
        event: BenchEvent,
    ) -> Result<BenchTransitionEffects, BenchTransitionError> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.transition_locked(&mut lifecycle, event)
    }

    fn apply_and_execute(
        &self,
        event: BenchEvent,
        notifications: &Arc<NotificationRegistry>,
    ) -> Result<(), BenchTransitionError> {
        let effects = self.apply(event)?;
        self.execute(effects, notifications);
        Ok(())
    }

    pub(super) fn record_bench_event(
        &self,
        event: BenchEvent,
        notifications: &Arc<NotificationRegistry>,
    ) {
        if let Err(error) = self.apply_and_execute(event, notifications) {
            eprintln!("bench lifecycle transition failed: {error}");
            if let Err(recovery_error) = self.apply_and_execute(
                BenchEvent::CommandFailed(
                    "The bench setup state could not be updated. Restart Prophesee Capture, then retry."
                        .to_owned(),
                ),
                notifications,
            ) {
                eprintln!("bench failure-state transition was rejected: {recovery_error}");
            }
        }
    }

    pub(super) fn execute(
        &self,
        effects: BenchTransitionEffects,
        notifications: &Arc<NotificationRegistry>,
    ) {
        for step in effects.steps {
            self.execute_step(step, notifications);
        }
    }

    pub(super) fn execute_step(
        &self,
        step: BenchEffect,
        notifications: &Arc<NotificationRegistry>,
    ) {
        match step {
            BenchEffect::SpawnStart => self.execute_spawn_start(notifications),
            BenchEffect::SetDisplaysOff => {
                self.execute_handle_command(BenchHandleCommand::SetOff, notifications)
            }
            BenchEffect::SetDisplaysOn => {
                self.execute_handle_command(BenchHandleCommand::SetOn, notifications)
            }
            BenchEffect::QueryState => {
                self.execute_handle_command(BenchHandleCommand::QueryState, notifications)
            }
            BenchEffect::SeedCaptures(captured) => {
                self.execute_handle_command(BenchHandleCommand::Seed(captured), notifications)
            }
            BenchEffect::StageSetup { targets, preset } => self.execute_handle_command(
                BenchHandleCommand::StageSetup { targets, preset },
                notifications,
            ),
            BenchEffect::ArmForRecording {
                request_id,
                targets,
                preset,
            } => self.execute_arm_for_recording(request_id, targets, preset, notifications),
            BenchEffect::ReconcileDisplaysOff => {
                self.execute_handle_command(BenchHandleCommand::SetOff, notifications)
            }
            BenchEffect::ReconcileDisplaysOn => {
                self.execute_handle_command(BenchHandleCommand::SetOn, notifications)
            }
            BenchEffect::PersistCaptures(captured) => {
                let result = if captured.any() {
                    write_bench_captures(&self.state_path, &captured)
                } else {
                    match std::fs::remove_file(&self.state_path) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(error) => Err(error),
                    }
                };
                match result {
                    Ok(()) => {
                        self.record_bench_event(
                            BenchEvent::PersistedWriteCompleted(captured),
                            notifications,
                        );
                    }
                    Err(error) => {
                        self.record_bench_event(
                            BenchEvent::PersistWriteFailed(format!(
                                "could not persist bench display captures: {error}"
                            )),
                            notifications,
                        );
                    }
                }
            }
        }
    }

    pub(super) fn display_needs_off(state: &native_instruments::InstrumentDisplayState) -> bool {
        matches!(state, native_instruments::InstrumentDisplayState::Unknown)
    }

    fn execute_handle_command(
        &self,
        command: BenchHandleCommand,
        notifications: &Arc<NotificationRegistry>,
    ) {
        let result = {
            let mut lifecycle = self
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &mut *lifecycle {
                BenchLifecycle::Active {
                    handle,
                    recording,
                    watermark,
                    ..
                } => match command {
                    BenchHandleCommand::SetOff => match handle.set_displays_off() {
                        Ok(generation) => {
                            watermark.note_displays_off(generation);
                            Ok(None)
                        }
                        Err(error) => Err(error),
                    },
                    BenchHandleCommand::SetOn => {
                        if *recording == BenchRecordingPhase::DarkenedForRecording {
                            Ok(None)
                        } else {
                            let outcome = handle.set_displays_on();
                            if outcome.is_ok() {
                                watermark.note_displays_on();
                            }
                            outcome.map(|_| None)
                        }
                    }
                    BenchHandleCommand::QueryState => handle.query_state().map(|_| None),
                    BenchHandleCommand::Seed(captured) => {
                        handle.seed_captures(captured).map(|_| None)
                    }
                    BenchHandleCommand::StageSetup { targets, preset } => {
                        if *recording == BenchRecordingPhase::DarkenedForRecording {
                            Ok(None)
                        } else {
                            handle.stage_setup(targets, preset).map(Some)
                        }
                    }
                },
                _ => Err(native_instruments::InstrumentError::WorkerUnavailable {
                    message: "The bench instruments are not running. Choose Recheck USB to reconnect them, then retry."
                        .to_owned(),
                }),
            }
        };
        match result {
            Ok(stage_generation) => {
                if let Some(generation) = stage_generation {
                    self.record_bench_event(
                        BenchEvent::StageSubmitted { generation },
                        notifications,
                    );
                }
                self.record_bench_event(BenchEvent::CommandCompleted, notifications);
            }
            Err(error) => {
                self.record_bench_event(
                    BenchEvent::CommandFailed(error.to_string()),
                    notifications,
                );
            }
        }
    }

    fn execute_arm_for_recording(
        &self,
        request_id: u64,
        targets: native_instruments::BenchInstrumentTargets,
        preset: native_instruments::BenchPreset,
        notifications: &Arc<NotificationRegistry>,
    ) {
        let outcome = {
            let mut lifecycle = self
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let result = match &mut *lifecycle {
                BenchLifecycle::Active {
                    handle,
                    arm_submission,
                    recording,
                    ..
                } => {
                    if !matches!(
                        arm_submission,
                        BenchArmSubmission::Pending {
                            request_id: pending
                        } if *pending == request_id
                    ) {
                        return;
                    }
                    if *recording == BenchRecordingPhase::DarkenedForRecording {
                        Err(native_instruments::InstrumentError::WorkerUnavailable {
                            message: "Bench settings cannot change while a recording is active. Stop the recording, then retry."
                                .to_owned(),
                        })
                    } else {
                        handle.arm_for_recording(targets, preset)
                    }
                }
                _ => Err(native_instruments::InstrumentError::WorkerUnavailable {
                    message: "The bench instruments are not running. Choose Recheck USB to reconnect them, then retry."
                        .to_owned(),
                }),
            };
            match result {
                Ok(generation) => self.transition_locked(
                    &mut lifecycle,
                    BenchEvent::ArmSubmitted {
                        request_id,
                        generation,
                    },
                ),
                Err(error) => self.transition_locked(
                    &mut lifecycle,
                    BenchEvent::ArmFailed {
                        request_id,
                        message: error.to_string(),
                    },
                ),
            }
        };
        if let Err(error) = outcome {
            eprintln!("bench arm transition failed: {error}");
            self.record_bench_event(
                BenchEvent::CommandFailed(
                    "The bench setup state could not be updated. Restart Prophesee Capture, then retry."
                        .to_owned(),
                ),
                notifications,
            );
        }
        notifications.notify();
    }

    fn fail_start(&self, failure: BenchStartFailure, notifications: &Arc<NotificationRegistry>) {
        self.record_bench_event(BenchEvent::StartFailed(failure.message()), notifications);
        notifications.notify();
    }

    fn forwarder_context(&self) -> BenchForwarderContext {
        BenchForwarderContext {
            lifecycle: Arc::downgrade(&self.lifecycle),
            state_path: self.state_path.clone(),
            state_timestamp_unix_ms: Arc::clone(&self.state_timestamp_unix_ms),
            last_observed_update: Arc::clone(&self.last_observed_update),
            forwarder: Arc::new(BenchForwarderMonitor::default()),
            #[cfg(test)]
            spawn_suppressed: Arc::clone(&self.spawn_suppressed),
            #[cfg(test)]
            start_hooks: Arc::clone(&self.start_hooks),
        }
    }

    fn start_bench_instruments(
        &self,
    ) -> (
        native_instruments::BenchInstruments,
        Receiver<native_instruments::BenchInstrumentsUpdate>,
    ) {
        #[cfg(test)]
        {
            if let Some(message) = self
                .start_hooks
                .panic_message
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
            {
                trigger_bench_start_panic(message);
            }
            if self.start_hooks.use_links_start.load(Ordering::SeqCst) {
                return native_instruments::BenchInstruments::start_with_links(None, None);
            }
        }
        native_instruments::BenchInstruments::start()
    }

    fn spawn_update_forwarder(
        &self,
        receiver: Receiver<native_instruments::BenchInstrumentsUpdate>,
        notifications: &Arc<NotificationRegistry>,
    ) -> std::io::Result<thread::JoinHandle<()>> {
        #[cfg(test)]
        if self.start_hooks.fail_updater_spawn.load(Ordering::SeqCst) {
            return Err(std::io::Error::other(
                "synthetic bench update forwarder spawn failure",
            ));
        }
        let context = self.forwarder_context();
        let forwarder_notifications = Arc::clone(notifications);
        thread::Builder::new()
            .name("bench-instruments-updates".to_owned())
            .spawn(move || {
                let mut capture_gate = WorkerCaptureForwarder::new();
                while let Ok(update) = receiver.recv() {
                    let Some(shared) = context.shared() else {
                        break;
                    };
                    shared.record_bench_event(BenchEvent::UpdateObserved, &forwarder_notifications);
                    if capture_gate.accepts_captures() {
                        shared.record_bench_event(
                            BenchEvent::CapturesChanged(update.captured),
                            &forwarder_notifications,
                        );
                    }
                    forwarder_notifications.notify();
                }
            })
    }

    fn spawn_start_worker(
        &self,
        notifications: Arc<NotificationRegistry>,
    ) -> std::io::Result<thread::JoinHandle<()>> {
        #[cfg(test)]
        if self.start_hooks.fail_worker_spawn.load(Ordering::SeqCst) {
            return Err(std::io::Error::other(
                "synthetic bench start worker spawn failure",
            ));
        }
        let shared = self.clone();
        thread::Builder::new()
            .name("bench-instruments-start".to_owned())
            .spawn(move || shared.run_start(notifications))
    }

    fn run_start(self, notifications: Arc<NotificationRegistry>) {
        if self.apply(BenchEvent::StartSpawned).is_err() {
            return;
        }
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.start_bench_instruments()
        })) {
            Ok((handle, receiver)) => {
                let forwarder = match self.spawn_update_forwarder(receiver, &notifications) {
                    Ok(forwarder) => forwarder,
                    Err(error) => {
                        drop(handle);
                        self.fail_start(
                            BenchStartFailure::UpdaterSpawnFailed(error.to_string()),
                            &notifications,
                        );
                        return;
                    }
                };
                self.forwarder.install(forwarder);
                match self.apply(BenchEvent::StartInstalled(handle)) {
                    Ok(effects) => {
                        self.execute(effects, &notifications);
                        notifications.notify();
                    }
                    Err(error) => {
                        self.forwarder.join();
                        self.fail_start(
                            BenchStartFailure::InstallRejected(error.to_string()),
                            &notifications,
                        );
                    }
                }
            }
            Err(payload) => {
                let detail = panic_payload_message(payload.as_ref());
                self.fail_start(BenchStartFailure::DiscoveryPanicked(detail), &notifications);
            }
        }
    }

    fn execute_spawn_start(&self, notifications: &Arc<NotificationRegistry>) {
        #[cfg(test)]
        if self.spawn_suppressed.load(Ordering::SeqCst) {
            if let Err(error) = self.apply(BenchEvent::StartSpawned) {
                eprintln!("suppressed bench start transition was rejected: {error}");
            }
            notifications.notify();
            return;
        }
        self.forwarder.join();
        match self.spawn_start_worker(Arc::clone(notifications)) {
            Ok(_) => {}
            Err(error) => self.fail_start(
                BenchStartFailure::WorkerSpawnFailed(error.to_string()),
                notifications,
            ),
        }
    }
}

pub fn restore_bench_displays(bench: &BenchSharedArcs, notifications: &Arc<NotificationRegistry>) {
    let finished = bench.apply(BenchEvent::RecordingFinished);
    let effects = match finished {
        Ok(effects) => effects,
        Err(_) => match bench.apply(BenchEvent::RecordingFinishedUndarkened) {
            Ok(effects) => effects,
            Err(_) => return,
        },
    };
    let sent_on = effects.steps.contains(&BenchEffect::SetDisplaysOn);
    bench.execute(effects, notifications);
    if sent_on {
        notifications.notify();
    }
}

impl Supervisor {
    pub fn bench_displays_required(&self) -> bool {
        let lifecycle = self
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        lifecycle.desired() == BenchDesired::On
    }

    pub(super) fn bench_display_gate(
        &self,
        required: bool,
        bench: &native_instruments::BenchInstrumentsUpdate,
    ) -> Result<(), String> {
        let minimum_generation = {
            let lifecycle = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*lifecycle {
                BenchLifecycle::Active { watermark, .. } => watermark.required_display_generation(),
                BenchLifecycle::Stopped { .. }
                | BenchLifecycle::Starting { .. }
                | BenchLifecycle::Failed { .. } => 0,
            }
        };
        native_instruments::recording_display_gate_for_generation(
            required,
            minimum_generation,
            bench,
        )
    }

    pub fn bench_setup_targets(&self) -> native_instruments::BenchInstrumentTargets {
        let lifecycle = self
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        lifecycle.setup().targets()
    }

    pub fn bench_setup_preset(&self) -> native_instruments::BenchPreset {
        let lifecycle = self
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        lifecycle.setup().preset()
    }

    pub fn bench_setup_matches(
        &self,
        targets: native_instruments::BenchInstrumentTargets,
        preset: native_instruments::BenchPreset,
    ) -> bool {
        let lifecycle = self
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let setup = lifecycle.setup();
        setup.targets() == targets
            && bench_preset_matches_for_targets(targets, &setup.preset(), &preset)
    }

    pub(super) fn current_bench_arm_generation(&self) -> Option<u64> {
        let lifecycle = self
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*lifecycle {
            BenchLifecycle::Active {
                setup: BenchSetupDesired::Arm { request_id, .. },
                arm_submission:
                    BenchArmSubmission::Submitted {
                        request_id: submitted_request_id,
                        generation,
                    },
                ..
            } if request_id == submitted_request_id => Some(*generation),
            BenchLifecycle::Stopped { .. }
            | BenchLifecycle::Starting { .. }
            | BenchLifecycle::Failed { .. }
            | BenchLifecycle::Active { .. } => None,
        }
    }

    pub fn bench_auto_setup_enabled(&self) -> bool {
        !self.bench_setup_targets().is_empty()
    }

    pub fn bench_requirements(&self) -> BenchRequirements {
        BenchRequirements::new(
            self.bench_setup_targets(),
            self.bench_setup_preset(),
            self.bench_displays_required(),
        )
    }

    fn pending_bench_requirements(&self) -> Option<BenchRequirements> {
        match *self
            .bench
            .pending_setup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
        {
            PendingBenchSetup::None => None,
            PendingBenchSetup::Desired {
                targets,
                preset,
                darken_displays,
            } => Some(BenchRequirements::new(targets, preset, darken_displays)),
        }
    }

    fn required_bench_requirements(&self) -> BenchRequirements {
        self.pending_bench_requirements()
            .unwrap_or_else(|| self.bench_requirements())
    }

    fn bench_setup_requirement_matches(&self, requirements: BenchRequirements) -> bool {
        self.bench_setup_matches(requirements.targets, requirements.preset)
            && (!requirements.targets.is_empty()
                || self.bench_setup_preset().approx_eq(&requirements.preset))
    }

    fn store_pending_bench_requirements(&self, requirements: BenchRequirements) {
        *self
            .bench
            .pending_setup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = PendingBenchSetup::Desired {
            targets: requirements.targets,
            preset: requirements.preset,
            darken_displays: requirements.darken_displays,
        };
    }

    fn clear_pending_bench_requirements(&self) {
        *self
            .bench
            .pending_setup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = PendingBenchSetup::None;
    }

    fn bench_requirements_blocked(&self) -> bool {
        if self.is_recording_preparation_active() {
            return true;
        }
        let snapshot = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        is_recording_in_progress(&snapshot)
    }

    pub fn sync_bench_requirements(&self, requirements: BenchRequirements) {
        if !requirements.targets.is_empty()
            && validate_bench_preset_for_targets(requirements.targets, &requirements.preset)
                .is_err()
        {
            return;
        }
        let pending = self.pending_bench_requirements();
        if pending.is_none()
            && self.bench_setup_requirement_matches(requirements)
            && self.bench_displays_required() == requirements.darken_displays
        {
            return;
        }
        if pending == Some(requirements) {
            return;
        }
        if self.bench_requirements_blocked() {
            self.store_pending_bench_requirements(requirements);
            return;
        }
        self.clear_pending_bench_requirements();
        let setup_changed = !self.bench_setup_requirement_matches(requirements);
        if setup_changed {
            self.apply_bench_auto_setup(requirements.targets, requirements.preset);
        }
        if self.bench_displays_required() != requirements.darken_displays {
            self.apply_bench_displays_required(requirements.darken_displays);
        }
    }

    pub fn set_bench_auto_setup(
        &self,
        targets: native_instruments::BenchInstrumentTargets,
        preset: native_instruments::BenchPreset,
    ) {
        if !targets.is_empty() && validate_bench_preset_for_targets(targets, &preset).is_err() {
            return;
        }
        self.flush_pending_bench_setup();
        let darken_displays = self.required_bench_requirements().darken_displays;
        if self.bench_requirements_blocked() {
            self.store_pending_bench_requirements(BenchRequirements::new(
                targets,
                preset,
                darken_displays,
            ));
            return;
        }
        self.clear_pending_bench_requirements();
        self.apply_bench_auto_setup(targets, preset);
    }

    fn apply_bench_auto_setup(
        &self,
        targets: native_instruments::BenchInstrumentTargets,
        preset: native_instruments::BenchPreset,
    ) {
        let before_targets = self.bench_setup_targets();
        let before_preset = self.bench_setup_preset();
        if targets.is_empty() {
            let before_state = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .state_name();
            self.fence_pending_arm_for_off();
            self.bench_record_event(BenchEvent::SetSetup(BenchSetupDesired::Off { preset }));
            let after_state = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .state_name();
            if before_state != after_state
                || self.bench_setup_targets() != before_targets
                || self.bench_setup_preset() != before_preset
            {
                self.notifications.notify();
            }
            return;
        }
        if validate_bench_preset_for_targets(targets, &preset).is_err() {
            return;
        }
        let (already_satisfied, setup_matches, setup_failed, active_desired_on) = {
            let lifecycle = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*lifecycle {
                BenchLifecycle::Starting { setup, .. } => {
                    let matches = setup.targets() == targets
                        && bench_preset_matches_for_targets(targets, &setup.preset(), &preset);
                    (matches, matches, false, false)
                }
                BenchLifecycle::Active {
                    handle,
                    desired,
                    setup,
                    recording,
                    ..
                } => {
                    let state = handle.state();
                    let matches = setup.targets() == targets
                        && bench_preset_matches_for_targets(targets, &setup.preset(), &preset);
                    let wavegen_failed = targets.includes_wavegen()
                        && matches!(
                            state.wavegen_setup,
                            native_instruments::InstrumentSetupState::Unreachable
                                | native_instruments::InstrumentSetupState::Failed { .. }
                        );
                    let scope_failed = targets.includes_scope()
                        && matches!(
                            state.scope_setup,
                            native_instruments::InstrumentSetupState::Unreachable
                                | native_instruments::InstrumentSetupState::Failed { .. }
                        );
                    let failed = wavegen_failed || scope_failed;
                    let satisfied = if *recording == BenchRecordingPhase::DarkenedForRecording {
                        true
                    } else {
                        matches && !failed
                    };
                    (satisfied, matches, failed, *desired == BenchDesired::On)
                }
                BenchLifecycle::Stopped { .. } | BenchLifecycle::Failed { .. } => {
                    (false, false, false, false)
                }
            }
        };
        let stage_setup = !already_satisfied && (!setup_matches || setup_failed);
        if stage_setup {
            self.bench_record_event(BenchEvent::SetSetup(BenchSetupDesired::Stage {
                targets,
                preset,
            }));
        }
        let reconcile_displays = active_desired_on && (stage_setup || already_satisfied);
        if reconcile_displays {
            self.bench_record_event(BenchEvent::SetDesired(BenchDesired::On));
        }
        if stage_setup
            || reconcile_displays
            || self.bench_setup_targets() != before_targets
            || self.bench_setup_preset() != before_preset
        {
            self.notifications.notify();
        }
    }

    fn fence_pending_arm_for_off(&self) {
        let failure = {
            let mut lifecycle = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &mut *lifecycle {
                BenchLifecycle::Active {
                    handle,
                    setup,
                    arm_submission,
                    recording: BenchRecordingPhase::Standby,
                    ..
                } => {
                    let BenchSetupDesired::Arm {
                        targets, preset, ..
                    } = *setup
                    else {
                        return;
                    };
                    if !matches!(
                        arm_submission,
                        BenchArmSubmission::Pending { .. } | BenchArmSubmission::Submitted { .. }
                    ) {
                        return;
                    }
                    handle.cancel_all_pending_arms();
                    let state = handle.state();
                    let wavegen_armed = targets.includes_wavegen()
                        && matches!(
                            state.wavegen_setup,
                            native_instruments::InstrumentSetupState::Armed { .. }
                        );
                    if !targets.includes_wavegen() || wavegen_armed {
                        None
                    } else {
                        match handle.stage_setup(targets, preset) {
                            Ok(_) => None,
                            Err(error) => Some(error.to_string()),
                        }
                    }
                }
                _ => None,
            }
        };
        if let Some(message) = failure {
            self.bench_record_event(BenchEvent::CommandFailed(message));
        }
    }

    pub(super) fn pending_bench_setup_is_off(&self) -> bool {
        matches!(
            *self
                .bench.pending_setup
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            PendingBenchSetup::Desired { targets, .. } if targets.is_empty()
        )
    }

    fn flush_pending_bench_requirements(&self) {
        if self.is_recording_preparation_active() {
            return;
        }
        {
            let snapshot = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if is_recording_in_progress(&snapshot) {
                return;
            }
        }
        let pending = {
            let mut guard = self
                .bench
                .pending_setup
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::replace(&mut *guard, PendingBenchSetup::None)
        };
        if let PendingBenchSetup::Desired {
            targets,
            preset,
            darken_displays,
        } = pending
        {
            let requirements = BenchRequirements::new(targets, preset, darken_displays);
            if !self.bench_setup_requirement_matches(requirements) {
                self.apply_bench_auto_setup(targets, preset);
            }
            if self.bench_displays_required() != darken_displays {
                self.apply_bench_displays_required(darken_displays);
            }
        }
    }

    pub(super) fn flush_pending_bench_setup(&self) {
        self.flush_pending_bench_requirements();
        self.replay_pending_bench_reconcile();
    }

    fn recording_in_progress_now(&self) -> bool {
        let snapshot = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        is_recording_in_progress(&snapshot)
    }

    fn queue_pending_bench_reconcile(&self, trigger: BenchReconcileTrigger) {
        let mut slot = self
            .bench
            .pending_reconcile
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(match (*slot, trigger) {
            (Some(BenchReconcileTrigger::UsbTopologyChanged), _)
            | (_, BenchReconcileTrigger::UsbTopologyChanged) => {
                BenchReconcileTrigger::UsbTopologyChanged
            }
            _ => BenchReconcileTrigger::OperatorRecheck,
        });
    }

    fn take_pending_bench_reconcile(&self) -> Option<BenchReconcileTrigger> {
        self.bench
            .pending_reconcile
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    fn bench_reconcile_blocked(&self) -> bool {
        if self.is_recording_preparation_active() || self.recording_in_progress_now() {
            return true;
        }
        let lifecycle = self
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        matches!(
            &*lifecycle,
            BenchLifecycle::Starting { .. }
                | BenchLifecycle::Active {
                    stage_submission: BenchStageSubmission::Submitted { .. },
                    ..
                }
                | BenchLifecycle::Active {
                    recording: BenchRecordingPhase::DarkenedForRecording,
                    ..
                }
        )
    }

    fn replay_pending_bench_reconcile(&self) {
        if self.bench_reconcile_blocked() {
            return;
        }
        let Some(trigger) = self.take_pending_bench_reconcile() else {
            return;
        };
        self.perform_bench_reconcile(trigger);
    }

    pub fn retry_bench_setup(&self) -> bool {
        self.reconcile_bench(BenchReconcileTrigger::OperatorRecheck)
    }

    pub fn reconcile_bench(&self, trigger: BenchReconcileTrigger) -> bool {
        if self.is_recording_preparation_active() {
            self.queue_pending_bench_reconcile(trigger);
            return false;
        }
        if self.recording_in_progress_now() {
            let active = {
                let lifecycle = self
                    .bench
                    .lifecycle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                matches!(&*lifecycle, BenchLifecycle::Active { .. })
            };
            if active {
                self.bench_record_event(BenchEvent::RecheckState);
                self.notifications.notify();
            }
            self.queue_pending_bench_reconcile(trigger);
            return false;
        }
        if self.bench_reconcile_blocked() {
            let active_darkened = {
                let lifecycle = self
                    .bench
                    .lifecycle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                matches!(
                    &*lifecycle,
                    BenchLifecycle::Active {
                        recording: BenchRecordingPhase::DarkenedForRecording,
                        ..
                    }
                )
            };
            self.queue_pending_bench_reconcile(trigger);
            if active_darkened {
                self.bench_record_event(BenchEvent::RecheckState);
                self.notifications.notify();
            }
            return false;
        }
        self.flush_pending_bench_requirements();
        let trigger = match (self.take_pending_bench_reconcile(), trigger) {
            (Some(BenchReconcileTrigger::UsbTopologyChanged), _)
            | (_, BenchReconcileTrigger::UsbTopologyChanged) => {
                BenchReconcileTrigger::UsbTopologyChanged
            }
            (Some(BenchReconcileTrigger::OperatorRecheck), _) => {
                BenchReconcileTrigger::OperatorRecheck
            }
            (None, trigger) => trigger,
        };
        self.perform_bench_reconcile(trigger)
    }

    fn perform_bench_reconcile(&self, trigger: BenchReconcileTrigger) -> bool {
        enum BenchRetryAction {
            EnterSetup,
            RetryStage,
            RefreshState,
            Leave,
        }
        let targets = self.bench_setup_targets();
        let preset = self.bench_setup_preset();
        if targets.is_empty() {
            let before_state = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .state_name();
            self.bench_record_event(BenchEvent::SetSetup(BenchSetupDesired::Off { preset }));
            let after_state = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .state_name();
            let (refresh_displays, retry_displays) = {
                let lifecycle = self
                    .bench
                    .lifecycle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match &*lifecycle {
                    BenchLifecycle::Active {
                        desired: BenchDesired::On,
                        ..
                    } => (true, false),
                    BenchLifecycle::Failed {
                        desired: BenchDesired::On,
                        ..
                    } => (false, true),
                    BenchLifecycle::Stopped { .. }
                    | BenchLifecycle::Starting { .. }
                    | BenchLifecycle::Failed {
                        desired: BenchDesired::Off,
                        ..
                    }
                    | BenchLifecycle::Active {
                        desired: BenchDesired::Off,
                        ..
                    } => (false, false),
                }
            };
            if refresh_displays {
                self.bench_record_event(BenchEvent::RecheckState);
            }
            if retry_displays {
                self.bench_record_event(BenchEvent::SetDesired(BenchDesired::On));
            }
            let changed = refresh_displays
                || retry_displays
                || after_state != before_state
                || self.bench_setup_targets() != targets
                || self.bench_setup_preset() != preset;
            if changed {
                self.notifications.notify();
            }
            return changed;
        }
        let action = {
            let lifecycle = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*lifecycle {
                BenchLifecycle::Failed { .. } => BenchRetryAction::EnterSetup,
                BenchLifecycle::Stopped { .. }
                | BenchLifecycle::Starting { .. }
                | BenchLifecycle::Active {
                    stage_submission: BenchStageSubmission::Submitted { .. },
                    ..
                } => BenchRetryAction::Leave,
                BenchLifecycle::Active {
                    recording: BenchRecordingPhase::DarkenedForRecording,
                    ..
                } => BenchRetryAction::RefreshState,
                BenchLifecycle::Active {
                    handle,
                    setup,
                    recording: BenchRecordingPhase::Standby,
                    ..
                } => {
                    if trigger == BenchReconcileTrigger::UsbTopologyChanged {
                        BenchRetryAction::RetryStage
                    } else {
                        let state = handle.state();
                        let setup_matches = setup.targets() == targets
                            && bench_preset_matches_for_targets(targets, &setup.preset(), &preset);
                        let applied_matches = state.setup_generation > 0
                            && state.applied_targets == targets
                            && state.applied_preset.as_ref().is_some_and(|applied| {
                                bench_preset_matches_for_targets(targets, applied, &preset)
                            });
                        let wavegen_healthy = !targets.includes_wavegen()
                            || matches!(
                                state.wavegen_setup,
                                native_instruments::InstrumentSetupState::Staged { .. }
                                    | native_instruments::InstrumentSetupState::Armed { .. }
                            );
                        let scope_healthy = !targets.includes_scope()
                            || matches!(
                                state.scope_setup,
                                native_instruments::InstrumentSetupState::Staged { .. }
                                    | native_instruments::InstrumentSetupState::Armed { .. }
                            );
                        if setup_matches && applied_matches && wavegen_healthy && scope_healthy {
                            BenchRetryAction::RefreshState
                        } else {
                            BenchRetryAction::RetryStage
                        }
                    }
                }
            }
        };
        let refreshed_active_darkened = {
            let lifecycle = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            matches!(
                &*lifecycle,
                BenchLifecycle::Active {
                    recording: BenchRecordingPhase::DarkenedForRecording,
                    ..
                }
            )
        };
        match action {
            BenchRetryAction::Leave => false,
            BenchRetryAction::EnterSetup | BenchRetryAction::RetryStage => {
                self.bench_record_event(BenchEvent::SetSetup(BenchSetupDesired::Stage {
                    targets,
                    preset,
                }));
                self.notifications.notify();
                true
            }
            BenchRetryAction::RefreshState => {
                self.bench_record_event(BenchEvent::RecheckState);
                if refreshed_active_darkened && trigger == BenchReconcileTrigger::UsbTopologyChanged
                {
                    self.queue_pending_bench_reconcile(trigger);
                }
                self.notifications.notify();
                true
            }
        }
    }

    pub(super) fn bench_shared(&self) -> BenchSharedArcs {
        BenchSharedArcs {
            lifecycle: Arc::clone(&self.bench.lifecycle),
            state_path: self.bench.state_path.clone(),
            state_timestamp_unix_ms: Arc::clone(&self.bench.state_timestamp_unix_ms),
            last_observed_update: Arc::clone(&self.bench.last_observed_update),
            #[cfg(test)]
            spawn_suppressed: Arc::clone(&self.bench.spawn_suppressed),
            #[cfg(test)]
            start_hooks: Arc::clone(&self.bench.start_hooks),
            forwarder: Arc::clone(&self.bench.forwarder),
        }
    }

    #[cfg(test)]
    pub(super) fn inject_bench_start_panic_for_test(&self, message: &str) {
        *self
            .bench
            .start_hooks
            .panic_message
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(message.to_owned());
    }

    #[cfg(test)]
    pub(super) fn use_links_bench_start_for_test(&self) {
        self.bench
            .start_hooks
            .use_links_start
            .store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(super) fn fail_bench_worker_spawn_for_test(&self) {
        self.bench
            .start_hooks
            .fail_worker_spawn
            .store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(super) fn fail_bench_updater_spawn_for_test(&self) {
        self.bench
            .start_hooks
            .fail_updater_spawn
            .store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(super) fn bench_forwarder_installed_for_test(&self) -> bool {
        self.bench.forwarder.is_installed()
    }

    pub(super) fn bench_record_event(&self, event: BenchEvent) {
        self.bench_shared()
            .record_bench_event(event, &self.notifications);
    }

    pub fn bench_state(&self) -> native_instruments::BenchInstrumentsUpdate {
        let lifecycle = self
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*lifecycle {
            BenchLifecycle::Active {
                handle,
                last_failure,
                ..
            } => {
                let mut state = handle.state();
                state.updated_unix_ms = self.bench.state_timestamp_unix_ms();
                if let Some(message) = last_failure {
                    state.wavegen_display = native_instruments::InstrumentDisplayState::Failed {
                        message: message.clone(),
                    };
                    state.scope_display = native_instruments::InstrumentDisplayState::Failed {
                        message: message.clone(),
                    };
                }
                state
            }
            BenchLifecycle::Starting { persisted, .. } => Self::bench_starting_update(
                persisted.captures(),
                self.bench.state_timestamp_unix_ms(),
            ),
            BenchLifecycle::Failed {
                message,
                setup,
                persisted,
                ..
            } => Self::bench_failed_update(
                message,
                persisted.captures(),
                setup.targets(),
                self.bench.state_timestamp_unix_ms(),
            ),
            BenchLifecycle::Stopped { persisted, .. } => {
                native_instruments::BenchInstrumentsUpdate {
                    captured: persisted.captures(),
                    updated_unix_ms: self.bench.state_timestamp_unix_ms(),
                    ..native_instruments::BenchInstrumentsUpdate::default()
                }
            }
        }
    }

    pub fn pump_bench_state(&self) -> native_instruments::BenchInstrumentsUpdate {
        let mut received_updates = 0_u64;
        if let Ok(mut receiver) = self.bench.updates.try_lock()
            && let Some(receiver) = receiver.as_mut()
        {
            while receiver.try_recv().is_ok() {
                received_updates += 1;
            }
        }
        for _ in 0..received_updates {
            self.bench_record_event(BenchEvent::UpdateObserved);
        }
        self.flush_pending_bench_setup();
        let state = self.bench_state();
        if received_updates > 0 {
            self.notifications.notify();
        }
        state
    }

    pub fn request_lvdt_measurement(
        &self,
        channel: native_instruments::ScopeChannel,
    ) -> Result<(), String> {
        let lifecycle = self
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*lifecycle {
            BenchLifecycle::Active { handle, .. } => handle
                .measure_lvdt(channel)
                .map_err(|error| error.to_string()),
            BenchLifecycle::Stopped { .. }
            | BenchLifecycle::Starting { .. }
            | BenchLifecycle::Failed { .. } => Err(
                "Apply Scope Settings first to connect the oscilloscope, then retry the LVDT reading."
                    .into(),
            ),
        }
    }

    fn bench_starting_update(
        captured: native_instruments::CapturedDisplaySettings,
        updated_unix_ms: u64,
    ) -> native_instruments::BenchInstrumentsUpdate {
        native_instruments::BenchInstrumentsUpdate {
            captured,
            updated_unix_ms,
            ..native_instruments::BenchInstrumentsUpdate::default()
        }
    }

    fn bench_failed_update(
        message: &str,
        captured: native_instruments::CapturedDisplaySettings,
        setup_targets: native_instruments::BenchInstrumentTargets,
        updated_unix_ms: u64,
    ) -> native_instruments::BenchInstrumentsUpdate {
        native_instruments::BenchInstrumentsUpdate {
            wavegen_display: native_instruments::InstrumentDisplayState::Failed {
                message: message.to_owned(),
            },
            scope_display: native_instruments::InstrumentDisplayState::Failed {
                message: message.to_owned(),
            },
            wavegen_setup: if setup_targets.includes_wavegen() {
                native_instruments::InstrumentSetupState::Failed {
                    message: message.to_owned(),
                    technical_detail: message.to_owned(),
                }
            } else {
                native_instruments::InstrumentSetupState::Idle
            },
            scope_setup: if setup_targets.includes_scope() {
                native_instruments::InstrumentSetupState::Failed {
                    message: message.to_owned(),
                    technical_detail: message.to_owned(),
                }
            } else {
                native_instruments::InstrumentSetupState::Idle
            },
            updated_unix_ms,
            captured,
            ..native_instruments::BenchInstrumentsUpdate::default()
        }
    }

    #[cfg(test)]
    pub(super) fn sync_persisted_bench_captures(
        &self,
        captured: native_instruments::CapturedDisplaySettings,
    ) {
        self.bench_record_event(BenchEvent::CapturesChanged(captured));
    }

    fn apply_bench_displays_required(&self, required: bool) {
        let before = self.bench_displays_required();
        let desired = if required {
            BenchDesired::On
        } else {
            BenchDesired::Off
        };
        self.bench_record_event(BenchEvent::SetDesired(desired));
        if self.bench_displays_required() != before {
            self.notifications.notify();
        }
    }

    #[cfg(test)]
    pub fn set_bench_displays_required(&self, required: bool) {
        self.flush_pending_bench_setup();
        let current = self.required_bench_requirements();
        let requirements = BenchRequirements {
            darken_displays: required,
            ..current
        };
        if self.bench_requirements_blocked() {
            self.store_pending_bench_requirements(requirements);
            return;
        }
        self.clear_pending_bench_requirements();
        self.apply_bench_displays_required(required);
    }

    pub(crate) fn restore_bench_displays_after_recording(&self) {
        restore_bench_displays(&self.bench_shared(), &self.notifications);
    }

    pub(super) fn ensure_bench_instruments_started(&self) {
        self.bench_record_event(BenchEvent::SetDesired(BenchDesired::On));
    }

    #[cfg(test)]
    pub(crate) fn install_test_bench_instruments(
        &self,
        instruments: native_instruments::BenchInstruments,
        receiver: Receiver<native_instruments::BenchInstrumentsUpdate>,
    ) {
        let shared = self.bench_shared();
        match shared.apply(BenchEvent::SetDesired(BenchDesired::On)) {
            Ok(_) => {}
            Err(error) => panic!("test bench install desired transition failed: {error}"),
        }
        let effects = match shared.apply(BenchEvent::StartInstalled(instruments)) {
            Ok(effects) => effects,
            Err(error) => panic!("test bench install transition failed: {error}"),
        };
        *self
            .bench
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(receiver);
        shared.execute(effects, &self.notifications);
    }
}
