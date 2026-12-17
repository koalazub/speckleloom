use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Signal {
    Interrupt,
    Kill,
    User1,
}

impl Signal {
    pub const fn number(self) -> i32 {
        match self {
            Self::Interrupt => 2,
            Self::Kill => 9,
            Self::User1 => 10,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Interrupt => "SIGINT",
            Self::Kill => "SIGKILL",
            Self::User1 => "SIGUSR1",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pid(pub u32);

impl fmt::Display for Pid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitStatus {
    Code(i32),
    Signal(Signal),
}

impl ExitStatus {
    pub const fn success(self) -> bool {
        matches!(self, Self::Code(0))
    }

    pub const fn signal_number(self) -> Option<i32> {
        match self {
            Self::Signal(signal) => Some(signal.number()),
            Self::Code(_) => None,
        }
    }

    pub const fn code(self) -> Option<i32> {
        match self {
            Self::Code(code) => Some(code),
            Self::Signal(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessPhase {
    Spawning,
    Running,
    Exited(ExitStatus),
    Reaped,
}

impl ProcessPhase {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Reaped)
    }

    pub const fn is_live(self) -> bool {
        matches!(self, Self::Spawning | Self::Running)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Spawning => "spawning",
            Self::Running => "running",
            Self::Exited(_) => "exited",
            Self::Reaped => "reaped",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessEvent {
    Exec,
    ExecFailed,
    Signal(Signal),
    Exit(ExitStatus),
    Reap,
}

impl ProcessEvent {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Exec => "exec",
            Self::ExecFailed => "exec_failed",
            Self::Signal(_) => "signal",
            Self::Exit(_) => "exit",
            Self::Reap => "reap",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessError {
    UnknownProcess(Pid),
    InvalidProcess(Pid),
    InvalidTransition {
        pid: Pid,
        phase: ProcessPhase,
        event: &'static str,
    },
}

impl fmt::Display for ProcessError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownProcess(pid) => write!(formatter, "unknown process {pid}"),
            Self::InvalidProcess(pid) => write!(formatter, "process {pid} cannot be tracked"),
            Self::InvalidTransition { pid, phase, event } => write!(
                formatter,
                "process {pid} cannot apply {event} while {}",
                phase.label()
            ),
        }
    }
}

impl std::error::Error for ProcessError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessRecord {
    pub pid: Pid,
    pub pgid: Pid,
    pub parent: Option<Pid>,
    pub generation: u64,
    pub phase: ProcessPhase,
    pub last_signal: Option<Signal>,
}

pub struct ProcessTable {
    next_pid: u32,
    records: BTreeMap<Pid, ProcessRecord>,
    reaped: BTreeSet<Pid>,
}

impl Default for ProcessTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessTable {
    pub fn new() -> Self {
        Self {
            next_pid: 100,
            records: BTreeMap::new(),
            reaped: BTreeSet::new(),
        }
    }

    fn allocate(&mut self) -> Result<Pid, ProcessError> {
        loop {
            let pid = Pid(self.next_pid);
            self.next_pid = self
                .next_pid
                .checked_add(1)
                .ok_or(ProcessError::UnknownProcess(pid))?;
            if !self.records.contains_key(&pid) {
                return Ok(pid);
            }
        }
    }

    pub fn spawn(&mut self, generation: u64) -> Result<Pid, ProcessError> {
        let pid = self.allocate()?;
        self.records.insert(
            pid,
            ProcessRecord {
                pid,
                pgid: pid,
                parent: None,
                generation,
                phase: ProcessPhase::Spawning,
                last_signal: None,
            },
        );
        Ok(pid)
    }

    pub fn track(&mut self, pid: Pid, generation: u64) -> Result<(), ProcessError> {
        if pid.0 == 0 || self.records.contains_key(&pid) {
            return Err(ProcessError::InvalidProcess(pid));
        }
        self.records.insert(
            pid,
            ProcessRecord {
                pid,
                pgid: pid,
                parent: None,
                generation,
                phase: ProcessPhase::Spawning,
                last_signal: None,
            },
        );
        Ok(())
    }

    pub fn spawn_descendant(&mut self, parent: Pid, generation: u64) -> Result<Pid, ProcessError> {
        let pgid = self
            .records
            .get(&parent)
            .ok_or(ProcessError::UnknownProcess(parent))?
            .pgid;
        let pid = self.allocate()?;
        self.records.insert(
            pid,
            ProcessRecord {
                pid,
                pgid,
                parent: Some(parent),
                generation,
                phase: ProcessPhase::Spawning,
                last_signal: None,
            },
        );
        Ok(pid)
    }

    pub fn transition(
        &mut self,
        pid: Pid,
        event: ProcessEvent,
    ) -> Result<ProcessPhase, ProcessError> {
        let record = self
            .records
            .get_mut(&pid)
            .ok_or(ProcessError::UnknownProcess(pid))?;
        let next = match (record.phase, event) {
            (ProcessPhase::Spawning, ProcessEvent::Exec) => ProcessPhase::Running,
            (ProcessPhase::Spawning, ProcessEvent::ExecFailed) => {
                ProcessPhase::Exited(ExitStatus::Code(127))
            }
            (ProcessPhase::Spawning, ProcessEvent::Exit(status))
            | (ProcessPhase::Running, ProcessEvent::Exit(status)) => ProcessPhase::Exited(status),
            (ProcessPhase::Spawning | ProcessPhase::Running, ProcessEvent::Signal(signal)) => {
                record.last_signal = Some(signal);
                record.phase
            }
            (ProcessPhase::Exited(_), ProcessEvent::Reap) => {
                self.reaped.insert(pid);
                ProcessPhase::Reaped
            }
            (phase, event) => {
                return Err(ProcessError::InvalidTransition {
                    pid,
                    phase,
                    event: event.name(),
                });
            }
        };
        record.phase = next;
        Ok(next)
    }

    pub fn reap(&mut self, pid: Pid) -> Result<ExitStatus, ProcessError> {
        let status = match self.records.get(&pid).map(|record| record.phase) {
            Some(ProcessPhase::Exited(status)) => status,
            Some(_) => {
                return Err(ProcessError::InvalidTransition {
                    pid,
                    phase: self
                        .records
                        .get(&pid)
                        .map(|record| record.phase)
                        .unwrap_or(ProcessPhase::Spawning),
                    event: ProcessEvent::Reap.name(),
                });
            }
            None => return Err(ProcessError::UnknownProcess(pid)),
        };
        self.transition(pid, ProcessEvent::Reap)?;
        Ok(status)
    }

    pub fn reap_all_exited(&mut self) -> Result<Vec<(Pid, ExitStatus)>, ProcessError> {
        let exited: Vec<Pid> = self
            .records
            .values()
            .filter_map(|record| match record.phase {
                ProcessPhase::Exited(_) => Some(record.pid),
                _ => None,
            })
            .collect();
        let mut reaped = Vec::with_capacity(exited.len());
        for pid in exited {
            reaped.push((pid, self.reap(pid)?));
        }
        Ok(reaped)
    }

    pub fn deliver_signal_to_group(&mut self, pgid: Pid, signal: Signal) -> Vec<Pid> {
        let members: Vec<Pid> = self
            .records
            .values()
            .filter(|record| record.pgid == pgid && record.phase.is_live())
            .map(|record| record.pid)
            .collect();
        for pid in &members {
            if let Some(record) = self.records.get_mut(pid) {
                record.last_signal = Some(signal);
            }
        }
        members
    }

    pub fn terminate_group(&mut self, pgid: Pid, signal: Signal) -> Vec<Pid> {
        let members = self.deliver_signal_to_group(pgid, signal);
        for pid in &members {
            if let Some(record) = self.records.get_mut(pid)
                && record.phase.is_live()
            {
                record.phase = ProcessPhase::Exited(ExitStatus::Signal(signal));
            }
        }
        members
    }

    pub fn record(&self, pid: Pid) -> Option<&ProcessRecord> {
        self.records.get(&pid)
    }

    pub fn live_pids(&self) -> Vec<Pid> {
        self.records
            .values()
            .filter(|record| {
                record.phase.is_live() || matches!(record.phase, ProcessPhase::Exited(_))
            })
            .map(|record| record.pid)
            .collect()
    }

    pub fn unreaped_pids(&self) -> Vec<Pid> {
        self.records
            .values()
            .filter(|record| record.phase != ProcessPhase::Reaped)
            .map(|record| record.pid)
            .collect()
    }

    pub fn reaped_count(&self) -> usize {
        self.reaped.len()
    }

    pub fn group_members(&self, pgid: Pid) -> Vec<Pid> {
        self.records
            .values()
            .filter(|record| record.pgid == pgid)
            .map(|record| record.pid)
            .collect()
    }
}
