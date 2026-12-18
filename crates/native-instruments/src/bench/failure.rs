use crate::instrument::{
    InstrumentDisplayState, InstrumentKind, InstrumentSetupState, now_unix_ms,
};
use crate::scpi::error::InstrumentError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchFailureTarget {
    WaveformGenerator,
    Oscilloscope,
    Bench,
}

impl BenchFailureTarget {
    fn for_instrument(kind: InstrumentKind) -> Self {
        match kind {
            InstrumentKind::WaveformGenerator => Self::WaveformGenerator,
            InstrumentKind::Oscilloscope => Self::Oscilloscope,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::WaveformGenerator => "waveform_generator",
            Self::Oscilloscope => "oscilloscope",
            Self::Bench => "bench",
        }
    }
}

const FAILURE_DETAIL_MAX_CHARS: usize = 1024;

pub(crate) fn bounded_failure_detail(detail: String) -> String {
    if detail.chars().count() <= FAILURE_DETAIL_MAX_CHARS {
        return detail;
    }
    detail.chars().take(FAILURE_DETAIL_MAX_CHARS).collect()
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{summary} {guidance}")]
pub struct BenchFailure {
    pub target: BenchFailureTarget,
    pub operation: &'static str,
    pub summary: String,
    pub guidance: String,
    pub technical_detail: String,
}

impl BenchFailure {
    pub fn new(
        target: BenchFailureTarget,
        operation: &'static str,
        summary: impl Into<String>,
        guidance: impl Into<String>,
        technical_detail: impl Into<String>,
    ) -> Self {
        Self {
            target,
            operation,
            summary: summary.into(),
            guidance: guidance.into(),
            technical_detail: bounded_failure_detail(technical_detail.into()),
        }
    }

    pub fn for_instrument(
        kind: InstrumentKind,
        operation: &'static str,
        summary: impl Into<String>,
        guidance: impl Into<String>,
        technical_detail: impl Into<String>,
    ) -> Self {
        Self::new(
            BenchFailureTarget::for_instrument(kind),
            operation,
            summary,
            guidance,
            technical_detail,
        )
    }

    pub fn user_message(&self) -> String {
        self.to_string()
    }

    pub fn log(&self) {
        let line = format!(
            "bench failure | unix_ms={} | target={} | operation={} | summary={} | guidance={} | technical_detail={}",
            now_unix_ms(),
            self.target.label(),
            self.operation,
            self.summary,
            self.guidance,
            self.technical_detail
        );
        eprintln!("{line}");
        append_bench_log(&line);
    }
}

const BENCH_LOG_MAX_BYTES: u64 = 512 * 1024;

pub(crate) fn append_bench_log(line: &str) {
    use std::io::Write;
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let directory = std::path::PathBuf::from(home).join("Library/Logs/Prophesee Capture");
    let path = directory.join("bench.log");
    if let Ok(metadata) = std::fs::metadata(&path)
        && metadata.len() > BENCH_LOG_MAX_BYTES
    {
        let rotated = directory.join("bench.log.1");
        if let Err(error) = std::fs::remove_file(&rotated)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "could not remove rotated bench log {}: {error}",
                rotated.display()
            );
        }
        if let Err(error) = std::fs::rename(&path, rotated) {
            eprintln!("could not rotate bench log {}: {error}", path.display());
        }
    }
    if let Err(error) = std::fs::create_dir_all(&directory) {
        eprintln!(
            "could not create bench log directory {}: {error}",
            directory.display()
        );
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    if let Err(error) = writeln!(file, "{line}") {
        eprintln!("could not append bench log {}: {error}", path.display());
    }
}

pub(crate) fn failed_setup_state(failure: BenchFailure) -> InstrumentSetupState {
    failure.log();
    InstrumentSetupState::Failed {
        message: failure.user_message(),
        technical_detail: failure.technical_detail.clone(),
    }
}

pub(crate) fn failed_display_state(failure: BenchFailure) -> InstrumentDisplayState {
    failure.log();
    InstrumentDisplayState::Failed {
        message: failure.user_message(),
    }
}

pub(crate) fn communication_failure(
    kind: InstrumentKind,
    operation: &'static str,
    summary: impl Into<String>,
    technical_detail: impl Into<String>,
) -> BenchFailure {
    BenchFailure::for_instrument(
        kind,
        operation,
        summary,
        format!(
            "Check the {} USB connection and power, then choose Recheck USB and retry.",
            kind.name()
        ),
        technical_detail,
    )
}

pub(crate) fn identity_failure(
    kind: InstrumentKind,
    operation: &'static str,
    technical_detail: impl Into<String>,
) -> BenchFailure {
    BenchFailure::for_instrument(
        kind,
        operation,
        format!("The {} could not be identified over USB.", kind.name()),
        format!(
            "Reconnect the {} and check its power, then choose Recheck USB.",
            kind.name()
        ),
        technical_detail,
    )
}

pub(crate) fn rejected_command_failure(
    kind: InstrumentKind,
    operation: &'static str,
    summary: impl Into<String>,
    guidance: impl Into<String>,
    command: &str,
    error: &InstrumentError,
) -> BenchFailure {
    BenchFailure::for_instrument(
        kind,
        operation,
        summary,
        guidance,
        format!("command={command:?} error={error}"),
    )
}

pub(crate) fn ensure_period(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.ends_with(['.', '!', '?']) {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.")
    }
}

pub(crate) fn join_sentences(parts: impl IntoIterator<Item = String>) -> String {
    let mut joined = String::new();
    for part in parts {
        let sentence = ensure_period(&part);
        if sentence.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(&sentence);
    }
    joined
}
