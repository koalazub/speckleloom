use std::{
    io::{self, Write},
    os::fd::{AsRawFd, RawFd},
    time::{Duration, Instant},
};

use supervisor_core::{ControlPipeCore, ControlWriteFault, WriteProgress};

use super::{duration_ns, elapsed_ns};

const CONTROL_TIMEOUT: Duration = Duration::from_millis(250);

enum ControlPipeState<W> {
    Open(W),
    Closed,
}

pub(super) struct ControlPipe<W> {
    state: ControlPipeState<W>,
    core: ControlPipeCore,
    timeout: Duration,
    origin: Instant,
}

impl<W: Write + AsRawFd> ControlPipe<W> {
    pub(super) fn new(input: W) -> io::Result<Self> {
        crate::unix_lifecycle::set_nonblocking(
            input.as_raw_fd(),
            crate::unix_lifecycle::NonBlocking::Enabled,
        )?;
        Ok(Self {
            state: ControlPipeState::Open(input),
            core: ControlPipeCore::new(
                duration_ns(CONTROL_TIMEOUT),
                crate::capture_protocol::MAX_ENVELOPE_PACKET_BYTES,
                crate::capture_protocol::MAX_ENVELOPE_PACKET_BYTES,
            ),
            timeout: CONTROL_TIMEOUT,
            origin: Instant::now(),
        })
    }

    pub(super) fn send(&mut self, packet: &[u8]) -> io::Result<()> {
        if packet.len() > crate::capture_protocol::MAX_ENVELOPE_PACKET_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "control packet exceeds 4 MiB payload limit",
            ));
        }
        self.core.set_timeout_ns(duration_ns(self.timeout));
        let origin = self.origin;
        let result = match &mut self.state {
            ControlPipeState::Open(input) => write_until(input, &mut self.core, origin, packet),
            ControlPipeState::Closed => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "control pipe is closed",
            )),
        };
        if result.is_err() {
            self.core.close();
            self.state = ControlPipeState::Closed;
        }
        result
    }
}

fn control_fault_error(fault: ControlWriteFault) -> io::Error {
    match fault {
        ControlWriteFault::Oversized { .. } => io::Error::new(
            io::ErrorKind::InvalidInput,
            "control packet exceeds 4 MiB payload limit",
        ),
        ControlWriteFault::Busy { .. } => {
            io::Error::new(io::ErrorKind::WouldBlock, fault.to_string())
        }
        ControlWriteFault::Closed => {
            io::Error::new(io::ErrorKind::BrokenPipe, "control pipe is closed")
        }
        ControlWriteFault::BrokenPipe => {
            io::Error::new(io::ErrorKind::BrokenPipe, "control reader disconnected")
        }
        ControlWriteFault::TimedOut => {
            io::Error::new(io::ErrorKind::TimedOut, "control packet delivery timed out")
        }
        ControlWriteFault::WriteZero => io::Error::new(
            io::ErrorKind::WriteZero,
            "control pipe stopped accepting bytes",
        ),
        ControlWriteFault::QueueFull { .. } => {
            io::Error::new(io::ErrorKind::InvalidInput, fault.to_string())
        }
    }
}

fn wait_writable(fd: RawFd, core: &mut ControlPipeCore, origin: Instant) -> io::Result<()> {
    let now = elapsed_ns(origin, Instant::now());
    let timeout_ms = match core.deadline_ns() {
        Some(deadline) => match i32::try_from(deadline.saturating_sub(now).div_ceil(1_000_000)) {
            Ok(millis) => millis,
            Err(_) => i32::MAX,
        },
        None => -1,
    };
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    let result = unsafe { libc::poll(&mut poll, 1, timeout_ms) };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
        return Ok(());
    }
    if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
        core.peer_closed();
        let now = elapsed_ns(origin, Instant::now());
        if let Err(fault) = core.poll_write(0, now) {
            return Err(control_fault_error(fault));
        }
        return Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "control reader disconnected",
        ));
    }
    Ok(())
}

fn write_until(
    input: &mut (impl Write + AsRawFd),
    core: &mut ControlPipeCore,
    origin: Instant,
    packet: &[u8],
) -> io::Result<()> {
    let now = elapsed_ns(origin, Instant::now());
    if let Err(fault) = core.enqueue(packet, now) {
        return Err(control_fault_error(fault));
    }
    while core.queued_bytes() > 0 {
        let now = elapsed_ns(origin, Instant::now());
        match core.poll_write(0, now) {
            Ok(WriteProgress::WouldBlock { .. }) => {}
            Ok(WriteProgress::Complete { written: 0 }) => return Ok(()),
            Ok(WriteProgress::Complete { .. } | WriteProgress::Partial { .. }) => {}
            Err(fault) => return Err(control_fault_error(fault)),
        }
        let written = {
            let remaining = core.remaining_bytes();
            input.write(remaining)
        };
        match written {
            Ok(0) => {
                let fault = core.fail_write_zero();
                return Err(control_fault_error(fault));
            }
            Ok(written) => {
                let now = elapsed_ns(origin, Instant::now());
                if let Err(fault) = core.poll_write(written, now) {
                    return Err(control_fault_error(fault));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_writable(input.as_raw_fd(), core, origin)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, os::unix::net::UnixStream};

    #[test]
    fn stalled_control_delivery_is_bounded_and_closes_a_partial_stream() {
        let (input, mut reader) = UnixStream::pair().expect("control pipe test operation");
        let mut pipe = ControlPipe::new(input).expect("control pipe test operation");
        pipe.timeout = Duration::from_millis(30);
        let started = Instant::now();
        let error = pipe
            .send(&vec![1; crate::capture_protocol::MAX_ENVELOPE_BYTES])
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(
            pipe.send(b"next").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        let mut written = Vec::new();
        reader
            .read_to_end(&mut written)
            .expect("control pipe test operation");
        assert!(!written.is_empty());
        assert!(written.len() < crate::capture_protocol::MAX_ENVELOPE_BYTES);
    }

    #[test]
    fn ready_control_delivery_preserves_bytes_and_rejects_oversized_packets() {
        let (input, mut reader) = UnixStream::pair().expect("control pipe test operation");
        let mut pipe = ControlPipe::new(input).expect("control pipe test operation");
        let oversized = crate::capture_protocol::MAX_ENVELOPE_PACKET_BYTES + 1;
        assert_eq!(
            pipe.send(&vec![0; oversized]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        pipe.send(b"complete packet")
            .expect("control pipe test operation");
        let mut received = [0; 15];
        reader
            .read_exact(&mut received)
            .expect("control pipe test operation");
        assert_eq!(&received, b"complete packet");
    }

    #[test]
    fn partial_nonblocking_delivery_completes_in_order_with_a_concurrent_reader() {
        let (input, mut reader) = UnixStream::pair().expect("control pipe test operation");
        let mut pipe = ControlPipe::new(input).expect("control pipe test operation");
        let packet = (0..(1024 * 1024))
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let expected = packet.clone();
        let reader_thread = std::thread::spawn(move || {
            let mut received = vec![0; expected.len()];
            reader
                .read_exact(&mut received)
                .expect("control pipe test operation");
            received
        });
        pipe.send(&packet).expect("control pipe test operation");
        let received = reader_thread.join().expect("control pipe test operation");
        assert_eq!(received, packet);
    }

    #[test]
    fn disconnected_reader_closes_the_control_pipe_typed() {
        let (input, reader) = UnixStream::pair().expect("control pipe test operation");
        drop(reader);
        let mut pipe = ControlPipe::new(input).expect("control pipe test operation");
        let error = pipe.send(b"packet").unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
        ));
        assert_eq!(
            pipe.send(b"again").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
