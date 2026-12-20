use std::{collections::VecDeque, fmt, time::Duration};

use super::time::ReplayTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputLimits {
    pub control_count_limit: usize,
    pub control_byte_limit: usize,
    pub stall_timeout: Duration,
    pub drain_timeout: Duration,
}

impl Default for OutputLimits {
    fn default() -> Self {
        Self {
            control_count_limit: 64,
            control_byte_limit: 1024 * 1024,
            stall_timeout: Duration::from_secs(3),
            drain_timeout: Duration::from_secs(1),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputError {
    Failed(String),
    Closed,
    ControlQueueFull,
    ControlByteLimitExceeded,
}

impl fmt::Display for OutputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(message) => formatter.write_str(message),
            Self::Closed => formatter.write_str("protocol output is closed"),
            Self::ControlQueueFull => formatter.write_str("protocol control output queue is full"),
            Self::ControlByteLimitExceeded => {
                formatter.write_str("protocol control output byte limit exceeded")
            }
        }
    }
}

impl std::error::Error for OutputError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputPacketKind {
    Control,
    Frame,
    Piezo,
    Lvdt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputPacket {
    pub kind: OutputPacketKind,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub struct OutputQueue {
    limits: OutputLimits,
    control: VecDeque<Vec<u8>>,
    control_bytes: usize,
    peak_control_count: usize,
    peak_control_bytes: usize,
    frame: Option<Vec<u8>>,
    piezo: Option<Vec<u8>>,
    lvdt: Option<Vec<u8>>,
    closed: bool,
    failed: Option<String>,
    dropped_frames: u64,
    drain_deadline: Option<ReplayTime>,
}

impl OutputQueue {
    pub fn new(limits: OutputLimits) -> Self {
        Self {
            limits,
            control: VecDeque::new(),
            control_bytes: 0,
            peak_control_count: 0,
            peak_control_bytes: 0,
            frame: None,
            piezo: None,
            lvdt: None,
            closed: false,
            failed: None,
            dropped_frames: 0,
            drain_deadline: None,
        }
    }

    pub fn limits(&self) -> OutputLimits {
        self.limits
    }

    pub fn enqueue_control(&mut self, packet: Vec<u8>) -> Result<(), OutputError> {
        if let Some(error) = &self.failed {
            return Err(OutputError::Failed(error.clone()));
        }
        if self.closed {
            return Err(OutputError::Closed);
        }
        if self.control.len() >= self.limits.control_count_limit {
            return Err(OutputError::ControlQueueFull);
        }
        if self.control_bytes.saturating_add(packet.len()) > self.limits.control_byte_limit {
            return Err(OutputError::ControlByteLimitExceeded);
        }
        self.control_bytes = self.control_bytes.saturating_add(packet.len());
        self.control.push_back(packet);
        self.peak_control_count = self.peak_control_count.max(self.control.len());
        self.peak_control_bytes = self.peak_control_bytes.max(self.control_bytes);
        Ok(())
    }

    pub fn offer_frame(&mut self, packet: Vec<u8>) -> Result<(), OutputError> {
        if let Some(error) = &self.failed {
            return Err(OutputError::Failed(error.clone()));
        }
        if self.closed {
            return Err(OutputError::Closed);
        }
        if self.frame.is_some() {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
        }
        self.frame = Some(packet);
        Ok(())
    }

    pub fn offer_piezo(&mut self, packet: Vec<u8>) -> Result<(), OutputError> {
        if let Some(error) = &self.failed {
            return Err(OutputError::Failed(error.clone()));
        }
        if self.closed {
            return Err(OutputError::Closed);
        }
        self.piezo = Some(packet);
        Ok(())
    }

    pub fn offer_lvdt(&mut self, packet: Vec<u8>) -> Result<(), OutputError> {
        if let Some(error) = &self.failed {
            return Err(OutputError::Failed(error.clone()));
        }
        if self.closed {
            return Err(OutputError::Closed);
        }
        self.lvdt = Some(packet);
        Ok(())
    }

    pub fn discard_frame(&mut self) {
        if self.frame.take().is_some() {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
        }
    }

    pub fn close(&mut self, now: ReplayTime) {
        self.closed = true;
        self.drain_deadline
            .get_or_insert_with(|| now.saturating_add(self.limits.drain_timeout));
    }

    pub fn next_packet(&mut self) -> Option<OutputPacket> {
        if let Some(packet) = self.control.pop_front() {
            self.control_bytes = self.control_bytes.saturating_sub(packet.len());
            return Some(OutputPacket {
                kind: OutputPacketKind::Control,
                bytes: packet,
            });
        }
        if let Some(packet) = self.frame.take() {
            return Some(OutputPacket {
                kind: OutputPacketKind::Frame,
                bytes: packet,
            });
        }
        if let Some(packet) = self.piezo.take() {
            return Some(OutputPacket {
                kind: OutputPacketKind::Piezo,
                bytes: packet,
            });
        }
        if let Some(packet) = self.lvdt.take() {
            return Some(OutputPacket {
                kind: OutputPacketKind::Lvdt,
                bytes: packet,
            });
        }
        None
    }

    pub fn record_failure(&mut self, failure: String) -> String {
        let recorded = self.failed.get_or_insert(failure).clone();
        self.closed = true;
        self.control.clear();
        self.control_bytes = 0;
        self.frame = None;
        self.piezo = None;
        self.lvdt = None;
        recorded
    }

    pub fn append_failure_note(&mut self, recorded: String, note: &str) {
        let failure = self.failed.get_or_insert(recorded);
        failure.push_str("; worker notification failed: ");
        failure.push_str(note);
    }

    pub fn write_deadline(&self, initial: ReplayTime) -> ReplayTime {
        self.drain_deadline
            .map_or(initial, |deadline| initial.min(deadline))
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn is_empty(&self) -> bool {
        self.control.is_empty()
            && self.frame.is_none()
            && self.piezo.is_none()
            && self.lvdt.is_none()
    }

    pub fn queued_control_count(&self) -> usize {
        self.control.len()
    }

    pub fn queued_control_bytes(&self) -> usize {
        self.control_bytes
    }

    pub fn peak_control_count(&self) -> usize {
        self.peak_control_count
    }

    pub fn peak_control_bytes(&self) -> usize {
        self.peak_control_bytes
    }

    pub fn has_frame(&self) -> bool {
        self.frame.is_some()
    }

    pub fn has_piezo(&self) -> bool {
        self.piezo.is_some()
    }

    pub fn has_lvdt(&self) -> bool {
        self.lvdt.is_some()
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }

    pub fn failed(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    pub fn drain_deadline(&self) -> Option<ReplayTime> {
        self.drain_deadline
    }
}
