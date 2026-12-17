use crate::digest::{OutputHash, sha256};

use super::finalization::ArtifactViolation;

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
const RAW_RECORD_KIND_BLOCK: u16 = 1;
const RAW_RECORD_KIND_COMPLETION: u16 = 2;
const RAW_CONTAINER_VERSION: u16 = 2;
const RAW_EVT3_ENCODING: u16 = 1;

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
pub const REPLAY_INDEX_HEADER_BYTES: usize = 72;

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
) -> Vec<u8> {
    let mut fixed = [0_u8; RAW_FILE_HEADER_BYTES];
    fixed[0..8].copy_from_slice(&RAW_FILE_MAGIC);
    fixed[8..10].copy_from_slice(&RAW_CONTAINER_VERSION.to_le_bytes());
    fixed[10..12].copy_from_slice(&RAW_EVT3_ENCODING.to_le_bytes());
    fixed[16..20].copy_from_slice(&width.to_le_bytes());
    fixed[20..24].copy_from_slice(&height.to_le_bytes());
    fixed[28..36].copy_from_slice(&created_unix_ns.to_le_bytes());
    fixed[36..52].copy_from_slice(&session_id);
    let header_crc = crc32(&fixed[..60]);
    fixed[60..64].copy_from_slice(&header_crc.to_le_bytes());
    fixed.to_vec()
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
    let Some(body_length) = u32::try_from(RAW_BLOCK_BODY_BYTES.saturating_add(payload.len())).ok()
    else {
        return Err(ArtifactViolation::RawBlockTooLarge {
            length_bytes: payload.len(),
            limit: RAW_MAX_BLOCK_PAYLOAD_BYTES,
        });
    };
    let mut record = Vec::with_capacity(RAW_BLOCK_OVERHEAD_BYTES.saturating_add(payload.len()));
    record.extend_from_slice(&RAW_BLOCK_MAGIC);
    record.extend_from_slice(&RAW_RECORD_KIND_BLOCK.to_le_bytes());
    record.extend_from_slice(&0_u16.to_le_bytes());
    record.extend_from_slice(&body_length.to_le_bytes());
    record.extend_from_slice(&0_u32.to_le_bytes());
    let body_start = record.len();
    record.extend_from_slice(&sequence.to_le_bytes());
    record.extend_from_slice(&receipt_unix_ns.to_le_bytes());
    record.extend_from_slice(&receipt_monotonic_ns.to_le_bytes());
    record.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    record.extend_from_slice(&0_u32.to_le_bytes());
    record.extend_from_slice(payload);
    let body_crc = crc32(&record[body_start..]);
    record[12..16].copy_from_slice(&body_crc.to_le_bytes());
    record.extend_from_slice(&RAW_RECORD_TRAILER_MAGIC);
    Ok(record)
}

pub fn encode_raw_completion_record(
    block_count: u64,
    payload_bytes: u64,
    completed_unix_ns: u64,
    payload_crc32: u32,
) -> Vec<u8> {
    let mut record = Vec::with_capacity(RAW_COMPLETION_RECORD_BYTES);
    record.extend_from_slice(&RAW_COMPLETION_MAGIC);
    record.extend_from_slice(&RAW_RECORD_KIND_COMPLETION.to_le_bytes());
    record.extend_from_slice(&0_u16.to_le_bytes());
    record.extend_from_slice(&(RAW_COMPLETION_BODY_BYTES as u32).to_le_bytes());
    record.extend_from_slice(&0_u32.to_le_bytes());
    let body_start = record.len();
    record.extend_from_slice(&block_count.to_le_bytes());
    record.extend_from_slice(&payload_bytes.to_le_bytes());
    record.extend_from_slice(&completed_unix_ns.to_le_bytes());
    record.extend_from_slice(&payload_crc32.to_le_bytes());
    record.extend_from_slice(&0_u32.to_le_bytes());
    record.extend_from_slice(&RAW_COMPLETION_MARKER);
    let body_crc = crc32(&record[body_start..]);
    record[12..16].copy_from_slice(&body_crc.to_le_bytes());
    record.extend_from_slice(&RAW_RECORD_TRAILER_MAGIC);
    record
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
    let Some(count) = u32::try_from(samples.len()).ok() else {
        return Err(ArtifactViolation::PiezoSpoolPayloadInvalid);
    };
    let mut previous: Option<PiezoSample> = None;
    for sample in samples {
        if let Some(prior) = previous
            && (sample.device_us < prior.device_us || sample.host_mono_ns < prior.host_mono_ns)
        {
            return Err(ArtifactViolation::PiezoSpoolPayloadInvalid);
        }
        previous = Some(*sample);
    }
    let first_device_us = samples.first().map_or(0, |sample| sample.device_us);
    let first_host_mono_ns = samples.first().map_or(0, |sample| sample.host_mono_ns);
    let total = PIEZO_HEADER_BYTES.saturating_add(samples.len().saturating_mul(PIEZO_RECORD_BYTES));
    if total > PIEZO_MAX_RECORD_BYTES {
        return Err(ArtifactViolation::PiezoSpoolRecordTooLarge {
            length_bytes: total as u32,
            limit: PIEZO_MAX_RECORD_BYTES,
        });
    }
    let mut payload = Vec::with_capacity(total);
    payload.extend_from_slice(b"PZO1");
    payload.extend_from_slice(&count.to_le_bytes());
    payload.extend_from_slice(&first_device_us.to_le_bytes());
    payload.extend_from_slice(&first_host_mono_ns.to_le_bytes());
    for sample in samples {
        let Some(dt_us) = u32::try_from(sample.device_us - first_device_us).ok() else {
            return Err(ArtifactViolation::PiezoSpoolPayloadInvalid);
        };
        let Some(host_dt_us) =
            u32::try_from((sample.host_mono_ns - first_host_mono_ns) / 1_000).ok()
        else {
            return Err(ArtifactViolation::PiezoSpoolPayloadInvalid);
        };
        payload.extend_from_slice(&dt_us.to_le_bytes());
        payload.extend_from_slice(&sample.raw.to_le_bytes());
        payload.extend_from_slice(&0_u16.to_le_bytes());
        payload.extend_from_slice(&host_dt_us.to_le_bytes());
    }
    Ok(payload)
}

pub fn validate_piezo_payload(payload: &[u8]) -> Result<u64, ArtifactViolation> {
    if payload.len() < PIEZO_HEADER_BYTES {
        return Err(ArtifactViolation::PiezoSpoolPayloadInvalid);
    }
    if &payload[..4] != b"PZO1" {
        return Err(ArtifactViolation::PiezoSpoolPayloadInvalid);
    }
    let count = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let Some(count_usize) = usize::try_from(count).ok() else {
        return Err(ArtifactViolation::PiezoSpoolPayloadInvalid);
    };
    let expected = PIEZO_HEADER_BYTES
        .checked_add(
            count_usize
                .checked_mul(PIEZO_RECORD_BYTES)
                .ok_or(ArtifactViolation::PiezoSpoolPayloadInvalid)?,
        )
        .ok_or(ArtifactViolation::PiezoSpoolPayloadInvalid)?;
    if expected != payload.len() {
        return Err(ArtifactViolation::PiezoSpoolPayloadInvalid);
    }
    for index in 0..count as usize {
        let offset = PIEZO_HEADER_BYTES + index * PIEZO_RECORD_BYTES;
        let reserved = u16::from_le_bytes([payload[offset + 6], payload[offset + 7]]);
        if reserved != 0 {
            return Err(ArtifactViolation::PiezoSpoolPayloadInvalid);
        }
    }
    Ok(u64::from(count))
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

pub fn encode_replay_index(
    source_size: u64,
    source_digest: &OutputHash,
    source_revision: u64,
    payload: &[u8],
) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(REPLAY_INDEX_HEADER_BYTES + payload.len());
    bytes.extend_from_slice(&REPLAY_INDEX_MAGIC);
    bytes.extend_from_slice(&REPLAY_INDEX_VERSION.to_le_bytes());
    bytes.extend_from_slice(&source_size.to_le_bytes());
    bytes.extend_from_slice(source_digest.as_bytes());
    bytes.extend_from_slice(&source_revision.to_le_bytes());
    bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&crc32(payload).to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayIndexSummary {
    pub version: u32,
    pub source_size: u64,
    pub source_digest: OutputHash,
    pub source_revision: u64,
    pub payload_len: u64,
    pub payload_crc32: u32,
    pub file_bytes: u64,
}

pub fn validate_replay_index(bytes: &[u8]) -> Result<ReplayIndexSummary, ArtifactViolation> {
    if bytes.len() < 8 {
        return Err(ArtifactViolation::ReplayIndexTruncated);
    }
    if bytes[..8] != REPLAY_INDEX_MAGIC {
        return Err(ArtifactViolation::ReplayIndexMagicMismatch);
    }
    if bytes.len() < REPLAY_INDEX_HEADER_BYTES {
        return Err(ArtifactViolation::ReplayIndexTruncated);
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != REPLAY_INDEX_VERSION {
        return Err(ArtifactViolation::ReplayIndexVersionMismatch {
            expected: REPLAY_INDEX_VERSION,
            actual: version,
        });
    }
    let source_size = read_u64_le(bytes, 12).ok_or(ArtifactViolation::ReplayIndexTruncated)?;
    let mut digest = [0_u8; 32];
    digest.copy_from_slice(&bytes[20..52]);
    let source_revision = read_u64_le(bytes, 52).ok_or(ArtifactViolation::ReplayIndexTruncated)?;
    let payload_len = read_u64_le(bytes, 60).ok_or(ArtifactViolation::ReplayIndexTruncated)?;
    let declared_crc = u32::from_le_bytes([bytes[68], bytes[69], bytes[70], bytes[71]]);
    let Some(payload_len_usize) = usize::try_from(payload_len).ok() else {
        return Err(ArtifactViolation::ReplayIndexTruncated);
    };
    let expected_len = REPLAY_INDEX_HEADER_BYTES
        .checked_add(payload_len_usize)
        .ok_or(ArtifactViolation::ReplayIndexTruncated)?;
    if bytes.len() != expected_len {
        return Err(ArtifactViolation::ReplayIndexTruncated);
    }
    let payload = &bytes[REPLAY_INDEX_HEADER_BYTES..];
    let calculated_crc = crc32(payload);
    if declared_crc != calculated_crc {
        return Err(ArtifactViolation::ReplayIndexCrcMismatch {
            declared: declared_crc,
            calculated: calculated_crc,
        });
    }
    Ok(ReplayIndexSummary {
        version,
        source_size,
        source_digest: OutputHash::from_bytes(digest),
        source_revision,
        payload_len,
        payload_crc32: calculated_crc,
        file_bytes: bytes.len() as u64,
    })
}
