use crate::TICKS_PERIOD_US;

pub fn parse_sample_line(line: &str) -> Option<(u32, u16)> {
    let mut parts = line.trim().split(',');
    let ticks = parts.next()?.parse::<u32>().ok()?;
    let raw = parts.next()?.parse::<u16>().ok()?;
    if parts.next().is_some() || u64::from(ticks) >= TICKS_PERIOD_US {
        return None;
    }
    Some((ticks, raw))
}

#[derive(Default)]
pub struct TickUnwrapper {
    offset: u64,
    previous: Option<u32>,
    last_output: u64,
}

impl TickUnwrapper {
    pub fn push(&mut self, ticks_us: u32) -> u64 {
        let ticks = u64::from(ticks_us);
        if let Some(previous) = self.previous
            && ticks_us < previous
            && u64::from(previous - ticks_us) > TICKS_PERIOD_US / 2
        {
            self.offset = self.offset.saturating_add(TICKS_PERIOD_US);
        }
        self.previous = Some(ticks_us);
        let output = self.offset.saturating_add(ticks).max(self.last_output);
        self.last_output = output;
        output
    }
}

const MAX_LINE_BYTES: usize = 512;

#[derive(Default)]
pub(crate) struct LineBuffer {
    pending: Vec<u8>,
    lines: Vec<Vec<u8>>,
    overflowing: bool,
}

impl LineBuffer {
    pub(crate) fn push(&mut self, chunk: &[u8]) {
        for byte in chunk {
            if *byte == b'\n' {
                if !self.overflowing {
                    self.lines.push(std::mem::take(&mut self.pending));
                } else {
                    self.pending.clear();
                    self.overflowing = false;
                }
            } else if !self.overflowing {
                if self.pending.len() < MAX_LINE_BYTES {
                    self.pending.push(*byte);
                } else {
                    self.pending.clear();
                    self.overflowing = true;
                }
            }
        }
    }

    pub(crate) fn take_lines(&mut self) -> Vec<String> {
        self.lines
            .drain(..)
            .map(|raw| String::from_utf8_lossy(&raw).trim_end().to_string())
            .collect()
    }
}
