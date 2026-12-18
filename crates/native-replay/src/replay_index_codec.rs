use std::{collections::BTreeMap, sync::LazyLock};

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
static CRC32_TABLE: LazyLock<[u32; 256]> = LazyLock::new(crc32_table);

fn crc32_table() -> [u32; 256] {
    let mut table = [0_u32; 256];
    for (index, slot) in table.iter_mut().enumerate() {
        let mut value = index as u32;
        for _ in 0..8 {
            value = if value & 1 != 0 {
                CRC32_POLYNOMIAL ^ (value >> 1)
            } else {
                value >> 1
            };
        }
        *slot = value;
    }
    table
}

fn crc32_step(state: u32, byte: u8) -> u32 {
    let mut value = state ^ u32::from(byte);
    for _ in 0..8 {
        value = if value & 1 != 0 {
            CRC32_POLYNOMIAL ^ (value >> 1)
        } else {
            value >> 1
        };
    }
    value
}

pub fn replay_index_crc32(bytes: &[u8]) -> u32 {
    let mut state = u32::MAX;
    for byte in bytes {
        let slot = ((state ^ u32::from(*byte)) & 0xff) as usize;
        let table_entry = match CRC32_TABLE.get(slot).copied() {
            Some(entry) => entry,
            None => crc32_step(0, *byte),
        };
        state = table_entry ^ (state >> 8);
    }
    !state
}

#[derive(Debug)]
pub enum ReplayIndexCodecError {
    TruncatedHeader { bytes: usize, minimum: usize },
    InvalidMagic,
    UnsupportedVersion { actual: u32 },
    InvalidHeaderLength { actual: u32, expected: usize },
    IntegerConversion { source: std::num::TryFromIntError },
    SectionLengthOverflow,
    EntriesLengthMismatch { expected: usize, actual: usize },
    ChannelsLengthMismatch { expected: usize, actual: usize },
    ActivityLengthMismatch { expected: usize, actual: usize },
    EntriesCrcMismatch { declared: u32, calculated: u32 },
    ActivityCrcMismatch { declared: u32, calculated: u32 },
}

impl std::fmt::Display for ReplayIndexCodecError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TruncatedHeader { bytes, minimum } => write!(
                formatter,
                "replay index is too short for its {minimum}-byte header ({bytes} bytes)"
            ),
            Self::InvalidMagic => formatter.write_str("replay index magic does not match PCAPRIDX"),
            Self::UnsupportedVersion { actual } => {
                write!(formatter, "unsupported replay index version {actual}")
            }
            Self::InvalidHeaderLength { actual, expected } => write!(
                formatter,
                "replay index declares {actual} header bytes; expected {expected}"
            ),
            Self::IntegerConversion { source } => {
                write!(
                    formatter,
                    "replay index integer conversion failed: {source}"
                )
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

fn header_array<const N: usize>(
    bytes: &[u8],
    offset: usize,
) -> Result<[u8; N], ReplayIndexCodecError> {
    let end = offset
        .checked_add(N)
        .ok_or(ReplayIndexCodecError::SectionLengthOverflow)?;
    let slice = bytes
        .get(offset..end)
        .ok_or(ReplayIndexCodecError::TruncatedHeader {
            bytes: bytes.len(),
            minimum: REPLAY_INDEX_HEADER_BYTES,
        })?;
    match <[u8; N]>::try_from(slice) {
        Ok(array) => Ok(array),
        Err(_) => Err(ReplayIndexCodecError::TruncatedHeader {
            bytes: bytes.len(),
            minimum: REPLAY_INDEX_HEADER_BYTES,
        }),
    }
}

fn header_u32(bytes: &[u8], offset: usize) -> Result<u32, ReplayIndexCodecError> {
    header_array::<4>(bytes, offset).map(u32::from_le_bytes)
}

fn header_u64(bytes: &[u8], offset: usize) -> Result<u64, ReplayIndexCodecError> {
    header_array::<8>(bytes, offset).map(u64::from_le_bytes)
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
    if bytes.get(..8) != Some(REPLAY_INDEX_MAGIC.as_slice()) {
        return Err(ReplayIndexCodecError::InvalidMagic);
    }
    if bytes.len() < REPLAY_INDEX_HEADER_BYTES {
        return Err(ReplayIndexCodecError::TruncatedHeader {
            bytes: bytes.len(),
            minimum: REPLAY_INDEX_HEADER_BYTES,
        });
    }
    let version = header_u32(bytes, 8)?;
    if version != REPLAY_INDEX_VERSION {
        return Err(ReplayIndexCodecError::UnsupportedVersion { actual: version });
    }
    let header_bytes = header_u32(bytes, 12)?;
    if header_bytes as usize != REPLAY_INDEX_HEADER_BYTES {
        return Err(ReplayIndexCodecError::InvalidHeaderLength {
            actual: header_bytes,
            expected: REPLAY_INDEX_HEADER_BYTES,
        });
    }
    Ok(ReplayIndexHeader {
        version,
        header_bytes,
        source_size: header_u64(bytes, 16)?,
        source_mtime_ns: header_u64(bytes, 24)?,
        source_ctime_ns: header_u64(bytes, 32)?,
        source_device: header_u64(bytes, 40)?,
        source_inode: header_u64(bytes, 48)?,
        data_end_offset: header_u64(bytes, 56)?,
        declared_crc: header_u32(bytes, 64)?,
        calculated_crc: header_u32(bytes, 68)?,
        declared_crc_present: header_u32(bytes, 72)? != 0,
        chunk_count: header_u32(bytes, 76)?,
        entry_count: header_u64(bytes, 80)?,
        message_count: header_u64(bytes, 88)?,
        event_count: header_u64(bytes, 96)?,
        trigger_count: header_u64(bytes, 104)?,
        sensor_start_us: header_u64(bytes, 112)?,
        sensor_end_us: header_u64(bytes, 120)?,
        channel_count: header_u32(bytes, 128)?,
        entries_crc: header_u32(bytes, 132)?,
        activity_crc: header_u32(bytes, 136)?,
    })
}

impl ReplayIndexHeader {
    pub fn from_fields(fields: ReplayIndexHeaderFields, entries: &[u8], activity: &[u8]) -> Self {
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
        for (slot, byte) in header.iter_mut().zip(bytes.iter().copied()) {
            *slot = byte;
        }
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
    let entries_bytes = bytes
        .get(entries_start..entries_end)
        .ok_or(ReplayIndexCodecError::EntriesLengthMismatch {
            expected: entries_len,
            actual: bytes.len().saturating_sub(entries_start),
        })?;
    let entries_crc = replay_index_crc32(entries_bytes);
    if entries_crc != header.entries_crc {
        return Err(ReplayIndexCodecError::EntriesCrcMismatch {
            declared: header.entries_crc,
            calculated: entries_crc,
        });
    }
    let activity_bytes = bytes
        .get(channels_end..activity_end)
        .ok_or(ReplayIndexCodecError::ActivityLengthMismatch {
            expected: REPLAY_INDEX_ACTIVITY_BYTES,
            actual: bytes.len().saturating_sub(channels_end),
        })?;
    let activity_crc = replay_index_crc32(activity_bytes);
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
    for (target, byte) in channel.iter_mut().take(2).zip(channel_id.to_le_bytes()) {
        *target = byte;
    }
    for (target, byte) in channel.iter_mut().skip(2).zip(message_count.to_le_bytes()) {
        *target = byte;
    }
    channel
}

pub fn activity_bins(
    activity: &BTreeMap<u64, (u64, u64)>,
    sensor_start_us: u64,
    sensor_end_us: u64,
) -> (
    [u64; REPLAY_INDEX_ACTIVITY_BINS],
    [u64; REPLAY_INDEX_ACTIVITY_BINS],
) {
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
        if let Some(slot) = on.get_mut(index) {
            *slot = slot.saturating_add(bucket_on);
        }
        if let Some(slot) = off.get_mut(index) {
            *slot = slot.saturating_add(bucket_off);
        }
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
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(on.iter().chain(off.iter()))
    {
        *chunk = value.to_le_bytes();
    }
    bytes
}

pub fn pad_replay_index_entries(payload: &[u8]) -> Vec<u8> {
    let entry_count = payload.len().div_ceil(REPLAY_INDEX_ENTRY_BYTES);
    let entries_len = entry_count * REPLAY_INDEX_ENTRY_BYTES;
    let mut entries = vec![0_u8; entries_len];
    for (slot, byte) in entries.iter_mut().zip(payload.iter().copied()) {
        *slot = byte;
    }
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
    use std::{
        collections::BTreeMap,
        io,
        ops::Range,
    };

    fn bytes_at(bytes: &[u8], range: Range<usize>) -> Result<&[u8], io::Error> {
        bytes
            .get(range)
            .ok_or_else(|| io::Error::other("fixture byte range is unavailable"))
    }

    fn u64_at(bytes: &[u8], offset: usize) -> Result<u64, io::Error> {
        let end = offset
            .checked_add(8)
            .ok_or_else(|| io::Error::other("fixture offset overflowed"))?;
        let slice = bytes_at(bytes, offset..end)?;
        match <[u8; 8]>::try_from(slice) {
            Ok(array) => Ok(u64::from_le_bytes(array)),
            Err(_) => Err(io::Error::other("fixture integer field is truncated")),
        }
    }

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
    fn header_round_trips_and_rejects_invalid_layout() -> Result<(), Box<dyn std::error::Error>> {
        let entries = pad_replay_index_entries(b"entry-payload");
        let activity = encode_replay_index_activity_bins(&BTreeMap::new(), 0, 0);
        let header = ReplayIndexHeader::from_fields(sample_fields(), &entries, &activity);
        assert_eq!(header.version, REPLAY_INDEX_VERSION);
        assert_eq!(header.header_bytes, REPLAY_INDEX_HEADER_BYTES as u32);
        let bytes = header.encode();
        assert_eq!(
            bytes_at(&bytes, 0..8)?,
            REPLAY_INDEX_MAGIC.as_slice()
        );
        assert!(matches!(
            ReplayIndexHeader::decode(&bytes),
            Ok(decoded) if decoded == header
        ));
        assert!(matches!(
            decode_replay_index_header(&bytes),
            Ok(decoded) if decoded == header
        ));

        let mut bad_magic = bytes;
        let first = bad_magic
            .get_mut(0)
            .ok_or_else(|| io::Error::other("magic byte is unavailable"))?;
        *first ^= 0xff;
        assert!(matches!(
            ReplayIndexHeader::decode(&bad_magic),
            Err(ReplayIndexCodecError::InvalidMagic)
        ));

        let mut bad_version = bytes;
        let version_field = bad_version
            .get_mut(8..12)
            .ok_or_else(|| io::Error::other("version field is unavailable"))?;
        version_field.copy_from_slice(&99_u32.to_le_bytes());
        assert!(matches!(
            ReplayIndexHeader::decode(&bad_version),
            Err(ReplayIndexCodecError::UnsupportedVersion { actual: 99 })
        ));

        let mut bad_length = bytes;
        let length_field = bad_length
            .get_mut(12..16)
            .ok_or_else(|| io::Error::other("header length field is unavailable"))?;
        length_field.copy_from_slice(&71_u32.to_le_bytes());
        assert!(matches!(
            ReplayIndexHeader::decode(&bad_length),
            Err(ReplayIndexCodecError::InvalidHeaderLength {
                actual: 71,
                expected: REPLAY_INDEX_HEADER_BYTES,
            })
        ));

        let truncated = bytes_at(&bytes, 0..8)?;
        assert!(matches!(
            ReplayIndexHeader::decode(truncated),
            Err(ReplayIndexCodecError::TruncatedHeader {
                bytes: 8,
                minimum: REPLAY_INDEX_HEADER_BYTES,
            })
        ));
        Ok(())
    }

    #[test]
    fn validation_accepts_encoded_layout_and_rejects_crc_and_length_drift(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let entries = pad_replay_index_entries(b"entry-payload");
        let activity = encode_replay_index_activity_bins(&BTreeMap::new(), 0, 0);
        let fields = ReplayIndexHeaderFields {
            entry_count: (entries.len() / REPLAY_INDEX_ENTRY_BYTES) as u64,
            channel_count: 0,
            ..sample_fields()
        };
        let expected = ReplayIndexHeader::from_fields(fields, &entries, &activity).encode();
        let bytes = encode_replay_index_artifact(fields, &entries, &[], &activity);
        assert_eq!(
            bytes_at(&bytes, 0..REPLAY_INDEX_HEADER_BYTES)?,
            expected.as_slice()
        );
        let summary = validate_replay_index_bytes(&bytes)?;
        assert_eq!(summary.file_bytes, bytes.len() as u64);
        assert_eq!(summary.header.entries_crc, replay_index_crc32(&entries));

        let mut bad_entries = bytes.clone();
        let entry_byte = bad_entries
            .get_mut(REPLAY_INDEX_HEADER_BYTES)
            .ok_or_else(|| io::Error::other("entries field is unavailable"))?;
        *entry_byte ^= 0x01;
        assert!(matches!(
            validate_replay_index_bytes(&bad_entries),
            Err(ReplayIndexCodecError::EntriesCrcMismatch { .. })
        ));

        let mut bad_activity = bytes.clone();
        let last = bad_activity
            .len()
            .checked_sub(1)
            .ok_or_else(|| io::Error::other("fixture is empty"))?;
        let activity_byte = bad_activity
            .get_mut(last)
            .ok_or_else(|| io::Error::other("activity byte is unavailable"))?;
        *activity_byte ^= 0x01;
        assert!(matches!(
            validate_replay_index_bytes(&bad_activity),
            Err(ReplayIndexCodecError::ActivityCrcMismatch { .. })
        ));

        let mut truncated = bytes.clone();
        truncated.truncate(truncated.len().saturating_sub(1));
        assert!(matches!(
            validate_replay_index_bytes(&truncated),
            Err(ReplayIndexCodecError::ActivityLengthMismatch { .. })
        ));

        let missing_entries = bytes_at(
            &bytes,
            0..REPLAY_INDEX_HEADER_BYTES + REPLAY_INDEX_ENTRY_BYTES / 2,
        )?;
        assert!(matches!(
            validate_replay_index_bytes(missing_entries),
            Err(ReplayIndexCodecError::EntriesLengthMismatch { .. })
        ));

        assert_eq!(REPLAY_INDEX_ACTIVITY_BYTES, 4096);
        assert_eq!(REPLAY_INDEX_ACTIVITY_BINS, 256);
        Ok(())
    }

    #[test]
    fn entry_channel_and_activity_encoders_follow_fixed_layout(
    ) -> Result<(), Box<dyn std::error::Error>> {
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
        assert_eq!(bytes_at(&encoded, 0..8)?, 1_u64.to_le_bytes().as_slice());
        assert_eq!(bytes_at(&encoded, 8..16)?, 2_u64.to_le_bytes().as_slice());
        assert_eq!(bytes_at(&encoded, 16..24)?, 3_u64.to_le_bytes().as_slice());
        assert_eq!(bytes_at(&encoded, 24..28)?, 4_u32.to_le_bytes().as_slice());
        assert_eq!(bytes_at(&encoded, 28..32)?, 5_u32.to_le_bytes().as_slice());
        assert_eq!(bytes_at(&encoded, 32..36)?, 6_u32.to_le_bytes().as_slice());
        assert_eq!(bytes_at(&encoded, 36..40)?, 7_u32.to_le_bytes().as_slice());
        assert_eq!(bytes_at(&encoded, 40..42)?, 8_u16.to_le_bytes().as_slice());
        assert_eq!(encoded.get(42), Some(&9));
        assert_eq!(bytes_at(&encoded, 43..47)?, 10_u32.to_le_bytes().as_slice());
        assert_eq!(bytes_at(&encoded, 47..51)?, 11_u32.to_le_bytes().as_slice());

        let channel = encode_replay_index_channel(8, 42);
        assert_eq!(channel.len(), 10);
        assert_eq!(bytes_at(&channel, 0..2)?, 8_u16.to_le_bytes().as_slice());
        assert_eq!(bytes_at(&channel, 2..10)?, 42_u64.to_le_bytes().as_slice());

        let mut activity = BTreeMap::new();
        activity.insert(0, (3, 4));
        activity.insert(255, (5, 6));
        let (on, off) = activity_bins(&activity, 0, 1_999_999);
        assert_eq!(on.iter().sum::<u64>(), 8);
        assert_eq!(off.iter().sum::<u64>(), 10);
        let first_on = on
            .first()
            .copied()
            .ok_or_else(|| io::Error::other("first activity bin is unavailable"))?;
        let last_on = on
            .get(REPLAY_INDEX_ACTIVITY_BINS - 1)
            .copied()
            .ok_or_else(|| io::Error::other("last activity bin is unavailable"))?;
        assert!(first_on > 0);
        assert!(last_on > 0);
        let encoded = encode_replay_index_activity_bins(&activity, 0, 1_999_999);
        assert_eq!(encoded.len(), REPLAY_INDEX_ACTIVITY_BYTES);
        assert_eq!(u64_at(&encoded, 0)?, first_on);
        let last_start = REPLAY_INDEX_ACTIVITY_BINS * 8;
        let first_off = off
            .first()
            .copied()
            .ok_or_else(|| io::Error::other("first offset activity bin is unavailable"))?;
        assert_eq!(u64_at(&encoded, last_start)?, first_off);
        Ok(())
    }
}
