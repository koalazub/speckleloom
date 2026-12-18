use std::time::Duration;

pub fn format_binary_bytes(value: Option<u64>) -> String {
    let Some(value) = value else {
        return "Unavailable".into();
    };
    if value < 1_024 {
        return format!("{value} B");
    }
    const UNITS: [(u64, &str); 6] = [
        (1 << 10, "KiB"),
        (1 << 20, "MiB"),
        (1 << 30, "GiB"),
        (1 << 40, "TiB"),
        (1 << 50, "PiB"),
        (1 << 60, "EiB"),
    ];
    let mut unit_index = 0;
    for (index, (threshold, _)) in UNITS.iter().enumerate() {
        if value >= *threshold {
            unit_index = index;
        } else {
            break;
        }
    }
    let Some(&(unit_threshold, mut unit_label)) = UNITS.get(unit_index) else {
        return format!("{value} B");
    };
    let mut scaled = value as f64 / unit_threshold as f64;
    if scaled >= 1_023.5
        && let Some(&(threshold, label)) = UNITS.get(unit_index + 1)
    {
        unit_label = label;
        scaled = value as f64 / threshold as f64;
    }
    if scaled >= 100.0 {
        format!("{scaled:.0} {unit_label}")
    } else {
        let text = format!("{scaled:.1}");
        let text = text.strip_suffix(".0").unwrap_or(&text);
        format!("{text} {unit_label}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountUnit {
    None,
    Events,
    Frames,
    Blocks,
    Samples,
    Batches,
    Packets,
    Items,
    Triggers,
    TriggerEdges,
    Failures,
    Attempts,
    Descriptors,
}

impl CountUnit {
    fn singular_plural(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::None => None,
            Self::Events => Some(("event", "events")),
            Self::Frames => Some(("frame", "frames")),
            Self::Blocks => Some(("block", "blocks")),
            Self::Samples => Some(("sample", "samples")),
            Self::Batches => Some(("batch", "batches")),
            Self::Packets => Some(("packet", "packets")),
            Self::Items => Some(("item", "items")),
            Self::Triggers => Some(("trigger", "triggers")),
            Self::TriggerEdges => Some(("trigger edge", "trigger edges")),
            Self::Failures => Some(("failure", "failures")),
            Self::Attempts => Some(("attempt", "attempts")),
            Self::Descriptors => Some(("descriptor", "descriptors")),
        }
    }
}

pub fn format_count(value: Option<u64>, unit: CountUnit) -> String {
    let Some(value) = value else {
        return "Unavailable".into();
    };
    if value == 1 {
        return match unit.singular_plural() {
            Some((singular, _)) => format!("1 {singular}"),
            None => "1".into(),
        };
    }
    let magnitude = format_compact_magnitude(value);
    match unit.singular_plural() {
        Some((_, plural)) => format!("{magnitude} {plural}"),
        None => magnitude,
    }
}

fn format_compact_magnitude(value: u64) -> String {
    if value < 1_000 {
        return value.to_string();
    }
    const UNITS: [(u64, &str); 6] = [
        (1_000, "k"),
        (1_000_000, "M"),
        (1_000_000_000, "G"),
        (1_000_000_000_000, "T"),
        (1_000_000_000_000_000, "P"),
        (1_000_000_000_000_000_000, "E"),
    ];
    let mut unit_index = 0;
    for (index, (threshold, _)) in UNITS.iter().enumerate() {
        if value >= *threshold {
            unit_index = index;
        } else {
            break;
        }
    }
    let Some(&(mut unit_threshold, mut unit_label)) = UNITS.get(unit_index) else {
        return value.to_string();
    };
    let mut scaled = value as f64 / unit_threshold as f64;
    if scaled >= 999.5
        && let Some(&(threshold, label)) = UNITS.get(unit_index + 1)
    {
        unit_threshold = threshold;
        unit_label = label;
        scaled = value as f64 / unit_threshold as f64;
    }
    if scaled >= 100.0 {
        format!("{scaled:.0} {unit_label}")
    } else {
        format!("{scaled:.1} {unit_label}")
    }
}

pub fn format_rate_hz(value: Option<f64>) -> String {
    let Some(value) = value.filter(|value| value.is_finite() && *value >= 0.0) else {
        return "Unavailable".into();
    };
    if value == 0.0 {
        return "0 Hz".into();
    }
    if value < 0.05 {
        return "<0.1 Hz".into();
    }
    if value >= 1.0e15 {
        return format!("{value:.2e} Hz");
    }
    const UNITS: [(f64, &str); 5] = [
        (1.0, "Hz"),
        (1.0e3, "kHz"),
        (1.0e6, "MHz"),
        (1.0e9, "GHz"),
        (1.0e12, "THz"),
    ];
    let mut unit_index = 0;
    for (index, (threshold, _)) in UNITS.iter().enumerate() {
        if value >= *threshold {
            unit_index = index;
        } else {
            break;
        }
    }
    let Some(&(mut unit_threshold, mut unit_label)) = UNITS.get(unit_index) else {
        return format!("{value:.1} Hz");
    };
    if value / unit_threshold >= 999.5
        && let Some(&(threshold, label)) = UNITS.get(unit_index + 1)
    {
        unit_threshold = threshold;
        unit_label = label;
    }
    let scaled = value / unit_threshold;
    if scaled >= 100.0 {
        format!("{scaled:.0} {unit_label}")
    } else {
        format!("{scaled:.1} {unit_label}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DurationInput {
    Microseconds(u128),
    Milliseconds(u64),
    FractionalMilliseconds(f64),
    Seconds(f64),
    Time(Duration),
}

pub fn format_duration(value: Option<DurationInput>) -> String {
    let Some(value) = value else {
        return "Unavailable".into();
    };
    let micros = match value {
        DurationInput::Microseconds(micros) => micros,
        DurationInput::Milliseconds(millis) => u128::from(millis).saturating_mul(1_000),
        DurationInput::FractionalMilliseconds(millis) => {
            if !millis.is_finite() || millis < 0.0 {
                return "Unavailable".into();
            }
            let micros = (millis * 1_000.0).round();
            if micros == 0.0 && millis > 0.0 {
                return "<1 µs".into();
            }
            if !micros.is_finite() {
                return format!("{millis:.2e} ms");
            }
            micros as u128
        }
        DurationInput::Seconds(seconds) => {
            if !seconds.is_finite() || seconds < 0.0 {
                return "Unavailable".into();
            }
            let micros = (seconds * 1_000_000.0).round();
            if micros == 0.0 && seconds > 0.0 {
                return "<1 µs".into();
            }
            if !micros.is_finite() {
                return format!("{seconds:.2e} s");
            }
            micros as u128
        }
        DurationInput::Time(duration) => duration.as_micros(),
    };
    format_duration_micros(micros)
}

fn format_duration_micros(micros: u128) -> String {
    if micros == 0 {
        return "0 ms".into();
    }
    if micros < 1_000 {
        return format!("{micros} µs");
    }
    if micros < 1_000_000 {
        let hundredths = micros.saturating_add(5) / 10;
        if hundredths >= 100_000 {
            return format_seconds_from_micros(micros);
        }
        return format_hundredths(hundredths, "ms");
    }
    if micros < 60_000_000 {
        return format_seconds_from_micros(micros);
    }
    if micros < 3_600_000_000 {
        return format_minutes_and_seconds(round_micros_to_seconds(micros));
    }
    if micros < 86_400_000_000 {
        return format_hours_and_minutes(round_micros_to_seconds(micros));
    }
    format_days_hours_minutes(round_micros_to_seconds(micros))
}

fn format_seconds_from_micros(micros: u128) -> String {
    let hundredths = micros.saturating_add(5_000) / 10_000;
    if hundredths >= 6_000 {
        return format_minutes_and_seconds(round_micros_to_seconds(micros));
    }
    format_hundredths(hundredths, "s")
}

fn format_hundredths(value: u128, unit: &str) -> String {
    let whole = value / 100;
    let fraction = value % 100;
    if fraction == 0 {
        format!("{whole} {unit}")
    } else if fraction % 10 == 0 {
        format!("{whole}.{} {unit}", fraction / 10)
    } else {
        format!("{whole}.{fraction:02} {unit}")
    }
}

fn round_micros_to_seconds(micros: u128) -> u128 {
    micros.saturating_add(500_000) / 1_000_000
}

fn format_minutes_and_seconds(total_seconds: u128) -> String {
    if total_seconds >= 3_600 {
        return format_hours_and_minutes(total_seconds);
    }
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    if seconds == 0 {
        format!("{minutes}m")
    } else {
        format!("{minutes}m {seconds}s")
    }
}

fn format_hours_and_minutes(total_seconds: u128) -> String {
    if total_seconds >= 86_400 {
        return format_days_hours_minutes(total_seconds);
    }
    let total_minutes = total_seconds / 60;
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;
    if minutes == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {minutes}m")
    }
}

fn format_days_hours_minutes(total_seconds: u128) -> String {
    let total_minutes = total_seconds / 60;
    let days = total_minutes / (24 * 60);
    let remainder = total_minutes % (24 * 60);
    let hours = remainder / 60;
    let minutes = remainder % 60;
    let mut text = format!("{days}d");
    if hours > 0 {
        text.push_str(&format!(" {hours}h"));
    }
    if minutes > 0 {
        text.push_str(&format!(" {minutes}m"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn binary_byte_size_scales_by_1024_with_bounded_precision() {
        assert_eq!(format_binary_bytes(None), "Unavailable");
        assert_eq!(format_binary_bytes(Some(0)), "0 B");
        assert_eq!(format_binary_bytes(Some(1)), "1 B");
        assert_eq!(format_binary_bytes(Some(1_023)), "1023 B");
        assert_eq!(format_binary_bytes(Some(1_024)), "1 KiB");
        assert_eq!(format_binary_bytes(Some(1_536)), "1.5 KiB");
        assert_eq!(format_binary_bytes(Some(10_240)), "10 KiB");
        assert_eq!(format_binary_bytes(Some(10_752)), "10.5 KiB");
        assert_eq!(format_binary_bytes(Some(102_400)), "100 KiB");
        assert_eq!(format_binary_bytes(Some(1_048_576)), "1 MiB");
        assert_eq!(format_binary_bytes(Some(1_572_864)), "1.5 MiB");
        assert_eq!(format_binary_bytes(Some((1_024 * 1_024) - 1)), "1 MiB");
        assert_eq!(format_binary_bytes(Some(1_073_741_824)), "1 GiB");
        assert_eq!(format_binary_bytes(Some(1_610_612_736)), "1.5 GiB");
        assert_eq!(format_binary_bytes(Some(1_073_741_823)), "1 GiB");
        assert_eq!(format_binary_bytes(Some(5_368_709_120)), "5 GiB");
        assert_eq!(format_binary_bytes(Some(549_755_813_888)), "512 GiB");
        assert_eq!(format_binary_bytes(Some(1_099_511_627_776)), "1 TiB");
        assert_eq!(format_binary_bytes(Some(1_234_567)), "1.2 MiB");
        assert_eq!(format_binary_bytes(Some(u64::MAX)), "16 EiB");
    }

    #[test]
    fn counts_scale_compactly_with_singular_and_plural_units() {
        assert_eq!(format_count(None, CountUnit::Events), "Unavailable");
        assert_eq!(format_count(Some(0), CountUnit::Events), "0 events");
        assert_eq!(format_count(Some(1), CountUnit::Events), "1 event");
        assert_eq!(format_count(Some(2), CountUnit::Events), "2 events");
        assert_eq!(format_count(Some(999), CountUnit::Events), "999 events");
        assert_eq!(format_count(Some(1_000), CountUnit::Events), "1.0 k events");
        assert_eq!(format_count(Some(999_499), CountUnit::None), "999 k");
        assert_eq!(format_count(Some(999_999), CountUnit::None), "1.0 M");
        assert_eq!(format_count(Some(1_234_567_890), CountUnit::None), "1.2 G");
        assert_eq!(
            format_count(Some(1_000_000_000_000), CountUnit::None),
            "1.0 T"
        );
        assert_eq!(
            format_count(Some(1_000_000_000_000_000), CountUnit::None),
            "1.0 P"
        );
        assert_eq!(
            format_count(Some(u64::MAX), CountUnit::Events),
            "18.4 E events"
        );
        assert_eq!(
            format_count(Some(1), CountUnit::TriggerEdges),
            "1 trigger edge"
        );
        assert_eq!(
            format_count(Some(16), CountUnit::TriggerEdges),
            "16 trigger edges"
        );
        assert_eq!(format_count(Some(1), CountUnit::Batches), "1 batch");
        assert_eq!(format_count(Some(2), CountUnit::Batches), "2 batches");
        assert_eq!(format_count(Some(1), CountUnit::Failures), "1 failure");
        assert_eq!(format_count(Some(1), CountUnit::Attempts), "1 attempt");
        assert_eq!(format_count(Some(1), CountUnit::Frames), "1 frame");
        assert_eq!(format_count(Some(1), CountUnit::Blocks), "1 block");
        assert_eq!(format_count(Some(1), CountUnit::Samples), "1 sample");
        assert_eq!(format_count(Some(1), CountUnit::Packets), "1 packet");
        assert_eq!(format_count(Some(1), CountUnit::Items), "1 item");
        assert_eq!(format_count(Some(1), CountUnit::Triggers), "1 trigger");
        assert_eq!(
            format_count(Some(1), CountUnit::Descriptors),
            "1 descriptor"
        );
        assert_eq!(format_count(Some(1), CountUnit::None), "1");
    }

    #[test]
    fn rates_scale_to_adaptive_units_and_reject_invalid_values() {
        assert_eq!(format_rate_hz(None), "Unavailable");
        assert_eq!(format_rate_hz(Some(24_300.0)), "24.3 kHz");
        assert_eq!(format_rate_hz(Some(120_000.0)), "120 kHz");
        assert_eq!(format_rate_hz(Some(49_510.15149711045)), "49.5 kHz");
        assert_eq!(format_rate_hz(Some(1_000_000.0)), "1.0 MHz");
        assert_eq!(format_rate_hz(Some(1_725_900.0)), "1.7 MHz");
        assert_eq!(format_rate_hz(Some(1_000_000_000.0)), "1.0 GHz");
        assert_eq!(format_rate_hz(Some(1_000_000_000_000.0)), "1.0 THz");
        assert_eq!(format_rate_hz(Some(999_499.0)), "999 kHz");
        assert_eq!(format_rate_hz(Some(999_500.0)), "1.0 MHz");
        assert_eq!(format_rate_hz(Some(999_999.9)), "1.0 MHz");
        assert_eq!(format_rate_hz(Some(0.2)), "0.2 Hz");
        assert_eq!(format_rate_hz(Some(0.0)), "0 Hz");
        assert_eq!(format_rate_hz(Some(0.02)), "<0.1 Hz");
        assert_eq!(format_rate_hz(Some(1.0e15)), "1.00e15 Hz");
        assert_eq!(format_rate_hz(Some(-1.0)), "Unavailable");
        assert_eq!(format_rate_hz(Some(f64::NAN)), "Unavailable");
        assert_eq!(format_rate_hz(Some(f64::INFINITY)), "Unavailable");
        assert_eq!(format_rate_hz(Some(f64::NEG_INFINITY)), "Unavailable");
    }

    #[test]
    fn durations_scale_from_microseconds_to_days() {
        assert_eq!(format_duration(None), "Unavailable");
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(0))),
            "0 ms"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(1))),
            "1 µs"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(999))),
            "999 µs"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(1_000))),
            "1 ms"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(1_500))),
            "1.5 ms"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(3_629))),
            "3.63 ms"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(999_994))),
            "999.99 ms"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(999_999))),
            "1 s"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(1_500_000))),
            "1.5 s"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(59_980_000))),
            "59.98 s"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(60_000_000))),
            "1m"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(90_000_000))),
            "1m 30s"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(3_600_000_000))),
            "1h"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(5_400_000_000))),
            "1h 30m"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(1_500_000_000_000))),
            "17d 8h 40m"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Microseconds(86_400_000_000))),
            "1d"
        );
        let huge = format_duration(Some(DurationInput::Microseconds(u128::MAX)));
        assert!(huge.contains('d'), "{huge}");
        assert_eq!(
            format_duration(Some(DurationInput::Milliseconds(25))),
            "25 ms"
        );
        assert_eq!(
            format_duration(Some(DurationInput::FractionalMilliseconds(
                3.6294169999999997
            ))),
            "3.63 ms"
        );
        assert_eq!(
            format_duration(Some(DurationInput::FractionalMilliseconds(0.001))),
            "1 µs"
        );
        assert_eq!(
            format_duration(Some(DurationInput::FractionalMilliseconds(0.005))),
            "5 µs"
        );
        assert_eq!(
            format_duration(Some(DurationInput::FractionalMilliseconds(0.0))),
            "0 ms"
        );
        assert_eq!(format_duration(Some(DurationInput::Seconds(10.0))), "10 s");
        assert_eq!(
            format_duration(Some(DurationInput::Seconds(0.0025))),
            "2.5 ms"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Time(Duration::from_millis(50)))),
            "50 ms"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Time(Duration::from_secs(125)))),
            "2m 5s"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Time(Duration::from_micros(
                1_500_000_000_000
            )))),
            "17d 8h 40m"
        );
        assert_eq!(
            format_duration(Some(DurationInput::FractionalMilliseconds(f64::NAN))),
            "Unavailable"
        );
        assert_eq!(
            format_duration(Some(DurationInput::FractionalMilliseconds(-1.0))),
            "Unavailable"
        );
        assert_eq!(
            format_duration(Some(DurationInput::Seconds(f64::INFINITY))),
            "Unavailable"
        );
    }
}
