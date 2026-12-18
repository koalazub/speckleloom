use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use mcap::{
    parse_record,
    records::Record,
    sans_io::{SummaryReadEvent, SummaryReader, SummaryReaderOptions},
};
use native_stream_types::MAX_NATIVE_BATCH_EVENTS;
use sha2::{Digest, Sha256};

use crate::files::{file_identity, hex_digest};
use crate::mcap::MAX_MCAP_RECORD_BYTES;

use super::display;
use super::roi::SpatialRoi;

pub const MAX_DISPLAYED_EVENTS_PER_POLARITY: u64 = 100_000;
pub const MAX_DISPLAYED_TRIGGER_EDGES: u64 = 100_000;
pub const OVERVIEW_STRIDE: u64 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayCoverage {
    pub start_us: u64,
    pub end_us_exclusive: u128,
    pub stride: u64,
    pub roi: Option<SpatialRoi>,
    pub compare_roi: Option<SpatialRoi>,
    pub anchor_us: Option<u64>,
}

impl DisplayCoverage {
    pub const DEFAULT: Self = Self {
        start_us: 0,
        end_us_exclusive: (u64::MAX as u128) + 1,
        stride: OVERVIEW_STRIDE,
        roi: None,
        compare_roi: None,
        anchor_us: None,
    };

    pub(crate) fn validate(self) -> Result<Self, String> {
        if self.stride == 0
            || self.end_us_exclusive <= u128::from(self.start_us)
            || self.end_us_exclusive > u128::from(u64::MAX) + 1
        {
            return Err("Display coverage requires a positive stride and a nonempty half-open sensor-time interval.".into());
        }
        if let Some(roi) = self.roi {
            SpatialRoi::new(
                roi.x_min,
                roi.y_min,
                roi.x_max_exclusive,
                roi.y_max_exclusive,
            )?;
        }
        if let Some(compare) = self.compare_roi {
            if self.roi.is_none() {
                return Err("Compare spatial ROI requires a primary --roi.".into());
            }
            SpatialRoi::new(
                compare.x_min,
                compare.y_min,
                compare.x_max_exclusive,
                compare.y_max_exclusive,
            )?;
        }
        Ok(self)
    }

    pub(crate) fn is_bounded(self) -> bool {
        self.end_us_exclusive <= u128::from(u64::MAX)
    }

    pub(super) fn contains(self, time_us: u64) -> bool {
        time_us >= self.start_us && u128::from(time_us) < self.end_us_exclusive
    }
}

impl Default for DisplayCoverage {
    fn default() -> Self {
        Self::DEFAULT
    }
}

pub(super) struct SourceStatistics {
    pub(super) metadata: Option<BTreeMap<String, String>>,
    pub(super) event_upper_bound: u64,
    pub(super) trigger_messages: u64,
    pub(super) duration_us: Option<u64>,
}

pub(super) fn coverage_duration_us(coverage: DisplayCoverage) -> Option<u64> {
    if coverage.end_us_exclusive > u128::from(u64::MAX) {
        return None;
    }
    u64::try_from(coverage.end_us_exclusive - u128::from(coverage.start_us)).ok()
}

pub(super) fn image_interval_us(duration_us: u64) -> u64 {
    const MAX_IMAGE_FRAMES: u64 = 32;
    duration_us
        .div_ceil(MAX_IMAGE_FRAMES)
        .max(display::WINDOW_US)
        .div_ceil(display::WINDOW_US)
        * display::WINDOW_US
}

pub fn capacity_safe_overview(input: &Path, coverage: DisplayCoverage) -> DisplayCoverage {
    let open_ended = coverage.end_us_exclusive > u128::from(u64::MAX);
    if coverage.stride != OVERVIEW_STRIDE || !open_ended {
        return coverage;
    }
    let Some(statistics) = source_statistics(input) else {
        return coverage;
    };
    let events_total = statistics
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("events_total"))
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(statistics.event_upper_bound);
    if events_total == 0 {
        return coverage;
    }
    DisplayCoverage {
        stride: capacity_safe_stride(events_total),
        ..coverage
    }
}

pub(super) fn capacity_safe_stride(events_total: u64) -> u64 {
    OVERVIEW_STRIDE.max(events_total.div_ceil(MAX_DISPLAYED_EVENTS_PER_POLARITY))
}

pub(super) fn source_statistics(input: &Path) -> Option<SourceStatistics> {
    let mut file = File::open(input).ok()?;
    let size = file.metadata().ok()?.len();
    let mut reader = SummaryReader::new_with_options(
        SummaryReaderOptions::default()
            .with_file_size(size)
            .with_record_length_limit(MAX_MCAP_RECORD_BYTES),
    );
    while let Some(event) = reader.next_event() {
        match event.ok()? {
            SummaryReadEvent::ReadRequest(count) => {
                let read = file.read(reader.insert(count)).ok()?;
                reader.notify_read(read);
            }
            SummaryReadEvent::SeekRequest(position) => {
                let position = file.seek(position).ok()?;
                reader.notify_seeked(position);
            }
        }
    }
    let summary = reader.finish()?;
    let event_messages = summary.stats.as_ref().map_or(0, |statistics| {
        summary
            .channels
            .iter()
            .filter(|(_, channel)| channel.topic == "/events")
            .filter_map(|(id, _)| statistics.channel_message_counts.get(id).copied())
            .sum::<u64>()
    });
    let trigger_messages = summary.stats.as_ref().map_or(0, |statistics| {
        summary
            .channels
            .iter()
            .filter(|(_, channel)| channel.topic == "/triggers")
            .filter_map(|(id, _)| statistics.channel_message_counts.get(id).copied())
            .sum::<u64>()
    });
    let event_upper_bound = event_messages.saturating_mul(MAX_NATIVE_BATCH_EVENTS as u64);
    let duration_us = summary
        .stats
        .as_ref()
        .and_then(|statistics| {
            statistics
                .message_end_time
                .checked_sub(statistics.message_start_time)
        })
        .map(|nanoseconds| nanoseconds / 1_000);
    let metadata = summary
        .metadata_indexes
        .iter()
        .find(|index| index.name == "run_stats")
        .and_then(|index| {
            let length = usize::try_from(index.length).ok()?;
            if !(9..=MAX_MCAP_RECORD_BYTES).contains(&length) {
                return None;
            }
            file.seek(SeekFrom::Start(index.offset)).ok()?;
            let mut record = vec![0_u8; length];
            file.read_exact(&mut record).ok()?;
            let (opcode, body) = record.split_first()?;
            let Ok(parsed) = parse_record(*opcode, body.get(8..)?) else {
                return None;
            };
            match parsed {
                Record::Metadata(metadata) => Some(metadata.metadata),
                _ => None,
            }
        });
    Some(SourceStatistics {
        metadata,
        event_upper_bound,
        trigger_messages,
        duration_us,
    })
}

pub(super) fn expects_sensor_timeline(input: &Path) -> bool {
    let Some(statistics) = source_statistics(input) else {
        return true;
    };
    let events_total = statistics
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("events_total"))
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(statistics.event_upper_bound);
    events_total > 0 || statistics.trigger_messages > 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceSummary {
    pub recording_completion_status: &'static str,
    pub events_seen: u64,
    pub events_displayed: u64,
    pub triggers_seen: u64,
    pub triggers_displayed: u64,
}

pub(crate) fn source_application_id(input: &Path) -> Result<String, String> {
    let canonical = input
        .canonicalize()
        .map_err(|error| format!("Cannot resolve MCAP source: {error}"))?;
    let metadata = canonical
        .metadata()
        .map_err(|error| format!("Cannot identify MCAP source: {error}"))?;
    if !metadata.is_file() {
        return Err("MCAP source must be a regular file.".into());
    }
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_os_str().as_encoded_bytes());
    hasher.update(format!("{:?}", file_identity(&metadata)).as_bytes());
    Ok(format!(
        "prophesee-source-{}",
        hex_digest(&hasher.finalize().into())
    ))
}
