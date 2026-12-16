use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloseOnExec {
    Enabled,
    #[allow(dead_code)]
    Disabled,
}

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

    pub(crate) fn register(
        &self,
        ident: usize,
        filter: i16,
        flags: u16,
        fflags: u32,
    ) -> io::Result<()> {
        self.register_changes(&[event(ident, filter, flags, fflags)])
    }

    pub(crate) fn register_changes(&self, changes: &[libc::kevent]) -> io::Result<()> {
        loop {
            let result = unsafe {
                libc::kevent(
                    self.0.as_raw_fd(),
                    changes.as_ptr(),
                    changes.len() as libc::c_int,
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
        events: &mut [libc::kevent],
        timeout: Option<Duration>,
    ) -> io::Result<usize> {
        let deadline = timeout.map(|value| Instant::now() + value);
        loop {
            let remaining =
                deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            let timeout = remaining.map(timespec);
            let count = unsafe {
                libc::kevent(
                    self.0.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as libc::c_int,
                    timeout
                        .as_ref()
                        .map_or(std::ptr::null(), |value| value as *const _),
                )
            };
            if count >= 0 {
                return Ok(count as usize);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

fn timespec(value: Duration) -> libc::timespec {
    libc::timespec {
        tv_sec: value.as_secs() as libc::time_t,
        tv_nsec: value.subsec_nanos().into(),
    }
}

pub(crate) fn event(ident: usize, filter: i16, flags: u16, fflags: u32) -> libc::kevent {
    libc::kevent {
        ident: ident as libc::uintptr_t,
        filter,
        flags,
        fflags,
        data: 0,
        udata: std::ptr::null_mut(),
    }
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

pub(crate) fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{CloseOnExec, set_cloexec};
    use std::{
        io::Write,
        os::fd::AsRawFd,
        process::{Command, Stdio},
    };

    #[test]
    fn close_on_exec_mode_is_an_explicit_typed_control() {
        let mut file = tempfile::tempfile().unwrap();
        let descriptor = file.as_raw_fd();
        set_cloexec(descriptor, CloseOnExec::Enabled).unwrap();
        let enabled = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
        assert_ne!(enabled & libc::FD_CLOEXEC, 0);
        set_cloexec(descriptor, CloseOnExec::Disabled).unwrap();
        let disabled = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
        assert_eq!(disabled & libc::FD_CLOEXEC, 0);
        file.write_all(b"fixture").unwrap();
    }

    #[test]
    fn kqueue_wait_reports_zero_events_only_after_its_timeout_expires() {
        let queue = super::Kqueue::new().unwrap();
        let mut events = [super::event(0, 0, 0, 0); 2];
        let started = std::time::Instant::now();
        let count = queue
            .wait(&mut events, Some(std::time::Duration::from_millis(20)))
            .unwrap();
        assert_eq!(count, 0);
        assert!(started.elapsed() >= std::time::Duration::from_millis(10));
        let mut child = Command::new("/bin/sleep")
            .arg("0.05")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        queue
            .register(
                child.id() as usize,
                libc::EVFILT_PROC,
                libc::EV_ADD | libc::EV_ONESHOT,
                libc::NOTE_EXIT,
            )
            .unwrap();
        let count = queue.wait(&mut events, Some(std::time::Duration::from_secs(2)));
        let _ = child.wait();
        assert!(count.unwrap() >= 1);
    }
}
