use std::{
    collections::VecDeque,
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

use super::transport::ControlEvent;

const OUTPUT_QUEUE_LIMIT: usize = 64;
const OUTPUT_CONTROL_BYTE_LIMIT: usize = 1024 * 1024;
const OUTPUT_STALL_TIMEOUT: Duration = Duration::from_secs(3);
const OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug)]
pub(super) struct OutputLimits {
    pub(super) control_count_limit: usize,
    pub(super) control_byte_limit: usize,
    pub(super) stall_timeout: Duration,
    pub(super) drain_timeout: Duration,
}

impl Default for OutputLimits {
    fn default() -> Self {
        Self {
            control_count_limit: OUTPUT_QUEUE_LIMIT,
            control_byte_limit: OUTPUT_CONTROL_BYTE_LIMIT,
            stall_timeout: OUTPUT_STALL_TIMEOUT,
            drain_timeout: OUTPUT_DRAIN_TIMEOUT,
        }
    }
}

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
    limits: OutputLimits,
    owners: AtomicUsize,
}

#[derive(Default)]
struct OutputState {
    control: VecDeque<Vec<u8>>,
    control_bytes: usize,
    frame: Option<Vec<u8>>,
    piezo: Option<Vec<u8>>,
    closed: bool,
    failed: Option<String>,
    dropped_frames: u64,
    drain_deadline: Option<Instant>,
}

enum OutputTarget {
    Descriptor(RawFd),
    #[cfg(test)]
    Stream(Box<dyn std::io::Write + Send>),
}

impl OutputShared {
    fn new(limits: OutputLimits) -> Self {
        Self {
            state: Mutex::new(OutputState::default()),
            changed: Condvar::new(),
            limits,
            owners: AtomicUsize::new(1),
        }
    }

    fn write_deadline(&self, initial: Instant) -> Instant {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain_deadline
            .map_or(initial, |deadline| initial.min(deadline))
    }

    fn wait_next_packet(&self) -> Option<Vec<u8>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let Some(packet) = state.control.pop_front() {
                state.control_bytes = state.control_bytes.saturating_sub(packet.len());
                return Some(packet);
            }
            if let Some(packet) = state.frame.take() {
                return Some(packet);
            }
            if let Some(packet) = state.piezo.take() {
                return Some(packet);
            }
            if state.closed {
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
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.failed {
            return Err(error.clone());
        }
        if state.closed {
            return Err("protocol output is closed".to_owned());
        }
        if state.control.len() >= self.shared.limits.control_count_limit {
            return Err("protocol control output queue is full".to_owned());
        }
        if state.control_bytes.saturating_add(packet.len()) > self.shared.limits.control_byte_limit
        {
            return Err("protocol control output byte limit exceeded".to_owned());
        }
        state.control_bytes = state.control_bytes.saturating_add(packet.len());
        state.control.push_back(packet);
        drop(state);
        self.shared.changed.notify_one();
        Ok(())
    }

    pub(super) fn send_frame(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.failed {
            return Err(error.clone());
        }
        if state.closed {
            return Err("protocol output is closed".to_owned());
        }
        if state.frame.is_some() {
            state.dropped_frames = state.dropped_frames.saturating_add(1);
        }
        state.frame = Some(packet);
        drop(state);
        self.shared.changed.notify_one();
        Ok(())
    }

    pub(super) fn send_piezo(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.failed {
            return Err(error.clone());
        }
        if state.closed {
            return Err("protocol output is closed".to_owned());
        }
        state.piezo = Some(packet);
        drop(state);
        self.shared.changed.notify_one();
        Ok(())
    }

    pub(super) fn discard_frame(&self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.frame.take().is_some() {
            state.dropped_frames = state.dropped_frames.saturating_add(1);
        }
    }

    pub(super) fn close(&self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.closed = true;
        state
            .drain_deadline
            .get_or_insert_with(|| Instant::now() + self.shared.limits.drain_timeout);
        drop(state);
        self.shared.changed.notify_all();
    }

    pub(super) fn failed(&self) -> Option<String> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .failed
            .clone()
    }

    pub(super) fn dropped_frames(&self) -> u64 {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .dropped_frames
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
        let initial_deadline = Instant::now() + shared.limits.stall_timeout;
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
            let mut state = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let recorded = state.failed.get_or_insert_with(|| failure.clone()).clone();
            state.closed = true;
            state.control.clear();
            state.control_bytes = 0;
            state.frame = None;
            state.piezo = None;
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
            let mut state = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let failure = state.failed.get_or_insert(recorded);
            failure.push_str(&format!("; worker notification failed: {reason}"));
            shared.changed.notify_all();
        }
    }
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
