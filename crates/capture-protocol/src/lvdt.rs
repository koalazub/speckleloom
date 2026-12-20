use flatbuffers::FlatBufferBuilder;
use native_stream_types::{LvdtBatch, LvdtChannel, LvdtReplaySample, LvdtSample};

use crate::{ProtocolError, wire};

pub const MAX_LVDT_BATCH_SAMPLES: usize = 65_536;
pub const MAX_REPLAY_LVDT_BATCH_SAMPLES: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayLvdtStatus {
    Absent,
    Unanchored,
    Aligned,
}

impl ReplayLvdtStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Unanchored => "unanchored",
            Self::Aligned => "aligned",
        }
    }

    pub fn from_wire(status: wire::ReplayLvdtStatus) -> Result<Self, ProtocolError> {
        match status {
            wire::ReplayLvdtStatus::Absent => Ok(Self::Absent),
            wire::ReplayLvdtStatus::Unanchored => Ok(Self::Unanchored),
            wire::ReplayLvdtStatus::Aligned => Ok(Self::Aligned),
            _ => Err(ProtocolError::InvalidReplayLvdtBatch),
        }
    }

    pub fn to_wire(self) -> wire::ReplayLvdtStatus {
        match self {
            Self::Absent => wire::ReplayLvdtStatus::Absent,
            Self::Unanchored => wire::ReplayLvdtStatus::Unanchored,
            Self::Aligned => wire::ReplayLvdtStatus::Aligned,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayLvdtBatch {
    pub generation: u64,
    pub sequence: u64,
    pub reset: bool,
    pub status: ReplayLvdtStatus,
    pub samples: Vec<LvdtReplaySample>,
}

pub fn decode_lvdt_batch(batch: wire::LvdtBatch<'_>) -> Result<LvdtBatch, ProtocolError> {
    let channel = LvdtChannel::from_code(batch.channel()).ok_or(ProtocolError::InvalidLvdtBatch)?;
    let samples = batch.samples().ok_or(ProtocolError::InvalidLvdtBatch)?;
    if samples.len() > MAX_LVDT_BATCH_SAMPLES {
        return Err(ProtocolError::InvalidLvdtBatch);
    }
    let decoded = samples
        .iter()
        .map(|sample| LvdtSample {
            host_mono_ns: sample.host_mono_ns(),
            voltage_v: sample.voltage_v(),
        })
        .collect::<Vec<_>>();
    let batch = LvdtBatch {
        channel,
        samples: decoded,
    };
    batch.validate().map_err(ProtocolError::LvdtCodec)?;
    Ok(batch)
}

pub fn encode_lvdt_batch(batch: &LvdtBatch) -> Result<Vec<u8>, ProtocolError> {
    if batch.samples.len() > MAX_LVDT_BATCH_SAMPLES {
        return Err(ProtocolError::InvalidLvdtBatch);
    }
    batch.validate().map_err(ProtocolError::LvdtCodec)?;
    let mut builder = FlatBufferBuilder::new();
    let samples = batch
        .samples
        .iter()
        .map(|sample| wire::LvdtSample::new(sample.host_mono_ns, sample.voltage_v))
        .collect::<Vec<_>>();
    let samples = builder.create_vector(&samples);
    let value = wire::LvdtBatch::create(
        &mut builder,
        &wire::LvdtBatchArgs {
            channel: batch.channel.code(),
            samples: Some(samples),
        },
    );
    crate::envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::LvdtBatch,
        value.as_union_value(),
    )
}

pub fn decode_replay_lvdt_batch(
    batch: wire::ReplayLvdtBatch<'_>,
) -> Result<ReplayLvdtBatch, ProtocolError> {
    let samples = batch
        .samples()
        .ok_or(ProtocolError::InvalidReplayLvdtBatch)?;
    if samples.len() > MAX_REPLAY_LVDT_BATCH_SAMPLES {
        return Err(ProtocolError::InvalidReplayLvdtBatch);
    }
    let mut decoded = Vec::with_capacity(samples.len());
    let mut previous_sensor_time_us = None;
    for sample in samples {
        let sensor_time_us = sample.sensor_time_us();
        let voltage_v = sample.voltage_v();
        if !voltage_v.is_finite()
            || previous_sensor_time_us.is_some_and(|previous| sensor_time_us < previous)
        {
            return Err(ProtocolError::InvalidReplayLvdtBatch);
        }
        previous_sensor_time_us = Some(sensor_time_us);
        decoded.push(LvdtReplaySample {
            sensor_time_us,
            voltage_v,
        });
    }
    Ok(ReplayLvdtBatch {
        generation: batch.generation(),
        sequence: batch.sequence(),
        reset: batch.reset(),
        status: ReplayLvdtStatus::from_wire(batch.status())?,
        samples: decoded,
    })
}

pub fn encode_replay_lvdt_batch(batch: &ReplayLvdtBatch) -> Result<Vec<u8>, ProtocolError> {
    if batch.samples.len() > MAX_REPLAY_LVDT_BATCH_SAMPLES {
        return Err(ProtocolError::InvalidReplayLvdtBatch);
    }
    let mut previous_sensor_time_us = None;
    for sample in &batch.samples {
        if !sample.voltage_v.is_finite()
            || previous_sensor_time_us.is_some_and(|previous| sample.sensor_time_us < previous)
        {
            return Err(ProtocolError::InvalidReplayLvdtBatch);
        }
        previous_sensor_time_us = Some(sample.sensor_time_us);
    }
    let mut builder = FlatBufferBuilder::new();
    let samples = batch
        .samples
        .iter()
        .map(|sample| wire::ReplayLvdtSample::new(sample.sensor_time_us, sample.voltage_v))
        .collect::<Vec<_>>();
    let samples = builder.create_vector(&samples);
    let value = wire::ReplayLvdtBatch::create(
        &mut builder,
        &wire::ReplayLvdtBatchArgs {
            generation: batch.generation,
            sequence: batch.sequence,
            reset: batch.reset,
            status: batch.status.to_wire(),
            samples: Some(samples),
        },
    );
    crate::envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::ReplayLvdtBatch,
        value.as_union_value(),
    )
}
