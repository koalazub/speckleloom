use crate::bench::failure::join_sentences;
use crate::bench::status::{BenchInstrumentTargets, BenchInstrumentsUpdate};
use crate::instrument::{InstrumentDisplayState, InstrumentKind, InstrumentSetupState};
use crate::preset::{BenchPreset, scope_preset_approx_eq, wavegen_preset_approx_eq};

fn display_gate_blocker(kind: InstrumentKind, state: &InstrumentDisplayState) -> Option<String> {
    match state {
        InstrumentDisplayState::DarkConfirmed | InstrumentDisplayState::BlankedConfirmed => None,
        InstrumentDisplayState::Unknown => Some(format!(
            "The {} display has not been verified dark or blanked. Start recording again so Capture can darken it, confirm it, and retry.",
            kind.name()
        )),
        InstrumentDisplayState::Unreachable => Some(format!(
            "The {} was not found on USB for display darkening. Check its USB cable and power, then choose Recheck USB.",
            kind.name()
        )),
        InstrumentDisplayState::Failed { .. } => Some(format!(
            "The {} display could not be darkened. Check the Bench and Piezo status, fix the problem shown there, then start recording again to retry.",
            kind.name()
        )),
    }
}

fn display_gate_error(update: &BenchInstrumentsUpdate, minimum_generation: u64) -> String {
    let mut blockers = Vec::new();
    if update.display_generation < minimum_generation {
        blockers.push(
            "The bench display darkening confirmation is out of date. Start recording again to refresh it."
                .to_owned(),
        );
    }
    if update.wavegen_display != InstrumentDisplayState::DarkConfirmed
        && let Some(blocker) =
            display_gate_blocker(InstrumentKind::WaveformGenerator, &update.wavegen_display)
    {
        blockers.push(blocker);
    }
    if update.scope_display != InstrumentDisplayState::BlankedConfirmed
        && let Some(blocker) =
            display_gate_blocker(InstrumentKind::Oscilloscope, &update.scope_display)
    {
        blockers.push(blocker);
    }
    if blockers.is_empty() {
        blockers.push(
            "The bench displays are not ready for recording. Start recording again to darken and verify them."
                .to_owned(),
        );
    }
    join_sentences(blockers)
}

fn setup_gate_blocker(
    kind: InstrumentKind,
    expected_armed: bool,
    state: &InstrumentSetupState,
) -> Option<String> {
    let expected_ready = match (kind, state) {
        (InstrumentKind::WaveformGenerator, InstrumentSetupState::Armed { .. })
            if expected_armed =>
        {
            true
        }
        (InstrumentKind::WaveformGenerator, _) if !expected_armed => {
            matches!(
                state,
                InstrumentSetupState::Armed { .. } | InstrumentSetupState::Staged { .. }
            )
        }
        (InstrumentKind::Oscilloscope, InstrumentSetupState::Staged { .. }) => true,
        _ => false,
    };
    if expected_ready {
        return None;
    }
    let preset_action = match kind {
        InstrumentKind::WaveformGenerator => "Apply Wavegen Settings",
        InstrumentKind::Oscilloscope => "Apply Scope Settings",
    };
    let blocker = match state {
        InstrumentSetupState::Failed { .. } => format!(
            "The {} setup failed. Open Bench and Piezo to see what failed, fix it, then choose {} again and retry.",
            kind.name(),
            preset_action
        ),
        InstrumentSetupState::Unreachable => format!(
            "The {} was not found on USB. Check its USB cable and power, then choose {} again and retry.",
            kind.name(),
            preset_action
        ),
        InstrumentSetupState::Idle => format!(
            "The {} preset has not been applied. Choose {}, then start recording to retry.",
            kind.name(),
            preset_action
        ),
        InstrumentSetupState::Staged { .. } if kind == InstrumentKind::WaveformGenerator => {
            "The waveform generator output is staged with output off. Start recording from the Record control so Capture arms the output, then retry."
                .to_owned()
        }
        InstrumentSetupState::Staged { .. } | InstrumentSetupState::Armed { .. } => format!(
            "The {} settings are not ready for recording. Choose {}, then start recording again to retry.",
            kind.name(),
            preset_action
        ),
    };
    Some(blocker)
}

pub fn recording_display_gate(
    required: bool,
    update: &BenchInstrumentsUpdate,
) -> Result<(), String> {
    recording_display_gate_for_generation(required, 0, update)
}

pub fn recording_display_gate_for_generation(
    required: bool,
    minimum_generation: u64,
    update: &BenchInstrumentsUpdate,
) -> Result<(), String> {
    if !required {
        return Ok(());
    }
    if update.display_generation >= minimum_generation
        && update.wavegen_display == InstrumentDisplayState::DarkConfirmed
        && update.scope_display == InstrumentDisplayState::BlankedConfirmed
    {
        Ok(())
    } else {
        Err(display_gate_error(update, minimum_generation))
    }
}

pub fn recording_setup_gate(
    targets: BenchInstrumentTargets,
    expected_generation: u64,
    expected_preset: &BenchPreset,
    update: &BenchInstrumentsUpdate,
) -> Result<(), String> {
    if targets.is_empty() {
        return Ok(());
    }
    let mut blockers = Vec::new();
    let applied_current = update.setup_generation >= expected_generation
        && update.applied_targets == targets
        && update.applied_preset.is_some();
    if targets.includes_wavegen() {
        if let Some(blocker) = setup_gate_blocker(
            InstrumentKind::WaveformGenerator,
            true,
            &update.wavegen_setup,
        ) {
            blockers.push(blocker);
        } else if update.applied_preset.as_ref().is_some_and(|applied| {
            !wavegen_preset_approx_eq(&applied.wavegen, &expected_preset.wavegen)
        }) {
            blockers.push(
                "The waveform generator preset changed after setup. Apply Wavegen Settings again, then start recording."
                    .to_owned(),
            );
        }
    }
    if targets.includes_scope() {
        if let Some(blocker) =
            setup_gate_blocker(InstrumentKind::Oscilloscope, false, &update.scope_setup)
        {
            blockers.push(blocker);
        } else if update
            .applied_preset
            .as_ref()
            .is_some_and(|applied| !scope_preset_approx_eq(&applied.scope, &expected_preset.scope))
        {
            blockers.push(
                "The oscilloscope preset changed after setup. Apply Scope Settings again, then start recording."
                    .to_owned(),
            );
        }
    }
    if blockers.is_empty() && !applied_current {
        blockers.push(
            "The bench presets have not been applied for this recording. Apply the presets again, then start recording."
                .to_owned(),
        );
    }
    if blockers.is_empty() {
        Ok(())
    } else {
        Err(join_sentences(blockers))
    }
}
