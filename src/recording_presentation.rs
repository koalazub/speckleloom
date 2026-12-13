use std::path::Path;
use std::time::{Duration, Instant};

use crate::capture_protocol::wire::RecordingPhase;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingTone {
    Normal,
    Live,
    Success,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingPresentation {
    pub status: &'static str,
    pub symbol: &'static str,
    pub tone: RecordingTone,
    pub name: String,
    pub context: String,
    pub editable: bool,
    pub note: &'static str,
}

impl RecordingPresentation {
    pub fn from_state(
        phase: Option<RecordingPhase>,
        active: bool,
        recording_file: Option<&str>,
        pending: Option<&Path>,
        output_folder_name: &str,
    ) -> Self {
        let editable = !matches!(
            phase,
            Some(RecordingPhase::Starting | RecordingPhase::Recording | RecordingPhase::Flushing)
        );
        let pending_name = pending
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned());
        let recorded_name = match phase {
            Some(
                RecordingPhase::Starting
                | RecordingPhase::Recording
                | RecordingPhase::Flushing
                | RecordingPhase::Completed
                | RecordingPhase::Failed,
            ) => recording_file.map(str::to_owned),
            _ => None,
        };
        let name = if editable {
            pending_name
                .or(recorded_name)
                .unwrap_or_else(|| "Automatic name".into())
        } else {
            recorded_name
                .or(pending_name)
                .unwrap_or_else(|| "Automatic name".into())
        };
        let context = if pending.is_some() && editable {
            "Chosen for the next recording".to_owned()
        } else {
            format!("Saves in {output_folder_name}")
        };
        let tone = match phase {
            Some(RecordingPhase::Failed) => RecordingTone::Danger,
            Some(RecordingPhase::Completed) => RecordingTone::Success,
            Some(
                RecordingPhase::Starting | RecordingPhase::Recording | RecordingPhase::Flushing,
            ) => RecordingTone::Live,
            _ => RecordingTone::Normal,
        };
        let note = match phase {
            Some(RecordingPhase::Failed) => "Check the save folder, then start another recording.",
            Some(RecordingPhase::Completed) => "Recording saved. The preview keeps running.",
            Some(
                RecordingPhase::Recording | RecordingPhase::Starting | RecordingPhase::Flushing,
            ) => "Recording does not stop the preview. Stop the preview to end the session.",
            _ if active => "Stop the preview to end the session, or record events to an MCAP file.",
            _ => "Start the preview, then record events to an MCAP file.",
        };
        Self {
            status: recording_summary(phase),
            symbol: recording_symbol(phase),
            tone,
            name,
            context,
            editable,
            note,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordingTimebase {
    Wall { started_at: Instant },
    Sensor { started_at: Instant, start_us: u64 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecordingClock {
    timebase: Option<RecordingTimebase>,
}

impl RecordingClock {
    pub fn observe(
        &mut self,
        phase: Option<RecordingPhase>,
        sensor_clock_us: Option<u64>,
        now: Instant,
    ) {
        let active = matches!(
            phase,
            Some(RecordingPhase::Starting | RecordingPhase::Recording | RecordingPhase::Flushing)
        );
        if !active {
            self.timebase = None;
            return;
        }
        if self.timebase.is_none() {
            self.timebase = Some(match sensor_clock_us {
                Some(start_us) => RecordingTimebase::Sensor {
                    started_at: now,
                    start_us,
                },
                None => RecordingTimebase::Wall { started_at: now },
            });
        }
    }

    pub fn elapsed(&self, now: Instant, sensor_clock_us: Option<u64>) -> Option<Duration> {
        match self.timebase? {
            RecordingTimebase::Wall { started_at } => {
                Some(now.saturating_duration_since(started_at))
            }
            RecordingTimebase::Sensor {
                started_at,
                start_us,
            } => sensor_clock_us
                .filter(|current_us| *current_us >= start_us)
                .map(|current_us| Duration::from_micros(current_us - start_us))
                .or_else(|| Some(now.saturating_duration_since(started_at))),
        }
    }
}

pub fn format_elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 3_600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3_600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }
}

pub fn recording_summary(phase: Option<RecordingPhase>) -> &'static str {
    match phase {
        Some(RecordingPhase::Idle) => "Not recording",
        Some(RecordingPhase::Starting) => "Starting recording…",
        Some(RecordingPhase::Recording) => "Recording",
        Some(RecordingPhase::Flushing) => "Saving recording…",
        Some(RecordingPhase::Completed) => "Recording saved",
        Some(RecordingPhase::Failed) => "Recording failed",
        None => "Recording status unavailable",
        Some(_) => "Recording status unavailable",
    }
}

pub fn recording_symbol(phase: Option<RecordingPhase>) -> &'static str {
    match phase {
        Some(RecordingPhase::Starting | RecordingPhase::Recording | RecordingPhase::Flushing) => {
            "●"
        }
        Some(RecordingPhase::Completed) => "✓",
        Some(RecordingPhase::Failed) => "!",
        Some(RecordingPhase::Idle) | None => "○",
        Some(_) => "○",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        RecordingClock, RecordingPresentation, RecordingTone, format_elapsed, recording_summary,
        recording_symbol,
    };
    use crate::capture_protocol::wire::RecordingPhase;
    use std::path::Path;
    use std::time::{Duration, Instant};

    #[test]
    fn presentation_covers_every_phase_and_pending_name_precedence() {
        for phase in [
            RecordingPhase::Idle,
            RecordingPhase::Starting,
            RecordingPhase::Recording,
            RecordingPhase::Flushing,
            RecordingPhase::Completed,
            RecordingPhase::Failed,
        ] {
            let presentation = RecordingPresentation::from_state(
                Some(phase),
                true,
                Some("trial.mcap"),
                None,
                "Trials",
            );
            assert!(!presentation.name.is_empty());
            assert!(!presentation.status.is_empty());
            assert!(!presentation.note.is_empty());
            assert_eq!(
                !presentation.editable,
                matches!(
                    phase,
                    RecordingPhase::Starting | RecordingPhase::Recording | RecordingPhase::Flushing
                )
            );
        }
        let pending = RecordingPresentation::from_state(
            Some(RecordingPhase::Idle),
            true,
            None,
            Some(Path::new("/tmp/chosen.mcap")),
            "Trials",
        );
        assert_eq!(pending.name, "chosen.mcap");
        assert_eq!(pending.context, "Chosen for the next recording");
        let automatic = RecordingPresentation::from_state(
            Some(RecordingPhase::Idle),
            true,
            None,
            None,
            "Trials",
        );
        assert_eq!(automatic.name, "Automatic name");
        assert_eq!(automatic.context, "Saves in Trials");
        let completed = RecordingPresentation::from_state(
            Some(RecordingPhase::Completed),
            false,
            Some("saved.mcap"),
            None,
            "Trials",
        );
        assert_eq!(completed.name, "saved.mcap");
        assert_eq!(completed.tone, RecordingTone::Success);
        let completed_with_pending = RecordingPresentation::from_state(
            Some(RecordingPhase::Completed),
            false,
            Some("saved.mcap"),
            Some(Path::new("/tmp/next.mcap")),
            "Trials",
        );
        assert_eq!(completed_with_pending.name, "next.mcap");
        assert_eq!(
            completed_with_pending.context,
            "Chosen for the next recording"
        );
        let failed_with_pending = RecordingPresentation::from_state(
            Some(RecordingPhase::Failed),
            false,
            Some("failed.mcap"),
            Some(Path::new("/tmp/retry.mcap")),
            "Trials",
        );
        assert_eq!(failed_with_pending.name, "retry.mcap");
        let recording_with_pending = RecordingPresentation::from_state(
            Some(RecordingPhase::Recording),
            true,
            Some("live.mcap"),
            Some(Path::new("/tmp/next.mcap")),
            "Trials",
        );
        assert_eq!(recording_with_pending.name, "live.mcap");
        let failed = RecordingPresentation::from_state(
            Some(RecordingPhase::Failed),
            false,
            Some("failed.mcap"),
            None,
            "Trials",
        );
        assert_eq!(failed.tone, RecordingTone::Danger);
    }

    #[test]
    fn summaries_and_symbols_match_the_phase() {
        assert_eq!(
            recording_summary(Some(RecordingPhase::Idle)),
            "Not recording"
        );
        assert_eq!(recording_symbol(Some(RecordingPhase::Idle)), "○");
        assert_eq!(recording_summary(None), "Recording status unavailable");
    }

    #[test]
    fn recording_clock_prefers_sensor_time_and_clears_after_stop() {
        let started = Instant::now();
        let mut clock = RecordingClock::default();
        clock.observe(Some(RecordingPhase::Recording), Some(1_000), started);
        assert_eq!(
            clock.elapsed(started + Duration::from_secs(9), Some(2_500_000)),
            Some(Duration::from_millis(2_499))
        );
        clock.observe(Some(RecordingPhase::Recording), Some(2_500_000), started);
        clock.observe(Some(RecordingPhase::Completed), Some(2_500_000), started);
        assert_eq!(clock.elapsed(started, Some(2_500_000)), None);
    }

    #[test]
    fn recording_clock_falls_back_to_wall_time_without_a_sensor_clock() {
        let started = Instant::now();
        let mut clock = RecordingClock::default();
        clock.observe(Some(RecordingPhase::Starting), None, started);
        assert_eq!(
            clock.elapsed(started + Duration::from_millis(1_500), None),
            Some(Duration::from_millis(1_500))
        );
    }

    #[test]
    fn elapsed_labels_stay_compact_and_extend_to_hours() {
        assert_eq!(format_elapsed(Duration::from_secs(9)), "00:09");
        assert_eq!(format_elapsed(Duration::from_secs(125)), "02:05");
        assert_eq!(format_elapsed(Duration::from_secs(3_725)), "1:02:05");
    }
}
