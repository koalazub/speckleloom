use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountUnit {
    None,
    Events,
    Triggers,
    Packets,
    Samples,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurationInput {
    Time(Duration),
    Microseconds(u64),
    Milliseconds(u64),
    Seconds(u64),
}

pub fn format_binary_bytes(value: Option<u64>) -> String {
    match value {
        Some(bytes) => {
            const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
            let mut scaled = bytes as f64;
            let mut unit = 0usize;
            while scaled >= 1024.0 && unit + 1 < UNITS.len() {
                scaled /= 1024.0;
                unit += 1;
            }
            if unit == 0 {
                format!("{bytes} B")
            } else {
                let label = UNITS.get(unit).copied().unwrap_or("B");
                format!("{scaled:.1} {label}")
            }
        }
        None => "—".to_owned(),
    }
}

pub fn format_count(value: Option<u64>, unit: CountUnit) -> String {
    let Some(value) = value else {
        return "—".to_owned();
    };
    let suffix = match unit {
        CountUnit::None => "",
        CountUnit::Events => " events",
        CountUnit::Triggers => " triggers",
        CountUnit::Packets => " packets",
        CountUnit::Samples => " samples",
    };
    format!("{value}{suffix}")
}

pub fn format_rate_hz(value: Option<f64>) -> String {
    match value {
        Some(rate) if rate.is_finite() => {
            if rate >= 1_000_000.0 {
                format!("{:.2} MHz", rate / 1_000_000.0)
            } else if rate >= 1_000.0 {
                format!("{:.1} kHz", rate / 1_000.0)
            } else {
                format!("{rate:.1} Hz")
            }
        }
        _ => "—".to_owned(),
    }
}

pub fn format_duration(value: Option<DurationInput>) -> String {
    let Some(value) = value else {
        return "—".to_owned();
    };
    let microseconds = match value {
        DurationInput::Time(duration) => u64::try_from(duration.as_micros()).unwrap_or(u64::MAX),
        DurationInput::Microseconds(value) => value,
        DurationInput::Milliseconds(value) => value.saturating_mul(1_000),
        DurationInput::Seconds(value) => value.saturating_mul(1_000_000),
    };
    if microseconds >= 1_000_000 {
        format!("{:.3} s", microseconds as f64 / 1_000_000.0)
    } else if microseconds >= 1_000 {
        format!("{:.2} ms", microseconds as f64 / 1_000.0)
    } else {
        format!("{microseconds} µs")
    }
}
