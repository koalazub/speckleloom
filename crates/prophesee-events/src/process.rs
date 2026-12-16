use std::{
    io,
    process::{Child, Command, ExitStatus},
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

enum ChildState {
    Running(Child),
    Released,
}

pub(crate) struct OwnedChild {
    state: ChildState,
}

impl OwnedChild {
    pub(crate) fn spawn(command: &mut Command) -> io::Result<Self> {
        command.spawn().map(|child| Self {
            state: ChildState::Running(child),
        })
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match &mut self.state {
            ChildState::Running(child) => child.try_wait(),
            ChildState::Released => Ok(None),
        }
    }

    pub(crate) fn release(&mut self) {
        let previous = std::mem::replace(&mut self.state, ChildState::Released);
        drop(previous);
    }

    pub(crate) fn terminate(&mut self) {
        let previous = std::mem::replace(&mut self.state, ChildState::Released);
        if let ChildState::Running(mut child) = previous {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let ChildState::Running(child) = &mut self.state {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub(crate) fn parent_pid() -> u32 {
    unsafe { libc::getppid() as u32 }
}
