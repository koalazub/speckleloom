use std::sync::LazyLock;

static CRC32_TABLE: LazyLock<[u32; 256]> = LazyLock::new(build_crc32_table);

fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    for (index, slot) in table.iter_mut().enumerate() {
        let mut value = index as u32;
        for _ in 0..8 {
            value = if value & 1 != 0 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
        }
        *slot = value;
    }
    table
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Crc32 {
    state: u32,
}

impl Crc32 {
    pub(crate) fn new() -> Self {
        Self { state: u32::MAX }
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        let mut state = self.state;
        for byte in bytes {
            let index = ((state ^ u32::from(*byte)) & 0xFF) as usize;
            let entry = match CRC32_TABLE.get(index).copied() {
                Some(entry) => entry,
                None => crc32_step(byte, state),
            };
            state = entry ^ (state >> 8);
        }
        self.state = state;
    }

    pub(crate) fn finish(self) -> u32 {
        !self.state
    }
}

fn crc32_step(byte: &u8, state: u32) -> u32 {
    let mut value = state ^ u32::from(*byte);
    for _ in 0..8 {
        value = if value & 1 != 0 {
            0xEDB8_8320 ^ (value >> 1)
        } else {
            value >> 1
        };
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_standard_reference_vector() {
        let mut crc = Crc32::new();
        crc.update(b"123456789");
        assert_eq!(crc.finish(), 0xCBF4_3926);
    }
}
