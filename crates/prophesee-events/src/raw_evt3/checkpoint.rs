use native_raw_evt3::{Evt3TimestampStateError, validate_evt3_timestamp_state};

pub const CHECKPOINT_MAGIC: [u8; 8] = *b"PCAPCKP1";
pub const CHECKPOINT_FORMAT_VERSION: u16 = 2;
pub const CHECKPOINT_HEADER_BYTES: usize = 96;
pub const CHECKPOINT_ENTRY_BYTES: usize = 68;
const CHECKPOINT_LOCKED_FLAG: u8 = 1;
const CHECKPOINT_RESYNCHRONISING_FLAG: u8 = 2;
const CHECKPOINT_TIME_BASIS_CARRIED_FLAG: u8 = 4;
const CHECKPOINT_FOLLOWS_DISCONTINUITY_FLAG: u8 = 8;

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, CheckpointError> {
    array_at(bytes, offset).map(u16::from_le_bytes)
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, CheckpointError> {
    array_at(bytes, offset).map(u32::from_le_bytes)
}

fn u64_at(bytes: &[u8], offset: usize) -> Result<u64, CheckpointError> {
    array_at(bytes, offset).map(u64::from_le_bytes)
}

fn array_at<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N], CheckpointError> {
    let end = offset.checked_add(N).ok_or(CheckpointError::Truncated)?;
    let slice = bytes.get(offset..end).ok_or(CheckpointError::Truncated)?;
    let array = slice.first_chunk::<N>().ok_or(CheckpointError::Truncated)?;
    Ok(*array)
}

#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("raw EVT3 checkpoint geometry cannot be zero")]
    ZeroGeometry,
    #[error("raw EVT3 checkpoint interval must be positive")]
    ZeroInterval,
    #[error("raw EVT3 checkpoint has unknown flags")]
    UnknownFlags,
    #[error("raw EVT3 checkpoint coordinates exceed the 11-bit EVT3 range")]
    CoordinatesOutOfRange,
    #[error("raw EVT3 checkpoints are not strictly ordered")]
    UnorderedSequence,
    #[error("raw EVT3 checkpoint offsets are not strictly increasing")]
    UnorderedOffset,
    #[error("raw EVT3 checkpoint record counts regress")]
    CountRegression,
    #[error("raw EVT3 checkpoint index is truncated")]
    Truncated,
    #[error("raw EVT3 checkpoint index magic is invalid")]
    InvalidMagic,
    #[error("unsupported raw EVT3 checkpoint index version {version}")]
    UnsupportedVersion { version: u16 },
    #[error("raw EVT3 checkpoint index header length is invalid")]
    InvalidHeaderLength,
    #[error("raw EVT3 checkpoint index entry length is invalid")]
    InvalidEntryLength,
    #[error("raw EVT3 checkpoint index reserved bytes are not zero")]
    ReservedHeaderBytes,
    #[error("raw EVT3 checkpoint index header CRC is invalid")]
    InvalidHeaderCrc,
    #[error("raw EVT3 checkpoint index length overflows")]
    LengthOverflow,
    #[error("raw EVT3 checkpoint index length does not match its entry count")]
    LengthMismatch,
    #[error("raw EVT3 checkpoint entry CRC is invalid")]
    InvalidCrc,
    #[error("raw EVT3 checkpoint entry reserved bytes are invalid")]
    ReservedEntryBytes,
    #[error("raw EVT3 checkpoint polarity is invalid")]
    InvalidPolarity,
    #[error("raw EVT3 checkpoint index has no container binding")]
    MissingBinding,
    #[error("raw EVT3 checkpoint container length cannot be zero")]
    ZeroContainerBytes,
    #[error("raw EVT3 checkpoint session identity cannot be zero")]
    ZeroSessionIdentity,
    #[error("raw EVT3 checkpoint count is invalid: {source}")]
    CountInvalid {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("raw EVT3 checkpoint timestamp state is invalid: {source}")]
    InvalidTimestampState {
        #[source]
        source: Evt3TimestampStateError,
    },
    #[error(
        "raw EVT3 checkpoint sensor time {sensor_time_us} disagrees with its decoder state time {state_time_us}"
    )]
    InconsistentSensorTime {
        sensor_time_us: u64,
        state_time_us: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointBinding {
    pub container_bytes: u64,
    pub container_sha256: [u8; 32],
    pub session_id: [u8; 16],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Evt3State {
    pub t_us: u64,
    pub overflows: u32,
    pub previous_msb_t: u16,
    pub previous_lsb_t: u16,
    pub x: u16,
    pub y: u16,
    pub on: bool,
}

impl Evt3State {
    fn validate(&self) -> Result<(), CheckpointError> {
        if self.x > 0x07ff || self.y > 0x07ff {
            return Err(CheckpointError::CoordinatesOutOfRange);
        }
        validate_evt3_timestamp_state(
            self.t_us,
            self.overflows,
            self.previous_msb_t,
            self.previous_lsb_t,
        )
        .map_err(|source| CheckpointError::InvalidTimestampState { source })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evt3Checkpoint {
    pub next_block_sequence: u64,
    pub next_block_offset: u64,
    pub sensor_time_us: u64,
    pub events_total: u64,
    pub triggers_total: u64,
    pub state: Evt3State,
    pub locked: bool,
    pub resynchronising: bool,
    pub time_basis_carried: bool,
    pub follows_discontinuity: bool,
}

impl Evt3Checkpoint {
    pub(crate) fn validate(&self) -> Result<(), CheckpointError> {
        self.state.validate()?;
        if self.sensor_time_us != self.state.t_us {
            return Err(CheckpointError::InconsistentSensorTime {
                sensor_time_us: self.sensor_time_us,
                state_time_us: self.state.t_us,
            });
        }
        Ok(())
    }

    fn flags(&self) -> u8 {
        let mut flags = 0_u8;
        if self.locked {
            flags |= CHECKPOINT_LOCKED_FLAG;
        }
        if self.resynchronising {
            flags |= CHECKPOINT_RESYNCHRONISING_FLAG;
        }
        if self.time_basis_carried {
            flags |= CHECKPOINT_TIME_BASIS_CARRIED_FLAG;
        }
        if self.follows_discontinuity {
            flags |= CHECKPOINT_FOLLOWS_DISCONTINUITY_FLAG;
        }
        flags
    }

    fn from_flags(flags: u8) -> Result<(bool, bool, bool, bool), CheckpointError> {
        if flags
            & !(CHECKPOINT_LOCKED_FLAG
                | CHECKPOINT_RESYNCHRONISING_FLAG
                | CHECKPOINT_TIME_BASIS_CARRIED_FLAG
                | CHECKPOINT_FOLLOWS_DISCONTINUITY_FLAG)
            != 0
        {
            return Err(CheckpointError::UnknownFlags);
        }
        Ok((
            flags & CHECKPOINT_LOCKED_FLAG != 0,
            flags & CHECKPOINT_RESYNCHRONISING_FLAG != 0,
            flags & CHECKPOINT_TIME_BASIS_CARRIED_FLAG != 0,
            flags & CHECKPOINT_FOLLOWS_DISCONTINUITY_FLAG != 0,
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointIndex {
    sensor_width: u16,
    sensor_height: u16,
    interval_blocks: u32,
    binding: Option<CheckpointBinding>,
    entries: Vec<Evt3Checkpoint>,
}

impl CheckpointIndex {
    pub fn new(
        sensor_width: u16,
        sensor_height: u16,
        interval_blocks: u32,
    ) -> Result<Self, CheckpointError> {
        if sensor_width == 0 || sensor_height == 0 {
            return Err(CheckpointError::ZeroGeometry);
        }
        if interval_blocks == 0 {
            return Err(CheckpointError::ZeroInterval);
        }
        Ok(Self {
            sensor_width,
            sensor_height,
            interval_blocks,
            binding: None,
            entries: Vec::new(),
        })
    }

    pub fn set_binding(&mut self, binding: CheckpointBinding) {
        self.binding = Some(binding);
    }

    pub fn binding(&self) -> Option<CheckpointBinding> {
        self.binding
    }

    pub fn sensor_width(&self) -> u16 {
        self.sensor_width
    }

    pub fn sensor_height(&self) -> u16 {
        self.sensor_height
    }

    pub fn interval_blocks(&self) -> u32 {
        self.interval_blocks
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[Evt3Checkpoint] {
        &self.entries
    }

    pub fn push(&mut self, checkpoint: Evt3Checkpoint) -> Result<(), CheckpointError> {
        checkpoint.validate()?;
        if let Some(previous) = self.entries.last() {
            if checkpoint.next_block_sequence <= previous.next_block_sequence {
                return Err(CheckpointError::UnorderedSequence);
            }
            if checkpoint.next_block_offset <= previous.next_block_offset {
                return Err(CheckpointError::UnorderedOffset);
            }
            if checkpoint.events_total < previous.events_total
                || checkpoint.triggers_total < previous.triggers_total
            {
                return Err(CheckpointError::CountRegression);
            }
        }
        self.entries.push(checkpoint);
        Ok(())
    }

    pub fn at_or_before(&self, block_sequence: u64) -> Option<&Evt3Checkpoint> {
        let index = self
            .entries
            .partition_point(|checkpoint| checkpoint.next_block_sequence <= block_sequence);
        index
            .checked_sub(1)
            .and_then(|index| self.entries.get(index))
    }

    pub fn encode(&self) -> Result<Vec<u8>, CheckpointError> {
        let binding = self.binding.ok_or(CheckpointError::MissingBinding)?;
        if binding.container_bytes == 0 {
            return Err(CheckpointError::ZeroContainerBytes);
        }
        if binding.session_id == [0; 16] {
            return Err(CheckpointError::ZeroSessionIdentity);
        }
        let count = u32::try_from(self.entries.len())
            .map_err(|source| CheckpointError::CountInvalid { source })?;
        let mut header = [0_u8; CHECKPOINT_HEADER_BYTES];
        header[..8].copy_from_slice(&CHECKPOINT_MAGIC);
        header[8..10].copy_from_slice(&CHECKPOINT_FORMAT_VERSION.to_le_bytes());
        header[10..12].copy_from_slice(&(CHECKPOINT_HEADER_BYTES as u16).to_le_bytes());
        header[12..14].copy_from_slice(&self.sensor_width.to_le_bytes());
        header[14..16].copy_from_slice(&self.sensor_height.to_le_bytes());
        header[16..20].copy_from_slice(&count.to_le_bytes());
        header[20..22].copy_from_slice(&(CHECKPOINT_ENTRY_BYTES as u16).to_le_bytes());
        header[24..28].copy_from_slice(&self.interval_blocks.to_le_bytes());
        header[32..40].copy_from_slice(&binding.container_bytes.to_le_bytes());
        header[40..72].copy_from_slice(&binding.container_sha256);
        header[72..88].copy_from_slice(&binding.session_id);
        let mut header_hasher = crc32fast::Hasher::new();
        header_hasher.update(&header[..28]);
        header_hasher.update(&header[32..CHECKPOINT_HEADER_BYTES]);
        header[28..32].copy_from_slice(&header_hasher.finalize().to_le_bytes());
        let mut bytes = header.to_vec();
        for checkpoint in &self.entries {
            let mut entry = [0_u8; CHECKPOINT_ENTRY_BYTES];
            entry[0..8].copy_from_slice(&checkpoint.next_block_sequence.to_le_bytes());
            entry[8..16].copy_from_slice(&checkpoint.next_block_offset.to_le_bytes());
            entry[16..24].copy_from_slice(&checkpoint.sensor_time_us.to_le_bytes());
            entry[24..32].copy_from_slice(&checkpoint.events_total.to_le_bytes());
            entry[32..40].copy_from_slice(&checkpoint.triggers_total.to_le_bytes());
            entry[40..48].copy_from_slice(&checkpoint.state.t_us.to_le_bytes());
            entry[48..52].copy_from_slice(&checkpoint.state.overflows.to_le_bytes());
            entry[52..54].copy_from_slice(&checkpoint.state.previous_msb_t.to_le_bytes());
            entry[54..56].copy_from_slice(&checkpoint.state.previous_lsb_t.to_le_bytes());
            entry[56..58].copy_from_slice(&checkpoint.state.x.to_le_bytes());
            entry[58..60].copy_from_slice(&checkpoint.state.y.to_le_bytes());
            entry[60] = u8::from(checkpoint.state.on);
            entry[61] = checkpoint.flags();
            let crc = crc32fast::hash(&entry[..64]);
            entry[64..68].copy_from_slice(&crc.to_le_bytes());
            bytes.extend_from_slice(&entry);
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, CheckpointError> {
        if bytes.len() < CHECKPOINT_HEADER_BYTES {
            return Err(CheckpointError::Truncated);
        }
        if bytes.get(..CHECKPOINT_MAGIC.len()) != Some(&CHECKPOINT_MAGIC[..]) {
            return Err(CheckpointError::InvalidMagic);
        }
        let version = u16_at(bytes, 8)?;
        if version != CHECKPOINT_FORMAT_VERSION {
            return Err(CheckpointError::UnsupportedVersion { version });
        }
        let header_bytes = u16_at(bytes, 10)? as usize;
        if header_bytes != CHECKPOINT_HEADER_BYTES {
            return Err(CheckpointError::InvalidHeaderLength);
        }
        let sensor_width = u16_at(bytes, 12)?;
        let sensor_height = u16_at(bytes, 14)?;
        let count = u32_at(bytes, 16)? as usize;
        let entry_bytes = u16_at(bytes, 20)? as usize;
        if entry_bytes != CHECKPOINT_ENTRY_BYTES {
            return Err(CheckpointError::InvalidEntryLength);
        }
        if array_at::<2>(bytes, 22)? != [0, 0] || array_at::<8>(bytes, 88)? != [0; 8] {
            return Err(CheckpointError::ReservedHeaderBytes);
        }
        let stored_header_crc = u32_at(bytes, 28)?;
        let mut header_hasher = crc32fast::Hasher::new();
        header_hasher.update(bytes.get(..28).ok_or(CheckpointError::Truncated)?);
        header_hasher.update(
            bytes
                .get(32..CHECKPOINT_HEADER_BYTES)
                .ok_or(CheckpointError::Truncated)?,
        );
        if header_hasher.finalize() != stored_header_crc {
            return Err(CheckpointError::InvalidHeaderCrc);
        }
        let interval_blocks = u32_at(bytes, 24)?;
        let binding = CheckpointBinding {
            container_bytes: u64_at(bytes, 32)?,
            container_sha256: array_at(bytes, 40)?,
            session_id: array_at(bytes, 72)?,
        };
        if binding.container_bytes == 0 {
            return Err(CheckpointError::ZeroContainerBytes);
        }
        if binding.session_id == [0; 16] {
            return Err(CheckpointError::ZeroSessionIdentity);
        }
        let expected = count
            .checked_mul(CHECKPOINT_ENTRY_BYTES)
            .and_then(|value| value.checked_add(CHECKPOINT_HEADER_BYTES))
            .ok_or(CheckpointError::LengthOverflow)?;
        if bytes.len() != expected {
            return Err(CheckpointError::LengthMismatch);
        }
        let mut index = Self::new(sensor_width, sensor_height, interval_blocks)?;
        index.set_binding(binding);
        let entries = bytes
            .get(CHECKPOINT_HEADER_BYTES..)
            .ok_or(CheckpointError::Truncated)?;
        for entry in entries.as_chunks::<CHECKPOINT_ENTRY_BYTES>().0 {
            let crc = u32_at(entry, 64)?;
            if crc != crc32fast::hash(&entry[..64]) {
                return Err(CheckpointError::InvalidCrc);
            }
            if entry[61] & !0x0f != 0 || entry[62] != 0 || entry[63] != 0 {
                return Err(CheckpointError::ReservedEntryBytes);
            }
            if entry[60] > 1 {
                return Err(CheckpointError::InvalidPolarity);
            }
            let (locked, resynchronising, time_basis_carried, follows_discontinuity) =
                Evt3Checkpoint::from_flags(entry[61])?;
            let checkpoint = Evt3Checkpoint {
                next_block_sequence: u64_at(entry, 0)?,
                next_block_offset: u64_at(entry, 8)?,
                sensor_time_us: u64_at(entry, 16)?,
                events_total: u64_at(entry, 24)?,
                triggers_total: u64_at(entry, 32)?,
                state: Evt3State {
                    t_us: u64_at(entry, 40)?,
                    overflows: u32_at(entry, 48)?,
                    previous_msb_t: u16_at(entry, 52)?,
                    previous_lsb_t: u16_at(entry, 54)?,
                    x: u16_at(entry, 56)?,
                    y: u16_at(entry, 58)?,
                    on: entry[60] != 0,
                },
                locked,
                resynchronising,
                time_basis_carried,
                follows_discontinuity,
            };
            index.push(checkpoint)?;
        }
        Ok(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkpoint(sequence: u64) -> Evt3Checkpoint {
        let sensor_time_us = ((2_u64 << 24) | (0x123_u64 << 12) | 0x456) + sequence * 100;
        Evt3Checkpoint {
            next_block_sequence: sequence,
            next_block_offset: sequence * 1024,
            sensor_time_us,
            events_total: sequence * 10,
            triggers_total: sequence,
            state: Evt3State {
                t_us: sensor_time_us,
                overflows: 2,
                previous_msb_t: 0x123,
                previous_lsb_t: 0x456,
                x: 31,
                y: 17,
                on: sequence % 2 == 0,
            },
            locked: true,
            resynchronising: sequence % 3 == 0,
            time_basis_carried: sequence % 5 == 0,
            follows_discontinuity: sequence % 7 == 0,
        }
    }

    fn binding() -> CheckpointBinding {
        CheckpointBinding {
            container_bytes: 4_096,
            container_sha256: [0x5a; 32],
            session_id: [0x4b; 16],
        }
    }

    fn bound_index() -> CheckpointIndex {
        let mut index = CheckpointIndex::new(1280, 720, 256).unwrap();
        index.set_binding(binding());
        for sequence in 1..=8 {
            index.push(checkpoint(sequence)).unwrap();
        }
        index
    }

    #[test]
    fn checkpoint_index_round_trips_exactly() {
        let index = bound_index();
        let encoded = index.encode().unwrap();
        let decoded = CheckpointIndex::decode(&encoded).unwrap();
        assert_eq!(decoded, index);
        assert_eq!(decoded.binding(), Some(binding()));
        assert_eq!(decoded.at_or_before(1).unwrap().next_block_sequence, 1);
        assert_eq!(decoded.at_or_before(4).unwrap().next_block_sequence, 4);
        assert_eq!(decoded.at_or_before(5).unwrap().next_block_sequence, 5);
        assert_eq!(decoded.at_or_before(9).unwrap().next_block_sequence, 8);
        assert!(decoded.at_or_before(0).is_none());
    }

    #[test]
    fn checkpoint_index_refuses_unbound_or_unidentified_bindings() {
        let mut index = CheckpointIndex::new(1280, 720, 256).unwrap();
        index.push(checkpoint(1)).unwrap();
        assert!(matches!(
            index.encode().unwrap_err(),
            CheckpointError::MissingBinding
        ));
        let mut zero_bytes = binding();
        zero_bytes.container_bytes = 0;
        index.set_binding(zero_bytes);
        assert!(matches!(
            index.encode().unwrap_err(),
            CheckpointError::ZeroContainerBytes
        ));
        let mut zero_session = binding();
        zero_session.session_id = [0; 16];
        index.set_binding(zero_session);
        assert!(matches!(
            index.encode().unwrap_err(),
            CheckpointError::ZeroSessionIdentity
        ));
    }

    #[test]
    fn checkpoint_index_rejects_corruption_and_ordering_errors() {
        let index = bound_index();
        let mut encoded = index.encode().unwrap();
        let last = encoded.len() - 1;
        encoded[last] ^= 0xff;
        assert!(matches!(
            CheckpointIndex::decode(&encoded).unwrap_err(),
            CheckpointError::InvalidCrc
        ));

        let mut encoded = index.encode().unwrap();
        encoded[45] ^= 0xff;
        assert!(matches!(
            CheckpointIndex::decode(&encoded).unwrap_err(),
            CheckpointError::InvalidHeaderCrc
        ));

        let mut encoded = index.encode().unwrap();
        encoded[8] = 1;
        assert!(matches!(
            CheckpointIndex::decode(&encoded).unwrap_err(),
            CheckpointError::UnsupportedVersion { version: 1 }
        ));

        let mut encoded = index.encode().unwrap();
        encoded[28] = 1;
        assert!(matches!(
            CheckpointIndex::decode(&encoded).unwrap_err(),
            CheckpointError::InvalidHeaderCrc
        ));

        let mut encoded = index.encode().unwrap();
        encoded[88] = 1;
        assert!(matches!(
            CheckpointIndex::decode(&encoded).unwrap_err(),
            CheckpointError::ReservedHeaderBytes
        ));

        let mut index = CheckpointIndex::new(1280, 720, 256).unwrap();
        assert!(index.push(checkpoint(2)).is_ok());
        assert!(index.push(checkpoint(1)).is_err());
        assert!(CheckpointIndex::new(1280, 720, 0).is_err());
    }

    #[test]
    fn checkpoint_index_rejects_impossible_timestamp_state_and_time_mismatch() {
        let mut index = CheckpointIndex::new(1280, 720, 256).unwrap();
        let mut below_minimum = checkpoint(1);
        below_minimum.sensor_time_us = 0;
        below_minimum.state.t_us = 0;
        assert!(matches!(
            index.push(below_minimum).unwrap_err(),
            CheckpointError::InvalidTimestampState { .. }
        ));
        let mut mismatched = checkpoint(1);
        mismatched.sensor_time_us += 1;
        assert!(matches!(
            index.push(mismatched).unwrap_err(),
            CheckpointError::InconsistentSensorTime { .. }
        ));
        let mut msb_out_of_range = checkpoint(1);
        msb_out_of_range.state.previous_msb_t = 1 << 12;
        assert!(matches!(
            index.push(msb_out_of_range).unwrap_err(),
            CheckpointError::InvalidTimestampState { .. }
        ));
        let mut lsb_out_of_range = checkpoint(1);
        lsb_out_of_range.state.previous_lsb_t = 1 << 12;
        assert!(matches!(
            index.push(lsb_out_of_range).unwrap_err(),
            CheckpointError::InvalidTimestampState { .. }
        ));
        let mut time_out_of_range = checkpoint(1);
        time_out_of_range.sensor_time_us = 1_u64 << 56;
        time_out_of_range.state.t_us = 1_u64 << 56;
        assert!(matches!(
            index.push(time_out_of_range).unwrap_err(),
            CheckpointError::InvalidTimestampState { .. }
        ));
        let mut overflow_mismatch = checkpoint(1);
        overflow_mismatch.sensor_time_us = 1_u64 << 32;
        overflow_mismatch.state.t_us = 1_u64 << 32;
        assert!(matches!(
            index.push(overflow_mismatch).unwrap_err(),
            CheckpointError::InvalidTimestampState {
                source: native_raw_evt3::Evt3TimestampStateError::SensorTimeOverflowMismatch { .. }
            }
        ));
        let mut coords_out_of_range = checkpoint(1);
        coords_out_of_range.state.x = 1 << 11;
        assert!(matches!(
            index.push(coords_out_of_range).unwrap_err(),
            CheckpointError::CoordinatesOutOfRange
        ));

        let valid = bound_index();
        let mut encoded = valid.encode().unwrap();
        let entry =
            &mut encoded[CHECKPOINT_HEADER_BYTES..CHECKPOINT_HEADER_BYTES + CHECKPOINT_ENTRY_BYTES];
        entry[16..24].copy_from_slice(&0_u64.to_le_bytes());
        entry[40..48].copy_from_slice(&0_u64.to_le_bytes());
        let crc = crc32fast::hash(&entry[..64]);
        entry[64..68].copy_from_slice(&crc.to_le_bytes());
        assert!(matches!(
            CheckpointIndex::decode(&encoded).unwrap_err(),
            CheckpointError::InvalidTimestampState { .. }
        ));
    }
}
