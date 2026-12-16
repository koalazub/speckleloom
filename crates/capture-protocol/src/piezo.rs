use flatbuffers::FlatBufferBuilder;
use native_stream_types::{MonotonicPiezoSamples, PiezoBatch, PiezoSample};

use crate::{ProtocolError, wire};

pub const MAX_PIEZO_BATCH_SAMPLES: usize = 65_536;

pub fn decode_piezo_batch(batch: wire::PiezoBatch<'_>) -> Result<PiezoBatch, ProtocolError> {
    let samples = batch.samples().ok_or(ProtocolError::InvalidPiezoBatch)?;
    if samples.len() > MAX_PIEZO_BATCH_SAMPLES {
        return Err(ProtocolError::InvalidPiezoBatch);
    }
    let decoded = samples
        .iter()
        .map(|sample| PiezoSample {
            device_us: sample.device_us(),
            raw: sample.raw(),
            host_mono_ns: sample.host_mono_ns(),
        })
        .collect::<Vec<_>>();
    MonotonicPiezoSamples::new(&decoded).map_err(|_| ProtocolError::InvalidPiezoBatch)?;
    Ok(PiezoBatch { samples: decoded })
}

pub fn encode_piezo_batch(batch: &PiezoBatch) -> Result<Vec<u8>, ProtocolError> {
    if batch.samples.len() > MAX_PIEZO_BATCH_SAMPLES {
        return Err(ProtocolError::InvalidPiezoBatch);
    }
    let validated =
        MonotonicPiezoSamples::new(&batch.samples).map_err(|_| ProtocolError::InvalidPiezoBatch)?;
    let mut builder = FlatBufferBuilder::new();
    let samples = validated
        .as_slice()
        .iter()
        .map(|sample| wire::PiezoSample::new(sample.device_us, sample.raw, sample.host_mono_ns))
        .collect::<Vec<_>>();
    let samples = builder.create_vector(&samples);
    let value = wire::PiezoBatch::create(
        &mut builder,
        &wire::PiezoBatchArgs {
            samples: Some(samples),
        },
    );
    crate::envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::PiezoBatch,
        value.as_union_value(),
    )
}
