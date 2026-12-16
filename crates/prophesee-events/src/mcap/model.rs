use std::collections::BTreeMap;

use native_stream_types::{NativeEvent, NativeTrigger};

use super::super::provenance::StoredProvenance;
use super::completion::RecordingCompletion;
use super::recording_provenance::RecordingProvenance;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TimeStats {
    pub(crate) count: u64,
    pub(crate) first_us: Option<u64>,
    pub(crate) last_us: Option<u64>,
}

impl TimeStats {
    pub(crate) fn add(&mut self, timestamp_us: u64) -> Result<(), String> {
        self.count = self
            .count
            .checked_add(1)
            .ok_or_else(|| "record count exceeds uint64".to_string())?;
        if self.first_us.is_none() {
            self.first_us = Some(timestamp_us);
        }
        self.last_us = Some(timestamp_us);
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RecordingStats {
    pub(crate) events: TimeStats,
    pub(crate) triggers: TimeStats,
    pub(crate) schemas: u64,
    pub(crate) channels: u64,
    pub(crate) geometry: Option<DeviceGeometry>,
    pub(crate) device_attachment_crc: Option<ChecksumStatus>,
    pub(crate) data_section_crc: Option<ChecksumStatus>,
    pub(crate) summary_section_crc: Option<ChecksumStatus>,
    pub(crate) recording_provenance: RecordingProvenance,
    pub(crate) recording_completion: RecordingCompletion,
    pub(crate) stored_provenance: StoredProvenance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeviceGeometry {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChecksumStatus {
    Absent,
    Verified,
}

impl ChecksumStatus {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Absent => "absent_zero_crc",
            Self::Verified => "verified_nonzero_crc",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScanResult {
    pub(crate) stats: RecordingStats,
    pub(crate) source_sha256: [u8; 32],
    pub(crate) context: ScanContext,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScanContext {
    pub(crate) geometry: Option<DeviceGeometry>,
    pub(crate) event_channel_declared: bool,
    pub(crate) trigger_channel_declared: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum SensorRecord {
    Event(NativeEvent),
    Trigger(NativeTrigger),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SchemaInfo {
    pub(crate) name: String,
    pub(crate) encoding: String,
    pub(crate) data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChannelInfo {
    pub(crate) schema_id: u16,
    pub(crate) topic: String,
    pub(crate) message_encoding: String,
    pub(crate) metadata: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum McapPhase {
    AwaitingHeader,
    Data,
    DataEnd,
    Footer,
}
