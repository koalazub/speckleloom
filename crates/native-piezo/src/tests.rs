use std::{
    cell::Cell,
    collections::VecDeque,
    io,
    sync::{Arc, Mutex, mpsc::sync_channel},
    time::{Duration, Instant},
};

use native_acquisition::PiezoCoreError;
use native_stream_types::PiezoSample;
use serialport::SerialPortType;

use super::discovery::{port_is_piezo, select_piezo_port};
use super::phase::PiezoControl;
use super::reader::{
    BatchBuffers, PiezoBatchDeliveryError, PiezoLink, PiezoReaderError, ReaderClock, ReaderWaiter,
    recycle_channel, run_link, run_reader, send_batch,
};
use super::sample::LineBuffer;
use super::*;

struct ManualClock {
    base: Instant,
    elapsed: Cell<Duration>,
}

impl ManualClock {
    fn new() -> Self {
        Self {
            base: Instant::now(),
            elapsed: Cell::new(Duration::ZERO),
        }
    }

    fn advance(&self, duration: Duration) {
        self.elapsed.set(self.elapsed.get() + duration);
    }

    fn elapsed(&self) -> Duration {
        self.elapsed.get()
    }
}

impl ReaderClock for ManualClock {
    fn now(&self) -> Instant {
        self.base + self.elapsed.get()
    }
}

struct ManualWaiter<'a> {
    clock: &'a ManualClock,
}

impl ReaderWaiter for ManualWaiter<'_> {
    fn wait(&self, duration: Duration) {
        self.clock.advance(duration);
    }
}

enum FakeStreamAction {
    Data { delay: Duration, bytes: Vec<u8> },
    ZeroReads { count: usize },
    Stop { delay: Duration },
}

enum LoadedAction {
    Pending(PendingAction),
    ZeroReads(usize),
}

enum PendingAction {
    Data { at: Instant, bytes: Vec<u8> },
    Stop { at: Instant },
}

struct FakeLink<'a> {
    clock: &'a ManualClock,
    control: Arc<PiezoControl>,
    handshake_bytes: Vec<u8>,
    handshake_done: bool,
    actions: VecDeque<FakeStreamAction>,
    pending: Option<PendingAction>,
    zero_reads_remaining: usize,
    fail_stream: Option<String>,
    writes: Vec<Vec<u8>>,
    flushes: usize,
    stream_reads: usize,
    fail_stop_write: Option<&'static str>,
    fail_stop_flush: Option<&'static str>,
    stop_written: bool,
}

struct FakeLinkStats {
    writes: Vec<Vec<u8>>,
    flushes: usize,
    stream_reads: usize,
}

impl<'a> FakeLink<'a> {
    fn new(
        clock: &'a ManualClock,
        control: Arc<PiezoControl>,
        actions: Vec<FakeStreamAction>,
        fail_stream: Option<String>,
    ) -> Self {
        Self {
            clock,
            control,
            handshake_bytes: b"# piezo-rp2040 v1\n# piezo state=ready\n".to_vec(),
            handshake_done: false,
            actions: actions.into(),
            pending: None,
            zero_reads_remaining: 0,
            fail_stream,
            writes: Vec::new(),
            flushes: 0,
            stream_reads: 0,
            fail_stop_write: None,
            fail_stop_flush: None,
            stop_written: false,
        }
    }

    fn stats(self) -> FakeLinkStats {
        FakeLinkStats {
            writes: self.writes,
            flushes: self.flushes,
            stream_reads: self.stream_reads,
        }
    }

    fn load_pending(&mut self, now: Instant) -> Option<LoadedAction> {
        if self.pending.is_none() {
            let action = self.actions.pop_front()?;
            match action {
                FakeStreamAction::Data { delay, bytes } => {
                    self.pending = Some(PendingAction::Data {
                        at: now + delay,
                        bytes,
                    });
                }
                FakeStreamAction::ZeroReads { count } => {
                    return Some(LoadedAction::ZeroReads(count));
                }
                FakeStreamAction::Stop { delay } => {
                    self.pending = Some(PendingAction::Stop { at: now + delay });
                }
            }
        }
        self.pending.take().map(LoadedAction::Pending)
    }
}

impl PiezoLink for FakeLink<'_> {
    fn read(&mut self, buffer: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if !self.handshake_done {
            if self.handshake_bytes.is_empty() {
                self.clock.advance(timeout);
                return Err(io::Error::new(io::ErrorKind::TimedOut, "handshake timeout"));
            }
            self.handshake_done = true;
            let bytes = std::mem::take(&mut self.handshake_bytes);
            let count = bytes.len().min(buffer.len());
            buffer[..count].copy_from_slice(&bytes[..count]);
            return Ok(count);
        }
        self.stream_reads += 1;
        if let Some(message) = self.fail_stream.take() {
            return Err(io::Error::other(message));
        }
        loop {
            if self.zero_reads_remaining > 0 {
                self.zero_reads_remaining -= 1;
                return Ok(0);
            }
            let now = self.clock.now();
            let pending = match self.load_pending(now) {
                None => {
                    self.clock.advance(timeout);
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "stream timeout"));
                }
                Some(LoadedAction::ZeroReads(count)) => {
                    self.zero_reads_remaining = count;
                    continue;
                }
                Some(LoadedAction::Pending(pending)) => pending,
            };
            let at = match &pending {
                PendingAction::Data { at, .. } | PendingAction::Stop { at } => *at,
            };
            if at > now {
                let wait = at.saturating_duration_since(now);
                if wait > timeout {
                    self.clock.advance(timeout);
                    self.pending = Some(pending);
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "stream timeout"));
                }
                self.clock.advance(wait);
            }
            return match pending {
                PendingAction::Data { bytes, .. } => {
                    let count = bytes.len().min(buffer.len());
                    buffer[..count].copy_from_slice(&bytes[..count]);
                    Ok(count)
                }
                PendingAction::Stop { .. } => {
                    self.control.request_stop();
                    Ok(0)
                }
            };
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes == b"\x03" {
            if let Some(message) = self.fail_stop_write.take() {
                return Err(io::Error::other(message));
            }
            self.stop_written = true;
        }
        self.writes.push(bytes.to_vec());
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        if self.stop_written
            && let Some(message) = self.fail_stop_flush.take()
        {
            return Err(io::Error::other(message));
        }
        Ok(())
    }
}

fn sample_bytes(ticks: u32, raw: u16) -> Vec<u8> {
    format!("{ticks},{raw}\n").into_bytes()
}

fn run_scripted_batches(
    control: &Arc<PiezoControl>,
    actions: Vec<FakeStreamAction>,
    fail_stream: Option<String>,
) -> (ManualClock, FakeLinkStats, Vec<PiezoBatch>) {
    let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
    let clock = ManualClock::new();
    let waiter = ManualWaiter { clock: &clock };
    let mut link = FakeLink::new(&clock, Arc::clone(control), actions, fail_stream);
    if let Err(error) = run_link(
        &mut link,
        control.as_ref(),
        "fake",
        &clock,
        &waiter,
        &sender,
        None,
    ) {
        control.record_error(error.to_string());
    }
    drop(sender);
    let batches: Vec<PiezoBatch> = receiver.try_iter().collect();
    let stats = link.stats();
    (clock, stats, batches)
}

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
    assert!(
        phase
            .transition(PiezoPhase::Streaming { port: "p".into() })
            .is_err()
    );
    assert!(
        phase
            .transition(PiezoPhase::Connecting { port: "p".into() })
            .is_ok()
    );
    assert!(
        phase
            .transition(PiezoPhase::Streaming { port: "p".into() })
            .is_ok()
    );
    assert!(
        phase
            .transition(PiezoPhase::Connecting { port: "p".into() })
            .is_err()
    );
    assert!(phase.transition(PiezoPhase::Absent).is_ok());
    assert_eq!(phase, PiezoPhase::Absent);
}

#[test]
fn control_transition_reports_typed_invalid_transition() {
    let control = PiezoControl::active(PiezoPhase::Streaming { port: "p".into() });
    let error = control
        .transition(PiezoPhase::Connecting { port: "p".into() })
        .expect_err("streaming cannot transition directly to connecting");
    assert!(matches!(
        &error,
        PiezoTransitionError::InvalidTransition { .. }
    ));
    assert_eq!(
        error.to_string(),
        "invalid piezo phase transition from Streaming { port: \"p\" } to Connecting { port: \"p\" }"
    );
    assert!(std::error::Error::source(&error).is_none());
    assert_eq!(control.phase(), PiezoPhase::Streaming { port: "p".into() });
}

#[test]
fn discovery_enumeration_error_preserves_serial_source() {
    let error = PiezoDiscoveryError::from(serialport::Error::new(
        serialport::ErrorKind::Unknown,
        "simulated enumeration failure",
    ));
    assert!(matches!(&error, PiezoDiscoveryError::Enumerate { .. }));
    assert_eq!(
        error.to_string(),
        "piezo serial port enumeration failed: simulated enumeration failure"
    );
    assert!(matches!(
        std::error::Error::source(&error),
        Some(source) if source.downcast_ref::<serialport::Error>().is_some()
    ));
}

#[test]
fn start_error_conversion_preserves_discovery_source() {
    let discovery = PiezoDiscoveryError::MultipleCandidates {
        candidates: vec!["/dev/cu.a".into(), "/dev/cu.b".into()],
    };
    let error = PiezoStartError::from(discovery);
    assert!(matches!(&error, PiezoStartError::Discovery { .. }));
    assert_eq!(
        error.to_string(),
        "multiple piezo serial port candidates: /dev/cu.a, /dev/cu.b"
    );
    assert!(matches!(
        std::error::Error::source(&error),
        Some(source) if source.downcast_ref::<PiezoDiscoveryError>().is_some()
    ));
}

#[test]
fn start_spawn_error_preserves_io_source_and_display() {
    let error = PiezoStartError::Spawn {
        port: "/dev/cu.test".into(),
        source: io::Error::other("simulated spawn failure"),
    };
    assert_eq!(
        error.to_string(),
        "cannot start piezo reader on /dev/cu.test: cannot start piezo reader thread: simulated spawn failure"
    );
    assert!(matches!(
        std::error::Error::source(&error),
        Some(source) if source.downcast_ref::<io::Error>().is_some()
    ));
}

#[test]
fn reader_open_failure_preserves_serial_source_and_latches_message() {
    let control = Arc::new(PiezoControl::active(PiezoPhase::Absent));
    let (sender, _receiver) = sync_channel(CHANNEL_CAPACITY);
    let error = run_reader(
        "/dev/cu.native-piezo-missing-test-port".into(),
        sender,
        Arc::clone(&control),
        None,
    )
    .expect_err("a missing serial port must fail with a typed open error");
    assert!(matches!(
        &error,
        PiezoReaderError::OpenPort { port, .. }
            if port.as_str() == "/dev/cu.native-piezo-missing-test-port"
    ));
    assert!(matches!(
        std::error::Error::source(&error),
        Some(source) if source.downcast_ref::<serialport::Error>().is_some()
    ));
    assert!(
        error
            .to_string()
            .starts_with("cannot open piezo serial port /dev/cu.native-piezo-missing-test-port: ")
    );
    assert!(matches!(
        control.phase(),
        PiezoPhase::Failed { port, message }
            if port == "/dev/cu.native-piezo-missing-test-port"
                && message.starts_with(
                    "cannot open piezo serial port /dev/cu.native-piezo-missing-test-port: "
                )
    ));
}

#[test]
fn shutdown_error_variants_preserve_display_and_transition_source() {
    let failed = PiezoShutdownError::Failed {
        port: "fake".into(),
        message: "piezo serial read failed".into(),
    };
    assert_eq!(failed.to_string(), "piezo serial read failed");
    assert!(std::error::Error::source(&failed).is_none());
    let transition = PiezoShutdownError::Phase {
        port: "fake".into(),
        source: PiezoTransitionError::InvalidTransition {
            from: "Connecting { port: \"fake\" }".into(),
            to: "Absent".into(),
        },
    };
    assert_eq!(
        transition.to_string(),
        "cannot clear piezo phase after shutdown: invalid piezo phase transition from Connecting { port: \"fake\" } to Absent"
    );
    assert!(matches!(
        std::error::Error::source(&transition),
        Some(source) if source.downcast_ref::<PiezoTransitionError>().is_some()
    ));
}

#[test]
fn piezo_error_types_are_thread_safe_std_errors() {
    fn assert_error<E: std::error::Error + Send + Sync + 'static>() {}
    assert_error::<PiezoDiscoveryError>();
    assert_error::<PiezoStartError>();
    assert_error::<PiezoShutdownError>();
    assert_error::<PiezoReaderError>();
    assert_error::<PiezoBatchDeliveryError>();
}

#[test]
fn control_stopping_state_preserves_last_phase_until_acknowledged() {
    let control = phase::PiezoControl::active(PiezoPhase::Connecting { port: "p".into() });
    assert!(!control.is_stop_requested());
    control
        .transition(PiezoPhase::Streaming { port: "p".into() })
        .unwrap();
    control.request_stop();
    assert!(control.is_stop_requested());
    assert_eq!(control.phase(), PiezoPhase::Streaming { port: "p".into() });
    control.transition(PiezoPhase::Absent).unwrap();
    assert_eq!(control.phase(), PiezoPhase::Absent);
    assert!(control.is_stop_requested());
}

#[test]
fn latch_failure_records_first_error_and_enters_failed_phase() {
    let control = phase::PiezoControl::active(PiezoPhase::Absent);
    control.latch_failure("p", "first failure".into()).unwrap();
    assert!(matches!(
        control.phase(),
        PiezoPhase::Failed { port, message } if port == "p" && message == "first failure"
    ));
    control.latch_failure("p", "second failure".into()).unwrap();
    assert_eq!(control.last_error().as_deref(), Some("first failure"));
    assert!(matches!(
        control.phase(),
        PiezoPhase::Failed { message, .. } if message == "first failure"
    ));
}

#[test]
fn shutdown_write_failure_latches_failed_phase_and_error() {
    for fail_flush in [false, true] {
        let control = Arc::new(PiezoControl::active(PiezoPhase::Connecting {
            port: "fake".into(),
        }));
        let (sender, _receiver) = sync_channel(CHANNEL_CAPACITY);
        let clock = ManualClock::new();
        let waiter = ManualWaiter { clock: &clock };
        let mut link = FakeLink::new(
            &clock,
            Arc::clone(&control),
            vec![FakeStreamAction::Stop {
                delay: Duration::ZERO,
            }],
            None,
        );
        if fail_flush {
            link.fail_stop_flush = Some("injected stop flush failure");
        } else {
            link.fail_stop_write = Some("injected stop write failure");
        }
        let error = run_link(
            &mut link,
            control.as_ref(),
            "fake",
            &clock,
            &waiter,
            &sender,
            None,
        )
        .expect_err("failure is surfaced through the typed reader error");
        let source = std::error::Error::source(&error)
            .and_then(|source| source.downcast_ref::<PiezoCoreError>())
            .expect("piezo reader error preserves the piezo core source");
        let expected = if fail_flush {
            "injected stop flush failure"
        } else {
            "injected stop write failure"
        };
        assert!(matches!(
            &error,
            PiezoReaderError::Poll { port, .. } if port.as_str() == "fake"
        ));
        assert!(source.message.contains("cannot stop piezo device fake"));
        assert!(source.message.contains(expected));
        assert!(matches!(
            control.phase(),
            PiezoPhase::Failed { port, message }
                if port == "fake"
                    && message.contains("cannot stop piezo device fake")
                    && message.contains(expected)
        ));
        assert!(
            control
                .last_error()
                .is_some_and(|error| error.contains(expected))
        );
    }
}

#[test]
fn tick_unwrapper_never_regresses_on_small_backward_jitter() {
    let mut unwrapper = TickUnwrapper::default();
    assert_eq!(unwrapper.push(1_000), 1_000);
    assert_eq!(unwrapper.push(900), 1_000);
    assert_eq!(unwrapper.push(950), 1_000);
    assert_eq!(unwrapper.push(1_050), 1_050);
    assert_eq!(unwrapper.push(1_070), 1_070);
}

#[test]
fn line_buffer_drops_oversized_lines_and_resynchronises_on_newline() {
    let mut lines = LineBuffer::default();
    lines.push(&vec![b'A'; 2_000]);
    lines.push(b"\n123,456\n");
    assert_eq!(lines.take_lines(), vec!["123,456".to_owned()]);
}

#[test]
fn stalled_piezo_consumer_fails_batch_delivery_without_blocking() {
    let (sender, receiver) = sync_channel(1);
    let clock = ManualClock::new();
    let mut buffers = BatchBuffers::new();
    let mut started = clock.now();
    buffers.push(PiezoSample {
        device_us: 10,
        raw: 100,
        host_mono_ns: 20,
    });
    send_batch(&sender, &mut buffers, &mut started, clock.now()).unwrap();
    assert!(buffers.is_empty());
    buffers.push(PiezoSample {
        device_us: 30,
        raw: 200,
        host_mono_ns: 40,
    });
    let error = send_batch(&sender, &mut buffers, &mut started, clock.now())
        .expect_err("a full bounded channel must fail visibly");
    assert_eq!(error, PiezoBatchDeliveryError::ConsumerStalled);
    assert!(error.to_string().contains("consumer stalled"));
    assert!(buffers.is_empty());
    drop(receiver);
}

#[test]
fn dropped_piezo_consumer_fails_batch_delivery_with_typed_condition() {
    let (sender, receiver) = sync_channel(1);
    drop(receiver);
    let clock = ManualClock::new();
    let mut buffers = BatchBuffers::new();
    let mut started = clock.now();
    buffers.push(PiezoSample {
        device_us: 30,
        raw: 200,
        host_mono_ns: 40,
    });
    let error = send_batch(&sender, &mut buffers, &mut started, clock.now())
        .expect_err("a dropped bounded channel must fail visibly");
    assert_eq!(error, PiezoBatchDeliveryError::ConsumerDropped);
    assert_eq!(error.to_string(), "piezo batch consumer dropped");
    assert!(buffers.is_empty());
}

#[test]
fn batch_buffers_reuse_recycled_capacity_without_per_batch_reallocation() {
    let (sender, receiver) = sync_channel(1);
    let (recycler, recycled) = recycle_channel();
    let clock = ManualClock::new();
    let mut buffers = BatchBuffers::with_recycler(recycled);
    let mut started = clock.now();
    let mut pointers = Vec::new();
    for round in 0..3u64 {
        for index in 0..BATCH_CAPACITY {
            if index == 0 {
                assert_eq!(buffers.capacity(), 0);
            }
            buffers.push(PiezoSample {
                device_us: round * BATCH_CAPACITY as u64 + index as u64,
                raw: index as u16,
                host_mono_ns: round,
            });
            if index == 0 {
                assert_eq!(buffers.capacity(), BATCH_CAPACITY);
            }
            if round == 0 && index == 0 {
                pointers.push(buffers.samples_ptr());
            }
        }
        assert_eq!(buffers.capacity(), BATCH_CAPACITY);
        assert_eq!(buffers.samples_ptr(), pointers[0]);
        send_batch(&sender, &mut buffers, &mut started, clock.now()).unwrap();
        assert!(buffers.is_empty());
        let batch = receiver.try_recv().expect("batch was sent");
        assert_eq!(batch.samples.len(), BATCH_CAPACITY);
        assert_eq!(batch.samples.as_ptr(), pointers[0]);
        recycler.recycle(batch);
    }
}

#[test]
fn continuous_sub_capacity_stream_flushes_batches_at_max_age() {
    let control = Arc::new(PiezoControl::active(PiezoPhase::Connecting {
        port: "fake".into(),
    }));
    let mut actions: Vec<FakeStreamAction> = (0..12u32)
        .map(|index| FakeStreamAction::Data {
            delay: Duration::from_millis(10),
            bytes: sample_bytes(100 + index * 10, index as u16),
        })
        .collect();
    actions.push(FakeStreamAction::Stop {
        delay: Duration::from_millis(10),
    });
    let (clock, stats, batches) = run_scripted_batches(&control, actions, None);
    assert!(clock.elapsed() >= Duration::from_millis(120));
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].samples.len(), 6);
    assert_eq!(batches[1].samples.len(), 6);
    assert_eq!(batches[0].samples[0].raw, 0);
    assert_eq!(batches[1].samples[5].raw, 11);
    assert_eq!(stats.writes[0], b"\x03\x03\x04");
    assert!(stats.writes.contains(&b"s\n".to_vec()));
    assert!(stats.writes.contains(&b"\x03".to_vec()));
    assert!(stats.flushes >= 3);
    assert_eq!(control.phase(), PiezoPhase::Absent);
}

#[test]
fn partial_batch_flushes_at_deadline_before_later_sample() {
    let control = Arc::new(PiezoControl::active(PiezoPhase::Connecting {
        port: "fake".into(),
    }));
    let actions = vec![
        FakeStreamAction::Data {
            delay: Duration::ZERO,
            bytes: sample_bytes(100, 1),
        },
        FakeStreamAction::Data {
            delay: Duration::from_millis(70),
            bytes: sample_bytes(200, 2),
        },
        FakeStreamAction::Stop {
            delay: Duration::from_millis(10),
        },
    ];
    let (_, _, batches) = run_scripted_batches(&control, actions, None);
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].samples.len(), 1);
    assert_eq!(batches[0].samples[0].raw, 1);
    assert_eq!(batches[1].samples.len(), 1);
    assert_eq!(batches[1].samples[0].raw, 2);
}

#[test]
fn zero_length_reads_back_off_and_flush_at_batch_age() {
    let control = Arc::new(PiezoControl::active(PiezoPhase::Connecting {
        port: "fake".into(),
    }));
    let actions = vec![
        FakeStreamAction::Data {
            delay: Duration::ZERO,
            bytes: sample_bytes(100, 1),
        },
        FakeStreamAction::ZeroReads { count: 8 },
        FakeStreamAction::Data {
            delay: Duration::ZERO,
            bytes: sample_bytes(200, 2),
        },
        FakeStreamAction::Stop {
            delay: Duration::ZERO,
        },
    ];
    let (clock, stats, batches) = run_scripted_batches(&control, actions, None);
    assert!(clock.elapsed() >= BATCH_MAX_AGE);
    assert!(stats.stream_reads <= 12, "{}", stats.stream_reads);
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].samples.len(), 1);
    assert_eq!(batches[0].samples[0].raw, 1);
    assert_eq!(batches[1].samples.len(), 1);
    assert_eq!(batches[1].samples[0].raw, 2);
}

#[test]
fn reader_failure_wakes_supervisor_with_failed_phase() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let observed_for_wake = Arc::clone(&observed);
    let control = Arc::new_cyclic(|weak: &std::sync::Weak<PiezoControl>| {
        let weak = weak.clone();
        PiezoControl::active_with_wake(
            PiezoPhase::Connecting {
                port: "fake".into(),
            },
            Some(Arc::new(move || {
                if let Some(control) = weak.upgrade() {
                    observed_for_wake
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(control.phase());
                }
            })),
        )
    });
    let (_, _, batches) = run_scripted_batches(
        &control,
        Vec::new(),
        Some("simulated serial failure".into()),
    );
    assert!(batches.is_empty());
    assert!(matches!(
        control.phase(),
        PiezoPhase::Failed { port, message }
            if port == "fake" && message.contains("simulated serial failure")
    ));
    let phases = observed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(!phases.is_empty());
    assert!(matches!(
        phases.last(),
        Some(PiezoPhase::Failed { port, message })
            if port == "fake" && message.contains("simulated serial failure")
    ));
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
    let micropython_cdc = serialport::SerialPortInfo {
        port_name: "/dev/cu.usbmodem1101".into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x0005,
            serial_number: Some("50543165407c961c".into()),
            manufacturer: Some("MicroPython".into()),
            product: Some("MicroPython Board in FS mode".into()),
        }),
    };
    assert!(port_is_piezo(&micropython_cdc));
    let error = select_piezo_port(vec![micropython_cdc])
        .expect_err("generic RP2040 CDC requires confirmation");
    assert!(matches!(
        &error,
        PiezoDiscoveryError::UnconfirmedCandidates { candidates }
            if candidates
                .iter()
                .map(String::as_str)
                .eq(["/dev/cu.usbmodem1101"])
    ));
    assert_eq!(
        error.to_string(),
        "unconfirmed piezo serial port candidates (generic RP2040 CDC or MicroPython device requires explicit piezo product identification): /dev/cu.usbmodem1101"
    );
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

fn piezo_port(port_name: &str, serial_number: Option<&str>) -> serialport::SerialPortInfo {
    serialport::SerialPortInfo {
        port_name: port_name.into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x101F,
            serial_number: serial_number.map(str::to_owned),
            manufacturer: Some("MicroPython".into()),
            product: Some("Board in FS mode".into()),
        }),
    }
}

fn generic_rp2040_port(port_name: &str, serial_number: Option<&str>) -> serialport::SerialPortInfo {
    serialport::SerialPortInfo {
        port_name: port_name.into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x0005,
            serial_number: serial_number.map(str::to_owned),
            manufacturer: Some("MicroPython".into()),
            product: Some("MicroPython Board in FS mode".into()),
        }),
    }
}

fn explicit_product_piezo_port(
    port_name: &str,
    serial_number: Option<&str>,
) -> serialport::SerialPortInfo {
    serialport::SerialPortInfo {
        port_name: port_name.into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x0005,
            serial_number: serial_number.map(str::to_owned),
            manufacturer: Some("MicroPython".into()),
            product: Some("Piezo RP2040 Capture".into()),
        }),
    }
}

#[test]
fn discovery_collapses_cu_tty_siblings_of_one_piezo_device() {
    let selected = select_piezo_port(vec![
        piezo_port("/dev/tty.usbmodem12101", Some("50543165407c961c")),
        piezo_port("/dev/cu.usbmodem12101", Some("50543165407c961c")),
    ])
    .expect("cu/tty siblings are one device");
    assert_eq!(selected.as_deref(), Some("/dev/cu.usbmodem12101"));
}

#[test]
fn discovery_collapses_cu_tty_siblings_without_serial_number() {
    for ports in [
        vec![
            piezo_port("/dev/cu.usbmodem12101", None),
            piezo_port("/dev/tty.usbmodem12101", None),
        ],
        vec![
            piezo_port("/dev/tty.usbmodem12101", None),
            piezo_port("/dev/cu.usbmodem12101", None),
        ],
    ] {
        let selected = select_piezo_port(ports).expect("node aliases are one device");
        assert_eq!(selected.as_deref(), Some("/dev/cu.usbmodem12101"));
    }
}

#[test]
fn discovery_prefers_callout_node_in_any_enumeration_order() {
    for ports in [
        vec![
            piezo_port("/dev/cu.usbmodem12101", Some("serial-a")),
            piezo_port("/dev/tty.usbmodem12101", Some("serial-a")),
        ],
        vec![
            piezo_port("/dev/tty.usbmodem12101", Some("serial-a")),
            piezo_port("/dev/cu.usbmodem12101", Some("serial-a")),
        ],
    ] {
        let selected = select_piezo_port(ports).expect("cu/tty aliases collapse");
        assert_eq!(selected.as_deref(), Some("/dev/cu.usbmodem12101"));
    }
    let tty_only = select_piezo_port(vec![piezo_port("/dev/tty.usbmodem12101", Some("serial-a"))])
        .expect("a single tty node is unambiguous");
    assert_eq!(tty_only.as_deref(), Some("/dev/tty.usbmodem12101"));
}

#[test]
fn discovery_rejects_distinct_piezo_devices_without_guessing() {
    let error = select_piezo_port(vec![
        piezo_port("/dev/cu.usbmodem12101", Some("serial-a")),
        piezo_port("/dev/tty.usbmodem12101", Some("serial-a")),
        piezo_port("/dev/cu.usbmodem12102", Some("serial-b")),
    ])
    .expect_err("two physical devices remain ambiguous");
    assert!(matches!(
        &error,
        PiezoDiscoveryError::MultipleCandidates { candidates }
            if candidates
                .iter()
                .map(String::as_str)
                .eq(["/dev/cu.usbmodem12101", "/dev/cu.usbmodem12102"])
    ));
    assert_eq!(
        error.to_string(),
        "multiple piezo serial port candidates: /dev/cu.usbmodem12101, /dev/cu.usbmodem12102"
    );
}

#[test]
fn discovery_reports_distinct_devices_deterministically_in_any_order() {
    let ports = vec![
        piezo_port("/dev/tty.usbmodem12102", Some("serial-b")),
        piezo_port("/dev/cu.usbmodem12101", Some("serial-a")),
        piezo_port("/dev/tty.usbmodem12101", Some("serial-a")),
        piezo_port("/dev/cu.usbmodem12102", Some("serial-b")),
    ];
    let error = select_piezo_port(ports).expect_err("two physical devices remain ambiguous");
    assert!(matches!(
        &error,
        PiezoDiscoveryError::MultipleCandidates { candidates }
            if candidates
                .iter()
                .map(String::as_str)
                .eq(["/dev/cu.usbmodem12101", "/dev/cu.usbmodem12102"])
    ));
    assert_eq!(
        error.to_string(),
        "multiple piezo serial port candidates: /dev/cu.usbmodem12101, /dev/cu.usbmodem12102"
    );

    let serialless_siblings = vec![
        piezo_port("/dev/cu.usbmodem12102", None),
        piezo_port("/dev/tty.usbmodem12101", None),
        piezo_port("/dev/cu.usbmodem12101", None),
        piezo_port("/dev/tty.usbmodem12102", None),
    ];
    let error =
        select_piezo_port(serialless_siblings).expect_err("two physical devices remain ambiguous");
    assert!(matches!(
        &error,
        PiezoDiscoveryError::MultipleCandidates { candidates }
            if candidates
                .iter()
                .map(String::as_str)
                .eq(["/dev/cu.usbmodem12101", "/dev/cu.usbmodem12102"])
    ));
    assert_eq!(
        error.to_string(),
        "multiple piezo serial port candidates: /dev/cu.usbmodem12101, /dev/cu.usbmodem12102"
    );
}

#[test]
fn discovery_prefers_specific_piezo_usb_identity_over_fallback_identity() {
    let specific = serialport::SerialPortInfo {
        port_name: "/dev/cu.usbmodem-special".into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x101F,
            serial_number: Some("piezo".into()),
            manufacturer: None,
            product: None,
        }),
    };
    let fallback = serialport::SerialPortInfo {
        port_name: "/dev/cu.usbmodem-fallback".into(),
        port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid: 0x2E8A,
            pid: 0x0005,
            serial_number: Some("other".into()),
            manufacturer: Some("MicroPython".into()),
            product: Some("MicroPython Board in FS mode".into()),
        }),
    };
    let selected = select_piezo_port(vec![fallback, specific]).expect("priority selection");
    assert_eq!(selected.as_deref(), Some("/dev/cu.usbmodem-special"));
}

#[test]
fn discovery_rejects_unconfirmed_generic_rp2040_candidates_without_guessing() {
    let error = select_piezo_port(vec![
        generic_rp2040_port("/dev/tty.usbmodem1101", Some("serial-g")),
        generic_rp2040_port("/dev/cu.usbmodem1101", Some("serial-g")),
        generic_rp2040_port("/dev/cu.usbmodem1102", Some("serial-h")),
    ])
    .expect_err("generic RP2040 CDC candidates remain unconfirmed");
    assert!(matches!(
        &error,
        PiezoDiscoveryError::UnconfirmedCandidates { candidates }
            if candidates
                .iter()
                .map(String::as_str)
                .eq(["/dev/cu.usbmodem1101", "/dev/cu.usbmodem1102"])
    ));
    assert_eq!(
        error.to_string(),
        "unconfirmed piezo serial port candidates (generic RP2040 CDC or MicroPython device requires explicit piezo product identification): /dev/cu.usbmodem1101, /dev/cu.usbmodem1102"
    );
}

#[test]
fn spool_record_length_overflow_preserves_conversion_source() {
    let source = u32::try_from(u64::MAX).expect_err("u64 max exceeds u32");
    let error = PiezoSpoolError::RecordLengthOverflow {
        bytes: usize::MAX,
        limit: MAX_PIEZO_SPOOL_RECORD_BYTES,
        source,
    };
    assert!(matches!(
        std::error::Error::source(&error),
        Some(source) if source.downcast_ref::<std::num::TryFromIntError>().is_some()
    ));
    assert!(error.to_string().contains("cannot be encoded"));
}

#[test]
fn discovery_prefers_explicit_piezo_product_over_generic_rp2040_in_any_order() {
    let orders = [
        vec![
            explicit_product_piezo_port("/dev/cu.usbmodemP", Some("piezo-serial")),
            generic_rp2040_port("/dev/cu.usbmodemG", Some("generic-serial")),
        ],
        vec![
            generic_rp2040_port("/dev/cu.usbmodemG", Some("generic-serial")),
            explicit_product_piezo_port("/dev/cu.usbmodemP", Some("piezo-serial")),
        ],
    ];
    for ports in orders {
        let selected = select_piezo_port(ports).expect("explicit piezo product is confirmed");
        assert_eq!(selected.as_deref(), Some("/dev/cu.usbmodemP"));
    }
}
