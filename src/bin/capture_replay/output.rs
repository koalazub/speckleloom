use std::{
    io,
    os::fd::RawFd,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use native_replay::replay_core::{OutputQueue, ReplayTime};

use super::transport::ControlEvent;

pub(super) use native_replay::replay_core::OutputLimits;

pub(super) trait IntoControlPacket {
    fn into_control_packet(self) -> Vec<u8>;
}

impl IntoControlPacket for Vec<u8> {
    fn into_control_packet(self) -> Vec<u8> {
        self
    }
}

impl IntoControlPacket for &[u8] {
    fn into_control_packet(self) -> Vec<u8> {
        self.to_vec()
    }
}

impl<const N: usize> IntoControlPacket for &[u8; N] {
    fn into_control_packet(self) -> Vec<u8> {
        self.to_vec()
    }
}

pub(super) struct OutputBus {
    shared: Arc<OutputShared>,
    wake: SyncSender<ControlEvent>,
}

struct OutputShared {
    state: Mutex<OutputState>,
    changed: Condvar,
    origin: Instant,
    owners: AtomicUsize,
}

struct OutputState {
    queue: OutputQueue,
}

impl OutputShared {
    fn new(limits: OutputLimits) -> Self {
        Self {
            state: Mutex::new(OutputState {
                queue: OutputQueue::new(limits),
            }),
            changed: Condvar::new(),
            origin: Instant::now(),
            owners: AtomicUsize::new(1),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, OutputState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn core_time(&self, instant: Instant) -> ReplayTime {
        ReplayTime::from_duration_saturating(instant.saturating_duration_since(self.origin))
    }

    fn instant_at(&self, time: ReplayTime) -> Instant {
        self.origin + Duration::from_nanos(time.nanoseconds())
    }

    fn write_deadline(&self, initial: Instant) -> Instant {
        let state = self.lock();
        let initial_core = self.core_time(initial);
        self.instant_at(state.queue.write_deadline(initial_core))
    }

    fn wait_next_packet(&self) -> Option<Vec<u8>> {
        let mut state = self.lock();
        loop {
            if let Some(packet) = state.queue.next_packet() {
                return Some(packet.bytes);
            }
            if state.queue.is_closed() {
                return None;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

impl OutputBus {
    pub(super) fn start(
        wake: SyncSender<ControlEvent>,
    ) -> Result<(Self, thread::JoinHandle<()>), String> {
        Self::start_target(
            wake,
            OutputTarget::Descriptor(libc::STDOUT_FILENO),
            OutputLimits::default(),
        )
    }

    #[cfg(test)]
    pub(super) fn start_with<W: std::io::Write + Send + 'static>(
        wake: SyncSender<ControlEvent>,
        writer: W,
    ) -> Result<(Self, thread::JoinHandle<()>), String> {
        Self::start_target(
            wake,
            OutputTarget::Stream(Box::new(writer)),
            OutputLimits::default(),
        )
    }

    fn start_target(
        wake: SyncSender<ControlEvent>,
        target: OutputTarget,
        limits: OutputLimits,
    ) -> Result<(Self, thread::JoinHandle<()>), String> {
        let shared = Arc::new(OutputShared::new(limits));
        let bus = Self {
            shared: Arc::clone(&shared),
            wake: wake.clone(),
        };
        let thread = thread::Builder::new()
            .name("replay-output-writer".to_owned())
            .spawn(move || output_writer(shared, target, wake))
            .map_err(|error| format!("cannot start replay output writer: {error}"))?;
        Ok((bus, thread))
    }

    pub(super) fn wake(&self) -> SyncSender<ControlEvent> {
        self.wake.clone()
    }

    pub(super) fn send_control<P: IntoControlPacket>(&self, packet: P) -> Result<(), String> {
        let packet = packet.into_control_packet();
        let mut state = self.shared.lock();
        state
            .queue
            .enqueue_control(packet)
            .map_err(|error| error.to_string())?;
        drop(state);
        self.shared.changed.notify_one();
        Ok(())
    }

    pub(super) fn send_frame(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self.shared.lock();
        state
            .queue
            .offer_frame(packet)
            .map_err(|error| error.to_string())?;
        drop(state);
        self.shared.changed.notify_one();
        Ok(())
    }

    pub(super) fn send_piezo(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self.shared.lock();
        state
            .queue
            .offer_piezo(packet)
            .map_err(|error| error.to_string())?;
        drop(state);
        self.shared.changed.notify_one();
        Ok(())
    }

    pub(super) fn discard_frame(&self) {
        self.shared.lock().queue.discard_frame();
    }

    pub(super) fn close(&self) {
        let mut state = self.shared.lock();
        let now = self.shared.core_time(Instant::now());
        state.queue.close(now);
        drop(state);
        self.shared.changed.notify_all();
    }

    pub(super) fn failed(&self) -> Option<String> {
        self.shared.lock().queue.failed().map(str::to_owned)
    }

    pub(super) fn dropped_frames(&self) -> u64 {
        self.shared.lock().queue.dropped_frames()
    }
}

impl Clone for OutputBus {
    fn clone(&self) -> Self {
        self.shared.owners.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: Arc::clone(&self.shared),
            wake: self.wake.clone(),
        }
    }
}

impl Drop for OutputBus {
    fn drop(&mut self) {
        if self.shared.owners.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.close();
        }
    }
}

fn stalled_output() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "protocol output stalled")
}

fn write_fd_packet(
    fd: RawFd,
    packet: &[u8],
    shared: &OutputShared,
    initial_deadline: Instant,
) -> io::Result<()> {
    let mut offset = 0;
    while offset < packet.len() {
        let deadline = shared.write_deadline(initial_deadline);
        if Instant::now() >= deadline {
            return Err(stalled_output());
        }
        let written = match crate::unix_lifecycle::write_descriptor(fd, &packet[offset..]) {
            Ok(written) => written,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(stalled_output());
                }
                crate::unix_lifecycle::wait_writable(fd, remaining)?;
                continue;
            }
            Err(error) => return Err(error),
        };
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "protocol output wrote no bytes",
            ));
        }
        offset = offset.checked_add(written).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "protocol output offset overflow",
            )
        })?;
    }
    Ok(())
}

fn run_output_writer(shared: &OutputShared, target: &mut OutputTarget) -> io::Result<()> {
    match target {
        OutputTarget::Descriptor(fd) => crate::unix_lifecycle::set_nonblocking(
            *fd,
            crate::unix_lifecycle::NonBlocking::Enabled,
        )?,
        #[cfg(test)]
        OutputTarget::Stream(_) => {}
    }
    loop {
        let Some(packet) = shared.wait_next_packet() else {
            return Ok(());
        };
        let initial_deadline = Instant::now() + shared.lock().queue.limits().stall_timeout;
        match target {
            OutputTarget::Descriptor(fd) => {
                write_fd_packet(*fd, &packet, shared, initial_deadline)?;
            }
            #[cfg(test)]
            OutputTarget::Stream(writer) => {
                writer.write_all(&packet)?;
                writer.flush()?;
            }
        }
    }
}

fn output_writer(
    shared: Arc<OutputShared>,
    mut target: OutputTarget,
    wake: SyncSender<ControlEvent>,
) {
    if let Err(error) = run_output_writer(&shared, &mut target) {
        let failure = format!("protocol output failed: {error}");
        let recorded = {
            let mut state = shared.lock();
            let recorded = state.queue.record_failure(failure);
            shared.changed.notify_all();
            recorded
        };
        let notification_failure = match wake.try_send(ControlEvent::OutputFailed(recorded.clone()))
        {
            Ok(()) => None,
            Err(TrySendError::Full(_)) => Some("worker wake queue is full"),
            Err(TrySendError::Disconnected(_)) => Some("worker wake receiver is disconnected"),
        };
        if let Some(reason) = notification_failure {
            let mut state = shared.lock();
            state.queue.append_failure_note(recorded, reason);
            shared.changed.notify_all();
        }
    }
}

enum OutputTarget {
    Descriptor(RawFd),
    #[cfg(test)]
    Stream(Box<dyn std::io::Write + Send>),
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        os::fd::{AsRawFd, OwnedFd},
        sync::mpsc,
        thread,
    };

    use super::*;

    struct CollectingWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for CollectingWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("sink failure"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn queue_test_bus(limits: OutputLimits) -> (OutputBus, mpsc::Receiver<ControlEvent>) {
        let (wake, receiver) = mpsc::sync_channel(4);
        let bus = OutputBus {
            shared: Arc::new(OutputShared::new(limits)),
            wake,
        };
        (bus, receiver)
    }

    fn full_pipe() -> (OwnedFd, OwnedFd) {
        let (reader, writer) = crate::unix_lifecycle::pipe_pair().unwrap();
        crate::unix_lifecycle::set_nonblocking(
            writer.as_raw_fd(),
            crate::unix_lifecycle::NonBlocking::Enabled,
        )
        .expect("nonblocking pipe writer");
        let payload = [0_u8; 64 * 1024];
        loop {
            match crate::unix_lifecycle::write_descriptor(writer.as_raw_fd(), &payload) {
                Ok(written) => assert!(written > 0),
                Err(error) => {
                    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                    break;
                }
            }
        }
        (reader, writer)
    }

    #[test]
    fn control_queue_bounds_count_bytes_and_closed_state() {
        let (bus, _receiver) = queue_test_bus(OutputLimits {
            control_count_limit: 2,
            control_byte_limit: 1024,
            ..OutputLimits::default()
        });
        bus.send_control(b"a".as_slice()).expect("first packet");
        bus.send_control(vec![b'b', b'c']).expect("second packet");
        assert_eq!(
            bus.send_control(b"d".as_slice()).unwrap_err(),
            "protocol control output queue is full"
        );

        let (byte_bus, _byte_receiver) = queue_test_bus(OutputLimits {
            control_count_limit: 8,
            control_byte_limit: 4,
            ..OutputLimits::default()
        });
        byte_bus
            .send_control(vec![1_u8, 2, 3])
            .expect("byte packet");
        assert_eq!(
            byte_bus.send_control(vec![4_u8, 5]).unwrap_err(),
            "protocol control output byte limit exceeded"
        );
        byte_bus.close();
        assert_eq!(
            byte_bus.send_control(vec![6_u8]).unwrap_err(),
            "protocol output is closed"
        );
    }

    #[test]
    fn stalled_descriptor_output_fails_within_deadline_and_wakes_worker() {
        let (_reader, writer) = full_pipe();
        let (wake_sender, wake_receiver) = mpsc::sync_channel(4);
        let limits = OutputLimits {
            stall_timeout: Duration::from_millis(25),
            drain_timeout: Duration::from_secs(2),
            ..OutputLimits::default()
        };
        let (bus, writer_thread) = OutputBus::start_target(
            wake_sender,
            OutputTarget::Descriptor(writer.as_raw_fd()),
            limits,
        )
        .expect("output writer");
        bus.send_control(vec![1_u8, 2, 3, 4])
            .expect("queued packet");
        let event = wake_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("output failure wake");
        let ControlEvent::OutputFailed(message) = event else {
            panic!("expected output failure, got {event:?}");
        };
        assert!(message.contains("stalled"), "unexpected failure: {message}");
        assert_eq!(bus.failed().as_deref(), Some(message.as_str()));
        let send_error = bus
            .send_control(vec![5_u8])
            .expect_err("failed output must reject packets");
        assert!(send_error.contains("stalled"));
        writer_thread.join().expect("writer thread");
    }

    #[test]
    fn closing_output_cancels_a_stalled_writer_within_drain_timeout() {
        let (_reader, writer) = full_pipe();
        let (wake_sender, wake_receiver) = mpsc::sync_channel(4);
        let limits = OutputLimits {
            stall_timeout: Duration::from_secs(5),
            drain_timeout: Duration::from_millis(25),
            ..OutputLimits::default()
        };
        let (bus, writer_thread) = OutputBus::start_target(
            wake_sender,
            OutputTarget::Descriptor(writer.as_raw_fd()),
            limits,
        )
        .expect("output writer");
        bus.send_control(vec![1_u8, 2, 3]).expect("queued packet");
        let closed_at = Instant::now();
        bus.close();
        let event = wake_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("cancelled output failure");
        let ControlEvent::OutputFailed(message) = event else {
            panic!("expected output failure, got {event:?}");
        };
        assert!(
            closed_at.elapsed() < Duration::from_secs(1),
            "close did not cancel stalled write promptly"
        );
        assert!(message.contains("stalled"), "unexpected failure: {message}");
        writer_thread.join().expect("writer thread");
    }

    #[test]
    fn stream_output_preserves_control_packet_order_and_framing() {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let (wake_sender, _wake_receiver) = mpsc::sync_channel(4);
        let (bus, writer_thread) =
            OutputBus::start_with(wake_sender, CollectingWriter(Arc::clone(&bytes)))
                .expect("output writer");
        bus.send_control(vec![1_u8, 2, 3]).expect("first packet");
        bus.send_control(b"hello".as_slice())
            .expect("second packet");
        bus.close();
        writer_thread.join().expect("writer thread");
        assert_eq!(
            &*bytes.lock().expect("collected bytes"),
            b"\x01\x02\x03hello"
        );
    }

    #[test]
    fn dropping_last_bus_handle_drains_and_joins_writer() {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let (wake_sender, _wake_receiver) = mpsc::sync_channel(4);
        let (bus, writer_thread) =
            OutputBus::start_with(wake_sender, CollectingWriter(Arc::clone(&bytes)))
                .expect("output writer");
        let clone = bus.clone();
        bus.send_control(vec![7_u8, 8, 9]).expect("queued packet");
        drop(clone);
        drop(bus);
        writer_thread.join().expect("writer thread");
        assert_eq!(&*bytes.lock().expect("collected bytes"), &[7_u8, 8, 9]);
    }

    #[test]
    fn worker_wake_failure_is_latched_with_output_failure() {
        for disconnected in [false, true] {
            let (wake_sender, wake_receiver) = mpsc::sync_channel(if disconnected { 1 } else { 0 });
            if disconnected {
                drop(wake_receiver);
            }
            let (bus, writer_thread) = OutputBus::start_target(
                wake_sender,
                OutputTarget::Stream(Box::new(FailingWriter)),
                OutputLimits::default(),
            )
            .expect("output writer");
            bus.send_control(vec![1, 2, 3]).expect("queued packet");
            writer_thread.join().expect("writer thread");
            let failure = bus.failed().expect("latched output failure");
            assert!(failure.contains("sink failure"), "{failure}");
            assert!(failure.contains("worker notification failed"), "{failure}");
            if disconnected {
                assert!(failure.contains("disconnected"), "{failure}");
            } else {
                assert!(failure.contains("full"), "{failure}");
            }
        }
    }

    #[test]
    fn descriptor_writer_preserves_large_packet_across_partial_writes() {
        let (reader, writer) = crate::unix_lifecycle::pipe_pair().unwrap();
        let expected = (0..256 * 1024)
            .map(|index| u8::try_from(index % 251).expect("pattern byte"))
            .collect::<Vec<_>>();
        let expected_read = expected.clone();
        let reader_thread = thread::spawn(move || {
            let mut received = vec![0_u8; expected_read.len()];
            let mut offset = 0;
            while offset < received.len() {
                match crate::unix_lifecycle::read_descriptor(
                    reader.as_raw_fd(),
                    &mut received[offset..],
                ) {
                    Ok(0) => panic!("pipe read ended before the full packet"),
                    Ok(read) => {
                        offset = offset.checked_add(read).expect("read offset");
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => panic!("pipe read ended before the full packet: {error}"),
                }
            }
            received
        });
        let (wake_sender, _wake_receiver) = mpsc::sync_channel(4);
        let (bus, writer_thread) = OutputBus::start_target(
            wake_sender,
            OutputTarget::Descriptor(writer.as_raw_fd()),
            OutputLimits::default(),
        )
        .expect("output writer");
        bus.send_control(expected.clone()).expect("large packet");
        bus.close();
        writer_thread.join().expect("writer thread");
        let received = reader_thread.join().expect("reader thread");
        assert_eq!(received, expected);
    }
}
