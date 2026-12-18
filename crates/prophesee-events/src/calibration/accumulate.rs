use native_stream_types::NativeEvent;

use crate::raw_evt3::{DEFAULT_CHECKPOINT_INTERVAL_BLOCKS, Evt3Decoder, RawEvt3Recording};

use super::CalibrationAnalysisError;
use super::markers::{CalibrationPhase, CalibrationSchedule};

pub(crate) const MAX_CALIBRATION_WORKSPACE_BYTES: u64 = 512 * 1024 * 1024;
const PHASE_PIXEL_BYTES: u64 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PhaseTotals {
    pub events: u64,
    pub on_events: u64,
    pub off_events: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PhaseCounts {
    pub on: Vec<u32>,
    pub off: Vec<u32>,
}

impl PhaseCounts {
    fn new(pixels: usize) -> Self {
        Self {
            on: vec![0; pixels],
            off: vec![0; pixels],
        }
    }

    pub fn events(&self, pixel: usize) -> u64 {
        u64::from(self.on[pixel]) + u64::from(self.off[pixel])
    }

    pub fn on_events(&self, pixel: usize) -> u64 {
        u64::from(self.on[pixel])
    }

    pub fn off_events(&self, pixel: usize) -> u64 {
        u64::from(self.off[pixel])
    }

    pub fn observed_pixels(&self) -> u64 {
        self.on
            .iter()
            .zip(self.off.iter())
            .filter(|(on, off)| **on != 0 || **off != 0)
            .count() as u64
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DecodeTotals {
    pub block_count: u64,
    pub event_count: u64,
    pub trigger_count: u64,
    pub suppressed_events: u64,
    pub resynchronisations: u64,
    pub events_outside_phases: u64,
    pub events_in_settle: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CountAccumulation {
    pub phases: Vec<PhaseCounts>,
    pub totals: Vec<PhaseTotals>,
    pub decode: DecodeTotals,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IntervalStats {
    pub count: u64,
    pub sum_us: u64,
    pub minimum_us: u64,
    pub maximum_us: u64,
}

impl IntervalStats {
    pub fn mean_us(self) -> Option<f64> {
        (self.count > 0).then_some(self.sum_us as f64 / self.count as f64)
    }

    fn add(&mut self, interval_us: u64) -> Result<(), CalibrationAnalysisError> {
        self.count = self
            .count
            .checked_add(1)
            .ok_or(CalibrationAnalysisError::IntervalOverflow)?;
        self.sum_us = self
            .sum_us
            .checked_add(interval_us)
            .ok_or(CalibrationAnalysisError::IntervalOverflow)?;
        self.minimum_us = if self.count == 1 {
            interval_us
        } else {
            self.minimum_us.min(interval_us)
        };
        self.maximum_us = self.maximum_us.max(interval_us);
        Ok(())
    }
}

pub(crate) fn pixel_count(width: u16, height: u16) -> usize {
    usize::from(width) * usize::from(height)
}

pub(crate) fn workspace_bytes(pixels: usize, phases: usize) -> Option<u64> {
    let Ok(pixels) = u64::try_from(pixels) else {
        return None;
    };
    let Ok(phases) = u64::try_from(phases) else {
        return None;
    };
    pixels.checked_mul(phases)?.checked_mul(PHASE_PIXEL_BYTES)
}

pub(crate) fn accumulate(
    recording: &RawEvt3Recording,
    schedule: &CalibrationSchedule,
    width: u16,
    height: u16,
) -> Result<CountAccumulation, CalibrationAnalysisError> {
    let pixels = pixel_count(width, height);
    let phase_count = schedule.phases().len();
    let bytes = workspace_bytes(pixels, phase_count).ok_or(
        CalibrationAnalysisError::WorkspaceTooLarge {
            pixels: u64::try_from(pixels).unwrap_or(u64::MAX),
            phases: phase_count,
            bytes: u64::MAX,
            limit: MAX_CALIBRATION_WORKSPACE_BYTES,
        },
    )?;
    if bytes > MAX_CALIBRATION_WORKSPACE_BYTES {
        return Err(CalibrationAnalysisError::WorkspaceTooLarge {
            pixels: u64::try_from(pixels).unwrap_or(u64::MAX),
            phases: phase_count,
            bytes,
            limit: MAX_CALIBRATION_WORKSPACE_BYTES,
        });
    }
    let mut phases: Vec<PhaseCounts> = (0..phase_count).map(|_| PhaseCounts::new(pixels)).collect();
    let mut totals = vec![PhaseTotals::default(); phase_count];
    let mut events_outside_phases = 0_u64;
    let mut events_in_settle = 0_u64;
    let mut decode = decode_events(recording, width, height, |event| {
        let Some(phase_index) = count_phase_index(schedule.phases(), event.t_us) else {
            if settle_phase_index(schedule.phases(), event.t_us).is_some() {
                events_in_settle = events_in_settle.saturating_add(1);
            } else {
                events_outside_phases = events_outside_phases.saturating_add(1);
            }
            return Ok(());
        };
        let pixel = event_pixel(width, height, event)?;
        let phase_totals = &mut totals[phase_index];
        let counts = &mut phases[phase_index];
        if event.on {
            counts.on[pixel] = counts.on[pixel].checked_add(1).ok_or(
                CalibrationAnalysisError::PixelCountOverflow {
                    phase: phase_index,
                    pixel,
                },
            )?;
            phase_totals.on_events = phase_totals.on_events.saturating_add(1);
        } else {
            counts.off[pixel] = counts.off[pixel].checked_add(1).ok_or(
                CalibrationAnalysisError::PixelCountOverflow {
                    phase: phase_index,
                    pixel,
                },
            )?;
            phase_totals.off_events = phase_totals.off_events.saturating_add(1);
        }
        phase_totals.events = phase_totals.events.saturating_add(1);
        Ok(())
    })?;
    decode.events_outside_phases = events_outside_phases;
    decode.events_in_settle = events_in_settle;
    Ok(CountAccumulation {
        phases,
        totals,
        decode,
    })
}

pub(crate) fn accumulate_intervals(
    recording: &RawEvt3Recording,
    schedule: &CalibrationSchedule,
    width: u16,
    height: u16,
    hot_pixels: &[usize],
) -> Result<Vec<IntervalStats>, CalibrationAnalysisError> {
    let pixels = pixel_count(width, height);
    let phase_count = schedule.phases().len();
    let entries = hot_pixels
        .len()
        .checked_mul(phase_count)
        .ok_or(CalibrationAnalysisError::IntervalOverflow)?;
    let mut slot_by_pixel = vec![u32::MAX; pixels];
    for (slot, pixel) in hot_pixels.iter().copied().enumerate() {
        slot_by_pixel[pixel] = u32::try_from(slot).map_err(|source| {
            CalibrationAnalysisError::CandidateSlotOverflow {
                candidate_limit: hot_pixels.len(),
                source,
            }
        })?;
    }
    let mut intervals = vec![IntervalStats::default(); entries];
    let mut last = vec![None::<u64>; entries];
    decode_events(recording, width, height, |event| {
        let Some(phase_index) = count_phase_index(schedule.phases(), event.t_us) else {
            return Ok(());
        };
        let pixel = event_pixel(width, height, event)?;
        let slot = slot_by_pixel[pixel];
        if slot == u32::MAX {
            return Ok(());
        }
        let entry = slot as usize * phase_count + phase_index;
        if let Some(previous_us) = last[entry] {
            let interval_us = event.t_us.checked_sub(previous_us).ok_or(
                CalibrationAnalysisError::SensorTimeRegression {
                    phase: phase_index,
                    previous_us,
                    current_us: event.t_us,
                },
            )?;
            intervals[entry].add(interval_us)?;
        }
        last[entry] = Some(event.t_us);
        Ok(())
    })?;
    Ok(intervals)
}

fn decode_events<F>(
    recording: &RawEvt3Recording,
    width: u16,
    height: u16,
    mut visit: F,
) -> Result<DecodeTotals, CalibrationAnalysisError>
where
    F: FnMut(&NativeEvent) -> Result<(), CalibrationAnalysisError>,
{
    let mut decoder = Evt3Decoder::new(width, height, DEFAULT_CHECKPOINT_INTERVAL_BLOCKS)?;
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let mut expected_sequence = 0_u64;
    for block in &recording.blocks {
        if block.sequence != expected_sequence {
            return Err(CalibrationAnalysisError::SequenceDiscontinuity {
                expected: expected_sequence,
                found: block.sequence,
            });
        }
        expected_sequence = expected_sequence.checked_add(1).ok_or(
            CalibrationAnalysisError::SequenceDiscontinuity {
                expected: expected_sequence,
                found: block.sequence,
            },
        )?;
        let summary = decoder.decode_block(block, &mut events, &mut triggers)?;
        if summary.events != events.len() || summary.triggers != triggers.len() {
            return Err(CalibrationAnalysisError::BlockSummaryMismatch {
                sequence: block.sequence,
            });
        }
        for event in &events {
            visit(event)?;
        }
    }
    Ok(DecodeTotals {
        block_count: decoder.block_count(),
        event_count: decoder.events_total(),
        trigger_count: decoder.triggers_total(),
        suppressed_events: decoder.suppressed_events(),
        resynchronisations: decoder.resynchronisations(),
        events_outside_phases: 0,
        events_in_settle: 0,
    })
}

fn event_pixel(
    width: u16,
    height: u16,
    event: &NativeEvent,
) -> Result<usize, CalibrationAnalysisError> {
    if event.x >= width || event.y >= height {
        return Err(CalibrationAnalysisError::CoordinateOutOfBounds {
            x: event.x,
            y: event.y,
            width,
            height,
        });
    }
    Ok(usize::from(event.y) * usize::from(width) + usize::from(event.x))
}

pub(crate) fn count_phase_index(phases: &[CalibrationPhase], timestamp_us: u64) -> Option<usize> {
    let position = phases.partition_point(|phase| phase.count_start_sensor_us() <= timestamp_us);
    let index = position.checked_sub(1)?;
    (timestamp_us < phases[index].end_sensor_us).then_some(index)
}

fn settle_phase_index(phases: &[CalibrationPhase], timestamp_us: u64) -> Option<usize> {
    let position = phases.partition_point(|phase| phase.start_sensor_us <= timestamp_us);
    let index = position.checked_sub(1)?;
    (timestamp_us < phases[index].count_start_sensor_us()).then_some(index)
}
