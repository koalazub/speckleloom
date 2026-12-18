use native_raw_evt3::{MAX_EVT3_SENSOR_TIME_US, SensorClockStartMicros};
use native_stream_types::{NativeEvent, NativeTrigger};
use neuromorphic_drivers::{
    adapters::evt3,
    types::{Polarity, TriggerPolarity},
};

use super::checkpoint::{CheckpointError, CheckpointIndex, Evt3Checkpoint, Evt3State};
use super::source::RawBlock;

pub const EVT3_WORD_BYTES: usize = 2;
pub const DEFAULT_CHECKPOINT_INTERVAL_BLOCKS: u32 = 256;
const MAX_DECODED_BLOCK_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SensorClockSeed {
    Manifest(SensorClockStartMicros),
    ManifestZero,
    FirstBlock(SensorClockStartMicros),
    None,
}

impl SensorClockSeed {
    pub fn value(self) -> Option<SensorClockStartMicros> {
        match self {
            Self::Manifest(start) | Self::FirstBlock(start) => Some(start),
            Self::ManifestZero | Self::None => None,
        }
    }

    pub fn value_us(self) -> Option<u64> {
        match self {
            Self::Manifest(start) | Self::FirstBlock(start) => Some(start.get()),
            Self::ManifestZero => Some(0),
            Self::None => None,
        }
    }

    pub fn source(self) -> &'static str {
        match self {
            Self::Manifest(_) | Self::ManifestZero => "manifest",
            Self::FirstBlock(_) => "first_block",
            Self::None => "none",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Evt3DecodeError {
    #[error(transparent)]
    Checkpoint(#[from] CheckpointError),
    #[error("raw EVT3 block {sequence} has no payload")]
    EmptyPayload { sequence: u64 },
    #[error("raw EVT3 block {sequence} is {bytes} bytes; limit is {limit}")]
    BlockTooLarge {
        sequence: u64,
        bytes: usize,
        limit: usize,
    },
    #[error("raw EVT3 block {sequence} is not aligned to 16-bit words")]
    UnalignedBlock { sequence: u64 },
    #[error("raw EVT3 decoder geometry cannot be zero")]
    ZeroGeometry,
    #[error("raw EVT3 event count overflows")]
    EventCountOverflow,
    #[error("raw EVT3 trigger count overflows")]
    TriggerCountOverflow,
    #[error("raw EVT3 suppressed event count is invalid: {source}")]
    SuppressedEventCountInvalid {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("raw EVT3 suppressed trigger count is invalid: {source}")]
    SuppressedTriggerCountInvalid {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("raw EVT3 converted event count overflows")]
    ConvertedEventCountOverflow,
    #[error("raw EVT3 converted trigger count overflows")]
    ConvertedTriggerCountOverflow,
    #[error(
        "raw EVT3 block {sequence} pre-count mismatch: expected {expected_events} events and {expected_triggers} triggers, decoded {decoded_events} events and {decoded_triggers} triggers"
    )]
    PreCountMismatch {
        sequence: u64,
        expected_events: usize,
        expected_triggers: usize,
        decoded_events: usize,
        decoded_triggers: usize,
    },
    #[error("raw EVT3 event total exceeds uint64")]
    EventTotalOverflow,
    #[error("raw EVT3 time basis cannot be reseeded after decoding has started")]
    TimeBasisAlreadyEstablished,
    #[error("raw EVT3 trigger total exceeds uint64")]
    TriggerTotalOverflow,
    #[error("raw EVT3 suppressed event total exceeds uint64")]
    SuppressedEventTotalOverflow,
    #[error("raw EVT3 suppressed trigger total exceeds uint64")]
    SuppressedTriggerTotalOverflow,
    #[error("raw EVT3 block total exceeds uint64")]
    BlockTotalOverflow,
    #[error("raw EVT3 initial state is invalid: {source}")]
    InvalidInitialState {
        #[source]
        source: native_raw_evt3::RawEvt3Error,
    },
    #[error("raw EVT3 sensor clock seed {sensor_time_us} is outside the supported timestamp range")]
    SensorClockOutOfRange { sensor_time_us: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeDiscontinuity {
    pub expected_sequence: u64,
    pub found_sequence: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockDecodeSummary {
    pub sequence: u64,
    pub events: usize,
    pub triggers: usize,
    pub suppressed_events: u64,
    pub suppressed_triggers: u64,
    pub resynchronised: bool,
    pub lock_reached: bool,
    pub sensor_clock_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecoderMode {
    Synchronised,
    Resynchronising,
}

pub struct Evt3Decoder {
    adapter: evt3::Adapter,
    width: u16,
    height: u16,
    mode: DecoderMode,
    checkpoint_interval_blocks: u32,
    blocks_since_checkpoint: u32,
    block_count: u64,
    events_total: u64,
    triggers_total: u64,
    suppressed_events: u64,
    suppressed_triggers: u64,
    resynchronisations: u64,
    discontinuities: Vec<DecodeDiscontinuity>,
    first_event_us: Option<u64>,
    last_event_us: Option<u64>,
    first_trigger_us: Option<u64>,
    last_trigger_us: Option<u64>,
    time_basis_carried: bool,
    pending_discontinuity: bool,
    last_block: Option<(u64, u64)>,
    checkpoints: CheckpointIndex,
}

impl Evt3Decoder {
    pub fn new(
        width: u16,
        height: u16,
        checkpoint_interval_blocks: u32,
    ) -> Result<Self, Evt3DecodeError> {
        let checkpoints = CheckpointIndex::new(width, height, checkpoint_interval_blocks)?;
        Ok(Self {
            adapter: evt3::Adapter::from_dimensions(width, height),
            width,
            height,
            mode: DecoderMode::Synchronised,
            checkpoint_interval_blocks,
            blocks_since_checkpoint: 0,
            block_count: 0,
            events_total: 0,
            triggers_total: 0,
            suppressed_events: 0,
            suppressed_triggers: 0,
            resynchronisations: 0,
            discontinuities: Vec::new(),
            first_event_us: None,
            last_event_us: None,
            first_trigger_us: None,
            last_trigger_us: None,
            time_basis_carried: false,
            pending_discontinuity: false,
            last_block: None,
            checkpoints,
        })
    }

    pub fn from_checkpoint(
        width: u16,
        height: u16,
        checkpoint: &Evt3Checkpoint,
        checkpoint_interval_blocks: u32,
    ) -> Result<Self, Evt3DecodeError> {
        checkpoint.validate()?;
        let mut decoder = Self::new(width, height, checkpoint_interval_blocks)?;
        decoder.mode = if checkpoint.locked && !checkpoint.resynchronising {
            DecoderMode::Synchronised
        } else {
            DecoderMode::Resynchronising
        };
        if checkpoint.locked {
            decoder.adapter = evt3::Adapter::from_dimensions_and_state(
                width,
                height,
                evt3::State {
                    t: checkpoint.state.t_us,
                    overflows: checkpoint.state.overflows,
                    previous_msb_t: checkpoint.state.previous_msb_t,
                    previous_lsb_t: checkpoint.state.previous_lsb_t,
                    x: checkpoint.state.x,
                    y: checkpoint.state.y,
                    polarity: if checkpoint.state.on {
                        Polarity::On
                    } else {
                        Polarity::Off
                    },
                },
            );
        }
        decoder.events_total = checkpoint.events_total;
        decoder.triggers_total = checkpoint.triggers_total;
        decoder.time_basis_carried = checkpoint.time_basis_carried;
        decoder.blocks_since_checkpoint = checkpoint_interval_blocks.saturating_sub(1);
        decoder.checkpoints.push(*checkpoint)?;
        Ok(decoder)
    }

    pub fn with_initial_state(
        width: u16,
        height: u16,
        checkpoint_interval_blocks: u32,
        state: native_raw_evt3::Evt3InitialState,
    ) -> Result<Self, Evt3DecodeError> {
        state
            .validate()
            .map_err(|source| Evt3DecodeError::InvalidInitialState { source })?;
        let mut decoder = Self::new(width, height, checkpoint_interval_blocks)?;
        decoder.adapter = evt3::Adapter::from_dimensions_and_state(
            width,
            height,
            evt3::State {
                t: state.sensor_time_us,
                overflows: state.overflows,
                previous_msb_t: state.previous_msb_t,
                previous_lsb_t: state.previous_lsb_t,
                x: state.x,
                y: state.y,
                polarity: if state.polarity_on {
                    Polarity::On
                } else {
                    Polarity::Off
                },
            },
        );
        decoder.time_basis_carried = true;
        Ok(decoder)
    }

    pub fn width(&self) -> u16 {
        self.width
    }

    pub fn height(&self) -> u16 {
        self.height
    }

    pub fn checkpoint_interval_blocks(&self) -> u32 {
        self.checkpoint_interval_blocks
    }

    pub fn block_count(&self) -> u64 {
        self.block_count
    }

    pub fn events_total(&self) -> u64 {
        self.events_total
    }

    pub fn triggers_total(&self) -> u64 {
        self.triggers_total
    }

    pub fn suppressed_events(&self) -> u64 {
        self.suppressed_events
    }

    pub fn suppressed_triggers(&self) -> u64 {
        self.suppressed_triggers
    }

    pub fn resynchronisations(&self) -> u64 {
        self.resynchronisations
    }

    pub fn discontinuities(&self) -> &[DecodeDiscontinuity] {
        &self.discontinuities
    }

    pub fn time_basis_carried(&self) -> bool {
        self.time_basis_carried
    }

    pub fn first_event_us(&self) -> Option<u64> {
        self.first_event_us
    }

    pub fn last_event_us(&self) -> Option<u64> {
        self.last_event_us
    }

    pub fn first_trigger_us(&self) -> Option<u64> {
        self.first_trigger_us
    }

    pub fn last_trigger_us(&self) -> Option<u64> {
        self.last_trigger_us
    }

    pub fn sensor_clock_us(&self) -> u64 {
        self.adapter.current_t()
    }

    pub fn with_sensor_clock(
        width: u16,
        height: u16,
        checkpoint_interval_blocks: u32,
        seed: Option<SensorClockStartMicros>,
    ) -> Result<Self, Evt3DecodeError> {
        let mut decoder = Self::new(width, height, checkpoint_interval_blocks)?;
        if let Some(seed) = seed {
            decoder.set_time_basis(seed.get())?;
        }
        Ok(decoder)
    }

    pub fn seed_from_first_block(
        &mut self,
        payload: &[u8],
    ) -> Result<Option<SensorClockStartMicros>, Evt3DecodeError> {
        if self.block_count > 0 {
            return Err(Evt3DecodeError::TimeBasisAlreadyEstablished);
        }
        let Some(start) = first_evt3_timestamp_basis(payload).and_then(SensorClockStartMicros::new)
        else {
            return Ok(None);
        };
        self.set_time_basis(start.get())?;
        Ok(Some(start))
    }

    fn set_time_basis(&mut self, sensor_time_us: u64) -> Result<(), Evt3DecodeError> {
        if sensor_time_us == 0 || sensor_time_us > MAX_EVT3_SENSOR_TIME_US {
            return Err(Evt3DecodeError::SensorClockOutOfRange { sensor_time_us });
        }
        let Ok(overflows) = u32::try_from(sensor_time_us >> 24) else {
            return Err(Evt3DecodeError::SensorClockOutOfRange { sensor_time_us });
        };
        self.adapter = evt3::Adapter::from_dimensions_and_state(
            self.width,
            self.height,
            evt3::State {
                t: sensor_time_us,
                overflows,
                previous_msb_t: ((sensor_time_us >> 12) & 0x0FFF) as u16,
                previous_lsb_t: (sensor_time_us & 0x0FFF) as u16,
                x: 0,
                y: 0,
                polarity: Polarity::Off,
            },
        );
        self.time_basis_carried = true;
        Ok(())
    }

    pub fn checkpoint_index(&self) -> &CheckpointIndex {
        &self.checkpoints
    }

    pub fn checkpoints_mut(&mut self) -> &mut CheckpointIndex {
        &mut self.checkpoints
    }

    pub fn observe_discontinuity(&mut self, expected_sequence: u64, found_sequence: u64) {
        self.resynchronisations = self.resynchronisations.saturating_add(1);
        self.discontinuities.push(DecodeDiscontinuity {
            expected_sequence,
            found_sequence,
        });
        self.mode = DecoderMode::Resynchronising;
        self.time_basis_carried = true;
        self.pending_discontinuity = true;
    }

    pub fn decode_block(
        &mut self,
        block: &RawBlock,
        events: &mut Vec<NativeEvent>,
        triggers: &mut Vec<NativeTrigger>,
    ) -> Result<BlockDecodeSummary, Evt3DecodeError> {
        events.clear();
        triggers.clear();
        validate_block(block, self.width, self.height)?;
        let lengths = self.adapter.events_lengths(&block.payload);
        let expected_events = lengths
            .on
            .checked_add(lengths.off)
            .ok_or(Evt3DecodeError::EventCountOverflow)?;
        let expected_triggers = lengths
            .trigger_rising
            .checked_add(lengths.trigger_falling)
            .ok_or(Evt3DecodeError::TriggerCountOverflow)?;
        let prefix = if self.mode == DecoderMode::Resynchronising {
            resynchronisation_prefix(&block.payload, self.width, self.height)
        } else {
            ResynchronisationPrefix::default()
        };
        let mut skipped_events = 0_usize;
        let mut skipped_triggers = 0_usize;
        let mut block_suppressed_events = 0_u64;
        let mut block_suppressed_triggers = 0_u64;
        self.adapter.convert(
            &block.payload,
            |event| {
                if skipped_events < prefix.events {
                    skipped_events += 1;
                    block_suppressed_events += 1;
                    return;
                }
                let timestamp = event.t;
                events.push(NativeEvent {
                    t_us: event.t,
                    x: event.x,
                    y: event.y,
                    on: event.polarity == Polarity::On,
                });
                if self.first_event_us.is_none() {
                    self.first_event_us = Some(timestamp);
                }
                self.last_event_us = Some(timestamp);
            },
            |trigger| {
                if skipped_triggers < prefix.triggers {
                    skipped_triggers += 1;
                    block_suppressed_triggers += 1;
                    return;
                }
                let timestamp = trigger.t;
                triggers.push(NativeTrigger {
                    t_us: trigger.t,
                    id: trigger.id,
                    rising: trigger.polarity == TriggerPolarity::Rising,
                });
                if self.first_trigger_us.is_none() {
                    self.first_trigger_us = Some(timestamp);
                }
                self.last_trigger_us = Some(timestamp);
            },
        );
        let converted_events = events
            .len()
            .checked_add(
                usize::try_from(block_suppressed_events)
                    .map_err(|source| Evt3DecodeError::SuppressedEventCountInvalid { source })?,
            )
            .ok_or(Evt3DecodeError::ConvertedEventCountOverflow)?;
        let converted_triggers = triggers
            .len()
            .checked_add(
                usize::try_from(block_suppressed_triggers)
                    .map_err(|source| Evt3DecodeError::SuppressedTriggerCountInvalid { source })?,
            )
            .ok_or(Evt3DecodeError::ConvertedTriggerCountOverflow)?;
        if converted_events != expected_events || converted_triggers != expected_triggers {
            return Err(Evt3DecodeError::PreCountMismatch {
                sequence: block.sequence,
                expected_events,
                expected_triggers,
                decoded_events: converted_events,
                decoded_triggers: converted_triggers,
            });
        }
        let resynchronised = self.mode == DecoderMode::Resynchronising;
        let lock_reached = resynchronised && prefix.locked;
        self.events_total = self
            .events_total
            .checked_add(events.len() as u64)
            .ok_or(Evt3DecodeError::EventTotalOverflow)?;
        self.triggers_total = self
            .triggers_total
            .checked_add(triggers.len() as u64)
            .ok_or(Evt3DecodeError::TriggerTotalOverflow)?;
        self.suppressed_events = self
            .suppressed_events
            .checked_add(block_suppressed_events)
            .ok_or(Evt3DecodeError::SuppressedEventTotalOverflow)?;
        self.suppressed_triggers = self
            .suppressed_triggers
            .checked_add(block_suppressed_triggers)
            .ok_or(Evt3DecodeError::SuppressedTriggerTotalOverflow)?;
        if lock_reached {
            self.mode = DecoderMode::Synchronised;
        }
        self.block_count = self
            .block_count
            .checked_add(1)
            .ok_or(Evt3DecodeError::BlockTotalOverflow)?;
        self.last_block = Some((block.sequence, block.next_offset));
        self.blocks_since_checkpoint = self.blocks_since_checkpoint.saturating_add(1);
        let follows_discontinuity = std::mem::take(&mut self.pending_discontinuity);
        if self.blocks_since_checkpoint >= self.checkpoint_interval_blocks
            || self.block_count == 1
            || follows_discontinuity
        {
            self.capture_checkpoint(follows_discontinuity)?;
        }
        Ok(BlockDecodeSummary {
            sequence: block.sequence,
            events: events.len(),
            triggers: triggers.len(),
            suppressed_events: block_suppressed_events,
            suppressed_triggers: block_suppressed_triggers,
            resynchronised,
            lock_reached,
            sensor_clock_us: self.adapter.current_t(),
        })
    }

    pub fn capture_final_checkpoint(&mut self) -> Result<(), Evt3DecodeError> {
        let Some((sequence, _)) = self.last_block else {
            return Ok(());
        };
        let next_sequence = sequence.saturating_add(1);
        if self
            .checkpoints
            .entries()
            .last()
            .is_some_and(|checkpoint| checkpoint.next_block_sequence == next_sequence)
        {
            return Ok(());
        }
        self.capture_checkpoint(false)
    }

    fn capture_checkpoint(&mut self, follows_discontinuity: bool) -> Result<(), Evt3DecodeError> {
        let Some((sequence, next_offset)) = self.last_block else {
            return Ok(());
        };
        let state = self.adapter.state();
        let checkpoint = Evt3Checkpoint {
            next_block_sequence: sequence.saturating_add(1),
            next_block_offset: next_offset,
            sensor_time_us: state.t,
            events_total: self.events_total,
            triggers_total: self.triggers_total,
            state: Evt3State {
                t_us: state.t,
                overflows: state.overflows,
                previous_msb_t: state.previous_msb_t,
                previous_lsb_t: state.previous_lsb_t,
                x: state.x,
                y: state.y,
                on: state.polarity == Polarity::On,
            },
            locked: self.mode == DecoderMode::Synchronised,
            resynchronising: self.mode == DecoderMode::Resynchronising,
            time_basis_carried: self.time_basis_carried,
            follows_discontinuity,
        };
        self.checkpoints.push(checkpoint)?;
        self.blocks_since_checkpoint = 0;
        Ok(())
    }
}

fn validate_block(block: &RawBlock, width: u16, height: u16) -> Result<(), Evt3DecodeError> {
    if block.payload.is_empty() {
        return Err(Evt3DecodeError::EmptyPayload {
            sequence: block.sequence,
        });
    }
    if block.payload.len() > MAX_DECODED_BLOCK_BYTES {
        return Err(Evt3DecodeError::BlockTooLarge {
            sequence: block.sequence,
            bytes: block.payload.len(),
            limit: MAX_DECODED_BLOCK_BYTES,
        });
    }
    if !block.payload.len().is_multiple_of(EVT3_WORD_BYTES) {
        return Err(Evt3DecodeError::UnalignedBlock {
            sequence: block.sequence,
        });
    }
    if width == 0 || height == 0 {
        return Err(Evt3DecodeError::ZeroGeometry);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default)]
struct ResynchronisationPrefix {
    events: usize,
    triggers: usize,
    locked: bool,
}

fn resynchronisation_prefix(bytes: &[u8], width: u16, height: u16) -> ResynchronisationPrefix {
    let mut prefix = ResynchronisationPrefix::default();
    let mut x = 0_u16;
    let mut y = 0_u16;
    let mut y_seen = false;
    let mut x_seen = false;
    let mut time_seen = false;
    for chunk in bytes.as_chunks::<EVT3_WORD_BYTES>().0 {
        if prefix.locked {
            break;
        }
        let word = u16::from_le_bytes([chunk[0], chunk[1]]);
        match word >> 12 {
            0b0000 => {
                y = word & 0b111_1111_1111;
                y_seen = true;
            }
            0b0010 => {
                x = word & 0b111_1111_1111;
                x_seen = true;
                if y_seen && time_seen {
                    prefix.locked = true;
                } else if x < width && y < height {
                    prefix.events += 1;
                }
            }
            0b0011 => {
                x = word & 0b111_1111_1111;
                x_seen = true;
            }
            0b0100 => {
                if x < width && y < height {
                    let mask = (1_u16 << std::cmp::min(12, width - x)) - 1;
                    prefix.events += (word & mask).count_ones() as usize;
                    x = x.overflowing_add(12).0;
                }
            }
            0b0101 => {
                if x < width && y < height {
                    let mask = (1_u16 << std::cmp::min(8, width - x)) - 1;
                    prefix.events += (word & mask).count_ones() as usize;
                    x = x.overflowing_add(8).0;
                }
            }
            0b0110 | 0b1000 => {
                time_seen = true;
            }
            0b1010 => {
                prefix.triggers += 1;
            }
            _ => {}
        }
        if x_seen && y_seen && time_seen {
            prefix.locked = true;
        }
    }
    prefix
}

fn first_evt3_timestamp_basis(payload: &[u8]) -> Option<u64> {
    payload
        .as_chunks::<EVT3_WORD_BYTES>()
        .0
        .iter()
        .map(|word| u16::from_le_bytes([word[0], word[1]]))
        .find(|word| word >> 12 == 0b1000)
        .map(|word| u64::from(word & 0x0FFF) << 12)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn block(sequence: u64, payload: Vec<u8>) -> RawBlock {
        RawBlock {
            sequence,
            receipt_unix_ns: sequence * 1_000,
            receipt_monotonic_ns: sequence * 1_000,
            payload,
            next_offset: (sequence + 1) * 64,
        }
    }

    fn decode(
        decoder: &mut Evt3Decoder,
        block: RawBlock,
    ) -> (Vec<NativeEvent>, Vec<NativeTrigger>, BlockDecodeSummary) {
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        let summary = decoder
            .decode_block(&block, &mut events, &mut triggers)
            .unwrap();
        (events, triggers, summary)
    }

    #[test]
    fn decode_rejects_unaligned_and_empty_blocks_with_typed_errors() {
        let mut decoder = Evt3Decoder::new(1280, 720, 256).unwrap();
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        let error = decoder
            .decode_block(&block(7, vec![0x00]), &mut events, &mut triggers)
            .unwrap_err();
        assert!(matches!(
            error,
            Evt3DecodeError::UnalignedBlock { sequence: 7 }
        ));
        let error = decoder
            .decode_block(&block(8, Vec::new()), &mut events, &mut triggers)
            .unwrap_err();
        assert!(matches!(
            error,
            Evt3DecodeError::EmptyPayload { sequence: 8 }
        ));
    }

    #[test]
    fn evt3_words_preserve_exact_events_triggers_and_sensor_time() {
        let mut decoder = Evt3Decoder::new(1280, 720, 256).unwrap();
        let (events, triggers, summary) = decode(
            &mut decoder,
            block(1, words(&[0x6005, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500])),
        );
        assert_eq!(summary.sensor_clock_us, 5);
        assert_eq!(
            events,
            vec![
                NativeEvent {
                    t_us: 5,
                    x: 17,
                    y: 9,
                    on: true
                },
                NativeEvent {
                    t_us: 5,
                    x: 18,
                    y: 9,
                    on: false
                }
            ]
        );
        assert_eq!(
            triggers,
            vec![
                NativeTrigger {
                    t_us: 5,
                    id: 3,
                    rising: true
                },
                NativeTrigger {
                    t_us: 5,
                    id: 5,
                    rising: false
                }
            ]
        );
        assert_eq!(decoder.events_total(), 2);
        assert_eq!(decoder.triggers_total(), 2);
        assert_eq!(decoder.suppressed_events(), 0);
    }

    #[test]
    fn seeded_sensor_clock_keeps_late_raw_block_timestamps_absolute() {
        let mut decoder =
            Evt3Decoder::with_sensor_clock(1280, 720, 256, SensorClockStartMicros::new(43_444_008))
                .unwrap();
        let (events, _, summary) = decode(
            &mut decoder,
            block(1, words(&[0x896F, 0x66C3, 0x0009, 0x2811])),
        );
        assert_eq!(summary.sensor_clock_us, 43_448_003);
        assert_eq!(
            events,
            vec![NativeEvent {
                t_us: 43_448_003,
                x: 17,
                y: 9,
                on: true
            }]
        );
    }

    #[test]
    fn checkpoint_resume_reproduces_the_sequential_tail() {
        let payloads = [
            words(&[0x6005, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]),
            words(&[0x600A, 0x0009, 0x2813, 0x2014]),
            words(&[0x600F, 0x000A, 0x2815, 0xA302]),
        ];
        let mut sequential = Evt3Decoder::new(1280, 720, 1).unwrap();
        let mut expected_events = Vec::new();
        let mut expected_triggers = Vec::new();
        for (index, payload) in payloads.iter().enumerate() {
            let (events, triggers, _) =
                decode(&mut sequential, block(index as u64 + 1, payload.clone()));
            expected_events.push(events);
            expected_triggers.push(triggers);
        }
        sequential.capture_final_checkpoint().unwrap();
        let checkpoints = sequential.checkpoint_index();
        assert_eq!(checkpoints.len(), 3);
        let resume = checkpoints
            .at_or_before(2)
            .expect("checkpoint after block one");
        let mut resumed = Evt3Decoder::from_checkpoint(1280, 720, resume, 1).unwrap();
        let mut resumed_events = Vec::new();
        let mut resumed_triggers = Vec::new();
        for (index, payload) in payloads.iter().enumerate().skip(1) {
            let (events, triggers, _) =
                decode(&mut resumed, block(index as u64 + 1, payload.clone()));
            resumed_events.extend(events);
            resumed_triggers.extend(triggers);
        }
        let expected_events: Vec<NativeEvent> =
            expected_events.into_iter().flatten().skip(2).collect();
        let expected_triggers: Vec<NativeTrigger> =
            expected_triggers.into_iter().flatten().skip(2).collect();
        assert_eq!(resumed_events, expected_events);
        assert_eq!(resumed_triggers, expected_triggers);
        assert_eq!(resumed.events_total(), 5);
    }

    #[test]
    fn discontinuity_suppresses_unlocked_prefix_and_recovers_exact_suffix() {
        let first = words(&[0x6005, 0x0009, 0x2811]);
        let second = words(&[0x6005, 0x4003, 0x000A, 0x2815, 0x2816]);
        let mut sequential = Evt3Decoder::new(1280, 720, 1).unwrap();
        let (_, _, first_summary) = decode(&mut sequential, block(1, first));
        assert_eq!(first_summary.events, 1);
        let (sequential_events, _, _) = decode(&mut sequential, block(2, second.clone()));
        assert_eq!(sequential_events.len(), 4);
        let mut recovered = Evt3Decoder::new(1280, 720, 1).unwrap();
        decode(&mut recovered, block(1, words(&[0x6005, 0x0009, 0x2811])));
        recovered.observe_discontinuity(2, 2);
        let (recovered_events, _, summary) = decode(&mut recovered, block(2, second));
        assert!(summary.resynchronised);
        assert!(summary.lock_reached);
        assert!(summary.suppressed_events > 0);
        assert_eq!(recovered_events, sequential_events[2..].to_vec());
        assert_eq!(recovered.resynchronisations(), 1);
        assert_eq!(recovered.suppressed_events(), 2);
        assert!(recovered.time_basis_carried());
    }

    #[test]
    fn initial_state_validation_rejects_inconsistent_timestamp_states() {
        let base = native_raw_evt3::Evt3InitialState {
            sensor_time_us: 1_000,
            overflows: 0,
            previous_msb_t: 0,
            previous_lsb_t: 1_000,
            x: 0,
            y: 0,
            polarity_on: false,
        };
        let cases = [
            base,
            native_raw_evt3::Evt3InitialState {
                sensor_time_us: 0,
                previous_lsb_t: 1,
                ..base
            },
            native_raw_evt3::Evt3InitialState {
                sensor_time_us: 999,
                ..base
            },
            native_raw_evt3::Evt3InitialState {
                sensor_time_us: 100,
                overflows: 1,
                previous_lsb_t: 0,
                ..base
            },
            native_raw_evt3::Evt3InitialState {
                sensor_time_us: 100,
                previous_msb_t: 1,
                previous_lsb_t: 0,
                ..base
            },
            native_raw_evt3::Evt3InitialState {
                sensor_time_us: MAX_EVT3_SENSOR_TIME_US + 1,
                ..base
            },
            native_raw_evt3::Evt3InitialState {
                sensor_time_us: 1_u64 << 32,
                overflows: 0,
                previous_msb_t: 0,
                previous_lsb_t: 0,
                ..base
            },
        ];
        for (index, state) in cases.into_iter().enumerate() {
            if index == 0 {
                assert!(Evt3Decoder::with_initial_state(32, 24, 1, state).is_ok());
            } else {
                assert!(matches!(
                    Evt3Decoder::with_initial_state(32, 24, 1, state),
                    Err(Evt3DecodeError::InvalidInitialState { .. })
                ));
            }
        }
    }

    #[test]
    fn zero_time_initial_state_decodes_zero_time_events() {
        let state = native_raw_evt3::Evt3InitialState {
            sensor_time_us: 0,
            overflows: 0,
            previous_msb_t: 0,
            previous_lsb_t: 0,
            x: 0,
            y: 0,
            polarity_on: false,
        };
        let mut decoder = Evt3Decoder::with_initial_state(32, 24, 1, state).unwrap();
        let (events, triggers, summary) = decode(&mut decoder, block(0, words(&[0x0009, 0x2811])));
        assert_eq!(summary.sensor_clock_us, 0);
        assert_eq!(
            events,
            vec![NativeEvent {
                t_us: 0,
                x: 17,
                y: 9,
                on: true
            }]
        );
        assert!(triggers.is_empty());
        assert!(decoder.time_basis_carried());
        assert_eq!(SensorClockSeed::ManifestZero.source(), "manifest");
        assert_eq!(SensorClockSeed::ManifestZero.value_us(), Some(0));
        assert_eq!(SensorClockSeed::None.source(), "none");
        assert_eq!(SensorClockSeed::None.value_us(), None);
    }

    #[test]
    fn sensor_clock_seed_must_fit_the_evt3_timestamp_domain() {
        let rejected = match Evt3Decoder::with_sensor_clock(
            32,
            24,
            1,
            SensorClockStartMicros::new(u64::MAX),
        ) {
            Err(error) => error,
            Ok(_) => panic!("decoder accepted a sensor clock seed outside the EVT3 domain"),
        };
        assert!(matches!(
            rejected,
            Evt3DecodeError::SensorClockOutOfRange { .. }
        ));
        let maximum = SensorClockStartMicros::new(MAX_EVT3_SENSOR_TIME_US).unwrap();
        let mut decoder = Evt3Decoder::with_sensor_clock(32, 24, 1, Some(maximum)).unwrap();
        let (events, _, summary) = decode(&mut decoder, block(1, words(&[0x0009, 0x2811])));
        assert_eq!(summary.sensor_clock_us, MAX_EVT3_SENSOR_TIME_US);
        assert_eq!(events[0].t_us, MAX_EVT3_SENSOR_TIME_US);
    }

    #[test]
    fn pre_count_matches_vendor_lengths_across_word_kinds() {
        let payload = words(&[
            0x0009, 0x2811, 0x4011, 0x5101, 0x2812, 0xA301, 0x0007, 0x4101,
        ]);
        let adapter = evt3::Adapter::from_dimensions(1280, 720);
        let lengths = adapter.events_lengths(&payload);
        let prefix = resynchronisation_prefix(&payload, 1280, 720);
        assert_eq!(prefix.events, lengths.on + lengths.off);
        assert_eq!(
            prefix.triggers,
            lengths.trigger_rising + lengths.trigger_falling
        );
    }
}
