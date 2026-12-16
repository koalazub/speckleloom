use crate::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShakerAmplifierPower {
    Off,
    On,
}

impl ShakerAmplifierPower {
    pub(crate) fn is_on(self) -> bool {
        matches!(self, Self::On)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::On => "ON",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BenchSectionToggle {
    MasterAutoSetup,
    CameraConnect,
    HotPixelCalibration,
    Wavegen,
    Scope,
}

pub(crate) fn instrument_setup_token(state: &native_instruments::InstrumentSetupState) -> String {
    match state {
        native_instruments::InstrumentSetupState::Idle => "idle".to_owned(),
        native_instruments::InstrumentSetupState::Staged { .. } => "staged, output off".to_owned(),
        native_instruments::InstrumentSetupState::Armed { .. } => "armed, output on".to_owned(),
        native_instruments::InstrumentSetupState::Unreachable => "not connected on USB".to_owned(),
        native_instruments::InstrumentSetupState::Failed { .. } => "failed".to_owned(),
    }
}

pub(crate) fn scope_setup_token(state: &native_instruments::InstrumentSetupState) -> String {
    match state {
        native_instruments::InstrumentSetupState::Idle => "idle".to_owned(),
        native_instruments::InstrumentSetupState::Staged { .. }
        | native_instruments::InstrumentSetupState::Armed { .. } => "verified".to_owned(),
        native_instruments::InstrumentSetupState::Unreachable => "not connected on USB".to_owned(),
        native_instruments::InstrumentSetupState::Failed { .. } => "failed".to_owned(),
    }
}

pub(crate) fn union_bench_targets(
    left: native_instruments::BenchInstrumentTargets,
    right: native_instruments::BenchInstrumentTargets,
) -> native_instruments::BenchInstrumentTargets {
    native_instruments::BenchInstrumentTargets::from_sections(
        left.includes_wavegen() || right.includes_wavegen(),
        left.includes_scope() || right.includes_scope(),
    )
}

pub(crate) fn bench_display_token(state: &native_instruments::InstrumentDisplayState) -> String {
    match state {
        native_instruments::InstrumentDisplayState::Unknown => "unknown".to_owned(),
        native_instruments::InstrumentDisplayState::Unreachable => {
            "not connected on USB".to_owned()
        }
        native_instruments::InstrumentDisplayState::Failed { .. } => "failed".to_owned(),
        native_instruments::InstrumentDisplayState::DarkConfirmed => "dark confirmed".to_owned(),
        native_instruments::InstrumentDisplayState::BlankedConfirmed => {
            "blanked confirmed".to_owned()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BenchInstrumentIssue {
    NotFound,
    Failed(String),
}

pub(crate) fn bench_starting_message(message: &str) -> bool {
    message
        .trim()
        .eq_ignore_ascii_case("bench instruments are starting")
}

pub(crate) fn display_issue(
    state: &native_instruments::InstrumentDisplayState,
) -> Option<BenchInstrumentIssue> {
    match state {
        native_instruments::InstrumentDisplayState::Unreachable => {
            Some(BenchInstrumentIssue::NotFound)
        }
        native_instruments::InstrumentDisplayState::Failed { message }
            if !bench_starting_message(message) =>
        {
            Some(BenchInstrumentIssue::Failed(message.clone()))
        }
        native_instruments::InstrumentDisplayState::Failed { .. }
        | native_instruments::InstrumentDisplayState::Unknown
        | native_instruments::InstrumentDisplayState::DarkConfirmed
        | native_instruments::InstrumentDisplayState::BlankedConfirmed => None,
    }
}

pub(crate) fn setup_issue(
    state: &native_instruments::InstrumentSetupState,
) -> Option<BenchInstrumentIssue> {
    match state {
        native_instruments::InstrumentSetupState::Unreachable => {
            Some(BenchInstrumentIssue::NotFound)
        }
        native_instruments::InstrumentSetupState::Failed { message, .. }
            if !bench_starting_message(message) =>
        {
            Some(BenchInstrumentIssue::Failed(message.clone()))
        }
        native_instruments::InstrumentSetupState::Failed { .. }
        | native_instruments::InstrumentSetupState::Idle
        | native_instruments::InstrumentSetupState::Staged { .. }
        | native_instruments::InstrumentSetupState::Armed { .. } => None,
    }
}

pub(crate) fn merge_bench_issue(
    current: &mut Option<BenchInstrumentIssue>,
    next: Option<BenchInstrumentIssue>,
) {
    match next {
        Some(BenchInstrumentIssue::Failed(message)) => {
            if !matches!(current, Some(BenchInstrumentIssue::Failed(_))) {
                *current = Some(BenchInstrumentIssue::Failed(message));
            }
        }
        Some(BenchInstrumentIssue::NotFound) => {
            if current.is_none() {
                *current = Some(BenchInstrumentIssue::NotFound);
            }
        }
        None => {}
    }
}

pub(crate) fn ensure_sentence_period(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.ends_with(['.', '!', '?']) {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.")
    }
}

pub(crate) fn command_problem_alert(
    problem: &command_state::CommandProblem,
) -> design_controls::AlertState {
    use crate::command_state::{NoticeSeverity, NoticeTopic};
    let tone = match problem.severity {
        NoticeSeverity::Warning => design_controls::AlertTone::Warning,
        NoticeSeverity::Failure => design_controls::AlertTone::Danger,
        NoticeSeverity::Progress => design_controls::AlertTone::Warning,
    };
    let title = match (problem.severity, problem.topic) {
        (NoticeSeverity::Failure, NoticeTopic::Preview) => "Preview command failed",
        (NoticeSeverity::Warning, NoticeTopic::Preview) => "Preview needs attention",
        (NoticeSeverity::Failure, NoticeTopic::Recording) => "Recording problem",
        (NoticeSeverity::Warning, NoticeTopic::Recording) => "Recording needs attention",
        (NoticeSeverity::Failure, NoticeTopic::Rerun) => "Rerun problem",
        (NoticeSeverity::Warning, NoticeTopic::Rerun) => "Rerun needs attention",
        (NoticeSeverity::Failure, NoticeTopic::Session) => "Command failed",
        (NoticeSeverity::Warning, NoticeTopic::Session) => "Session needs attention",
        (NoticeSeverity::Progress, _) => "Status",
    };
    let message = ensure_sentence_period(&normalize_sentence_joins(problem.message.trim()));
    design_controls::AlertState::new(tone, title, message)
}

pub(crate) fn recording_preparation_alert(
    snapshot: &RecordingPreparationSnapshot,
) -> Option<design_controls::AlertState> {
    match snapshot {
        RecordingPreparationSnapshot::Failed { message, .. } => {
            Some(design_controls::AlertState::danger(
                "Recording preparation failed",
                ensure_sentence_period(message),
            ))
        }
        RecordingPreparationSnapshot::Cancelled { message, .. } => {
            Some(design_controls::AlertState::warning(
                "Recording preparation cancelled",
                ensure_sentence_period(message),
            ))
        }
        RecordingPreparationSnapshot::Idle
        | RecordingPreparationSnapshot::CalibratingHotPixels { .. }
        | RecordingPreparationSnapshot::DarkeningDisplays { .. }
        | RecordingPreparationSnapshot::ArmingBench { .. } => None,
    }
}

pub(crate) fn bench_instrument_alert(
    targets: native_instruments::BenchInstrumentTargets,
    darken_displays: bool,
    bench: &native_instruments::BenchInstrumentsUpdate,
) -> Option<design_controls::AlertState> {
    if !darken_displays && targets.is_empty() {
        return None;
    }
    let mut wavegen = None;
    let mut scope = None;
    if darken_displays {
        merge_bench_issue(&mut wavegen, display_issue(&bench.wavegen_display));
        merge_bench_issue(&mut scope, display_issue(&bench.scope_display));
    }
    if targets.includes_wavegen() {
        merge_bench_issue(&mut wavegen, setup_issue(&bench.wavegen_setup));
    }
    if targets.includes_scope() {
        merge_bench_issue(&mut scope, setup_issue(&bench.scope_setup));
    }
    if wavegen.is_none() && scope.is_none() {
        return None;
    }
    let mut body_lines = Vec::new();
    let mut failed_count = 0usize;
    let mut missing_count = 0usize;
    for (instrument, issue) in [("Waveform generator", &wavegen), ("Oscilloscope", &scope)] {
        match issue {
            Some(BenchInstrumentIssue::Failed(message)) => {
                failed_count += 1;
                body_lines.push(ui_design::concise_instrument_message(instrument, message));
            }
            Some(BenchInstrumentIssue::NotFound) => {
                missing_count += 1;
                body_lines.push(format!("{instrument} is not connected on USB."));
            }
            None => {}
        }
    }
    let tone = if failed_count > 0 {
        design_controls::AlertTone::Danger
    } else {
        design_controls::AlertTone::Warning
    };
    let title = match (failed_count, missing_count) {
        (2, _) => "Bench instruments failed",
        (1, 1) => "Bench instruments need attention",
        (1, 0) => "Bench instrument failed",
        (0, 2) => "Bench instruments not connected",
        (0, 1) => "Bench instrument not connected",
        _ => "Bench instruments need attention",
    };
    let needs_guidance = missing_count > 0
        || (failed_count > 0
            && !body_lines
                .iter()
                .all(|line| ui_design::message_has_recovery_guidance(line)));
    let detail = if needs_guidance {
        if missing_count > 0 {
            Some("Reconnect the USB hub or instrument, then choose Recheck USB.")
        } else {
            Some("Check the bench settings, then choose Recheck USB.")
        }
    } else {
        None
    };
    let alert = design_controls::AlertState::new(tone, title, "").with_lines(body_lines);
    Some(match detail {
        Some(detail) => alert.with_detail(detail),
        None => alert,
    })
}

pub(crate) fn normalize_sentence_joins(message: &str) -> String {
    let mut normalized = String::with_capacity(message.len());
    let mut characters = message.trim().chars().peekable();
    while let Some(character) = characters.next() {
        if character != '.' {
            normalized.push(character);
            continue;
        }
        let mut following = characters.clone();
        let mut following_is_space = false;
        while following
            .peek()
            .is_some_and(|next| *next == '.' || *next == ' ')
        {
            following_is_space = following.next() == Some(' ');
        }
        if following.peek().is_some() && !following_is_space {
            normalized.push('.');
            continue;
        }
        while normalized.ends_with(' ') {
            normalized.pop();
        }
        normalized.push('.');
        characters = following;
        if characters.peek().is_some() {
            normalized.push(' ');
        }
    }
    normalized
}
