use std::collections::BTreeSet;

use crate::bench::display::{OperationOutcome, failed_display_change, run_display_change};
use crate::bench::failure::{
    BenchFailure, communication_failure, ensure_period, failed_setup_state, join_sentences,
    rejected_command_failure,
};
use crate::bench::setup::SetupOutcome;
use crate::instrument::{
    CapturedDisplaySettings, InstrumentDisplayState, InstrumentKind, InstrumentSetupState,
    now_unix_ms,
};
use crate::scpi::attributes::{
    AttributeId, InstrumentSnapshot, InstrumentValue, WavegenAttribute, format_attribute_value,
    verify_unchanged_except,
};
use crate::scpi::format::format_scpi_number;
use crate::scpi::link::{InstrumentLink, blanket_snapshot};

pub const MAX_WAVEGEN_VPP_INTO_50OHM: f64 = 10.0;
pub const MIN_WAVEGEN_VPP_INTO_50OHM: f64 = 0.001;
const WAVEGEN_TRANSIT_AMPLITUDE_VPP: f64 = 0.01;
pub const MAX_WAVEGEN_DC_OFFSET_V: f64 = 5.0;
pub const MIN_WAVEGEN_FREQUENCY_HZ: f64 = 1e-6;
pub const MAX_WAVEGEN_FREQUENCY_HZ: f64 = 30_000_000.0;
pub const DEFAULT_WAVEGEN_FREQUENCY_HZ: f64 = 0.5;
pub const DEFAULT_WAVEGEN_AMPLITUDE_VPP: f64 = 0.36;
pub const DEFAULT_WAVEGEN_OFFSET_V: f64 = 0.18;
pub const DEFAULT_WAVEGEN_PHASE_DEG: f64 = 0.0;
pub const DEFAULT_WAVEGEN_SYNC: bool = true;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WaveformFunction {
    #[default]
    Sine,
    Square,
    Ramp,
    Pulse,
    Noise,
    Dc,
}

impl WaveformFunction {
    pub const ALL: [Self; 6] = [
        Self::Sine,
        Self::Square,
        Self::Ramp,
        Self::Pulse,
        Self::Noise,
        Self::Dc,
    ];

    pub fn scpi_name(self) -> &'static str {
        match self {
            Self::Sine => "SINusoid",
            Self::Square => "SQUare",
            Self::Ramp => "RAMP",
            Self::Pulse => "PULSe",
            Self::Noise => "NOISe",
            Self::Dc => "DC",
        }
    }

    pub fn config_value(self) -> &'static str {
        match self {
            Self::Sine => "sine",
            Self::Square => "square",
            Self::Ramp => "ramp",
            Self::Pulse => "pulse",
            Self::Noise => "noise",
            Self::Dc => "dc",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sine => "Sine",
            Self::Square => "Square",
            Self::Ramp => "Ramp",
            Self::Pulse => "Pulse",
            Self::Noise => "Noise",
            Self::Dc => "DC",
        }
    }

    pub fn supports_phase(self) -> bool {
        matches!(self, Self::Sine | Self::Square | Self::Ramp | Self::Pulse)
    }

    pub fn uses_frequency_and_amplitude(self) -> bool {
        !matches!(self, Self::Dc)
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("sine")
            || trimmed.eq_ignore_ascii_case("sin")
            || trimmed.eq_ignore_ascii_case("sinusoid")
        {
            Some(Self::Sine)
        } else if trimmed.eq_ignore_ascii_case("square") || trimmed.eq_ignore_ascii_case("squ") {
            Some(Self::Square)
        } else if trimmed.eq_ignore_ascii_case("ramp") {
            Some(Self::Ramp)
        } else if trimmed.eq_ignore_ascii_case("pulse") || trimmed.eq_ignore_ascii_case("puls") {
            Some(Self::Pulse)
        } else if trimmed.eq_ignore_ascii_case("noise") || trimmed.eq_ignore_ascii_case("nois") {
            Some(Self::Noise)
        } else if trimmed.eq_ignore_ascii_case("dc") {
            Some(Self::Dc)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavegenPreset {
    pub waveform: WaveformFunction,
    pub frequency_hz: f64,
    pub amplitude_vpp: f64,
    pub offset_v: f64,
    pub phase_deg: f64,
    pub sync: bool,
}

impl Default for WavegenPreset {
    fn default() -> Self {
        Self {
            waveform: WaveformFunction::Sine,
            frequency_hz: DEFAULT_WAVEGEN_FREQUENCY_HZ,
            amplitude_vpp: DEFAULT_WAVEGEN_AMPLITUDE_VPP,
            offset_v: DEFAULT_WAVEGEN_OFFSET_V,
            phase_deg: DEFAULT_WAVEGEN_PHASE_DEG,
            sync: DEFAULT_WAVEGEN_SYNC,
        }
    }
}

impl WavegenPreset {
    pub fn validate(&self) -> Result<(), String> {
        if !self.frequency_hz.is_finite()
            || !self.amplitude_vpp.is_finite()
            || !self.offset_v.is_finite()
            || !self.phase_deg.is_finite()
        {
            return Err(
                "Waveform generator settings must be finite numbers. Check the wavegen fields in Settings, then apply the preset again."
                    .into(),
            );
        }
        if !(-360.0..=360.0).contains(&self.phase_deg) {
            return Err(
                "Waveform phase must be between -360° and 360°. Set a phase in that range in Settings, then apply the preset again."
                    .into(),
            );
        }
        if self.offset_v.abs() > MAX_WAVEGEN_DC_OFFSET_V + 1e-9 {
            return Err(if self.waveform == WaveformFunction::Dc {
                format!(
                    "DC offset must be within ±{MAX_WAVEGEN_DC_OFFSET_V} V into 50 Ω. Reduce the offset in Settings, then apply the preset again."
                )
            } else {
                format!(
                    "Waveform offset must be within ±{MAX_WAVEGEN_DC_OFFSET_V} V into 50 Ω. Reduce the offset in Settings, then apply the preset again."
                )
            });
        }
        if self.waveform == WaveformFunction::Dc {
            return Ok(());
        }
        if self.frequency_hz < MIN_WAVEGEN_FREQUENCY_HZ
            || self.frequency_hz > MAX_WAVEGEN_FREQUENCY_HZ
        {
            return Err(format!(
                "Waveform frequency must be between {} Hz and {} Hz. Set a frequency in that range in Settings, then apply the preset again.",
                format_scpi_number(MIN_WAVEGEN_FREQUENCY_HZ),
                format_scpi_number(MAX_WAVEGEN_FREQUENCY_HZ),
            ));
        }
        if self.amplitude_vpp < MIN_WAVEGEN_VPP_INTO_50OHM {
            return Err(format!(
                "Waveform amplitude must be at least {MIN_WAVEGEN_VPP_INTO_50OHM} Vpp into 50 Ω. Increase the amplitude in Settings, then apply the preset again."
            ));
        }
        let limit = MAX_WAVEGEN_VPP_INTO_50OHM - 2.0 * self.offset_v.abs();
        if self.amplitude_vpp > limit + 1e-9 {
            return Err(format!(
                "Amplitude {} Vpp exceeds the 33521A limit {:.3} Vpp for offset {} V into 50 Ω. Lower the amplitude or reduce the offset in Settings, then apply the preset again.",
                format_scpi_number(self.amplitude_vpp),
                limit.max(0.0),
                format_scpi_number(self.offset_v),
            ));
        }
        Ok(())
    }

    pub fn summary(&self) -> String {
        if self.waveform == WaveformFunction::Dc {
            format!("DC {} V", format_scpi_number(self.offset_v))
        } else {
            format!(
                "{} {} Hz, {} Vpp, {} V",
                self.waveform.label(),
                format_scpi_number(self.frequency_hz),
                format_scpi_number(self.amplitude_vpp),
                format_scpi_number(self.offset_v),
            )
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavegenOutputMode {
    StagedOff,
    ArmedOn { sync: bool },
}

pub fn build_wavegen_parameter_commands(preset: &WavegenPreset) -> Result<Vec<String>, String> {
    preset.validate()?;
    let mut commands = vec![
        "*CLS".to_owned(),
        "OUTPut:SYNC OFF".to_owned(),
        "OUTPut OFF".to_owned(),
        "VOLTage:UNIT VPP".to_owned(),
    ];
    let transit_amplitude_vpp = if preset.waveform == WaveformFunction::Dc {
        WAVEGEN_TRANSIT_AMPLITUDE_VPP
    } else {
        preset.amplitude_vpp.min(WAVEGEN_TRANSIT_AMPLITUDE_VPP)
    };
    commands.push(format!(
        "VOLTage {}",
        format_scpi_number(transit_amplitude_vpp)
    ));
    commands.push("*CLS".to_owned());
    if preset.waveform == WaveformFunction::Dc {
        commands.push("FUNCtion DC".to_owned());
        commands.push(format!(
            "VOLTage:OFFSet {}",
            format_scpi_number(preset.offset_v)
        ));
    } else {
        commands.push(format!("FUNCtion {}", preset.waveform.scpi_name()));
        commands.push(format!(
            "FREQuency {}",
            format_scpi_number(preset.frequency_hz)
        ));
        commands.push(format!(
            "VOLTage:OFFSet {}",
            format_scpi_number(preset.offset_v)
        ));
        commands.push(format!(
            "VOLTage {}",
            format_scpi_number(preset.amplitude_vpp)
        ));
    }
    if preset.waveform.supports_phase() {
        commands.push(format!("PHASe {}", format_scpi_number(preset.phase_deg)));
    }
    Ok(commands)
}

pub fn build_wavegen_activation_commands(sync: bool) -> Vec<String> {
    vec![
        "OUTPut ON".to_owned(),
        if sync {
            "OUTPut:SYNC ON".to_owned()
        } else {
            "OUTPut:SYNC OFF".to_owned()
        },
    ]
}

#[cfg(test)]
pub fn build_wavegen_commands(
    preset: &WavegenPreset,
    mode: WavegenOutputMode,
) -> Result<Vec<String>, String> {
    let mut commands = build_wavegen_parameter_commands(preset)?;
    match mode {
        WavegenOutputMode::StagedOff => {}
        WavegenOutputMode::ArmedOn { sync } => {
            commands.extend(build_wavegen_activation_commands(sync));
        }
    }
    Ok(commands)
}

pub(crate) fn apply_wavegen_displays(
    link: &mut dyn InstrumentLink,
    displays_on: bool,
    captured_display: &mut CapturedDisplaySettings,
) -> OperationOutcome {
    if displays_on {
        let targets: Vec<(AttributeId, InstrumentValue)> = captured_display
            .wavegen_display_on
            .map(|display_on| {
                vec![(
                    AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn),
                    InstrumentValue::Bool(display_on),
                )]
            })
            .unwrap_or_default();
        return match run_display_change(link, InstrumentKind::WaveformGenerator, &targets) {
            Ok((_, after)) => {
                captured_display.wavegen_display_on = None;
                OperationOutcome {
                    display: InstrumentDisplayState::Unknown,
                    snapshot: Some(after),
                }
            }
            Err(error) => failed_display_change(error),
        };
    }
    let targets = vec![(
        AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn),
        InstrumentValue::Bool(false),
    )];
    match run_display_change(link, InstrumentKind::WaveformGenerator, &targets) {
        Ok((before, after)) => {
            captured_display.capture_wavegen_display(&before);
            OperationOutcome {
                display: InstrumentDisplayState::DarkConfirmed,
                snapshot: Some(after),
            }
        }
        Err(error) => {
            if let Some(before) = &error.before {
                captured_display.capture_wavegen_display(before);
            }
            failed_display_change(error)
        }
    }
}
pub(crate) fn error_queue_is_clean(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "0" || trimmed == "+0" || trimmed.starts_with("+0,") || trimmed.starts_with("0,")
}

pub(crate) fn verify_wavegen_snapshot(
    before: &InstrumentSnapshot,
    after: &InstrumentSnapshot,
    preset: &WavegenPreset,
    expected_output: bool,
    expected_sync: bool,
) -> Result<(), BenchFailure> {
    let allowed_changed = BTreeSet::from([
        AttributeId::WaveformGenerator(WavegenAttribute::Function),
        AttributeId::WaveformGenerator(WavegenAttribute::FrequencyHz),
        AttributeId::WaveformGenerator(WavegenAttribute::VoltageVpp),
        AttributeId::WaveformGenerator(WavegenAttribute::OffsetV),
        AttributeId::WaveformGenerator(WavegenAttribute::PhaseDeg),
        AttributeId::WaveformGenerator(WavegenAttribute::OutputOn),
        AttributeId::WaveformGenerator(WavegenAttribute::SyncOn),
        AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue),
    ]);
    if let Err(changed) = verify_unchanged_except(before, after, &allowed_changed) {
        return Err(BenchFailure::for_instrument(
            InstrumentKind::WaveformGenerator,
            "verify preset",
            "The waveform generator changed another instrument setting while applying the preset.",
            "Check the instrument front panel, then apply the preset again.",
            format!("unexpected changed attributes: {changed:?}"),
        ));
    }
    let mut mismatched_fields: Vec<&'static str> = Vec::new();
    let mut mismatch_details: Vec<String> = Vec::new();
    let mut record_mismatch =
        |field: &'static str, expected: String, actual: Option<&InstrumentValue>| {
            mismatched_fields.push(field);
            mismatch_details.push(format!(
                "{field} expected={expected} actual={}",
                actual
                    .map(format_attribute_value)
                    .unwrap_or_else(|| "missing".to_owned())
            ));
        };
    match after.get(&AttributeId::WaveformGenerator(WavegenAttribute::Function)) {
        Some(InstrumentValue::Text(raw))
            if WaveformFunction::parse(raw) == Some(preset.waveform) => {}
        actual => record_mismatch("function", preset.waveform.scpi_name().to_owned(), actual),
    }
    if preset.waveform.uses_frequency_and_amplitude() {
        let freq_tol = 1e-9_f64.max(preset.frequency_hz * 0.001);
        match after.get(&AttributeId::WaveformGenerator(
            WavegenAttribute::FrequencyHz,
        )) {
            Some(InstrumentValue::F64(actual))
                if (actual - preset.frequency_hz).abs() <= freq_tol => {}
            actual => record_mismatch("frequency", preset.frequency_hz.to_string(), actual),
        }
        let amplitude_tol = 1e-6_f64.max(preset.amplitude_vpp * 0.005);
        match after.get(&AttributeId::WaveformGenerator(
            WavegenAttribute::VoltageVpp,
        )) {
            Some(InstrumentValue::F64(actual))
                if (actual - preset.amplitude_vpp).abs() <= amplitude_tol => {}
            actual => record_mismatch("amplitude", preset.amplitude_vpp.to_string(), actual),
        }
    }
    let offset_tol = 1e-6_f64.max(preset.offset_v.abs() * 0.005);
    match after.get(&AttributeId::WaveformGenerator(WavegenAttribute::OffsetV)) {
        Some(InstrumentValue::F64(actual)) if (actual - preset.offset_v).abs() <= offset_tol => {}
        actual => record_mismatch("offset", preset.offset_v.to_string(), actual),
    }
    if preset.waveform.supports_phase() {
        match after.get(&AttributeId::WaveformGenerator(WavegenAttribute::PhaseDeg)) {
            Some(InstrumentValue::F64(actual)) if (actual - preset.phase_deg).abs() <= 0.1 => {}
            actual => record_mismatch("phase", preset.phase_deg.to_string(), actual),
        }
    }
    if after.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn))
        != Some(&InstrumentValue::Bool(expected_output))
    {
        record_mismatch(
            "output state",
            expected_output.to_string(),
            after.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn)),
        );
    }
    if after.get(&AttributeId::WaveformGenerator(WavegenAttribute::SyncOn))
        != Some(&InstrumentValue::Bool(expected_sync))
    {
        record_mismatch(
            "sync state",
            expected_sync.to_string(),
            after.get(&AttributeId::WaveformGenerator(WavegenAttribute::SyncOn)),
        );
    }
    let error_queue_detail = match after.get(&AttributeId::WaveformGenerator(
        WavegenAttribute::ErrorQueue,
    )) {
        Some(InstrumentValue::Text(error_text)) if error_queue_is_clean(error_text) => None,
        Some(InstrumentValue::Text(error_text)) => {
            Some(format!("instrument error queue reported: {error_text}"))
        }
        other => Some(format!(
            "instrument error queue unavailable: {}",
            other
                .map(format_attribute_value)
                .unwrap_or_else(|| "missing".to_owned())
        )),
    };
    if let Some(mut detail) = error_queue_detail {
        if !mismatch_details.is_empty() {
            detail.push_str(" | readback mismatches: ");
            detail.push_str(&mismatch_details.join(", "));
        }
        return Err(BenchFailure::for_instrument(
            InstrumentKind::WaveformGenerator,
            "verify preset",
            "The waveform generator reported an error while applying the preset.",
            "Check its front panel voltage limits and output settings, then apply the preset again.",
            detail,
        ));
    }
    if let Some(field) = mismatched_fields.first() {
        let subject = if mismatched_fields.len() == 1 {
            format!("preset {field}")
        } else {
            "preset settings".to_owned()
        };
        return Err(BenchFailure::for_instrument(
            InstrumentKind::WaveformGenerator,
            "verify preset",
            format!("The waveform generator did not accept the {subject}."),
            "Check its front panel voltage limits and output settings, then apply the preset again.",
            format!("readback mismatches: {}", mismatch_details.join(", ")),
        ));
    }
    Ok(())
}

pub(crate) fn rollback_wavegen_activation(
    link: &mut dyn InstrumentLink,
) -> Option<InstrumentSnapshot> {
    if let Err(error) = link.write("OUTPut:SYNC OFF") {
        eprintln!("waveform generator rollback write OUTPut:SYNC OFF failed: {error}");
    }
    if let Err(error) = link.write("OUTPut OFF") {
        eprintln!("waveform generator rollback write OUTPut OFF failed: {error}");
    }
    if let Err(error) = link.write("*CLS") {
        eprintln!("waveform generator rollback write *CLS failed: {error}");
    }
    blanket_snapshot(link, InstrumentKind::WaveformGenerator).ok()
}

pub(crate) fn activation_failure_outcome(
    message: String,
    rollback_snapshot: Option<InstrumentSnapshot>,
) -> SetupOutcome {
    let mut problems: Vec<String> = Vec::new();
    match &rollback_snapshot {
        None => problems.push(
            "The waveform generator link was lost while turning the output off. Reconnect its USB cable and check power before retrying."
                .to_owned(),
        ),
        Some(snapshot) => {
            if snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn))
                != Some(&InstrumentValue::Bool(false))
            {
                problems.push(
                    "The waveform generator output could not be confirmed off. Turn it off from the front panel before retrying."
                        .to_owned(),
                );
            }
            if snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::SyncOn))
                != Some(&InstrumentValue::Bool(false))
            {
                problems.push(
                    "Waveform generator sync could not be confirmed off. Check the instrument front panel before retrying."
                        .to_owned(),
                );
            }
            match snapshot.get(&AttributeId::WaveformGenerator(
                WavegenAttribute::ErrorQueue,
            )) {
                Some(InstrumentValue::Text(error_text)) if error_queue_is_clean(error_text) => {}
                Some(InstrumentValue::Text(_)) => problems.push(
                    "The waveform generator still reported an error after rollback. Clear the error on its front panel before retrying."
                        .to_owned(),
                ),
                _ => problems.push(
                    "The waveform generator error status could not be verified after rollback. Check its USB connection, then retry."
                        .to_owned(),
                ),
            }
        }
    }
    let message = if problems.is_empty() {
        ensure_period(&message)
    } else {
        let mut parts = vec![message];
        parts.extend(problems);
        join_sentences(parts)
    };
    SetupOutcome {
        setup: InstrumentSetupState::Failed {
            message,
            technical_detail: "waveform generator activation rollback verification failed"
                .to_owned(),
        },
        snapshot: rollback_snapshot,
    }
}

pub(crate) fn apply_wavegen_preset_with_before(
    link: &mut dyn InstrumentLink,
    preset: &WavegenPreset,
    mode: WavegenOutputMode,
    before: InstrumentSnapshot,
) -> SetupOutcome {
    let parameter_commands = match build_wavegen_parameter_commands(preset) {
        Ok(commands) => commands,
        Err(message) => {
            return SetupOutcome {
                setup: InstrumentSetupState::Failed {
                    technical_detail: message.clone(),
                    message,
                },
                snapshot: Some(before),
            };
        }
    };
    for command in &parameter_commands {
        if let Err(error) = link.write(command) {
            let failure = rejected_command_failure(
                InstrumentKind::WaveformGenerator,
                "apply preset",
                "The waveform generator rejected a command while applying the preset.",
                "Check its front panel voltage limits and output settings, then apply the preset again.",
                command,
                &error,
            );
            return SetupOutcome {
                setup: failed_setup_state(failure),
                snapshot: None,
            };
        }
    }
    let staged_after = match blanket_snapshot(link, InstrumentKind::WaveformGenerator) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let failure = communication_failure(
                InstrumentKind::WaveformGenerator,
                "apply preset",
                "The waveform generator stopped responding after applying the preset.",
                error.to_string(),
            );
            return SetupOutcome {
                setup: failed_setup_state(failure),
                snapshot: None,
            };
        }
    };
    if let Err(failure) = verify_wavegen_snapshot(&before, &staged_after, preset, false, false) {
        return SetupOutcome {
            setup: failed_setup_state(failure),
            snapshot: Some(staged_after),
        };
    }
    match mode {
        WavegenOutputMode::StagedOff => SetupOutcome {
            setup: InstrumentSetupState::Staged {
                applied_unix_ms: now_unix_ms(),
            },
            snapshot: Some(staged_after),
        },
        WavegenOutputMode::ArmedOn { sync } => {
            let activation_commands = build_wavegen_activation_commands(sync);
            for command in &activation_commands {
                if let Err(error) = link.write(command) {
                    let failure = rejected_command_failure(
                        InstrumentKind::WaveformGenerator,
                        "arm output",
                        "The waveform generator could not arm the output for recording.",
                        "Check its front panel voltage limits and output settings, then start recording again.",
                        command,
                        &error,
                    );
                    let message = failure.user_message();
                    failure.log();
                    let rollback = rollback_wavegen_activation(link);
                    return activation_failure_outcome(message, rollback);
                }
            }
            let armed_after = match blanket_snapshot(link, InstrumentKind::WaveformGenerator) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    let failure = communication_failure(
                        InstrumentKind::WaveformGenerator,
                        "arm output",
                        "The waveform generator stopped responding while arming the output.",
                        error.to_string(),
                    );
                    let message = failure.user_message();
                    failure.log();
                    let rollback = rollback_wavegen_activation(link);
                    return activation_failure_outcome(message, rollback);
                }
            };
            if let Err(failure) =
                verify_wavegen_snapshot(&staged_after, &armed_after, preset, true, sync)
            {
                let message = failure.user_message();
                failure.log();
                let rollback = rollback_wavegen_activation(link);
                return activation_failure_outcome(message, rollback);
            }
            SetupOutcome {
                setup: InstrumentSetupState::Armed {
                    applied_unix_ms: now_unix_ms(),
                },
                snapshot: Some(armed_after),
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn apply_wavegen_preset(
    link: &mut dyn InstrumentLink,
    preset: &WavegenPreset,
    mode: WavegenOutputMode,
) -> SetupOutcome {
    use crate::bench::setup::preflight_instrument;
    match preflight_instrument(link, InstrumentKind::WaveformGenerator) {
        Ok(before) => apply_wavegen_preset_with_before(link, preset, mode, before),
        Err(setup) => SetupOutcome {
            setup,
            snapshot: None,
        },
    }
}
