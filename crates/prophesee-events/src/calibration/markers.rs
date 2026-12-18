use std::collections::BTreeMap;

use native_raw_evt3::EvidenceManifest;

pub const CALIBRATION_PHASE_COUNT_KEY: &str = "calibration.phase_count";
pub const CALIBRATION_PHASE_KEY_PREFIX: &str = "calibration.phase.";
pub const MAX_CALIBRATION_PHASES: usize = 16;
pub const MAX_ILLUMINATION_LUX: u64 = 1_000_000;
pub const MAX_LED_CURRENT_MA: u64 = 100_000;

const KIND_FIELD: &str = "kind";
const START_FIELD: &str = "start_sensor_us";
const END_FIELD: &str = "end_sensor_us";
const SETTLE_FIELD: &str = "settle_us";
const ILLUMINATION_FIELD: &str = "illumination_lux";
const LED_CURRENT_FIELD: &str = "led_current_ma";
const PHASE_FIELDS: [&str; 6] = [
    KIND_FIELD,
    START_FIELD,
    END_FIELD,
    SETTLE_FIELD,
    ILLUMINATION_FIELD,
    LED_CURRENT_FIELD,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationPhaseKind {
    Dark,
    WhiteLow,
    WhiteHigh,
    Red,
    Green,
    Blue,
    StuckHpfMax,
    DeadCheck,
}

impl CalibrationPhaseKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::WhiteLow => "white_low",
            Self::WhiteHigh => "white_high",
            Self::Red => "red",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::StuckHpfMax => "stuck_hpf_max",
            Self::DeadCheck => "dead_check",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "dark" => Some(Self::Dark),
            "white_low" => Some(Self::WhiteLow),
            "white_high" => Some(Self::WhiteHigh),
            "red" => Some(Self::Red),
            "green" => Some(Self::Green),
            "blue" => Some(Self::Blue),
            "stuck_hpf_max" => Some(Self::StuckHpfMax),
            "dead_check" => Some(Self::DeadCheck),
            _ => None,
        }
    }

    const fn requires_illumination(self) -> bool {
        matches!(
            self,
            Self::WhiteLow
                | Self::WhiteHigh
                | Self::Red
                | Self::Green
                | Self::Blue
                | Self::DeadCheck
        )
    }

    const fn requires_darkness(self) -> bool {
        matches!(self, Self::Dark | Self::StuckHpfMax)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalibrationPhase {
    pub index: usize,
    pub kind: CalibrationPhaseKind,
    pub start_sensor_us: u64,
    pub end_sensor_us: u64,
    pub settle_us: u64,
    pub illumination_lux: u64,
    pub led_current_ma: u64,
}

impl CalibrationPhase {
    pub const fn count_start_sensor_us(self) -> u64 {
        self.start_sensor_us.saturating_add(self.settle_us)
    }

    pub const fn count_duration_us(self) -> u64 {
        self.end_sensor_us
            .saturating_sub(self.count_start_sensor_us())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationSchedule {
    phases: Vec<CalibrationPhase>,
}

impl CalibrationSchedule {
    pub fn from_manifest(manifest: &EvidenceManifest) -> Result<Self, CalibrationMarkerError> {
        Self::parse_entries(manifest.entries())
    }

    pub fn parse_entries<'a, I>(entries: I) -> Result<Self, CalibrationMarkerError>
    where
        I: IntoIterator<Item = (&'a str, &'a str)>,
    {
        let mut declared_count = None;
        let mut raw: BTreeMap<usize, BTreeMap<&'static str, String>> = BTreeMap::new();
        for (key, value) in entries {
            if key == CALIBRATION_PHASE_COUNT_KEY {
                if declared_count.is_some() {
                    return Err(CalibrationMarkerError::DuplicatePhaseCount);
                }
                declared_count = Some(parse_decimal(value).map_err(|source| {
                    CalibrationMarkerError::InvalidPhaseCount {
                        value: value.to_owned(),
                        source,
                    }
                })?);
                continue;
            }
            let Some(remainder) = key.strip_prefix(CALIBRATION_PHASE_KEY_PREFIX) else {
                if key.starts_with("calibration.") {
                    return Err(CalibrationMarkerError::UnknownCalibrationKey {
                        key: key.to_owned(),
                    });
                }
                continue;
            };
            let mut parts = remainder.split('.');
            let index_text = parts.next().unwrap_or_default();
            let field_text = parts.next().unwrap_or_default();
            if parts.next().is_some() {
                return Err(CalibrationMarkerError::UnknownCalibrationKey {
                    key: key.to_owned(),
                });
            }
            let index = parse_index(index_text).map_err(|source| {
                CalibrationMarkerError::InvalidPhaseIndex {
                    value: index_text.to_owned(),
                    source,
                }
            })?;
            let field = PHASE_FIELDS
                .iter()
                .copied()
                .find(|field| *field == field_text)
                .ok_or_else(|| CalibrationMarkerError::UnknownPhaseField {
                    index,
                    field: field_text.to_owned(),
                })?;
            if raw
                .entry(index)
                .or_default()
                .insert(field, value.to_owned())
                .is_some()
            {
                return Err(CalibrationMarkerError::DuplicatePhaseField { index, field });
            }
        }
        let declared_count = declared_count.ok_or(CalibrationMarkerError::MissingPhaseCount)?;
        if declared_count == 0 || declared_count > MAX_CALIBRATION_PHASES as u64 {
            return Err(CalibrationMarkerError::PhaseCountOutOfBounds {
                phase_count: declared_count,
            });
        }
        let declared_count = declared_count as usize;
        for index in raw.keys() {
            if *index >= declared_count {
                return Err(CalibrationMarkerError::PhaseIndexOutOfBounds {
                    index: *index,
                    phase_count: declared_count,
                });
            }
        }
        let mut phases = Vec::with_capacity(declared_count);
        for index in 0..declared_count {
            let fields = raw
                .get(&index)
                .ok_or(CalibrationMarkerError::MissingPhase { index })?;
            phases.push(parse_phase(index, fields)?);
        }
        validate_phases(&phases)?;
        Ok(Self { phases })
    }

    pub fn phases(&self) -> &[CalibrationPhase] {
        &self.phases
    }

    pub fn len(&self) -> usize {
        self.phases.len()
    }

    pub fn is_empty(&self) -> bool {
        self.phases.is_empty()
    }

    pub fn dark_phases(&self) -> impl Iterator<Item = &CalibrationPhase> {
        self.phases
            .iter()
            .filter(|phase| phase.kind == CalibrationPhaseKind::Dark)
    }

    pub fn illuminated_phases(&self) -> impl Iterator<Item = &CalibrationPhase> {
        self.phases
            .iter()
            .filter(|phase| phase.illumination_lux > 0)
    }

    pub fn stuck_phases(&self) -> impl Iterator<Item = &CalibrationPhase> {
        self.phases
            .iter()
            .filter(|phase| phase.kind == CalibrationPhaseKind::StuckHpfMax)
    }

    pub fn dead_check_phases(&self) -> impl Iterator<Item = &CalibrationPhase> {
        self.phases
            .iter()
            .filter(|phase| phase.kind == CalibrationPhaseKind::DeadCheck)
    }
}

fn parse_phase(
    index: usize,
    fields: &BTreeMap<&'static str, String>,
) -> Result<CalibrationPhase, CalibrationMarkerError> {
    let kind_text = fields
        .get(KIND_FIELD)
        .ok_or(CalibrationMarkerError::MissingPhaseField {
            index,
            field: KIND_FIELD,
        })?;
    let kind = CalibrationPhaseKind::parse(kind_text).ok_or_else(|| {
        CalibrationMarkerError::UnknownPhaseKind {
            index,
            value: kind_text.clone(),
        }
    })?;
    let start_sensor_us = parse_phase_value(index, START_FIELD, fields)?;
    let end_sensor_us = parse_phase_value(index, END_FIELD, fields)?;
    let settle_us = parse_phase_value(index, SETTLE_FIELD, fields)?;
    let illumination_lux = parse_phase_value(index, ILLUMINATION_FIELD, fields)?;
    let led_current_ma = parse_phase_value(index, LED_CURRENT_FIELD, fields)?;
    if end_sensor_us <= start_sensor_us {
        return Err(CalibrationMarkerError::InvalidPhaseRange {
            index,
            start_sensor_us,
            end_sensor_us,
        });
    }
    let duration_us = end_sensor_us - start_sensor_us;
    if settle_us >= duration_us {
        return Err(CalibrationMarkerError::SettleExceedsPhase {
            index,
            settle_us,
            duration_us,
        });
    }
    if illumination_lux > MAX_ILLUMINATION_LUX {
        return Err(CalibrationMarkerError::ValueOutOfBounds {
            index,
            field: ILLUMINATION_FIELD,
            value: illumination_lux,
            maximum: MAX_ILLUMINATION_LUX,
        });
    }
    if led_current_ma > MAX_LED_CURRENT_MA {
        return Err(CalibrationMarkerError::ValueOutOfBounds {
            index,
            field: LED_CURRENT_FIELD,
            value: led_current_ma,
            maximum: MAX_LED_CURRENT_MA,
        });
    }
    if kind.requires_illumination() && illumination_lux == 0 {
        return Err(CalibrationMarkerError::PhaseIlluminationMismatch {
            index,
            kind,
            illumination_lux,
        });
    }
    if kind.requires_darkness() && illumination_lux != 0 {
        return Err(CalibrationMarkerError::PhaseIlluminationMismatch {
            index,
            kind,
            illumination_lux,
        });
    }
    if kind.requires_illumination() && led_current_ma == 0 {
        return Err(CalibrationMarkerError::PhaseLedCurrentMismatch {
            index,
            kind,
            led_current_ma,
        });
    }
    if kind.requires_darkness() && led_current_ma != 0 {
        return Err(CalibrationMarkerError::PhaseLedCurrentMismatch {
            index,
            kind,
            led_current_ma,
        });
    }
    Ok(CalibrationPhase {
        index,
        kind,
        start_sensor_us,
        end_sensor_us,
        settle_us,
        illumination_lux,
        led_current_ma,
    })
}

fn parse_phase_value(
    index: usize,
    field: &'static str,
    fields: &BTreeMap<&'static str, String>,
) -> Result<u64, CalibrationMarkerError> {
    let value = fields
        .get(field)
        .ok_or(CalibrationMarkerError::MissingPhaseField { index, field })?;
    parse_decimal(value).map_err(|source| CalibrationMarkerError::InvalidPhaseField {
        index,
        field,
        value: value.clone(),
        source,
    })
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum CalibrationDecimalError {
    #[error("value is not an unsigned decimal integer")]
    NotUnsignedDecimal,
    #[error("cannot parse unsigned decimal integer: {0}")]
    Parse(#[from] std::num::ParseIntError),
}

fn parse_decimal(value: &str) -> Result<u64, CalibrationDecimalError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(CalibrationDecimalError::NotUnsignedDecimal);
    }
    value.parse().map_err(CalibrationDecimalError::Parse)
}

fn parse_index(value: &str) -> Result<usize, CalibrationDecimalError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(CalibrationDecimalError::NotUnsignedDecimal);
    }
    value.parse().map_err(CalibrationDecimalError::Parse)
}

fn validate_phases(phases: &[CalibrationPhase]) -> Result<(), CalibrationMarkerError> {
    for pair in phases.windows(2) {
        let [previous, next] = pair else {
            continue;
        };
        if next.start_sensor_us < previous.end_sensor_us {
            return Err(CalibrationMarkerError::OverlappingPhases {
                previous_index: previous.index,
                index: next.index,
                start: next.start_sensor_us,
            });
        }
    }
    if !phases
        .iter()
        .any(|phase| phase.kind == CalibrationPhaseKind::Dark)
    {
        return Err(CalibrationMarkerError::MissingDarkPhase);
    }
    if !phases.iter().any(|phase| phase.illumination_lux > 0) {
        return Err(CalibrationMarkerError::MissingIlluminatedPhase);
    }
    Ok(())
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum CalibrationMarkerError {
    #[error("raw calibration manifest is missing {CALIBRATION_PHASE_COUNT_KEY}")]
    MissingPhaseCount,
    #[error("raw calibration manifest declares the phase count more than once")]
    DuplicatePhaseCount,
    #[error("raw calibration phase count {value:?} is not a decimal integer: {source}")]
    InvalidPhaseCount {
        value: String,
        #[source]
        source: CalibrationDecimalError,
    },
    #[error("raw calibration phase count {phase_count} is outside 1..={MAX_CALIBRATION_PHASES}")]
    PhaseCountOutOfBounds { phase_count: u64 },
    #[error("raw calibration phase index {value:?} is not a decimal integer: {source}")]
    InvalidPhaseIndex {
        value: String,
        #[source]
        source: CalibrationDecimalError,
    },
    #[error("raw calibration phase index {index} is outside the declared {phase_count} phases")]
    PhaseIndexOutOfBounds { index: usize, phase_count: usize },
    #[error("raw calibration phase {index} is missing")]
    MissingPhase { index: usize },
    #[error("raw calibration phase {index} is missing field {field:?}")]
    MissingPhaseField { index: usize, field: &'static str },
    #[error("raw calibration phase {index} repeats field {field:?}")]
    DuplicatePhaseField { index: usize, field: &'static str },
    #[error("raw calibration phase {index} has unknown field {field:?}")]
    UnknownPhaseField { index: usize, field: String },
    #[error("raw calibration phase {index} field {field:?} is not decimal: {value:?}: {source}")]
    InvalidPhaseField {
        index: usize,
        field: &'static str,
        value: String,
        #[source]
        source: CalibrationDecimalError,
    },
    #[error("raw calibration phase {index} field {field:?} value {value} exceeds {maximum}")]
    ValueOutOfBounds {
        index: usize,
        field: &'static str,
        value: u64,
        maximum: u64,
    },
    #[error("raw calibration phase {index} has unknown kind {value:?}")]
    UnknownPhaseKind { index: usize, value: String },
    #[error(
        "raw calibration phase {index} range {start_sensor_us}..{end_sensor_us} is not increasing"
    )]
    InvalidPhaseRange {
        index: usize,
        start_sensor_us: u64,
        end_sensor_us: u64,
    },
    #[error(
        "raw calibration phase {index} settle {settle_us} µs does not fit its {duration_us} µs span"
    )]
    SettleExceedsPhase {
        index: usize,
        settle_us: u64,
        duration_us: u64,
    },
    #[error(
        "raw calibration phase {index} starts at {start} µs before phase {previous_index} ends"
    )]
    OverlappingPhases {
        previous_index: usize,
        index: usize,
        start: u64,
    },
    #[error("raw calibration {kind:?} phase {index} declares {illumination_lux} lux")]
    PhaseIlluminationMismatch {
        index: usize,
        kind: CalibrationPhaseKind,
        illumination_lux: u64,
    },
    #[error("raw calibration {kind:?} phase {index} declares {led_current_ma} mA")]
    PhaseLedCurrentMismatch {
        index: usize,
        kind: CalibrationPhaseKind,
        led_current_ma: u64,
    },
    #[error("raw calibration has no dark phase")]
    MissingDarkPhase,
    #[error("raw calibration has no illuminated phase")]
    MissingIlluminatedPhase,
    #[error("raw calibration manifest has unknown key {key:?}")]
    UnknownCalibrationKey { key: String },
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn phase(
        index: usize,
        kind: CalibrationPhaseKind,
        start_sensor_us: u64,
        end_sensor_us: u64,
    ) -> CalibrationPhase {
        CalibrationPhase {
            index,
            kind,
            start_sensor_us,
            end_sensor_us,
            settle_us: 1_000,
            illumination_lux: if kind.requires_illumination() { 100 } else { 0 },
            led_current_ma: if kind.requires_illumination() { 10 } else { 0 },
        }
    }

    fn base_phases() -> Vec<CalibrationPhase> {
        vec![
            phase(0, CalibrationPhaseKind::Dark, 0, 100_000),
            phase(1, CalibrationPhaseKind::WhiteLow, 100_000, 200_000),
            phase(2, CalibrationPhaseKind::StuckHpfMax, 200_000, 300_000),
        ]
    }

    fn entries(phases: &[CalibrationPhase]) -> BTreeMap<String, String> {
        let mut entries = BTreeMap::new();
        entries.insert(
            CALIBRATION_PHASE_COUNT_KEY.to_owned(),
            phases.len().to_string(),
        );
        for phase in phases {
            let prefix = format!("{CALIBRATION_PHASE_KEY_PREFIX}{}.", phase.index);
            for (field, value) in [
                (KIND_FIELD, phase.kind.as_str().to_owned()),
                (START_FIELD, phase.start_sensor_us.to_string()),
                (END_FIELD, phase.end_sensor_us.to_string()),
                (SETTLE_FIELD, phase.settle_us.to_string()),
                (ILLUMINATION_FIELD, phase.illumination_lux.to_string()),
                (LED_CURRENT_FIELD, phase.led_current_ma.to_string()),
            ] {
                entries.insert(format!("{prefix}{field}"), value);
            }
        }
        entries
    }

    fn parse(
        entries: &BTreeMap<String, String>,
    ) -> Result<CalibrationSchedule, CalibrationMarkerError> {
        CalibrationSchedule::parse_entries(
            entries
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        )
    }

    fn key(index: usize, field: &str) -> String {
        format!("{CALIBRATION_PHASE_KEY_PREFIX}{index}.{field}")
    }

    #[test]
    fn schedule_parses_ordered_phase_markers_and_count_windows() {
        let phases = base_phases();
        let schedule = parse(&entries(&phases)).unwrap();
        assert_eq!(schedule.len(), 3);
        assert!(!schedule.is_empty());
        assert_eq!(schedule.phases(), phases.as_slice());
        assert_eq!(schedule.dark_phases().count(), 1);
        assert_eq!(schedule.illuminated_phases().count(), 1);
        assert_eq!(schedule.stuck_phases().count(), 1);
        assert_eq!(schedule.dead_check_phases().count(), 0);
        let dark = schedule.phases()[0];
        assert_eq!(dark.count_start_sensor_us(), 1_000);
        assert_eq!(dark.count_duration_us(), 99_000);
    }

    #[test]
    fn schedule_refuses_malformed_phase_count_and_index_markers() {
        let phases = base_phases();
        let mut malformed = entries(&phases);
        malformed.remove(CALIBRATION_PHASE_COUNT_KEY);
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::MissingPhaseCount
        ));

        let mut malformed = entries(&phases);
        malformed.insert(CALIBRATION_PHASE_COUNT_KEY.into(), "0".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::PhaseCountOutOfBounds { phase_count: 0 }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(CALIBRATION_PHASE_COUNT_KEY.into(), "4".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::MissingPhase { index: 3 }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(CALIBRATION_PHASE_COUNT_KEY.into(), "3".into());
        malformed.insert(key(3, KIND_FIELD), "dark".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::PhaseIndexOutOfBounds {
                index: 3,
                phase_count: 3
            }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(
            format!("{CALIBRATION_PHASE_KEY_PREFIX}x.kind"),
            "dark".into(),
        );
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::InvalidPhaseIndex { .. }
        ));

        let duplicated_count = vec![
            (CALIBRATION_PHASE_COUNT_KEY, "1"),
            (CALIBRATION_PHASE_COUNT_KEY, "1"),
        ];
        assert!(matches!(
            CalibrationSchedule::parse_entries(duplicated_count).unwrap_err(),
            CalibrationMarkerError::DuplicatePhaseCount
        ));

        let mut duplicated_field: Vec<(String, String)> = entries(&phases).into_iter().collect();
        duplicated_field.push((key(0, KIND_FIELD), "dark".into()));
        assert!(matches!(
            CalibrationSchedule::parse_entries(
                duplicated_field
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
            )
            .unwrap_err(),
            CalibrationMarkerError::DuplicatePhaseField {
                index: 0,
                field: KIND_FIELD
            }
        ));

        let mut malformed = entries(&phases);
        malformed.insert("calibration.unknown".into(), "1".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::UnknownCalibrationKey { .. }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(key(0, "temperature_c"), "20".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::UnknownPhaseField { index: 0, .. }
        ));
    }

    #[test]
    fn schedule_refuses_malformed_phase_values_and_ranges() {
        let phases = base_phases();
        let mut malformed = entries(&phases);
        malformed.remove(&key(1, KIND_FIELD));
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::MissingPhaseField {
                index: 1,
                field: KIND_FIELD
            }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(key(1, KIND_FIELD), "warmup".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::UnknownPhaseKind { index: 1, .. }
        ));

        for value in ["12x", "+12", "", "12.5"] {
            let mut malformed = entries(&phases);
            malformed.insert(key(0, START_FIELD), value.into());
            assert!(matches!(
                parse(&malformed).unwrap_err(),
                CalibrationMarkerError::InvalidPhaseField {
                    index: 0,
                    field: START_FIELD,
                    ..
                }
            ));
        }

        let mut malformed = entries(&phases);
        malformed.insert(key(0, END_FIELD), "0".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::InvalidPhaseRange { index: 0, .. }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(key(1, START_FIELD), "99999".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::OverlappingPhases {
                previous_index: 0,
                index: 1,
                ..
            }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(key(1, SETTLE_FIELD), "100000".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::SettleExceedsPhase { index: 1, .. }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(key(1, ILLUMINATION_FIELD), "1000001".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::ValueOutOfBounds {
                index: 1,
                maximum: MAX_ILLUMINATION_LUX,
                ..
            }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(key(1, ILLUMINATION_FIELD), "0".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::PhaseIlluminationMismatch {
                index: 1,
                kind: CalibrationPhaseKind::WhiteLow,
                ..
            }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(key(0, ILLUMINATION_FIELD), "10".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::PhaseIlluminationMismatch {
                index: 0,
                kind: CalibrationPhaseKind::Dark,
                ..
            }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(key(1, LED_CURRENT_FIELD), "0".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::PhaseLedCurrentMismatch { index: 1, .. }
        ));

        let mut malformed = entries(&phases);
        malformed.insert(key(2, LED_CURRENT_FIELD), "10".into());
        assert!(matches!(
            parse(&malformed).unwrap_err(),
            CalibrationMarkerError::PhaseLedCurrentMismatch {
                index: 2,
                kind: CalibrationPhaseKind::StuckHpfMax,
                ..
            }
        ));
    }

    #[test]
    fn schedule_requires_dark_and_illuminated_phases() {
        let only_dark = entries(&[phase(0, CalibrationPhaseKind::Dark, 0, 100_000)]);
        assert!(matches!(
            parse(&only_dark).unwrap_err(),
            CalibrationMarkerError::MissingIlluminatedPhase
        ));

        let only_illuminated = entries(&[phase(0, CalibrationPhaseKind::WhiteLow, 0, 100_000)]);
        assert!(matches!(
            parse(&only_illuminated).unwrap_err(),
            CalibrationMarkerError::MissingDarkPhase
        ));
    }

    #[test]
    fn decimal_parse_failures_preserve_typed_sources() -> anyhow::Result<()> {
        let error = CalibrationSchedule::parse_entries([(CALIBRATION_PHASE_COUNT_KEY, "+1")])
            .expect_err("signed phase count must fail");
        assert!(matches!(
            &error,
            CalibrationMarkerError::InvalidPhaseCount {
                source: CalibrationDecimalError::NotUnsignedDecimal,
                ..
            }
        ));
        assert!(std::error::Error::source(&error).is_some());

        let error = parse_index("12x").expect_err("nondecimal index must fail");
        assert!(matches!(error, CalibrationDecimalError::NotUnsignedDecimal));

        let value = "99999999999999999999999999999".to_owned();
        let fields = BTreeMap::from([(START_FIELD, value)]);
        let error = parse_phase_value(0, START_FIELD, &fields)
            .expect_err("overflowing phase value must fail");
        assert!(matches!(
            &error,
            CalibrationMarkerError::InvalidPhaseField {
                source: CalibrationDecimalError::Parse(_),
                ..
            }
        ));
        assert!(std::error::Error::source(&error).is_some());
        Ok(())
    }
}
