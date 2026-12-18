use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read},
    os::fd::{AsRawFd, OwnedFd},
    process::{Child, ExitStatus},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use crate::unix_lifecycle::{
    Event, EventFflags, EventFilter, EventFlags, Kqueue, NonBlocking, set_nonblocking,
};

const CANCEL_EVENT: usize = 1;
const READ_BYTES: usize = 4096;
const DRAIN_BYTES_PER_TURN: usize = 32 * 1024;
const MAX_LINE_BYTES: usize = 4096;

#[derive(Clone, Copy)]
pub(super) struct Timeouts {
    pub interrupt_grace: Duration,
    pub pipe_drain_grace: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            interrupt_grace: Duration::from_secs(2),
            pipe_drain_grace: Duration::from_millis(500),
        }
    }
}

pub(super) struct Cancellation {
    requested: AtomicBool,
    queue: Kqueue,
}

impl Cancellation {
    pub(super) fn new() -> io::Result<Self> {
        let queue = Kqueue::new()?;
        queue.register(Event::new(
            CANCEL_EVENT,
            EventFilter::User,
            EventFlags::ADD | EventFlags::ENABLE | EventFlags::CLEAR,
            EventFflags::NONE,
        )?)?;
        Ok(Self {
            requested: AtomicBool::new(false),
            queue,
        })
    }

    pub(super) fn requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    pub(super) fn request(&self) -> io::Result<()> {
        self.requested.store(true, Ordering::Release);
        self.queue.register(Event::new(
            CANCEL_EVENT,
            EventFilter::User,
            EventFlags::NONE,
            EventFflags::TRIGGER,
        )?)
    }

    fn register(&self, changes: &[Event]) -> io::Result<()> {
        self.queue.register_changes(changes)
    }

    fn wait(&self, deadline: Option<Instant>) -> io::Result<()> {
        let mut events = [Event::empty(); 4];
        let timeout = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        self.queue.wait(&mut events, timeout)?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum OutputStream {
    Stdout,
    Stderr,
}

impl OutputStream {
    fn label(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

pub(super) struct OutputLine {
    pub text: String,
    pub truncated: bool,
}

#[derive(Default)]
struct LineBuffer {
    bytes: VecDeque<u8>,
    truncated: bool,
}

impl LineBuffer {
    fn push(&mut self, bytes: &[u8], mut emit: impl FnMut(OutputLine)) {
        for &byte in bytes {
            if byte == b'\n' {
                emit(self.finish());
            } else {
                if self.bytes.len() == MAX_LINE_BYTES {
                    self.bytes.pop_front();
                    self.truncated = true;
                }
                self.bytes.push_back(byte);
            }
        }
    }

    fn finish(&mut self) -> OutputLine {
        let text = String::from_utf8_lossy(self.bytes.make_contiguous()).into_owned();
        self.bytes.clear();
        OutputLine {
            text,
            truncated: std::mem::take(&mut self.truncated),
        }
    }

    fn has_partial_line(&self) -> bool {
        !self.bytes.is_empty() || self.truncated
    }
}

struct PipeDrain {
    pipe: Option<File>,
    stream: OutputStream,
    lines: LineBuffer,
    result: Result<(), String>,
}

impl PipeDrain {
    fn new(
        pipe: impl Into<OwnedFd>,
        stream: OutputStream,
        cancellation: &Cancellation,
    ) -> io::Result<Self> {
        let pipe = File::from(pipe.into());
        let descriptor = pipe.as_raw_fd();
        set_nonblocking(descriptor, NonBlocking::Enabled)?;
        cancellation.register(&[Event::descriptor(
            descriptor,
            EventFilter::Read,
            EventFlags::ADD | EventFlags::ENABLE,
            EventFflags::NONE,
        )?])?;
        Ok(Self {
            pipe: Some(pipe),
            stream,
            lines: LineBuffer::default(),
            result: Ok(()),
        })
    }

    fn drain(&mut self, output: &mut impl FnMut(OutputStream, OutputLine)) {
        let mut bytes = [0; READ_BYTES];
        let mut consumed = 0;
        while consumed < DRAIN_BYTES_PER_TURN {
            let Some(pipe) = self.pipe.as_mut() else {
                return;
            };
            match pipe.read(&mut bytes) {
                Ok(0) => {
                    self.close(output);
                    return;
                }
                Ok(count) => {
                    consumed += count;
                    let stream = self.stream;
                    let Some(chunk) = bytes.get(..count) else {
                        let message = format!(
                            "Could not read native event CLI {}: read count {count} exceeded the buffer",
                            self.stream.label()
                        );
                        self.result = Err(message.clone());
                        self.close(output);
                        output(
                            self.stream,
                            OutputLine {
                                text: message,
                                truncated: false,
                            },
                        );
                        return;
                    };
                    self.lines.push(chunk, |line| output(stream, line));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => return,
                Err(error) => {
                    let message = format!(
                        "Could not read native event CLI {}: {error}",
                        self.stream.label()
                    );
                    self.result = Err(message.clone());
                    self.close(output);
                    output(
                        self.stream,
                        OutputLine {
                            text: message,
                            truncated: false,
                        },
                    );
                    return;
                }
            }
        }
    }

    fn close(&mut self, output: &mut impl FnMut(OutputStream, OutputLine)) {
        if self.lines.has_partial_line() {
            output(self.stream, self.lines.finish());
        }
        self.pipe = None;
    }

    fn interrupt(&mut self, output: &mut impl FnMut(OutputStream, OutputLine)) {
        if self.pipe.is_some() {
            let message = format!(
                "Native event CLI {} stayed open after the CLI was reaped; stopped the inherited pipe drain at its deadline.",
                self.stream.label()
            );
            self.result = Err(message.clone());
            if self.lines.has_partial_line() {
                self.lines.truncated = true;
            }
            self.close(output);
            output(
                self.stream,
                OutputLine {
                    text: message,
                    truncated: false,
                },
            );
        }
    }
}

pub(super) struct Completion {
    pub status: ExitStatus,
    pub stdout_result: Result<(), String>,
    pub stderr_result: Result<(), String>,
}

pub(super) fn run(
    mut child: Child,
    cancellation: &Cancellation,
    timeouts: Timeouts,
    mut output: impl FnMut(OutputStream, OutputLine),
) -> Result<Completion, String> {
    match monitor(&mut child, cancellation, timeouts, &mut output) {
        Ok(completion) => Ok(completion),
        Err(error) => {
            let mut detail = format!("Native event CLI lifecycle failed: {error}");
            let reaped = child
                .try_wait()
                .map_err(|error| format!("{detail}; CLI reaping is unconfirmed: {error}"))?;
            if reaped.is_none()
                && let Err(error) = child.kill()
            {
                detail.push_str(&format!("; cleanup kill failed: {error}"));
            }
            let status = child
                .wait()
                .map_err(|error| format!("{detail}; CLI reaping is unconfirmed: {error}"))?;
            output(
                OutputStream::Stderr,
                OutputLine {
                    text: detail.clone(),
                    truncated: false,
                },
            );
            Ok(Completion {
                status,
                stdout_result: Err(detail),
                stderr_result: Ok(()),
            })
        }
    }
}

#[derive(Clone, Copy)]
enum CancellationProgress {
    NotRequested,
    Interrupted { kill_deadline: Instant },
    Killed,
}

#[derive(Clone, Copy)]
enum ChildState {
    Running {
        cancellation: CancellationProgress,
    },
    Exited {
        status: ExitStatus,
        drain_deadline: Instant,
    },
}

fn monitor(
    child: &mut Child,
    cancellation: &Cancellation,
    timeouts: Timeouts,
    output: &mut impl FnMut(OutputStream, OutputLine),
) -> io::Result<Completion> {
    let mut stdout = PipeDrain::new(
        child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("native event CLI stdout is not piped"))?,
        OutputStream::Stdout,
        cancellation,
    )?;
    let mut stderr = PipeDrain::new(
        child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("native event CLI stderr is not piped"))?,
        OutputStream::Stderr,
        cancellation,
    )?;
    let mut initial_status = child.try_wait()?;
    if initial_status.is_none()
        && let Err(error) = Event::process(
            child.id(),
            EventFlags::ADD | EventFlags::ENABLE | EventFlags::ONESHOT,
            EventFflags::EXIT,
        )
        .and_then(|change| cancellation.register(&[change]))
    {
        initial_status = child.try_wait()?;
        if initial_status.is_none() || error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error);
        }
    }
    let mut state = match initial_status {
        Some(status) => ChildState::Exited {
            status,
            drain_deadline: Instant::now() + timeouts.pipe_drain_grace,
        },
        None => ChildState::Running {
            cancellation: CancellationProgress::NotRequested,
        },
    };
    loop {
        let now = Instant::now();
        state = match state {
            ChildState::Running {
                cancellation: progress,
            } => match child.try_wait()? {
                Some(status) => ChildState::Exited {
                    status,
                    drain_deadline: now + timeouts.pipe_drain_grace,
                },
                None => {
                    let progress = match progress {
                        CancellationProgress::NotRequested if cancellation.requested() => {
                            if let Err(error) = crate::unix_lifecycle::signal_process(
                                child.id(),
                                crate::unix_lifecycle::signals::Signal::Interrupt,
                            ) && error.raw_os_error() != Some(libc::ESRCH)
                            {
                                return Err(error);
                            }
                            CancellationProgress::Interrupted {
                                kill_deadline: now + timeouts.interrupt_grace,
                            }
                        }
                        CancellationProgress::Interrupted { kill_deadline }
                            if now >= kill_deadline =>
                        {
                            child.kill()?;
                            output(
                                OutputStream::Stderr,
                                OutputLine {
                                    text: "Native event CLI did not exit within the interrupt grace period; killed only the owned CLI with SIGKILL.".into(),
                                    truncated: false,
                                },
                            );
                            CancellationProgress::Killed
                        }
                        progress => progress,
                    };
                    ChildState::Running {
                        cancellation: progress,
                    }
                }
            },
            ChildState::Exited {
                status,
                drain_deadline,
            } => {
                if now >= drain_deadline {
                    stdout.interrupt(output);
                    stderr.interrupt(output);
                }
                ChildState::Exited {
                    status,
                    drain_deadline,
                }
            }
        };
        stdout.drain(output);
        stderr.drain(output);
        let deadline = match state {
            ChildState::Exited {
                status,
                drain_deadline,
            } => {
                if stdout.pipe.is_none() && stderr.pipe.is_none() {
                    return Ok(Completion {
                        status,
                        stdout_result: stdout.result,
                        stderr_result: stderr.result,
                    });
                }
                Some(drain_deadline)
            }
            ChildState::Running { cancellation } => match cancellation {
                CancellationProgress::Interrupted { kill_deadline } => Some(kill_deadline),
                CancellationProgress::NotRequested | CancellationProgress::Killed => None,
            },
        };
        cancellation.wait(deadline)?;
    }
}

#[cfg(test)]
mod tests {
    use super::{LineBuffer, MAX_LINE_BYTES};

    #[test]
    fn split_utf8_and_malformed_bytes_are_decoded_lossily_after_line_assembly() {
        let mut buffer = LineBuffer::default();
        let mut lines = Vec::new();
        buffer.push(&[0xce], |line| lines.push(line));
        assert!(lines.is_empty());
        buffer.push(&[0xbc, b'\n', 0xff, b'\n'], |line| lines.push(line));
        assert_eq!(lines[0].text, "μ");
        assert_eq!(lines[1].text, "\u{fffd}");
        assert!(lines.iter().all(|line| !line.truncated));
        assert!(!buffer.has_partial_line());
    }

    #[test]
    fn huge_unterminated_lines_retain_only_a_fixed_byte_tail() {
        let mut buffer = LineBuffer::default();
        for _ in 0..256 {
            buffer.push(&[0xff; MAX_LINE_BYTES], |_| {
                panic!("unterminated line emitted too early")
            });
            assert_eq!(buffer.bytes.len(), MAX_LINE_BYTES);
            assert!(buffer.bytes.capacity() <= MAX_LINE_BYTES);
        }
        let line = buffer.finish();
        assert!(line.truncated);
        assert_eq!(line.text.len(), MAX_LINE_BYTES * 3);
        let mut lines = Vec::new();
        buffer.push(b"VISIBLE_SENTINEL\n", |line| lines.push(line));
        assert_eq!(lines[0].text, "VISIBLE_SENTINEL");
        assert!(!lines[0].truncated);
    }
}
