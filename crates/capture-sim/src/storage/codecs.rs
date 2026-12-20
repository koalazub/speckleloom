use crate::digest::{OutputHash, sha256};

use super::finalization::{ArtifactViolation, RawEvt3SourceError};
use native_raw_evt3::{
    CompletionMarker, RawEvt3Spec, SensorGeometry, SourceIdentity, SourceKind, SourceModel,
    encode_evidence_block_record, encode_evidence_completion_record, encode_evidence_preamble,
};
use native_replay::replay_index_codec::{
    ReplayIndexCodecError, ReplayIndexHeaderFields, encode_replay_index_artifact,
    pad_replay_index_entries, validate_replay_index_bytes,
};
use native_stream_types::{
    PiezoBatch as ProductionPiezoBatch, PiezoSample as ProductionPiezoSample, decode_piezo_batch,
    encode_piezo_batch as encode_production_piezo_batch,
};

pub use native_replay::replay_index_codec::{
    REPLAY_INDEX_ACTIVITY_BINS, REPLAY_INDEX_ACTIVITY_BYTES, REPLAY_INDEX_CHANNEL_BYTES,
    REPLAY_INDEX_ENTRY_BYTES, REPLAY_INDEX_HEADER_BYTES, REPLAY_INDEX_MAGIC, REPLAY_INDEX_VERSION,
    ReplayIndexHeader, ReplayIndexSummary,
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

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let field = bytes.get(offset..end)?;
    let mut value = [0_u8; 8];
    value.copy_from_slice(field);
    Some(u64::from_le_bytes(value))
}

pub(crate) fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let field = bytes.get(offset..end)?;
    let mut value = [0_u8; 2];
    value.copy_from_slice(field);
    Some(u16::from_le_bytes(value))
}

pub(crate) fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let field = bytes.get(offset..end)?;
    let mut value = [0_u8; 4];
    value.copy_from_slice(field);
    Some(u32::from_le_bytes(value))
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
    .map_err(|source| ArtifactViolation::RawHeaderSourceIdentity {
        source: RawEvt3SourceError::new(source),
    })?;
    let geometry = match SensorGeometry::new(width, height) {
        Ok(geometry) => geometry,
        Err(native_raw_evt3::RawEvt3Error::InvalidGeometry { source, .. }) => {
            return Err(ArtifactViolation::RawHeaderGeometry { source });
        }
        Err(error) => {
            return Err(ArtifactViolation::RawHeaderEncoding {
                source: RawEvt3SourceError::new(error),
            });
        }
    };
    let spec = RawEvt3Spec::new(source, geometry, created_unix_ns, session_id);
    encode_evidence_preamble(&spec).map_err(|source| ArtifactViolation::RawHeaderEncoding {
        source: RawEvt3SourceError::new(source),
    })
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
    if bytes.get(..RAW_FILE_MAGIC.len()) != Some(RAW_FILE_MAGIC.as_slice()) {
        return Err(ArtifactViolation::RawHeaderMagicMismatch);
    }
    if bytes.len() < RAW_FILE_HEADER_BYTES + RAW_COMPLETION_RECORD_BYTES {
        return Err(ArtifactViolation::RawCompletionMissing);
    }
    let tail_start = bytes
        .len()
        .checked_sub(RAW_COMPLETION_RECORD_BYTES)
        .ok_or(ArtifactViolation::RawCompletionMissing)?;
    let tail = bytes
        .get(tail_start..)
        .ok_or(ArtifactViolation::RawCompletionMissing)?;
    if tail.get(..RAW_COMPLETION_MAGIC.len()) != Some(RAW_COMPLETION_MAGIC.as_slice()) {
        return Err(ArtifactViolation::RawCompletionMissing);
    }
    let kind = read_u16_le(tail, 4).ok_or(ArtifactViolation::RawCompletionMissing)?;
    let body_length = read_u32_le(tail, 8).ok_or(ArtifactViolation::RawCompletionMissing)?;
    if kind != RAW_RECORD_KIND_COMPLETION || body_length != RAW_COMPLETION_BODY_BYTES as u32 {
        return Err(ArtifactViolation::RawCompletionMissing);
    }
    let trailer_start = RAW_RECORD_HEADER_BYTES + RAW_COMPLETION_BODY_BYTES;
    let trailer_end = trailer_start + RAW_RECORD_TRAILER_BYTES;
    if tail.get(trailer_start..trailer_end) != Some(RAW_RECORD_TRAILER_MAGIC.as_slice()) {
        return Err(ArtifactViolation::RawCompletionTrailerMismatch);
    }
    let body_end = RAW_RECORD_HEADER_BYTES + RAW_COMPLETION_BODY_BYTES;
    let body = tail
        .get(RAW_RECORD_HEADER_BYTES..body_end)
        .ok_or(ArtifactViolation::RawCompletionMissing)?;
    let declared_crc = read_u32_le(tail, 12).ok_or(ArtifactViolation::RawCompletionMissing)?;
    let calculated_crc = crc32(body);
    if declared_crc != calculated_crc {
        return Err(ArtifactViolation::RawCompletionCrcMismatch {
            declared: declared_crc,
            calculated: calculated_crc,
        });
    }
    let marker_start = RAW_COMPLETION_BODY_BYTES - RAW_COMPLETION_MARKER.len();
    let marker = body
        .get(marker_start..)
        .ok_or(ArtifactViolation::RawCompletionMissing)?;
    if marker != RAW_COMPLETION_MARKER.as_slice() {
        return Err(ArtifactViolation::RawCompletionMarkerMismatch);
    }
    let missing = || ArtifactViolation::RawCompletionMissing;
    Ok(RawEvidenceSummary {
        blocks: read_u64_le(body, 0).ok_or_else(missing)?,
        payload_bytes: read_u64_le(body, 8).ok_or_else(missing)?,
        completed_unix_ns: read_u64_le(body, 16).ok_or_else(missing)?,
        payload_crc32: read_u32_le(body, 24).ok_or_else(missing)?,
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
    Lvdt,
    ClockAnchors,
}

impl McapChannel {
    pub const ALL: &'static [McapChannel] = &[
        Self::Events,
        Self::Triggers,
        Self::Rates,
        Self::Frames,
        Self::Piezo,
        Self::Lvdt,
        Self::ClockAnchors,
    ];

    pub const fn code(self) -> u8 {
        match self {
            Self::Events => 1,
            Self::Triggers => 2,
            Self::Rates => 3,
            Self::Frames => 4,
            Self::Piezo => 5,
            Self::ClockAnchors => 6,
            Self::Lvdt => 7,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Events),
            2 => Some(Self::Triggers),
            3 => Some(Self::Rates),
            4 => Some(Self::Frames),
            5 => Some(Self::Piezo),
            6 => Some(Self::ClockAnchors),
            7 => Some(Self::Lvdt),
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
            Self::Lvdt => "/lvdt/samples",
            Self::ClockAnchors => "/clock/anchors",
        }
    }

    pub const fn schema_name(self) -> &'static str {
        match self {
            Self::Events => "speckle.events.v1",
            Self::Triggers => "speckle.triggers.v1",
            Self::Rates => "speckle.rates.v1",
            Self::Frames => "speckle.frames.v1",
            Self::Piezo => "speckle.piezo.v1",
            Self::Lvdt => "speckle.lvdt.v1",
            Self::ClockAnchors => "speckle.clock.v1",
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
    if bytes.get(..MCAP_MAGIC.len()) != Some(MCAP_MAGIC.as_slice()) {
        return Err(ArtifactViolation::McapHeaderMagicMismatch);
    }
    let header_len = MCAP_MAGIC.len() + MCAP_HEADER_TAG.len();
    if bytes.get(MCAP_MAGIC.len()..header_len) != Some(MCAP_HEADER_TAG) {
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
        let remaining = bytes
            .get(offset..)
            .ok_or(ArtifactViolation::McapFooterMissing)?;
        if remaining.get(..footer.len()) == Some(footer.as_slice()) {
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
        let channel_code = remaining
            .first()
            .copied()
            .ok_or(ArtifactViolation::McapRecordTruncated { offset })?;
        if McapChannel::from_code(channel_code).is_none() {
            return Err(ArtifactViolation::McapRecordChannelInvalid {
                channel: channel_code,
            });
        }
        let length = u64::from(
            read_u32_le(remaining, 1).ok_or(ArtifactViolation::McapRecordTruncated { offset })?,
        );
        if length > MCAP_MAX_RECORD_PAYLOAD_BYTES {
            return Err(ArtifactViolation::McapRecordTooLarge {
                length_bytes: length,
                limit: MCAP_MAX_RECORD_PAYLOAD_BYTES,
            });
        }
        let length_usize = usize::try_from(length)
            .map_err(|source| ArtifactViolation::McapRecordLengthConversion { source })?;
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
    if bytes.get(..RRD_HEADER_TAG.len()) != Some(RRD_HEADER_TAG.as_slice()) {
        return Err(ArtifactViolation::RrdHeaderMismatch);
    }
    let footer_bytes = RRD_FOOTER_TAG.len() + 4;
    let footer_start = bytes.len() - footer_bytes;
    let footer_end = footer_start + RRD_FOOTER_TAG.len();
    if bytes.get(footer_start..footer_end) != Some(RRD_FOOTER_TAG.as_slice()) {
        return Err(ArtifactViolation::RrdFooterMissing);
    }
    let payload =
        bytes
            .get(RRD_HEADER_TAG.len()..footer_start)
            .ok_or(ArtifactViolation::RrdTooShort {
                bytes: bytes.len() as u64,
                minimum: RRD_ENVELOPE_MIN_BYTES,
            })?;
    let crc_offset = footer_start + RRD_FOOTER_TAG.len();
    let declared = read_u32_le(bytes, crc_offset).ok_or(ArtifactViolation::RrdTooShort {
        bytes: bytes.len() as u64,
        minimum: RRD_ENVELOPE_MIN_BYTES,
    })?;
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
        let length_bytes = u32::try_from(total)
            .map_err(|source| ArtifactViolation::PiezoSpoolLengthConversion { source })?;
        return Err(ArtifactViolation::PiezoSpoolRecordTooLarge {
            length_bytes,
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
        .map_err(|source| ArtifactViolation::PiezoSpoolEncode { source })
}

pub fn validate_piezo_payload(payload: &[u8]) -> Result<u64, ArtifactViolation> {
    if payload.len() > PIEZO_MAX_RECORD_BYTES {
        let length_bytes = u32::try_from(payload.len())
            .map_err(|source| ArtifactViolation::PiezoSpoolLengthConversion { source })?;
        return Err(ArtifactViolation::PiezoSpoolRecordTooLarge {
            length_bytes,
            limit: PIEZO_MAX_RECORD_BYTES,
        });
    }
    let batch = decode_piezo_batch(payload)
        .map_err(|source| ArtifactViolation::PiezoSpoolPayloadInvalid { source })?;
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

impl From<ReplayIndexCodecError> for ArtifactViolation {
    fn from(error: ReplayIndexCodecError) -> Self {
        match error {
            ReplayIndexCodecError::TruncatedHeader { .. } => Self::ReplayIndexTruncated,
            ReplayIndexCodecError::IntegerConversion { source } => {
                Self::ReplayIndexIntegerConversion { source }
            }
            ReplayIndexCodecError::InvalidMagic => Self::ReplayIndexMagicMismatch,
            ReplayIndexCodecError::UnsupportedVersion { actual } => {
                Self::ReplayIndexVersionMismatch {
                    expected: REPLAY_INDEX_VERSION,
                    actual,
                }
            }
            ReplayIndexCodecError::InvalidHeaderLength { actual, expected } => {
                Self::ReplayIndexHeaderLengthMismatch { expected, actual }
            }
            ReplayIndexCodecError::SectionLengthOverflow => Self::ReplayIndexSectionLengthOverflow,
            ReplayIndexCodecError::EntriesLengthMismatch { expected, actual } => {
                Self::ReplayIndexEntriesLengthMismatch { expected, actual }
            }
            ReplayIndexCodecError::ChannelsLengthMismatch { expected, actual } => {
                Self::ReplayIndexChannelsLengthMismatch { expected, actual }
            }
            ReplayIndexCodecError::ActivityLengthMismatch { expected, actual } => {
                Self::ReplayIndexActivityLengthMismatch { expected, actual }
            }
            ReplayIndexCodecError::EntriesCrcMismatch {
                declared,
                calculated,
            } => Self::ReplayIndexEntriesCrcMismatch {
                declared,
                calculated,
            },
            ReplayIndexCodecError::ActivityCrcMismatch {
                declared,
                calculated,
            } => Self::ReplayIndexActivityCrcMismatch {
                declared,
                calculated,
            },
        }
    }
}

pub fn encode_replay_index(
    source_size: u64,
    _source_digest: &OutputHash,
    source_revision: u64,
    payload: &[u8],
) -> Vec<u8> {
    let entries = pad_replay_index_entries(payload);
    let activity = [0_u8; REPLAY_INDEX_ACTIVITY_BYTES];
    let entry_count = entries.len() / REPLAY_INDEX_ENTRY_BYTES;
    encode_replay_index_artifact(
        ReplayIndexHeaderFields {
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
        },
        &entries,
        &[],
        &activity,
    )
}

pub fn validate_replay_index(bytes: &[u8]) -> Result<ReplayIndexSummary, ArtifactViolation> {
    validate_replay_index_bytes(bytes).map_err(ArtifactViolation::from)
}
