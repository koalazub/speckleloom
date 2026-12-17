use crate::digest::{OutputHash, sha256};

use super::finalization::ArtifactViolation;
use native_raw_evt3::{
    CompletionMarker, RawEvt3Spec, SensorGeometry, SourceIdentity, SourceKind, SourceModel,
    encode_evidence_block_record, encode_evidence_completion_record, encode_evidence_preamble,
};
use native_stream_types::{
    PiezoBatch as ProductionPiezoBatch, PiezoSample as ProductionPiezoSample, decode_piezo_batch,
    encode_piezo_batch as encode_production_piezo_batch,
};

pub const RAW_SOURCE_NAME: &str = "EVK4";
pub const RAW_SOURCE_SERIAL: &str = "simulated-evt3";
pub const RAW_FILE_MAGIC: [u8; 8] = *b"PCAPEV3E";
pub const RAW_FILE_HEADER_BYTES: usize = 64;
pub const RAW_RECORD_HEADER_BYTES: usize = 16;
pub const RAW_BLOCK_BODY_BYTES: usize = 32;
pub const RAW_COMPLETION_BODY_BYTES: usize = 40;
pub const RAW_RECORD_TRAILER_BYTES: usize = 4;
pub const RAW_BLOCK_OVERHEAD_BYTES: usize =
    RAW_RECORD_HEADER_BYTES + RAW_BLOCK_BODY_BYTES + RAW_RECORD_TRAILER_BYTES;
pub const RAW_COMPLETION_RECORD_BYTES: usize =
    RAW_RECORD_HEADER_BYTES + RAW_COMPLETION_BODY_BYTES + RAW_RECORD_TRAILER_BYTES;
pub const RAW_MAX_BLOCK_PAYLOAD_BYTES: usize = 1024 * 1024;
pub const RAW_BLOCK_MAGIC: [u8; 4] = *b"EVB1";
pub const RAW_COMPLETION_MAGIC: [u8; 4] = *b"EVC1";
pub const RAW_RECORD_TRAILER_MAGIC: [u8; 4] = *b"ENDR";
pub const RAW_COMPLETION_MARKER: [u8; 8] = *b"PCAPDONE";
const RAW_RECORD_KIND_COMPLETION: u16 = 2;

pub const MCAP_MAGIC: [u8; 8] = [0x89, b'M', b'C', b'A', b'P', b'0', b'\r', b'\n'];
pub const MCAP_HEADER_TAG: &[u8] = b"PCAPMCAP1";
pub const MCAP_FOOTER_TAG: &[u8] = b"PCAPMEND1";
pub const MCAP_COMPLETION_ATTACHMENT_NAME: &[u8] = b"completion.pcapmsg";
pub const MCAP_RECORD_HEADER_BYTES: usize = 13;
pub const MCAP_MAX_RECORD_PAYLOAD_BYTES: u64 = 4 * 1024 * 1024;
pub const MCAP_MIN_BYTES: u64 = 28;

pub const RRD_HEADER_TAG: [u8; 8] = *b"PCAPRRD1";
pub const RRD_FOOTER_TAG: [u8; 9] = *b"PCAPRDEND";
pub const RRD_ENVELOPE_MIN_BYTES: u64 = 21;
pub const RRD_MAX_VALIDATION_BYTES: u64 = 128 * 1024 * 1024;

pub const PIEZO_HEADER_BYTES: usize = 24;
pub const PIEZO_RECORD_BYTES: usize = 12;
pub const PIEZO_MAX_RECORD_BYTES: usize = 1024 * 1024;

pub const REPLAY_INDEX_MAGIC: [u8; 8] = *b"PCAPRIDX";
pub const REPLAY_INDEX_VERSION: u32 = 3;
pub const REPLAY_INDEX_HEADER_BYTES: usize = 140;
pub const REPLAY_INDEX_ENTRY_BYTES: usize = 51;
pub const REPLAY_INDEX_CHANNEL_BYTES: usize = 10;
pub const REPLAY_INDEX_ACTIVITY_BINS: usize = 256;
pub const REPLAY_INDEX_ACTIVITY_BYTES: usize = REPLAY_INDEX_ACTIVITY_BINS * 2 * 8;

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let field: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(field))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let field: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u64::from_le_bytes(field))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crc32 {
    state: u32,
}

impl Crc32 {
    pub const fn new() -> Self {
        Self { state: u32::MAX }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        let mut state = self.state;
        for byte in bytes {
            state ^= u32::from(*byte);
            let mut bit = 0;
            while bit < 8 {
                state = if state & 1 != 0 {
                    0xEDB8_8320 ^ (state >> 1)
                } else {
                    state >> 1
                };
                bit += 1;
            }
        }
        self.state = state;
    }

    pub const fn finish(self) -> u32 {
        !self.state
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(bytes);
    crc.finish()
}

pub fn content_digest(bytes: &[u8]) -> OutputHash {
    OutputHash::from_bytes(sha256(bytes))
}

pub fn encode_raw_header(
    created_unix_ns: u64,
    session_id: [u8; 16],
    width: u32,
    height: u32,
) -> Result<Vec<u8>, ArtifactViolation> {
    let source = SourceIdentity::new(
        SourceKind::Camera,
        SourceModel::PropheseeEvk4,
        RAW_SOURCE_NAME,
        RAW_SOURCE_SERIAL,
    )
    .ok()
    .ok_or(ArtifactViolation::RawHeaderInvalid)?;
    let geometry = SensorGeometry::new(width, height)
        .ok()
        .ok_or(ArtifactViolation::RawHeaderInvalid)?;
    let spec = RawEvt3Spec::new(source, geometry, created_unix_ns, session_id);
    encode_evidence_preamble(&spec)
        .ok()
        .ok_or(ArtifactViolation::RawHeaderInvalid)
}

pub fn encode_raw_block_record(
    sequence: u64,
    receipt_unix_ns: u64,
    receipt_monotonic_ns: u64,
    payload: &[u8],
) -> Result<Vec<u8>, ArtifactViolation> {
    if payload.is_empty() {
        return Err(ArtifactViolation::RawBlockEmpty);
    }
    if payload.len() % 2 != 0 {
        return Err(ArtifactViolation::RawBlockUnaligned {
            length_bytes: payload.len(),
        });
    }
    if payload.len() > RAW_MAX_BLOCK_PAYLOAD_BYTES {
        return Err(ArtifactViolation::RawBlockTooLarge {
            length_bytes: payload.len(),
            limit: RAW_MAX_BLOCK_PAYLOAD_BYTES,
        });
    }
    Ok(encode_evidence_block_record(
        sequence,
        receipt_unix_ns,
        receipt_monotonic_ns,
        payload,
    ))
}

pub fn encode_raw_completion_record(
    block_count: u64,
    payload_bytes: u64,
    completed_unix_ns: u64,
    payload_crc32: u32,
) -> Vec<u8> {
    encode_evidence_completion_record(CompletionMarker {
        block_count,
        payload_bytes,
        payload_crc32,
        completed_unix_ns,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawEvidenceSummary {
    pub blocks: u64,
    pub payload_bytes: u64,
    pub completed_unix_ns: u64,
    pub payload_crc32: u32,
    pub file_bytes: u64,
}

pub fn validate_raw_evidence(bytes: &[u8]) -> Result<RawEvidenceSummary, ArtifactViolation> {
    if bytes.len() < RAW_FILE_HEADER_BYTES {
        return Err(ArtifactViolation::RawHeaderTooShort {
            bytes: bytes.len() as u64,
            minimum: RAW_FILE_HEADER_BYTES as u64,
        });
    }
    if bytes[..8] != RAW_FILE_MAGIC {
        return Err(ArtifactViolation::RawHeaderMagicMismatch);
    }
    if bytes.len() < RAW_FILE_HEADER_BYTES + RAW_COMPLETION_RECORD_BYTES {
        return Err(ArtifactViolation::RawCompletionMissing);
    }
    let tail = &bytes[bytes.len() - RAW_COMPLETION_RECORD_BYTES..];
    if tail[0..4] != RAW_COMPLETION_MAGIC {
        return Err(ArtifactViolation::RawCompletionMissing);
    }
    let kind = u16::from_le_bytes([tail[4], tail[5]]);
    let body_length = u32::from_le_bytes([tail[8], tail[9], tail[10], tail[11]]);
    if kind != RAW_RECORD_KIND_COMPLETION || body_length != RAW_COMPLETION_BODY_BYTES as u32 {
        return Err(ArtifactViolation::RawCompletionMissing);
    }
    if tail[RAW_RECORD_HEADER_BYTES + RAW_COMPLETION_BODY_BYTES
        ..RAW_RECORD_HEADER_BYTES + RAW_COMPLETION_BODY_BYTES + RAW_RECORD_TRAILER_BYTES]
        != RAW_RECORD_TRAILER_MAGIC
    {
        return Err(ArtifactViolation::RawCompletionTrailerMismatch);
    }
    let body = &tail[RAW_RECORD_HEADER_BYTES..RAW_RECORD_HEADER_BYTES + RAW_COMPLETION_BODY_BYTES];
    let declared_crc = u32::from_le_bytes([tail[12], tail[13], tail[14], tail[15]]);
    let calculated_crc = crc32(body);
    if declared_crc != calculated_crc {
        return Err(ArtifactViolation::RawCompletionCrcMismatch {
            declared: declared_crc,
            calculated: calculated_crc,
        });
    }
    let marker = &body[32..40];
    if marker != RAW_COMPLETION_MARKER {
        return Err(ArtifactViolation::RawCompletionMarkerMismatch);
    }
    let missing = || ArtifactViolation::RawCompletionMissing;
    Ok(RawEvidenceSummary {
        blocks: read_u64_le(body, 0).ok_or_else(missing)?,
        payload_bytes: read_u64_le(body, 8).ok_or_else(missing)?,
        completed_unix_ns: read_u64_le(body, 16).ok_or_else(missing)?,
        payload_crc32: u32::from_le_bytes([body[24], body[25], body[26], body[27]]),
        file_bytes: bytes.len() as u64,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum McapChannel {
    Events,
    Triggers,
    Rates,
    Frames,
    Piezo,
}

impl McapChannel {
    pub const ALL: &'static [McapChannel] = &[
        Self::Events,
        Self::Triggers,
        Self::Rates,
        Self::Frames,
        Self::Piezo,
    ];

    pub const fn code(self) -> u8 {
        match self {
            Self::Events => 1,
            Self::Triggers => 2,
            Self::Rates => 3,
            Self::Frames => 4,
            Self::Piezo => 5,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Events),
            2 => Some(Self::Triggers),
            3 => Some(Self::Rates),
            4 => Some(Self::Frames),
            5 => Some(Self::Piezo),
            _ => None,
        }
    }

    pub const fn topic(self) -> &'static str {
        match self {
            Self::Events => "/events",
            Self::Triggers => "/triggers",
            Self::Rates => "/dsp/rates",
            Self::Frames => "/dsp/frames",
            Self::Piezo => "/piezo/samples",
        }
    }

    pub const fn schema_name(self) -> &'static str {
        match self {
            Self::Events => "speckle.events.v1",
            Self::Triggers => "speckle.triggers.v1",
            Self::Rates => "speckle.rates.v1",
            Self::Frames => "speckle.frames.v1",
            Self::Piezo => "speckle.piezo.v1",
        }
    }
}

pub fn encode_mcap_header() -> Vec<u8> {
    let mut header = Vec::with_capacity(MCAP_MAGIC.len() + MCAP_HEADER_TAG.len());
    header.extend_from_slice(&MCAP_MAGIC);
    header.extend_from_slice(MCAP_HEADER_TAG);
    header
}

pub fn encode_mcap_footer() -> Vec<u8> {
    let mut footer = Vec::with_capacity(
        MCAP_FOOTER_TAG.len() + MCAP_COMPLETION_ATTACHMENT_NAME.len() + MCAP_MAGIC.len(),
    );
    footer.extend_from_slice(MCAP_FOOTER_TAG);
    footer.extend_from_slice(MCAP_COMPLETION_ATTACHMENT_NAME);
    footer.extend_from_slice(&MCAP_MAGIC);
    footer
}

pub fn encode_mcap_record(
    channel: McapChannel,
    log_time_ns: u64,
    payload: &[u8],
) -> Result<Vec<u8>, ArtifactViolation> {
    if payload.len() as u64 > MCAP_MAX_RECORD_PAYLOAD_BYTES {
        return Err(ArtifactViolation::McapRecordTooLarge {
            length_bytes: payload.len() as u64,
            limit: MCAP_MAX_RECORD_PAYLOAD_BYTES,
        });
    }
    let mut record = Vec::with_capacity(MCAP_RECORD_HEADER_BYTES.saturating_add(payload.len()));
    record.push(channel.code());
    record.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    record.extend_from_slice(&log_time_ns.to_le_bytes());
    record.extend_from_slice(payload);
    Ok(record)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McapArtifactSummary {
    pub records: u64,
    pub payload_bytes: u64,
    pub file_bytes: u64,
}

pub fn validate_mcap_artifact(bytes: &[u8]) -> Result<McapArtifactSummary, ArtifactViolation> {
    if bytes.len() < MCAP_MAGIC.len() || bytes[..8] != MCAP_MAGIC {
        return Err(ArtifactViolation::McapHeaderMagicMismatch);
    }
    let header_len = MCAP_MAGIC.len() + MCAP_HEADER_TAG.len();
    if bytes.len() < header_len || &bytes[8..header_len] != MCAP_HEADER_TAG {
        return Err(ArtifactViolation::McapHeaderTagMismatch);
    }
    let footer = encode_mcap_footer();
    let mut offset = header_len;
    let mut records = 0_u64;
    let mut payload_bytes = 0_u64;
    loop {
        if offset >= bytes.len() {
            return Err(ArtifactViolation::McapFooterMissing);
        }
        let remaining = &bytes[offset..];
        if remaining.len() >= footer.len() && remaining[..footer.len()] == footer[..] {
            if remaining.len() != footer.len() {
                return Err(ArtifactViolation::McapTrailingBytes {
                    remaining: remaining.len() - footer.len(),
                });
            }
            return Ok(McapArtifactSummary {
                records,
                payload_bytes,
                file_bytes: bytes.len() as u64,
            });
        }
        if footer.starts_with(remaining) {
            return Err(ArtifactViolation::McapFooterMissing);
        }
        if remaining.len() < MCAP_RECORD_HEADER_BYTES {
            return Err(ArtifactViolation::McapRecordTruncated { offset });
        }
        let channel_code = remaining[0];
        if McapChannel::from_code(channel_code).is_none() {
            return Err(ArtifactViolation::McapRecordChannelInvalid {
                channel: channel_code,
            });
        }
        let length = u64::from(u32::from_le_bytes([
            remaining[1],
            remaining[2],
            remaining[3],
            remaining[4],
        ]));
        if length > MCAP_MAX_RECORD_PAYLOAD_BYTES {
            return Err(ArtifactViolation::McapRecordTooLarge {
                length_bytes: length,
                limit: MCAP_MAX_RECORD_PAYLOAD_BYTES,
            });
        }
        let Some(length_usize) = usize::try_from(length).ok() else {
            return Err(ArtifactViolation::McapRecordTooLarge {
                length_bytes: length,
                limit: MCAP_MAX_RECORD_PAYLOAD_BYTES,
            });
        };
        let record_total = MCAP_RECORD_HEADER_BYTES.saturating_add(length_usize);
        if remaining.len() < record_total {
            return Err(ArtifactViolation::McapRecordTruncated { offset });
        }
        offset = offset.saturating_add(record_total);
        records = records.saturating_add(1);
        payload_bytes = payload_bytes.saturating_add(length);
    }
}

pub fn encode_rrd_artifact(payload: &[u8]) -> Vec<u8> {
    let mut artifact =
        Vec::with_capacity(RRD_HEADER_TAG.len() + payload.len() + RRD_FOOTER_TAG.len() + 4);
    artifact.extend_from_slice(&RRD_HEADER_TAG);
    artifact.extend_from_slice(payload);
    artifact.extend_from_slice(&RRD_FOOTER_TAG);
    artifact.extend_from_slice(&crc32(payload).to_le_bytes());
    artifact
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RrdArtifactSummary {
    pub payload_bytes: u64,
    pub file_bytes: u64,
    pub payload_crc32: u32,
}

pub fn validate_rrd_artifact(
    bytes: &[u8],
    budget_bytes: u64,
) -> Result<RrdArtifactSummary, ArtifactViolation> {
    if bytes.len() as u64 > RRD_MAX_VALIDATION_BYTES {
        return Err(ArtifactViolation::RrdValidationLimitExceeded {
            bytes: bytes.len() as u64,
            limit: RRD_MAX_VALIDATION_BYTES,
        });
    }
    if bytes.len() as u64 > budget_bytes {
        return Err(ArtifactViolation::RrdBudgetExceeded {
            bytes: bytes.len() as u64,
            limit_bytes: budget_bytes,
        });
    }
    if (bytes.len() as u64) < RRD_ENVELOPE_MIN_BYTES {
        return Err(ArtifactViolation::RrdTooShort {
            bytes: bytes.len() as u64,
            minimum: RRD_ENVELOPE_MIN_BYTES,
        });
    }
    if bytes[..8] != RRD_HEADER_TAG {
        return Err(ArtifactViolation::RrdHeaderMismatch);
    }
    let footer_bytes = RRD_FOOTER_TAG.len() + 4;
    let footer_start = bytes.len() - footer_bytes;
    if bytes[footer_start..footer_start + RRD_FOOTER_TAG.len()] != RRD_FOOTER_TAG {
        return Err(ArtifactViolation::RrdFooterMissing);
    }
    let payload = &bytes[8..footer_start];
    let crc_offset = footer_start + RRD_FOOTER_TAG.len();
    let declared = u32::from_le_bytes([
        bytes[crc_offset],
        bytes[crc_offset + 1],
        bytes[crc_offset + 2],
        bytes[crc_offset + 3],
    ]);
    let calculated = crc32(payload);
    if declared != calculated {
        return Err(ArtifactViolation::RrdFooterCrcMismatch {
            declared,
            calculated,
        });
    }
    Ok(RrdArtifactSummary {
        payload_bytes: payload.len() as u64,
        file_bytes: bytes.len() as u64,
        payload_crc32: calculated,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PiezoSample {
    pub device_us: u64,
    pub raw: u16,
    pub host_mono_ns: u64,
}

pub fn encode_piezo_batch(samples: &[PiezoSample]) -> Result<Vec<u8>, ArtifactViolation> {
    let total = PIEZO_HEADER_BYTES.saturating_add(samples.len().saturating_mul(PIEZO_RECORD_BYTES));
    if total > PIEZO_MAX_RECORD_BYTES {
        return Err(ArtifactViolation::PiezoSpoolRecordTooLarge {
            length_bytes: u32::try_from(total).unwrap_or(u32::MAX),
            limit: PIEZO_MAX_RECORD_BYTES,
        });
    }
    let batch = ProductionPiezoBatch {
        samples: samples
            .iter()
            .map(|sample| ProductionPiezoSample {
                device_us: sample.device_us,
                raw: sample.raw,
                host_mono_ns: sample.host_mono_ns,
            })
            .collect(),
    };
    encode_production_piezo_batch(&batch)
        .ok()
        .ok_or(ArtifactViolation::PiezoSpoolPayloadInvalid)
}

pub fn validate_piezo_payload(payload: &[u8]) -> Result<u64, ArtifactViolation> {
    if payload.len() > PIEZO_MAX_RECORD_BYTES {
        return Err(ArtifactViolation::PiezoSpoolRecordTooLarge {
            length_bytes: u32::try_from(payload.len()).unwrap_or(u32::MAX),
            limit: PIEZO_MAX_RECORD_BYTES,
        });
    }
    let batch = decode_piezo_batch(payload)
        .ok()
        .ok_or(ArtifactViolation::PiezoSpoolPayloadInvalid)?;
    Ok(batch.samples.len() as u64)
}

pub fn validate_settings_bytes(bytes: &[u8]) -> Result<(), ArtifactViolation> {
    if bytes.is_empty() {
        return Err(ArtifactViolation::SettingsEmpty);
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Err(ArtifactViolation::SettingsNotUtf8);
    };
    let raw_lines: Vec<&str> = text.split('\n').collect();
    for (index, line) in raw_lines.iter().enumerate() {
        let line_number = index as u64 + 1;
        if line.is_empty() && index + 1 == raw_lines.len() {
            break;
        }
        if line.contains('\0') {
            return Err(ArtifactViolation::SettingsMalformedLine { line: line_number });
        }
        let Some((key, _value)) = line.split_once('=') else {
            return Err(ArtifactViolation::SettingsMalformedLine { line: line_number });
        };
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        {
            return Err(ArtifactViolation::SettingsMalformedLine { line: line_number });
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayIndexHeader {
    pub version: u32,
    pub header_bytes: u32,
    pub source_size: u64,
    pub source_mtime_ns: u64,
    pub source_ctime_ns: u64,
    pub source_device: u64,
    pub source_inode: u64,
    pub data_end_offset: u64,
    pub declared_crc: u32,
    pub calculated_crc: u32,
    pub declared_crc_present: bool,
    pub chunk_count: u32,
    pub entry_count: u64,
    pub message_count: u64,
    pub event_count: u64,
    pub trigger_count: u64,
    pub sensor_start_us: u64,
    pub sensor_end_us: u64,
    pub channel_count: u32,
    pub entries_crc: u32,
    pub activity_crc: u32,
}

impl ReplayIndexHeader {
    pub fn encode(&self) -> [u8; REPLAY_INDEX_HEADER_BYTES] {
        let mut bytes = Vec::with_capacity(REPLAY_INDEX_HEADER_BYTES);
        bytes.extend_from_slice(&REPLAY_INDEX_MAGIC);
        bytes.extend_from_slice(&self.version.to_le_bytes());
        bytes.extend_from_slice(&self.header_bytes.to_le_bytes());
        bytes.extend_from_slice(&self.source_size.to_le_bytes());
        bytes.extend_from_slice(&self.source_mtime_ns.to_le_bytes());
        bytes.extend_from_slice(&self.source_ctime_ns.to_le_bytes());
        bytes.extend_from_slice(&self.source_device.to_le_bytes());
        bytes.extend_from_slice(&self.source_inode.to_le_bytes());
        bytes.extend_from_slice(&self.data_end_offset.to_le_bytes());
        bytes.extend_from_slice(&self.declared_crc.to_le_bytes());
        bytes.extend_from_slice(&self.calculated_crc.to_le_bytes());
        bytes.extend_from_slice(&u32::from(self.declared_crc_present).to_le_bytes());
        bytes.extend_from_slice(&self.chunk_count.to_le_bytes());
        bytes.extend_from_slice(&self.entry_count.to_le_bytes());
        bytes.extend_from_slice(&self.message_count.to_le_bytes());
        bytes.extend_from_slice(&self.event_count.to_le_bytes());
        bytes.extend_from_slice(&self.trigger_count.to_le_bytes());
        bytes.extend_from_slice(&self.sensor_start_us.to_le_bytes());
        bytes.extend_from_slice(&self.sensor_end_us.to_le_bytes());
        bytes.extend_from_slice(&self.channel_count.to_le_bytes());
        bytes.extend_from_slice(&self.entries_crc.to_le_bytes());
        bytes.extend_from_slice(&self.activity_crc.to_le_bytes());
        let mut header = [0_u8; REPLAY_INDEX_HEADER_BYTES];
        header.copy_from_slice(&bytes);
        header
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ArtifactViolation> {
        if bytes.len() < 8 {
            return Err(ArtifactViolation::ReplayIndexTruncated);
        }
        if bytes[..8] != REPLAY_INDEX_MAGIC {
            return Err(ArtifactViolation::ReplayIndexMagicMismatch);
        }
        if bytes.len() < REPLAY_INDEX_HEADER_BYTES {
            return Err(ArtifactViolation::ReplayIndexTruncated);
        }
        let version = read_u32_le(bytes, 8).ok_or(ArtifactViolation::ReplayIndexTruncated)?;
        if version != REPLAY_INDEX_VERSION {
            return Err(ArtifactViolation::ReplayIndexVersionMismatch {
                expected: REPLAY_INDEX_VERSION,
                actual: version,
            });
        }
        let header_bytes =
            read_u32_le(bytes, 12).ok_or(ArtifactViolation::ReplayIndexTruncated)?;
        if header_bytes as usize != REPLAY_INDEX_HEADER_BYTES {
            return Err(ArtifactViolation::ReplayIndexHeaderLengthMismatch {
                expected: REPLAY_INDEX_HEADER_BYTES,
                actual: header_bytes,
            });
        }
        let header = Self {
            version,
            header_bytes,
            source_size: read_u64_le(bytes, 16)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            source_mtime_ns: read_u64_le(bytes, 24)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            source_ctime_ns: read_u64_le(bytes, 32)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            source_device: read_u64_le(bytes, 40)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            source_inode: read_u64_le(bytes, 48)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            data_end_offset: read_u64_le(bytes, 56)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            declared_crc: read_u32_le(bytes, 64).ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            calculated_crc: read_u32_le(bytes, 68)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            declared_crc_present: read_u32_le(bytes, 72)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?
                != 0,
            chunk_count: read_u32_le(bytes, 76).ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            entry_count: read_u64_le(bytes, 80)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            message_count: read_u64_le(bytes, 88)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            event_count: read_u64_le(bytes, 96)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            trigger_count: read_u64_le(bytes, 104)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            sensor_start_us: read_u64_le(bytes, 112)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            sensor_end_us: read_u64_le(bytes, 120)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            channel_count: read_u32_le(bytes, 128)
                .ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            entries_crc: read_u32_le(bytes, 132).ok_or(ArtifactViolation::ReplayIndexTruncated)?,
            activity_crc: read_u32_le(bytes, 136).ok_or(ArtifactViolation::ReplayIndexTruncated)?,
        };
        Ok(header)
    }
}

pub fn encode_replay_index(
    source_size: u64,
    _source_digest: &OutputHash,
    source_revision: u64,
    payload: &[u8],
) -> Vec<u8> {
    let entry_count = payload.len().div_ceil(REPLAY_INDEX_ENTRY_BYTES);
    let entries_len = entry_count * REPLAY_INDEX_ENTRY_BYTES;
    let mut entries = vec![0_u8; entries_len];
    entries[..payload.len()].copy_from_slice(payload);
    let entries_crc = crc32(&entries);
    let activity = vec![0_u8; REPLAY_INDEX_ACTIVITY_BYTES];
    let activity_crc = crc32(&activity);
    let header = ReplayIndexHeader {
        version: REPLAY_INDEX_VERSION,
        header_bytes: REPLAY_INDEX_HEADER_BYTES as u32,
        source_size,
        source_mtime_ns: 0,
        source_ctime_ns: 0,
        source_device: 0,
        source_inode: source_revision,
        data_end_offset: 0,
        declared_crc: 0,
        calculated_crc: 0,
        declared_crc_present: false,
        chunk_count: 0,
        entry_count: entry_count as u64,
        message_count: 0,
        event_count: 0,
        trigger_count: 0,
        sensor_start_us: 0,
        sensor_end_us: 0,
        channel_count: 0,
        entries_crc,
        activity_crc,
    }
    .encode();
    let mut bytes =
        Vec::with_capacity(REPLAY_INDEX_HEADER_BYTES + entries_len + REPLAY_INDEX_ACTIVITY_BYTES);
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(&entries);
    bytes.extend_from_slice(&activity);
    bytes
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayIndexSummary {
    pub header: ReplayIndexHeader,
    pub file_bytes: u64,
}

pub fn validate_replay_index(bytes: &[u8]) -> Result<ReplayIndexSummary, ArtifactViolation> {
    let header = ReplayIndexHeader::decode(bytes)?;
    let entry_count = usize::try_from(header.entry_count)
        .ok()
        .ok_or(ArtifactViolation::ReplayIndexTruncated)?;
    let entries_len = entry_count
        .checked_mul(REPLAY_INDEX_ENTRY_BYTES)
        .ok_or(ArtifactViolation::ReplayIndexSectionLengthOverflow)?;
    let channel_count = usize::try_from(header.channel_count)
        .ok()
        .ok_or(ArtifactViolation::ReplayIndexTruncated)?;
    let channels_len = channel_count
        .checked_mul(REPLAY_INDEX_CHANNEL_BYTES)
        .ok_or(ArtifactViolation::ReplayIndexSectionLengthOverflow)?;
    let entries_start = REPLAY_INDEX_HEADER_BYTES;
    let entries_end = entries_start
        .checked_add(entries_len)
        .ok_or(ArtifactViolation::ReplayIndexSectionLengthOverflow)?;
    let channels_end = entries_end
        .checked_add(channels_len)
        .ok_or(ArtifactViolation::ReplayIndexSectionLengthOverflow)?;
    let activity_end = channels_end
        .checked_add(REPLAY_INDEX_ACTIVITY_BYTES)
        .ok_or(ArtifactViolation::ReplayIndexSectionLengthOverflow)?;
    if bytes.len() < entries_end {
        return Err(ArtifactViolation::ReplayIndexEntriesLengthMismatch {
            expected: entries_len,
            actual: bytes.len().saturating_sub(entries_start),
        });
    }
    if bytes.len() < channels_end {
        return Err(ArtifactViolation::ReplayIndexChannelsLengthMismatch {
            expected: channels_len,
            actual: bytes.len().saturating_sub(entries_end),
        });
    }
    if bytes.len() != activity_end {
        return Err(ArtifactViolation::ReplayIndexActivityLengthMismatch {
            expected: REPLAY_INDEX_ACTIVITY_BYTES,
            actual: bytes.len().saturating_sub(channels_end),
        });
    }
    let entries_crc = crc32(&bytes[entries_start..entries_end]);
    if entries_crc != header.entries_crc {
        return Err(ArtifactViolation::ReplayIndexEntriesCrcMismatch {
            declared: header.entries_crc,
            calculated: entries_crc,
        });
    }
    let activity_crc = crc32(&bytes[channels_end..activity_end]);
    if activity_crc != header.activity_crc {
        return Err(ArtifactViolation::ReplayIndexActivityCrcMismatch {
            declared: header.activity_crc,
            calculated: activity_crc,
        });
    }
    Ok(ReplayIndexSummary {
        header,
        file_bytes: bytes.len() as u64,
    })
}
