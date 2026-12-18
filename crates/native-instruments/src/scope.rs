use std::collections::BTreeSet;

use crate::bench::display::{OperationOutcome, failed_display_change, run_display_change};
use crate::bench::failure::{
    BenchFailure, append_bench_log, communication_failure, failed_setup_state,
    rejected_command_failure,
};
use crate::bench::setup::SetupOutcome;
use crate::instrument::{
    CapturedDisplaySettings, InstrumentDisplayState, InstrumentKind, InstrumentSetupState,
    now_unix_ms,
};
use crate::scpi::attributes::{
    AttributeId, InstrumentSnapshot, InstrumentValue, ScopeAttribute, format_attribute_value,
    verify_unchanged_except,
};
use crate::scpi::format::format_scpi_number;
use crate::scpi::link::{InstrumentLink, blanket_snapshot, verify_link_identity};

pub const MIN_SCOPE_CH4_SCALE_V_PER_DIV: f64 = 0.001;
pub const MAX_SCOPE_CH4_SCALE_V_PER_DIV: f64 = 10.0;
pub const MIN_SCOPE_TIMEBASE_S_PER_DIV: f64 = 2e-9;
pub const MAX_SCOPE_TIMEBASE_S_PER_DIV: f64 = 50.0;
pub const DEFAULT_SCOPE_CH4_SCALE_V_PER_DIV: f64 = 0.2;
pub const DEFAULT_SCOPE_TIMEBASE_S_PER_DIV: f64 = 0.5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScopeChannel {
    One,
    Two,
    Three,
    #[default]
    Four,
}

impl ScopeChannel {
    pub const ALL: [Self; 4] = [Self::One, Self::Two, Self::Three, Self::Four];

    pub fn number(self) -> u8 {
        match self {
            Self::One => 1,
            Self::Two => 2,
            Self::Three => 3,
            Self::Four => 4,
        }
    }

    pub fn from_number(number: u8) -> Option<Self> {
        match number {
            1 => Some(Self::One),
            2 => Some(Self::Two),
            3 => Some(Self::Three),
            4 => Some(Self::Four),
            _ => None,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let digits = trimmed
            .strip_prefix("CH")
            .or_else(|| trimmed.strip_prefix("ch"))
            .or_else(|| trimmed.strip_prefix("Ch"))
            .unwrap_or(trimmed);
        digits.parse::<u8>().ok().and_then(Self::from_number)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::One => "CH1",
            Self::Two => "CH2",
            Self::Three => "CH3",
            Self::Four => "CH4",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScopePreset {
    pub ch4_scale_v_per_div: f64,
    pub timebase_scale_s_per_div: f64,
}

impl Default for ScopePreset {
    fn default() -> Self {
        Self {
            ch4_scale_v_per_div: DEFAULT_SCOPE_CH4_SCALE_V_PER_DIV,
            timebase_scale_s_per_div: DEFAULT_SCOPE_TIMEBASE_S_PER_DIV,
        }
    }
}

impl ScopePreset {
    pub fn validate(&self) -> Result<(), String> {
        if !self.ch4_scale_v_per_div.is_finite()
            || self.ch4_scale_v_per_div < MIN_SCOPE_CH4_SCALE_V_PER_DIV
            || self.ch4_scale_v_per_div > MAX_SCOPE_CH4_SCALE_V_PER_DIV
        {
            return Err(format!(
                "Oscilloscope CH4 scale must be between {} and {} V/div. Set a scale in that range in Settings, then apply the preset again.",
                format_scpi_number(MIN_SCOPE_CH4_SCALE_V_PER_DIV),
                format_scpi_number(MAX_SCOPE_CH4_SCALE_V_PER_DIV),
            ));
        }
        if !self.timebase_scale_s_per_div.is_finite()
            || self.timebase_scale_s_per_div < MIN_SCOPE_TIMEBASE_S_PER_DIV
            || self.timebase_scale_s_per_div > MAX_SCOPE_TIMEBASE_S_PER_DIV
        {
            return Err(format!(
                "Oscilloscope timebase scale must be between {} and {} s/div. Set a timebase in that range in Settings, then apply the preset again.",
                format_scpi_number(MIN_SCOPE_TIMEBASE_S_PER_DIV),
                format_scpi_number(MAX_SCOPE_TIMEBASE_S_PER_DIV),
            ));
        }
        Ok(())
    }

    pub fn summary(&self) -> String {
        format!(
            "CH4 {} V/div, {} s/div",
            format_scpi_number(self.ch4_scale_v_per_div),
            format_scpi_number(self.timebase_scale_s_per_div),
        )
    }
}

pub fn build_scope_commands(preset: &ScopePreset) -> Result<Vec<String>, String> {
    preset.validate()?;
    Ok(vec![
        format!(
            ":CHANnel4:SCALe {}",
            format_scpi_number(preset.ch4_scale_v_per_div)
        ),
        format!(
            ":TIMebase:SCALe {}",
            format_scpi_number(preset.timebase_scale_s_per_div)
        ),
    ])
}

pub(crate) fn apply_scope_displays(
    link: &mut dyn InstrumentLink,
    displays_on: bool,
    captured: &mut CapturedDisplaySettings,
) -> OperationOutcome {
    if displays_on {
        let mut targets: Vec<(AttributeId, InstrumentValue)> = Vec::new();
        if let Some(intensity) = captured.scope_waveform_intensity {
            targets.push((
                AttributeId::Oscilloscope(ScopeAttribute::WaveformIntensity),
                InstrumentValue::U64(intensity),
            ));
        }
        if let Some(labels_on) = captured.scope_labels_on {
            targets.push((
                AttributeId::Oscilloscope(ScopeAttribute::LabelsOn),
                InstrumentValue::Bool(labels_on),
            ));
        }
        if let Some(ch4_display_on) = captured.scope_ch4_display_on {
            targets.push((
                AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn),
                InstrumentValue::Bool(ch4_display_on),
            ));
        }
        return match run_display_change(link, InstrumentKind::Oscilloscope, &targets) {
            Ok((_, after)) => {
                captured.scope_waveform_intensity = None;
                captured.scope_labels_on = None;
                captured.scope_ch4_display_on = None;
                OperationOutcome {
                    display: InstrumentDisplayState::Unknown,
                    snapshot: Some(after),
                }
            }
            Err(error) => failed_display_change(error),
        };
    }
    let targets = vec![
        (
            AttributeId::Oscilloscope(ScopeAttribute::WaveformIntensity),
            InstrumentValue::U64(0),
        ),
        (
            AttributeId::Oscilloscope(ScopeAttribute::LabelsOn),
            InstrumentValue::Bool(false),
        ),
        (
            AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn),
            InstrumentValue::Bool(false),
        ),
    ];
    match run_display_change(link, InstrumentKind::Oscilloscope, &targets) {
        Ok((before, after)) => {
            captured.capture_scope_display_values(&before);
            OperationOutcome {
                display: InstrumentDisplayState::BlankedConfirmed,
                snapshot: Some(after),
            }
        }
        Err(error) => {
            if let Some(before) = &error.before {
                captured.capture_scope_display_values(before);
            }
            failed_display_change(error)
        }
    }
}
pub(crate) fn parse_measurement_voltage(label: &str, raw: &str) -> Result<f64, String> {
    let trimmed = raw.trim();
    let numeric = trimmed.strip_prefix('+').unwrap_or(trimmed);
    let value = match numeric.parse::<f64>() {
        Ok(value) => value,
        Err(error) => {
            return Err(format!(
                "invalid {label} measurement response {raw:?}: {error}"
            ));
        }
    };
    if !value.is_finite() || value.abs() > 1e30 {
        return Err(format!("{label} measurement is unavailable ({raw:?})"));
    }
    Ok(value)
}

pub(crate) fn lvdt_failure(
    channel: ScopeChannel,
    operation: &'static str,
    summary: String,
    technical_detail: String,
) -> BenchFailure {
    BenchFailure::for_instrument(
        InstrumentKind::Oscilloscope,
        operation,
        summary,
        format!(
            "Check that the {} probe is connected, the oscilloscope is powered, and its USB cable is seated, then retry the reading.",
            channel.label()
        ),
        technical_detail,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LvdtMeasurementError {
    pub(crate) failure: BenchFailure,
    pub(crate) link_failed: bool,
}

impl LvdtMeasurementError {
    fn rejected(failure: BenchFailure) -> Self {
        Self {
            failure,
            link_failed: false,
        }
    }

    fn link_failed(failure: BenchFailure) -> Self {
        Self {
            failure,
            link_failed: true,
        }
    }
}

pub(crate) fn measure_scope_lvdt(
    link: &mut dyn InstrumentLink,
    channel: ScopeChannel,
) -> Result<(f64, Option<f64>), LvdtMeasurementError> {
    let number = channel.number();
    let label = channel.label();
    if let Err(error) = verify_link_identity(link, InstrumentKind::Oscilloscope) {
        return Err(LvdtMeasurementError::link_failed(
            BenchFailure::for_instrument(
                InstrumentKind::Oscilloscope,
                "measure LVDT",
                "The oscilloscope could not be identified before reading the LVDT.",
                "Reconnect the oscilloscope and choose Recheck USB, then retry the reading.",
                error.to_string(),
            ),
        ));
    }
    let display_command = format!(":CHANnel{number}:DISPlay?");
    let display = match link.query(&display_command) {
        Ok(display) => display,
        Err(error) => {
            return Err(LvdtMeasurementError::link_failed(lvdt_failure(
                channel,
                "measure LVDT",
                format!(
                    "The oscilloscope did not respond while checking {label} for the LVDT reading."
                ),
                format!("query {display_command} failed: {error}"),
            )));
        }
    };
    if matches!(display.trim().to_ascii_uppercase().as_str(), "0" | "OFF") {
        return Err(LvdtMeasurementError::rejected(lvdt_failure(
            channel,
            "measure LVDT",
            format!("The oscilloscope {label} is switched off."),
            format!(
                "query {display_command} returned {display:?}; turn on {label} on the oscilloscope or choose another channel, then retry the LVDT reading."
            ),
        )));
    }
    let coupling_command = format!(":CHANnel{number}:COUPling?");
    let coupling = match link.query(&coupling_command) {
        Ok(coupling) => coupling,
        Err(error) => {
            return Err(LvdtMeasurementError::link_failed(lvdt_failure(
                channel,
                "measure LVDT",
                format!(
                    "The oscilloscope did not respond while checking {label} coupling for the LVDT reading."
                ),
                format!("query {coupling_command} failed: {error}"),
            )));
        }
    };
    if !coupling.trim().eq_ignore_ascii_case("DC") {
        return Err(LvdtMeasurementError::rejected(lvdt_failure(
            channel,
            "measure LVDT",
            format!("The oscilloscope {label} is not set to DC coupling."),
            format!(
                "query {coupling_command} returned {coupling:?}; set {label} to DC coupling on the oscilloscope, then retry the LVDT reading."
            ),
        )));
    }
    let running = link
        .query(":OPERegister:CONDition?")
        .ok()
        .and_then(|raw| raw.trim().trim_start_matches('+').parse::<u64>().ok())
        .map(|condition| condition & 0x08 != 0);
    let paused_for_measurement = if running == Some(true) {
        if let Err(error) = link.write(":STOP") {
            return Err(LvdtMeasurementError::link_failed(lvdt_failure(
                channel,
                "measure LVDT",
                "The oscilloscope could not pause acquisition for the LVDT reading.".to_owned(),
                format!("write :STOP failed: {error}"),
            )));
        }
        true
    } else {
        false
    };
    let measurement = (|| {
        let mean_command = format!(":MEASure:VAVerage? CHANnel{number}");
        let mean_raw = match link.query(&mean_command) {
            Ok(mean_raw) => mean_raw,
            Err(error) => {
                return Err(LvdtMeasurementError::link_failed(lvdt_failure(
                    channel,
                    "measure LVDT",
                    format!(
                        "The oscilloscope did not return an LVDT average voltage from {label}."
                    ),
                    format!("query {mean_command} failed: {error}"),
                )));
            }
        };
        let mean_voltage_v = match parse_measurement_voltage("LVDT average voltage", &mean_raw) {
            Ok(voltage) => voltage,
            Err(technical_detail) => {
                return Err(LvdtMeasurementError::link_failed(lvdt_failure(
                    channel,
                    "measure LVDT",
                    format!(
                        "The oscilloscope returned an invalid LVDT average voltage from {label}."
                    ),
                    technical_detail,
                )));
            }
        };
        let peak_command = format!(":MEASure:VPP? CHANnel{number}");
        let peak_to_peak_voltage_v = link
            .query(&peak_command)
            .ok()
            .and_then(|raw| parse_measurement_voltage("LVDT peak-to-peak voltage", &raw).ok());
        Ok((mean_voltage_v, peak_to_peak_voltage_v))
    })();
    if paused_for_measurement && let Err(error) = link.write(":RUN") {
        let line = format!(
            "bench warning | unix_ms={} | oscilloscope acquisition could not resume after LVDT measurement: {error}",
            now_unix_ms()
        );
        eprintln!("{line}");
        append_bench_log(&line);
        return Err(LvdtMeasurementError::link_failed(lvdt_failure(
            channel,
            "measure LVDT",
            "The oscilloscope could not resume acquisition after the LVDT reading.".to_owned(),
            format!("write :RUN failed: {error}"),
        )));
    }
    measurement
}

pub(crate) fn missing_scope_message(
    display: &InstrumentDisplayState,
    channel: ScopeChannel,
) -> String {
    match display {
        InstrumentDisplayState::Failed { message } => message.clone(),
        InstrumentDisplayState::Unreachable => {
            "The oscilloscope was not found on USB. Check the USB hub and scope power, then choose Recheck USB and retry the LVDT reading."
                .to_owned()
        }
        InstrumentDisplayState::Unknown
        | InstrumentDisplayState::DarkConfirmed
        | InstrumentDisplayState::BlankedConfirmed => {
            format!(
                "The oscilloscope {} measurement is unavailable. Apply the scope preset and check the {} probe, then retry the LVDT reading.",
                channel.label(),
                channel.label()
            )
        }
    }
}
pub(crate) fn apply_scope_preset_with_before(
    link: &mut dyn InstrumentLink,
    preset: &ScopePreset,
    before: InstrumentSnapshot,
) -> SetupOutcome {
    let commands = match build_scope_commands(preset) {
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
    for command in &commands {
        if let Err(error) = link.write(command) {
            let failure = rejected_command_failure(
                InstrumentKind::Oscilloscope,
                "apply preset",
                "The oscilloscope rejected a command while applying the preset.",
                "Check its front panel and USB connection, then apply the preset again.",
                command,
                &error,
            );
            return SetupOutcome {
                setup: failed_setup_state(failure),
                snapshot: None,
            };
        }
    }
    let after = match blanket_snapshot(link, InstrumentKind::Oscilloscope) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let failure = communication_failure(
                InstrumentKind::Oscilloscope,
                "apply preset",
                "The oscilloscope stopped responding after applying the preset.",
                error.to_string(),
            );
            return SetupOutcome {
                setup: failed_setup_state(failure),
                snapshot: None,
            };
        }
    };
    let allowed_changed = BTreeSet::from([
        AttributeId::Oscilloscope(ScopeAttribute::Ch4ScaleVPerDiv),
        AttributeId::Oscilloscope(ScopeAttribute::TimebaseSPerDiv),
    ]);
    if let Err(changed) = verify_unchanged_except(&before, &after, &allowed_changed) {
        let failure = BenchFailure::for_instrument(
            InstrumentKind::Oscilloscope,
            "verify preset",
            "The oscilloscope changed another instrument setting while applying the preset.",
            "Check the instrument front panel, then apply the preset again.",
            format!("unexpected changed attributes: {changed:?}"),
        );
        return SetupOutcome {
            setup: failed_setup_state(failure),
            snapshot: Some(after),
        };
    }
    let mut mismatched_fields: Vec<&'static str> = Vec::new();
    let mut mismatch_details: Vec<String> = Vec::new();
    let ch4_tol = 1e-6_f64.max(preset.ch4_scale_v_per_div * 0.02);
    match after.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4ScaleVPerDiv)) {
        Some(InstrumentValue::F64(actual))
            if (actual - preset.ch4_scale_v_per_div).abs() <= ch4_tol => {}
        actual => {
            mismatched_fields.push("channel 4 scale");
            mismatch_details.push(format!(
                "channel 4 scale expected={} actual={}",
                preset.ch4_scale_v_per_div,
                actual
                    .map(format_attribute_value)
                    .unwrap_or_else(|| "missing".to_owned())
            ));
        }
    }
    let tb_tol = 1e-12_f64.max(preset.timebase_scale_s_per_div * 0.02);
    match after.get(&AttributeId::Oscilloscope(ScopeAttribute::TimebaseSPerDiv)) {
        Some(InstrumentValue::F64(actual))
            if (actual - preset.timebase_scale_s_per_div).abs() <= tb_tol => {}
        actual => {
            mismatched_fields.push("timebase");
            mismatch_details.push(format!(
                "timebase expected={} actual={}",
                preset.timebase_scale_s_per_div,
                actual
                    .map(format_attribute_value)
                    .unwrap_or_else(|| "missing".to_owned())
            ));
        }
    }
    if let Some(field) = mismatched_fields.first() {
        let subject = if mismatched_fields.len() == 1 {
            format!("preset {field}")
        } else {
            "preset settings".to_owned()
        };
        let failure = BenchFailure::for_instrument(
            InstrumentKind::Oscilloscope,
            "verify preset",
            format!("The oscilloscope did not accept the {subject}."),
            "Check its front panel, then apply the preset again.",
            format!("readback mismatches: {}", mismatch_details.join(", ")),
        );
        return SetupOutcome {
            setup: failed_setup_state(failure),
            snapshot: Some(after),
        };
    }
    SetupOutcome {
        setup: InstrumentSetupState::Staged {
            applied_unix_ms: now_unix_ms(),
        },
        snapshot: Some(after),
    }
}
