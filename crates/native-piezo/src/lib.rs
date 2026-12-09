use std::{
    io::{Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use native_stream_types::{PiezoBatch, PiezoSample};
use serialport::SerialPortType;

pub const TICKS_PERIOD_US: u64 = 1 << 30;
pub const BATCH_CAPACITY: usize = 1024;
pub const BATCH_MAX_AGE: Duration = Duration::from_millis(50);
pub const CHANNEL_CAPACITY: usize = 128;
pub const READY_TIMEOUT: Duration = Duration::from_secs(3);
pub const READ_TIMEOUT: Duration = Duration::from_millis(100);
const READ_BUFFER_BYTES: usize = 8192;
const PIEZO_USB_VID: u16 = 0x2E8A;
const PIEZO_USB_PID: u16 = 0x101F;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiezoPhase {
    Absent,
    Connecting { port: String },
    Streaming { port: String },
    Failed { port: String, message: String },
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
}

impl TickUnwrapper {
    pub fn push(&mut self, ticks_us: u32) -> u64 {
        if let Some(previous) = self.previous
            && previous > ticks_us
            && u64::from(previous - ticks_us) > TICKS_PERIOD_US / 2
        {
            self.offset += TICKS_PERIOD_US;
        }
        self.previous = Some(ticks_us);
        self.offset + u64::from(ticks_us)
    }
}

fn transition(current: &mut PiezoPhase, next: PiezoPhase) -> Result<(), String> {
    let allowed = matches!(
        (&*current, &next),
        (PiezoPhase::Absent, PiezoPhase::Connecting { .. })
            | (PiezoPhase::Connecting { .. }, PiezoPhase::Streaming { .. })
            | (PiezoPhase::Connecting { .. }, PiezoPhase::Failed { .. })
            | (PiezoPhase::Streaming { .. }, PiezoPhase::Failed { .. })
            | (_, PiezoPhase::Absent)
    );
    if allowed {
        *current = next;
        Ok(())
    } else {
        Err(format!(
            "invalid piezo phase transition from {current:?} to {next:?}"
        ))
    }
}

fn set_phase(shared: &Arc<Mutex<PiezoPhase>>, next: PiezoPhase) {
    let mut current = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = transition(&mut current, next);
}

fn port_is_piezo(info: &serialport::SerialPortInfo) -> bool {
    match &info.port_type {
        SerialPortType::UsbPort(usb) => {
            (usb.vid == PIEZO_USB_VID && usb.pid == PIEZO_USB_PID)
                || usb.vid == PIEZO_USB_VID
                    && usb
                        .product
                        .as_deref()
                        .is_some_and(|product| product.contains("FS mode"))
        }
        _ => false,
    }
}

pub fn discover_piezo_port() -> Option<String> {
    serialport::available_ports()
        .ok()?
        .into_iter()
        .find(port_is_piezo)
        .map(|info| info.port_name)
}

#[derive(Default)]
struct LineBuffer {
    pending: Vec<u8>,
}

impl LineBuffer {
    fn push(&mut self, chunk: &[u8]) {
        self.pending.extend_from_slice(chunk);
    }

    fn take_lines(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        while let Some(newline) = self.pending.iter().position(|byte| *byte == b'\n') {
            let raw: Vec<u8> = self.pending.drain(..=newline).collect();
            lines.push(String::from_utf8_lossy(&raw).trim_end().to_string());
        }
        lines
    }
}

fn unix_ns_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64)
}

fn fail(shared: &Arc<Mutex<PiezoPhase>>, port: &str, message: String) {
    set_phase(
        shared,
        PiezoPhase::Failed {
            port: port.to_string(),
            message,
        },
    );
}

fn send_batch(
    sender: &SyncSender<PiezoBatch>,
    batch: &mut Vec<PiezoSample>,
    started: &mut Instant,
) -> Result<(), String> {
    if batch.is_empty() {
        return Ok(());
    }
    let samples = std::mem::take(batch);
    *started = Instant::now();
    sender
        .send(PiezoBatch { samples })
        .map_err(|_| "piezo batch consumer dropped".to_string())
}

fn run_reader(
    port: String,
    stop: Arc<AtomicBool>,
    sender: SyncSender<PiezoBatch>,
    phase: Arc<Mutex<PiezoPhase>>,
) {
    let mut link = match serialport::new(&port, 115_200).timeout(READ_TIMEOUT).open() {
        Ok(link) => link,
        Err(error) => {
            fail(
                &phase,
                &port,
                format!("cannot open piezo serial port {port}: {error}"),
            );
            return;
        }
    };
    if let Err(error) = link.write_all(b"\x03\x03\x04").and_then(|_| link.flush()) {
        fail(
            &phase,
            &port,
            format!("cannot soft-reset piezo device {port}: {error}"),
        );
        return;
    }
    let base_instant = Instant::now();
    let base_ns = unix_ns_now();
    let stamp = |base_instant: Instant, base_ns: u64| -> u64 {
        base_ns.saturating_add(base_instant.elapsed().as_nanos() as u64)
    };
    let mut lines = LineBuffer::default();
    let mut chunk = [0u8; READ_BUFFER_BYTES];
    let deadline = Instant::now() + READY_TIMEOUT;
    let mut ready = false;
    while !ready && Instant::now() < deadline && !stop.load(Ordering::SeqCst) {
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
                fail(
                    &phase,
                    &port,
                    format!("piezo serial read failed during handshake: {error}"),
                );
                return;
            }
        }
    }
    if stop.load(Ordering::SeqCst) {
        return;
    }
    if !ready {
        fail(
            &phase,
            &port,
            "piezo device did not report ready after soft reboot".to_string(),
        );
        return;
    }
    set_phase(&phase, PiezoPhase::Streaming { port: port.clone() });
    if let Err(error) = link.write_all(b"s\n").and_then(|_| link.flush()) {
        fail(
            &phase,
            &port,
            format!("cannot start piezo streaming on {port}: {error}"),
        );
        return;
    }
    let mut unwrapper = TickUnwrapper::default();
    let mut batch: Vec<PiezoSample> = Vec::with_capacity(BATCH_CAPACITY);
    let mut batch_started = Instant::now();
    'read_loop: while !stop.load(Ordering::SeqCst) {
        match link.read(&mut chunk) {
            Ok(0) => {
                if batch_started.elapsed() >= BATCH_MAX_AGE
                    && let Err(message) = send_batch(&sender, &mut batch, &mut batch_started)
                {
                    fail(&phase, &port, message);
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
                        host_mono_ns: stamp(base_instant, base_ns),
                    });
                    if batch.len() >= BATCH_CAPACITY
                        && let Err(message) = send_batch(&sender, &mut batch, &mut batch_started)
                    {
                        fail(&phase, &port, message);
                        break 'read_loop;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                if batch_started.elapsed() >= BATCH_MAX_AGE
                    && let Err(message) = send_batch(&sender, &mut batch, &mut batch_started)
                {
                    fail(&phase, &port, message);
                    break;
                }
            }
            Err(error) => {
                fail(&phase, &port, format!("piezo serial read failed: {error}"));
                break;
            }
        }
    }
    if stop.load(Ordering::SeqCst) {
        let _ = link.write_all(b"\x03");
        let _ = link.flush();
        if !batch.is_empty() {
            let _ = send_batch(&sender, &mut batch, &mut batch_started);
        }
        set_phase(&phase, PiezoPhase::Absent);
    }
}

pub struct PiezoReader {
    phase: Arc<Mutex<PiezoPhase>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl PiezoReader {
    pub fn start() -> (Self, Receiver<PiezoBatch>) {
        match discover_piezo_port() {
            Some(port) => Self::start_on_port(port),
            None => {
                let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
                drop(sender);
                (
                    Self {
                        phase: Arc::new(Mutex::new(PiezoPhase::Absent)),
                        stop: Arc::new(AtomicBool::new(false)),
                        worker: None,
                    },
                    receiver,
                )
            }
        }
    }

    pub fn start_on_port(port: String) -> (Self, Receiver<PiezoBatch>) {
        let phase = Arc::new(Mutex::new(PiezoPhase::Absent));
        set_phase(&phase, PiezoPhase::Connecting { port: port.clone() });
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
        let worker_phase = Arc::clone(&phase);
        let worker_stop = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("native-piezo-reader".into())
            .spawn(move || run_reader(port, worker_stop, sender, worker_phase))
            .ok();
        (
            Self {
                phase,
                stop,
                worker,
            },
            receiver,
        )
    }

    pub fn phase(&self) -> PiezoPhase {
        self.phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        set_phase(&self.phase, PiezoPhase::Absent);
    }
}

impl Drop for PiezoReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_valid_sample_lines() {
        assert_eq!(parse_sample_line("12345,32768"), Some((12345, 32768)));
        assert_eq!(parse_sample_line(" 0,0\n"), Some((0, 0)));
    }

    #[test]
    fn parse_rejects_headers_garbage_and_overflow() {
        for line in [
            "",
            "# piezo-rp2040 v1",
            ">>>",
            "1,2,3",
            "1,65536",
            "1073741824,100",
        ] {
            assert_eq!(parse_sample_line(line), None, "{line}");
        }
    }

    #[test]
    fn unwrap_crosses_ticks_wrap() {
        let mut unwrapper = TickUnwrapper::default();
        assert_eq!(unwrapper.push(1_073_741_600), 1_073_741_600);
        assert_eq!(unwrapper.push(1_073_741_700), 1_073_741_700);
        assert_eq!(unwrapper.push(50), TICKS_PERIOD_US + 50);
        assert_eq!(unwrapper.push(150), TICKS_PERIOD_US + 150);
    }

    #[test]
    fn phase_transitions_accept_valid_paths_and_reject_invalid() {
        let mut phase = PiezoPhase::Absent;
        assert!(transition(&mut phase, PiezoPhase::Streaming { port: "p".into() }).is_err());
        assert!(transition(&mut phase, PiezoPhase::Connecting { port: "p".into() }).is_ok());
        assert!(transition(&mut phase, PiezoPhase::Streaming { port: "p".into() }).is_ok());
        assert!(transition(&mut phase, PiezoPhase::Connecting { port: "p".into() }).is_err());
        assert!(transition(&mut phase, PiezoPhase::Absent).is_ok());
        assert_eq!(phase, PiezoPhase::Absent);
    }

    #[test]
    fn port_matching_uses_raspberry_pi_usb_ids() {
        let piezo = serialport::SerialPortInfo {
            port_name: "/dev/cu.usbmodem1101".into(),
            port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
                vid: 0x2E8A,
                pid: 0x101F,
                serial_number: Some("50543165407c961c".into()),
                manufacturer: Some("MicroPython".into()),
                product: Some("Board in FS mode".into()),
            }),
        };
        assert!(port_is_piezo(&piezo));
        let other = serialport::SerialPortInfo {
            port_name: "/dev/cu.usbserial-1".into(),
            port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
                vid: 0x0403,
                pid: 0x6001,
                serial_number: None,
                manufacturer: None,
                product: None,
            }),
        };
        assert!(!port_is_piezo(&other));
    }
}
