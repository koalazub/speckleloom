use crate::bench::display::setup_state_from_missing_display;
use crate::bench::failure::{
    BenchFailure, communication_failure, failed_setup_state, identity_failure,
};
use crate::bench::status::BenchInstrumentTargets;
use crate::bench::worker::WorkerInstrument;
use crate::discovery::{BenchUsbBackend, ensure_links_for};
use crate::instrument::{InstrumentKind, InstrumentSetupState};
use crate::preset::BenchPreset;
use crate::scope::apply_scope_preset_with_before;
use crate::scpi::attributes::InstrumentSnapshot;
use crate::scpi::link::{InstrumentLink, blanket_snapshot, verify_link_identity};
use crate::wavegen::{WavegenOutputMode, apply_wavegen_preset_with_before};

pub(crate) struct SetupOutcome {
    pub(crate) setup: InstrumentSetupState,
    pub(crate) snapshot: Option<InstrumentSnapshot>,
}

pub(crate) fn preflight_instrument(
    link: &mut dyn InstrumentLink,
    kind: InstrumentKind,
) -> Result<InstrumentSnapshot, InstrumentSetupState> {
    if let Err(error) = verify_link_identity(link, kind) {
        return Err(failed_setup_state(identity_failure(
            kind,
            "read current settings",
            error.to_string(),
        )));
    }
    blanket_snapshot(link, kind).map_err(|error| {
        failed_setup_state(communication_failure(
            kind,
            "read current settings",
            format!(
                "The {} stopped responding while reading its settings.",
                kind.name()
            ),
            error.to_string(),
        ))
    })
}

pub(crate) struct AtomicSetupResult {
    pub(crate) wavegen_setup: InstrumentSetupState,
    pub(crate) scope_setup: InstrumentSetupState,
    pub(crate) wavegen_snapshot: Option<InstrumentSnapshot>,
    pub(crate) scope_snapshot: Option<InstrumentSnapshot>,
    pub(crate) applied_targets: BenchInstrumentTargets,
    pub(crate) applied_preset: Option<BenchPreset>,
}

struct BenchPreflightOutcome {
    wavegen_before: Option<InstrumentSnapshot>,
    scope_before: Option<InstrumentSnapshot>,
    wavegen_error: Option<InstrumentSetupState>,
    scope_error: Option<InstrumentSetupState>,
}

fn preflight_bench_setup(
    usb: &mut dyn BenchUsbBackend,
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    allow_discovery: bool,
    targets: BenchInstrumentTargets,
) -> BenchPreflightOutcome {
    let mut wavegen_before: Option<InstrumentSnapshot> = None;
    let mut scope_before: Option<InstrumentSnapshot> = None;
    let mut wavegen_error: Option<InstrumentSetupState> = None;
    let mut scope_error: Option<InstrumentSetupState> = None;
    for attempt in 0..2 {
        let retained_wavegen = wavegen.present();
        let retained_scope = scope.present();
        let discovery = ensure_links_for(usb, wavegen, scope, allow_discovery, targets);
        let mut dropped_retained_wavegen = false;
        let mut dropped_retained_scope = false;
        if targets.includes_wavegen() && wavegen_before.is_none() {
            if let Some(link) = wavegen.link_mut() {
                wavegen_error = None;
                match preflight_instrument(link, InstrumentKind::WaveformGenerator) {
                    Ok(snapshot) => wavegen_before = Some(snapshot),
                    Err(failed) => {
                        dropped_retained_wavegen = retained_wavegen;
                        wavegen.drop_link_after_failed_setup(&failed, &None);
                        wavegen_error = Some(failed);
                    }
                }
            } else if wavegen_error.is_none() {
                wavegen_error = Some(setup_state_from_missing_display(discovery.wavegen));
            }
        }
        if targets.includes_scope() && scope_before.is_none() {
            if let Some(link) = scope.link_mut() {
                scope_error = None;
                match preflight_instrument(link, InstrumentKind::Oscilloscope) {
                    Ok(snapshot) => scope_before = Some(snapshot),
                    Err(failed) => {
                        dropped_retained_scope = retained_scope;
                        scope.drop_link_after_failed_setup(&failed, &None);
                        scope_error = Some(failed);
                    }
                }
            } else if scope_error.is_none() {
                scope_error = Some(setup_state_from_missing_display(discovery.scope));
            }
        }
        let should_retry =
            attempt == 0 && allow_discovery && (dropped_retained_wavegen || dropped_retained_scope);
        if !should_retry {
            break;
        }
    }
    if !targets.includes_wavegen() {
        wavegen_error = None;
    }
    if !targets.includes_scope() {
        scope_error = None;
    }
    BenchPreflightOutcome {
        wavegen_before,
        scope_before,
        wavegen_error,
        scope_error,
    }
}

pub(crate) fn skipped_for_invalid_peer(
    skipped: InstrumentKind,
    peer: InstrumentKind,
    validation_message: String,
) -> InstrumentSetupState {
    let failure = BenchFailure::for_instrument(
        skipped,
        "apply preset",
        format!(
            "The {} was not set up because the {} preset is invalid.",
            skipped.name(),
            peer.name()
        ),
        format!(
            "Fix the {} settings in Settings, then apply the presets again.",
            peer.name()
        ),
        validation_message,
    );
    failed_setup_state(failure)
}

pub(crate) fn skipped_for_peer_failure(
    skipped: InstrumentKind,
    peer: InstrumentKind,
    peer_detail: String,
) -> InstrumentSetupState {
    let failure = BenchFailure::for_instrument(
        skipped,
        "apply preset",
        format!(
            "The {} was not set up because the {} could not be configured.",
            skipped.name(),
            peer.name()
        ),
        format!(
            "Resolve the {} problem, then apply the presets again.",
            peer.name()
        ),
        peer_detail,
    );
    failed_setup_state(failure)
}

fn missing_preflight_snapshot(kind: InstrumentKind) -> InstrumentSetupState {
    failed_setup_state(communication_failure(
        kind,
        "apply preset",
        format!(
            "The {} was not configured because its preflight state was unavailable.",
            kind.name()
        ),
        "instrument preflight snapshot or link missing after verified preflight",
    ))
}

pub(crate) fn bench_arm_cancelled_state(kind: InstrumentKind) -> InstrumentSetupState {
    let failure = BenchFailure::for_instrument(
        kind,
        "arm for recording",
        "Bench arming was cancelled before any hardware changed.",
        "Start recording again when you are ready to retry.",
        "arm request cancelled by generation fence",
    );
    failed_setup_state(failure)
}

pub(crate) fn execute_atomic_bench_setup(
    usb: &mut dyn BenchUsbBackend,
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    allow_discovery: bool,
    targets: BenchInstrumentTargets,
    preset: BenchPreset,
    wavegen_mode: WavegenOutputMode,
) -> AtomicSetupResult {
    if targets.is_empty() {
        return AtomicSetupResult {
            wavegen_setup: InstrumentSetupState::Idle,
            scope_setup: InstrumentSetupState::Idle,
            wavegen_snapshot: None,
            scope_snapshot: None,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
        };
    }
    if targets.includes_wavegen()
        && let Err(message) = preset.wavegen.validate()
    {
        return AtomicSetupResult {
            wavegen_setup: InstrumentSetupState::Failed {
                technical_detail: message.clone(),
                message: message.clone(),
            },
            scope_setup: if targets.includes_scope() {
                skipped_for_invalid_peer(
                    InstrumentKind::Oscilloscope,
                    InstrumentKind::WaveformGenerator,
                    message,
                )
            } else {
                InstrumentSetupState::Idle
            },
            wavegen_snapshot: None,
            scope_snapshot: None,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
        };
    }
    if targets.includes_scope()
        && let Err(message) = preset.scope.validate()
    {
        return AtomicSetupResult {
            wavegen_setup: if targets.includes_wavegen() {
                skipped_for_invalid_peer(
                    InstrumentKind::WaveformGenerator,
                    InstrumentKind::Oscilloscope,
                    message.clone(),
                )
            } else {
                InstrumentSetupState::Idle
            },
            scope_setup: InstrumentSetupState::Failed {
                technical_detail: message.clone(),
                message,
            },
            wavegen_snapshot: None,
            scope_snapshot: None,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
        };
    }

    let BenchPreflightOutcome {
        mut wavegen_before,
        mut scope_before,
        wavegen_error: wavegen_preflight_err,
        scope_error: scope_preflight_err,
    } = preflight_bench_setup(usb, wavegen, scope, allow_discovery, targets);

    if wavegen_preflight_err.is_some() || scope_preflight_err.is_some() {
        let wavegen_detail = wavegen_preflight_err
            .as_ref()
            .map(|state| format!("{state:?}"))
            .unwrap_or_default();
        let scope_detail = scope_preflight_err
            .as_ref()
            .map(|state| format!("{state:?}"))
            .unwrap_or_default();
        let wavegen_setup = if !targets.includes_wavegen() {
            InstrumentSetupState::Idle
        } else if let Some(err) = wavegen_preflight_err {
            err
        } else {
            skipped_for_peer_failure(
                InstrumentKind::WaveformGenerator,
                InstrumentKind::Oscilloscope,
                scope_detail,
            )
        };
        let scope_setup = if !targets.includes_scope() {
            InstrumentSetupState::Idle
        } else if let Some(err) = scope_preflight_err {
            err
        } else {
            skipped_for_peer_failure(
                InstrumentKind::Oscilloscope,
                InstrumentKind::WaveformGenerator,
                wavegen_detail,
            )
        };
        return AtomicSetupResult {
            wavegen_setup,
            scope_setup,
            wavegen_snapshot: wavegen_before,
            scope_snapshot: scope_before,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
        };
    }

    let mut scope_setup = InstrumentSetupState::Idle;
    let mut scope_snapshot: Option<InstrumentSnapshot> = None;
    if targets.includes_scope() {
        let outcome = match (scope_before.take(), scope.link_mut()) {
            (Some(before), Some(link)) => {
                Some(apply_scope_preset_with_before(link, &preset.scope, before))
            }
            _ => None,
        };
        let Some(outcome) = outcome else {
            scope_setup = missing_preflight_snapshot(InstrumentKind::Oscilloscope);
            let wavegen_setup = if targets.includes_wavegen() {
                skipped_for_peer_failure(
                    InstrumentKind::WaveformGenerator,
                    InstrumentKind::Oscilloscope,
                    format!("{scope_setup:?}"),
                )
            } else {
                InstrumentSetupState::Idle
            };
            return AtomicSetupResult {
                wavegen_setup,
                scope_setup,
                wavegen_snapshot: wavegen_before,
                scope_snapshot,
                applied_targets: BenchInstrumentTargets::None,
                applied_preset: None,
            };
        };
        let dropped = scope.drop_link_after_failed_setup(&outcome.setup, &outcome.snapshot);
        scope_setup = outcome.setup;
        scope_snapshot = if dropped { None } else { outcome.snapshot };
        if !matches!(scope_setup, InstrumentSetupState::Staged { .. }) {
            let wavegen_setup = if targets.includes_wavegen() {
                skipped_for_peer_failure(
                    InstrumentKind::WaveformGenerator,
                    InstrumentKind::Oscilloscope,
                    format!("{scope_setup:?}"),
                )
            } else {
                InstrumentSetupState::Idle
            };
            return AtomicSetupResult {
                wavegen_setup,
                scope_setup,
                wavegen_snapshot: wavegen_before,
                scope_snapshot,
                applied_targets: BenchInstrumentTargets::None,
                applied_preset: None,
            };
        }
    }

    let mut wavegen_setup = InstrumentSetupState::Idle;
    let mut wavegen_snapshot: Option<InstrumentSnapshot> = None;
    if targets.includes_wavegen() {
        let outcome = match (wavegen_before.take(), wavegen.link_mut()) {
            (Some(before), Some(link)) => Some(apply_wavegen_preset_with_before(
                link,
                &preset.wavegen,
                wavegen_mode,
                before,
            )),
            _ => None,
        };
        if let Some(outcome) = outcome {
            let dropped = wavegen.drop_link_after_failed_setup(&outcome.setup, &outcome.snapshot);
            wavegen_setup = outcome.setup;
            wavegen_snapshot = if dropped { None } else { outcome.snapshot };
        } else {
            wavegen_setup = missing_preflight_snapshot(InstrumentKind::WaveformGenerator);
        }
    }

    let wavegen_ok = !targets.includes_wavegen()
        || matches!(
            (&wavegen_mode, &wavegen_setup),
            (
                WavegenOutputMode::StagedOff,
                InstrumentSetupState::Staged { .. }
            ) | (
                WavegenOutputMode::ArmedOn { .. },
                InstrumentSetupState::Armed { .. }
            )
        );
    let scope_ok =
        !targets.includes_scope() || matches!(scope_setup, InstrumentSetupState::Staged { .. });
    let (applied_targets, applied_preset) = if wavegen_ok && scope_ok {
        (targets, Some(preset))
    } else {
        (BenchInstrumentTargets::None, None)
    };
    AtomicSetupResult {
        wavegen_setup,
        scope_setup,
        wavegen_snapshot,
        scope_snapshot,
        applied_targets,
        applied_preset,
    }
}
