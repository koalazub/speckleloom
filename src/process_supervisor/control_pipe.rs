use std::{
    io::{self, Write},
    os::fd::AsRawFd,
    time::{Duration, Instant},
};

enum ControlPipeState<W> {
    Open(W),
    Closed,
}

pub(super) struct ControlPipe<W> {
    state: ControlPipeState<W>,
    timeout: Duration,
}

impl<W: Write + AsRawFd> ControlPipe<W> {
    pub(super) fn new(input: W) -> io::Result<Self> {
        crate::unix_lifecycle::set_nonblocking(input.as_raw_fd())?;
        Ok(Self {
            state: ControlPipeState::Open(input),
            timeout: Duration::from_millis(250),
        })
    }

    pub(super) fn send(&mut self, packet: &[u8]) -> io::Result<()> {
        if packet.len() > crate::capture_protocol::MAX_ENVELOPE_BYTES + std::mem::size_of::<u32>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "control packet exceeds 4 MiB",
            ));
        }
        let result = match &mut self.state {
            ControlPipeState::Open(input) => {
                write_until(input, packet, Instant::now() + self.timeout)
            }
            ControlPipeState::Closed => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "control pipe is closed",
                ));
            }
        };
        if result.is_err() {
            self.state = ControlPipeState::Closed;
        }
        result
    }
}

fn write_until(
    input: &mut (impl Write + AsRawFd),
    mut packet: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    while !packet.is_empty() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "control packet delivery timed out",
            ));
        }
        match input.write(packet) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "control pipe stopped accepting bytes",
                ));
            }
            Ok(written) => packet = &packet[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let timeout_ms = remaining
                    .as_nanos()
                    .div_ceil(1_000_000)
                    .min(i32::MAX as u128) as i32;
                let mut poll = libc::pollfd {
                    fd: input.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let result = unsafe { libc::poll(&mut poll, 1, timeout_ms) };
                if result < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                } else if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "control reader disconnected",
                    ));
                }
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
        let (input, mut reader) = UnixStream::pair().unwrap();
        let mut pipe = ControlPipe::new(input).unwrap();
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
        reader.read_to_end(&mut written).unwrap();
        assert!(!written.is_empty());
        assert!(written.len() < crate::capture_protocol::MAX_ENVELOPE_BYTES);
    }

    #[test]
    fn ready_control_delivery_preserves_bytes_and_rejects_oversized_packets() {
        let (input, mut reader) = UnixStream::pair().unwrap();
        let mut pipe = ControlPipe::new(input).unwrap();
        assert_eq!(
            pipe.send(&vec![
                0;
                crate::capture_protocol::MAX_ENVELOPE_BYTES
                    + std::mem::size_of::<u32>()
                    + 1
            ])
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidInput
        );
        pipe.send(b"complete packet").unwrap();
        let mut received = [0; 15];
        reader.read_exact(&mut received).unwrap();
        assert_eq!(&received, b"complete packet");
    }
}
