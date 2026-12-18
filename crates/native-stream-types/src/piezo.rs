use std::{
    error::Error,
    fmt::{Display, Formatter},
    mem::size_of,
};

use crate::mcap_contract;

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

    pub fn monotonic_samples(&self) -> Result<MonotonicPiezoSamples<'_>, PiezoCodecError> {
        MonotonicPiezoSamples::new(&self.samples)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonotonicPiezoSamples<'a> {
    samples: &'a [PiezoSample],
}

impl<'a> MonotonicPiezoSamples<'a> {
    pub fn new(samples: &'a [PiezoSample]) -> Result<Self, PiezoCodecError> {
        let mut previous: Option<PiezoSample> = None;
        for sample in samples {
            if previous.is_some_and(|prior| {
                sample.device_us < prior.device_us || sample.host_mono_ns < prior.host_mono_ns
            }) {
                return Err(PiezoCodecError::TimestampsRegress);
            }
            previous = Some(*sample);
        }
        Ok(Self { samples })
    }

    pub fn as_slice(&self) -> &'a [PiezoSample] {
        self.samples
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn first(&self) -> Option<&'a PiezoSample> {
        self.samples.first()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiezoCodecError {
    SampleCountExceedsU32(usize),
    TimestampsRegress,
    DeviceDeltaExceedsU32,
    HostDeltaExceedsU32,
    TruncatedHeader,
    InvalidMagic,
    InvalidCountField,
    InvalidDeviceTimestamp,
    InvalidHostTimestamp,
    LengthOverflow,
    LengthMismatch,
    InvalidDeviceDelta,
    InvalidRawValue,
    InvalidReservedField,
    ReservedFieldNonZero,
    InvalidHostDelta,
}

impl Display for PiezoCodecError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SampleCountExceedsU32(count) => {
                write!(formatter, "piezo batch count {count} exceeds uint32")
            }
            Self::TimestampsRegress => {
                formatter.write_str("piezo sample timestamps regress within batch")
            }
            Self::DeviceDeltaExceedsU32 => formatter.write_str("piezo device delta exceeds uint32"),
            Self::HostDeltaExceedsU32 => {
                formatter.write_str("piezo host delta exceeds uint32 microseconds")
            }
            Self::TruncatedHeader => {
                formatter.write_str("piezo payload is shorter than the PZO1 header")
            }
            Self::InvalidMagic => formatter.write_str("piezo payload magic is not PZO1"),
            Self::InvalidCountField => formatter.write_str("piezo header count is invalid"),
            Self::InvalidDeviceTimestamp => {
                formatter.write_str("piezo header device timestamp is invalid")
            }
            Self::InvalidHostTimestamp => {
                formatter.write_str("piezo header host timestamp is invalid")
            }
            Self::LengthOverflow => formatter.write_str("piezo payload length overflows"),
            Self::LengthMismatch => {
                formatter.write_str("piezo payload length does not match the PZO1 header count")
            }
            Self::InvalidDeviceDelta => formatter.write_str("piezo record device delta is invalid"),
            Self::InvalidRawValue => formatter.write_str("piezo record raw value is invalid"),
            Self::InvalidReservedField => {
                formatter.write_str("piezo record reserved field is invalid")
            }
            Self::ReservedFieldNonZero => {
                formatter.write_str("piezo record reserved field must be zero")
            }
            Self::InvalidHostDelta => formatter.write_str("piezo record host delta is invalid"),
        }
    }
}

impl Error for PiezoCodecError {}

impl From<PiezoCodecError> for String {
    fn from(error: PiezoCodecError) -> Self {
        error.to_string()
    }
}

pub fn encode_piezo_batch(batch: &PiezoBatch) -> Result<Vec<u8>, PiezoCodecError> {
    let validated = batch.monotonic_samples()?;
    let samples = validated.as_slice();
    let Ok(count) = u32::try_from(samples.len()) else {
        return Err(PiezoCodecError::SampleCountExceedsU32(samples.len()));
    };
    let first_device_us = samples.first().map_or(0, |sample| sample.device_us);
    let first_host_mono_ns = samples.first().map_or(0, |sample| sample.host_mono_ns);
    let mut encoded = Vec::with_capacity(
        mcap_contract::PIEZO_HEADER_BYTES.saturating_add(
            samples
                .len()
                .saturating_mul(mcap_contract::PIEZO_RECORD_BYTES),
        ),
    );
    encoded.extend_from_slice(b"PZO1");
    encoded.extend_from_slice(&count.to_le_bytes());
    encoded.extend_from_slice(&first_device_us.to_le_bytes());
    encoded.extend_from_slice(&first_host_mono_ns.to_le_bytes());
    for sample in samples {
        let Ok(dt_us) = u32::try_from(sample.device_us - first_device_us) else {
            return Err(PiezoCodecError::DeviceDeltaExceedsU32);
        };
        let Ok(host_dt_us) =
            u32::try_from((sample.host_mono_ns - first_host_mono_ns) / 1_000)
        else {
            return Err(PiezoCodecError::HostDeltaExceedsU32);
        };
        encoded.extend_from_slice(&dt_us.to_le_bytes());
        encoded.extend_from_slice(&sample.raw.to_le_bytes());
        encoded.extend_from_slice(&0u16.to_le_bytes());
        encoded.extend_from_slice(&host_dt_us.to_le_bytes());
    }
    Ok(encoded)
}

fn read_array<const N: usize>(
    data: &[u8],
    offset: usize,
    error: PiezoCodecError,
) -> Result<[u8; N], PiezoCodecError> {
    let end = offset.checked_add(N).ok_or(error)?;
    let slice = data.get(offset..end).ok_or(error)?;
    match <[u8; N]>::try_from(slice) {
        Ok(bytes) => Ok(bytes),
        Err(_) => Err(error),
    }
}

fn read_u16(data: &[u8], offset: usize, error: PiezoCodecError) -> Result<u16, PiezoCodecError> {
    read_array::<2>(data, offset, error).map(u16::from_le_bytes)
}

fn read_u32(data: &[u8], offset: usize, error: PiezoCodecError) -> Result<u32, PiezoCodecError> {
    read_array::<4>(data, offset, error).map(u32::from_le_bytes)
}

fn read_u64(data: &[u8], offset: usize, error: PiezoCodecError) -> Result<u64, PiezoCodecError> {
    read_array::<8>(data, offset, error).map(u64::from_le_bytes)
}

pub fn decode_piezo_batch(data: &[u8]) -> Result<PiezoBatch, PiezoCodecError> {
    if data.len() < mcap_contract::PIEZO_HEADER_BYTES {
        return Err(PiezoCodecError::TruncatedHeader);
    }
    if data.get(..4) != Some(b"PZO1".as_slice()) {
        return Err(PiezoCodecError::InvalidMagic);
    }
    let count = read_u32(data, 4, PiezoCodecError::InvalidCountField)?;
    let first_device_us = read_u64(data, 8, PiezoCodecError::InvalidDeviceTimestamp)?;
    let first_host_mono_ns = read_u64(data, 16, PiezoCodecError::InvalidHostTimestamp)?;
    let Ok(count_usize) = usize::try_from(count) else {
        return Err(PiezoCodecError::LengthOverflow);
    };
    let records_len = count_usize
        .checked_mul(mcap_contract::PIEZO_RECORD_BYTES)
        .ok_or(PiezoCodecError::LengthOverflow)?;
    let expected_len = mcap_contract::PIEZO_HEADER_BYTES
        .checked_add(records_len)
        .ok_or(PiezoCodecError::LengthOverflow)?;
    if data.len() != expected_len {
        return Err(PiezoCodecError::LengthMismatch);
    }
    let mut samples = Vec::with_capacity(count_usize);
    for index in 0..count_usize {
        let offset = index
            .checked_mul(mcap_contract::PIEZO_RECORD_BYTES)
            .and_then(|offset| mcap_contract::PIEZO_HEADER_BYTES.checked_add(offset))
            .ok_or(PiezoCodecError::LengthOverflow)?;
        let record_end = offset
            .checked_add(mcap_contract::PIEZO_RECORD_BYTES)
            .ok_or(PiezoCodecError::LengthOverflow)?;
        let record = data
            .get(offset..record_end)
            .ok_or(PiezoCodecError::LengthMismatch)?;
        let dt_us = read_u32(record, 0, PiezoCodecError::InvalidDeviceDelta)?;
        let raw = read_u16(record, 4, PiezoCodecError::InvalidRawValue)?;
        let record_reserved = read_u16(record, 6, PiezoCodecError::InvalidReservedField)?;
        if record_reserved != 0 {
            return Err(PiezoCodecError::ReservedFieldNonZero);
        }
        let host_dt_us = read_u32(record, 8, PiezoCodecError::InvalidHostDelta)?;
        samples.push(PiezoSample {
            device_us: first_device_us.saturating_add(u64::from(dt_us)),
            raw,
            host_mono_ns: first_host_mono_ns
                .saturating_add(u64::from(host_dt_us).saturating_mul(1_000)),
        });
    }
    Ok(PiezoBatch { samples })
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

    fn test_error(message: &'static str) -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::other(message))
    }

    #[test]
    fn piezo_batch_round_trips_through_pzo1() -> Result<(), Box<dyn std::error::Error>> {
        let batch = PiezoBatch {
            samples: vec![
                sample(1_000, 400, 5_000_000),
                sample(1_120, 401, 5_120_000),
                sample(1_240, 18_356, 5_240_400),
            ],
        };
        let encoded = encode_piezo_batch(&batch)?;
        assert_eq!(encoded.len(), 24 + 3 * 12);
        let decoded = decode_piezo_batch(&encoded)?;
        assert_eq!(decoded.samples.len(), 3);
        let [first, second, third] = decoded.samples.as_slice() else {
            return Err(test_error("expected three decoded piezo samples"));
        };
        assert_eq!(Some(first), batch.samples.first());
        assert_eq!(second.device_us, 1_120);
        assert_eq!(second.raw, 401);
        assert_eq!(third.raw, 18_356);
        assert_eq!(third.host_mono_ns, 5_240_000);
        Ok(())
    }

    #[test]
    fn piezo_empty_batch_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let encoded = encode_piezo_batch(&PiezoBatch {
            samples: Vec::new(),
        })?;
        assert_eq!(encoded.len(), 24);
        assert!(decode_piezo_batch(&encoded)?.samples.is_empty());
        Ok(())
    }

    #[test]
    fn piezo_encode_rejects_regressing_timestamps() {
        let batch = PiezoBatch {
            samples: vec![sample(200, 1, 300), sample(100, 2, 400)],
        };
        assert_eq!(
            encode_piezo_batch(&batch),
            Err(PiezoCodecError::TimestampsRegress)
        );
    }

    #[test]
    fn monotonic_validated_samples_preserve_order() -> Result<(), Box<dyn std::error::Error>> {
        let samples = [sample(100, 1, 200), sample(100, 2, 200)];
        let validated = MonotonicPiezoSamples::new(&samples)?;
        assert_eq!(validated.len(), 2);
        assert!(!validated.is_empty());
        assert_eq!(validated.first(), samples.first());
        assert_eq!(validated.as_slice(), &samples);
        Ok(())
    }

    #[test]
    fn piezo_decode_rejects_truncated_and_reserved_payloads(
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            decode_piezo_batch(&[0u8; 10]),
            Err(PiezoCodecError::TruncatedHeader)
        );
        let mut encoded = encode_piezo_batch(&PiezoBatch {
            samples: vec![sample(10, 20, 30_000)],
        })?;
        encoded.truncate(encoded.len().saturating_sub(1));
        assert_eq!(
            decode_piezo_batch(&encoded),
            Err(PiezoCodecError::LengthMismatch)
        );
        let mut reserved = encode_piezo_batch(&PiezoBatch {
            samples: vec![sample(10, 20, 30_000)],
        })?;
        let reserved_byte = reserved
            .get_mut(30)
            .ok_or_else(|| test_error("encoded piezo record missing reserved field"))?;
        *reserved_byte = 1;
        assert_eq!(
            decode_piezo_batch(&reserved),
            Err(PiezoCodecError::ReservedFieldNonZero)
        );
        Ok(())
    }
}
