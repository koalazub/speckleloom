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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingPhaseClass {
    Unavailable,
    Idle,
    Active,
    Completed,
    Failed,
}

impl RecordingPhaseClass {
    pub fn from_phase(phase: Option<RecordingPhase>) -> Self {
        match phase {
            None => Self::Unavailable,
            Some(RecordingPhase::Idle) => Self::Idle,
            Some(
                RecordingPhase::Starting | RecordingPhase::Recording | RecordingPhase::Flushing,
            ) => Self::Active,
            Some(RecordingPhase::Completed) => Self::Completed,
            Some(RecordingPhase::Failed) => Self::Failed,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

pub fn phase_is_active(phase: Option<RecordingPhase>) -> bool {
    RecordingPhaseClass::from_phase(phase).is_active()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewActivity {
    Inactive,
    Active,
}

impl PreviewActivity {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

impl From<bool> for PreviewActivity {
    fn from(active: bool) -> Self {
        if active { Self::Active } else { Self::Inactive }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RecordingPresentationInput<'a> {
    pub phase: Option<RecordingPhase>,
    pub preview: PreviewActivity,
    pub recording_file: Option<&'a str>,
    pub pending: Option<&'a Path>,
    pub output_folder_name: &'a str,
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
        Self::from_input(RecordingPresentationInput {
            phase,
            preview: PreviewActivity::from(active),
            recording_file,
            pending,
            output_folder_name,
        })
    }

    pub fn from_input(input: RecordingPresentationInput<'_>) -> Self {
        let class = RecordingPhaseClass::from_phase(input.phase);
        let editable = !phase_is_active(input.phase);
        let pending_name = input
            .pending
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned());
        let recorded_name = match class {
            RecordingPhaseClass::Active
            | RecordingPhaseClass::Completed
            | RecordingPhaseClass::Failed => input.recording_file.map(str::to_owned),
            RecordingPhaseClass::Unavailable | RecordingPhaseClass::Idle => None,
        };
        let name = match if phase_is_active(input.phase) {
            recorded_name.or(pending_name)
        } else {
            pending_name.or(recorded_name)
        } {
            Some(name) => name,
            None => "Automatic name".into(),
        };
        let context = if input.pending.is_some() && editable {
            "Chosen for the next recording".to_owned()
        } else {
            format!("Saves in {}", input.output_folder_name)
        };
        let tone = match class {
            RecordingPhaseClass::Failed => RecordingTone::Danger,
            RecordingPhaseClass::Completed => RecordingTone::Success,
            RecordingPhaseClass::Active => RecordingTone::Live,
            RecordingPhaseClass::Unavailable | RecordingPhaseClass::Idle => RecordingTone::Normal,
        };
        let note = match class {
            RecordingPhaseClass::Failed => "Check the save folder, then start another recording.",
            RecordingPhaseClass::Completed => "Recording saved. The preview keeps running.",
            RecordingPhaseClass::Active => {
                "Recording does not stop the preview. Stop the preview to end the session."
            }
            RecordingPhaseClass::Unavailable | RecordingPhaseClass::Idle
                if input.preview.is_active() =>
            {
                "Stop the preview to end the session, or record events to an MCAP file."
            }
            RecordingPhaseClass::Unavailable | RecordingPhaseClass::Idle => {
                "Start the preview, then record events to an MCAP file."
            }
        };
        Self {
            status: recording_summary(input.phase),
            symbol: recording_symbol(input.phase),
            tone,
            name,
            context,
            editable,
            note,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingClockSource {
    Wall,
    Sensor(Option<u64>),
}

impl From<Option<u64>> for RecordingClockSource {
    fn from(sensor_clock_us: Option<u64>) -> Self {
        match sensor_clock_us {
            Some(sensor_clock_us) => Self::Sensor(Some(sensor_clock_us)),
            None => Self::Wall,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingClockError {
    Inactive,
    SensorClockUnavailable,
    SensorClockRegressed { start_us: u64, current_us: u64 },
}

impl std::fmt::Display for RecordingClockError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Inactive => formatter.write_str("recording is not active"),
            Self::SensorClockUnavailable => formatter.write_str("sensor clock is unavailable"),
            Self::SensorClockRegressed {
                start_us,
                current_us,
            } => write!(
                formatter,
                "sensor clock regressed from {start_us} µs to {current_us} µs"
            ),
        }
    }
}

impl std::error::Error for RecordingClockError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingClockUpdate {
    Inactive,
    Started,
    Active,
    Rejected(RecordingClockError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordingTimebase {
    Wall { started_at: Instant },
    Sensor { start_us: u64 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecordingClock {
    timebase: Option<RecordingTimebase>,
}

impl RecordingClock {
    pub fn observe(
        &mut self,
        phase: Option<RecordingPhase>,
        source: impl Into<RecordingClockSource>,
        now: Instant,
    ) -> RecordingClockUpdate {
        let source = source.into();
        if !phase_is_active(phase) {
            self.timebase = None;
            return RecordingClockUpdate::Inactive;
        }
        let Some(timebase) = self.timebase else {
            return match source {
                RecordingClockSource::Wall => {
                    self.timebase = Some(RecordingTimebase::Wall { started_at: now });
                    RecordingClockUpdate::Started
                }
                RecordingClockSource::Sensor(Some(start_us)) => {
                    self.timebase = Some(RecordingTimebase::Sensor { start_us });
                    RecordingClockUpdate::Started
                }
                RecordingClockSource::Sensor(None) => {
                    RecordingClockUpdate::Rejected(RecordingClockError::SensorClockUnavailable)
                }
            };
        };
        match (timebase, source) {
            (RecordingTimebase::Sensor { .. }, RecordingClockSource::Sensor(None)) => {
                RecordingClockUpdate::Rejected(RecordingClockError::SensorClockUnavailable)
            }
            (
                RecordingTimebase::Sensor { start_us },
                RecordingClockSource::Sensor(Some(current_us)),
            ) if current_us < start_us => {
                RecordingClockUpdate::Rejected(RecordingClockError::SensorClockRegressed {
                    start_us,
                    current_us,
                })
            }
            (RecordingTimebase::Wall { .. }, RecordingClockSource::Wall)
            | (RecordingTimebase::Wall { .. }, RecordingClockSource::Sensor(_))
            | (RecordingTimebase::Sensor { .. }, RecordingClockSource::Wall)
            | (RecordingTimebase::Sensor { .. }, RecordingClockSource::Sensor(Some(_))) => {
                RecordingClockUpdate::Active
            }
        }
    }

    pub fn elapsed(&self, now: Instant, sensor_clock_us: Option<u64>) -> Option<Duration> {
        match self.elapsed_result(now, sensor_clock_us) {
            Ok(duration) => Some(duration),
            Err(_) => None,
        }
    }

    pub fn elapsed_result(
        &self,
        now: Instant,
        sensor_clock_us: Option<u64>,
    ) -> Result<Duration, RecordingClockError> {
        match self.timebase.ok_or(RecordingClockError::Inactive)? {
            RecordingTimebase::Wall { started_at } => Ok(now.saturating_duration_since(started_at)),
            RecordingTimebase::Sensor { start_us } => {
                let current_us =
                    sensor_clock_us.ok_or(RecordingClockError::SensorClockUnavailable)?;
                if current_us < start_us {
                    return Err(RecordingClockError::SensorClockRegressed {
                        start_us,
                        current_us,
                    });
                }
                Ok(Duration::from_micros(current_us - start_us))
            }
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
    }
}

pub fn recording_symbol(phase: Option<RecordingPhase>) -> &'static str {
    match RecordingPhaseClass::from_phase(phase) {
        RecordingPhaseClass::Active => "●",
        RecordingPhaseClass::Completed => "✓",
        RecordingPhaseClass::Failed => "!",
        RecordingPhaseClass::Idle | RecordingPhaseClass::Unavailable => "○",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PreviewActivity, RecordingClock, RecordingClockError, RecordingClockSource,
        RecordingClockUpdate, RecordingPhaseClass, RecordingPresentation,
        RecordingPresentationInput, RecordingTone, format_elapsed, phase_is_active,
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
    fn typed_presentation_input_derives_editable_from_phase_and_handles_absent_phase() {
        assert!(!phase_is_active(None));
        assert!(phase_is_active(Some(RecordingPhase::Recording)));
        let presentation = RecordingPresentation::from_input(RecordingPresentationInput {
            phase: None,
            preview: PreviewActivity::Inactive,
            recording_file: Some("ignored.mcap"),
            pending: Some(Path::new("/tmp/pending.mcap")),
            output_folder_name: "Trials",
        });
        assert!(presentation.editable);
        assert_eq!(presentation.name, "pending.mcap");
        assert_eq!(presentation.status, "Recording status unavailable");
        assert_eq!(
            RecordingPhaseClass::from_phase(None),
            RecordingPhaseClass::Unavailable
        );
    }

    #[test]
    fn phase_class_maps_active_completed_failed_idle_and_unavailable() {
        assert_eq!(
            RecordingPhaseClass::from_phase(None),
            RecordingPhaseClass::Unavailable
        );
        assert_eq!(
            RecordingPhaseClass::from_phase(Some(RecordingPhase::Idle)),
            RecordingPhaseClass::Idle
        );
        for phase in [
            RecordingPhase::Starting,
            RecordingPhase::Recording,
            RecordingPhase::Flushing,
        ] {
            let class = RecordingPhaseClass::from_phase(Some(phase));
            assert_eq!(class, RecordingPhaseClass::Active);
            assert!(class.is_active());
            assert!(phase_is_active(Some(phase)));
        }
        assert_eq!(
            RecordingPhaseClass::from_phase(Some(RecordingPhase::Completed)),
            RecordingPhaseClass::Completed
        );
        assert_eq!(
            RecordingPhaseClass::from_phase(Some(RecordingPhase::Failed)),
            RecordingPhaseClass::Failed
        );

        assert!(!phase_is_active(None));
    }

    #[test]
    fn recording_clock_prefers_sensor_time_and_clears_after_stop() {
        let started = Instant::now();
        let mut clock = RecordingClock::default();
        assert_eq!(
            clock.observe(
                Some(RecordingPhase::Recording),
                RecordingClockSource::Sensor(Some(1_000)),
                started
            ),
            RecordingClockUpdate::Started
        );
        assert_eq!(
            clock.elapsed(started + Duration::from_secs(9), Some(2_500_000)),
            Some(Duration::from_millis(2_499))
        );
        assert_eq!(
            clock.observe(
                Some(RecordingPhase::Recording),
                RecordingClockSource::Sensor(Some(2_500_000)),
                started
            ),
            RecordingClockUpdate::Active
        );
        assert_eq!(
            clock.observe(
                Some(RecordingPhase::Completed),
                RecordingClockSource::Sensor(Some(2_500_000)),
                started
            ),
            RecordingClockUpdate::Inactive
        );
        assert_eq!(clock.elapsed(started, Some(2_500_000)), None);
        assert_eq!(
            clock.elapsed_result(started, Some(2_500_000)),
            Err(RecordingClockError::Inactive)
        );
    }

    #[test]
    fn recording_clock_falls_back_to_wall_time_without_a_sensor_clock() {
        let started = Instant::now();
        let mut clock = RecordingClock::default();
        assert_eq!(
            clock.observe(Some(RecordingPhase::Starting), None::<u64>, started),
            RecordingClockUpdate::Started
        );
        assert_eq!(
            clock.elapsed(started + Duration::from_millis(1_500), None),
            Some(Duration::from_millis(1_500))
        );
    }

    #[test]
    fn sensor_clock_rejects_missing_and_regressed_timestamps_without_wall_fallback() {
        let started = Instant::now();
        let mut clock = RecordingClock::default();
        assert_eq!(
            clock.observe(
                Some(RecordingPhase::Recording),
                RecordingClockSource::Sensor(Some(1_000)),
                started
            ),
            RecordingClockUpdate::Started
        );
        assert_eq!(clock.elapsed(started + Duration::from_secs(5), None), None);
        assert_eq!(
            clock.elapsed_result(started + Duration::from_secs(5), None),
            Err(RecordingClockError::SensorClockUnavailable)
        );
        assert_eq!(
            clock.elapsed(started + Duration::from_secs(5), Some(999)),
            None
        );
        assert_eq!(
            clock.elapsed_result(started + Duration::from_secs(5), Some(999)),
            Err(RecordingClockError::SensorClockRegressed {
                start_us: 1_000,
                current_us: 999
            })
        );
        assert_eq!(
            clock.observe(
                Some(RecordingPhase::Recording),
                RecordingClockSource::Sensor(Some(999)),
                started
            ),
            RecordingClockUpdate::Rejected(RecordingClockError::SensorClockRegressed {
                start_us: 1_000,
                current_us: 999
            })
        );
        let mut missing = RecordingClock::default();
        assert_eq!(
            missing.observe(
                Some(RecordingPhase::Starting),
                RecordingClockSource::Sensor(None),
                started
            ),
            RecordingClockUpdate::Rejected(RecordingClockError::SensorClockUnavailable)
        );
        assert_eq!(missing.elapsed(started, None), None);
    }

    #[test]
    fn elapsed_labels_stay_compact_and_extend_to_hours() {
        assert_eq!(format_elapsed(Duration::from_secs(9)), "00:09");
        assert_eq!(format_elapsed(Duration::from_secs(125)), "02:05");
        assert_eq!(format_elapsed(Duration::from_secs(3_725)), "1:02:05");
    }
}
