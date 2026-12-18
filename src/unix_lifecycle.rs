#![allow(dead_code)]

use std::{
    fmt, io,
    ops::BitOr,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloseOnExec {
    Enabled,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NonBlocking {
    Enabled,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventFilter {
    Read,
    Write,
    User,
    Vnode,
    Proc,
    Signal,
    Unknown(i16),
}

impl EventFilter {
    fn raw(self) -> i16 {
        match self {
            Self::Read => libc::EVFILT_READ,
            Self::Write => libc::EVFILT_WRITE,
            Self::User => libc::EVFILT_USER,
            Self::Vnode => libc::EVFILT_VNODE,
            Self::Proc => libc::EVFILT_PROC,
            Self::Signal => libc::EVFILT_SIGNAL,
            Self::Unknown(raw) => raw,
        }
    }

    fn from_raw(raw: i16) -> Self {
        if raw == libc::EVFILT_READ {
            Self::Read
        } else if raw == libc::EVFILT_WRITE {
            Self::Write
        } else if raw == libc::EVFILT_USER {
            Self::User
        } else if raw == libc::EVFILT_VNODE {
            Self::Vnode
        } else if raw == libc::EVFILT_PROC {
            Self::Proc
        } else if raw == libc::EVFILT_SIGNAL {
            Self::Signal
        } else {
            Self::Unknown(raw)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EventFlags(u16);

impl EventFlags {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const ADD: Self = Self(libc::EV_ADD);
    pub(crate) const DELETE: Self = Self(libc::EV_DELETE);
    pub(crate) const ENABLE: Self = Self(libc::EV_ENABLE);
    pub(crate) const DISABLE: Self = Self(libc::EV_DISABLE);
    pub(crate) const ONESHOT: Self = Self(libc::EV_ONESHOT);
    pub(crate) const CLEAR: Self = Self(libc::EV_CLEAR);

    pub(crate) const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl BitOr for EventFlags {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EventFflags(u32);

impl EventFflags {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const WRITE: Self = Self(libc::NOTE_WRITE);
    pub(crate) const EXTEND: Self = Self(libc::NOTE_EXTEND);
    pub(crate) const ATTRIB: Self = Self(libc::NOTE_ATTRIB);
    pub(crate) const RENAME: Self = Self(libc::NOTE_RENAME);
    pub(crate) const DELETE: Self = Self(libc::NOTE_DELETE);
    pub(crate) const TRIGGER: Self = Self(libc::NOTE_TRIGGER);
    pub(crate) const EXIT: Self = Self(libc::NOTE_EXIT);
}

impl BitOr for EventFflags {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct Event {
    raw: libc::kevent,
}

impl Event {
    pub(crate) const fn empty() -> Self {
        Self {
            raw: libc::kevent {
                ident: 0,
                filter: 0,
                flags: 0,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            },
        }
    }

    pub(crate) fn new(
        ident: usize,
        filter: EventFilter,
        flags: EventFlags,
        fflags: EventFflags,
    ) -> io::Result<Self> {
        Ok(Self {
            raw: libc::kevent {
                ident,
                filter: filter.raw(),
                flags: flags.0,
                fflags: fflags.0,
                data: 0,
                udata: std::ptr::null_mut(),
            },
        })
    }

    pub(crate) fn descriptor(
        fd: RawFd,
        filter: EventFilter,
        flags: EventFlags,
        fflags: EventFflags,
    ) -> io::Result<Self> {
        Self::new(descriptor_ident(fd)?, filter, flags, fflags)
    }

    pub(crate) fn process(pid: u32, flags: EventFlags, fflags: EventFflags) -> io::Result<Self> {
        let ident = usize::try_from(pid).map_err(invalid_identifier)?;
        Self::new(ident, EventFilter::Proc, flags, fflags)
    }

    pub(crate) fn ident(self) -> usize {
        self.raw.ident
    }

    pub(crate) fn filter(self) -> EventFilter {
        EventFilter::from_raw(self.raw.filter)
    }

    pub(crate) fn flags(self) -> EventFlags {
        EventFlags(self.raw.flags)
    }

    pub(crate) fn fflags(self) -> EventFflags {
        EventFflags(self.raw.fflags)
    }

    pub(crate) fn data(self) -> isize {
        self.raw.data
    }

    pub(crate) fn matched_signal(self) -> Option<signals::Signal> {
        if self.filter() != EventFilter::Signal {
            return None;
        }
        let number = match i32::try_from(self.ident()) {
            Ok(number) => number,
            Err(_) => return None,
        };
        signals::Signal::from_number(number)
    }
}

impl fmt::Debug for Event {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Event")
            .field("ident", &self.ident())
            .field("filter", &self.filter())
            .field("flags", &self.flags())
            .field("fflags", &self.fflags())
            .field("data", &self.data())
            .finish()
    }
}

impl PartialEq for Event {
    fn eq(&self, other: &Self) -> bool {
        self.ident() == other.ident()
            && self.filter() == other.filter()
            && self.flags() == other.flags()
            && self.fflags() == other.fflags()
            && self.data() == other.data()
    }
}

impl Eq for Event {}

pub(crate) struct Kqueue(OwnedFd);

impl Kqueue {
    pub(crate) fn new() -> io::Result<Self> {
        let descriptor = unsafe { libc::kqueue() };
        if descriptor < 0 {
            return Err(io::Error::last_os_error());
        }
        let queue = Self(unsafe { OwnedFd::from_raw_fd(descriptor) });
        set_cloexec(queue.0.as_raw_fd(), CloseOnExec::Enabled)?;
        Ok(queue)
    }

    pub(crate) fn register(&self, change: Event) -> io::Result<()> {
        self.register_changes(std::slice::from_ref(&change))
    }

    pub(crate) fn register_changes(&self, changes: &[Event]) -> io::Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let count = libc::c_int::try_from(changes.len()).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("too many kqueue changes: {error}"),
            )
        })?;
        loop {
            let result = unsafe {
                libc::kevent(
                    self.0.as_raw_fd(),
                    changes.as_ptr().cast::<libc::kevent>(),
                    count,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            };
            if result >= 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    pub(crate) fn wait(
        &self,
        events: &mut [Event],
        timeout: Option<Duration>,
    ) -> io::Result<usize> {
        if events.is_empty() {
            return Ok(0);
        }
        let capacity = libc::c_int::try_from(events.len()).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("too many kqueue events: {error}"),
            )
        })?;
        let deadline = match timeout {
            Some(value) => Some(Instant::now().checked_add(value).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "descriptor wait timeout overflows the instant range",
                )
            })?),
            None => None,
        };
        loop {
            let remaining =
                deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            let timeout = match remaining {
                Some(value) => Some(timespec(value)?),
                None => None,
            };
            let timeout_pointer = match timeout.as_ref() {
                Some(value) => std::ptr::from_ref(value),
                None => std::ptr::null(),
            };
            let count = unsafe {
                libc::kevent(
                    self.0.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr().cast::<libc::kevent>(),
                    capacity,
                    timeout_pointer,
                )
            };
            if count >= 0 {
                let count = usize::try_from(count).map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid kqueue event count: {error}"),
                    )
                })?;
                if count > events.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "kqueue returned more events than requested",
                    ));
                }
                return Ok(count);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

fn invalid_identifier(error: impl fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("kqueue identifier is out of range: {error}"),
    )
}

pub(crate) fn descriptor_ident(fd: RawFd) -> io::Result<usize> {
    usize::try_from(fd).map_err(invalid_identifier)
}

fn invalid_timeout(error: impl fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("descriptor wait timeout is out of range: {error}"),
    )
}

fn timespec(value: Duration) -> io::Result<libc::timespec> {
    let seconds = libc::time_t::try_from(value.as_secs()).map_err(invalid_timeout)?;
    let nanos = libc::c_long::try_from(u64::from(value.subsec_nanos())).map_err(invalid_timeout)?;
    Ok(libc::timespec {
        tv_sec: seconds,
        tv_nsec: nanos,
    })
}

pub(crate) fn set_cloexec(fd: RawFd, mode: CloseOnExec) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    let updated = match mode {
        CloseOnExec::Enabled => flags | libc::FD_CLOEXEC,
        CloseOnExec::Disabled => flags & !libc::FD_CLOEXEC,
    };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, updated) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn set_nonblocking(fd: RawFd, mode: NonBlocking) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    let updated = match mode {
        NonBlocking::Enabled => flags | libc::O_NONBLOCK,
        NonBlocking::Disabled => flags & !libc::O_NONBLOCK,
    };
    if unsafe { libc::fcntl(fd, libc::F_SETFL, updated) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn write_descriptor(fd: RawFd, bytes: &[u8]) -> io::Result<usize> {
    if bytes.is_empty() {
        return Ok(0);
    }
    let written = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
    if written < 0 {
        return Err(io::Error::last_os_error());
    }
    usize::try_from(written).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("descriptor write count is out of range: {error}"),
        )
    })
}

pub(crate) fn read_descriptor(fd: RawFd, buffer: &mut [u8]) -> io::Result<usize> {
    if buffer.is_empty() {
        return Ok(0);
    }
    let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    usize::try_from(read).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("descriptor read count is out of range: {error}"),
        )
    })
}

pub(crate) fn wait_writable(fd: RawFd, timeout: Duration) -> io::Result<()> {
    let millis = timeout.as_millis().clamp(1, 100);
    let timeout_ms = libc::c_int::try_from(millis).map_err(invalid_timeout)?;
    let mut descriptor = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    let result = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) fn pipe_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut descriptors = [-1; 2];
    if unsafe { libc::pipe(descriptors.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let [reader_fd, writer_fd] = descriptors;
    let reader = unsafe { OwnedFd::from_raw_fd(reader_fd) };
    let writer = unsafe { OwnedFd::from_raw_fd(writer_fd) };
    Ok((reader, writer))
}

pub(crate) fn take_inherited_unix_stream(fd: RawFd) -> io::Result<UnixStream> {
    if fd <= libc::STDERR_FILENO {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "inherited descriptor overlaps standard I/O",
        ));
    }
    set_cloexec(fd, CloseOnExec::Enabled)?;
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    Ok(stream)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessGroupId(libc::pid_t);

impl ProcessGroupId {
    pub(crate) fn from_child_id(pid: u32) -> io::Result<Self> {
        let raw = libc::pid_t::try_from(pid).map_err(invalid_process_id)?;
        if raw <= 1 {
            return Err(invalid_process_id(pid));
        }
        Ok(Self(raw))
    }

    pub(crate) fn raw(self) -> libc::pid_t {
        self.0
    }
}

fn invalid_process_id(error: impl fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("process identifier is out of range: {error}"),
    )
}

pub(crate) fn configure_process_group(command: &mut Command) {
    command.process_group(0);
}

pub(crate) fn spawn_in_new_process_group(command: &mut Command) -> io::Result<Child> {
    configure_process_group(command);
    command.spawn()
}

pub(crate) fn signal_process_group(
    group: ProcessGroupId,
    signal: signals::Signal,
) -> io::Result<()> {
    let target = group
        .raw()
        .checked_neg()
        .ok_or_else(|| invalid_process_id(group.raw()))?;
    let result = unsafe { libc::kill(target, signal.number()) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn signal_process(pid: u32, signal: signals::Signal) -> io::Result<()> {
    let raw = libc::pid_t::try_from(pid).map_err(invalid_process_id)?;
    if raw <= 1 {
        return Err(invalid_process_id(pid));
    }
    let result = unsafe { libc::kill(raw, signal.number()) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn prepare_child_command(
    command: &mut Command,
    reset_signals: &'static [signals::Signal],
    inherited_fd: Option<RawFd>,
) {
    configure_process_group(command);
    if reset_signals.is_empty() && inherited_fd.is_none() {
        return;
    }
    unsafe {
        command.pre_exec(move || {
            for signal in reset_signals {
                signals::reset_to_default(*signal)?;
            }
            if let Some(fd) = inherited_fd {
                set_cloexec(fd, CloseOnExec::Disabled)?;
            }
            Ok(())
        });
    }
}

pub(crate) mod signals {
    use std::{io, os::unix::thread::JoinHandleExt, thread::JoinHandle};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Signal {
        Interrupt,
        Terminate,
        User1,
        Kill,
    }

    impl Signal {
        pub(crate) fn number(self) -> i32 {
            match self {
                Self::Interrupt => libc::SIGINT,
                Self::Terminate => libc::SIGTERM,
                Self::User1 => libc::SIGUSR1,
                Self::Kill => libc::SIGKILL,
            }
        }

        pub(crate) fn from_number(number: i32) -> Option<Self> {
            if number == libc::SIGINT {
                Some(Self::Interrupt)
            } else if number == libc::SIGTERM {
                Some(Self::Terminate)
            } else if number == libc::SIGUSR1 {
                Some(Self::User1)
            } else if number == libc::SIGKILL {
                Some(Self::Kill)
            } else {
                None
            }
        }
    }

    #[derive(Clone, Copy)]
    pub(crate) struct SignalSet {
        raw: libc::sigset_t,
    }

    impl SignalSet {
        pub(crate) fn empty() -> Self {
            let mut raw = unsafe { std::mem::zeroed::<libc::sigset_t>() };
            unsafe {
                libc::sigemptyset(&mut raw);
            }
            Self { raw }
        }

        pub(crate) fn with(signal: Signal) -> io::Result<Self> {
            let mut set = Self::empty();
            set.add(signal)?;
            Ok(set)
        }

        pub(crate) fn add(&mut self, signal: Signal) -> io::Result<()> {
            let result = unsafe { libc::sigaddset(&mut self.raw, signal.number()) };
            if result < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        pub(crate) fn contains(&self, signal: Signal) -> io::Result<bool> {
            let result = unsafe { libc::sigismember(&self.raw, signal.number()) };
            if result < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(result > 0)
            }
        }
    }

    pub(crate) struct BlockedSignalMask {
        previous: libc::sigset_t,
    }

    impl BlockedSignalMask {
        pub(crate) fn restore(self) -> io::Result<()> {
            let result = unsafe {
                libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous, std::ptr::null_mut())
            };
            check_mask_result(result)
        }
    }

    fn check_mask_result(code: libc::c_int) -> io::Result<()> {
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code))
        }
    }

    pub(crate) fn block(set: &SignalSet) -> io::Result<BlockedSignalMask> {
        let mut previous = unsafe { std::mem::zeroed::<libc::sigset_t>() };
        let result = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set.raw, &mut previous) };
        check_mask_result(result)?;
        Ok(BlockedSignalMask { previous })
    }

    pub(crate) fn unblock(signal: Signal) -> io::Result<()> {
        let set = SignalSet::with(signal)?;
        let result =
            unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, &set.raw, std::ptr::null_mut()) };
        check_mask_result(result)
    }

    pub(crate) fn current_mask() -> io::Result<SignalSet> {
        let mut raw = unsafe { std::mem::zeroed::<libc::sigset_t>() };
        let result =
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut raw) };
        check_mask_result(result)?;
        Ok(SignalSet { raw })
    }

    pub(crate) fn wait_for_signal(set: &SignalSet) -> io::Result<Signal> {
        let mut number = 0;
        let result = unsafe { libc::sigwait(&set.raw, &mut number) };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        Signal::from_number(number).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "signal wait returned an unexpected signal",
            )
        })
    }

    pub(crate) struct InstalledSignal {
        signal: Signal,
        previous: libc::sigaction,
    }

    impl InstalledSignal {
        pub(crate) fn restore(self) -> io::Result<()> {
            let result = unsafe {
                libc::sigaction(self.signal.number(), &self.previous, std::ptr::null_mut())
            };
            if result < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    }

    fn install(signal: Signal, handler: libc::sighandler_t) -> io::Result<InstalledSignal> {
        let mut action = unsafe { std::mem::zeroed::<libc::sigaction>() };
        let mut previous = unsafe { std::mem::zeroed::<libc::sigaction>() };
        action.sa_sigaction = handler;
        let result = unsafe { libc::sigaction(signal.number(), &action, &mut previous) };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(InstalledSignal { signal, previous })
        }
    }

    pub(crate) fn ignore(signal: Signal) -> io::Result<InstalledSignal> {
        install(signal, libc::SIG_IGN)
    }

    pub(crate) fn reset_to_default(signal: Signal) -> io::Result<()> {
        install(signal, libc::SIG_DFL).map(|_| ())
    }

    pub(crate) fn signal_thread(worker: &JoinHandle<()>, signal: Signal) -> io::Result<()> {
        let result = unsafe { libc::pthread_kill(worker.as_pthread_t(), signal.number()) };
        if result != 0 {
            Err(io::Error::from_raw_os_error(result))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CloseOnExec, Event, EventFflags, EventFilter, EventFlags, Kqueue, NonBlocking,
        read_descriptor, set_cloexec, set_nonblocking, write_descriptor,
    };
    use std::{
        io::Write,
        os::fd::AsRawFd,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    #[test]
    fn close_on_exec_mode_is_an_explicit_typed_control() {
        let mut file = tempfile::tempfile().expect("unix lifecycle test operation");
        let descriptor = file.as_raw_fd();
        set_cloexec(descriptor, CloseOnExec::Enabled).expect("unix lifecycle test operation");
        let enabled = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
        assert_ne!(enabled & libc::FD_CLOEXEC, 0);
        set_cloexec(descriptor, CloseOnExec::Disabled).expect("unix lifecycle test operation");
        let disabled = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
        assert_eq!(disabled & libc::FD_CLOEXEC, 0);
        file.write_all(b"fixture")
            .expect("unix lifecycle test operation");
    }

    #[test]
    fn kqueue_wait_reports_zero_events_only_after_its_timeout_expires() {
        let queue = Kqueue::new().expect("unix lifecycle test operation");
        let mut events = [Event::empty(); 2];
        let started = Instant::now();
        let count = queue
            .wait(&mut events, Some(Duration::from_millis(20)))
            .expect("unix lifecycle test operation");
        assert_eq!(count, 0);
        assert!(started.elapsed() >= Duration::from_millis(10));
        let mut child = Command::new("/bin/sleep")
            .arg("0.05")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("unix lifecycle test operation");
        queue
            .register(
                Event::process(
                    child.id(),
                    EventFlags::ADD | EventFlags::ONESHOT,
                    EventFflags::EXIT,
                )
                .expect("unix lifecycle test operation"),
            )
            .expect("unix lifecycle test operation");
        let count = queue.wait(&mut events, Some(Duration::from_secs(2)));
        child.wait().expect("reap kqueue test child");
        let count = count.expect("wait for child exit event");
        assert!(count >= 1);
        assert_eq!(
            events.first().expect("child exit event").ident(),
            usize::try_from(child.id()).expect("child identifier fits usize")
        );
        assert_eq!(events[0].filter(), EventFilter::Proc);
    }

    #[test]
    fn typed_events_preserve_filter_flags_and_fflags() {
        let event = Event::new(
            7,
            EventFilter::Vnode,
            EventFlags::ADD | EventFlags::ENABLE | EventFlags::CLEAR,
            EventFflags::WRITE | EventFflags::EXTEND | EventFflags::ATTRIB,
        )
        .expect("unix lifecycle test operation");
        assert_eq!(event.ident(), 7);
        assert_eq!(event.filter(), EventFilter::Vnode);
        assert!(event.flags().contains(EventFlags::ADD));
        assert!(event.flags().contains(EventFlags::ENABLE));
        assert!(event.flags().contains(EventFlags::CLEAR));
        assert_eq!(
            event.fflags(),
            EventFflags::WRITE | EventFflags::EXTEND | EventFflags::ATTRIB
        );
        assert_eq!(EventFilter::from_raw(200), EventFilter::Unknown(200));
        assert!(
            Event::descriptor(-1, EventFilter::Read, EventFlags::ADD, EventFflags::NONE).is_err()
        );
    }

    #[test]
    fn nonblocking_descriptor_helpers_preserve_mode_and_transfer_bytes() {
        let (reader, writer) = super::pipe_pair().expect("unix lifecycle test operation");
        set_nonblocking(reader.as_raw_fd(), NonBlocking::Enabled)
            .expect("unix lifecycle test operation");
        set_nonblocking(writer.as_raw_fd(), NonBlocking::Enabled)
            .expect("unix lifecycle test operation");
        let mut buffer = [0_u8; 1];
        let empty = read_descriptor(reader.as_raw_fd(), &mut buffer).unwrap_err();
        assert_eq!(empty.kind(), std::io::ErrorKind::WouldBlock);
        set_nonblocking(reader.as_raw_fd(), NonBlocking::Disabled)
            .expect("unix lifecycle test operation");
        set_nonblocking(writer.as_raw_fd(), NonBlocking::Disabled)
            .expect("unix lifecycle test operation");
        assert_eq!(
            write_descriptor(writer.as_raw_fd(), b"x").expect("unix lifecycle test operation"),
            1
        );
        assert_eq!(
            read_descriptor(reader.as_raw_fd(), &mut buffer)
                .expect("unix lifecycle test operation"),
            1
        );
        assert_eq!(buffer, [b'x']);
        assert_eq!(
            write_descriptor(writer.as_raw_fd(), b"").expect("unix lifecycle test operation"),
            0
        );
    }

    #[test]
    fn typed_signal_set_tracks_configured_signals() {
        let mut set = super::signals::SignalSet::empty();
        assert!(
            !set.contains(super::signals::Signal::Interrupt)
                .expect("unix lifecycle test operation")
        );
        set.add(super::signals::Signal::Interrupt)
            .expect("unix lifecycle test operation");
        assert!(
            set.contains(super::signals::Signal::Interrupt)
                .expect("unix lifecycle test operation")
        );
        assert!(
            !set.contains(super::signals::Signal::User1)
                .expect("unix lifecycle test operation")
        );
        assert_eq!(
            super::signals::Signal::from_number(libc::SIGUSR1),
            Some(super::signals::Signal::User1)
        );
    }
}
