use std::{
    error::Error,
    fmt::{Display, Formatter},
    mem::size_of,
};

use crate::mcap_contract;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum LvdtChannel {
    One = 1,
    Two = 2,
    Three = 3,
    Four = 4,
}

impl LvdtChannel {
    pub const ALL: [Self; 4] = [Self::One, Self::Two, Self::Three, Self::Four];

    pub const fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|channel| channel.code() == code)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::One => "CH1",
            Self::Two => "CH2",
            Self::Three => "CH3",
            Self::Four => "CH4",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LvdtSample {
    pub host_mono_ns: u64,
    pub voltage_v: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LvdtReplaySample {
    pub sensor_time_us: u64,
    pub voltage_v: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LvdtBatch {
    pub channel: LvdtChannel,
    pub samples: Vec<LvdtSample>,
}

impl LvdtBatch {
    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(
            self.samples
                .capacity()
                .saturating_mul(size_of::<LvdtSample>()),
        )
    }

    pub fn validate(&self) -> Result<(), LvdtCodecError> {
        let mut previous_host_mono_ns = None;
        for (index, sample) in self.samples.iter().enumerate() {
            if !sample.voltage_v.is_finite() {
                return Err(LvdtCodecError::NonFiniteVoltage { index });
            }
            if previous_host_mono_ns.is_some_and(|previous| sample.host_mono_ns < previous) {
                return Err(LvdtCodecError::TimestampsRegress);
            }
            previous_host_mono_ns = Some(sample.host_mono_ns);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LvdtCodecError {
    SampleCountExceedsU32(usize),
    TimestampsRegress,
    TruncatedHeader,
    InvalidMagic,
    InvalidChannel {
        code: u8,
    },
    NonZeroReserved,
    LengthOverflow,
    LengthMismatch {
        declared: u32,
        expected_bytes: usize,
        actual_bytes: usize,
    },
    NonFiniteVoltage {
        index: usize,
    },
}

impl Display for LvdtCodecError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SampleCountExceedsU32(count) => {
                write!(formatter, "LVDT batch count {count} exceeds uint32")
            }
            Self::TimestampsRegress => {
                formatter.write_str("LVDT sample host timestamps regress within batch")
            }
            Self::TruncatedHeader => {
                formatter.write_str("LVDT payload is shorter than the LVD1 header")
            }
            Self::InvalidMagic => formatter.write_str("LVDT payload magic is not LVD1"),
            Self::InvalidChannel { code } => {
                write!(formatter, "LVDT channel code {code} is outside CH1..CH4")
            }
            Self::NonZeroReserved => formatter.write_str("LVDT header reserved bytes must be zero"),
            Self::LengthOverflow => formatter.write_str("LVDT payload length overflows"),
            Self::LengthMismatch {
                declared,
                expected_bytes,
                actual_bytes,
            } => write!(
                formatter,
                "LVDT batch declares {declared} samples ({expected_bytes} bytes) but payload has {actual_bytes} bytes"
            ),
            Self::NonFiniteVoltage { index } => {
                write!(formatter, "LVDT sample {index} voltage is not finite")
            }
        }
    }
}

impl Error for LvdtCodecError {}

pub fn encode_lvdt_batch(batch: &LvdtBatch) -> Result<Vec<u8>, LvdtCodecError> {
    batch.validate()?;
    let Ok(count) = u32::try_from(batch.samples.len()) else {
        return Err(LvdtCodecError::SampleCountExceedsU32(batch.samples.len()));
    };
    let mut encoded = Vec::with_capacity(
        mcap_contract::LVDT_HEADER_BYTES.saturating_add(
            batch
                .samples
                .len()
                .saturating_mul(mcap_contract::LVDT_RECORD_BYTES),
        ),
    );
    encoded.extend_from_slice(b"LVD1");
    encoded.push(batch.channel.code());
    encoded.extend_from_slice(&[0_u8; 3]);
    encoded.extend_from_slice(&count.to_le_bytes());
    for sample in &batch.samples {
        encoded.extend_from_slice(&sample.host_mono_ns.to_le_bytes());
        encoded.extend_from_slice(&sample.voltage_v.to_le_bytes());
    }
    Ok(encoded)
}

fn read_array<const N: usize>(
    data: &[u8],
    offset: usize,
    error: LvdtCodecError,
) -> Result<[u8; N], LvdtCodecError> {
    let end = offset.checked_add(N).ok_or(error)?;
    let slice = data.get(offset..end).ok_or(error)?;
    match <[u8; N]>::try_from(slice) {
        Ok(bytes) => Ok(bytes),
        Err(_) => Err(error),
    }
}

pub fn decode_lvdt_batch(data: &[u8]) -> Result<LvdtBatch, LvdtCodecError> {
    if data.len() < mcap_contract::LVDT_HEADER_BYTES {
        return Err(LvdtCodecError::TruncatedHeader);
    }
    if data.get(..4) != Some(b"LVD1".as_slice()) {
        return Err(LvdtCodecError::InvalidMagic);
    }
    let channel_code = data
        .get(4)
        .copied()
        .ok_or(LvdtCodecError::TruncatedHeader)?;
    let channel = LvdtChannel::from_code(channel_code)
        .ok_or(LvdtCodecError::InvalidChannel { code: channel_code })?;
    let reserved = data.get(5..8).ok_or(LvdtCodecError::TruncatedHeader)?;
    if reserved.iter().any(|byte| *byte != 0) {
        return Err(LvdtCodecError::NonZeroReserved);
    }
    let count = u32::from_le_bytes(read_array::<4>(data, 8, LvdtCodecError::TruncatedHeader)?);
    let Ok(count_usize) = usize::try_from(count) else {
        return Err(LvdtCodecError::LengthOverflow);
    };
    let records_len = count_usize
        .checked_mul(mcap_contract::LVDT_RECORD_BYTES)
        .ok_or(LvdtCodecError::LengthOverflow)?;
    let expected_bytes = mcap_contract::LVDT_HEADER_BYTES
        .checked_add(records_len)
        .ok_or(LvdtCodecError::LengthOverflow)?;
    if data.len() != expected_bytes {
        return Err(LvdtCodecError::LengthMismatch {
            declared: count,
            expected_bytes,
            actual_bytes: data.len(),
        });
    }
    let mut samples = Vec::with_capacity(count_usize);
    let mut previous_host_mono_ns = None;
    for index in 0..count_usize {
        let offset = index
            .checked_mul(mcap_contract::LVDT_RECORD_BYTES)
            .and_then(|offset| mcap_contract::LVDT_HEADER_BYTES.checked_add(offset))
            .ok_or(LvdtCodecError::LengthOverflow)?;
        let record = data
            .get(offset..offset.saturating_add(mcap_contract::LVDT_RECORD_BYTES))
            .ok_or(LvdtCodecError::LengthOverflow)?;
        let host_mono_ns =
            u64::from_le_bytes(read_array::<8>(record, 0, LvdtCodecError::LengthOverflow)?);
        let voltage_v =
            f64::from_le_bytes(read_array::<8>(record, 8, LvdtCodecError::LengthOverflow)?);
        if !voltage_v.is_finite() {
            return Err(LvdtCodecError::NonFiniteVoltage { index });
        }
        if previous_host_mono_ns.is_some_and(|previous| host_mono_ns < previous) {
            return Err(LvdtCodecError::TimestampsRegress);
        }
        previous_host_mono_ns = Some(host_mono_ns);
        samples.push(LvdtSample {
            host_mono_ns,
            voltage_v,
        });
    }
    Ok(LvdtBatch { channel, samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(host_mono_ns: u64, voltage_v: f64) -> LvdtSample {
        LvdtSample {
            host_mono_ns,
            voltage_v,
        }
    }

    #[test]
    fn lvdt_batch_round_trips_and_preserves_channel_and_voltage_bits()
    -> Result<(), Box<dyn std::error::Error>> {
        let batch = LvdtBatch {
            channel: LvdtChannel::Three,
            samples: vec![
                sample(1_000, -0.125),
                sample(1_500, 0.375),
                sample(1_500, 0.5),
            ],
        };
        let encoded = encode_lvdt_batch(&batch)?;
        assert_eq!(
            encoded.len(),
            mcap_contract::LVDT_HEADER_BYTES + 3 * mcap_contract::LVDT_RECORD_BYTES
        );
        let decoded = decode_lvdt_batch(&encoded)?;
        assert_eq!(decoded, batch);
        assert_eq!(decoded.channel, LvdtChannel::Three);
        Ok(())
    }

    #[test]
    fn lvdt_codec_rejects_bad_header_bounds_and_non_monotonic_samples() {
        assert!(matches!(
            decode_lvdt_batch(&[0_u8; 11]),
            Err(LvdtCodecError::TruncatedHeader)
        ));
        let mut bad_magic = encode_lvdt_batch(&LvdtBatch {
            channel: LvdtChannel::One,
            samples: Vec::new(),
        })
        .unwrap_or_default();
        if let Some(byte) = bad_magic.first_mut() {
            *byte = b'X';
        }
        assert!(matches!(
            decode_lvdt_batch(&bad_magic),
            Err(LvdtCodecError::InvalidMagic)
        ));

        let valid = encode_lvdt_batch(&LvdtBatch {
            channel: LvdtChannel::Three,
            samples: vec![sample(10, 1.0), sample(20, 2.0)],
        })
        .unwrap_or_default();
        let mut bad_channel = valid.clone();
        if let Some(byte) = bad_channel.get_mut(4) {
            *byte = 9;
        }
        assert!(matches!(
            decode_lvdt_batch(&bad_channel),
            Err(LvdtCodecError::InvalidChannel { code: 9 })
        ));
        let mut bad_reserved = valid.clone();
        if let Some(byte) = bad_reserved.get_mut(5) {
            *byte = 1;
        }
        assert!(matches!(
            decode_lvdt_batch(&bad_reserved),
            Err(LvdtCodecError::NonZeroReserved)
        ));
        let mut bad_length = valid.clone();
        bad_length.pop();
        assert!(matches!(
            decode_lvdt_batch(&bad_length),
            Err(LvdtCodecError::LengthMismatch {
                declared: 2,
                expected_bytes: 44,
                actual_bytes: 43
            })
        ));

        let regressing = LvdtBatch {
            channel: LvdtChannel::Three,
            samples: vec![sample(20, 1.0), sample(10, 2.0)],
        };
        assert!(matches!(
            encode_lvdt_batch(&regressing),
            Err(LvdtCodecError::TimestampsRegress)
        ));
        let non_finite = LvdtBatch {
            channel: LvdtChannel::Three,
            samples: vec![sample(10, f64::NAN)],
        };
        assert!(matches!(
            encode_lvdt_batch(&non_finite),
            Err(LvdtCodecError::NonFiniteVoltage { index: 0 })
        ));
    }
}
