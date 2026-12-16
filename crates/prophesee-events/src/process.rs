use std::{
    io,
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

#[cfg(test)]
use std::num::NonZeroU32;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessId(NonZeroU32);

#[cfg(test)]
impl ProcessId {
    pub(crate) fn new(raw: u32) -> Result<Self, String> {
        NonZeroU32::new(raw)
            .map(Self)
            .ok_or_else(|| "Rerun viewer spawn did not return an owned child process".to_string())
    }

    fn raw(self) -> u32 {
        self.0.get()
    }
}

pub(crate) enum ProcessGuard {
    #[cfg(test)]
    Armed(ProcessId),
    Disarmed,
}

impl ProcessGuard {
    #[cfg(test)]
    pub(crate) fn armed(pid: ProcessId) -> Self {
        Self::Armed(pid)
    }

    pub(crate) fn disarmed() -> Self {
        Self::Disarmed
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        #[cfg(test)]
        if let Self::Armed(pid) = *self {
            terminate_process_group(pid);
        }
        let _ = self;
    }
}

#[cfg(all(test, unix))]
fn terminate_process_group(pid: ProcessId) {
    let raw = pid.raw() as i32;
    unsafe {
        libc::kill(-raw, libc::SIGTERM);
    }
    let mut status = 0;
    loop {
        let result = unsafe { libc::waitpid(raw, &mut status, 0) };
        if result == raw || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            break;
        }
    }
}

#[cfg(all(test, not(unix)))]
fn terminate_process_group(_pid: ProcessId) {}

struct ChildExitWatch {
    kqueue: libc::c_int,
}

impl ChildExitWatch {
    fn new(pid: u32) -> io::Result<Self> {
        let kqueue = unsafe { libc::kqueue() };
        if kqueue < 0 {
            return Err(io::Error::last_os_error());
        }
        let watch = Self { kqueue };
        let change = libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let result = unsafe {
            libc::kevent(
                watch.kqueue,
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(watch)
    }

    fn wait(&self, timeout: Duration) -> io::Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            let timeout = libc::timespec {
                tv_sec: remaining.as_secs() as libc::time_t,
                tv_nsec: remaining.subsec_nanos() as libc::c_long,
            };
            let mut event = std::mem::MaybeUninit::<libc::kevent>::zeroed();
            let result = unsafe {
                libc::kevent(
                    self.kqueue,
                    std::ptr::null(),
                    0,
                    event.as_mut_ptr(),
                    1,
                    &timeout,
                )
            };
            if result >= 0 {
                return Ok(result > 0);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

impl Drop for ChildExitWatch {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.kqueue);
        }
    }
}

enum ChildState {
    Running {
        child: Child,
        watch: Option<ChildExitWatch>,
    },
    Released,
}

pub(crate) struct OwnedChild {
    state: ChildState,
}

impl OwnedChild {
    pub(crate) fn spawn(command: &mut Command) -> io::Result<Self> {
        let mut child = command.spawn()?;
        let watch = match ChildExitWatch::new(child.id()) {
            Ok(watch) => Some(watch),
            Err(error) => {
                if child.try_wait()?.is_some() {
                    None
                } else {
                    return Err(match stop_child(&mut child) {
                        Ok(()) => error,
                        Err(cleanup) => io::Error::new(error.kind(), format!("{error}; {cleanup}")),
                    });
                }
            }
        };
        Ok(Self {
            state: ChildState::Running { child, watch },
        })
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match &mut self.state {
            ChildState::Running { child, .. } => child.try_wait(),
            ChildState::Released => Ok(None),
        }
    }

    pub(crate) fn wait_timeout(&mut self, timeout: Duration) -> io::Result<Option<ExitStatus>> {
        let ChildState::Running { child, watch } = &mut self.state else {
            return Ok(None);
        };
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if timeout.is_zero() {
            return Ok(None);
        }
        let Some(watch) = watch.as_ref() else {
            return Err(io::Error::other("child exit notification is unavailable"));
        };
        if !watch.wait(timeout)? {
            return Ok(None);
        }
        child.wait().map(Some)
    }

    pub(crate) fn release(&mut self) {
        let previous = std::mem::replace(&mut self.state, ChildState::Released);
        drop(previous);
    }

    pub(crate) fn terminate(&mut self) -> Result<(), String> {
        let previous = std::mem::replace(&mut self.state, ChildState::Released);
        if let ChildState::Running { mut child, .. } = previous {
            stop_child(&mut child)
        } else {
            Ok(())
        }
    }
}

fn stop_child(child: &mut Child) -> Result<(), String> {
    let mut errors = Vec::new();
    match child.try_wait() {
        Ok(Some(_)) => return Ok(()),
        Ok(None) => {}
        Err(error) => errors.push(format!("cannot inspect owned child: {error}")),
    }
    if let Err(error) = child.kill()
        && error.kind() != io::ErrorKind::NotFound
    {
        errors.push(format!("cannot kill owned child: {error}"));
    }
    if let Err(error) = child.wait() {
        errors.push(format!("cannot reap owned child: {error}"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let ChildState::Running { child, .. } = &mut self.state
            && let Err(error) = stop_child(child)
        {
            eprintln!("prophesee-events: {error}");
        }
    }
}

pub(crate) fn parent_pid() -> u32 {
    unsafe { libc::getppid() as u32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminate_reaps_running_owned_child_and_reports_success() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 30"]);
        let mut child = OwnedChild::spawn(&mut command).expect("spawn owned child fixture");
        assert_eq!(child.terminate(), Ok(()));
        assert_eq!(child.terminate(), Ok(()));
    }

    #[test]
    fn terminate_accepts_already_exited_owned_child() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exit 0"]);
        let mut child = OwnedChild::spawn(&mut command).expect("spawn owned child fixture");
        assert!(
            child
                .wait_timeout(Duration::from_secs(5))
                .expect("watch child exit")
                .is_some()
        );
        assert_eq!(child.terminate(), Ok(()));
    }
}
