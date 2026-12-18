#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupervisorWake {
    StdoutState = 1,
    StdoutEof = 2,
    Stderr = 4,
    StderrEof = 8,
    Control = 16,
    ChildExit = 32,
    Shutdown = 64,
    StopWatchdog = 128,
}

impl SupervisorWake {
    pub const ALL: [Self; 8] = [
        Self::StdoutState,
        Self::StdoutEof,
        Self::Stderr,
        Self::StderrEof,
        Self::Control,
        Self::ChildExit,
        Self::Shutdown,
        Self::StopWatchdog,
    ];

    pub const fn bit(self) -> u16 {
        self as u16
    }

    pub const fn present(self, reasons: u16) -> bool {
        reasons & self.bit() != 0
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::StdoutState => "stdout_state",
            Self::StdoutEof => "stdout_eof",
            Self::Stderr => "stderr",
            Self::StderrEof => "stderr_eof",
            Self::Control => "control",
            Self::ChildExit => "child_exit",
            Self::Shutdown => "shutdown",
            Self::StopWatchdog => "stop_watchdog",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeSet {
    pending: u16,
}

impl WakeSet {
    pub const fn new() -> Self {
        Self { pending: 0 }
    }

    pub fn signal(&mut self, reason: SupervisorWake) -> bool {
        let previous = self.pending;
        self.pending |= reason.bit();
        self.pending != previous
    }

    pub fn take(&mut self) -> Option<u16> {
        let pending = self.pending;
        self.pending = 0;
        (pending != 0).then_some(pending)
    }

    pub const fn pending(self) -> u16 {
        self.pending
    }

    pub const fn is_empty(self) -> bool {
        self.pending == 0
    }
}

#[cfg(test)]
mod tests {
    use super::{SupervisorWake, WakeSet};

    #[test]
    fn wake_bits_are_disjoint_and_coalesce() -> Result<(), String> {
        let mut set = WakeSet::new();
        assert!(set.is_empty());
        assert!(set.signal(SupervisorWake::Control));
        assert!(!set.signal(SupervisorWake::Control));
        assert!(set.signal(SupervisorWake::ChildExit));
        assert_eq!(
            set.pending(),
            SupervisorWake::Control.bit() | SupervisorWake::ChildExit.bit()
        );
        let reasons = set.take().ok_or("coalesced wake bits")?;
        assert!(SupervisorWake::Control.present(reasons));
        assert!(SupervisorWake::ChildExit.present(reasons));
        assert!(set.take().is_none());
        let mut all = 0;
        for reason in SupervisorWake::ALL {
            assert_eq!(all & reason.bit(), 0);
            all |= reason.bit();
        }
        assert_eq!(all, u16::MAX >> 8);
        Ok(())
    }
}
