use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlWriteFault {
    Oversized { bytes: usize, limit: usize },
    Busy { queued_bytes: usize },
    Closed,
    BrokenPipe,
    TimedOut,
    WriteZero,
    QueueFull { queued_bytes: usize, limit: usize },
}

impl ControlWriteFault {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Oversized { .. } => "oversized",
            Self::Busy { .. } => "busy",
            Self::Closed => "closed",
            Self::BrokenPipe => "broken_pipe",
            Self::TimedOut => "timed_out",
            Self::WriteZero => "write_zero",
            Self::QueueFull { .. } => "queue_full",
        }
    }
}

impl fmt::Display for ControlWriteFault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oversized { bytes, limit } => {
                write!(formatter, "control packet of {bytes} bytes exceeds {limit}")
            }
            Self::Busy { queued_bytes } => {
                write!(
                    formatter,
                    "control pipe already owns {queued_bytes} queued bytes"
                )
            }
            Self::Closed => formatter.write_str("control pipe is closed"),
            Self::BrokenPipe => formatter.write_str("control reader disconnected"),
            Self::TimedOut => formatter.write_str("control packet delivery timed out"),
            Self::WriteZero => formatter.write_str("control pipe stopped accepting bytes"),
            Self::QueueFull {
                queued_bytes,
                limit,
            } => {
                write!(
                    formatter,
                    "control queue of {queued_bytes} bytes exceeds {limit}"
                )
            }
        }
    }
}

impl std::error::Error for ControlWriteFault {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteProgress {
    Complete { written: usize },
    Partial { written: usize, remaining: usize },
    WouldBlock { remaining: usize },
}

#[derive(Clone, Debug)]
pub struct ControlPipeCore {
    pending: Vec<u8>,
    offset: usize,
    closed: bool,
    peer_closed: bool,
    timeout_ns: u64,
    max_packet_bytes: usize,
    max_queue_bytes: usize,
    deadline_ns: Option<u64>,
    total_written: u64,
    completed_packets: u64,
}

impl ControlPipeCore {
    pub fn new(timeout_ns: u64, max_packet_bytes: usize, max_queue_bytes: usize) -> Self {
        Self {
            pending: Vec::new(),
            offset: 0,
            closed: false,
            peer_closed: false,
            timeout_ns,
            max_packet_bytes,
            max_queue_bytes,
            deadline_ns: None,
            total_written: 0,
            completed_packets: 0,
        }
    }

    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    pub const fn deadline_ns(&self) -> Option<u64> {
        self.deadline_ns
    }

    pub fn queued_bytes(&self) -> usize {
        self.pending.len().saturating_sub(self.offset)
    }

    pub fn remaining_bytes(&self) -> &[u8] {
        match self.pending.get(self.offset..) {
            Some(bytes) => bytes,
            None => &[],
        }
    }

    pub fn set_timeout_ns(&mut self, timeout_ns: u64) {
        self.timeout_ns = timeout_ns;
    }

    pub fn close(&mut self) {
        self.closed = true;
        self.pending.clear();
        self.offset = 0;
        self.deadline_ns = None;
    }

    pub const fn total_written(&self) -> u64 {
        self.total_written
    }

    pub const fn completed_packets(&self) -> u64 {
        self.completed_packets
    }

    pub fn enqueue(&mut self, packet: &[u8], now_ns: u64) -> Result<(), ControlWriteFault> {
        if self.closed {
            return Err(ControlWriteFault::Closed);
        }
        if self.peer_closed {
            self.closed = true;
            return Err(ControlWriteFault::BrokenPipe);
        }
        if packet.len() > self.max_packet_bytes {
            return Err(ControlWriteFault::Oversized {
                bytes: packet.len(),
                limit: self.max_packet_bytes,
            });
        }
        let queued = self.queued_bytes();
        if queued != 0 {
            return Err(ControlWriteFault::Busy {
                queued_bytes: queued,
            });
        }
        if packet.len() > self.max_queue_bytes {
            return Err(ControlWriteFault::QueueFull {
                queued_bytes: packet.len(),
                limit: self.max_queue_bytes,
            });
        }
        self.pending.clear();
        self.pending.extend_from_slice(packet);
        self.offset = 0;
        self.deadline_ns = now_ns.checked_add(self.timeout_ns);
        Ok(())
    }

    pub fn peer_closed(&mut self) {
        self.peer_closed = true;
    }

    pub fn poll_write(
        &mut self,
        capacity: usize,
        now_ns: u64,
    ) -> Result<WriteProgress, ControlWriteFault> {
        if self.closed {
            return Err(ControlWriteFault::Closed);
        }
        if self.peer_closed {
            self.closed = true;
            self.pending.clear();
            self.offset = 0;
            return Err(ControlWriteFault::BrokenPipe);
        }
        let remaining = self.queued_bytes();
        if remaining == 0 {
            return Ok(WriteProgress::Complete { written: 0 });
        }
        if self.deadline_ns.is_some_and(|deadline| now_ns >= deadline) {
            self.closed = true;
            self.pending.clear();
            self.offset = 0;
            return Err(ControlWriteFault::TimedOut);
        }
        if capacity == 0 {
            return Ok(WriteProgress::WouldBlock { remaining });
        }
        let written = capacity.min(remaining);
        self.offset += written;
        self.total_written = self.total_written.saturating_add(written as u64);
        let left = remaining - written;
        if left == 0 {
            self.pending.clear();
            self.offset = 0;
            self.deadline_ns = None;
            self.completed_packets = self.completed_packets.saturating_add(1);
            Ok(WriteProgress::Complete { written })
        } else {
            Ok(WriteProgress::Partial {
                written,
                remaining: left,
            })
        }
    }

    pub fn fail_write_zero(&mut self) -> ControlWriteFault {
        self.closed = true;
        self.pending.clear();
        self.offset = 0;
        ControlWriteFault::WriteZero
    }
}
