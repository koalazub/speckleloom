use std::ffi::OsString;
use std::fmt::{Display, Formatter};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use prophesee_events::child_progress::{
    self, LIVE_DATA_LINE, ProgressStage, VIEWER_READY_PREFIX, parse_progress_line,
};
use prophesee_events::importer::SpatialRoi;

use super::wake::{WakeNotify, lock_unpoisoned, wait_timeout_unpoisoned, wait_unpoisoned};

pub const MAX_JOB_DIAGNOSTIC_BYTES: usize = 8192;
const CANCEL_GRACE: Duration = Duration::from_secs(1);
const OUTPUT_LINE_LIMIT: u64 = 513;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeEventJobKind {
    AnalyzeRerun {
        start_us: u64,
        roi: Option<SpatialRoi>,
    },
    InspectInterval {
        start_us: u64,
        end_us_exclusive: u128,
        roi: Option<SpatialRoi>,
    },
    ExportArrays,
}

impl NativeEventJobKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::AnalyzeRerun { .. } => "Open in Rerun",
            Self::InspectInterval { .. } => "Open selection",
            Self::ExportArrays => "Export arrays",
        }
    }

    pub const fn opens_viewer(self) -> bool {
        !matches!(self, Self::ExportArrays)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeEventJobStage {
    Validate,
    Export,
    Analyze,
    Spatial,
    Finalize,
    ViewerStarting,
    ExportStarting,
    ViewerReady { port: u16 },
    LiveData,
}

impl NativeEventJobStage {
    pub fn from_progress(stage: ProgressStage) -> Self {
        match stage {
            ProgressStage::Validate => Self::Validate,
            ProgressStage::Export => Self::Export,
            ProgressStage::Analyze => Self::Analyze,
            ProgressStage::Spatial => Self::Spatial,
            ProgressStage::Finalize => Self::Finalize,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Validate => "validate",
            Self::Export => "export",
            Self::Analyze => "Streaming native analysis to Rerun",
            Self::Spatial => "Finalizing sampled spatial views",
            Self::Finalize => "Finalizing validated analysis",
            Self::ViewerStarting => "Starting packaged Rerun viewer",
            Self::ExportStarting => "Starting event array export",
            Self::ViewerReady { .. } => "Packaged Rerun viewer ready; waiting for event data",
            Self::LiveData => "Rerun receiver acknowledged first native event data",
        }
    }
}

impl Display for NativeEventJobStage {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ViewerReady { port } => {
                write!(formatter, "Packaged Rerun viewer ready on port {port}")
            }
            stage => formatter.write_str(stage.as_str()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum NativeEventJobStatus {
    #[default]
    Idle,
    Starting,
    Running {
        stage: NativeEventJobStage,
        percent: Option<u8>,
        completed_bytes: u64,
        total_bytes: u64,
    },
    CancelRequested,
    Completed {
        summary: String,
    },
    Cancelled {
        message: String,
    },
    Failed {
        message: String,
    },
}

impl NativeEventJobStatus {
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Running { .. } | Self::CancelRequested
        )
    }

    pub const fn name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Running { .. } => "running",
            Self::CancelRequested => "cancel_requested",
            Self::Completed { .. } => "completed",
            Self::Cancelled { .. } => "cancelled",
            Self::Failed { .. } => "failed",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeEventJobSnapshot {
    pub id: Option<u64>,
    pub kind: Option<NativeEventJobKind>,
    pub source: Option<PathBuf>,
    pub destination: Option<PathBuf>,
    pub status: NativeEventJobStatus,
    pub diagnostics: String,
    pub viewer_endpoint: Option<String>,
}

#[derive(Debug)]
pub enum EventJobError {
    Closed,
    AdmissionSuspended,
    AlreadyActive { kind: Option<NativeEventJobKind> },
    EmptyExecutable,
    EmptySource,
    MissingDestination,
    MissingViewer,
    InvalidArguments,
    IdExhausted,
    NotCancellable,
    Thread { source: std::io::Error },
}

impl Display for EventJobError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => formatter.write_str("event jobs are closed for shutdown"),
            Self::AdmissionSuspended => {
                formatter.write_str("event job admission is suspended while closing")
            }
            Self::AlreadyActive { kind } => match kind {
                Some(kind) => write!(formatter, "{} is still running", kind.label()),
                None => formatter.write_str("another event job is still running"),
            },
            Self::EmptyExecutable => formatter.write_str("event tool executable path is empty"),
            Self::EmptySource => formatter.write_str("event job source path is empty"),
            Self::MissingDestination => {
                formatter.write_str("native event export requires a destination directory")
            }
            Self::MissingViewer => formatter.write_str("packaged Rerun viewer path is unavailable"),
            Self::InvalidArguments => {
                formatter.write_str("event job arguments do not match the requested kind")
            }
            Self::IdExhausted => formatter.write_str("event job identifier space is exhausted"),
            Self::NotCancellable => formatter.write_str("event job cancellation is unavailable"),
            Self::Thread { source } => {
                write!(formatter, "could not start event job thread: {source}")
            }
        }
    }
}

impl std::error::Error for EventJobError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Thread { source } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobOutputUpdate {
    Stage {
        stage: NativeEventJobStage,
        percent: Option<u8>,
        completed_bytes: u64,
        total_bytes: u64,
    },
    ViewerReady {
        port: u16,
    },
    LiveData,
}

pub fn parse_job_output_line(line: &str) -> Option<JobOutputUpdate> {
    if let Some(raw_port) = line.strip_prefix(VIEWER_READY_PREFIX) {
        let port = match raw_port.parse::<u16>() {
            Ok(port) => port,
            Err(_) => return None,
        };
        if port == 0 {
            return None;
        }
        return Some(JobOutputUpdate::ViewerReady { port });
    }
    if line == LIVE_DATA_LINE {
        return Some(JobOutputUpdate::LiveData);
    }
    let (stage, completed_bytes, total_bytes) = parse_progress_line(line)?;
    Some(JobOutputUpdate::Stage {
        stage: NativeEventJobStage::from_progress(stage),
        percent: progress_percent(stage, completed_bytes, total_bytes),
        completed_bytes,
        total_bytes,
    })
}

pub fn progress_percent(
    stage: ProgressStage,
    completed_bytes: u64,
    total_bytes: u64,
) -> Option<u8> {
    if stage == ProgressStage::Finalize {
        return Some(95);
    }
    if total_bytes == 0 {
        return None;
    }
    let fraction = (completed_bytes.min(total_bytes) as f64 / total_bytes as f64).clamp(0.0, 1.0);
    let (base, span) = match stage {
        ProgressStage::Validate => (0.0, 20.0),
        ProgressStage::Export | ProgressStage::Analyze => (20.0, 72.0),
        ProgressStage::Spatial => (92.0, 3.0),
        ProgressStage::Finalize => return Some(95),
    };
    Some((base + span * fraction).round() as u8)
}

pub fn event_job_arguments(
    kind: NativeEventJobKind,
    source: &Path,
    destination: Option<&Path>,
    viewer_app: Option<&Path>,
) -> Result<Vec<OsString>, EventJobError> {
    if source.as_os_str().is_empty() {
        return Err(EventJobError::EmptySource);
    }
    let subcommand = match kind {
        NativeEventJobKind::AnalyzeRerun { .. } | NativeEventJobKind::InspectInterval { .. } => {
            "view"
        }
        NativeEventJobKind::ExportArrays => "export",
    };
    let mut arguments: Vec<OsString> = vec![subcommand.into(), source.as_os_str().to_owned()];
    match kind {
        NativeEventJobKind::AnalyzeRerun { start_us, roi }
        | NativeEventJobKind::InspectInterval { start_us, roi, .. } => {
            if destination.is_some() {
                return Err(EventJobError::InvalidArguments);
            }
            let viewer = viewer_app
                .filter(|path| !path.as_os_str().is_empty())
                .ok_or(EventJobError::MissingViewer)?;
            arguments.push("--viewer-app".into());
            arguments.push(viewer.as_os_str().to_owned());
            if let NativeEventJobKind::InspectInterval {
                start_us,
                end_us_exclusive,
                ..
            } = kind
            {
                arguments.extend([
                    "--start-us".into(),
                    start_us.to_string().into(),
                    "--end-us".into(),
                    end_us_exclusive.to_string().into(),
                    "--stride".into(),
                    "1".into(),
                ]);
            } else if start_us != 0 {
                arguments.extend(["--start-us".into(), start_us.to_string().into()]);
            }
            if let Some(roi) = roi {
                arguments.extend(["--roi".into(), roi.format_compact().into()]);
            }
        }
        NativeEventJobKind::ExportArrays => {
            let destination = destination
                .filter(|path| !path.as_os_str().is_empty())
                .ok_or(EventJobError::MissingDestination)?;
            arguments.push("--output".into());
            arguments.push(destination.as_os_str().to_owned());
        }
    }
    Ok(arguments)
}

pub fn default_event_tool_program() -> PathBuf {
    match std::env::current_exe() {
        Ok(executable) => match executable.parent() {
            Some(directory) => directory.join("prophesee-events"),
            None => PathBuf::from("prophesee-events"),
        },
        Err(_) => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("debug")
            .join("prophesee-events"),
    }
}

pub fn default_rerun_application() -> PathBuf {
    if let Some(configured) = std::env::var_os("PROPHESEE_RERUN_APP") {
        return PathBuf::from(configured);
    }
    match std::env::current_exe() {
        Ok(executable) => {
            let resources = executable
                .parent()
                .and_then(Path::parent)
                .map(|contents| contents.join("Resources").join("Rerun.app"));
            resources.unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("result/Applications/Prophesee Capture.app/Contents/Resources/Rerun.app")
            })
        }
        Err(_) => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("result/Applications/Prophesee Capture.app/Contents/Resources/Rerun.app"),
    }
}

#[derive(Default)]
struct CancelState {
    requested: bool,
    finished: bool,
}

struct CancelSignal {
    state: Mutex<CancelState>,
    condvar: Condvar,
}

impl CancelSignal {
    fn new() -> Self {
        Self {
            state: Mutex::new(CancelState::default()),
            condvar: Condvar::new(),
        }
    }

    fn request(&self) {
        let mut state = lock_unpoisoned(&self.state);
        state.requested = true;
        self.condvar.notify_all();
    }

    fn requested(&self) -> bool {
        lock_unpoisoned(&self.state).requested
    }

    fn finish(&self) {
        let mut state = lock_unpoisoned(&self.state);
        state.finished = true;
        self.condvar.notify_all();
    }
}

struct EventJobState {
    snapshot: NativeEventJobSnapshot,
    revision: u64,
    next_id: u64,
    admission_suspended: bool,
    closed: bool,
    cancel: Option<Arc<CancelSignal>>,
    output_error: bool,
}

struct JobShared {
    state: Mutex<EventJobState>,
    condvar: Condvar,
    wake: Arc<WakeNotify>,
}

pub struct NativeEventJobManager {
    shared: Arc<JobShared>,
    event_tool: PathBuf,
    rerun_application: Option<PathBuf>,
}

impl NativeEventJobManager {
    pub fn new(
        event_tool: PathBuf,
        rerun_application: Option<PathBuf>,
        wake: Arc<WakeNotify>,
    ) -> Self {
        Self {
            shared: Arc::new(JobShared {
                state: Mutex::new(EventJobState {
                    snapshot: NativeEventJobSnapshot::default(),
                    revision: 0,
                    next_id: 1,
                    admission_suspended: false,
                    closed: false,
                    cancel: None,
                    output_error: false,
                }),
                condvar: Condvar::new(),
                wake,
            }),
            event_tool,
            rerun_application,
        }
    }

    pub fn default_paths(wake: Arc<WakeNotify>) -> Self {
        Self::new(
            default_event_tool_program(),
            Some(default_rerun_application()),
            wake,
        )
    }

    pub fn snapshot(&self) -> NativeEventJobSnapshot {
        lock_unpoisoned(&self.shared.state).snapshot.clone()
    }

    pub fn revision(&self) -> u64 {
        lock_unpoisoned(&self.shared.state).revision
    }

    pub fn can_start(&self) -> bool {
        let state = lock_unpoisoned(&self.shared.state);
        !state.closed
            && !state.admission_suspended
            && !state.snapshot.status.is_active()
            && state.cancel.is_none()
    }

    pub fn set_admission_suspended(&mut self, suspended: bool) {
        let mut state = lock_unpoisoned(&self.shared.state);
        if state.admission_suspended != suspended {
            state.admission_suspended = suspended;
            state.revision = state.revision.wrapping_add(1).max(1);
        }
    }

    pub fn start(
        &mut self,
        kind: NativeEventJobKind,
        source: PathBuf,
        destination: Option<PathBuf>,
    ) -> Result<u64, EventJobError> {
        if self.event_tool.as_os_str().is_empty() {
            return Err(EventJobError::EmptyExecutable);
        }
        let arguments = event_job_arguments(
            kind,
            &source,
            destination.as_deref(),
            self.rerun_application.as_deref(),
        )?;
        let (id, cancel) = {
            let mut state = lock_unpoisoned(&self.shared.state);
            if state.closed {
                return Err(EventJobError::Closed);
            }
            if state.admission_suspended {
                return Err(EventJobError::AdmissionSuspended);
            }
            if state.snapshot.status.is_active() {
                return Err(EventJobError::AlreadyActive {
                    kind: state.snapshot.kind,
                });
            }
            let id = state.next_id;
            state.next_id = state
                .next_id
                .checked_add(1)
                .ok_or(EventJobError::IdExhausted)?;
            let cancel = Arc::new(CancelSignal::new());
            state.snapshot = NativeEventJobSnapshot {
                id: Some(id),
                kind: Some(kind),
                source: Some(source.clone()),
                destination: destination.clone(),
                status: NativeEventJobStatus::Starting,
                diagnostics: String::new(),
                viewer_endpoint: None,
            };
            state.cancel = Some(Arc::clone(&cancel));
            state.output_error = false;
            state.revision = state.revision.wrapping_add(1).max(1);
            (id, cancel)
        };
        self.shared.wake.wake();
        let shared = Arc::clone(&self.shared);
        let executable = self.event_tool.clone();
        let viewer_application = self.rerun_application.clone();
        let thread_result = thread::Builder::new()
            .name(format!("rune-event-job-{id}"))
            .spawn(move || {
                run_event_job(
                    shared,
                    id,
                    executable,
                    viewer_application,
                    kind,
                    source,
                    destination,
                    arguments,
                    cancel,
                )
            });
        if let Err(source) = thread_result {
            finish_job(&self.shared, id, |_| NativeEventJobStatus::Failed {
                message: format!("Could not start the event job: {source}."),
            });
            return Err(EventJobError::Thread { source });
        }
        Ok(id)
    }

    pub fn cancel(&mut self) -> Result<bool, EventJobError> {
        let cancel = {
            let mut state = lock_unpoisoned(&self.shared.state);
            if !state.snapshot.status.is_active() {
                return Ok(false);
            }
            let cancel = state.cancel.clone().ok_or(EventJobError::NotCancellable)?;
            if !matches!(
                &state.snapshot.status,
                NativeEventJobStatus::CancelRequested
            ) {
                state.snapshot.status = NativeEventJobStatus::CancelRequested;
                state.revision = state.revision.wrapping_add(1).max(1);
            }
            cancel
        };
        cancel.request();
        self.shared.wake.wake();
        Ok(true)
    }

    pub fn shutdown(&mut self) -> bool {
        let (active, cancel) = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.admission_suspended = true;
            state.closed = true;
            let active = state.snapshot.status.is_active();
            let cancel = state.cancel.clone();
            if active {
                state.snapshot.status = NativeEventJobStatus::CancelRequested;
                state.revision = state.revision.wrapping_add(1).max(1);
            }
            (active, cancel)
        };
        if let Some(cancel) = cancel {
            if active {
                cancel.request();
            }
        }
        self.shared.wake.wake();
        active
    }

    pub fn reopen_after_rejected_shutdown(&mut self) -> bool {
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
            let changed = state.closed || state.admission_suspended;
            state.closed = false;
            state.admission_suspended = false;
            if changed {
                state.revision = state.revision.wrapping_add(1).max(1);
            }
            changed
        };
        if changed {
            self.shared.wake.wake();
        }
        changed
    }

    #[cfg(test)]
    pub(super) fn wait_for_terminal(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock_unpoisoned(&self.shared.state);
        while state.snapshot.status.is_active() {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = wait_timeout_unpoisoned(
                &self.shared.condvar,
                state,
                deadline.saturating_duration_since(now),
            );
        }
        true
    }
}

impl Drop for NativeEventJobManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn append_bounded(snapshot: &mut NativeEventJobSnapshot, line: &str) {
    let text = line.trim_end();
    if text.is_empty() {
        return;
    }
    if !snapshot.diagnostics.is_empty()
        && snapshot.diagnostics.len().saturating_add(1) > MAX_JOB_DIAGNOSTIC_BYTES
    {
        return;
    }
    if !snapshot.diagnostics.is_empty() {
        snapshot.diagnostics.push('\n');
    }
    for character in text.chars() {
        if snapshot
            .diagnostics
            .len()
            .saturating_add(character.len_utf8())
            > MAX_JOB_DIAGNOSTIC_BYTES
        {
            break;
        }
        snapshot.diagnostics.push(character);
    }
}

fn update_active_job<F: FnOnce(&mut NativeEventJobSnapshot)>(
    shared: &Arc<JobShared>,
    id: u64,
    update: F,
) {
    let changed = {
        let mut state = lock_unpoisoned(&shared.state);
        if state.snapshot.id != Some(id) || !state.snapshot.status.is_active() {
            false
        } else {
            let snapshot = &mut state.snapshot;
            let before = snapshot.clone();
            update(snapshot);
            let changed = *snapshot != before;
            if changed {
                state.revision = state.revision.wrapping_add(1).max(1);
            }
            changed
        }
    };
    if changed {
        shared.wake.wake();
    }
}

fn apply_output_update(shared: &Arc<JobShared>, id: u64, line: &str, update: JobOutputUpdate) {
    let changed = {
        let mut state = lock_unpoisoned(&shared.state);
        if state.snapshot.id != Some(id) || !state.snapshot.status.is_active() {
            false
        } else {
            let before = state.snapshot.clone();
            let snapshot = &mut state.snapshot;
            append_bounded(snapshot, line);
            match update {
                JobOutputUpdate::Stage {
                    stage,
                    percent,
                    completed_bytes,
                    total_bytes,
                } => {
                    if !matches!(&snapshot.status, NativeEventJobStatus::CancelRequested) {
                        snapshot.status = NativeEventJobStatus::Running {
                            stage,
                            percent,
                            completed_bytes,
                            total_bytes,
                        };
                    }
                }
                JobOutputUpdate::ViewerReady { port } => {
                    snapshot.viewer_endpoint = Some(format!("http://127.0.0.1:{port}"));
                    if !matches!(&snapshot.status, NativeEventJobStatus::CancelRequested) {
                        snapshot.status = NativeEventJobStatus::Running {
                            stage: NativeEventJobStage::ViewerReady { port },
                            percent: Some(0),
                            completed_bytes: 0,
                            total_bytes: 0,
                        };
                    }
                }
                JobOutputUpdate::LiveData => {
                    if !matches!(&snapshot.status, NativeEventJobStatus::CancelRequested) {
                        snapshot.status = NativeEventJobStatus::Running {
                            stage: NativeEventJobStage::LiveData,
                            percent: Some(20),
                            completed_bytes: 0,
                            total_bytes: 0,
                        };
                    }
                }
            }
            let changed = *snapshot != before;
            if changed {
                state.revision = state.revision.wrapping_add(1).max(1);
            }
            changed
        }
    };
    if changed {
        shared.wake.wake();
    }
}

fn record_diagnostic_line(shared: &Arc<JobShared>, id: u64, line: &str) {
    let changed = {
        let mut state = lock_unpoisoned(&shared.state);
        if state.snapshot.id != Some(id) || !state.snapshot.status.is_active() {
            false
        } else {
            let before = state.snapshot.diagnostics.clone();
            append_bounded(&mut state.snapshot, line);
            let changed = state.snapshot.diagnostics != before;
            if changed {
                state.revision = state.revision.wrapping_add(1).max(1);
            }
            changed
        }
    };
    if changed {
        shared.wake.wake();
    }
}

fn record_output_error(shared: &Arc<JobShared>, id: u64, message: &str) {
    let changed = {
        let mut state = lock_unpoisoned(&shared.state);
        if state.snapshot.id != Some(id) {
            false
        } else {
            state.output_error = true;
            let before = state.snapshot.diagnostics.clone();
            append_bounded(&mut state.snapshot, message);
            let changed = state.snapshot.diagnostics != before;
            if changed {
                state.revision = state.revision.wrapping_add(1).max(1);
            }
            changed
        }
    };
    if changed {
        shared.wake.wake();
    }
}

fn finish_job<F: FnOnce(&NativeEventJobSnapshot) -> NativeEventJobStatus>(
    shared: &Arc<JobShared>,
    id: u64,
    status: F,
) {
    let changed = {
        let mut state = lock_unpoisoned(&shared.state);
        if state.snapshot.id != Some(id) {
            false
        } else {
            let next = status(&state.snapshot);
            if state.snapshot.status == next {
                false
            } else {
                state.snapshot.status = next;
                state.cancel = None;
                state.revision = state.revision.wrapping_add(1).max(1);
                true
            }
        }
    };
    shared.condvar.notify_all();
    if changed {
        shared.wake.wake();
    }
}

fn run_event_job(
    shared: Arc<JobShared>,
    id: u64,
    executable: PathBuf,
    viewer_application: Option<PathBuf>,
    kind: NativeEventJobKind,
    source: PathBuf,
    _destination: Option<PathBuf>,
    arguments: Vec<OsString>,
    cancel: Arc<CancelSignal>,
) {
    if cancel.requested() {
        finish_job(&shared, id, |_| NativeEventJobStatus::Cancelled {
            message: "Cancelled before the event job started.".to_owned(),
        });
        return;
    }
    if !executable.is_file() {
        finish_job(&shared, id, |_| NativeEventJobStatus::Failed {
            message: format!(
                "The event tool is missing at {}. Reinstall Prophesee Capture, then try again.",
                executable.display()
            ),
        });
        return;
    }
    let mut command = Command::new(&executable);
    command
        .args(&arguments)
        .env(child_progress::ENVIRONMENT, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(source) => {
            finish_job(&shared, id, |_| NativeEventJobStatus::Failed {
                message: format!(
                    "Could not launch the event tool {}: {source}.",
                    executable.display()
                ),
            });
            return;
        }
    };
    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    update_active_job(&shared, id, |snapshot| {
        if !matches!(&snapshot.status, NativeEventJobStatus::CancelRequested) {
            snapshot.status = NativeEventJobStatus::Running {
                stage: if kind.opens_viewer() {
                    NativeEventJobStage::ViewerStarting
                } else {
                    NativeEventJobStage::ExportStarting
                },
                percent: Some(0),
                completed_bytes: 0,
                total_bytes: 0,
            };
        }
    });
    let watcher_cancel = Arc::clone(&cancel);
    let watcher_shared = Arc::clone(&shared);
    match thread::Builder::new()
        .name(format!("rune-event-job-watch-{id}"))
        .spawn(move || watch_cancellation(pid, watcher_cancel, watcher_shared, id))
    {
        Ok(_handle) => {}
        Err(source) => {
            record_output_error(
                &shared,
                id,
                &format!("Could not start event job cancellation watcher: {source}."),
            );
        }
    }
    if let Some(stdout) = stdout {
        let reader_shared = Arc::clone(&shared);
        match thread::Builder::new()
            .name(format!("rune-event-job-stdout-{id}"))
            .spawn(move || read_stdout_lines(stdout, reader_shared, id))
        {
            Ok(_handle) => {}
            Err(source) => {
                record_output_error(
                    &shared,
                    id,
                    &format!("Could not start event tool stdout reader: {source}."),
                );
            }
        }
    }
    if let Some(stderr) = stderr {
        let reader_shared = Arc::clone(&shared);
        match thread::Builder::new()
            .name(format!("rune-event-job-stderr-{id}"))
            .spawn(move || read_stderr_lines(stderr, reader_shared, id))
        {
            Ok(_handle) => {}
            Err(source) => {
                record_output_error(
                    &shared,
                    id,
                    &format!("Could not start event tool stderr reader: {source}."),
                );
            }
        }
    }
    let status = child.wait();
    cancel.finish();
    let cancelled = cancel.requested();
    match status {
        Ok(_exit) if cancelled => {
            let message = if kind.opens_viewer() {
                "Cancelled; the event job stopped and closed its output streams. If Rerun already opened, it stays open and independent.".to_owned()
            } else {
                "Cancelled; the event job stopped and closed its output streams. Any completed event export remains at its destination.".to_owned()
            };
            finish_job(&shared, id, |_| NativeEventJobStatus::Cancelled { message });
        }
        Ok(exit) if exit.success() => {
            let (output_error, diagnostics, viewer_endpoint) = {
                let state = lock_unpoisoned(&shared.state);
                (
                    state.output_error,
                    state.snapshot.diagnostics.clone(),
                    state.snapshot.viewer_endpoint.clone(),
                )
            };
            if output_error {
                fail_job_with_details(&shared, id, kind, &source, None, &diagnostics);
            } else if kind.opens_viewer() {
                match viewer_endpoint {
                    Some(endpoint) => {
                        finish_job(&shared, id, |_| NativeEventJobStatus::Completed {
                            summary: format!(
                                "Rerun opened {} and reported playback control at {endpoint}.",
                                source.display()
                            ),
                        });
                    }
                    None => {
                        let viewer = viewer_application
                            .map(|path| path.display().to_string())
                            .unwrap_or_else(|| "the packaged Rerun viewer".to_owned());
                        finish_job(&shared, id, |_| NativeEventJobStatus::Failed {
                            message: format!(
                                "Rerun did not report a playback endpoint for {}. Reinstall Prophesee Capture to restore {}.",
                                source.display(),
                                viewer
                            ),
                        });
                    }
                }
            } else {
                let summary = diagnostics
                    .lines()
                    .rev()
                    .find(|line| line.starts_with("Export complete:"))
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{} completed.", kind.label()));
                finish_job(&shared, id, |_| NativeEventJobStatus::Completed { summary });
            }
        }
        Ok(exit) => {
            let diagnostics = lock_unpoisoned(&shared.state).snapshot.diagnostics.clone();
            fail_job_with_details(&shared, id, kind, &source, exit.code(), &diagnostics);
        }
        Err(error) => {
            finish_job(&shared, id, |_| NativeEventJobStatus::Failed {
                message: format!("Event job failure: {error}."),
            });
        }
    }
}

fn fail_job_with_details(
    shared: &Arc<JobShared>,
    id: u64,
    kind: NativeEventJobKind,
    source: &Path,
    exit_code: Option<i32>,
    diagnostics: &str,
) {
    let mut message = match exit_code {
        Some(code) => format!(
            "{} failed for {} with exit code {code}. The source MCAP was not changed.",
            kind.label(),
            source.display()
        ),
        None => format!(
            "{} failed for {}. The source MCAP was not changed.",
            kind.label(),
            source.display()
        ),
    };
    let trimmed = diagnostics.trim();
    if !trimmed.is_empty() {
        message.push_str(" Details: ");
        for character in trimmed.chars().take(1024) {
            message.push(character);
        }
    }
    finish_job(shared, id, |_| NativeEventJobStatus::Failed { message });
}

fn watch_cancellation(pid: u32, cancel: Arc<CancelSignal>, shared: Arc<JobShared>, id: u64) {
    let requested = {
        let mut state = lock_unpoisoned(&cancel.state);
        while !state.requested && !state.finished {
            state = wait_unpoisoned(&cancel.condvar, state);
        }
        if !state.requested || state.finished {
            return;
        }
        true
    };
    if requested {
        signal_group(pid, "TERM", &shared, id);
        let deadline = Instant::now() + CANCEL_GRACE;
        let mut timed_out = false;
        let mut state = lock_unpoisoned(&cancel.state);
        while !state.finished {
            let now = Instant::now();
            if now >= deadline {
                timed_out = true;
                break;
            }
            state = wait_timeout_unpoisoned(
                &cancel.condvar,
                state,
                deadline.saturating_duration_since(now),
            );
        }
        drop(state);
        let still_active = {
            let state = lock_unpoisoned(&shared.state);
            state.snapshot.id == Some(id) && state.snapshot.status.is_active()
        };
        if timed_out && still_active {
            signal_group(pid, "KILL", &shared, id);
        }
    }
}

fn signal_group(pid: u32, signal: &str, shared: &Arc<JobShared>, id: u64) {
    let group = format!("-{pid}");
    match Command::new("/bin/kill")
        .args(["-s", signal, group.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) if status.success() => {}
        Ok(status) => {
            record_diagnostic_line(
                shared,
                id,
                &format!("event job cleanup signal {signal} exited with {status}"),
            );
        }
        Err(error) => {
            record_diagnostic_line(
                shared,
                id,
                &format!("event job cleanup signal {signal} failed: {error}"),
            );
        }
    }
}

fn read_stdout_lines(stdout: std::process::ChildStdout, shared: Arc<JobShared>, id: u64) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::with_capacity(513);
    loop {
        line.clear();
        match (&mut reader)
            .take(OUTPUT_LINE_LIMIT)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let trimmed = text.trim_end();
                match parse_job_output_line(trimmed) {
                    Some(update) => apply_output_update(&shared, id, trimmed, update),
                    None => record_diagnostic_line(&shared, id, trimmed),
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                record_output_error(
                    &shared,
                    id,
                    &format!("event tool stdout read failed: {error}"),
                );
                break;
            }
        }
    }
}

fn read_stderr_lines(stderr: std::process::ChildStderr, shared: Arc<JobShared>, id: u64) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::with_capacity(513);
    loop {
        line.clear();
        match (&mut reader)
            .take(OUTPUT_LINE_LIMIT)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let trimmed = text.trim_end();
                match parse_job_output_line(trimmed) {
                    Some(update) => apply_output_update(&shared, id, trimmed, update),
                    None => record_diagnostic_line(&shared, id, trimmed),
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                record_output_error(
                    &shared,
                    id,
                    &format!("event tool stderr read failed: {error}"),
                );
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        JobOutputUpdate, NativeEventJobKind, NativeEventJobManager, NativeEventJobStage,
        NativeEventJobStatus, event_job_arguments, parse_job_output_line, progress_percent,
    };
    use crate::rune_app::bridge::wake::WakeNotify;
    use prophesee_events::child_progress::{ProgressStage, progress_line};
    use prophesee_events::importer::SpatialRoi;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    #[test]
    fn output_protocol_lines_project_to_typed_stages_and_bounds() {
        let progress = progress_line(ProgressStage::Analyze, 50, 100);
        assert_eq!(
            parse_job_output_line(&progress),
            Some(JobOutputUpdate::Stage {
                stage: NativeEventJobStage::Analyze,
                percent: progress_percent(ProgressStage::Analyze, 50, 100),
                completed_bytes: 50,
                total_bytes: 100,
            })
        );
        assert_eq!(progress_percent(ProgressStage::Finalize, 0, 0), Some(95));
        assert_eq!(progress_percent(ProgressStage::Validate, 0, 0), None);
        assert_eq!(
            parse_job_output_line("PCAP_EVENT_VIEWER_READY\t9876"),
            Some(JobOutputUpdate::ViewerReady { port: 9876 })
        );
        assert_eq!(parse_job_output_line("PCAP_EVENT_VIEWER_READY\t0"), None);
        assert_eq!(
            parse_job_output_line("PCAP_EVENT_LIVE_DATA"),
            Some(JobOutputUpdate::LiveData)
        );
        assert_eq!(parse_job_output_line("ordinary diagnostic output"), None);
    }

    #[test]
    fn cli_arguments_match_view_and_export_contracts() -> Result<(), String> {
        let roi = SpatialRoi::new(1, 2, 30, 40)?;
        let view = event_job_arguments(
            NativeEventJobKind::AnalyzeRerun {
                start_us: 10,
                roi: Some(roi),
            },
            Path::new("/recordings/source.mcap"),
            None,
            Some(Path::new("/Applications/Rerun.app")),
        )
        .map_err(|error| error.to_string())?;
        let view_text = view
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(view_text.first().map(String::as_str), Some("view"));
        assert!(view_text.contains(&"--viewer-app".to_owned()));
        assert!(view_text.contains(&"--roi".to_owned()));
        assert!(view_text.contains(&"10".to_owned()));
        let inspect = event_job_arguments(
            NativeEventJobKind::InspectInterval {
                start_us: 5,
                end_us_exclusive: 25,
                roi: None,
            },
            Path::new("/recordings/source.mcap"),
            None,
            Some(Path::new("/Applications/Rerun.app")),
        )
        .map_err(|error| error.to_string())?;
        let inspect_text = inspect
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(inspect_text.contains(&"--end-us".to_owned()));
        assert!(inspect_text.contains(&"25".to_owned()));
        let export = event_job_arguments(
            NativeEventJobKind::ExportArrays,
            Path::new("/recordings/source.mcap"),
            Some(Path::new("/tmp/export")),
            None,
        )
        .map_err(|error| error.to_string())?;
        let export_text = export
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(export_text.first().map(String::as_str), Some("export"));
        assert!(export_text.contains(&"--output".to_owned()));
        assert!(
            event_job_arguments(
                NativeEventJobKind::ExportArrays,
                Path::new("/recordings/source.mcap"),
                None,
                None
            )
            .is_err()
        );
        assert!(
            event_job_arguments(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None
                },
                Path::new("/recordings/source.mcap"),
                None,
                None
            )
            .is_err()
        );
        assert!(
            event_job_arguments(
                NativeEventJobKind::ExportArrays,
                Path::new(""),
                Some(Path::new("/tmp/export")),
                None
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn admission_suspension_active_job_and_shutdown_reject_new_jobs() -> Result<(), String> {
        let wake = Arc::new(WakeNotify::new());
        let mut manager = NativeEventJobManager::new(
            PathBuf::from("/missing/prophesee-events"),
            Some(PathBuf::from("/missing/Rerun.app")),
            wake,
        );
        assert!(!manager.cancel().map_err(|error| error.to_string())?);
        manager.set_admission_suspended(true);
        let suspended = manager.start(
            NativeEventJobKind::ExportArrays,
            PathBuf::from("/tmp/source.mcap"),
            Some(PathBuf::from("/tmp/export")),
        );
        assert!(matches!(
            suspended,
            Err(super::EventJobError::AdmissionSuspended)
        ));
        manager.set_admission_suspended(false);
        {
            let mut state = super::lock_unpoisoned(&manager.shared.state);
            state.snapshot.status = NativeEventJobStatus::Running {
                stage: NativeEventJobStage::Analyze,
                percent: Some(10),
                completed_bytes: 1,
                total_bytes: 10,
            };
        }
        let active = manager.start(
            NativeEventJobKind::ExportArrays,
            PathBuf::from("/tmp/source.mcap"),
            Some(PathBuf::from("/tmp/export")),
        );
        assert!(matches!(
            active,
            Err(super::EventJobError::AlreadyActive { .. })
        ));
        assert!(!manager.can_start());
        manager.shutdown();
        let closed = manager.start(
            NativeEventJobKind::ExportArrays,
            PathBuf::from("/tmp/source.mcap"),
            Some(PathBuf::from("/tmp/export")),
        );
        assert!(matches!(closed, Err(super::EventJobError::Closed)));
        Ok(())
    }

    #[test]
    fn missing_executable_fails_job_off_the_calling_thread() -> Result<(), String> {
        let wake = Arc::new(WakeNotify::new());
        let mut manager = NativeEventJobManager::new(
            PathBuf::from("/definitely/missing/prophesee-events"),
            None,
            wake,
        );
        let _id = manager
            .start(
                NativeEventJobKind::ExportArrays,
                PathBuf::from("/tmp/source.mcap"),
                Some(PathBuf::from("/tmp/export")),
            )
            .map_err(|error| error.to_string())?;
        if !manager.wait_for_terminal(std::time::Duration::from_secs(2)) {
            return Err("event job did not reach a terminal state".to_owned());
        }
        let snapshot = manager.snapshot();
        assert!(matches!(
            &snapshot.status,
            NativeEventJobStatus::Failed { .. }
        ));
        assert_eq!(snapshot.status.name(), "failed");
        Ok(())
    }
}
