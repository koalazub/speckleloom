use std::fmt;
use std::io;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ParityDrift {
    pub(crate) field: &'static str,
    detail: String,
}

impl fmt::Display for ParityDrift {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("parity drift in ")?;
        formatter.write_str(self.field)?;
        formatter.write_str(": ")?;
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for ParityDrift {}

pub(crate) fn check_parity_bytes(
    field: &'static str,
    simulated: &[u8],
    expected: &[u8],
) -> Result<(), ParityDrift> {
    if simulated == expected {
        return Ok(());
    }
    let mismatch = match simulated
        .iter()
        .zip(expected)
        .position(|(left, right)| left != right)
    {
        Some(mismatch) => mismatch,
        None => simulated.len().min(expected.len()),
    };
    Err(ParityDrift {
        field,
        detail: format!(
            "byte mismatch at offset {mismatch}: simulated_bytes={} expected_bytes={}",
            simulated.len(),
            expected.len()
        ),
    })
}

pub(crate) fn check_parity_u64(
    field: &'static str,
    simulated: u64,
    expected: u64,
) -> Result<(), ParityDrift> {
    if simulated == expected {
        return Ok(());
    }
    Err(ParityDrift {
        field,
        detail: format!("simulated={simulated} expected={expected}"),
    })
}

pub(crate) fn xor_byte(
    bytes: &mut [u8],
    offset: usize,
    mask: u8,
) -> Result<(), Box<dyn std::error::Error>> {
    let byte = bytes
        .get_mut(offset)
        .ok_or_else(|| io::Error::other(format!("byte offset {offset} is absent")))?;
    *byte ^= mask;
    Ok(())
}
