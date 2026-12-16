use std::{
    fmt::{Display, Formatter},
    io::{self, Read, Write},
    sync::{
        Arc, OnceLock,
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use native_stream_types::{PiezoBatch, PiezoSample};

use crate::phase::{PiezoControl, PiezoPhase};
use crate::sample::{LineBuffer, TickUnwrapper, parse_sample_line};
use crate::{
    BATCH_CAPACITY, BATCH_MAX_AGE, CHANNEL_CAPACITY, PiezoWake, READ_BUFFER_BYTES, READ_TIMEOUT,
    READY_TIMEOUT, RECYCLE_CAPACITY, try_discover_piezo_port,
};

const ZERO_READ_BACKOFF_FLOOR: Duration = Duration::from_millis(1);
const MIN_SERIAL_READ_TIMEOUT: Duration = Duration::from_millis(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiezoStartError {
    Discovery(String),
    Phase(String),
    Spawn { port: String, message: String },
}

impl Display for PiezoStartError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Discovery(message) => formatter.write_str(message),
            Self::Phase(message) => formatter.write_str(message),
            Self::Spawn { port, message } => {
                write!(formatter, "cannot start piezo reader on {port}: {message}")
            }
        }
    }
}

impl std::error::Error for PiezoStartError {}

fn host_monotonic_ns() -> u64 {
    static ANCHOR: OnceLock<Instant> = OnceLock::new();
    let started = ANCHOR.get_or_init(Instant::now);
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn fail(control: &PiezoControl, port: &str, message: String) -> Result<(), String> {
    control.latch_failure(port, message)
}

fn transition_or_fail(control: &PiezoControl, port: &str, next: PiezoPhase) -> Result<(), String> {
    match control.transition(next) {
        Ok(()) => Ok(()),
        Err(error) => {
            let message = format!("invalid piezo phase transition: {error}");
            match control.latch_failure(port, message) {
                Ok(()) => Err(error),
                Err(transition_error) => Err(format!(
                    "{error}; failed to latch piezo failure: {transition_error}"
                )),
            }
        }
    }
}

pub(crate) trait PiezoLink {
    fn read(&mut self, buffer: &mut [u8], timeout: Duration) -> io::Result<usize>;
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
}

struct SerialPiezoLink {
    port: Box<dyn serialport::SerialPort>,
}

impl PiezoLink for SerialPiezoLink {
    fn read(&mut self, buffer: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let timeout = timeout.max(MIN_SERIAL_READ_TIMEOUT);
        self.port
            .set_timeout(timeout)
            .map_err(|error| io::Error::other(error.to_string()))?;
        self.port.read(buffer)
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.port.write_all(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.port.flush()
    }
}

pub(crate) trait ReaderClock {
    fn now(&self) -> Instant;
}

pub(crate) struct SystemClock;

impl ReaderClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

pub(crate) trait ReaderWaiter {
    fn wait(&self, duration: Duration);
}

pub(crate) struct ThreadWaiter;

impl ReaderWaiter for ThreadWaiter {
    fn wait(&self, duration: Duration) {
        if !duration.is_zero() {
            thread::sleep(duration);
        }
    }
}

fn next_backoff(backoff: Duration) -> Duration {
    backoff.saturating_mul(2).min(READ_TIMEOUT)
}

fn wait_remainder<C: ReaderClock, W: ReaderWaiter>(
    clock: &C,
    waiter: &W,
    started: Instant,
    target: Duration,
) {
    let elapsed = clock.now().saturating_duration_since(started);
    let remaining = target.saturating_sub(elapsed);
    if !remaining.is_zero() {
        waiter.wait(remaining);
    }
}

pub(crate) struct BatchBuffers {
    ready: Vec<PiezoSample>,
    recycled: Option<Receiver<Vec<PiezoSample>>>,
}

impl BatchBuffers {
    pub(crate) fn new() -> Self {
        Self {
            ready: Vec::new(),
            recycled: None,
        }
    }

    pub(crate) fn with_recycler(recycler: Receiver<Vec<PiezoSample>>) -> Self {
        Self {
            ready: Vec::new(),
            recycled: Some(recycler),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ready.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.ready.len()
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.ready.capacity()
    }

    #[cfg(test)]
    pub(crate) fn samples_ptr(&self) -> *const PiezoSample {
        self.ready.as_ptr()
    }

    fn acquire_buffer(&mut self) -> Vec<PiezoSample> {
        if let Some(recycler) = self.recycled.as_ref() {
            while let Ok(mut buffer) = recycler.try_recv() {
                buffer.clear();
                if buffer.capacity() == BATCH_CAPACITY {
                    return buffer;
                }
            }
        }
        Vec::with_capacity(BATCH_CAPACITY)
    }

    pub(crate) fn push(&mut self, sample: PiezoSample) {
        if self.ready.capacity() == 0 {
            self.ready = self.acquire_buffer();
        }
        self.ready.push(sample);
    }

    fn take_outgoing(&mut self) -> Vec<PiezoSample> {
        std::mem::take(&mut self.ready)
    }
}

#[derive(Clone)]
pub struct PiezoRecycler {
    sender: SyncSender<Vec<PiezoSample>>,
}

impl PiezoRecycler {
    pub fn recycle(&self, batch: PiezoBatch) {
        self.recycle_samples(batch.samples);
    }

    pub fn recycle_samples(&self, mut samples: Vec<PiezoSample>) {
        samples.clear();
        let _ = self.sender.try_send(samples);
    }
}

pub(crate) fn recycle_channel() -> (PiezoRecycler, Receiver<Vec<PiezoSample>>) {
    let (sender, receiver) = sync_channel(RECYCLE_CAPACITY);
    (PiezoRecycler { sender }, receiver)
}

pub(crate) fn send_batch(
    sender: &SyncSender<PiezoBatch>,
    buffers: &mut BatchBuffers,
    started: &mut Instant,
    now: Instant,
) -> Result<(), String> {
    if buffers.is_empty() {
        return Ok(());
    }
    let samples = buffers.take_outgoing();
    *started = now;
    match sender.try_send(PiezoBatch { samples }) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => {
            Err("piezo batch consumer stalled; bounded sample channel is full".into())
        }
        Err(TrySendError::Disconnected(_)) => Err("piezo batch consumer dropped".into()),
    }
}

fn flush_expired<C: ReaderClock>(
    sender: &SyncSender<PiezoBatch>,
    buffers: &mut BatchBuffers,
    batch_started: &mut Instant,
    clock: &C,
) -> Result<bool, String> {
    let now = clock.now();
    if buffers.is_empty() || now.saturating_duration_since(*batch_started) < BATCH_MAX_AGE {
        return Ok(false);
    }
    send_batch(sender, buffers, batch_started, now)?;
    Ok(true)
}

pub(crate) fn run_link<L, C, W>(
    link: &mut L,
    control: &PiezoControl,
    port: &str,
    clock: &C,
    waiter: &W,
    sender: &SyncSender<PiezoBatch>,
    recycled: Option<Receiver<Vec<PiezoSample>>>,
) -> Result<(), String>
where
    L: PiezoLink,
    C: ReaderClock,
    W: ReaderWaiter,
{
    if let Err(error) = link.write_all(b"\x03\x03\x04").and_then(|_| link.flush()) {
        return fail(
            control,
            port,
            format!("cannot soft-reset piezo device {port}: {error}"),
        );
    }
    let mut lines = LineBuffer::default();
    let mut chunk = [0u8; READ_BUFFER_BYTES];
    let ready_deadline = clock.now() + READY_TIMEOUT;
    let mut ready = false;
    let mut ready_backoff = ZERO_READ_BACKOFF_FLOOR;
    while !ready && !control.is_stop_requested() {
        let now = clock.now();
        if now >= ready_deadline {
            break;
        }
        let timeout = ready_deadline
            .saturating_duration_since(now)
            .min(READ_TIMEOUT);
        match link.read(&mut chunk, timeout) {
            Ok(0) => {
                if control.is_stop_requested() {
                    break;
                }
                let wait = ready_backoff.min(timeout);
                ready_backoff = next_backoff(ready_backoff);
                wait_remainder(clock, waiter, now, wait);
            }
            Ok(count) => {
                ready_backoff = ZERO_READ_BACKOFF_FLOOR;
                lines.push(&chunk[..count]);
                for line in lines.take_lines() {
                    if line.contains("# piezo") && line.contains("state=ready") {
                        ready = true;
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                if control.is_stop_requested() {
                    break;
                }
                wait_remainder(clock, waiter, now, timeout);
            }
            Err(error) => {
                return fail(
                    control,
                    port,
                    format!("piezo serial read failed during handshake: {error}"),
                );
            }
        }
    }
    if control.is_stop_requested() {
        return Ok(());
    }
    if !ready {
        return fail(
            control,
            port,
            "piezo device did not report ready after soft reboot".to_string(),
        );
    }
    transition_or_fail(
        control,
        port,
        PiezoPhase::Streaming {
            port: port.to_string(),
        },
    )?;
    if let Err(error) = link.write_all(b"s\n").and_then(|_| link.flush()) {
        return fail(
            control,
            port,
            format!("cannot start piezo streaming on {port}: {error}"),
        );
    }
    let mut unwrapper = TickUnwrapper::default();
    let mut buffers = match recycled {
        Some(receiver) => BatchBuffers::with_recycler(receiver),
        None => BatchBuffers::new(),
    };
    let mut batch_started = clock.now();
    let mut zero_backoff = ZERO_READ_BACKOFF_FLOOR;
    'read_loop: while !control.is_stop_requested() {
        match flush_expired(sender, &mut buffers, &mut batch_started, clock) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(message) => {
                fail(control, port, message)?;
                break 'read_loop;
            }
        }
        let now = clock.now();
        let poll_timeout = if buffers.is_empty() {
            READ_TIMEOUT
        } else {
            BATCH_MAX_AGE
                .saturating_sub(now.saturating_duration_since(batch_started))
                .min(READ_TIMEOUT)
        };
        match link.read(&mut chunk, poll_timeout) {
            Ok(0) => {
                if control.is_stop_requested() {
                    break;
                }
                let wait = zero_backoff.min(poll_timeout);
                zero_backoff = next_backoff(zero_backoff);
                wait_remainder(clock, waiter, now, wait);
                match flush_expired(sender, &mut buffers, &mut batch_started, clock) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(message) => {
                        fail(control, port, message)?;
                        break 'read_loop;
                    }
                }
            }
            Ok(count) => {
                zero_backoff = ZERO_READ_BACKOFF_FLOOR;
                lines.push(&chunk[..count]);
                for line in lines.take_lines() {
                    let Some((ticks_us, raw)) = parse_sample_line(&line) else {
                        continue;
                    };
                    if buffers.is_empty() {
                        batch_started = clock.now();
                    }
                    buffers.push(PiezoSample {
                        device_us: unwrapper.push(ticks_us),
                        raw,
                        host_mono_ns: host_monotonic_ns(),
                    });
                    if buffers.len() >= BATCH_CAPACITY {
                        let now = clock.now();
                        if let Err(message) =
                            send_batch(sender, &mut buffers, &mut batch_started, now)
                        {
                            fail(control, port, message)?;
                            break 'read_loop;
                        }
                    }
                }
                match flush_expired(sender, &mut buffers, &mut batch_started, clock) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(message) => {
                        fail(control, port, message)?;
                        break 'read_loop;
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                if control.is_stop_requested() {
                    break;
                }
                wait_remainder(clock, waiter, now, poll_timeout);
                match flush_expired(sender, &mut buffers, &mut batch_started, clock) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(message) => {
                        fail(control, port, message)?;
                        break 'read_loop;
                    }
                }
            }
            Err(error) => {
                fail(control, port, format!("piezo serial read failed: {error}"))?;
                break 'read_loop;
            }
        }
    }
    if control.is_stop_requested() {
        if let Err(error) = link.write_all(b"\x03").and_then(|_| link.flush()) {
            return fail(
                control,
                port,
                format!("cannot stop piezo device {port}: {error}"),
            );
        }
        if !buffers.is_empty() {
            let now = clock.now();
            if let Err(message) = send_batch(sender, &mut buffers, &mut batch_started, now) {
                return fail(control, port, message);
            }
        }
        if !matches!(control.phase(), PiezoPhase::Absent) {
            transition_or_fail(control, port, PiezoPhase::Absent)?;
        }
    }
    Ok(())
}

fn run_reader(
    port: String,
    sender: SyncSender<PiezoBatch>,
    control: Arc<PiezoControl>,
    recycled: Option<Receiver<Vec<PiezoSample>>>,
) -> Result<(), String> {
    let link = match serialport::new(&port, 115_200).timeout(READ_TIMEOUT).open() {
        Ok(link) => link,
        Err(error) => {
            return fail(
                &control,
                &port,
                format!("cannot open piezo serial port {port}: {error}"),
            );
        }
    };
    let mut link = SerialPiezoLink { port: link };
    let clock = SystemClock;
    let waiter = ThreadWaiter;
    run_link(
        &mut link, &control, &port, &clock, &waiter, &sender, recycled,
    )
}

pub struct PiezoReader {
    control: Arc<PiezoControl>,
    worker: Option<JoinHandle<()>>,
}

impl PiezoReader {
    pub fn start() -> (Self, Receiver<PiezoBatch>) {
        match Self::try_start_with_wake_internal(None) {
            Ok(pair) => pair,
            Err(error) => Self::failed(error.to_string(), None),
        }
    }

    pub fn start_with_wake(wake: PiezoWake) -> (Self, Receiver<PiezoBatch>) {
        match Self::try_start_with_wake_internal(Some(wake.clone())) {
            Ok(pair) => pair,
            Err(error) => Self::failed(error.to_string(), Some(wake)),
        }
    }

    pub fn start_recycling(wake: PiezoWake) -> (Self, Receiver<PiezoBatch>, PiezoRecycler) {
        let (recycler, recycled_receiver) = recycle_channel();
        match Self::try_start_configured(Some(wake.clone()), Some(recycled_receiver)) {
            Ok((reader, receiver)) => (reader, receiver, recycler),
            Err(error) => {
                let (reader, receiver) = Self::failed(error.to_string(), Some(wake));
                (reader, receiver, recycler)
            }
        }
    }

    pub fn try_start() -> Result<(Self, Receiver<PiezoBatch>), PiezoStartError> {
        Self::try_start_with_wake_internal(None)
    }

    pub fn try_start_with_wake(
        wake: PiezoWake,
    ) -> Result<(Self, Receiver<PiezoBatch>), PiezoStartError> {
        Self::try_start_with_wake_internal(Some(wake))
    }

    fn try_start_with_wake_internal(
        wake: Option<PiezoWake>,
    ) -> Result<(Self, Receiver<PiezoBatch>), PiezoStartError> {
        Self::try_start_configured(wake, None)
    }

    fn try_start_configured(
        wake: Option<PiezoWake>,
        recycled: Option<Receiver<Vec<PiezoSample>>>,
    ) -> Result<(Self, Receiver<PiezoBatch>), PiezoStartError> {
        let port = try_discover_piezo_port().map_err(PiezoStartError::Discovery)?;
        match port {
            Some(port) => Self::try_start_on_port_configured(port, wake, recycled),
            None => {
                let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
                drop(sender);
                Ok((
                    Self {
                        control: Arc::new(PiezoControl::active_with_wake(PiezoPhase::Absent, wake)),
                        worker: None,
                    },
                    receiver,
                ))
            }
        }
    }

    pub fn start_on_port(port: String) -> (Self, Receiver<PiezoBatch>) {
        match Self::try_start_on_port_configured(port, None, None) {
            Ok(pair) => pair,
            Err(error) => Self::failed(error.to_string(), None),
        }
    }

    pub fn try_start_on_port(
        port: String,
    ) -> Result<(Self, Receiver<PiezoBatch>), PiezoStartError> {
        Self::try_start_on_port_configured(port, None, None)
    }

    fn try_start_on_port_configured(
        port: String,
        wake: Option<PiezoWake>,
        recycled: Option<Receiver<Vec<PiezoSample>>>,
    ) -> Result<(Self, Receiver<PiezoBatch>), PiezoStartError> {
        let control = Arc::new(PiezoControl::active_with_wake(PiezoPhase::Absent, wake));
        let start_port = port.clone();
        if let Err(error) =
            control.try_start_transition(PiezoPhase::Connecting { port: port.clone() })
        {
            let message = error.clone();
            return Err(match control.latch_failure(&start_port, message.clone()) {
                Ok(()) => PiezoStartError::Phase(error),
                Err(latch_error) => PiezoStartError::Phase(format!(
                    "{message}; failed to latch phase: {latch_error}"
                )),
            });
        }
        let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
        let spawn_port = port.clone();
        let worker_port = port.clone();
        let worker_control = Arc::clone(&control);
        let worker = match thread::Builder::new()
            .name("native-piezo-reader".into())
            .spawn(move || {
                let result_control = Arc::clone(&worker_control);
                if let Err(error) = run_reader(port, sender, worker_control, recycled)
                    && let Err(latch_error) =
                        result_control.latch_failure(&worker_port, error.clone())
                {
                    result_control.record_error(format!("{error}; {latch_error}"));
                }
            }) {
            Ok(worker) => worker,
            Err(source) => {
                let message = format!("cannot start piezo reader thread: {source}");
                return Err(match control.latch_failure(&spawn_port, message.clone()) {
                    Ok(()) => PiezoStartError::Spawn {
                        port: spawn_port,
                        message,
                    },
                    Err(phase_error) => PiezoStartError::Spawn {
                        port: spawn_port,
                        message: format!("{message}; {phase_error}"),
                    },
                });
            }
        };
        Ok((
            Self {
                control,
                worker: Some(worker),
            },
            receiver,
        ))
    }

    fn failed(message: String, wake: Option<PiezoWake>) -> (Self, Receiver<PiezoBatch>) {
        let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
        drop(sender);
        let control = Arc::new(PiezoControl::active_with_wake(
            PiezoPhase::Failed {
                port: "auto".into(),
                message: message.clone(),
            },
            wake,
        ));
        control.record_error(message);
        control.notify_wake();
        (
            Self {
                control,
                worker: None,
            },
            receiver,
        )
    }

    pub fn phase(&self) -> PiezoPhase {
        self.control.phase()
    }

    pub fn last_error(&self) -> Option<String> {
        self.control.last_error()
    }

    pub fn try_shutdown(&mut self) -> Result<(), String> {
        self.control.request_stop();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            let port = self.control.phase().port_label();
            if let Err(error) = self
                .control
                .latch_failure(&port, "native piezo reader thread panicked".into())
            {
                self.control.record_error(error);
            }
        }
        match self.control.phase() {
            PiezoPhase::Absent => Ok(()),
            PiezoPhase::Failed { message, .. } => {
                self.control.notify_wake();
                Err(self.control.last_error().unwrap_or(message))
            }
            PiezoPhase::Connecting { .. } | PiezoPhase::Streaming { .. } => {
                let port = self.control.phase().port_label();
                if let Err(error) = self.control.transition(PiezoPhase::Absent) {
                    let message = format!("cannot clear piezo phase after shutdown: {error}");
                    return match self.control.latch_failure(&port, message.clone()) {
                        Ok(()) => Err(message),
                        Err(latch_error) => Err(format!("{message}; {latch_error}")),
                    };
                }
                Ok(())
            }
        }
    }
}

impl Drop for PiezoReader {
    fn drop(&mut self) {
        self.control.request_stop();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            let port = self.control.phase().port_label();
            if let Err(error) = self
                .control
                .latch_failure(&port, "native piezo reader thread panicked".into())
            {
                self.control.record_error(error);
            }
            self.control.notify_wake();
        }
    }
}
