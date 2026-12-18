use std::{
    collections::VecDeque,
    error::Error,
    fmt::{self, Display, Formatter},
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{net::UnixStream, process::ExitStatusExt},
    },
    process::{Child, ChildStdin, Command, ExitCode, ExitStatus, Stdio},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

use supervisor_core::{
    BROKER_REQUEST_BYTES, BeginCleanupReply, BrokerCompletion, BrokerFrameReader, BrokerOwner,
    BrokerOwnerEffect, BrokerOwnerError, BrokerOwnerEvent, BrokerReplyError, BrokerRequest,
    CONTROL_READ_CHUNK_BYTES, ControlReadPlan, LeasePresence, PRODUCTION_BROKER_POLICY, Pid,
    ProcessExit, Signal as CoreSignal, StartViewerReply, StopViewerReply, ViewerLeaseCore,
    ViewerLeaseError, ViewerStatusReply,
};

use crate::unix_lifecycle::{
    Event, EventFflags, EventFilter, EventFlags, Kqueue as Queue, NonBlocking, ProcessGroupId,
    descriptor_ident, prepare_child_command, read_descriptor, set_nonblocking,
    signal_process_group,
    signals::{self, InstalledSignal, Signal},
    spawn_in_new_process_group, take_inherited_unix_stream, wait_writable,
};

pub const CLEANUP_BUDGET: Duration =
    Duration::from_secs(PRODUCTION_BROKER_POLICY.cleanup_budget_ns / 1_000_000_000);
const BROKER_FD: &str = "PROPHESEE_CLEANUP_BROKER_FD";
static RESET_SIGNALS: [Signal; 3] = [Signal::Interrupt, Signal::Terminate, Signal::User1];
const BROKER_IO_TIMEOUT: Duration = Duration::from_secs(1);
const DIAGNOSTIC_PREFIX: &[u8] = b"native_cleanup: ";
const DIAGNOSTIC_LINE_BYTES: usize = 1024;
const DIAGNOSTIC_PENDING_BYTES: usize = 16 * 1024;
const DIAGNOSTIC_FLUSH_BUDGET: Duration = Duration::from_millis(100);
const DIAGNOSTIC_RETRY_INTERVAL: Duration = Duration::from_millis(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessRole {
    Worker,
    Viewer,
}

impl Display for ProcessRole {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Worker => formatter.write_str("worker"),
            Self::Viewer => formatter.write_str("viewer"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessOperation {
    ResolveGroup { role: ProcessRole, pid: u32 },
    Kill { role: ProcessRole, pid: u32, signal: Signal },
    Wait { role: ProcessRole, pid: u32 },
    TryWait { role: ProcessRole, pid: u32 },
}

impl Display for ProcessOperation {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::ResolveGroup { role, pid } => {
                write!(formatter, "resolve {role} process group {pid}")
            }
            Self::Kill { role, pid, signal } => write!(
                formatter,
                "kill({}) {role} process group {pid}",
                signal.number()
            ),
            Self::Wait { role, pid } => write!(formatter, "wait for {role} process {pid}"),
            Self::TryWait { role, pid } => write!(formatter, "probe {role} process {pid}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnerOperation {
    KqueueNew,
    InstallSignal,
    RegisterSignalEvent,
    RestoreSignal,
    ConfigureStdin,
    ConfigureStderr,
    BrokerPair,
    ConfigureBroker,
    RegisterBrokerRead,
    DeregisterBrokerRead,
    SpawnProcess { role: ProcessRole },
    BuildProcessEvent { role: ProcessRole },
    RegisterProcessEvent { role: ProcessRole },
    ConfigureWorkerInput,
    ReadControlInput,
    WriteControlOutput,
    ReadBroker,
    WriteBroker,
    WaitEvents,
    RegisterStdinEvent,
    RegisterControlWriteEvent,
    DescriptorIdent,
    ReserveViewerPort,
    ViewerPortAddress,
}

impl Display for OwnerOperation {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::KqueueNew => formatter.write_str("create kqueue"),
            Self::InstallSignal => formatter.write_str("install signal disposition"),
            Self::RegisterSignalEvent => formatter.write_str("register signal event"),
            Self::RestoreSignal => formatter.write_str("restore signal disposition"),
            Self::ConfigureStdin => formatter.write_str("configure standard input"),
            Self::ConfigureStderr => formatter.write_str("configure standard error"),
            Self::BrokerPair => formatter.write_str("create broker stream pair"),
            Self::ConfigureBroker => formatter.write_str("configure broker stream"),
            Self::RegisterBrokerRead => formatter.write_str("register broker read event"),
            Self::DeregisterBrokerRead => formatter.write_str("deregister broker read event"),
            Self::SpawnProcess { role } => write!(formatter, "spawn {role} process"),
            Self::BuildProcessEvent { role } => {
                write!(formatter, "build {role} process event")
            }
            Self::RegisterProcessEvent { role } => {
                write!(formatter, "register {role} process event")
            }
            Self::ConfigureWorkerInput => formatter.write_str("configure worker control input"),
            Self::ReadControlInput => formatter.write_str("read capture control input"),
            Self::WriteControlOutput => formatter.write_str("write capture control output"),
            Self::ReadBroker => formatter.write_str("read broker request"),
            Self::WriteBroker => formatter.write_str("write broker reply"),
            Self::WaitEvents => formatter.write_str("wait for kqueue events"),
            Self::RegisterStdinEvent => formatter.write_str("register standard input event"),
            Self::RegisterControlWriteEvent => {
                formatter.write_str("register capture control write event")
            }
            Self::DescriptorIdent => formatter.write_str("resolve descriptor identifier"),
            Self::ReserveViewerPort => formatter.write_str("reserve viewer port"),
            Self::ViewerPortAddress => formatter.write_str("read viewer reservation address"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamConfiguration {
    ReadTimeout,
    WriteTimeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrokerOperation {
    Apply,
    ControlReadPlan,
}

impl Display for BrokerOperation {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Apply => formatter.write_str("apply event"),
            Self::ControlReadPlan => formatter.write_str("read control plan"),
        }
    }
}

impl Display for StreamConfiguration {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadTimeout => formatter.write_str("read timeout"),
            Self::WriteTimeout => formatter.write_str("write timeout"),
        }
    }
}

#[derive(Clone, Debug)]
enum DiagnosticError {
    Write { source: Arc<io::Error> },
    WriteZero,
    Wait { source: Arc<io::Error> },
    Overflow {
        capacity: usize,
        buffered: usize,
        incoming: usize,
    },
    Stalled {
        pending: usize,
    },
    Poisoned,
}

impl Display for DiagnosticError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Write { source } => {
                write!(formatter, "cleanup diagnostic write failed: {source}")
            }
            Self::WriteZero => formatter.write_str("cleanup diagnostic wrote no bytes"),
            Self::Wait { source } => write!(formatter, "cleanup diagnostic wait failed: {source}"),
            Self::Overflow {
                capacity,
                buffered,
                incoming,
            } => write!(
                formatter,
                "cleanup diagnostic buffer overflow: buffered={buffered}; incoming={incoming}; capacity={capacity}"
            ),
            Self::Stalled { pending } => write!(
                formatter,
                "cleanup diagnostic flush stalled with {pending} pending bytes"
            ),
            Self::Poisoned => formatter.write_str("cleanup diagnostic sink is poisoned"),
        }
    }
}

impl Error for DiagnosticError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Write { source } | Self::Wait { source } => Some(source.as_ref()),
            Self::WriteZero | Self::Overflow { .. } | Self::Stalled { .. } | Self::Poisoned => {
                None
            }
        }
    }
}

#[derive(Clone, Debug)]
enum OwnerError {
    Io {
        operation: OwnerOperation,
        source: Arc<io::Error>,
    },
    Broker {
        operation: BrokerOperation,
        source: Arc<BrokerOwnerError>,
    },
    Process {
        operation: ProcessOperation,
        source: Arc<io::Error>,
    },
    UnknownProcessExit {
        raw: i32,
    },
    Diagnostic(DiagnosticError),
    PartialBrokerReply {
        written: usize,
    },
    ViewerSpawnRequiresContext,
    InvalidSliceRange {
        length: usize,
        capacity: usize,
    },
    InvalidEventCount {
        count: usize,
        capacity: usize,
    },
    ControlClosed,
    ControlWriteZero,
    MissingWorkerControl,
    SignalNumber {
        number: i32,
        source: Arc<std::num::TryFromIntError>,
    },
    CleanupFailed {
        primary: Box<OwnerError>,
        cleanup: Box<OwnerError>,
    },
}

impl OwnerError {
    fn io(operation: OwnerOperation, source: io::Error) -> Self {
        Self::Io {
            operation,
            source: Arc::new(source),
        }
    }

    fn process(operation: ProcessOperation, source: io::Error) -> Self {
        Self::Process {
            operation,
            source: Arc::new(source),
        }
    }

    fn broker(operation: BrokerOperation, source: BrokerOwnerError) -> Self {
        Self::Broker {
            operation,
            source: Arc::new(source),
        }
    }

    fn cleanup_failed(primary: Self, cleanup: Self) -> Self {
        Self::CleanupFailed {
            primary: Box::new(primary),
            cleanup: Box::new(cleanup),
        }
    }
}

impl Display for OwnerError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { operation, source } => {
                write!(formatter, "cleanup operation {operation} failed: {source}")
            }
            Self::Broker { operation, source } => {
                write!(formatter, "cleanup broker {operation} failed: {source}")
            }
            Self::Process { operation, source } => {
                write!(formatter, "{operation} failed: {source}")
            }
            Self::UnknownProcessExit { raw } => write!(
                formatter,
                "cleanup process exit status is unknown: raw wait status {raw}"
            ),
            Self::Diagnostic(error) => write!(formatter, "cleanup diagnostic failed: {error}"),
            Self::PartialBrokerReply { written } => write!(
                formatter,
                "cleanup broker reply was partial after {written} bytes"
            ),
            Self::ViewerSpawnRequiresContext => formatter
                .write_str("cleanup broker viewer spawn requires a request context"),
            Self::InvalidSliceRange { length, capacity } => write!(
                formatter,
                "cleanup buffer range {length} exceeds capacity {capacity}"
            ),
            Self::InvalidEventCount { count, capacity } => write!(
                formatter,
                "cleanup kqueue returned {count} events for capacity {capacity}"
            ),
            Self::ControlClosed => formatter.write_str("capture control is closed"),
            Self::ControlWriteZero => formatter.write_str("capture control wrote no bytes"),
            Self::MissingWorkerControl => formatter.write_str("missing worker control"),
            Self::SignalNumber { number, source } => write!(
                formatter,
                "cleanup signal number {number} is out of range: {source}"
            ),
            Self::CleanupFailed { primary, cleanup } => {
                write!(formatter, "{primary}; cleanup also failed: {cleanup}")
            }
        }
    }
}

impl Error for OwnerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } | Self::Process { source, .. } => Some(source.as_ref()),
            Self::Broker { source, .. } => Some(source.as_ref()),
            Self::Diagnostic(error) => Some(error),
            Self::SignalNumber { source, .. } => Some(source.as_ref()),
            Self::CleanupFailed { primary, .. } => Some(primary.as_ref()),
            Self::UnknownProcessExit { .. }
            | Self::PartialBrokerReply { .. }
            | Self::ViewerSpawnRequiresContext
            | Self::InvalidSliceRange { .. }
            | Self::InvalidEventCount { .. }
            | Self::ControlClosed
            | Self::ControlWriteZero
            | Self::MissingWorkerControl => None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum CleanupClientError {
    MissingOwner {
        source: Arc<std::env::VarError>,
    },
    InvalidDescriptor {
        source: Arc<std::num::ParseIntError>,
    },
    DescriptorOverlapsStandardIo {
        descriptor: RawFd,
    },
    InheritedStream {
        source: Arc<io::Error>,
    },
    StreamConfiguration {
        operation: StreamConfiguration,
        source: Arc<io::Error>,
    },
    BrokerWrite {
        source: Arc<io::Error>,
    },
    BrokerRead {
        source: Arc<io::Error>,
    },
    BrokerShutdown {
        source: Arc<io::Error>,
    },
    BrokerPoisoned,
    BrokerReply {
        source: Arc<BrokerReplyError>,
    },
    ViewerLease {
        source: Arc<ViewerLeaseError>,
    },
    BrokerFailure {
        primary: Box<CleanupClientError>,
        cleanup: Box<CleanupClientError>,
    },
}

impl Display for CleanupClientError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingOwner { source } => {
                write!(formatter, "native cleanup owner is missing: {source}")
            }
            Self::InvalidDescriptor { source } => {
                write!(formatter, "native cleanup owner descriptor is invalid: {source}")
            }
            Self::DescriptorOverlapsStandardIo { descriptor } => write!(
                formatter,
                "native cleanup owner descriptor overlaps standard I/O: {descriptor}"
            ),
            Self::InheritedStream { source } => {
                write!(formatter, "native cleanup broker stream is unavailable: {source}")
            }
            Self::StreamConfiguration { operation, source } => write!(
                formatter,
                "cannot configure native cleanup broker {operation}: {source}"
            ),
            Self::BrokerWrite { source } => {
                write!(formatter, "native cleanup broker failed to write request: {source}")
            }
            Self::BrokerRead { source } => {
                write!(formatter, "native cleanup broker failed to read reply: {source}")
            }
            Self::BrokerShutdown { source } => {
                write!(formatter, "native cleanup broker shutdown failed: {source}")
            }
            Self::BrokerPoisoned => formatter.write_str("native cleanup broker poisoned"),
            Self::BrokerReply { source } => write!(
                formatter,
                "native cleanup owner returned an invalid reply: {source}"
            ),
            Self::ViewerLease { source } => {
                write!(formatter, "native cleanup viewer lease failed: {source}")
            }
            Self::BrokerFailure { primary, cleanup } => {
                write!(formatter, "{primary}; cleanup also failed: {cleanup}")
            }
        }
    }
}

impl Error for CleanupClientError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::MissingOwner { source } => Some(source.as_ref()),
            Self::InvalidDescriptor { source } => Some(source.as_ref()),
            Self::InheritedStream { source } => Some(source.as_ref()),
            Self::StreamConfiguration { source, .. } => Some(source.as_ref()),
            Self::BrokerWrite { source } => Some(source.as_ref()),
            Self::BrokerRead { source } => Some(source.as_ref()),
            Self::BrokerShutdown { source } => Some(source.as_ref()),
            Self::BrokerReply { source } => Some(source.as_ref()),
            Self::ViewerLease { source } => Some(source.as_ref()),
            Self::BrokerFailure { primary, .. } => Some(primary.as_ref()),
            Self::DescriptorOverlapsStandardIo { .. } | Self::BrokerPoisoned => None,
        }
    }
}

fn same_display<A: Display + ?Sized, B: Display + ?Sized>(left: &A, right: &B) -> bool {
    left.to_string() == right.to_string()
}

impl PartialEq for CleanupClientError {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::MissingOwner { source: left }, Self::MissingOwner { source: right }) => {
                same_display(left.as_ref(), right.as_ref())
            }
            (
                Self::InvalidDescriptor { source: left },
                Self::InvalidDescriptor { source: right },
            ) => same_display(left.as_ref(), right.as_ref()),
            (
                Self::DescriptorOverlapsStandardIo { descriptor: left },
                Self::DescriptorOverlapsStandardIo { descriptor: right },
            ) => left == right,
            (Self::InheritedStream { source: left }, Self::InheritedStream { source: right }) => {
                same_display(left.as_ref(), right.as_ref())
            }
            (
                Self::StreamConfiguration {
                    operation: left_operation,
                    source: left_source,
                },
                Self::StreamConfiguration {
                    operation: right_operation,
                    source: right_source,
                },
            ) => {
                left_operation == right_operation
                    && same_display(left_source.as_ref(), right_source.as_ref())
            }
            (Self::BrokerWrite { source: left }, Self::BrokerWrite { source: right }) => {
                same_display(left.as_ref(), right.as_ref())
            }
            (Self::BrokerRead { source: left }, Self::BrokerRead { source: right }) => {
                same_display(left.as_ref(), right.as_ref())
            }
            (Self::BrokerShutdown { source: left }, Self::BrokerShutdown { source: right }) => {
                same_display(left.as_ref(), right.as_ref())
            }
            (Self::BrokerPoisoned, Self::BrokerPoisoned) => true,
            (Self::BrokerReply { source: left }, Self::BrokerReply { source: right }) => {
                same_display(left.as_ref(), right.as_ref())
            }
            (Self::ViewerLease { source: left }, Self::ViewerLease { source: right }) => {
                same_display(left.as_ref(), right.as_ref())
            }
            (
                Self::BrokerFailure {
                    primary: left_primary,
                    cleanup: left_cleanup,
                },
                Self::BrokerFailure {
                    primary: right_primary,
                    cleanup: right_cleanup,
                },
            ) => left_primary == right_primary && left_cleanup == right_cleanup,
            _ => false,
        }
    }
}

impl Eq for CleanupClientError {}

impl From<ViewerLeaseError> for CleanupClientError {
    fn from(source: ViewerLeaseError) -> Self {
        Self::ViewerLease {
            source: Arc::new(source),
        }
    }
}

impl From<BrokerReplyError> for CleanupClientError {
    fn from(source: BrokerReplyError) -> Self {
        Self::BrokerReply {
            source: Arc::new(source),
        }
    }
}

impl From<CleanupClientError> for String {
    fn from(error: CleanupClientError) -> Self {
        error.to_string()
    }
}

impl From<CleanupClientError> for crate::camera_session::NativeWorkerFailure {
    fn from(error: CleanupClientError) -> Self {
        Self::state(error.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagnosticFlush {
    Complete,
    Pending,
}

fn diagnostic_line(message: &str) -> Vec<u8> {
    let max_message =
        DIAGNOSTIC_LINE_BYTES.saturating_sub(DIAGNOSTIC_PREFIX.len().saturating_add(1));
    let mut line = Vec::with_capacity(DIAGNOSTIC_LINE_BYTES);
    line.extend_from_slice(DIAGNOSTIC_PREFIX);
    let mut remaining = max_message;
    for character in message.chars() {
        let length = character.len_utf8();
        if length > remaining {
            break;
        }
        let mut encoded = [0_u8; 4];
        line.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
        remaining -= length;
    }
    line.push(b'\n');
    line
}

struct DiagnosticSink<W: Write> {
    writer: W,
    pending: VecDeque<u8>,
    latched: Option<DiagnosticError>,
}

impl<W: Write> DiagnosticSink<W> {
    fn new(writer: W) -> Self {
        Self {
            writer,
            pending: VecDeque::new(),
            latched: None,
        }
    }

    fn emit(&mut self, message: &str) -> Result<DiagnosticFlush, DiagnosticError> {
        if let Some(error) = &self.latched {
            return Err(error.clone());
        }
        if !self.pending.is_empty() {
            match self.flush()? {
                DiagnosticFlush::Complete => {}
                DiagnosticFlush::Pending => {}
            }
        }
        let line = diagnostic_line(message);
        let buffered = self.pending.len();
        let incoming = line.len();
        if buffered.saturating_add(incoming) > DIAGNOSTIC_PENDING_BYTES {
            let error = DiagnosticError::Overflow {
                capacity: DIAGNOSTIC_PENDING_BYTES,
                buffered,
                incoming,
            };
            self.latched = Some(error.clone());
            return Err(error);
        }
        self.pending.extend(line);
        self.flush()
    }

    fn flush(&mut self) -> Result<DiagnosticFlush, DiagnosticError> {
        if let Some(error) = &self.latched {
            return Err(error.clone());
        }
        loop {
            let (write_result, available) = {
                let (front, back) = self.pending.as_slices();
                let chunk = if !front.is_empty() { front } else { back };
                if chunk.is_empty() {
                    return Ok(DiagnosticFlush::Complete);
                }
                (self.writer.write(chunk), chunk.len())
            };
            match write_result {
                Ok(0) => {
                    let error = DiagnosticError::WriteZero;
                    self.latched = Some(error.clone());
                    return Err(error);
                }
                Ok(written) => {
                    let consumed = written.min(available);
                    if consumed == 0 {
                        let error = DiagnosticError::WriteZero;
                        self.latched = Some(error.clone());
                        return Err(error);
                    }
                    for _ in 0..consumed {
                        if self.pending.pop_front().is_none() {
                            break;
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    return Ok(DiagnosticFlush::Pending);
                }
                Err(source) => {
                    let error = DiagnosticError::Write {
                        source: Arc::new(source),
                    };
                    self.latched = Some(error.clone());
                    return Err(error);
                }
            }
        }
    }

    fn flush_until<F>(&mut self, deadline: Instant, mut wait: F) -> Result<(), DiagnosticError>
    where
        F: FnMut(Duration) -> Result<(), DiagnosticError>,
    {
        loop {
            if self.flush()? == DiagnosticFlush::Complete {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                let error = DiagnosticError::Stalled {
                    pending: self.pending.len(),
                };
                self.latched = Some(error.clone());
                return Err(error);
            }
            wait(deadline.saturating_duration_since(now))?;
        }
    }
}

static DIAGNOSTIC_SINK: OnceLock<Mutex<DiagnosticSink<io::Stderr>>> = OnceLock::new();

fn lock_diagnostic_sink(
) -> Result<MutexGuard<'static, DiagnosticSink<io::Stderr>>, DiagnosticError> {
    let sink =
        DIAGNOSTIC_SINK.get_or_init(|| Mutex::new(DiagnosticSink::new(io::stderr())));
    match sink.lock() {
        Ok(guard) => Ok(guard),
        Err(_poisoned) => Err(DiagnosticError::Poisoned),
    }
}

fn emit_diagnostic(message: &str) -> Result<DiagnosticFlush, DiagnosticError> {
    let mut sink = lock_diagnostic_sink()?;
    sink.emit(message)
}

fn flush_diagnostic_nonblocking() -> Result<DiagnosticFlush, DiagnosticError> {
    let mut sink = lock_diagnostic_sink()?;
    sink.flush()
}

fn flush_diagnostic_bounded(deadline: Instant) -> Result<(), DiagnosticError> {
    let mut sink = lock_diagnostic_sink()?;
    sink.flush_until(deadline, |remaining| {
        wait_writable(libc::STDERR_FILENO, remaining).map_err(|source| DiagnosticError::Wait {
            source: Arc::new(source),
        })
    })
}

fn emit_reliable_diagnostic(message: &str) -> Result<(), DiagnosticError> {
    match emit_diagnostic(message)? {
        DiagnosticFlush::Complete => Ok(()),
        DiagnosticFlush::Pending => {
            flush_diagnostic_bounded(Instant::now() + DIAGNOSTIC_FLUSH_BUDGET)
        }
    }
}

fn record_final_diagnostic(message: &str) {
    match emit_reliable_diagnostic(message) {
        Ok(()) => {}
        Err(DiagnosticError::Write { .. })
        | Err(DiagnosticError::WriteZero)
        | Err(DiagnosticError::Wait { .. })
        | Err(DiagnosticError::Overflow { .. })
        | Err(DiagnosticError::Stalled { .. })
        | Err(DiagnosticError::Poisoned) => {}
    }
}

#[cfg(test)]
fn diagnostic(message: &str) {
    record_final_diagnostic(message);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessExitObservation {
    Code(i32),
    Signal(i32),
    Unknown { raw: i32 },
}

impl ProcessExitObservation {
    fn into_core(self) -> Result<ProcessExit, OwnerError> {
        match self {
            Self::Code(code) => Ok(ProcessExit::Code(code)),
            Self::Signal(signal) => Ok(ProcessExit::Signal(signal)),
            Self::Unknown { raw } => Err(OwnerError::UnknownProcessExit { raw }),
        }
    }
}

fn process_exit(status: ExitStatus) -> ProcessExitObservation {
    match (status.code(), status.signal()) {
        (Some(code), _) => ProcessExitObservation::Code(code),
        (None, Some(signal)) => ProcessExitObservation::Signal(signal),
        (None, None) => ProcessExitObservation::Unknown {
            raw: status.into_raw(),
        },
    }
}

fn core_signal_to_os(signal: CoreSignal) -> Signal {
    match signal {
        CoreSignal::Interrupt => Signal::Interrupt,
        CoreSignal::Kill => Signal::Kill,
        CoreSignal::User1 => Signal::User1,
    }
}

struct Signals {
    installed: Vec<InstalledSignal>,
}

impl Signals {
    fn new(queue: &Queue) -> Result<Self, OwnerError> {
        let mut state = Self {
            installed: Vec::new(),
        };
        for signal in RESET_SIGNALS {
            let restore = signals::ignore(signal)
                .map_err(|source| OwnerError::io(OwnerOperation::InstallSignal, source))?;
            state.installed.push(restore);
            let number = signal.number();
            let ident = usize::try_from(number).map_err(|source| OwnerError::SignalNumber {
                number,
                source: Arc::new(source),
            })?;
            let event =
                Event::new(ident, EventFilter::Signal, EventFlags::ADD, EventFflags::NONE)
                    .map_err(|source| {
                        OwnerError::io(OwnerOperation::RegisterSignalEvent, source)
                    })?;
            queue.register(event).map_err(|source| {
                OwnerError::io(OwnerOperation::RegisterSignalEvent, source)
            })?;
        }
        Ok(state)
    }

    fn restore(&mut self) -> Result<(), OwnerError> {
        let mut failure = None;
        while let Some(installed_signal) = self.installed.pop() {
            if let Err(source) = installed_signal.restore() {
                let error = OwnerError::io(OwnerOperation::RestoreSignal, source);
                failure = Some(match failure {
                    Some(previous) => OwnerError::cleanup_failed(previous, error),
                    None => error,
                });
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            record_final_diagnostic(&format!(
                "cannot restore cleanup signal disposition: {error}"
            ));
        }
    }
}

fn prepare_child(command: &mut Command, inherited: Option<RawFd>) {
    prepare_child_command(command, &RESET_SIGNALS, inherited);
}

enum SignalDelivery {
    Sent,
    Exited(ExitStatus),
}

trait TerminationOps {
    fn kill(&mut self) -> Result<SignalDelivery, OwnerError>;
    fn wait(&mut self) -> io::Result<ExitStatus>;
}

enum ReapState {
    Unreaped { latched: Option<OwnerError> },
    Reaped { latched: Option<OwnerError> },
}

impl ReapState {
    fn new() -> Self {
        Self::Unreaped { latched: None }
    }

    fn reaped(&self) -> bool {
        matches!(self, Self::Reaped { .. })
    }

    fn latch(&mut self, error: OwnerError) {
        let slot = match self {
            Self::Unreaped { latched } | Self::Reaped { latched } => latched,
        };
        if slot.is_none() {
            *slot = Some(error);
        }
    }

    fn mark_reaped(&mut self) {
        let latched = match self {
            Self::Unreaped { latched } => latched.take(),
            Self::Reaped { .. } => return,
        };
        *self = Self::Reaped { latched };
    }

    fn terminate<O: TerminationOps>(
        &mut self,
        role: ProcessRole,
        pid: u32,
        operations: &mut O,
    ) -> Result<(), OwnerError> {
        if self.reaped() {
            return Ok(());
        }
        let mut failure = None;
        match operations.kill() {
            Ok(SignalDelivery::Exited(_)) => self.mark_reaped(),
            Ok(SignalDelivery::Sent) => {}
            Err(error) => {
                failure = Some(error);
            }
        }
        if !self.reaped() {
            match operations.wait() {
                Ok(_status) => self.mark_reaped(),
                Err(source) => {
                    let error = OwnerError::process(ProcessOperation::Wait { role, pid }, source);
                    failure = Some(match failure {
                        Some(previous) => OwnerError::cleanup_failed(previous, error),
                        None => error,
                    });
                }
            }
        }
        match failure {
            Some(error) => {
                self.latch(error.clone());
                Err(error)
            }
            None => Ok(()),
        }
    }

    #[cfg(test)]
    fn latched_error(&self) -> Option<&OwnerError> {
        match self {
            Self::Unreaped { latched } | Self::Reaped { latched } => latched.as_ref(),
        }
    }
}

fn send_signal_to_child(
    child: &mut Child,
    role: ProcessRole,
    signal: Signal,
) -> Result<SignalDelivery, OwnerError> {
    let pid = child.id();
    let group = ProcessGroupId::from_child_id(pid).map_err(|source| {
        OwnerError::process(ProcessOperation::ResolveGroup { role, pid }, source)
    })?;
    if let Err(source) = signal_process_group(group, signal) {
        if source.raw_os_error() == Some(libc::EPERM)
            && let Some(status) = child.try_wait().map_err(|wait_source| {
                OwnerError::process(
                    ProcessOperation::TryWait { role, pid },
                    wait_source,
                )
            })?
        {
            return Ok(SignalDelivery::Exited(status));
        }
        if source.raw_os_error() != Some(libc::ESRCH) {
            return Err(OwnerError::process(
                ProcessOperation::Kill { role, pid, signal },
                source,
            ));
        }
    }
    Ok(SignalDelivery::Sent)
}

struct ChildTermination<'a> {
    child: &'a mut Child,
    role: ProcessRole,
}

impl TerminationOps for ChildTermination<'_> {
    fn kill(&mut self) -> Result<SignalDelivery, OwnerError> {
        send_signal_to_child(self.child, self.role, Signal::Kill)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }
}

struct OwnedProcess {
    child: Child,
    role: ProcessRole,
    state: ReapState,
}

impl OwnedProcess {
    fn spawn(
        command: &mut Command,
        queue: &Queue,
        role: ProcessRole,
    ) -> Result<(Self, Option<ExitStatus>), OwnerError> {
        let child = spawn_in_new_process_group(command).map_err(|source| {
            OwnerError::io(OwnerOperation::SpawnProcess { role }, source)
        })?;
        let mut process = Self {
            child,
            role,
            state: ReapState::new(),
        };
        let pid = process.child.id();
        let registration = Event::process(
            pid,
            EventFlags::ADD | EventFlags::ONESHOT,
            EventFflags::EXIT,
        )
        .map_err(|source| OwnerError::io(OwnerOperation::BuildProcessEvent { role }, source))
        .and_then(|event| {
            queue
                .register(event)
                .map_err(|source| OwnerError::io(OwnerOperation::RegisterProcessEvent { role }, source))
        });
        if let Err(register_error) = registration {
            match process.child.try_wait() {
                Ok(Some(status)) => {
                    process.state.mark_reaped();
                    return Ok((process, Some(status)));
                }
                Ok(None) => return Err(register_error),
                Err(source) => {
                    let wait_error = OwnerError::process(
                        ProcessOperation::TryWait { role, pid },
                        source,
                    );
                    return Err(OwnerError::cleanup_failed(register_error, wait_error));
                }
            }
        }
        Ok((process, None))
    }

    fn id(&self) -> u32 {
        self.child.id()
    }

    fn try_wait_exit(&mut self) -> Result<Option<ExitStatus>, OwnerError> {
        if self.state.reaped() {
            return Ok(None);
        }
        let role = self.role;
        let pid = self.child.id();
        match self
            .child
            .try_wait()
            .map_err(|source| {
                OwnerError::process(ProcessOperation::TryWait { role, pid }, source)
            })? {
            Some(status) => {
                self.state.mark_reaped();
                Ok(Some(status))
            }
            None => Ok(None),
        }
    }

    fn send_signal_raw(&mut self, signal: Signal) -> Result<SignalDelivery, OwnerError> {
        let role = self.role;
        let delivery = send_signal_to_child(&mut self.child, role, signal)?;
        if matches!(delivery, SignalDelivery::Exited(_)) {
            self.state.mark_reaped();
        }
        Ok(delivery)
    }

    fn terminate_for_drop(&mut self) -> Result<(), OwnerError> {
        let Self { child, role, state } = self;
        let role = *role;
        let pid = child.id();
        let mut operations = ChildTermination { child, role };
        state.terminate(role, pid, &mut operations)
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        if let Err(error) = self.terminate_for_drop() {
            record_final_diagnostic(&format!("owned process cleanup failed: {error}"));
        }
    }
}

trait CleanupCore {
    fn stdin_closed(&self) -> bool;
    fn worker_is_exited(&self) -> bool;
    fn viewer_is_exited(&self) -> bool;
    fn apply<F: Fn(&[u8]) -> bool>(
        &mut self,
        event: BrokerOwnerEvent<'_>,
        now_ns: u64,
        is_shutdown: F,
    ) -> Result<Vec<BrokerOwnerEffect>, BrokerOwnerError>;
    fn viewer_request_requires_probe(&self, request: BrokerRequest) -> bool;
    fn control_read_plan(&self) -> Result<Option<ControlReadPlan>, BrokerOwnerError>;
    fn pending_control_remaining(&self) -> Option<&[u8]>;
    fn has_pending_control(&self) -> bool;
    fn next_deadline_ns(&self) -> Option<u64>;
    fn completion(&self) -> Option<BrokerCompletion>;
}

impl CleanupCore for BrokerOwner {
    fn stdin_closed(&self) -> bool {
        BrokerOwner::stdin_closed(self)
    }

    fn worker_is_exited(&self) -> bool {
        BrokerOwner::worker_is_exited(self)
    }

    fn viewer_is_exited(&self) -> bool {
        BrokerOwner::viewer_is_exited(self)
    }

    fn apply<F: Fn(&[u8]) -> bool>(
        &mut self,
        event: BrokerOwnerEvent<'_>,
        now_ns: u64,
        is_shutdown: F,
    ) -> Result<Vec<BrokerOwnerEffect>, BrokerOwnerError> {
        BrokerOwner::apply(self, event, now_ns, is_shutdown)
    }

    fn viewer_request_requires_probe(&self, request: BrokerRequest) -> bool {
        BrokerOwner::viewer_request_requires_probe(self, request)
    }

    fn control_read_plan(&self) -> Result<Option<ControlReadPlan>, BrokerOwnerError> {
        BrokerOwner::control_read_plan(self)
    }

    fn pending_control_remaining(&self) -> Option<&[u8]> {
        BrokerOwner::pending_control_remaining(self)
    }

    fn has_pending_control(&self) -> bool {
        BrokerOwner::has_pending_control(self)
    }

    fn next_deadline_ns(&self) -> Option<u64> {
        BrokerOwner::next_deadline_ns(self)
    }

    fn completion(&self) -> Option<BrokerCompletion> {
        BrokerOwner::completion(self)
    }
}

struct Owner<C: CleanupCore = BrokerOwner> {
    queue: Queue,
    broker: UnixStream,
    broker_frame: BrokerFrameReader,
    core: C,
    worker: OwnedProcess,
    viewer: Option<OwnedProcess>,
    worker_input: Option<ChildStdin>,
    origin: Instant,
    is_shutdown: fn(&[u8]) -> bool,
}

impl<C: CleanupCore> Owner<C> {
    fn now_ns(&self) -> u64 {
        let elapsed = self.origin.elapsed();
        let seconds = elapsed.as_secs();
        if seconds > u64::MAX / 1_000_000_000 {
            return u64::MAX;
        }
        seconds
            .saturating_mul(1_000_000_000)
            .saturating_add(u64::from(elapsed.subsec_nanos()))
    }

    fn sync_control_handle(&mut self) {
        if self.core.stdin_closed() {
            self.worker_input.take();
        }
    }

    fn reply(&mut self, bytes: [u8; BROKER_REQUEST_BYTES]) -> Result<(), OwnerError> {
        match self.broker.write(&bytes) {
            Ok(BROKER_REQUEST_BYTES) => Ok(()),
            Ok(written) => Err(OwnerError::PartialBrokerReply { written }),
            Err(source) => Err(OwnerError::io(OwnerOperation::WriteBroker, source)),
        }
    }

    fn probe_worker_exit(&mut self) -> Result<Option<ExitStatus>, OwnerError> {
        if self.core.worker_is_exited() {
            return Ok(None);
        }
        self.worker.try_wait_exit()
    }

    fn probe_viewer_exit(&mut self) -> Result<Option<ExitStatus>, OwnerError> {
        if self.core.viewer_is_exited() {
            return Ok(None);
        }
        match self.viewer.as_mut() {
            Some(viewer) => viewer.try_wait_exit(),
            None => Ok(None),
        }
    }

    fn observe_worker_exit(
        &mut self,
        status: ExitStatus,
        now_ns: u64,
    ) -> Result<(), OwnerError> {
        let exit = process_exit(status).into_core()?;
        self.apply_event(BrokerOwnerEvent::WorkerExitObserved(exit), now_ns)
    }

    fn observe_initial_worker_exit(
        &mut self,
        observed_exit: Option<ExitStatus>,
    ) -> Result<(), OwnerError> {
        let Some(status) = observed_exit else {
            return Ok(());
        };
        let exit = process_exit(status).into_core()?;
        self.apply_event(BrokerOwnerEvent::WorkerExitObserved(exit), 0)
    }

    fn observe_viewer_exit(
        &mut self,
        status: ExitStatus,
        now_ns: u64,
    ) -> Result<(), OwnerError> {
        let exit = process_exit(status).into_core()?;
        self.apply_event(BrokerOwnerEvent::ViewerExitObserved(exit), now_ns)
    }

    fn deliver_worker_signal(&mut self, signal: CoreSignal, now_ns: u64) -> Result<(), OwnerError> {
        if let Some(status) = self.probe_worker_exit()? {
            return self.observe_worker_exit(status, now_ns);
        }
        match self.worker.send_signal_raw(core_signal_to_os(signal))? {
            SignalDelivery::Sent => Ok(()),
            SignalDelivery::Exited(status) => self.observe_worker_exit(status, now_ns),
        }
    }

    fn deliver_worker_kill(&mut self, now_ns: u64) -> Result<(), OwnerError> {
        if let Some(status) = self.probe_worker_exit()? {
            return self.observe_worker_exit(status, now_ns);
        }
        match self.worker.send_signal_raw(Signal::Kill)? {
            SignalDelivery::Sent => Ok(()),
            SignalDelivery::Exited(status) => self.observe_worker_exit(status, now_ns),
        }
    }

    fn deliver_viewer_signal(&mut self, signal: CoreSignal, now_ns: u64) -> Result<(), OwnerError> {
        if self.viewer.is_none() {
            return Ok(());
        }
        if let Some(status) = self.probe_viewer_exit()? {
            return self.observe_viewer_exit(status, now_ns);
        }
        let delivery = {
            let Some(viewer) = self.viewer.as_mut() else {
                return Ok(());
            };
            viewer.send_signal_raw(core_signal_to_os(signal))
        };
        match delivery? {
            SignalDelivery::Sent => Ok(()),
            SignalDelivery::Exited(status) => self.observe_viewer_exit(status, now_ns),
        }
    }

    fn deliver_viewer_kill(&mut self, now_ns: u64) -> Result<(), OwnerError> {
        if self.viewer.is_none() {
            return Ok(());
        }
        if let Some(status) = self.probe_viewer_exit()? {
            return self.observe_viewer_exit(status, now_ns);
        }
        let delivery = {
            let Some(viewer) = self.viewer.as_mut() else {
                return Ok(());
            };
            viewer.send_signal_raw(Signal::Kill)
        };
        match delivery? {
            SignalDelivery::Sent => Ok(()),
            SignalDelivery::Exited(status) => self.observe_viewer_exit(status, now_ns),
        }
    }

    fn execute_effect(&mut self, effect: BrokerOwnerEffect, now_ns: u64) -> Result<(), OwnerError> {
        match effect {
            BrokerOwnerEffect::Reply(reply) => self.reply(reply.encode()),
            BrokerOwnerEffect::Diagnostic(diagnostic) => {
                match emit_diagnostic(&diagnostic.to_string()).map_err(OwnerError::Diagnostic)? {
                    DiagnosticFlush::Complete => {}
                    DiagnosticFlush::Pending => {}
                }
                Ok(())
            }
            BrokerOwnerEffect::SpawnViewer => Err(OwnerError::ViewerSpawnRequiresContext),
            BrokerOwnerEffect::SignalViewer(signal) => self.deliver_viewer_signal(signal, now_ns),
            BrokerOwnerEffect::KillViewer => self.deliver_viewer_kill(now_ns),
            BrokerOwnerEffect::SignalWorker(signal) => self.deliver_worker_signal(signal, now_ns),
            BrokerOwnerEffect::KillWorker => self.deliver_worker_kill(now_ns),
        }
    }

    fn execute_effects(
        &mut self,
        effects: Vec<BrokerOwnerEffect>,
        now_ns: u64,
    ) -> Result<(), OwnerError> {
        let mut deferred_error: Option<OwnerError> = None;
        for effect in effects {
            let is_kill = matches!(
                effect,
                BrokerOwnerEffect::KillViewer | BrokerOwnerEffect::KillWorker
            );
            match self.execute_effect(effect, now_ns) {
                Ok(()) => {}
                Err(error) if is_kill => {
                    deferred_error = Some(match deferred_error.take() {
                        Some(previous) => OwnerError::cleanup_failed(previous, error),
                        None => error,
                    });
                }
                Err(error) => {
                    return Err(match deferred_error.take() {
                        Some(previous) => OwnerError::cleanup_failed(previous, error),
                        None => error,
                    });
                }
            }
        }
        match deferred_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn apply_event(
        &mut self,
        event: BrokerOwnerEvent<'_>,
        now_ns: u64,
    ) -> Result<(), OwnerError> {
        let is_shutdown = self.is_shutdown;
        let effects = self
            .core
            .apply(event, now_ns, is_shutdown)
            .map_err(|source| OwnerError::broker(BrokerOperation::Apply, source))?;
        self.sync_control_handle();
        self.execute_effects(effects, now_ns)
    }

    fn spawn_viewer(&mut self, make_viewer: &impl Fn(u16) -> Command) -> Result<(), OwnerError> {
        let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|source| OwnerError::io(OwnerOperation::ReserveViewerPort, source))?;
        let port = reservation
            .local_addr()
            .map_err(|source| OwnerError::io(OwnerOperation::ViewerPortAddress, source))?
            .port();
        let mut command = make_viewer(port);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        prepare_child(&mut command, None);
        drop(reservation);
        let (mut process, observed_exit) =
            match OwnedProcess::spawn(&mut command, &self.queue, ProcessRole::Viewer) {
                Ok(spawned) => spawned,
                Err(spawn_error) => {
                    let diagnostic_result = emit_diagnostic(&format!(
                        "cannot spawn owned viewer: {spawn_error}"
                    ))
                    .map_err(OwnerError::Diagnostic);
                    if let Err(diagnostic_error) = diagnostic_result {
                        return Err(OwnerError::cleanup_failed(spawn_error, diagnostic_error));
                    }
                    let now_ns = self.now_ns();
                    return self.apply_event(BrokerOwnerEvent::ViewerSpawnFailed, now_ns);
                }
            };
        let pid = Pid(process.id());
        let now_ns = self.now_ns();
        let is_shutdown = self.is_shutdown;
        let effects = match self.core.apply(
            BrokerOwnerEvent::ViewerSpawned { pid, port },
            now_ns,
            is_shutdown,
        ) {
            Ok(effects) => effects,
            Err(source) => {
                let primary = OwnerError::broker(BrokerOperation::Apply, source);
                return Err(with_process_cleanup(primary, &mut process));
            }
        };
        if let Some(status) = observed_exit {
            let quiet = match process_exit(status).into_core() {
                Ok(exit) => match self.core.apply(
                    BrokerOwnerEvent::ViewerExitObserved(exit),
                    now_ns,
                    is_shutdown,
                ) {
                    Ok(quiet) => quiet,
                    Err(source) => {
                        let primary = OwnerError::broker(BrokerOperation::Apply, source);
                        return Err(with_process_cleanup(primary, &mut process));
                    }
                },
                Err(primary) => return Err(with_process_cleanup(primary, &mut process)),
            };
            if !quiet.is_empty()
                && let Err(error) = self.execute_effects(quiet, now_ns)
            {
                return Err(with_process_cleanup(error, &mut process));
            }
        }
        self.viewer = Some(process);
        self.sync_control_handle();
        self.execute_effects(effects, now_ns)
    }

    fn rpc(&mut self, make_viewer: &impl Fn(u16) -> Command) -> Result<(), OwnerError> {
        let read = {
            let broker = &mut self.broker;
            let frame = &mut self.broker_frame;
            broker.read(frame.spare_mut())
        };
        match read {
            Ok(0) => {
                let event = Event::descriptor(
                    self.broker.as_raw_fd(),
                    EventFilter::Read,
                    EventFlags::DELETE,
                    EventFflags::NONE,
                )
                .map_err(|source| {
                    OwnerError::io(OwnerOperation::DeregisterBrokerRead, source)
                })?;
                self.queue.register(event).map_err(|source| {
                    OwnerError::io(OwnerOperation::DeregisterBrokerRead, source)
                })?;
                let now_ns = self.now_ns();
                self.apply_event(BrokerOwnerEvent::BrokerClosed, now_ns)?;
                return Ok(());
            }
            Ok(count) => self.broker_frame.commit(count),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(source) => return Err(OwnerError::io(OwnerOperation::ReadBroker, source)),
        }
        let Some(frame) = self.broker_frame.take_frame() else {
            return Ok(());
        };
        if let Ok(request) = BrokerRequest::decode(&frame)
            && self.core.viewer_request_requires_probe(request)
            && let Some(status) = self.probe_viewer_exit()?
        {
            let now_ns = self.now_ns();
            self.apply_event(
                BrokerOwnerEvent::ViewerExitObserved(process_exit(status).into_core()?),
                now_ns,
            )?;
        }
        let now_ns = self.now_ns();
        let is_shutdown = self.is_shutdown;
        let effects = self
            .core
            .apply(
                BrokerOwnerEvent::BrokerFrame(frame),
                now_ns,
                is_shutdown,
            )
            .map_err(|source| OwnerError::broker(BrokerOperation::Apply, source))?;
        self.sync_control_handle();
        for effect in effects {
            match effect {
                BrokerOwnerEffect::SpawnViewer => self.spawn_viewer(make_viewer)?,
                other => self.execute_effect(other, now_ns)?,
            }
        }
        Ok(())
    }

    fn reap(&mut self) -> Result<(), OwnerError> {
        let worker_exit = self.probe_worker_exit()?;
        let viewer_exit = self.probe_viewer_exit()?;
        let now_ns = self.now_ns();
        let worker_exit = match worker_exit {
            Some(status) => Some(process_exit(status).into_core()?),
            None => None,
        };
        let viewer_exit = match viewer_exit {
            Some(status) => Some(process_exit(status).into_core()?),
            None => None,
        };
        self.apply_event(
            BrokerOwnerEvent::Reap {
                worker_exit,
                viewer_exit,
            },
            now_ns,
        )
    }

    fn forward_input(&mut self) -> Result<(), OwnerError> {
        let Some(plan) = self
            .core
            .control_read_plan()
            .map_err(|source| OwnerError::broker(BrokerOperation::ControlReadPlan, source))?
        else {
            return Ok(());
        };
        let mut buffer = [0_u8; CONTROL_READ_CHUNK_BYTES];
        let amount = plan.max_bytes.min(buffer.len());
        let Some(target) = buffer.get_mut(..amount) else {
            return Err(OwnerError::InvalidSliceRange {
                length: amount,
                capacity: buffer.len(),
            });
        };
        let count = match read_descriptor(libc::STDIN_FILENO, target) {
            Ok(count) => count,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(());
            }
            Err(source) => {
                return Err(OwnerError::io(OwnerOperation::ReadControlInput, source));
            }
        };
        if count == 0 {
            let now_ns = self.now_ns();
            return self.apply_event(BrokerOwnerEvent::ControlClosed, now_ns);
        }
        let Some(bytes) = buffer.get(..count) else {
            return Err(OwnerError::InvalidSliceRange {
                length: count,
                capacity: buffer.len(),
            });
        };
        let now_ns = self.now_ns();
        self.apply_event(
            BrokerOwnerEvent::ControlBytes {
                bytes,
                plan,
            },
            now_ns,
        )
    }

    fn write_control(&mut self) -> Result<(), OwnerError> {
        let write_result = {
            let remaining = match self.core.pending_control_remaining() {
                Some(bytes) if !bytes.is_empty() => bytes,
                Some(_) => {
                    let now_ns = self.now_ns();
                    return self.apply_event(BrokerOwnerEvent::ControlWritten { count: 0 }, now_ns);
                }
                None => return Ok(()),
            };
            let Some(input) = self.worker_input.as_mut() else {
                return Err(OwnerError::ControlClosed);
            };
            input.write(remaining)
        };
        match write_result {
            Ok(0) => Err(OwnerError::ControlWriteZero),
            Ok(count) => {
                let now_ns = self.now_ns();
                self.apply_event(BrokerOwnerEvent::ControlWritten { count }, now_ns)
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(source) => Err(OwnerError::io(OwnerOperation::WriteControlOutput, source)),
        }
    }

    fn deadlines(&mut self) -> Result<Option<Duration>, OwnerError> {
        let now_ns = self.now_ns();
        self.apply_event(BrokerOwnerEvent::Deadlines, now_ns)?;
        let next = self.core.next_deadline_ns();
        let now_ns = self.now_ns();
        Ok(next.map(|deadline| Duration::from_nanos(deadline.saturating_sub(now_ns))))
    }

    fn abandon_on_error(&mut self) -> Result<(), OwnerError> {
        let now_ns = self.now_ns();
        let is_shutdown = self.is_shutdown;
        let effects = self
            .core
            .apply(BrokerOwnerEvent::OwnerError, now_ns, is_shutdown)
            .map_err(|source| OwnerError::broker(BrokerOperation::Apply, source))?;
        self.sync_control_handle();
        self.execute_effects(effects, now_ns)
    }

    fn fail(&mut self, primary: OwnerError) -> OwnerError {
        let reported = emit_reliable_diagnostic(&format!(
            "owner failed: {primary}; recording completion is unconfirmed"
        ))
        .map_err(OwnerError::Diagnostic);
        let abandoned = self.abandon_on_error();
        match (reported, abandoned) {
            (Ok(()), Ok(())) => primary,
            (Err(report), Ok(())) => OwnerError::cleanup_failed(primary, report),
            (Ok(()), Err(abandon)) => OwnerError::cleanup_failed(primary, abandon),
            (Err(report), Err(abandon)) => {
                let reported_failure = OwnerError::cleanup_failed(primary, report);
                OwnerError::cleanup_failed(reported_failure, abandon)
            }
        }
    }

    fn run(&mut self, make_viewer: &impl Fn(u16) -> Command) -> Result<ExitCode, OwnerError> {
        loop {
            let diagnostic_pending = flush_diagnostic_nonblocking()
                .map_err(OwnerError::Diagnostic)?
                == DiagnosticFlush::Pending;
            self.reap()?;
            if let Some(completion) = self.core.completion() {
                emit_reliable_diagnostic(&completion.diagnostic.to_string())
                    .map_err(OwnerError::Diagnostic)?;
                return Ok(ExitCode::from(completion.exit.exit_code()));
            }
            let timeout = self.deadlines()?;
            let timeout = if diagnostic_pending {
                Some(match timeout {
                    Some(current) => current.min(DIAGNOSTIC_RETRY_INTERVAL),
                    None => DIAGNOSTIC_RETRY_INTERVAL,
                })
            } else {
                timeout
            };
            let stdin_disabled = self.core.stdin_closed() || self.core.has_pending_control();
            let stdin_event = Event::descriptor(
                libc::STDIN_FILENO,
                EventFilter::Read,
                EventFlags::ADD
                    | if stdin_disabled {
                        EventFlags::DISABLE
                    } else {
                        EventFlags::ENABLE
                    },
                EventFflags::NONE,
            )
            .map_err(|source| OwnerError::io(OwnerOperation::RegisterStdinEvent, source))?;
            self.queue
                .register(stdin_event)
                .map_err(|source| OwnerError::io(OwnerOperation::RegisterStdinEvent, source))?;
            if let Some(input) = self.worker_input.as_ref() {
                let write_event = Event::descriptor(
                    input.as_raw_fd(),
                    EventFilter::Write,
                    EventFlags::ADD
                        | if self.core.has_pending_control() {
                            EventFlags::ENABLE
                        } else {
                            EventFlags::DISABLE
                        },
                    EventFflags::NONE,
                )
                .map_err(|source| {
                    OwnerError::io(OwnerOperation::RegisterControlWriteEvent, source)
                })?;
                self.queue.register(write_event).map_err(|source| {
                    OwnerError::io(OwnerOperation::RegisterControlWriteEvent, source)
                })?;
            }
            let mut events = [Event::empty(); 8];
            let count = match self.queue.wait(&mut events, timeout) {
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(source) => return Err(OwnerError::io(OwnerOperation::WaitEvents, source)),
            };
            let broker_ident = descriptor_ident(self.broker.as_raw_fd()).map_err(|source| {
                OwnerError::io(OwnerOperation::DescriptorIdent, source)
            })?;
            let stdin_ident = descriptor_ident(libc::STDIN_FILENO).map_err(|source| {
                OwnerError::io(OwnerOperation::DescriptorIdent, source)
            })?;
            let Some(ready_events) = events.get(..count) else {
                return Err(OwnerError::InvalidEventCount {
                    count,
                    capacity: events.len(),
                });
            };
            for event in ready_events {
                match event.filter() {
                    EventFilter::Signal => {
                        let now_ns = self.now_ns();
                        let signal = if event.matched_signal() == Some(Signal::User1) {
                            CoreSignal::User1
                        } else {
                            CoreSignal::Interrupt
                        };
                        self.apply_event(BrokerOwnerEvent::Signal(signal), now_ns)?;
                    }
                    EventFilter::Read => {
                        if event.ident() == broker_ident {
                            self.rpc(make_viewer)?;
                        } else if event.ident() == stdin_ident {
                            self.forward_input()?;
                        }
                    }
                    EventFilter::Write => self.write_control()?,
                    _ => {}
                }
            }
        }
    }
}

fn with_process_cleanup(primary: OwnerError, process: &mut OwnedProcess) -> OwnerError {
    match process.terminate_for_drop() {
        Ok(()) => primary,
        Err(cleanup) => OwnerError::cleanup_failed(primary, cleanup),
    }
}

fn combine_owner_outcome(
    outcome: Result<ExitCode, OwnerError>,
    cleanup: Result<(), OwnerError>,
) -> Result<ExitCode, OwnerError> {
    match (outcome, cleanup) {
        (Ok(code), Ok(())) => Ok(code),
        (Ok(_), Err(error)) => Err(error),
        (Err(error), Ok(())) => Err(error),
        (Err(primary), Err(cleanup)) => Err(OwnerError::cleanup_failed(primary, cleanup)),
    }
}

pub fn run(
    mut worker: Command,
    make_viewer: impl Fn(u16) -> Command,
    is_shutdown: fn(&[u8]) -> bool,
) -> ExitCode {
    let result = (|| -> Result<ExitCode, OwnerError> {
        let queue = Queue::new()
            .map_err(|source| OwnerError::io(OwnerOperation::KqueueNew, source))?;
        let mut signals = Signals::new(&queue)?;
        set_nonblocking(libc::STDIN_FILENO, NonBlocking::Enabled)
            .map_err(|source| OwnerError::io(OwnerOperation::ConfigureStdin, source))?;
        set_nonblocking(libc::STDERR_FILENO, NonBlocking::Enabled)
            .map_err(|source| OwnerError::io(OwnerOperation::ConfigureStderr, source))?;
        let (broker, endpoint) = UnixStream::pair()
            .map_err(|source| OwnerError::io(OwnerOperation::BrokerPair, source))?;
        broker
            .set_nonblocking(true)
            .map_err(|source| OwnerError::io(OwnerOperation::ConfigureBroker, source))?;
        let broker_event = Event::descriptor(
            broker.as_raw_fd(),
            EventFilter::Read,
            EventFlags::ADD,
            EventFflags::NONE,
        )
        .map_err(|source| OwnerError::io(OwnerOperation::RegisterBrokerRead, source))?;
        queue
            .register(broker_event)
            .map_err(|source| OwnerError::io(OwnerOperation::RegisterBrokerRead, source))?;
        worker.env(BROKER_FD, endpoint.as_raw_fd().to_string());
        worker
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        prepare_child(&mut worker, Some(endpoint.as_raw_fd()));
        let (mut worker, observed_worker_exit) =
            OwnedProcess::spawn(&mut worker, &queue, ProcessRole::Worker)?;
        drop(endpoint);
        let worker_input = worker
            .child
            .stdin
            .take()
            .ok_or(OwnerError::MissingWorkerControl)?;
        set_nonblocking(worker_input.as_raw_fd(), NonBlocking::Enabled).map_err(|source| {
            OwnerError::io(OwnerOperation::ConfigureWorkerInput, source)
        })?;
        let mut owner = Owner {
            queue,
            broker,
            broker_frame: BrokerFrameReader::new(),
            core: BrokerOwner::new(PRODUCTION_BROKER_POLICY),
            worker,
            viewer: None,
            worker_input: Some(worker_input),
            origin: Instant::now(),
            is_shutdown,
        };
        let outcome = match owner.observe_initial_worker_exit(observed_worker_exit) {
            Ok(()) => owner.run(&make_viewer),
            Err(error) => Err(error),
        };
        let outcome = match outcome {
            Ok(code) => Ok(code),
            Err(error) => Err(owner.fail(error)),
        };
        let signal_result = signals.restore();
        let combined = combine_owner_outcome(outcome, signal_result);
        let flushed = flush_diagnostic_bounded(Instant::now() + DIAGNOSTIC_FLUSH_BUDGET)
            .map_err(OwnerError::Diagnostic);
        combine_owner_outcome(combined, flushed)
    })();
    match result {
        Ok(code) => code,
        Err(error) => {
            record_final_diagnostic(&format!("cleanup owner error: {error}"));
            ExitCode::FAILURE
        }
    }
}

static CLIENT: OnceLock<Result<Mutex<UnixStream>, CleanupClientError>> = OnceLock::new();

fn initialize_client() -> Result<Mutex<UnixStream>, CleanupClientError> {
    let raw = std::env::var(BROKER_FD).map_err(|source| CleanupClientError::MissingOwner {
        source: Arc::new(source),
    })?;
    let fd = raw
        .parse::<RawFd>()
        .map_err(|source| CleanupClientError::InvalidDescriptor {
            source: Arc::new(source),
        })?;
    if fd <= libc::STDERR_FILENO {
        return Err(CleanupClientError::DescriptorOverlapsStandardIo { descriptor: fd });
    }
    let stream = take_inherited_unix_stream(fd).map_err(|source| {
        CleanupClientError::InheritedStream {
            source: Arc::new(source),
        }
    })?;
    stream
        .set_read_timeout(Some(BROKER_IO_TIMEOUT))
        .map_err(|source| CleanupClientError::StreamConfiguration {
            operation: StreamConfiguration::ReadTimeout,
            source: Arc::new(source),
        })?;
    stream
        .set_write_timeout(Some(BROKER_IO_TIMEOUT))
        .map_err(|source| CleanupClientError::StreamConfiguration {
            operation: StreamConfiguration::WriteTimeout,
            source: Arc::new(source),
        })?;
    Ok(Mutex::new(stream))
}

fn client() -> Result<&'static Mutex<UnixStream>, CleanupClientError> {
    CLIENT
        .get_or_init(initialize_client)
        .as_ref()
        .map_err(Clone::clone)
}

fn close_broker_stream(
    stream: &mut UnixStream,
    primary: CleanupClientError,
) -> CleanupClientError {
    match stream.shutdown(std::net::Shutdown::Both) {
        Ok(()) => primary,
        Err(source) => CleanupClientError::BrokerFailure {
            primary: Box::new(primary),
            cleanup: Box::new(CleanupClientError::BrokerShutdown {
                source: Arc::new(source),
            }),
        },
    }
}

fn exchange(
    frame: [u8; BROKER_REQUEST_BYTES],
) -> Result<[u8; BROKER_REQUEST_BYTES], CleanupClientError> {
    let mut stream = match client()?.lock() {
        Ok(stream) => stream,
        Err(_poisoned) => return Err(CleanupClientError::BrokerPoisoned),
    };
    let mut bytes = frame;
    if let Err(source) = stream.write_all(&bytes) {
        let primary = CleanupClientError::BrokerWrite {
            source: Arc::new(source),
        };
        return Err(close_broker_stream(&mut stream, primary));
    }
    if let Err(source) = stream.read_exact(&mut bytes) {
        let primary = CleanupClientError::BrokerRead {
            source: Arc::new(source),
        };
        return Err(close_broker_stream(&mut stream, primary));
    }
    Ok(bytes)
}

pub fn require_owner() -> Result<(), CleanupClientError> {
    match client() {
        Ok(_) => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn begin_cleanup() -> Result<(), CleanupClientError> {
    let bytes = exchange(BrokerRequest::BeginCleanup.encode())?;
    match BeginCleanupReply::decode(&bytes) {
        BeginCleanupReply::Accepted => Ok(()),
        BeginCleanupReply::Rejected => Err(ViewerLeaseError::Rejected.into()),
    }
}

pub struct ViewerLease {
    core: ViewerLeaseCore,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerPresence {
    Running,
    Exited,
    Unknown(CleanupClientError),
}

fn viewer_presence_reply(core: &ViewerLeaseCore, reply: ViewerStatusReply) -> ViewerPresence {
    match core.apply_presence_reply(reply) {
        Ok(LeasePresence::Running) => ViewerPresence::Running,
        Ok(LeasePresence::Exited) => ViewerPresence::Exited,
        Err(source) => ViewerPresence::Unknown(CleanupClientError::from(source)),
    }
}

fn apply_stop_reply(
    core: &mut ViewerLeaseCore,
    reply: StopViewerReply,
) -> Result<(), CleanupClientError> {
    core.apply_stop_reply(reply)?;
    Ok(())
}

impl ViewerLease {
    pub fn start() -> Result<Self, CleanupClientError> {
        let bytes = exchange(BrokerRequest::StartViewer.encode())?;
        let reply = StartViewerReply::decode(&bytes)?;
        let core = ViewerLeaseCore::from_reply(reply)?;
        let port = core.port();
        Ok(Self { core, port })
    }

    pub fn presence(&self) -> ViewerPresence {
        let request = match self.core.presence_request() {
            Ok(request) => request,
            Err(source) => {
                return ViewerPresence::Unknown(CleanupClientError::from(source));
            }
        };
        let bytes = match exchange(request.encode()) {
            Ok(bytes) => bytes,
            Err(error) => return ViewerPresence::Unknown(error),
        };
        viewer_presence_reply(&self.core, ViewerStatusReply::decode(&bytes))
    }

    pub fn stop(&mut self) -> Result<(), CleanupClientError> {
        let Some(request) = self.core.stop_request() else {
            return Ok(());
        };
        let bytes = exchange(request.encode())?;
        let reply = StopViewerReply::decode(&bytes);
        apply_stop_reply(&mut self.core, reply)
    }
}

impl Drop for ViewerLease {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            record_final_diagnostic(&format!("owned viewer lease cleanup failed: {error}"));
        }
    }
}

#[cfg(test)]
#[path = "native_cleanup_owner_tests.rs"]
mod tests;
