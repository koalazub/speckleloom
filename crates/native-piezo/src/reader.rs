use std::{
    fmt::{Display, Formatter},
    io::{Read, Write},
    sync::{
        Arc, OnceLock,
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

use native_stream_types::{PiezoBatch, PiezoSample};

use crate::phase::{PiezoControl, PiezoPhase};
use crate::sample::{LineBuffer, TickUnwrapper, parse_sample_line};
use crate::{
    BATCH_CAPACITY, BATCH_MAX_AGE, CHANNEL_CAPACITY, READ_BUFFER_BYTES, READ_TIMEOUT,
    READY_TIMEOUT, try_discover_piezo_port,
};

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
    control.record_error(message.clone());
    control.transition(PiezoPhase::Failed {
        port: port.to_string(),
        message,
    })
}

fn transition_or_fail(control: &PiezoControl, port: &str, next: PiezoPhase) -> Result<(), String> {
    match control.transition(next) {
        Ok(()) => Ok(()),
        Err(error) => {
            let message = format!("invalid piezo phase transition: {error}");
            match control.transition(PiezoPhase::Failed {
                port: port.to_string(),
                message,
            }) {
                Ok(()) => Err(error),
                Err(transition_error) => Err(format!(
                    "{error}; failed to latch piezo failure: {transition_error}"
                )),
            }
        }
    }
}

pub(crate) fn send_batch(
    sender: &SyncSender<PiezoBatch>,
    batch: &mut Vec<PiezoSample>,
    started: &mut Instant,
) -> Result<(), String> {
    if batch.is_empty() {
        return Ok(());
    }
    let samples = std::mem::take(batch);
    *started = Instant::now();
    match sender.try_send(PiezoBatch { samples }) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => {
            Err("piezo batch consumer stalled; bounded sample channel is full".into())
        }
        Err(TrySendError::Disconnected(_)) => Err("piezo batch consumer dropped".into()),
    }
}

fn run_reader(
    port: String,
    sender: SyncSender<PiezoBatch>,
    control: Arc<PiezoControl>,
) -> Result<(), String> {
    let mut link = match serialport::new(&port, 115_200).timeout(READ_TIMEOUT).open() {
        Ok(link) => link,
        Err(error) => {
            return fail(
                &control,
                &port,
                format!("cannot open piezo serial port {port}: {error}"),
            );
        }
    };
    if let Err(error) = link.write_all(b"\x03\x03\x04").and_then(|_| link.flush()) {
        return fail(
            &control,
            &port,
            format!("cannot soft-reset piezo device {port}: {error}"),
        );
    }
    let mut lines = LineBuffer::default();
    let mut chunk = [0u8; READ_BUFFER_BYTES];
    let deadline = Instant::now() + READY_TIMEOUT;
    let mut ready = false;
    while !ready && Instant::now() < deadline && !control.is_stop_requested() {
        match link.read(&mut chunk) {
            Ok(0) => {}
            Ok(count) => {
                lines.push(&chunk[..count]);
                for line in lines.take_lines() {
                    if line.contains("# piezo") && line.contains("state=ready") {
                        ready = true;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {}
            Err(error) => {
                return fail(
                    &control,
                    &port,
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
            &control,
            &port,
            "piezo device did not report ready after soft reboot".to_string(),
        );
    }
    transition_or_fail(
        &control,
        &port,
        PiezoPhase::Streaming { port: port.clone() },
    )?;
    if let Err(error) = link.write_all(b"s\n").and_then(|_| link.flush()) {
        return fail(
            &control,
            &port,
            format!("cannot start piezo streaming on {port}: {error}"),
        );
    }
    let mut unwrapper = TickUnwrapper::default();
    let mut batch: Vec<PiezoSample> = Vec::with_capacity(BATCH_CAPACITY);
    let mut batch_started = Instant::now();
    'read_loop: while !control.is_stop_requested() {
        match link.read(&mut chunk) {
            Ok(0) => {
                if batch_started.elapsed() >= BATCH_MAX_AGE
                    && let Err(message) = send_batch(&sender, &mut batch, &mut batch_started)
                {
                    fail(&control, &port, message)?;
                    break;
                }
            }
            Ok(count) => {
                lines.push(&chunk[..count]);
                for line in lines.take_lines() {
                    let Some((ticks_us, raw)) = parse_sample_line(&line) else {
                        continue;
                    };
                    if batch.is_empty() {
                        batch_started = Instant::now();
                    }
                    batch.push(PiezoSample {
                        device_us: unwrapper.push(ticks_us),
                        raw,
                        host_mono_ns: host_monotonic_ns(),
                    });
                    if batch.len() >= BATCH_CAPACITY
                        && let Err(message) = send_batch(&sender, &mut batch, &mut batch_started)
                    {
                        fail(&control, &port, message)?;
                        break 'read_loop;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                if batch_started.elapsed() >= BATCH_MAX_AGE
                    && let Err(message) = send_batch(&sender, &mut batch, &mut batch_started)
                {
                    fail(&control, &port, message)?;
                    break;
                }
            }
            Err(error) => {
                fail(
                    &control,
                    &port,
                    format!("piezo serial read failed: {error}"),
                )?;
                break;
            }
        }
    }
    if control.is_stop_requested() {
        let _ = link.write_all(b"\x03");
        let _ = link.flush();
        if !batch.is_empty() {
            let _ = send_batch(&sender, &mut batch, &mut batch_started);
        }
        if !matches!(control.phase(), PiezoPhase::Absent) {
            control.transition(PiezoPhase::Absent)?;
        }
    }
    Ok(())
}

pub struct PiezoReader {
    control: Arc<PiezoControl>,
    worker: Option<JoinHandle<()>>,
}

impl PiezoReader {
    pub fn start() -> (Self, Receiver<PiezoBatch>) {
        match Self::try_start() {
            Ok(pair) => pair,
            Err(error) => Self::failed(error.to_string()),
        }
    }

    pub fn try_start() -> Result<(Self, Receiver<PiezoBatch>), PiezoStartError> {
        let port = try_discover_piezo_port().map_err(PiezoStartError::Discovery)?;
        match port {
            Some(port) => Self::try_start_on_port(port),
            None => {
                let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
                drop(sender);
                Ok((
                    Self {
                        control: Arc::new(PiezoControl::active(PiezoPhase::Absent)),
                        worker: None,
                    },
                    receiver,
                ))
            }
        }
    }

    pub fn start_on_port(port: String) -> (Self, Receiver<PiezoBatch>) {
        match Self::try_start_on_port(port) {
            Ok(pair) => pair,
            Err(error) => Self::failed(error.to_string()),
        }
    }

    pub fn try_start_on_port(
        port: String,
    ) -> Result<(Self, Receiver<PiezoBatch>), PiezoStartError> {
        let control = Arc::new(PiezoControl::active(PiezoPhase::Absent));
        control
            .try_start_transition(PiezoPhase::Connecting { port: port.clone() })
            .map_err(PiezoStartError::Phase)?;
        let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
        let spawn_port = port.clone();
        let worker_control = Arc::clone(&control);
        let worker = match thread::Builder::new()
            .name("native-piezo-reader".into())
            .spawn(move || {
                let result_control = Arc::clone(&worker_control);
                if let Err(error) = run_reader(port, sender, worker_control) {
                    result_control.record_error(error);
                }
            }) {
            Ok(worker) => worker,
            Err(source) => {
                let message = format!("cannot start piezo reader thread: {source}");
                let phase_error = control
                    .transition(PiezoPhase::Failed {
                        port: spawn_port.clone(),
                        message: message.clone(),
                    })
                    .err();
                return Err(PiezoStartError::Spawn {
                    port: spawn_port,
                    message: match phase_error {
                        Some(error) => format!("{message}; {error}"),
                        None => message,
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

    fn failed(message: String) -> (Self, Receiver<PiezoBatch>) {
        let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
        drop(sender);
        let control = Arc::new(PiezoControl::active(PiezoPhase::Failed {
            port: "auto".into(),
            message: message.clone(),
        }));
        control.record_error(message);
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
            self.control
                .record_error("native piezo reader thread panicked".into());
        }
        if !matches!(self.control.phase(), PiezoPhase::Absent) {
            self.control.transition(PiezoPhase::Absent)?;
        }
        Ok(())
    }

    pub fn shutdown(&mut self) {
        let _ = self.try_shutdown();
    }
}

impl Drop for PiezoReader {
    fn drop(&mut self) {
        self.control.request_stop();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            self.control
                .record_error("native piezo reader thread panicked".into());
        }
    }
}
