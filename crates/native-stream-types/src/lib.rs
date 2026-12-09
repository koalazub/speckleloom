use std::{mem::size_of, time::Instant};

pub mod mcap_contract;
pub mod pixel_profile;
pub mod recording_context;

pub use pixel_profile::{
    EVK4_HOT_PIXEL_DETECTION_PROFILE, EVK4_HOT_PIXEL_PROFILE, EVK4_PIXEL_MASK_PROFILE,
    HotPixelDetectionProfile, HotPixelDetectionProfileError, HotPixelProfile, PixelMaskEncoding,
    PixelMaskProfile, PixelMaskProfileError, PixelMaskSupport,
};

pub const MAX_NATIVE_BATCH_EVENTS: usize = 200_000;
pub const MAX_NATIVE_PREVIEW_EDGE: u32 = 1280;
pub const MAX_NATIVE_RECORDING_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeEvent {
    pub t_us: u64,
    pub x: u16,
    pub y: u16,
    pub on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeTrigger {
    pub t_us: u64,
    pub id: u8,
    pub rising: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeDriverHealth {
    pub backlog_packets: u64,
    pub dropped_packets: Option<u64>,
    pub delivery_latency_ms: f64,
}

#[derive(Debug)]
pub struct NativeBatch {
    pub events: Vec<NativeEvent>,
    pub triggers: Vec<NativeTrigger>,
    pub sensor_clock_us: u64,
    pub received_at: Instant,
    pub health: Option<NativeDriverHealth>,
}

impl NativeBatch {
    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(
                self.events
                    .capacity()
                    .saturating_mul(size_of::<NativeEvent>()),
            )
            .saturating_add(
                self.triggers
                    .capacity()
                    .saturating_mul(size_of::<NativeTrigger>()),
            )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PiezoSample {
    pub device_us: u64,
    pub raw: u16,
    pub host_mono_ns: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiezoBatch {
    pub samples: Vec<PiezoSample>,
}

impl PiezoBatch {
    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(
            self.samples
                .capacity()
                .saturating_mul(size_of::<PiezoSample>()),
        )
    }
}

pub fn encode_piezo_batch(batch: &PiezoBatch) -> Result<Vec<u8>, String> {
    let count = u32::try_from(batch.samples.len())
        .map_err(|error| format!("piezo batch count is invalid: {error}"))?;
    let first_device_us = batch.samples.first().map_or(0, |sample| sample.device_us);
    let first_host_mono_ns = batch
        .samples
        .first()
        .map_or(0, |sample| sample.host_mono_ns);
    let mut encoded = Vec::with_capacity(
        mcap_contract::PIEZO_HEADER_BYTES.saturating_add(
            batch
                .samples
                .len()
                .saturating_mul(mcap_contract::PIEZO_RECORD_BYTES),
        ),
    );
    encoded.extend_from_slice(b"PZO1");
    encoded.extend_from_slice(&count.to_le_bytes());
    encoded.extend_from_slice(&first_device_us.to_le_bytes());
    encoded.extend_from_slice(&first_host_mono_ns.to_le_bytes());
    let mut previous_device_us = first_device_us;
    let mut previous_host_mono_ns = first_host_mono_ns;
    for sample in &batch.samples {
        if sample.device_us < previous_device_us || sample.host_mono_ns < previous_host_mono_ns {
            return Err("piezo sample timestamps regress within batch".into());
        }
        previous_device_us = sample.device_us;
        previous_host_mono_ns = sample.host_mono_ns;
        let dt_us = u32::try_from(sample.device_us - first_device_us)
            .map_err(|_| "piezo device delta exceeds uint32".to_string())?;
        let host_dt_us = u32::try_from((sample.host_mono_ns - first_host_mono_ns) / 1_000)
            .map_err(|_| "piezo host delta exceeds uint32 microseconds".to_string())?;
        encoded.extend_from_slice(&dt_us.to_le_bytes());
        encoded.extend_from_slice(&sample.raw.to_le_bytes());
        encoded.extend_from_slice(&0u16.to_le_bytes());
        encoded.extend_from_slice(&host_dt_us.to_le_bytes());
    }
    Ok(encoded)
}

pub fn decode_piezo_batch(data: &[u8]) -> Result<PiezoBatch, String> {
    if data.len() < mcap_contract::PIEZO_HEADER_BYTES {
        return Err("piezo payload is shorter than the PZO1 header".into());
    }
    if &data[0..4] != b"PZO1" {
        return Err("piezo payload magic is not PZO1".into());
    }
    let count = u32::from_le_bytes(
        data[4..8]
            .try_into()
            .map_err(|_| "piezo header count is invalid".to_string())?,
    );
    let first_device_us = u64::from_le_bytes(
        data[8..16]
            .try_into()
            .map_err(|_| "piezo header device timestamp is invalid".to_string())?,
    );
    let first_host_mono_ns = u64::from_le_bytes(
        data[16..24]
            .try_into()
            .map_err(|_| "piezo header host timestamp is invalid".to_string())?,
    );
    let records_len = usize::try_from(count)
        .map_err(|_| "piezo count exceeds addressable memory".to_string())?
        .checked_mul(mcap_contract::PIEZO_RECORD_BYTES)
        .ok_or_else(|| "piezo payload length overflows".to_string())?;
    let expected_len = mcap_contract::PIEZO_HEADER_BYTES
        .checked_add(records_len)
        .ok_or_else(|| "piezo payload length overflows".to_string())?;
    if data.len() != expected_len {
        return Err("piezo payload length does not match the PZO1 header count".into());
    }
    let mut samples = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        let offset = mcap_contract::PIEZO_HEADER_BYTES + index * mcap_contract::PIEZO_RECORD_BYTES;
        let record = &data[offset..offset + mcap_contract::PIEZO_RECORD_BYTES];
        let dt_us = u32::from_le_bytes(
            record[0..4]
                .try_into()
                .map_err(|_| "piezo record device delta is invalid".to_string())?,
        );
        let raw = u16::from_le_bytes(
            record[4..6]
                .try_into()
                .map_err(|_| "piezo record raw value is invalid".to_string())?,
        );
        let record_reserved = u16::from_le_bytes(
            record[6..8]
                .try_into()
                .map_err(|_| "piezo record reserved field is invalid".to_string())?,
        );
        if record_reserved != 0 {
            return Err("piezo record reserved field must be zero".into());
        }
        let host_dt_us = u32::from_le_bytes(
            record[8..12]
                .try_into()
                .map_err(|_| "piezo record host delta is invalid".to_string())?,
        );
        samples.push(PiezoSample {
            device_us: first_device_us.saturating_add(u64::from(dt_us)),
            raw,
            host_mono_ns: first_host_mono_ns
                .saturating_add(u64::from(host_dt_us).saturating_mul(1_000)),
        });
    }
    Ok(PiezoBatch { samples })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeDeviceInfo {
    pub name: String,
    pub serial: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug)]
pub struct NativePreviewFrame {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub sensor_clock_us: u64,
    pub received_at: Instant,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct NativeRecordingConfiguration {
    pub attachments: Vec<(String, String, Vec<u8>)>,
    pub metadata: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRecordingReceipt {
    pub events_written: u64,
    pub triggers_written: u64,
    pub piezo_samples_written: u64,
    pub bytes_written: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(device_us: u64, raw: u16, host_mono_ns: u64) -> PiezoSample {
        PiezoSample {
            device_us,
            raw,
            host_mono_ns,
        }
    }

    #[test]
    fn piezo_batch_round_trips_through_pzo1() {
        let batch = PiezoBatch {
            samples: vec![
                sample(1_000, 400, 5_000_000),
                sample(1_120, 401, 5_120_000),
                sample(1_240, 18_356, 5_240_400),
            ],
        };
        let encoded = encode_piezo_batch(&batch).unwrap();
        assert_eq!(encoded.len(), 24 + 3 * 12);
        let decoded = decode_piezo_batch(&encoded).unwrap();
        assert_eq!(decoded.samples.len(), 3);
        assert_eq!(decoded.samples[0], batch.samples[0]);
        assert_eq!(decoded.samples[1].device_us, 1_120);
        assert_eq!(decoded.samples[1].raw, 401);
        assert_eq!(decoded.samples[2].raw, 18_356);
        assert_eq!(decoded.samples[2].host_mono_ns, 5_240_000);
    }

    #[test]
    fn piezo_empty_batch_round_trips() {
        let encoded = encode_piezo_batch(&PiezoBatch {
            samples: Vec::new(),
        })
        .unwrap();
        assert_eq!(encoded.len(), 24);
        assert!(decode_piezo_batch(&encoded).unwrap().samples.is_empty());
    }

    #[test]
    fn piezo_encode_rejects_regressing_timestamps() {
        let batch = PiezoBatch {
            samples: vec![sample(200, 1, 300), sample(100, 2, 400)],
        };
        assert!(encode_piezo_batch(&batch).is_err());
    }

    #[test]
    fn piezo_decode_rejects_truncated_and_reserved_payloads() {
        assert!(decode_piezo_batch(&[0u8; 10]).is_err());
        let mut encoded = encode_piezo_batch(&PiezoBatch {
            samples: vec![sample(10, 20, 30_000)],
        })
        .unwrap();
        encoded.truncate(encoded.len() - 1);
        assert!(decode_piezo_batch(&encoded).is_err());
        let mut reserved = encode_piezo_batch(&PiezoBatch {
            samples: vec![sample(10, 20, 30_000)],
        })
        .unwrap();
        reserved[30] = 1;
        assert!(decode_piezo_batch(&reserved).is_err());
    }
}
