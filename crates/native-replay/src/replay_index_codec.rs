use std::collections::BTreeMap;

pub const REPLAY_INDEX_MAGIC: [u8; 8] = *b"PCAPRIDX";
pub const REPLAY_INDEX_VERSION: u32 = 3;
pub const REPLAY_INDEX_HEADER_BYTES: usize = 140;
pub const REPLAY_INDEX_ENTRY_BYTES: usize = 51;
pub const REPLAY_INDEX_CHANNEL_BYTES: usize = 10;
pub const REPLAY_INDEX_ACTIVITY_BINS: usize = 256;
pub const REPLAY_INDEX_ACTIVITY_BUCKET_US: u64 = 10_000;
pub const REPLAY_INDEX_ACTIVITY_BYTES: usize =
    REPLAY_INDEX_ACTIVITY_BINS * 2 * std::mem::size_of::<u64>();

const CRC32_POLYNOMIAL: u32 = 0xEDB8_8320;
const CRC32_TABLE: [u32; 256] = crc32_table();

const fn crc32_table() -> [u32; 256] {
    let mut table = [0_u32; 256];
    let mut index = 0_usize;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                CRC32_POLYNOMIAL ^ (value >> 1)
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

pub fn replay_index_crc32(bytes: &[u8]) -> u32 {
    let mut state = u32::MAX;
    for byte in bytes {
        let slot = ((state ^ u32::from(*byte)) & 0xff) as usize;
        state = CRC32_TABLE[slot] ^ (state >> 8);
    }
    !state
}

#[derive(Debug)]
pub enum ReplayIndexCodecError {
    TruncatedHeader {
        bytes: usize,
        minimum: usize,
    },
    InvalidMagic,
    UnsupportedVersion {
        actual: u32,
    },
    InvalidHeaderLength {
        actual: u32,
        expected: usize,
    },
    IntegerConversion {
        source: std::num::TryFromIntError,
    },
    SectionLengthOverflow,
    EntriesLengthMismatch {
        expected: usize,
        actual: usize,
    },
    ChannelsLengthMismatch {
        expected: usize,
        actual: usize,
    },
    ActivityLengthMismatch {
        expected: usize,
        actual: usize,
    },
    EntriesCrcMismatch {
        declared: u32,
        calculated: u32,
    },
    ActivityCrcMismatch {
        declared: u32,
        calculated: u32,
    },
}

impl std::fmt::Display for ReplayIndexCodecError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TruncatedHeader { bytes, minimum } => write!(
                formatter,
                "replay index is too short for its {minimum}-byte header ({bytes} bytes)"
            ),
            Self::InvalidMagic => {
                formatter.write_str("replay index magic does not match PCAPRIDX")
            }
            Self::UnsupportedVersion { actual } => {
                write!(formatter, "unsupported replay index version {actual}")
            }
            Self::InvalidHeaderLength { actual, expected } => write!(
                formatter,
                "replay index declares {actual} header bytes; expected {expected}"
            ),
            Self::IntegerConversion { source } => {
                write!(formatter, "replay index integer conversion failed: {source}")
            }
            Self::SectionLengthOverflow => {
                formatter.write_str("replay index section length overflows usize")
            }
            Self::EntriesLengthMismatch { expected, actual } => write!(
                formatter,
                "replay index entries section has {actual} bytes; expected {expected}"
            ),
            Self::ChannelsLengthMismatch { expected, actual } => write!(
                formatter,
                "replay index channels section has {actual} bytes; expected {expected}"
            ),
            Self::ActivityLengthMismatch { expected, actual } => write!(
                formatter,
                "replay index activity section has {actual} bytes; expected {expected}"
            ),
            Self::EntriesCrcMismatch {
                declared,
                calculated,
            } => write!(
                formatter,
                "replay index entries section CRC mismatch: declared 0x{declared:08x}, calculated 0x{calculated:08x}"
            ),
            Self::ActivityCrcMismatch {
                declared,
                calculated,
            } => write!(
                formatter,
                "replay index activity section CRC mismatch: declared 0x{declared:08x}, calculated 0x{calculated:08x}"
            ),
        }
    }
}

impl std::error::Error for ReplayIndexCodecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::IntegerConversion { source } => Some(source),
            _ => None,
        }
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayIndexHeaderFields {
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
}

fn header_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn header_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

pub fn decode_replay_index_header(
    bytes: &[u8],
) -> Result<ReplayIndexHeader, ReplayIndexCodecError> {
    if bytes.len() < 8 {
        return Err(ReplayIndexCodecError::TruncatedHeader {
            bytes: bytes.len(),
            minimum: REPLAY_INDEX_HEADER_BYTES,
        });
    }
    if bytes[..8] != REPLAY_INDEX_MAGIC[..] {
        return Err(ReplayIndexCodecError::InvalidMagic);
    }
    if bytes.len() < REPLAY_INDEX_HEADER_BYTES {
        return Err(ReplayIndexCodecError::TruncatedHeader {
            bytes: bytes.len(),
            minimum: REPLAY_INDEX_HEADER_BYTES,
        });
    }
    let version = header_u32(bytes, 8);
    if version != REPLAY_INDEX_VERSION {
        return Err(ReplayIndexCodecError::UnsupportedVersion { actual: version });
    }
    let header_bytes = header_u32(bytes, 12);
    if header_bytes as usize != REPLAY_INDEX_HEADER_BYTES {
        return Err(ReplayIndexCodecError::InvalidHeaderLength {
            actual: header_bytes,
            expected: REPLAY_INDEX_HEADER_BYTES,
        });
    }
    Ok(ReplayIndexHeader {
        version,
        header_bytes,
        source_size: header_u64(bytes, 16),
        source_mtime_ns: header_u64(bytes, 24),
        source_ctime_ns: header_u64(bytes, 32),
        source_device: header_u64(bytes, 40),
        source_inode: header_u64(bytes, 48),
        data_end_offset: header_u64(bytes, 56),
        declared_crc: header_u32(bytes, 64),
        calculated_crc: header_u32(bytes, 68),
        declared_crc_present: header_u32(bytes, 72) != 0,
        chunk_count: header_u32(bytes, 76),
        entry_count: header_u64(bytes, 80),
        message_count: header_u64(bytes, 88),
        event_count: header_u64(bytes, 96),
        trigger_count: header_u64(bytes, 104),
        sensor_start_us: header_u64(bytes, 112),
        sensor_end_us: header_u64(bytes, 120),
        channel_count: header_u32(bytes, 128),
        entries_crc: header_u32(bytes, 132),
        activity_crc: header_u32(bytes, 136),
    })
}

impl ReplayIndexHeader {
    pub fn from_fields(
        fields: ReplayIndexHeaderFields,
        entries: &[u8],
        activity: &[u8],
    ) -> Self {
        Self {
            version: REPLAY_INDEX_VERSION,
            header_bytes: REPLAY_INDEX_HEADER_BYTES as u32,
            source_size: fields.source_size,
            source_mtime_ns: fields.source_mtime_ns,
            source_ctime_ns: fields.source_ctime_ns,
            source_device: fields.source_device,
            source_inode: fields.source_inode,
            data_end_offset: fields.data_end_offset,
            declared_crc: fields.declared_crc,
            calculated_crc: fields.calculated_crc,
            declared_crc_present: fields.declared_crc_present,
            chunk_count: fields.chunk_count,
            entry_count: fields.entry_count,
            message_count: fields.message_count,
            event_count: fields.event_count,
            trigger_count: fields.trigger_count,
            sensor_start_us: fields.sensor_start_us,
            sensor_end_us: fields.sensor_end_us,
            channel_count: fields.channel_count,
            entries_crc: replay_index_crc32(entries),
            activity_crc: replay_index_crc32(activity),
        }
    }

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

    pub fn decode(bytes: &[u8]) -> Result<Self, ReplayIndexCodecError> {
        decode_replay_index_header(bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayIndexSummary {
    pub header: ReplayIndexHeader,
    pub file_bytes: u64,
}

pub fn validate_replay_index_bytes(
    bytes: &[u8],
) -> Result<ReplayIndexSummary, ReplayIndexCodecError> {
    let header = decode_replay_index_header(bytes)?;
    let entry_count = usize::try_from(header.entry_count)
        .map_err(|source| ReplayIndexCodecError::IntegerConversion { source })?;
    let entries_len = entry_count
        .checked_mul(REPLAY_INDEX_ENTRY_BYTES)
        .ok_or(ReplayIndexCodecError::SectionLengthOverflow)?;
    let channel_count = usize::try_from(header.channel_count)
        .map_err(|source| ReplayIndexCodecError::IntegerConversion { source })?;
    let channels_len = channel_count
        .checked_mul(REPLAY_INDEX_CHANNEL_BYTES)
        .ok_or(ReplayIndexCodecError::SectionLengthOverflow)?;
    let entries_start = REPLAY_INDEX_HEADER_BYTES;
    let entries_end = entries_start
        .checked_add(entries_len)
        .ok_or(ReplayIndexCodecError::SectionLengthOverflow)?;
    let channels_end = entries_end
        .checked_add(channels_len)
        .ok_or(ReplayIndexCodecError::SectionLengthOverflow)?;
    let activity_end = channels_end
        .checked_add(REPLAY_INDEX_ACTIVITY_BYTES)
        .ok_or(ReplayIndexCodecError::SectionLengthOverflow)?;
    if bytes.len() < entries_end {
        return Err(ReplayIndexCodecError::EntriesLengthMismatch {
            expected: entries_len,
            actual: bytes.len().saturating_sub(entries_start),
        });
    }
    if bytes.len() < channels_end {
        return Err(ReplayIndexCodecError::ChannelsLengthMismatch {
            expected: channels_len,
            actual: bytes.len().saturating_sub(entries_end),
        });
    }
    if bytes.len() != activity_end {
        return Err(ReplayIndexCodecError::ActivityLengthMismatch {
            expected: REPLAY_INDEX_ACTIVITY_BYTES,
            actual: bytes.len().saturating_sub(channels_end),
        });
    }
    let entries_crc = replay_index_crc32(&bytes[entries_start..entries_end]);
    if entries_crc != header.entries_crc {
        return Err(ReplayIndexCodecError::EntriesCrcMismatch {
            declared: header.entries_crc,
            calculated: entries_crc,
        });
    }
    let activity_crc = replay_index_crc32(&bytes[channels_end..activity_end]);
    if activity_crc != header.activity_crc {
        return Err(ReplayIndexCodecError::ActivityCrcMismatch {
            declared: header.activity_crc,
            calculated: activity_crc,
        });
    }
    Ok(ReplayIndexSummary {
        header,
        file_bytes: bytes.len() as u64,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayIndexEntry {
    pub sensor_start_us: u64,
    pub sensor_end_us: u64,
    pub log_time_ns: u64,
    pub chunk_ordinal: u32,
    pub message_ordinal: u32,
    pub message_offset: u32,
    pub sequence: u32,
    pub channel_id: u16,
    pub kind: u8,
    pub on_count: u32,
    pub off_count: u32,
}

impl ReplayIndexEntry {
    pub fn encode_into(&self, output: &mut Vec<u8>) {
        output.extend_from_slice(&self.sensor_start_us.to_le_bytes());
        output.extend_from_slice(&self.sensor_end_us.to_le_bytes());
        output.extend_from_slice(&self.log_time_ns.to_le_bytes());
        output.extend_from_slice(&self.chunk_ordinal.to_le_bytes());
        output.extend_from_slice(&self.message_ordinal.to_le_bytes());
        output.extend_from_slice(&self.message_offset.to_le_bytes());
        output.extend_from_slice(&self.sequence.to_le_bytes());
        output.extend_from_slice(&self.channel_id.to_le_bytes());
        output.push(self.kind);
        output.extend_from_slice(&self.on_count.to_le_bytes());
        output.extend_from_slice(&self.off_count.to_le_bytes());
    }
}

pub fn encode_replay_index_channel(
    channel_id: u16,
    message_count: u64,
) -> [u8; REPLAY_INDEX_CHANNEL_BYTES] {
    let mut channel = [0_u8; REPLAY_INDEX_CHANNEL_BYTES];
    channel[..2].copy_from_slice(&channel_id.to_le_bytes());
    channel[2..].copy_from_slice(&message_count.to_le_bytes());
    channel
}

pub fn activity_bins(
    activity: &BTreeMap<u64, (u64, u64)>,
    sensor_start_us: u64,
    sensor_end_us: u64,
) -> ([u64; REPLAY_INDEX_ACTIVITY_BINS], [u64; REPLAY_INDEX_ACTIVITY_BINS]) {
    let mut on = [0_u64; REPLAY_INDEX_ACTIVITY_BINS];
    let mut off = [0_u64; REPLAY_INDEX_ACTIVITY_BINS];
    let span = sensor_end_us
        .saturating_sub(sensor_start_us)
        .saturating_add(1)
        .max(1);
    for (&bucket, &(bucket_on, bucket_off)) in activity {
        let timestamp = bucket.saturating_mul(REPLAY_INDEX_ACTIVITY_BUCKET_US);
        let offset = timestamp.saturating_sub(sensor_start_us) as u128;
        let index = ((offset * REPLAY_INDEX_ACTIVITY_BINS as u128) / span as u128) as usize;
        let index = index.min(REPLAY_INDEX_ACTIVITY_BINS - 1);
        on[index] = on[index].saturating_add(bucket_on);
        off[index] = off[index].saturating_add(bucket_off);
    }
    (on, off)
}

pub fn encode_replay_index_activity_bins(
    activity: &BTreeMap<u64, (u64, u64)>,
    sensor_start_us: u64,
    sensor_end_us: u64,
) -> [u8; REPLAY_INDEX_ACTIVITY_BYTES] {
    let (on, off) = activity_bins(activity, sensor_start_us, sensor_end_us);
    let mut bytes = [0_u8; REPLAY_INDEX_ACTIVITY_BYTES];
    for (chunk, value) in bytes
        .chunks_exact_mut(8)
        .zip(on.iter().chain(off.iter()))
    {
        chunk.copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

pub fn pad_replay_index_entries(payload: &[u8]) -> Vec<u8> {
    let entry_count = payload.len().div_ceil(REPLAY_INDEX_ENTRY_BYTES);
    let entries_len = entry_count * REPLAY_INDEX_ENTRY_BYTES;
    let mut entries = vec![0_u8; entries_len];
    entries[..payload.len()].copy_from_slice(payload);
    entries
}

pub fn encode_replay_index_artifact(
    fields: ReplayIndexHeaderFields,
    entries: &[u8],
    channels: &[u8],
    activity: &[u8],
) -> Vec<u8> {
    let header = ReplayIndexHeader::from_fields(fields, entries, activity).encode();
    let mut bytes = Vec::with_capacity(
        REPLAY_INDEX_HEADER_BYTES + entries.len() + channels.len() + activity.len(),
    );
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(entries);
    bytes.extend_from_slice(channels);
    bytes.extend_from_slice(activity);
    bytes
}

#[cfg(test)]
mod tests {
    use super::{
        REPLAY_INDEX_ACTIVITY_BINS, REPLAY_INDEX_ACTIVITY_BYTES, REPLAY_INDEX_ENTRY_BYTES,
        REPLAY_INDEX_HEADER_BYTES, REPLAY_INDEX_MAGIC, REPLAY_INDEX_VERSION, ReplayIndexCodecError,
        ReplayIndexEntry, ReplayIndexHeader, ReplayIndexHeaderFields, activity_bins,
        decode_replay_index_header, encode_replay_index_activity_bins,
        encode_replay_index_artifact, encode_replay_index_channel, pad_replay_index_entries,
        replay_index_crc32, validate_replay_index_bytes,
    };
    use std::collections::BTreeMap;

    fn sample_fields() -> ReplayIndexHeaderFields {
        ReplayIndexHeaderFields {
            source_size: 4_096,
            source_mtime_ns: 10,
            source_ctime_ns: 11,
            source_device: 12,
            source_inode: 13,
            data_end_offset: 2_048,
            declared_crc: 0x1234_5678,
            calculated_crc: 0x8765_4321,
            declared_crc_present: true,
            chunk_count: 2,
            entry_count: 1,
            message_count: 3,
            event_count: 4,
            trigger_count: 5,
            sensor_start_us: 100,
            sensor_end_us: 900,
            channel_count: 1,
        }
    }

    #[test]
    fn crc32_matches_reference_vectors() {
        assert_eq!(replay_index_crc32(&[]), 0);
        assert_eq!(replay_index_crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(replay_index_crc32(b"hello"), 0x3610_A686);
    }

    #[test]
    fn header_round_trips_and_rejects_invalid_layout() {
        let entries = pad_replay_index_entries(b"entry-payload");
        let activity = encode_replay_index_activity_bins(&BTreeMap::new(), 0, 0);
        let header = ReplayIndexHeader::from_fields(sample_fields(), &entries, &activity);
        assert_eq!(header.version, REPLAY_INDEX_VERSION);
        assert_eq!(header.header_bytes, REPLAY_INDEX_HEADER_BYTES as u32);
        let bytes = header.encode();
        assert_eq!(&bytes[..8], &REPLAY_INDEX_MAGIC);
        assert!(matches!(
            ReplayIndexHeader::decode(&bytes),
            Ok(decoded) if decoded == header
        ));
        assert_eq!(decode_replay_index_header(&bytes).ok(), Some(header));

        let mut bad_magic = bytes;
        bad_magic[0] ^= 0xff;
        assert!(matches!(
            ReplayIndexHeader::decode(&bad_magic),
            Err(ReplayIndexCodecError::InvalidMagic)
        ));

        let mut bad_version = bytes;
        bad_version[8..12].copy_from_slice(&99_u32.to_le_bytes());
        assert!(matches!(
            ReplayIndexHeader::decode(&bad_version),
            Err(ReplayIndexCodecError::UnsupportedVersion { actual: 99 })
        ));

        let mut bad_length = bytes;
        bad_length[12..16].copy_from_slice(&71_u32.to_le_bytes());
        assert!(matches!(
            ReplayIndexHeader::decode(&bad_length),
            Err(ReplayIndexCodecError::InvalidHeaderLength {
                actual: 71,
                expected: REPLAY_INDEX_HEADER_BYTES,
            })
        ));

        assert!(matches!(
            ReplayIndexHeader::decode(&bytes[..8]),
            Err(ReplayIndexCodecError::TruncatedHeader {
                bytes: 8,
                minimum: REPLAY_INDEX_HEADER_BYTES,
            })
        ));
    }

    #[test]
    fn validation_accepts_encoded_layout_and_rejects_crc_and_length_drift() {
        let entries = pad_replay_index_entries(b"entry-payload");
        let activity = encode_replay_index_activity_bins(&BTreeMap::new(), 0, 0);
        let fields = ReplayIndexHeaderFields {
            entry_count: (entries.len() / REPLAY_INDEX_ENTRY_BYTES) as u64,
            channel_count: 0,
            ..sample_fields()
        };
        let expected = ReplayIndexHeader::from_fields(fields, &entries, &activity).encode();
        let bytes = encode_replay_index_artifact(fields, &entries, &[], &activity);
        assert_eq!(&bytes[..REPLAY_INDEX_HEADER_BYTES], &expected[..]);
        let summary = validate_replay_index_bytes(&bytes).ok().expect("valid index");
        assert_eq!(summary.file_bytes, bytes.len() as u64);
        assert_eq!(summary.header.entries_crc, replay_index_crc32(&entries));

        let mut bad_entries = bytes.clone();
        bad_entries[REPLAY_INDEX_HEADER_BYTES] ^= 0x01;
        assert!(matches!(
            validate_replay_index_bytes(&bad_entries),
            Err(ReplayIndexCodecError::EntriesCrcMismatch { .. })
        ));

        let mut bad_activity = bytes.clone();
        let last = bad_activity.len() - 1;
        bad_activity[last] ^= 0x01;
        assert!(matches!(
            validate_replay_index_bytes(&bad_activity),
            Err(ReplayIndexCodecError::ActivityCrcMismatch { .. })
        ));

        let mut truncated = bytes.clone();
        truncated.truncate(truncated.len() - 1);
        assert!(matches!(
            validate_replay_index_bytes(&truncated),
            Err(ReplayIndexCodecError::ActivityLengthMismatch { .. })
        ));

        let missing_entries = &bytes[..REPLAY_INDEX_HEADER_BYTES + REPLAY_INDEX_ENTRY_BYTES / 2];
        assert!(matches!(
            validate_replay_index_bytes(missing_entries),
            Err(ReplayIndexCodecError::EntriesLengthMismatch { .. })
        ));

        assert_eq!(REPLAY_INDEX_ACTIVITY_BYTES, 4096);
        assert_eq!(REPLAY_INDEX_ACTIVITY_BINS, 256);
    }

    #[test]
    fn entry_channel_and_activity_encoders_follow_fixed_layout() {
        let entry = ReplayIndexEntry {
            sensor_start_us: 1,
            sensor_end_us: 2,
            log_time_ns: 3,
            chunk_ordinal: 4,
            message_ordinal: 5,
            message_offset: 6,
            sequence: 7,
            channel_id: 8,
            kind: 9,
            on_count: 10,
            off_count: 11,
        };
        let mut encoded = Vec::new();
        entry.encode_into(&mut encoded);
        assert_eq!(encoded.len(), REPLAY_INDEX_ENTRY_BYTES);
        assert_eq!(&encoded[0..8], &1_u64.to_le_bytes());
        assert_eq!(&encoded[8..16], &2_u64.to_le_bytes());
        assert_eq!(&encoded[16..24], &3_u64.to_le_bytes());
        assert_eq!(&encoded[24..28], &4_u32.to_le_bytes());
        assert_eq!(&encoded[28..32], &5_u32.to_le_bytes());
        assert_eq!(&encoded[32..36], &6_u32.to_le_bytes());
        assert_eq!(&encoded[36..40], &7_u32.to_le_bytes());
        assert_eq!(&encoded[40..42], &8_u16.to_le_bytes());
        assert_eq!(encoded[42], 9);
        assert_eq!(&encoded[43..47], &10_u32.to_le_bytes());
        assert_eq!(&encoded[47..51], &11_u32.to_le_bytes());

        let channel = encode_replay_index_channel(8, 42);
        assert_eq!(channel.len(), 10);
        assert_eq!(&channel[..2], &8_u16.to_le_bytes());
        assert_eq!(&channel[2..], &42_u64.to_le_bytes());

        let mut activity = BTreeMap::new();
        activity.insert(0, (3, 4));
        activity.insert(255, (5, 6));
        let (on, off) = activity_bins(&activity, 0, 1_999_999);
        assert_eq!(on.iter().sum::<u64>(), 8);
        assert_eq!(off.iter().sum::<u64>(), 10);
        assert!(on[0] > 0);
        assert!(on[REPLAY_INDEX_ACTIVITY_BINS - 1] > 0);
        let encoded = encode_replay_index_activity_bins(&activity, 0, 1_999_999);
        assert_eq!(encoded.len(), REPLAY_INDEX_ACTIVITY_BYTES);
        assert_eq!(
            u64::from_le_bytes(encoded[0..8].try_into().expect("first activity bin")),
            on[0]
        );
        let last_start = REPLAY_INDEX_ACTIVITY_BINS * 8;
        assert_eq!(
            u64::from_le_bytes(
                encoded[last_start..last_start + 8]
                    .try_into()
                    .expect("first offset activity bin")
            ),
            off[0]
        );
    }
}
