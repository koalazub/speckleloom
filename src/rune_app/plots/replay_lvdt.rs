use std::collections::VecDeque;

use capture_protocol_core::{ReplayLvdtBatch, ReplayLvdtStatus as WireReplayLvdtStatus};
use native_stream_types::{LvdtChannel, LvdtReplaySample};

use super::math::clamp_f64;
use super::needle_math::{
    DEFAULT_PREVIEW_WINDOW_S, LvdtTrace, MAX_PREVIEW_WINDOW_S, MIN_PREVIEW_WINDOW_S,
    NeedleCalibration,
};

pub const REPLAY_LVDT_UI_SAMPLE_CAPACITY: usize = 131_072;
pub const REPLAY_LVDT_MAX_SAMPLE_LAG_US: u64 = 250_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplayLvdtStatus {
    #[default]
    Inactive,
    Waiting,
    Absent,
    Unanchored,
    Aligned,
    Overflowed,
    Invalid,
}

impl ReplayLvdtStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::Waiting => "waiting",
            Self::Absent => "absent",
            Self::Unanchored => "unanchored",
            Self::Aligned => "aligned",
            Self::Overflowed => "overflowed",
            Self::Invalid => "invalid",
        }
    }

    fn from_wire(status: WireReplayLvdtStatus) -> Self {
        match status {
            WireReplayLvdtStatus::Absent => Self::Absent,
            WireReplayLvdtStatus::Unanchored => Self::Unanchored,
            WireReplayLvdtStatus::Aligned => Self::Aligned,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayLvdtModel {
    status: ReplayLvdtStatus,
    generation: u64,
    sequence: u64,
    channel: Option<LvdtChannel>,
    samples: VecDeque<LvdtReplaySample>,
    cursor_us: Option<u64>,
}

impl Default for ReplayLvdtModel {
    fn default() -> Self {
        Self {
            status: ReplayLvdtStatus::Inactive,
            generation: 0,
            sequence: 0,
            channel: None,
            samples: VecDeque::new(),
            cursor_us: None,
        }
    }
}

impl ReplayLvdtModel {
    pub fn status(&self) -> ReplayLvdtStatus {
        self.status
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn channel(&self) -> Option<LvdtChannel> {
        self.channel
    }

    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }

    pub fn cursor_us(&self) -> Option<u64> {
        self.cursor_us
    }

    pub fn reset_inactive(&mut self) -> bool {
        let changed = self != &Self::default();
        if changed {
            *self = Self::default();
        }
        changed
    }

    pub fn mark_waiting(&mut self) -> bool {
        if self.status != ReplayLvdtStatus::Inactive {
            return false;
        }
        self.status = ReplayLvdtStatus::Waiting;
        true
    }

    pub fn mark_overflowed(&mut self) -> bool {
        if self.status == ReplayLvdtStatus::Overflowed {
            return false;
        }
        self.status = ReplayLvdtStatus::Overflowed;
        self.samples.clear();
        true
    }

    pub fn set_cursor(&mut self, cursor_us: Option<u64>) -> bool {
        if self.cursor_us == cursor_us {
            return false;
        }
        self.cursor_us = cursor_us;
        true
    }

    pub fn ingest_batch(&mut self, batch: ReplayLvdtBatch) -> bool {
        if self.generation != 0 && batch.generation < self.generation {
            return false;
        }
        if self.generation != 0
            && batch.generation == self.generation
            && !batch.reset
            && batch.sequence <= self.sequence
        {
            return false;
        }
        if matches!(
            self.status,
            ReplayLvdtStatus::Overflowed | ReplayLvdtStatus::Invalid
        ) && !batch.reset
        {
            return false;
        }
        if self.generation != 0
            && batch.generation == self.generation
            && !batch.reset
            && batch.sequence != self.sequence.saturating_add(1)
        {
            self.samples.clear();
            self.status = ReplayLvdtStatus::Invalid;
            self.generation = batch.generation;
            self.sequence = batch.sequence;
            self.channel = batch.channel;
            return true;
        }
        let status = ReplayLvdtStatus::from_wire(batch.status);
        let generation_changed = self.generation != batch.generation;
        let reset = batch.reset || generation_changed;
        if reset {
            self.samples.clear();
        }
        if status == ReplayLvdtStatus::Aligned {
            if !reset
                && let (Some(last), Some(first)) = (self.samples.back(), batch.samples.first())
                && first.sensor_time_us < last.sensor_time_us
            {
                self.samples.clear();
                self.status = ReplayLvdtStatus::Invalid;
                self.generation = batch.generation;
                self.sequence = batch.sequence;
                self.channel = batch.channel;
                return true;
            }
            for sample in batch.samples {
                if self.samples.len() >= REPLAY_LVDT_UI_SAMPLE_CAPACITY {
                    self.samples.pop_front();
                }
                self.samples.push_back(sample);
            }
        } else {
            self.samples.clear();
        }
        self.status = status;
        self.generation = batch.generation;
        self.sequence = batch.sequence;
        self.channel = batch.channel;
        true
    }

    fn sample_at_or_before(&self, cursor_us: u64) -> Option<LvdtReplaySample> {
        let end = self
            .samples
            .partition_point(|sample| sample.sensor_time_us <= cursor_us);
        let index = end.checked_sub(1)?;
        self.samples.get(index).copied()
    }

    pub fn observation(
        &self,
        calibration: Option<&NeedleCalibration>,
        window_seconds: f64,
    ) -> ReplayLvdtObservation {
        let window_seconds = if window_seconds.is_finite() && window_seconds > 0.0 {
            clamp_f64(window_seconds, MIN_PREVIEW_WINDOW_S, MAX_PREVIEW_WINDOW_S)
        } else {
            DEFAULT_PREVIEW_WINDOW_S
        };
        let window_us = (window_seconds * 1_000_000.0).round() as u64;
        let cursor_us = self.cursor_us;
        let current_sample = if self.status == ReplayLvdtStatus::Aligned {
            cursor_us
                .and_then(|cursor| self.sample_at_or_before(cursor))
                .filter(|sample| {
                    cursor_us.is_some_and(|cursor| {
                        cursor.saturating_sub(sample.sensor_time_us)
                            <= REPLAY_LVDT_MAX_SAMPLE_LAG_US
                    })
                })
        } else {
            None
        };
        let trace = if self.status == ReplayLvdtStatus::Aligned {
            cursor_us.map_or_else(LvdtTrace::empty, |cursor| {
                LvdtTrace::from_replay_window(&self.samples, calibration, cursor, window_us)
            })
        } else {
            LvdtTrace::empty()
        };
        let phase = if cursor_us.is_some() && !trace.is_empty() {
            1.0
        } else {
            0.0
        };
        ReplayLvdtObservation {
            status: self.status,
            channel: self.channel,
            cursor_us,
            current_sample,
            trace,
            window_seconds,
            phase,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplayLvdtObservation {
    pub status: ReplayLvdtStatus,
    pub channel: Option<LvdtChannel>,
    pub cursor_us: Option<u64>,
    pub current_sample: Option<LvdtReplaySample>,
    pub trace: LvdtTrace,
    pub window_seconds: f64,
    pub phase: f32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_app::plots::needle_math::CalibrationPoint;
    use capture_protocol_core::{ReplayLvdtStatus as WireStatus, encode_replay_lvdt_batch};
    use native_stream_types::LvdtReplaySample;

    fn batch(
        generation: u64,
        sequence: u64,
        reset: bool,
        status: WireStatus,
        channel: Option<LvdtChannel>,
        samples: &[(u64, f64)],
    ) -> ReplayLvdtBatch {
        ReplayLvdtBatch {
            generation,
            sequence,
            reset,
            status,
            channel,
            samples: samples
                .iter()
                .map(|&(sensor_time_us, voltage_v)| LvdtReplaySample {
                    sensor_time_us,
                    voltage_v,
                })
                .collect(),
        }
    }

    fn calibration() -> NeedleCalibration {
        crate::rune_app::plots::needle_math::calibration_from_points(
            CalibrationPoint {
                position_mm: -0.5,
                voltage_v: -0.5,
                captured_unix_ms: 1_000,
            },
            CalibrationPoint {
                position_mm: 0.5,
                voltage_v: 0.5,
                captured_unix_ms: 2_000,
            },
            3_000,
        )
        .expect("calibration")
    }

    #[test]
    fn ingest_tracks_reset_status_generation_and_sequence() {
        let mut model = ReplayLvdtModel::default();
        assert!(model.mark_waiting());
        assert!(!model.mark_waiting());
        assert_eq!(model.status(), ReplayLvdtStatus::Waiting);
        assert!(model.ingest_batch(batch(
            9,
            1,
            true,
            WireStatus::Aligned,
            Some(LvdtChannel::Three),
            &[(100, 0.1), (200, 0.2)],
        )));
        assert_eq!(model.status(), ReplayLvdtStatus::Aligned);
        assert_eq!(model.channel(), Some(LvdtChannel::Three));
        assert_eq!(model.sample_count(), 2);
        assert!(!model.ingest_batch(batch(
            9,
            1,
            false,
            WireStatus::Aligned,
            Some(LvdtChannel::Three),
            &[(300, 0.3)],
        )));
        assert_eq!(model.sample_count(), 2);
        assert!(!model.ingest_batch(batch(
            8,
            99,
            true,
            WireStatus::Aligned,
            Some(LvdtChannel::Three),
            &[(400, 0.4)],
        )));
        assert!(model.ingest_batch(batch(
            9,
            2,
            false,
            WireStatus::Aligned,
            Some(LvdtChannel::Three),
            &[(300, 0.3)],
        )));
        assert_eq!(model.sample_count(), 3);
        assert!(model.ingest_batch(batch(9, 3, true, WireStatus::Absent, None, &[],)));
        assert_eq!(model.status(), ReplayLvdtStatus::Absent);
        assert_eq!(model.sample_count(), 0);
        assert!(model.ingest_batch(batch(
            10,
            1,
            true,
            WireStatus::Unanchored,
            Some(LvdtChannel::Two),
            &[],
        )));
        assert_eq!(model.status(), ReplayLvdtStatus::Unanchored);
        assert_eq!(model.generation(), 10);
        assert_eq!(model.channel(), Some(LvdtChannel::Two));
    }

    #[test]
    fn ingest_sequence_gap_marks_invalid_until_reset() {
        let mut model = ReplayLvdtModel::default();
        assert!(model.ingest_batch(batch(
            7,
            1,
            true,
            WireStatus::Aligned,
            Some(LvdtChannel::Two),
            &[(1_000, 0.1)],
        )));
        assert!(model.ingest_batch(batch(
            7,
            3,
            false,
            WireStatus::Aligned,
            Some(LvdtChannel::Two),
            &[(2_000, 0.2)],
        )));
        assert_eq!(model.status(), ReplayLvdtStatus::Invalid);
        assert_eq!(model.sample_count(), 0);
        assert!(!model.ingest_batch(batch(
            7,
            4,
            false,
            WireStatus::Aligned,
            Some(LvdtChannel::Two),
            &[(3_000, 0.3)],
        )));
        assert!(model.ingest_batch(batch(
            7,
            5,
            true,
            WireStatus::Aligned,
            Some(LvdtChannel::Two),
            &[(3_000, 0.3)],
        )));
        assert_eq!(model.status(), ReplayLvdtStatus::Aligned);
        assert_eq!(model.sample_count(), 1);
    }

    #[test]
    fn ingest_rejects_regression_overflow_until_reset() {
        let mut model = ReplayLvdtModel::default();
        assert!(model.ingest_batch(batch(
            1,
            1,
            true,
            WireStatus::Aligned,
            Some(LvdtChannel::One),
            &[(1_000, 0.1), (2_000, 0.2)],
        )));
        assert!(model.ingest_batch(batch(
            1,
            2,
            false,
            WireStatus::Aligned,
            Some(LvdtChannel::One),
            &[(1_500, 0.3)],
        )));
        assert_eq!(model.status(), ReplayLvdtStatus::Invalid);
        assert_eq!(model.sample_count(), 0);
        assert!(!model.ingest_batch(batch(
            1,
            3,
            false,
            WireStatus::Aligned,
            Some(LvdtChannel::One),
            &[(3_000, 0.4)],
        )));
        assert!(model.ingest_batch(batch(
            1,
            4,
            true,
            WireStatus::Aligned,
            Some(LvdtChannel::One),
            &[(3_000, 0.4)],
        )));
        assert_eq!(model.status(), ReplayLvdtStatus::Aligned);
        assert_eq!(model.sample_count(), 1);
        assert!(model.mark_overflowed());
        assert_eq!(model.status(), ReplayLvdtStatus::Overflowed);
        assert_eq!(model.sample_count(), 0);
        assert!(!model.ingest_batch(batch(
            1,
            5,
            false,
            WireStatus::Aligned,
            Some(LvdtChannel::One),
            &[(4_000, 0.5)],
        )));
        assert!(model.ingest_batch(batch(
            1,
            6,
            true,
            WireStatus::Aligned,
            Some(LvdtChannel::One),
            &[(4_000, 0.5)],
        )));
        assert_eq!(model.status(), ReplayLvdtStatus::Aligned);
    }

    #[test]
    fn observation_maps_cursor_window_and_calibration() {
        let calibration = calibration();
        let mut model = ReplayLvdtModel::default();
        assert!(model.mark_waiting());
        assert!(model.ingest_batch(batch(
            5,
            1,
            true,
            WireStatus::Aligned,
            Some(LvdtChannel::Three),
            &[
                (900_000, -0.5),
                (1_000_000, 0.0),
                (1_500_000, 0.25),
                (2_000_000, 0.5),
            ],
        )));
        assert!(model.set_cursor(Some(1_600_000)));
        let observation = model.observation(Some(&calibration), 1.0);
        assert_eq!(observation.status, ReplayLvdtStatus::Aligned);
        assert_eq!(observation.channel, Some(LvdtChannel::Three));
        let current = observation.current_sample.expect("current sample");
        assert_eq!(current.sensor_time_us, 1_500_000);
        assert!((current.voltage_v - 0.25).abs() < 1e-12);
        assert_eq!(observation.trace.len(), 3);
        let last = observation
            .trace
            .as_slice()
            .last()
            .copied()
            .expect("last point");
        assert!((last.0 - 0.9).abs() < 1e-5);
        assert!((last.1 - 0.25).abs() < 1e-9);
        assert_eq!(observation.phase, 1.0);

        let raw = model.observation(None, 1.0);
        let raw_last = raw.trace.as_slice().last().copied().expect("raw last");
        assert!((raw_last.1 - 0.25).abs() < 1e-12);
    }

    #[test]
    fn observation_hides_stale_or_absent_samples() {
        let calibration = calibration();
        let mut model = ReplayLvdtModel::default();
        assert!(model.mark_waiting());
        assert!(model.ingest_batch(batch(
            1,
            1,
            true,
            WireStatus::Aligned,
            Some(LvdtChannel::One),
            &[(1_000_000, 0.1)],
        )));
        assert!(model.set_cursor(Some(2_000_000)));
        let stale = model.observation(Some(&calibration), 0.5);
        assert!(stale.current_sample.is_none());
        assert!(stale.trace.is_empty());
        assert_eq!(stale.phase, 0.0);
        assert!(model.ingest_batch(batch(1, 2, true, WireStatus::Absent, None, &[],)));
        let absent = model.observation(Some(&calibration), 1.0);
        assert_eq!(absent.status, ReplayLvdtStatus::Absent);
        assert!(absent.current_sample.is_none());
        assert!(absent.trace.is_empty());
    }

    #[test]
    fn trace_subsamples_large_windows_without_losing_first_and_last() {
        let mut samples = VecDeque::new();
        for index in 0..40_000_u64 {
            samples.push_back(LvdtReplaySample {
                sensor_time_us: 1_000_000 + index * 100,
                voltage_v: (index as f64 * 0.001).sin(),
            });
        }
        let trace =
            LvdtTrace::from_replay_window(&samples, None, 1_000_000 + 39_999 * 100, 4_000_000);
        assert_eq!(trace.len(), 256);
        let points = trace.as_slice();
        let first = points.first().copied().expect("first");
        let last = points.last().copied().expect("last");
        assert!(first.0 >= 0.0 && first.0 <= 1.0);
        assert!(last.0 > 0.9 && last.0 <= 1.0);
        assert!(points.iter().all(|point| point.1.is_finite()));
    }

    #[test]
    fn replay_batch_codec_preserves_channel_and_status() {
        let original = batch(
            3,
            7,
            true,
            WireStatus::Aligned,
            Some(LvdtChannel::Four),
            &[(10, 0.2), (20, 0.3)],
        );
        let bytes = encode_replay_lvdt_batch(&original).expect("encode");
        let mut sequence = 0;
        let decoded = capture_protocol_core::decode_size_prefixed(&bytes, &mut sequence)
            .map_err(|error| error.to_string());
        assert!(decoded.is_err());
        let envelope = capture_protocol_core::decode_envelope(&bytes).expect("envelope");
        assert_eq!(
            envelope.payload_type(),
            capture_protocol_core::wire::Payload::ReplayLvdtBatch
        );
        let raw = envelope
            .payload_as_replay_lvdt_batch()
            .expect("replay lvdt payload");
        let decoded = capture_protocol_core::decode_replay_lvdt_batch(raw).expect("decode");
        assert_eq!(decoded, original);
        let bad = ReplayLvdtBatch {
            channel: None,
            ..original
        };
        assert!(encode_replay_lvdt_batch(&bad).is_err());
    }
}
