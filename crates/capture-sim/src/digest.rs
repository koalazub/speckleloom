use std::fmt;

use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConfigHash([u8; 32]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TraceHash([u8; 32]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OutputHash([u8; 32]);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HashError {
    InvalidLength { expected: usize, actual: usize },
    InvalidDigit { index: usize, byte: u8 },
}

impl fmt::Display for HashError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength { expected, actual } => {
                write!(
                    formatter,
                    "expected {expected} hexadecimal characters, got {actual}"
                )
            }
            Self::InvalidDigit { index, byte } => {
                write!(
                    formatter,
                    "invalid hexadecimal digit 0x{byte:02x} at index {index}"
                )
            }
        }
    }
}

impl std::error::Error for HashError {}

pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(bytes);
    let mut output = [0u8; 32];
    output.copy_from_slice(&digest);
    output
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_hex(input: &str) -> Result<[u8; 32], HashError> {
    let bytes = input.as_bytes();
    if bytes.len() != 64 {
        return Err(HashError::InvalidLength {
            expected: 64,
            actual: bytes.len(),
        });
    }
    let mut output = [0u8; 32];
    for (index, slot) in output.iter_mut().enumerate() {
        let high_index = index * 2;
        let low_index = high_index + 1;
        let high = hex_value(bytes[high_index]).ok_or(HashError::InvalidDigit {
            index: high_index,
            byte: bytes[high_index],
        })?;
        let low = hex_value(bytes[low_index]).ok_or(HashError::InvalidDigit {
            index: low_index,
            byte: bytes[low_index],
        })?;
        *slot = (high << 4) | low;
    }
    Ok(output)
}

macro_rules! hash_newtype {
    ($name:ident) => {
        impl $name {
            pub(crate) fn from_bytes(bytes: [u8; 32]) -> Self {
                Self(bytes)
            }

            pub fn to_hex(self) -> String {
                encode_hex(&self.0)
            }

            pub fn from_hex(input: &str) -> Result<Self, HashError> {
                decode_hex(input).map(Self)
            }

            pub fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }
        }
    };
}

hash_newtype!(ConfigHash);
hash_newtype!(TraceHash);
hash_newtype!(OutputHash);
