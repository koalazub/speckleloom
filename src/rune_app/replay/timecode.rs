use crate::replay_analysis::{SensorTimeBounds, SensorTimeRange};
use crate::rune_ui::{DurationInput, format_duration};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplayTimeUnit {
    #[default]
    Clock,
    Seconds,
    Milliseconds,
    Microseconds,
}

impl ReplayTimeUnit {
    pub const ALL: [Self; 4] = [
        Self::Clock,
        Self::Seconds,
        Self::Milliseconds,
        Self::Microseconds,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Clock => "Clock",
            Self::Seconds => "s",
            Self::Milliseconds => "ms",
            Self::Microseconds => "µs",
        }
    }

    pub fn element_id(self) -> &'static str {
        match self {
            Self::Clock => "replay-time-unit-clock",
            Self::Seconds => "replay-time-unit-seconds",
            Self::Milliseconds => "replay-time-unit-milliseconds",
            Self::Microseconds => "replay-time-unit-microseconds",
        }
    }

    pub fn accessible_label(self) -> &'static str {
        match self {
            Self::Clock => "Clock: display time as a clock",
            Self::Seconds => "s: display time in seconds",
            Self::Milliseconds => "ms: display time in milliseconds",
            Self::Microseconds => "µs: display time in microseconds",
        }
    }

    pub fn format(self, elapsed_us: u128) -> String {
        match self {
            Self::Clock => format_relative_time(elapsed_us),
            Self::Seconds => format!("{}.{:06} s", elapsed_us / 1_000_000, elapsed_us % 1_000_000),
            Self::Milliseconds => format!("{}.{:03} ms", elapsed_us / 1_000, elapsed_us % 1_000),
            Self::Microseconds => format!("{elapsed_us} µs"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimecodeParseError {
    Empty,
    Negative,
    Malformed,
    FractionPrecision,
    ComponentRange,
    OutOfRange,
}

impl std::fmt::Display for TimecodeParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => formatter.write_str("Enter a timecode to seek."),
            Self::Negative => formatter.write_str("Enter a replay time of zero or more."),
            Self::Malformed => formatter.write_str(
                "Use [[HH:]MM:]SS[.fff], for example 00:01.250 or 12.5.",
            ),
            Self::FractionPrecision => {
                formatter.write_str("Use at most six fractional digits.")
            }
            Self::ComponentRange => {
                formatter.write_str("Minutes and seconds must stay below 60.")
            }
            Self::OutOfRange => {
                formatter.write_str("Choose a time inside this recording.")
            }
        }
    }
}

impl std::error::Error for TimecodeParseError {}

fn parse_decimal_u128(digits: &str) -> Option<u128> {
    digits.bytes().try_fold(0_u128, |accumulator, byte| {
        let digit = byte.checked_sub(b'0')?;
        if digit > 9 {
            return None;
        }
        accumulator
            .checked_mul(10)?
            .checked_add(u128::from(digit))
    })
}

pub fn parse_replay_timecode(
    text: &str,
    bounds: SensorTimeBounds,
) -> Result<u64, TimecodeParseError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(TimecodeParseError::Empty);
    }
    if text.starts_with('-') {
        return Err(TimecodeParseError::Negative);
    }
    if text.starts_with('+') {
        return Err(TimecodeParseError::Malformed);
    }
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => {
            if fraction.is_empty()
                || fraction.contains('.')
                || !fraction.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(TimecodeParseError::Malformed);
            }
            if fraction.len() > 6 {
                return Err(TimecodeParseError::FractionPrecision);
            }
            (whole, Some(fraction))
        }
        None => (text, None),
    };
    let parts = whole.split(':').collect::<Vec<_>>();
    if parts.is_empty()
        || parts.len() > 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(TimecodeParseError::Malformed);
    }
    let numbers = parts
        .iter()
        .map(|part| parse_decimal_u128(part).ok_or(TimecodeParseError::OutOfRange))
        .collect::<Result<Vec<_>, _>>()?;
    let (hours, minutes, seconds) = match numbers.as_slice() {
        [seconds] => (0, 0, *seconds),
        [minutes, seconds] => (0, *minutes, *seconds),
        [hours, minutes, seconds] => (*hours, *minutes, *seconds),
        _ => return Err(TimecodeParseError::Malformed),
    };
    if parts.len() > 1 && (minutes >= 60 || seconds >= 60) {
        return Err(TimecodeParseError::ComponentRange);
    }
    let fraction_us = match fraction {
        Some(digits) => {
            let value = parse_decimal_u128(digits).ok_or(TimecodeParseError::OutOfRange)?;
            let scale = 10_u128
                .checked_pow((6 - digits.len()) as u32)
                .ok_or(TimecodeParseError::OutOfRange)?;
            value
                .checked_mul(scale)
                .ok_or(TimecodeParseError::OutOfRange)?
        }
        None => 0,
    };
    let total_seconds = hours
        .checked_mul(3_600)
        .and_then(|value| value.checked_add(minutes.checked_mul(60)?))
        .and_then(|value| value.checked_add(seconds))
        .ok_or(TimecodeParseError::OutOfRange)?;
    let total_us = total_seconds
        .checked_mul(1_000_000)
        .and_then(|value| value.checked_add(fraction_us))
        .ok_or(TimecodeParseError::OutOfRange)?;
    if total_us > bounds.span_us() {
        return Err(TimecodeParseError::OutOfRange);
    }
    let Ok(offset) = u64::try_from(total_us) else {
        return Err(TimecodeParseError::OutOfRange);
    };
    bounds
        .start_us
        .checked_add(offset)
        .ok_or(TimecodeParseError::OutOfRange)
}

pub fn format_editable_timecode(elapsed_us: u128) -> String {
    let total_seconds = elapsed_us / 1_000_000;
    let microseconds = elapsed_us % 1_000_000;
    let seconds = total_seconds % 60;
    let minutes = (total_seconds / 60) % 60;
    let hours = total_seconds / 3_600;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}.{microseconds:06}")
    } else {
        format!("{minutes:02}:{seconds:02}.{microseconds:06}")
    }
}

pub fn format_relative_time(elapsed_us: u128) -> String {
    let total_seconds = elapsed_us / 1_000_000;
    let milliseconds = (elapsed_us % 1_000_000) / 1_000;
    let seconds = total_seconds % 60;
    let minutes = (total_seconds / 60) % 60;
    let hours = total_seconds / 3_600;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}.{milliseconds:03}")
    } else {
        format!("{minutes:02}:{seconds:02}.{milliseconds:03}")
    }
}

pub fn format_duration_us(micros: u128) -> String {
    let clamped = u64::try_from(micros).map_or(u64::MAX, |value| value);
    format_duration(Some(DurationInput::Microseconds(clamped)))
}

pub fn format_range(range: SensorTimeRange) -> String {
    format!(
        "[{}, {}) · length {}",
        format_duration_us(u128::from(range.start_us)),
        format_duration_us(range.end_us_exclusive),
        format_duration_us(
            range
                .end_us_exclusive
                .saturating_sub(u128::from(range.start_us))
        )
    )
}

pub fn format_bounds(bounds: SensorTimeBounds) -> String {
    format!(
        "{} – {} inclusive · span {}",
        format_duration_us(u128::from(bounds.start_us)),
        format_duration_us(u128::from(bounds.end_us_inclusive)),
        format_duration_us(bounds.span_us())
    )
}
