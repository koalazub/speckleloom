use native_stream_types::{NativeEvent, NativeTrigger};
use sha2::{Digest, Sha256};

use super::{
    checkpoint::{CheckpointBinding, CheckpointError, CheckpointIndex, Evt3Checkpoint},
    decode::{
        BlockDecodeSummary, DEFAULT_CHECKPOINT_INTERVAL_BLOCKS, DecodeDiscontinuity,
        Evt3DecodeError, Evt3Decoder,
    },
    sidecar::CheckpointSidecarError,
    source::{RawBlock, RawEvt3ReadError, RawEvt3Recording},
};

#[derive(Debug, thiserror::Error)]
pub enum RawSeekError {
    #[error(transparent)]
    Source(#[from] RawEvt3ReadError),
    #[error(transparent)]
    Sidecar(#[from] CheckpointSidecarError),
    #[error(transparent)]
    Checkpoint(#[from] CheckpointError),
    #[error(transparent)]
    Decode(#[from] Evt3DecodeError),
    #[error("raw EVT3 checkpoint sidecar has no container binding")]
    UnboundSidecar,
    #[error(
        "raw EVT3 checkpoint sidecar session {sidecar} does not match container session {container}"
    )]
    SessionMismatch { sidecar: String, container: String },
    #[error(
        "raw EVT3 checkpoint sidecar describes a {sidecar_bytes}-byte container; the container is {container_bytes} bytes"
    )]
    ContainerBytesMismatch {
        sidecar_bytes: u64,
        container_bytes: u64,
    },
    #[error(
        "raw EVT3 checkpoint sidecar container SHA-256 {sidecar} does not match the container SHA-256 {container}"
    )]
    ContainerHashMismatch { sidecar: String, container: String },
    #[error(
        "raw EVT3 checkpoint sidecar geometry {sidecar_width}x{sidecar_height} does not match container geometry {container_width}x{container_height}"
    )]
    GeometryMismatch {
        sidecar_width: u16,
        sidecar_height: u16,
        container_width: u16,
        container_height: u16,
    },
    #[error("raw EVT3 container geometry exceeds the decoder's uint16 range")]
    GeometryOverflow,
    #[error("no raw EVT3 checkpoint at or before block {block_sequence}")]
    NoCheckpoint { block_sequence: u64 },
    #[error(
        "raw EVT3 checkpoint selects block {next_block_sequence}, but the container ends after block {last_block_sequence:?}"
    )]
    CheckpointBeyondContainer {
        next_block_sequence: u64,
        last_block_sequence: Option<u64>,
    },
    #[error(
        "raw EVT3 block sequence {found} does not follow the expected {expected}; resynchronisation was not requested"
    )]
    SequenceDiscontinuity { expected: u64, found: u64 },
    #[error("raw EVT3 block sequence {found} precedes the expected {expected}")]
    NonIncreasingSequence { expected: u64, found: u64 },
    #[error("raw EVT3 block sequence exceeds uint64")]
    SequenceOverflow,
    #[error("raw EVT3 block {sequence} decoded records disagree with its summary")]
    BlockSummaryMismatch { sequence: u64 },
}

#[derive(Clone, Copy, Debug)]
pub struct DecodedEvt3Block<'a> {
    pub summary: BlockDecodeSummary,
    pub events: &'a [NativeEvent],
    pub triggers: &'a [NativeTrigger],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailSeekReport {
    pub checkpoint_next_block_sequence: u64,
    pub checkpoint_next_block_offset: u64,
    pub checkpoint_sensor_time_us: u64,
    pub checkpoint_overflows: u32,
    pub checkpoint_locked: bool,
    pub checkpoint_resynchronising: bool,
    pub decoded_blocks: u64,
    pub event_count: u64,
    pub trigger_count: u64,
    pub first_block_sequence: Option<u64>,
    pub last_block_sequence: Option<u64>,
    pub first_event_us: Option<u64>,
    pub last_event_us: Option<u64>,
    pub first_trigger_us: Option<u64>,
    pub last_trigger_us: Option<u64>,
    pub sensor_clock_us: u64,
    pub resynchronisations: u64,
    pub suppressed_events: u64,
    pub suppressed_triggers: u64,
    pub discontinuities: Vec<DecodeDiscontinuity>,
    pub digest_sha256: String,
}

pub fn seek_evt3_tail<F>(
    width: u16,
    height: u16,
    checkpoint_interval_blocks: u32,
    checkpoint: &Evt3Checkpoint,
    blocks: &[RawBlock],
    resynchronise: bool,
    mut consume: F,
) -> Result<TailSeekReport, RawSeekError>
where
    F: FnMut(DecodedEvt3Block<'_>),
{
    let mut decoder =
        Evt3Decoder::from_checkpoint(width, height, checkpoint, checkpoint_interval_blocks)?;
    let mut hasher = Sha256::new();
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let mut expected_sequence = checkpoint.next_block_sequence;
    let mut first_block_sequence = None;
    let mut last_block_sequence = None;
    for block in blocks {
        if block.sequence < expected_sequence {
            return Err(RawSeekError::NonIncreasingSequence {
                expected: expected_sequence,
                found: block.sequence,
            });
        }
        if block.sequence != expected_sequence {
            if !resynchronise {
                return Err(RawSeekError::SequenceDiscontinuity {
                    expected: expected_sequence,
                    found: block.sequence,
                });
            }
            decoder.observe_discontinuity(expected_sequence, block.sequence);
        }
        expected_sequence = block
            .sequence
            .checked_add(1)
            .ok_or(RawSeekError::SequenceOverflow)?;
        let summary = decoder.decode_block(block, &mut events, &mut triggers)?;
        if summary.events != events.len() || summary.triggers != triggers.len() {
            return Err(RawSeekError::BlockSummaryMismatch {
                sequence: block.sequence,
            });
        }
        update_digest(&mut hasher, block.sequence, &events, &triggers);
        first_block_sequence.get_or_insert(block.sequence);
        last_block_sequence = Some(block.sequence);
        consume(DecodedEvt3Block {
            summary,
            events: &events,
            triggers: &triggers,
        });
    }
    Ok(TailSeekReport {
        checkpoint_next_block_sequence: checkpoint.next_block_sequence,
        checkpoint_next_block_offset: checkpoint.next_block_offset,
        checkpoint_sensor_time_us: checkpoint.sensor_time_us,
        checkpoint_overflows: checkpoint.state.overflows,
        checkpoint_locked: checkpoint.locked,
        checkpoint_resynchronising: checkpoint.resynchronising,
        decoded_blocks: decoder.block_count(),
        event_count: decoder
            .events_total()
            .saturating_sub(checkpoint.events_total),
        trigger_count: decoder
            .triggers_total()
            .saturating_sub(checkpoint.triggers_total),
        first_block_sequence,
        last_block_sequence,
        first_event_us: decoder.first_event_us(),
        last_event_us: decoder.last_event_us(),
        first_trigger_us: decoder.first_trigger_us(),
        last_trigger_us: decoder.last_trigger_us(),
        sensor_clock_us: decoder.sensor_clock_us(),
        resynchronisations: decoder.resynchronisations(),
        suppressed_events: decoder.suppressed_events(),
        suppressed_triggers: decoder.suppressed_triggers(),
        discontinuities: decoder.discontinuities().to_vec(),
        digest_sha256: hex_digest(hasher),
    })
}

pub fn seek_raw_evt3_tail<F>(
    recording: &RawEvt3Recording,
    index: &CheckpointIndex,
    from_block_sequence: u64,
    resynchronise: bool,
    consume: F,
) -> Result<TailSeekReport, RawSeekError>
where
    F: FnMut(DecodedEvt3Block<'_>),
{
    let (width, height) = container_geometry(recording)?;
    verify_sidecar_binding(recording, index, width, height)?;
    let checkpoint =
        index
            .at_or_before(from_block_sequence)
            .copied()
            .ok_or(RawSeekError::NoCheckpoint {
                block_sequence: from_block_sequence,
            })?;
    let first = recording
        .blocks
        .partition_point(|block| block.sequence < checkpoint.next_block_sequence);
    let last_block_sequence = recording.blocks.last().map(|block| block.sequence);
    let tail = recording
        .blocks
        .get(first..)
        .ok_or(RawSeekError::CheckpointBeyondContainer {
            next_block_sequence: checkpoint.next_block_sequence,
            last_block_sequence,
        })?;
    if tail.is_empty() {
        let next_after_end = last_block_sequence
            .map(|sequence| sequence.saturating_add(1))
            .unwrap_or(0);
        if checkpoint.next_block_sequence != next_after_end {
            return Err(RawSeekError::CheckpointBeyondContainer {
                next_block_sequence: checkpoint.next_block_sequence,
                last_block_sequence,
            });
        }
    }
    seek_evt3_tail(
        width,
        height,
        index.interval_blocks(),
        &checkpoint,
        tail,
        resynchronise,
        consume,
    )
}

pub fn sequential_tail_digest(
    recording: &RawEvt3Recording,
    from_block_sequence: u64,
) -> Result<String, RawSeekError> {
    let (width, height) = container_geometry(recording)?;
    let last_block_sequence = recording.blocks.last().map(|block| block.sequence);
    let next_after_end = last_block_sequence
        .map(|sequence| sequence.saturating_add(1))
        .unwrap_or(0);
    if from_block_sequence > next_after_end {
        return Err(RawSeekError::CheckpointBeyondContainer {
            next_block_sequence: from_block_sequence,
            last_block_sequence,
        });
    }
    let mut decoder = Evt3Decoder::new(width, height, DEFAULT_CHECKPOINT_INTERVAL_BLOCKS)?;
    let mut hasher = Sha256::new();
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let mut expected_sequence = 0_u64;
    for block in &recording.blocks {
        if block.sequence != expected_sequence {
            return Err(RawSeekError::SequenceDiscontinuity {
                expected: expected_sequence,
                found: block.sequence,
            });
        }
        expected_sequence = expected_sequence
            .checked_add(1)
            .ok_or(RawSeekError::SequenceOverflow)?;
        decoder.decode_block(block, &mut events, &mut triggers)?;
        if block.sequence >= from_block_sequence {
            update_digest(&mut hasher, block.sequence, &events, &triggers);
        }
    }
    Ok(hex_digest(hasher))
}

fn container_geometry(recording: &RawEvt3Recording) -> Result<(u16, u16), RawSeekError> {
    let Ok(width) = u16::try_from(recording.header.geometry.width_px()) else {
        return Err(RawSeekError::GeometryOverflow);
    };
    let Ok(height) = u16::try_from(recording.header.geometry.height_px()) else {
        return Err(RawSeekError::GeometryOverflow);
    };
    Ok((width, height))
}

fn verify_sidecar_binding(
    recording: &RawEvt3Recording,
    index: &CheckpointIndex,
    width: u16,
    height: u16,
) -> Result<(), RawSeekError> {
    let binding = index.binding().ok_or(RawSeekError::UnboundSidecar)?;
    if index.sensor_width() != width || index.sensor_height() != height {
        return Err(RawSeekError::GeometryMismatch {
            sidecar_width: index.sensor_width(),
            sidecar_height: index.sensor_height(),
            container_width: width,
            container_height: height,
        });
    }
    verify_checkpoint_binding(
        binding,
        recording.file_bytes,
        recording.source_sha256,
        recording.header.session_id,
    )
}

fn verify_checkpoint_binding(
    binding: CheckpointBinding,
    container_bytes: u64,
    container_sha256: [u8; 32],
    session_id: [u8; 16],
) -> Result<(), RawSeekError> {
    if binding.session_id != session_id {
        return Err(RawSeekError::SessionMismatch {
            sidecar: hex_text(&binding.session_id),
            container: hex_text(&session_id),
        });
    }
    if binding.container_bytes != container_bytes {
        return Err(RawSeekError::ContainerBytesMismatch {
            sidecar_bytes: binding.container_bytes,
            container_bytes,
        });
    }
    if binding.container_sha256 != container_sha256 {
        return Err(RawSeekError::ContainerHashMismatch {
            sidecar: hex_text(&binding.container_sha256),
            container: hex_text(&container_sha256),
        });
    }
    Ok(())
}

fn update_digest(
    hasher: &mut Sha256,
    sequence: u64,
    events: &[NativeEvent],
    triggers: &[NativeTrigger],
) {
    hasher.update(b"PCAPTAIL");
    hasher.update(sequence.to_le_bytes());
    hasher.update((events.len() as u64).to_le_bytes());
    for event in events {
        hasher.update(event.t_us.to_le_bytes());
        hasher.update(event.x.to_le_bytes());
        hasher.update(event.y.to_le_bytes());
        hasher.update([u8::from(event.on)]);
    }
    hasher.update((triggers.len() as u64).to_le_bytes());
    for trigger in triggers {
        hasher.update(trigger.t_us.to_le_bytes());
        hasher.update([trigger.id]);
        hasher.update([u8::from(trigger.rising)]);
    }
}

fn hex_digest(hasher: Sha256) -> String {
    hex_text(&hasher.finalize())
}

fn hex_text(bytes: &[u8]) -> String {
    crate::files::hex_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw_evt3::checkpoint::Evt3State;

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

    struct SequentialTail {
        checkpoint: Evt3Checkpoint,
        events: Vec<NativeEvent>,
        triggers: Vec<NativeTrigger>,
    }

    fn decode_sequential(
        payloads: &[(u64, Vec<u8>)],
        from: usize,
        interval: u32,
    ) -> SequentialTail {
        let mut decoder = Evt3Decoder::new(32, 24, interval).unwrap();
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        let mut tail_events = Vec::new();
        let mut tail_triggers = Vec::new();
        for (index, (sequence, payload)) in payloads.iter().enumerate() {
            decoder
                .decode_block(
                    &block(*sequence, payload.clone()),
                    &mut events,
                    &mut triggers,
                )
                .unwrap();
            if index >= from {
                tail_events.extend(events.iter().copied());
                tail_triggers.extend(triggers.iter().copied());
            }
        }
        decoder.capture_final_checkpoint().unwrap();
        let checkpoint = *decoder
            .checkpoint_index()
            .at_or_before(payloads[from].0)
            .expect("checkpoint at the requested block");
        SequentialTail {
            checkpoint,
            events: tail_events,
            triggers: tail_triggers,
        }
    }

    #[test]
    fn checkpoint_resume_reproduces_the_exact_sequential_tail() {
        let payloads = [
            (1, words(&[0x6005, 0x0009, 0x2811, 0x2012, 0xa301, 0xa500])),
            (2, words(&[0x600a, 0x0009, 0x2813, 0x2014])),
            (3, words(&[0x600f, 0x000a, 0x2815, 0xa302])),
        ];
        let sequential = decode_sequential(&payloads, 1, 1);
        let blocks: Vec<RawBlock> = payloads[1..]
            .iter()
            .map(|(sequence, payload)| block(*sequence, payload.clone()))
            .collect();
        let mut seen_events = Vec::new();
        let mut seen_triggers = Vec::new();
        let resumed = seek_evt3_tail(
            32,
            24,
            1,
            &sequential.checkpoint,
            &blocks,
            false,
            |decoded| {
                seen_events.extend_from_slice(decoded.events);
                seen_triggers.extend_from_slice(decoded.triggers);
            },
        )
        .unwrap();
        assert_eq!(sequential.checkpoint.next_block_sequence, 2);
        assert_eq!(resumed.first_block_sequence, Some(2));
        assert_eq!(resumed.last_block_sequence, Some(3));
        assert_eq!(resumed.resynchronisations, 0);
        assert_eq!(resumed.suppressed_events, 0);
        assert_eq!(seen_events, sequential.events);
        assert_eq!(seen_triggers, sequential.triggers);
        assert_eq!(resumed.event_count, 3);
        assert_eq!(resumed.trigger_count, 1);
    }

    #[test]
    fn discontinuity_resynchronises_a_partial_block_to_the_exact_sequential_suffix() {
        let first = words(&[0x6005, 0x0009, 0x2811]);
        let partial = words(&[0x4003, 0x000a, 0x6005, 0x2815, 0x2816]);
        let mut sequential = Evt3Decoder::new(32, 24, 1).unwrap();
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        sequential
            .decode_block(&block(1, first), &mut events, &mut triggers)
            .unwrap();
        let checkpoint = *sequential.checkpoint_index().entries().last().unwrap();
        sequential
            .decode_block(&block(2, partial.clone()), &mut events, &mut triggers)
            .unwrap();
        let expected_suffix = events[2..].to_vec();
        let mut resumed_events = Vec::new();
        let report = seek_evt3_tail(
            32,
            24,
            1,
            &checkpoint,
            &[block(3, partial)],
            true,
            |decoded| resumed_events.extend_from_slice(decoded.events),
        )
        .unwrap();
        assert_eq!(report.resynchronisations, 1);
        assert_eq!(report.discontinuities.len(), 1);
        assert_eq!(report.discontinuities[0].expected_sequence, 2);
        assert_eq!(report.discontinuities[0].found_sequence, 3);
        assert_eq!(report.suppressed_events, 2);
        assert_eq!(report.first_block_sequence, Some(3));
        assert_eq!(report.last_block_sequence, Some(3));
        assert_eq!(resumed_events, expected_suffix);
    }

    #[test]
    fn seek_refuses_a_discontinuity_without_resynchronisation() {
        let error = seek_evt3_tail(
            32,
            24,
            1,
            &Evt3Checkpoint {
                next_block_sequence: 1,
                next_block_offset: 0,
                sensor_time_us: 0,
                events_total: 0,
                triggers_total: 0,
                state: Evt3State::default(),
                locked: true,
                resynchronising: false,
                time_basis_carried: false,
                follows_discontinuity: false,
            },
            &[block(2, words(&[0x6005, 0x0009, 0x2811]))],
            false,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(
            error,
            RawSeekError::SequenceDiscontinuity {
                expected: 1,
                found: 2
            }
        ));
    }
}
