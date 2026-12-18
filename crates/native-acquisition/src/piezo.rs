use std::io;
use std::time::Duration;

use native_stream_types::{PiezoBatch, PiezoSample};

use crate::time::MonoTime;

pub const TICKS_PERIOD_US: u64 = 1 << 30;
pub const BATCH_CAPACITY: usize = 1024;
pub const BATCH_MAX_AGE: Duration = Duration::from_millis(50);
pub const CHANNEL_CAPACITY: usize = 128;
pub const READY_TIMEOUT: Duration = Duration::from_secs(3);
pub const READ_TIMEOUT: Duration = Duration::from_millis(100);
pub const READ_BUFFER_BYTES: usize = 8192;
pub const RECYCLE_CAPACITY: usize = 4;

pub trait PiezoLink {
    fn read(&mut self, buffer: &mut [u8], timeout: Duration) -> io::Result<usize>;
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
}

pub trait ReaderClock {
    fn now(&self) -> MonoTime;
}

pub trait ReaderWaiter {
    fn wait(&self, duration: Duration);
}

pub struct SystemReaderClock {
    origin: std::time::Instant,
}

impl Default for SystemReaderClock {
    fn default() -> Self {
        Self {
            origin: std::time::Instant::now(),
        }
    }
}

impl ReaderClock for SystemReaderClock {
    fn now(&self) -> MonoTime {
        match u64::try_from(self.origin.elapsed().as_nanos()) {
            Ok(nanoseconds) => MonoTime::from_nanoseconds(nanoseconds),
            Err(_overflow) => MonoTime::from_nanoseconds(u64::MAX),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiezoPhase {
    Absent,
    Connecting { port: String },
    Streaming { port: String },
    Failed { port: String, message: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiezoTransitionError {
    InvalidTransition { from: String, to: String },
}

impl std::fmt::Display for PiezoTransitionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTransition { from, to } => {
                write!(
                    formatter,
                    "invalid piezo phase transition from {from} to {to}"
                )
            }
        }
    }
}

impl std::error::Error for PiezoTransitionError {}

impl PiezoPhase {
    pub fn transition(&mut self, next: Self) -> Result<(), PiezoTransitionError> {
        let allowed = matches!(
            (&*self, &next),
            (Self::Absent, Self::Connecting { .. })
                | (Self::Connecting { .. }, Self::Streaming { .. })
                | (
                    Self::Absent | Self::Connecting { .. } | Self::Streaming { .. },
                    Self::Failed { .. }
                )
                | (_, Self::Absent)
                | (Self::Failed { .. }, Self::Connecting { .. })
        );
        if allowed {
            *self = next;
            Ok(())
        } else {
            Err(PiezoTransitionError::InvalidTransition {
                from: format!("{self:?}"),
                to: format!("{next:?}"),
            })
        }
    }
}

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
        if let Some(previous) = self.previous
            && ticks_us < previous
            && u64::from(previous - ticks_us) > TICKS_PERIOD_US / 2
        {
            self.offset = self.offset.saturating_add(TICKS_PERIOD_US);
        }
        self.previous = Some(ticks_us);
        let output = self
            .offset
            .saturating_add(u64::from(ticks_us))
            .max(self.last_output);
        self.last_output = output;
        output
    }
}

#[derive(Default)]
pub struct LineBuffer {
    pending: Vec<u8>,
    lines: Vec<Vec<u8>>,
    overflowing: bool,
}

impl LineBuffer {
    pub fn push(&mut self, chunk: &[u8]) {
        for byte in chunk {
            if *byte == b'\n' {
                if !self.overflowing {
                    self.lines.push(std::mem::take(&mut self.pending));
                } else {
                    self.pending.clear();
                    self.overflowing = false;
                }
            } else if !self.overflowing {
                if self.pending.len() < 512 {
                    self.pending.push(*byte);
                } else {
                    self.pending.clear();
                    self.overflowing = true;
                }
            }
        }
    }

    pub fn take_lines(&mut self) -> Vec<String> {
        self.lines
            .drain(..)
            .map(|raw| String::from_utf8_lossy(&raw).trim_end().to_string())
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiezoCoreError {
    pub message: String,
}

impl std::fmt::Display for PiezoCoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PiezoCoreError {}

pub struct BatchBuffers {
    ready: Vec<PiezoSample>,
    recycled: Vec<Vec<PiezoSample>>,
}

impl Default for BatchBuffers {
    fn default() -> Self {
        Self::new()
    }
}

impl BatchBuffers {
    pub fn new() -> Self {
        Self {
            ready: Vec::with_capacity(BATCH_CAPACITY),
            recycled: Vec::with_capacity(RECYCLE_CAPACITY),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.ready.is_empty()
    }

    pub fn len(&self) -> usize {
        self.ready.len()
    }

    fn acquire_buffer(&mut self) -> Vec<PiezoSample> {
        if let Some(mut buffer) = self.recycled.pop() {
            buffer.clear();
            if buffer.capacity() == BATCH_CAPACITY {
                return buffer;
            }
        }
        Vec::with_capacity(BATCH_CAPACITY)
    }

    pub fn push(&mut self, sample: PiezoSample) {
        if self.ready.capacity() == 0 {
            self.ready = self.acquire_buffer();
        }
        self.ready.push(sample);
    }

    pub fn recycle_samples(&mut self, mut samples: Vec<PiezoSample>) {
        samples.clear();
        if samples.capacity() == BATCH_CAPACITY && self.recycled.len() < RECYCLE_CAPACITY {
            self.recycled.push(samples);
        }
    }

    pub fn take_batch(&mut self) -> Option<PiezoBatch> {
        if self.ready.is_empty() {
            return None;
        }
        Some(PiezoBatch {
            samples: std::mem::take(&mut self.ready),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PiezoStepOutput {
    None,
    Batch(PiezoBatch),
    Done(PiezoPhase),
    Failed(PiezoCoreError),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiezoStep {
    pub output: PiezoStepOutput,
    pub wait: Option<Duration>,
}

impl PiezoStep {
    fn idle(wait: Option<Duration>) -> Self {
        Self {
            output: PiezoStepOutput::None,
            wait,
        }
    }

    fn failed(error: PiezoCoreError) -> Self {
        Self {
            output: PiezoStepOutput::Failed(error),
            wait: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Idle,
    Handshake,
    Streaming,
    Stopped,
}

pub struct PiezoMachine {
    phase: PiezoPhase,
    port: Option<String>,
    stop_requested: bool,
    stage: Stage,
    deadline: MonoTime,
    batch_started: MonoTime,
    lines: LineBuffer,
    unwrapper: TickUnwrapper,
    buffers: BatchBuffers,
    handshake_written: bool,
    handshake_ready: bool,
    failed: Option<PiezoCoreError>,
    ready_backoff: Duration,
    zero_backoff: Duration,
}

impl Default for PiezoMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl PiezoMachine {
    pub fn new() -> Self {
        Self {
            phase: PiezoPhase::Absent,
            port: None,
            stop_requested: false,
            stage: Stage::Idle,
            deadline: MonoTime::ZERO,
            batch_started: MonoTime::ZERO,
            lines: LineBuffer::default(),
            unwrapper: TickUnwrapper::default(),
            buffers: BatchBuffers::new(),
            handshake_written: false,
            handshake_ready: false,
            failed: None,
            ready_backoff: Duration::from_millis(1),
            zero_backoff: Duration::from_millis(1),
        }
    }

    pub fn versioned_backoff(backoff: Duration) -> Duration {
        backoff.saturating_mul(2).min(READ_TIMEOUT)
    }

    pub fn recycle_samples(&mut self, samples: Vec<PiezoSample>) {
        self.buffers.recycle_samples(samples);
    }

    pub fn phase(&self) -> &PiezoPhase {
        &self.phase
    }

    pub fn is_stop_requested(&self) -> bool {
        self.stop_requested
    }

    pub fn error(&self) -> Option<&PiezoCoreError> {
        self.failed.as_ref()
    }

    pub fn connect(
        &mut self,
        port: impl Into<String>,
        now: MonoTime,
    ) -> Result<(), PiezoCoreError> {
        let port = port.into();
        if let Err(error) = self
            .phase
            .transition(PiezoPhase::Connecting { port: port.clone() })
        {
            let error = self.latch(&port, error.to_string());
            return Err(error);
        }
        self.port = Some(port);
        self.stop_requested = false;
        self.stage = Stage::Handshake;
        self.deadline = now.saturating_add_duration(READY_TIMEOUT);
        self.batch_started = MonoTime::ZERO;
        self.handshake_written = false;
        self.handshake_ready = false;
        self.lines = LineBuffer::default();
        self.unwrapper = TickUnwrapper::default();
        self.buffers = BatchBuffers::new();
        self.failed = None;
        self.ready_backoff = Duration::from_millis(1);
        self.zero_backoff = Duration::from_millis(1);
        Ok(())
    }

    pub fn request_stop(&mut self) {
        self.stop_requested = true;
    }

    pub fn poll(
        &mut self,
        link: &mut impl PiezoLink,
        clock: &impl ReaderClock,
        host_mono_ns: u64,
    ) -> PiezoStep {
        if let Some(error) = self.failed.clone() {
            return PiezoStep::failed(error);
        }
        let now = clock.now();
        let port = self.port.clone().unwrap_or_else(|| "auto".into());
        if self.stop_requested {
            if let Err(error) = link.write_all(b"\x03").and_then(|()| link.flush()) {
                let error = self.latch(&port, format!("cannot stop piezo device {port}: {error}"));
                return PiezoStep::failed(error);
            }
            let batch = self.buffers.take_batch();
            let transition_error = if matches!(self.phase, PiezoPhase::Absent) {
                None
            } else {
                self.phase
                    .transition(PiezoPhase::Absent)
                    .err()
            };
            if let Some(transition_error) = transition_error {
                let error = self.latch(
                    &port,
                    format!("cannot clear piezo phase after stop: {transition_error}"),
                );
                return PiezoStep::failed(error);
            }
            self.stage = Stage::Stopped;
            self.stop_requested = false;
            return match batch {
                Some(batch) => PiezoStep {
                    output: PiezoStepOutput::Batch(batch),
                    wait: None,
                },
                None => PiezoStep {
                    output: PiezoStepOutput::Done(self.phase.clone()),
                    wait: None,
                },
            };
        }
        match self.stage {
            Stage::Idle | Stage::Stopped => PiezoStep::idle(None),
            Stage::Handshake => {
                if now >= self.deadline {
                    let error = self.latch(
                        &port,
                        "piezo device did not report ready after soft reboot".into(),
                    );
                    return PiezoStep::failed(error);
                }
                if !self.handshake_written {
                    if let Err(error) = link.write_all(b"\x03\x03\x04").and_then(|()| link.flush())
                    {
                        let error = self.latch(
                            &port,
                            format!("cannot soft-reset piezo device {port}: {error}"),
                        );
                        return PiezoStep::failed(error);
                    }
                    self.handshake_written = true;
                }
                let timeout = self
                    .deadline
                    .saturating_duration_since(now)
                    .min(READ_TIMEOUT);
                if timeout.is_zero() {
                    let error = self.latch(
                        &port,
                        "piezo device did not report ready after soft reboot".into(),
                    );
                    return PiezoStep::failed(error);
                }
                let mut chunk = [0u8; READ_BUFFER_BYTES];
                match link.read(&mut chunk, timeout) {
                    Ok(0) => {
                        let wait = self.ready_backoff.min(timeout);
                        self.ready_backoff = Self::versioned_backoff(self.ready_backoff);
                        PiezoStep::idle(Some(wait))
                    }
                    Ok(count) => {
                        self.ready_backoff = Duration::from_millis(1);
                        let Some(received) = chunk.get(..count) else {
                            let error = self.latch(
                                &port,
                                format!(
                                    "piezo serial read reported {count} bytes for a {READ_BUFFER_BYTES}-byte buffer"
                                ),
                            );
                            return PiezoStep::failed(error);
                        };
                        self.lines.push(received);
                        for line in self.lines.take_lines() {
                            if line.contains("# piezo") && line.contains("state=ready") {
                                self.handshake_ready = true;
                            }
                        }
                        if !self.handshake_ready {
                            return PiezoStep::idle(Some(Duration::ZERO));
                        }
                        if let Err(error) = self
                            .phase
                            .transition(PiezoPhase::Streaming { port: port.clone() })
                        {
                            let error = self.latch(&port, error.to_string());
                            return PiezoStep::failed(error);
                        }
                        if let Err(error) = link.write_all(b"s\n").and_then(|()| link.flush()) {
                            let error = self.latch(
                                &port,
                                format!("cannot start piezo streaming on {port}: {error}"),
                            );
                            return PiezoStep::failed(error);
                        }
                        self.stage = Stage::Streaming;
                        self.batch_started = now;
                        PiezoStep::idle(Some(Duration::ZERO))
                    }
                    Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                        PiezoStep::idle(Some(timeout))
                    }
                    Err(error) => {
                        let error = self.latch(
                            &port,
                            format!("piezo serial read failed during handshake: {error}"),
                        );
                        PiezoStep::failed(error)
                    }
                }
            }
            Stage::Streaming => {
                if !self.buffers.is_empty()
                    && now.saturating_duration_since(self.batch_started) >= BATCH_MAX_AGE
                    && let Some(batch) = self.buffers.take_batch()
                {
                    self.batch_started = now;
                    return PiezoStep {
                        output: PiezoStepOutput::Batch(batch),
                        wait: None,
                    };
                }
                let poll_timeout = if self.buffers.is_empty() {
                    READ_TIMEOUT
                } else {
                    BATCH_MAX_AGE
                        .saturating_sub(now.saturating_duration_since(self.batch_started))
                        .min(READ_TIMEOUT)
                };
                if poll_timeout.is_zero() {
                    return PiezoStep::idle(Some(Duration::ZERO));
                }
                let mut chunk = [0u8; READ_BUFFER_BYTES];
                match link.read(&mut chunk, poll_timeout) {
                    Ok(0) => {
                        let wait = self.zero_backoff.min(poll_timeout);
                        self.zero_backoff = Self::versioned_backoff(self.zero_backoff);
                        PiezoStep::idle(Some(wait))
                    }
                    Ok(count) => {
                        self.zero_backoff = Duration::from_millis(1);
                        let Some(received) = chunk.get(..count) else {
                            let error = self.latch(
                                &port,
                                format!(
                                    "piezo serial read reported {count} bytes for a {READ_BUFFER_BYTES}-byte buffer"
                                ),
                            );
                            return PiezoStep::failed(error);
                        };
                        self.lines.push(received);
                        let mut output = None;
                        for line in self.lines.take_lines() {
                            let Some((ticks_us, raw)) = parse_sample_line(&line) else {
                                continue;
                            };
                            if self.buffers.is_empty() {
                                self.batch_started = clock.now();
                            }
                            self.buffers.push(PiezoSample {
                                device_us: self.unwrapper.push(ticks_us),
                                raw,
                                host_mono_ns,
                            });
                            if self.buffers.len() >= BATCH_CAPACITY {
                                output = self.buffers.take_batch();
                                self.batch_started = clock.now();
                                break;
                            }
                        }
                        match output {
                            Some(batch) => PiezoStep {
                                output: PiezoStepOutput::Batch(batch),
                                wait: None,
                            },
                            None => PiezoStep::idle(Some(Duration::ZERO)),
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                        if let Some(batch) = self.buffers.take_batch() {
                            self.batch_started = now;
                            PiezoStep {
                                output: PiezoStepOutput::Batch(batch),
                                wait: None,
                            }
                        } else {
                            PiezoStep::idle(Some(poll_timeout))
                        }
                    }
                    Err(error) => {
                        let error = self.latch(&port, format!("piezo serial read failed: {error}"));
                        PiezoStep::failed(error)
                    }
                }
            }
        }
    }

    fn latch(&mut self, port: &str, message: String) -> PiezoCoreError {
        let mut error = PiezoCoreError {
            message: message.clone(),
        };
        if !matches!(self.phase, PiezoPhase::Failed { .. })
            && let Err(transition_error) = self.phase.transition(PiezoPhase::Failed {
                port: port.to_owned(),
                message: message.clone(),
            })
        {
            error = PiezoCoreError {
                message: format!("{message}; {transition_error}"),
            };
        }
        self.failed = Some(error.clone());
        self.stage = Stage::Stopped;
        error
    }
}

pub struct PiezoCore;

impl PiezoCore {
    pub fn read_timeout() -> Duration {
        READ_TIMEOUT
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BATCH_MAX_AGE, LineBuffer, PiezoLink, PiezoMachine, PiezoPhase, PiezoStepOutput,
        ReaderClock, TickUnwrapper, parse_sample_line,
    };
    use std::collections::VecDeque;
    use std::io;
    use std::time::Duration;

    use crate::time::MonoTime;

    struct ManualClock(std::cell::Cell<u64>);

    impl ReaderClock for ManualClock {
        fn now(&self) -> MonoTime {
            MonoTime::from_nanoseconds(self.0.get())
        }
    }

    struct ScriptedLink {
        actions: VecDeque<io::Result<Vec<u8>>>,
        writes: Vec<Vec<u8>>,
    }

    impl PiezoLink for ScriptedLink {
        fn read(&mut self, buffer: &mut [u8], _timeout: Duration) -> io::Result<usize> {
            match self.actions.pop_front() {
                Some(Ok(bytes)) => {
                    let count = bytes.len().min(buffer.len());
                    buffer[..count].copy_from_slice(&bytes[..count]);
                    Ok(count)
                }
                Some(Err(error)) => Err(error),
                None => Err(io::Error::new(io::ErrorKind::TimedOut, "script exhausted")),
            }
        }

        fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.writes.push(bytes.to_vec());
            Ok(())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn parser_unwrapper_and_line_buffer_are_bounded() {
        assert_eq!(parse_sample_line("42,7\n"), Some((42, 7)));
        assert_eq!(parse_sample_line("42,7,extra"), None);
        let mut unwrapper = TickUnwrapper::default();
        assert_eq!(unwrapper.push(10), 10);
        let mut lines = LineBuffer::default();
        lines.push(b"a,b\nc\npartial");
        assert_eq!(lines.take_lines(), vec!["a,b".to_owned(), "c".to_owned()]);
    }

    #[test]
    fn handshake_streams_samples_and_stops_cleanly() {
        let clock = ManualClock(std::cell::Cell::new(0));
        let mut link = ScriptedLink {
            actions: VecDeque::from([
                Ok(b"# piezo-rp2040 v1\n# piezo state=ready\n".to_vec()),
                Ok(b"1000,400\n1001,401\n".to_vec()),
                Err(io::Error::new(io::ErrorKind::TimedOut, "timeout")),
            ]),
            writes: Vec::new(),
        };
        let mut machine = PiezoMachine::new();
        machine.connect("cu.test", clock.now()).unwrap();
        let _ = machine.poll(&mut link, &clock, 500);
        assert_eq!(
            machine.phase(),
            &PiezoPhase::Streaming {
                port: "cu.test".into()
            }
        );
        assert_eq!(link.writes, vec![b"\x03\x03\x04".to_vec(), b"s\n".to_vec()]);
        let _ = machine.poll(&mut link, &clock, 500);
        clock.0.set(BATCH_MAX_AGE.as_nanos() as u64);
        let step = machine.poll(&mut link, &clock, 500);
        match step.output {
            PiezoStepOutput::Batch(batch) => {
                assert_eq!(batch.samples.len(), 2);
                assert_eq!(batch.samples[0].device_us, 1000);
                assert_eq!(batch.samples[0].raw, 400);
                assert_eq!(batch.samples[0].host_mono_ns, 500);
            }
            other => panic!("expected batch, got {other:?}"),
        }
        machine.request_stop();
        let step = machine.poll(&mut link, &clock, 500);
        assert!(matches!(
            step.output,
            PiezoStepOutput::Done(PiezoPhase::Absent)
        ));
        assert_eq!(link.writes.last().unwrap(), &b"\x03".to_vec());
    }

    #[test]
    fn connect_retry_after_failed_clears_failure_and_streams_again() {
        let clock = ManualClock(std::cell::Cell::new(0));
        let mut link = ScriptedLink {
            actions: VecDeque::from([
                Ok(b"# piezo state=ready\n".to_vec()),
                Err(io::Error::other("transient serial failure")),
                Ok(b"# piezo state=ready\n".to_vec()),
                Ok(b"2000,500\n".to_vec()),
            ]),
            writes: Vec::new(),
        };
        let mut machine = PiezoMachine::new();
        machine.connect("cu.first", clock.now()).unwrap();
        let _ = machine.poll(&mut link, &clock, 0);
        let step = machine.poll(&mut link, &clock, 0);
        assert!(matches!(step.output, PiezoStepOutput::Failed(_)));
        assert!(matches!(machine.phase(), PiezoPhase::Failed { .. }));
        assert!(machine.error().is_some());
        machine.connect("cu.retry", clock.now()).unwrap();
        assert_eq!(
            machine.phase(),
            &PiezoPhase::Connecting {
                port: "cu.retry".into()
            }
        );
        assert!(machine.error().is_none());
        let _ = machine.poll(&mut link, &clock, 10);
        assert_eq!(
            machine.phase(),
            &PiezoPhase::Streaming {
                port: "cu.retry".into()
            }
        );
        let _ = machine.poll(&mut link, &clock, 11);
        clock.0.set(BATCH_MAX_AGE.as_nanos() as u64);
        let step = machine.poll(&mut link, &clock, 12);
        match step.output {
            PiezoStepOutput::Batch(batch) => {
                assert_eq!(batch.samples.len(), 1);
                assert_eq!(batch.samples[0].device_us, 2000);
                assert_eq!(batch.samples[0].raw, 500);
            }
            other => panic!("expected recovered batch, got {other:?}"),
        }
    }

    #[test]
    fn connect_from_streaming_is_rejected_and_latches_failed_lifecycle() {
        let clock = ManualClock(std::cell::Cell::new(0));
        let mut link = ScriptedLink {
            actions: VecDeque::from([Ok(b"# piezo state=ready\n".to_vec())]),
            writes: Vec::new(),
        };
        let mut machine = PiezoMachine::new();
        machine.connect("cu.live", clock.now()).unwrap();
        let _ = machine.poll(&mut link, &clock, 0);
        assert!(matches!(machine.phase(), PiezoPhase::Streaming { .. }));
        assert!(machine.connect("cu.other", clock.now()).is_err());
        assert!(matches!(machine.phase(), PiezoPhase::Failed { .. }));
        assert!(machine.error().is_some());
        machine.connect("cu.other", clock.now()).unwrap();
        assert!(machine.error().is_none());
        assert_eq!(
            machine.phase(),
            &PiezoPhase::Connecting {
                port: "cu.other".into()
            }
        );
    }

    #[test]
    fn read_failure_latches_typed_failed_phase() {
        let clock = ManualClock(std::cell::Cell::new(0));
        let mut link = ScriptedLink {
            actions: VecDeque::from([
                Ok(b"# piezo state=ready\n".to_vec()),
                Err(io::Error::other("serial error")),
            ]),
            writes: Vec::new(),
        };
        let mut machine = PiezoMachine::new();
        machine.connect("cu.test", clock.now()).unwrap();
        let _ = machine.poll(&mut link, &clock, 0);
        let step = machine.poll(&mut link, &clock, 0);
        assert!(matches!(step.output, PiezoStepOutput::Failed(_)));
        assert!(matches!(machine.phase(), PiezoPhase::Failed { .. }));
        assert!(machine.error().is_some());
    }
}
