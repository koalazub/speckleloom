use prophesee_events::{
    child_progress::{self, ProgressStage},
    importer::SpatialRoi,
};
use std::{
    collections::HashMap,
    ffi::OsString,
    fmt::{Display, Formatter},
    future::Future,
    num::NonZeroU64,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    pin::Pin,
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll, Waker},
    thread,
};

mod lifecycle;

const MAX_DIAGNOSTIC_BYTES: usize = 8192;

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
    fn opens_viewer(self) -> bool {
        !matches!(self, Self::ExportArrays)
    }

    fn label(self) -> &'static str {
        match self {
            Self::AnalyzeRerun { .. } => "Open in Rerun",
            Self::InspectInterval { .. } => "Open selection",
            Self::ExportArrays => "Export arrays",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobDescriptor(NonZeroU64);

impl JobDescriptor {
    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }
}

impl Display for JobDescriptor {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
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
    fn from_progress(stage: ProgressStage) -> Self {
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

impl std::ops::Deref for NativeEventJobStage {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.as_str()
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
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeEventJobSnapshot {
    pub id: Option<JobDescriptor>,
    pub kind: Option<NativeEventJobKind>,
    pub source: Option<PathBuf>,
    pub destination: Option<PathBuf>,
    pub status: NativeEventJobStatus,
    pub diagnostics: String,
    pub viewer_endpoint: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum JobAdmission {
    #[default]
    Open,
    Suspended,
}

struct ManagerState {
    snapshot: NativeEventJobSnapshot,
    cancellation: Option<Arc<lifecycle::Cancellation>>,
    admission: JobAdmission,
}

struct JobInner {
    state: Mutex<ManagerState>,
    signal: Arc<JobSignal>,
    next_job_id: AtomicU64,
    rerun_application: Option<PathBuf>,
    timeouts: lifecycle::Timeouts,
}

impl JobInner {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, ManagerState> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                eprintln!("native event job state lock was poisoned: {poisoned}");
                let mut state = poisoned.into_inner();
                state.snapshot.status = NativeEventJobStatus::Failed {
                    message:
                        "Native event job state was interrupted. Reopen the app, then try again."
                            .into(),
                };
                state.cancellation = None;
                state
            }
        }
    }
}

fn lock_signal_state(signal: &JobSignal) -> std::sync::MutexGuard<'_, SignalState> {
    match signal.state.lock() {
        Ok(state) => state,
        Err(poisoned) => {
            eprintln!("native event job signal lock was poisoned: {poisoned}");
            poisoned.into_inner()
        }
    }
}

#[derive(Clone)]
pub struct NativeEventJobManager {
    inner: Arc<JobInner>,
}

impl Default for NativeEventJobManager {
    fn default() -> Self {
        Self::new(None)
    }
}

impl NativeEventJobManager {
    pub fn with_rerun_viewer(application: PathBuf) -> Self {
        Self::new(Some(application))
    }

    fn new(rerun_application: Option<PathBuf>) -> Self {
        Self::with_timeouts(rerun_application, lifecycle::Timeouts::default())
    }

    fn with_timeouts(rerun_application: Option<PathBuf>, timeouts: lifecycle::Timeouts) -> Self {
        Self {
            inner: Arc::new(JobInner {
                state: Mutex::new(ManagerState {
                    snapshot: NativeEventJobSnapshot::default(),
                    cancellation: None,
                    admission: JobAdmission::Open,
                }),
                signal: Arc::new(JobSignal::default()),
                next_job_id: AtomicU64::new(1),
                rerun_application,
                timeouts,
            }),
        }
    }
}

impl NativeEventJobManager {
    pub fn set_admission_suspended(&self, suspended: bool) {
        self.inner.lock_state().admission = if suspended {
            JobAdmission::Suspended
        } else {
            JobAdmission::Open
        };
        self.inner.signal.notify();
    }

    pub fn can_start(&self) -> bool {
        let state = self.inner.lock_state();
        state.admission == JobAdmission::Open && !state.snapshot.status.is_active()
    }

    pub fn preflight(&self, kind: NativeEventJobKind, source: &Path) -> Result<(), String> {
        {
            let state = self.inner.lock_state();
            if state.admission == JobAdmission::Suspended {
                return Err(closing_message());
            }
            if state.snapshot.status.is_active() {
                return Err(active_job_message(kind, state.snapshot.kind));
            }
        }
        if kind.opens_viewer() {
            validate_viewer(self.inner.rerun_application.as_deref())?;
        }
        validate_source(source, kind.opens_viewer())
    }

    pub fn snapshot(&self) -> NativeEventJobSnapshot {
        self.inner.lock_state().snapshot.clone()
    }

    pub fn subscribe(&self) -> NativeEventJobSubscription {
        NativeEventJobSubscription {
            signal: Arc::clone(&self.inner.signal),
            observed: lock_signal_state(&self.inner.signal).generation,
        }
    }

    pub fn start(
        &self,
        executable: PathBuf,
        kind: NativeEventJobKind,
        source: PathBuf,
        destination: Option<PathBuf>,
    ) -> Result<JobDescriptor, String> {
        self.preflight(kind, &source)?;
        if executable.as_os_str().is_empty() {
            return Err(
                "No event tool is configured. Reinstall Prophesee Capture, then try again.".into(),
            );
        }
        if !executable.is_file() {
            return Err(format!(
                "The event tool is missing at {}. Reinstall Prophesee Capture, then try again.",
                executable.display()
            ));
        }
        let cancellation = Arc::new(lifecycle::Cancellation::new().map_err(|error| {
            format!(
                "Could not prepare the event job: {error}. Restart Prophesee Capture, then try again."
            )
        })?);
        let id = JobDescriptor::new(self.inner.next_job_id.fetch_add(1, Ordering::Relaxed))
            .ok_or_else(|| "The event job identifier space is exhausted. Reopen Prophesee Capture, then try again.".to_owned())?;
        {
            let mut state = self.inner.lock_state();
            if state.admission == JobAdmission::Suspended {
                return Err(closing_message());
            }
            if state.snapshot.status.is_active() {
                return Err(active_job_message(kind, state.snapshot.kind));
            }
            state.snapshot = NativeEventJobSnapshot {
                id: Some(id),
                kind: Some(kind),
                source: Some(source.clone()),
                destination: destination.clone(),
                status: NativeEventJobStatus::Starting,
                diagnostics: String::new(),
                viewer_endpoint: None,
            };
            state.cancellation = Some(Arc::clone(&cancellation));
        }
        self.inner.signal.notify();
        let inner = Arc::clone(&self.inner);
        let panic_inner = Arc::clone(&self.inner);
        let spawn = thread::Builder::new()
            .name(format!("prophesee-event-job-{}", id.get()))
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    run_job(
                        inner,
                        id,
                        executable,
                        kind,
                        source,
                        destination,
                        cancellation,
                    )
                }));
                if result.is_err() {
                    fail_panicked_job(&panic_inner, id);
                }
            });
        if let Err(error) = spawn {
            finish_job(&self.inner, id, |_| NativeEventJobStatus::Failed {
                message: format!(
                    "Could not start the event job: {error}. Restart Prophesee Capture, then try again."
                ),
            });
            return Err(format!(
                "Could not start the event job: {error}. Restart Prophesee Capture, then try again."
            ));
        }
        Ok(id)
    }

    pub fn cancel(&self) -> Result<bool, String> {
        let result = {
            let mut state = self.inner.lock_state();
            if !state.snapshot.status.is_active() {
                return Ok(false);
            }
            let previous_status = state.snapshot.status.clone();
            let result = state
                .cancellation
                .as_ref()
                .ok_or_else(|| {
                    "The event job cannot be cancelled. Wait for it to finish, then try again."
                        .to_owned()
                })
                .and_then(|cancellation| {
                    cancellation.request().map_err(|error| {
                        format!(
                            "Could not wake event job cleanup: {error}. Wait for the job to finish, then try again."
                        )
                    })
                });
            if result.is_ok() {
                state.snapshot.status = NativeEventJobStatus::CancelRequested;
            } else {
                state.snapshot.status = previous_status;
            }
            if let Err(error) = &result {
                state.snapshot.diagnostics = append_bounded(&state.snapshot.diagnostics, error);
            }
            result
        };
        self.inner.signal.notify();
        result.map(|()| true)
    }
}

fn closing_message() -> String {
    "Prophesee Capture is closing, so new event jobs are unavailable. Reopen the app, then try again."
        .into()
}

fn active_job_message(
    requested: NativeEventJobKind,
    running: Option<NativeEventJobKind>,
) -> String {
    let running = running.map_or("Another event job", NativeEventJobKind::label);
    format!(
        "{running} is still running. Cancel it or wait for it to finish before starting {}.",
        requested.label()
    )
}

fn validate_viewer(application: Option<&Path>) -> Result<(), String> {
    let Some(application) = application.filter(|path| !path.as_os_str().is_empty()) else {
        return Err(
            "No packaged Rerun viewer is configured. Reinstall Prophesee Capture to restore Rerun.app, then choose Open in Rerun again."
                .into(),
        );
    };
    let executable = application.join("Contents/MacOS/Rerun");
    if !executable.is_file() {
        return Err(format!(
            "The packaged Rerun viewer is missing its Rerun executable at {}. Reinstall Prophesee Capture, then choose Open in Rerun again.",
            executable.display()
        ));
    }
    Ok(())
}

fn validate_source(source: &Path, require_content: bool) -> Result<(), String> {
    if source.as_os_str().is_empty() {
        return Err(
            "Select a recorded MCAP in Replay before opening it in Rerun or exporting event arrays."
                .into(),
        );
    }
    match std::fs::metadata(source) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "The replay MCAP is missing at {}. Reselect the recording, then try again.",
            source.display()
        )),
        Err(error) => Err(format!(
            "Cannot inspect the replay MCAP at {}: {error}. Check that the file is readable, then try again.",
            source.display()
        )),
        Ok(metadata) if !metadata.is_file() => Err(format!(
            "The replay path is not an MCAP file: {}. Reselect the recording, then try again.",
            source.display()
        )),
        Ok(metadata) if require_content && metadata.len() == 0 => Err(format!(
            "The replay MCAP is empty: {}. Reselect the recording; the source file was not changed.",
            source.display()
        )),
        Ok(_) => Ok(()),
    }
}

#[derive(Default)]
struct SignalState {
    generation: u64,
    closed: bool,
    wakers: HashMap<u64, Waker>,
}

#[derive(Default)]
struct JobSignal {
    state: Mutex<SignalState>,
    next_waiter: AtomicU64,
}

impl JobSignal {
    fn notify(&self) {
        let wakers = {
            let mut state = lock_signal_state(self);
            if state.closed {
                return;
            }
            state.generation = state.generation.wrapping_add(1);
            std::mem::take(&mut state.wakers)
                .into_values()
                .collect::<Vec<_>>()
        };
        for waker in wakers {
            waker.wake();
        }
    }

    fn close(&self) {
        let wakers = {
            let mut state = lock_signal_state(self);
            state.closed = true;
            std::mem::take(&mut state.wakers)
                .into_values()
                .collect::<Vec<_>>()
        };
        for waker in wakers {
            waker.wake();
        }
    }

    fn remove_waiter(&self, waiter: u64) {
        lock_signal_state(self).wakers.remove(&waiter);
    }
}

pub struct NativeEventJobSubscription {
    signal: Arc<JobSignal>,
    observed: u64,
}

impl NativeEventJobSubscription {
    pub fn changed(&mut self) -> impl Future<Output = bool> + '_ {
        let waiter = self.signal.next_waiter.fetch_add(1, Ordering::Relaxed);
        JobChanged {
            subscription: self,
            waiter,
            complete: false,
        }
    }
}

struct JobChanged<'a> {
    subscription: &'a mut NativeEventJobSubscription,
    waiter: u64,
    complete: bool,
}

impl Future for JobChanged<'_> {
    type Output = bool;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let signal = &this.subscription.signal;
        let mut state = lock_signal_state(signal);
        if state.closed {
            state.wakers.remove(&this.waiter);
            this.complete = true;
            return Poll::Ready(false);
        }
        if state.generation != this.subscription.observed {
            this.subscription.observed = state.generation;
            state.wakers.remove(&this.waiter);
            this.complete = true;
            return Poll::Ready(true);
        }
        match state.wakers.get_mut(&this.waiter) {
            Some(waker) if waker.will_wake(context.waker()) => {}
            Some(waker) => *waker = context.waker().clone(),
            None => {
                state.wakers.insert(this.waiter, context.waker().clone());
            }
        }
        Poll::Pending
    }
}

impl Drop for JobChanged<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.subscription.signal.remove_waiter(self.waiter);
        }
    }
}

impl Drop for JobInner {
    fn drop(&mut self) {
        self.signal.close();
    }
}

pub fn export_output_path(source: &Path, output_directory: &Path) -> Result<PathBuf, String> {
    let source_name = match source
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
    {
        Some(name) => name,
        None => "replay",
    };
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| {
            format!("System clock is unavailable: {error}. Set the clock, then try again.")
        })?
        .as_nanos();
    let file_name = format!("{source_name}-native-export-{timestamp}");
    Ok(output_directory.join(file_name))
}

pub fn cli_arguments(
    kind: NativeEventJobKind,
    source: &Path,
    destination: Option<&Path>,
    viewer_app: Option<&Path>,
) -> Result<Vec<OsString>, String> {
    let subcommand = match kind {
        NativeEventJobKind::AnalyzeRerun { .. } | NativeEventJobKind::InspectInterval { .. } => {
            "view"
        }
        NativeEventJobKind::ExportArrays => "export",
    };
    let mut arguments = vec![subcommand.into(), source.as_os_str().to_owned()];
    match kind {
        NativeEventJobKind::AnalyzeRerun { start_us, roi }
        | NativeEventJobKind::InspectInterval { start_us, roi, .. } => {
            if destination.is_some() {
                return Err("Live Rerun analysis does not write an output file.".into());
            }
            let viewer = viewer_app
                .ok_or_else(|| "The packaged Rerun viewer path is unavailable.".to_string())?;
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
                .ok_or_else(|| "Native event export requires an output directory.".to_string())?;
            arguments.push("--output".into());
            arguments.push(destination.as_os_str().to_owned());
        }
    }
    Ok(arguments)
}

fn run_job(
    inner: Arc<JobInner>,
    id: JobDescriptor,
    executable: PathBuf,
    kind: NativeEventJobKind,
    source: PathBuf,
    destination: Option<PathBuf>,
    cancellation: Arc<lifecycle::Cancellation>,
) {
    if cancellation.requested() {
        finish_job(&inner, id, |_| NativeEventJobStatus::Cancelled {
            message: "Cancelled before the event job started.".into(),
        });
        return;
    }
    let arguments = match cli_arguments(
        kind,
        &source,
        destination.as_deref(),
        inner.rerun_application.as_deref(),
    ) {
        Ok(arguments) => arguments,
        Err(error) => {
            finish_job(&inner, id, |_| NativeEventJobStatus::Failed {
                message: error,
            });
            return;
        }
    };
    let mut command = Command::new(&executable);
    command
        .args(arguments)
        .env("PROPHESEE_EVENTS_PROGRESS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            finish_job(&inner, id, |_| NativeEventJobStatus::Failed {
                message: format!(
                    "Could not launch the event tool {} for {} on primary MCAP {}: {error}. The source MCAP was not changed. Check the application installation, then try again.",
                    executable.display(),
                    kind.label(),
                    source.display()
                ),
            });
            return;
        }
    };
    {
        let mut state = inner.lock_state();
        if state.snapshot.id == Some(id)
            && !matches!(state.snapshot.status, NativeEventJobStatus::CancelRequested)
        {
            state.snapshot.status = NativeEventJobStatus::Running {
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
    }
    inner.signal.notify();
    let completion = lifecycle::run(child, &cancellation, inner.timeouts, |stream, line| {
        accept_output_line(stream, line, &inner, id);
    });
    let completion = match completion {
        Ok(completion) => completion,
        Err(error) => {
            finish_lifecycle_failure(&inner, id, format!("Event job failed: {error}"));
            return;
        }
    };
    finish_job(&inner, id, |snapshot| {
        if cancellation.requested() {
            NativeEventJobStatus::Cancelled {
                message: if kind.opens_viewer() {
                    "Cancelled; the event job stopped and closed its output streams. If Rerun already opened, it stays open and independent.".into()
                } else {
                    "Cancelled; the event job stopped and closed its output streams. Any completed event export remains at its destination.".into()
                },
            }
        } else {
            let lifecycle::Completion {
                status,
                stdout_result,
                stderr_result,
            } = completion;
            if status.success() && stdout_result.is_ok() && stderr_result.is_ok() {
                completed_status(kind, &source, snapshot, inner.rerun_application.as_deref())
            } else {
                NativeEventJobStatus::Failed {
                    message: failure_message(
                        status,
                        kind,
                        &source,
                        &snapshot.diagnostics,
                        stdout_result,
                        stderr_result,
                    ),
                }
            }
        }
    });
}

fn completed_status(
    kind: NativeEventJobKind,
    source: &Path,
    snapshot: &NativeEventJobSnapshot,
    viewer_application: Option<&Path>,
) -> NativeEventJobStatus {
    if kind.opens_viewer() {
        return match snapshot.viewer_endpoint.as_deref() {
            Some(endpoint) => NativeEventJobStatus::Completed {
                summary: format!(
                    "Rerun opened {} and reported playback control at {endpoint}. Choose Link Playback to follow Capture.",
                    source.display()
                ),
            },
            None => NativeEventJobStatus::Failed {
                message: missing_endpoint_message(source, viewer_application),
            },
        };
    }
    let summary = match snapshot
        .diagnostics
        .lines()
        .rev()
        .find(|line| line.starts_with("Export complete:"))
        .map(str::to_owned)
        .or_else(|| (!snapshot.diagnostics.is_empty()).then(|| snapshot.diagnostics.clone()))
    {
        Some(summary) => summary,
        None => format!("{} completed.", kind.label()),
    };
    NativeEventJobStatus::Completed { summary }
}

fn missing_endpoint_message(source: &Path, viewer_application: Option<&Path>) -> String {
    let viewer = viewer_application.map_or_else(
        || "Reinstall Prophesee Capture to restore its packaged Rerun viewer and matching event tool, then try again.".to_owned(),
        |application| {
            format!(
                "Reinstall Prophesee Capture to restore {} and its matching event tool, then try again.",
                application.display()
            )
        },
    );
    format!(
        "Rerun did not report a playback endpoint for {}, so Capture cannot confirm that the source opened. {viewer}",
        source.display()
    )
}

fn accept_output_line(
    stream: lifecycle::OutputStream,
    line: lifecycle::OutputLine,
    inner: &JobInner,
    id: JobDescriptor,
) {
    if line.truncated {
        update_snapshot(inner, id, |snapshot| {
            snapshot.diagnostics = append_bounded(
                &snapshot.diagnostics,
                &format!("[truncated event tool output line] {}", line.text),
            );
        });
    } else {
        match stream {
            lifecycle::OutputStream::Stdout => accept_stdout_line(&line.text, inner, id),
            lifecycle::OutputStream::Stderr => accept_stderr_line(&line.text, inner, id),
        }
    }
}

fn accept_stdout_line(line: &str, inner: &JobInner, id: JobDescriptor) {
    let line = line.trim_end();
    if let Some(port) = line
        .strip_prefix(child_progress::SOURCE_VIEWER_PREFIX)
        .and_then(|value| match value.parse::<u16>() {
            Ok(port) => Some(port),
            Err(error) => {
                eprintln!("ignored an invalid Rerun playback endpoint port {value}: {error}");
                None
            }
        })
        .filter(|port| *port != 0)
    {
        update_snapshot(inner, id, |snapshot| {
            if matches!(snapshot.status, NativeEventJobStatus::CancelRequested) {
                snapshot.diagnostics = append_bounded(
                    &snapshot.diagnostics,
                    &format!(
                        "Rerun reported playback control on port {port} after cancellation; playback linking stays disabled."
                    ),
                );
            } else if snapshot.viewer_endpoint.is_none() {
                let endpoint = format!("http://127.0.0.1:{port}");
                snapshot.diagnostics = append_bounded(
                    &snapshot.diagnostics,
                    &format!(
                        "Rerun reported the original source loaded and playback control at {endpoint}."
                    ),
                );
                snapshot.viewer_endpoint = Some(endpoint);
            } else {
                snapshot.diagnostics = append_bounded(
                    &snapshot.diagnostics,
                    &format!(
                        "Ignored a second Rerun playback endpoint on port {port}; the first reported endpoint is kept."
                    ),
                );
            }
        });
    } else if let Some((stage, percent)) = parse_live_status(line) {
        update_snapshot(inner, id, |snapshot| {
            snapshot.diagnostics = append_bounded(&snapshot.diagnostics, line);
            if !matches!(snapshot.status, NativeEventJobStatus::CancelRequested) {
                snapshot.status = NativeEventJobStatus::Running {
                    stage,
                    percent,
                    completed_bytes: 0,
                    total_bytes: 0,
                };
            }
        });
    } else {
        update_snapshot(inner, id, |snapshot| {
            snapshot.diagnostics = append_bounded(&snapshot.diagnostics, line);
        });
    }
}

fn parse_live_status(line: &str) -> Option<(NativeEventJobStage, Option<u8>)> {
    if let Some(port) = line.strip_prefix(child_progress::VIEWER_READY_PREFIX) {
        let port = match port.parse::<u16>() {
            Ok(port) => port,
            Err(error) => {
                eprintln!("ignored an invalid Rerun viewer ready port {port}: {error}");
                return None;
            }
        };
        if port == 0 {
            return None;
        }
        return Some((NativeEventJobStage::ViewerReady { port }, Some(0)));
    }
    if line == child_progress::LIVE_DATA_LINE {
        return Some((NativeEventJobStage::LiveData, Some(20)));
    }
    None
}

fn accept_stderr_line(line: &str, inner: &JobInner, id: JobDescriptor) {
    let line = line.trim_end();
    if let Some((stage, completed_bytes, total_bytes)) = parse_progress(line) {
        update_snapshot(inner, id, |snapshot| {
            if !matches!(snapshot.status, NativeEventJobStatus::CancelRequested) {
                snapshot.status = NativeEventJobStatus::Running {
                    percent: progress_percent(stage, completed_bytes, total_bytes),
                    stage: NativeEventJobStage::from_progress(stage),
                    completed_bytes,
                    total_bytes,
                };
            }
        });
    } else {
        update_snapshot(inner, id, |snapshot| {
            snapshot.diagnostics = append_bounded(&snapshot.diagnostics, line);
        });
    }
}

fn parse_progress(line: &str) -> Option<(ProgressStage, u64, u64)> {
    child_progress::parse_progress_line(line)
}

fn progress_percent(stage: ProgressStage, completed_bytes: u64, total_bytes: u64) -> Option<u8> {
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

fn failure_message(
    status: ExitStatus,
    kind: NativeEventJobKind,
    source: &Path,
    diagnostics: &str,
    stdout_result: Result<(), String>,
    stderr_result: Result<(), String>,
) -> String {
    let mut details = Vec::new();
    if let Some(code) = status.code() {
        details.push(format!("exit code {code}"));
    } else {
        details.push("terminated without an exit code".into());
    }
    if let Err(error) = stdout_result {
        details.push(error);
    }
    if let Err(error) = stderr_result {
        details.push(error);
    }
    let diagnostic_text = diagnostics.trim();
    if let Some(cause) = diagnostic_text
        .lines()
        .rev()
        .find(|line| line.starts_with("prophesee-events:"))
    {
        details.push(crate::session_diagnostics::bounded_text(cause, 512));
        let context = diagnostic_text
            .lines()
            .filter(|line| !line.is_empty() && *line != cause)
            .collect::<Vec<_>>();
        if !context.is_empty() {
            details.push(format!(
                "Event tool details: {}",
                crate::session_diagnostics::bounded_text(&context.join(" · "), 1024)
            ));
        }
    } else if !diagnostic_text.is_empty() {
        details.push(format!(
            "Event tool details: {}",
            crate::session_diagnostics::bounded_text(diagnostic_text, 1024)
        ));
    }
    format!(
        "{} failed for primary MCAP {}: {}. The source MCAP was not changed. Fix the cause, then try again.",
        kind.label(),
        source.display(),
        details.join(" · ")
    )
}

fn append_bounded(existing: &str, addition: &str) -> String {
    let mut combined =
        String::with_capacity(MAX_DIAGNOSTIC_BYTES.min(existing.len() + addition.len() + 1));
    combined.push_str(existing);
    if !combined.is_empty() {
        combined.push('\n');
    }
    combined.push_str(&crate::session_diagnostics::plain_diagnostic_text(addition));
    if combined.len() > MAX_DIAGNOSTIC_BYTES {
        let start = combined.len() - MAX_DIAGNOSTIC_BYTES;
        let start = combined
            .char_indices()
            .find(|(index, _)| *index >= start)
            .map_or(combined.len(), |(index, _)| index);
        combined.drain(..start);
    }
    combined
}

fn update_snapshot(
    inner: &JobInner,
    id: JobDescriptor,
    update: impl FnOnce(&mut NativeEventJobSnapshot),
) {
    let mut state = inner.lock_state();
    if state.snapshot.id != Some(id) {
        return;
    }
    update(&mut state.snapshot);
    drop(state);
    inner.signal.notify();
}

fn finish_job(
    inner: &JobInner,
    id: JobDescriptor,
    status: impl FnOnce(&NativeEventJobSnapshot) -> NativeEventJobStatus,
) {
    let mut state = inner.lock_state();
    if state.snapshot.id != Some(id) {
        return;
    }
    state.snapshot.status = status(&state.snapshot);
    state.cancellation = None;
    drop(state);
    inner.signal.notify();
}

fn finish_lifecycle_failure(inner: &JobInner, id: JobDescriptor, message: String) {
    finish_job(inner, id, |_| NativeEventJobStatus::Failed { message });
}

fn fail_panicked_job(inner: &JobInner, id: JobDescriptor) {
    let mut state = inner.lock_state();
    if state.snapshot.id != Some(id) || !state.snapshot.status.is_active() {
        return;
    }
    state.snapshot.status = NativeEventJobStatus::Failed {
        message: "Native event job thread panicked before reporting a terminal result.".into(),
    };
    state.cancellation = None;
    drop(state);
    inner.signal.notify();
}

#[cfg(test)]
mod lifecycle_tests;

#[cfg(test)]
mod tests {
    use super::{
        JobDescriptor, NativeEventJobKind, NativeEventJobManager, NativeEventJobSnapshot,
        NativeEventJobStage, NativeEventJobStatus, accept_stderr_line, accept_stdout_line,
        cli_arguments, export_output_path, fail_panicked_job, finish_lifecycle_failure, lifecycle,
        parse_live_status, progress_percent,
    };
    use crate::backend_paths;
    use native_recording::NativeRecorder;
    use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger};
    use prophesee_events::child_progress::ProgressStage;
    use std::{
        ffi::OsString,
        future::Future,
        path::{Path, PathBuf},
        pin::Pin,
        sync::Arc,
        task::{Context as TaskContext, Poll, Wake, Waker},
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    struct ScratchDirectory(PathBuf);

    impl ScratchDirectory {
        fn new() -> Self {
            let root = std::env::var_os("TMPDIR")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock")
                .as_nanos();
            let path = root.join(format!(
                "prophesee-native-job-{}-{unique}",
                std::process::id()
            ));
            std::fs::create_dir(&path).expect("create job test directory");
            Self(path)
        }
    }

    impl Drop for ScratchDirectory {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("could not remove native event job test directory: {error}");
            }
        }
    }

    fn fake_viewer_application(root: &Path) -> PathBuf {
        let application = root.join("Rerun.app");
        let executable = application.join("Contents/MacOS/Rerun");
        std::fs::create_dir_all(executable.parent().expect("viewer executable parent"))
            .expect("create fake viewer bundle");
        crate::install_test_child(&executable);
        application
    }

    struct CurrentThreadWaker(thread::Thread);

    impl Wake for CurrentThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }

    fn wait_for_terminal(
        manager: &NativeEventJobManager,
        mut subscription: super::NativeEventJobSubscription,
    ) -> super::NativeEventJobSnapshot {
        let current = thread::current();
        let waker = Waker::from(Arc::new(CurrentThreadWaker(current)));
        let mut context = TaskContext::from_waker(&waker);
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            let mut changed = Box::pin(subscription.changed());
            let changed = loop {
                match Pin::as_mut(&mut changed).poll(&mut context) {
                    Poll::Ready(changed) => break changed,
                    Poll::Pending => {
                        let now = Instant::now();
                        assert!(
                            now < deadline,
                            "native event job did not reach a terminal state"
                        );
                        thread::park_timeout(deadline - now);
                    }
                }
            };
            assert!(changed, "native event job signal closed before completion");
            let snapshot = manager.snapshot();
            if !snapshot.status.is_active() {
                return snapshot;
            }
        }
    }

    #[test]
    fn native_cli_arguments_preserve_source_and_destination_as_single_paths() {
        let source = Path::new("/tmp/Replay with spaces/µ-fixture.mcap");
        let output = Path::new("/tmp/Export folder/analysis file.rrd");
        let viewer = Path::new("/Applications/Rerun with spaces.app");
        assert_eq!(
            cli_arguments(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                source,
                None,
                Some(viewer),
            )
            .expect("live viewer CLI arguments"),
            [
                "view",
                source.to_str().expect("native event job test operation"),
                "--viewer-app",
                viewer.to_str().expect("native event job test operation")
            ]
            .map(OsString::from)
        );
        assert_eq!(
            cli_arguments(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 1_234_567,
                    roi: None,
                },
                source,
                None,
                Some(viewer),
            )
            .expect("cursor-positioned viewer CLI arguments"),
            [
                "view",
                source.to_str().expect("native event job test operation"),
                "--viewer-app",
                viewer.to_str().expect("native event job test operation"),
                "--start-us",
                "1234567",
            ]
            .map(OsString::from)
        );
        let roi =
            super::SpatialRoi::new(608, 328, 672, 392).expect("native event job test operation");
        assert_eq!(
            cli_arguments(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: Some(roi),
                },
                source,
                None,
                Some(viewer),
            )
            .expect("roi viewer CLI arguments"),
            [
                "view",
                source.to_str().expect("native event job test operation"),
                "--viewer-app",
                viewer.to_str().expect("native event job test operation"),
                "--roi",
                "608,328,672,392",
            ]
            .map(OsString::from)
        );
        assert_eq!(
            cli_arguments(NativeEventJobKind::ExportArrays, source, Some(output), None)
                .expect("export CLI arguments"),
            [
                "export",
                source.to_str().expect("native event job test operation"),
                "--output",
                output.to_str().expect("native event job test operation")
            ]
            .map(OsString::from)
        );
    }

    #[test]
    fn native_cli_arguments_select_an_exact_interval_on_the_original_source() {
        let source = Path::new("/tmp/Trial 01.mcap");
        let viewer = Path::new("/Applications/Rerun with spaces.app");
        let arguments = cli_arguments(
            NativeEventJobKind::InspectInterval {
                start_us: 1_500_000,
                end_us_exclusive: 2_000_000,
                roi: None,
            },
            source,
            None,
            Some(viewer),
        )
        .expect("exact interval CLI arguments");
        assert_eq!(
            arguments,
            [
                "view",
                source.to_str().expect("native event job test operation"),
                "--viewer-app",
                viewer.to_str().expect("native event job test operation"),
                "--start-us",
                "1500000",
                "--end-us",
                "2000000",
                "--stride",
                "1",
            ]
            .map(OsString::from)
        );
        let roi_arguments = cli_arguments(
            NativeEventJobKind::InspectInterval {
                start_us: 1_500_000,
                end_us_exclusive: 2_000_000,
                roi: Some(
                    super::SpatialRoi::new(600, 320, 664, 384)
                        .expect("native event job test operation"),
                ),
            },
            source,
            None,
            Some(viewer),
        )
        .expect("exact interval ROI CLI arguments");
        assert_eq!(
            roi_arguments,
            [
                "view",
                source.to_str().expect("native event job test operation"),
                "--viewer-app",
                viewer.to_str().expect("native event job test operation"),
                "--start-us",
                "1500000",
                "--end-us",
                "2000000",
                "--stride",
                "1",
                "--roi",
                "600,320,664,384",
            ]
            .map(OsString::from)
        );
        assert!(
            cli_arguments(
                NativeEventJobKind::InspectInterval {
                    start_us: 1,
                    end_us_exclusive: 2,
                    roi: None,
                },
                source,
                Some(Path::new("/tmp/derived")),
                Some(viewer),
            )
            .is_err()
        );
        assert!(
            cli_arguments(
                NativeEventJobKind::InspectInterval {
                    start_us: 1,
                    end_us_exclusive: 2,
                    roi: None,
                },
                source,
                None,
                None,
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn native_event_job_cancellation_stops_the_cli_and_keeps_the_source() {
        let scratch = ScratchDirectory::new();
        let source = scratch.0.join("source.mcap");
        std::fs::write(&source, b"immutable source fixture").expect("write source fixture");
        let original = std::fs::read(&source).expect("read source fixture");
        let cli = scratch.0.join("slow-native-event-cli");
        crate::install_test_child(&cli);

        let manager = NativeEventJobManager::default();
        let subscription = manager.subscribe();
        let id = manager
            .start(
                cli,
                NativeEventJobKind::ExportArrays,
                source.clone(),
                Some(scratch.0.join("output")),
            )
            .expect("launch slow native CLI");
        assert!(manager.cancel().expect("request cancellation"));
        let snapshot = wait_for_terminal(&manager, subscription);
        assert_eq!(snapshot.id, Some(id));
        assert!(
            matches!(snapshot.status, NativeEventJobStatus::Cancelled { .. }),
            "{:?}",
            snapshot.status
        );
        assert!(
            !snapshot
                .diagnostics
                .contains("Could not signal the native event CLI"),
            "{}",
            snapshot.diagnostics
        );
        assert_eq!(
            std::fs::read(&source).expect("reread source fixture"),
            original
        );
        assert!(!manager.snapshot().status.is_active());
    }

    #[test]
    fn native_diagnostic_tail_is_plain_bounded_utf8_and_keeps_the_failure() {
        let log = "\u{1b}[2mtelemetry initialized\u{1b}[0m".repeat(1_000);
        let diagnostics = super::append_bounded("", &log);
        assert!(diagnostics.len() <= super::MAX_DIAGNOSTIC_BYTES);
        assert!(!diagnostics.contains('\u{1b}'));
        assert!(!diagnostics.contains("[2m"));
        let diagnostics = super::append_bounded(
            &diagnostics,
            "\u{1b}[31mµs output failed: permission denied\u{1b}[0m",
        );
        assert!(diagnostics.len() <= super::MAX_DIAGNOSTIC_BYTES);
        assert!(diagnostics.ends_with("µs output failed: permission denied"));
        assert!(!diagnostics.contains("[31m"));
    }

    #[test]
    fn native_progress_protocol_is_bounded_to_known_stages_and_bytes() {
        assert_eq!(
            progress_percent(ProgressStage::Validate, 100, 100),
            Some(20)
        );
        assert!(parse_live_status("PCAP_EVENT_VIEWER_READY\t9876").is_some());
        assert!(parse_live_status("PCAP_EVENT_LIVE_DATA").is_some());
        assert_eq!(parse_live_status("PCAP_EVENT_VIEWER_READY\t0"), None);
    }

    #[test]
    fn progress_parser_projects_each_shared_stage_to_a_typed_job_stage() {
        let manager = NativeEventJobManager::default();
        let id = job_descriptor(6);
        seed_active_job(&manager, id, NativeEventJobStatus::Starting);
        for (line, expected_stage, expected_percent) in [
            (
                "PCAP_EVENT_PROGRESS\tvalidate\t0\t100",
                NativeEventJobStage::Validate,
                0,
            ),
            (
                "PCAP_EVENT_PROGRESS\texport\t50\t100",
                NativeEventJobStage::Export,
                56,
            ),
            (
                "PCAP_EVENT_PROGRESS\tanalyze\t50\t100",
                NativeEventJobStage::Analyze,
                56,
            ),
            (
                "PCAP_EVENT_PROGRESS\tspatial\t100\t100",
                NativeEventJobStage::Spatial,
                95,
            ),
            (
                "PCAP_EVENT_PROGRESS\tfinalize\t0\t0",
                NativeEventJobStage::Finalize,
                95,
            ),
        ] {
            accept_stderr_line(line, &manager.inner, id);
            assert!(matches!(
                manager.snapshot().status,
                NativeEventJobStatus::Running {
                    stage,
                    percent: Some(percent),
                    ..
                } if stage == expected_stage && percent == expected_percent
            ));
        }
        accept_stderr_line("PCAP_EVENT_PROGRESS\tunknown\t1\t2", &manager.inner, id);
        assert!(matches!(
            manager.snapshot().status,
            NativeEventJobStatus::Running {
                stage: NativeEventJobStage::Finalize,
                ..
            }
        ));
    }

    #[test]
    fn job_descriptors_are_nonzero_and_only_match_the_seeded_job() {
        assert_eq!(JobDescriptor::new(0), None);
        let id = job_descriptor(41);
        let manager = NativeEventJobManager::default();
        seed_active_job(&manager, id, NativeEventJobStatus::Starting);
        accept_stderr_line(
            "PCAP_EVENT_PROGRESS\tvalidate\t0\t100",
            &manager.inner,
            job_descriptor(42),
        );
        assert_eq!(manager.snapshot().status, NativeEventJobStatus::Starting);
        accept_stderr_line("PCAP_EVENT_PROGRESS\tvalidate\t0\t100", &manager.inner, id);
        assert!(matches!(
            manager.snapshot().status,
            NativeEventJobStatus::Running {
                stage: NativeEventJobStage::Validate,
                ..
            }
        ));
    }

    #[test]
    fn native_export_path_is_grouped_by_operation_without_filesystem_probes() {
        let export = export_output_path(
            Path::new("/recordings/Trial 01.mcap"),
            Path::new("/not-created-yet"),
        )
        .expect("native event export destination");
        assert_eq!(export.parent(), Some(Path::new("/not-created-yet")));
    }

    #[test]
    fn application_job_manager_reports_missing_viewer_before_live_analysis() {
        let scratch = ScratchDirectory::new();
        let source = scratch.0.join("recording.mcap");

        let mut recorder = NativeRecorder::start(
            &source,
            &NativeDeviceInfo {
                name: "Synthetic event job fixture".into(),
                serial: "native-job-test".into(),
                width: 4,
                height: 3,
            },
            None,
        )
        .expect("start production native MCAP writer");
        let base = 8_000_000_u64;
        recorder
            .submit(Arc::new(NativeBatch {
                events: vec![
                    NativeEvent {
                        t_us: base + 10,
                        x: 1,
                        y: 0,
                        on: true,
                    },
                    NativeEvent {
                        t_us: base + 20,
                        x: 2,
                        y: 1,
                        on: false,
                    },
                    NativeEvent {
                        t_us: base + 30,
                        x: 3,
                        y: 2,
                        on: true,
                    },
                ],
                triggers: vec![
                    NativeTrigger {
                        t_us: base + 15,
                        id: 1,
                        rising: true,
                    },
                    NativeTrigger {
                        t_us: base + 25,
                        id: 2,
                        rising: false,
                    },
                ],
                sensor_clock_us: base + 30,
                received_at: Instant::now(),
                health: None,
            }))
            .expect("submit production event and trigger batch");
        let receipt = recorder.finish().expect("finalize production MCAP");
        assert_eq!(receipt.events_written, 3);
        assert_eq!(receipt.triggers_written, 2);

        let manager =
            NativeEventJobManager::with_rerun_viewer(scratch.0.join("missing viewer.app"));
        let error = manager
            .start(
                backend_paths::native_events_cli(),
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                source.clone(),
                None,
            )
            .expect_err("missing packaged viewer must be refused before launch");
        assert!(
            error.contains("Rerun viewer is missing its Rerun executable"),
            "{error}"
        );
        assert!(error.contains("missing viewer.app"), "{error}");
        assert!(error.contains("Reinstall Prophesee Capture"), "{error}");
        assert_eq!(manager.snapshot().status, NativeEventJobStatus::Idle);
        assert!(source.is_file());

        let arrays_destination = scratch.0.join("events-export");
        let subscription = manager.subscribe();
        let export_id = manager
            .start(
                backend_paths::native_events_cli(),
                NativeEventJobKind::ExportArrays,
                source,
                Some(arrays_destination.clone()),
            )
            .expect("launch app-owned Rust NumPy export job");
        let export_snapshot = wait_for_terminal(&manager, subscription);
        assert_eq!(export_snapshot.id, Some(export_id));
        assert_eq!(export_snapshot.kind, Some(NativeEventJobKind::ExportArrays));
        match export_snapshot.status {
            NativeEventJobStatus::Completed { summary } => {
                assert!(summary.contains("Export complete"), "{summary}");
                assert!(summary.contains("3 events, 2 triggers"), "{summary}");
            }
            status => panic!(
                "production export job did not complete: {status:?}; {}",
                export_snapshot.diagnostics
            ),
        }
        for name in ["events.npy", "triggers.npy", "metadata.json"] {
            assert!(
                arrays_destination.join(name).is_file(),
                "missing native export {name}"
            );
        }
    }

    #[test]
    fn native_job_failure_names_primary_mcap_and_retains_cli_diagnostic() {
        let scratch = ScratchDirectory::new();
        let source = scratch.0.join("primary.mcap");
        std::fs::write(&source, b"immutable failure fixture").expect("write source fixture");
        let destination = scratch.0.join("failed-event-export");
        let cli = scratch.0.join("failing-event-cli");
        crate::install_test_child(&cli);
        let manager = NativeEventJobManager::default();
        let subscription = manager.subscribe();
        let id = manager
            .start(
                cli,
                NativeEventJobKind::ExportArrays,
                source.clone(),
                Some(destination.clone()),
            )
            .expect("launch failing event CLI fixture");
        let snapshot = wait_for_terminal(&manager, subscription);
        assert_eq!(snapshot.id, Some(id));
        assert_eq!(snapshot.kind, Some(NativeEventJobKind::ExportArrays));
        assert_eq!(snapshot.source.as_deref(), Some(source.as_path()));
        let NativeEventJobStatus::Failed { message } = snapshot.status else {
            panic!("fixture failure did not fail: {:?}", snapshot.status);
        };
        let expected_prefix = format!("Export arrays failed for primary MCAP {}", source.display());
        assert!(message.starts_with(&expected_prefix), "{message}");
        assert!(message.contains("fixture MCAP failure"), "{message}");
        assert!(
            message.contains("The source MCAP was not changed"),
            "{message}"
        );
        assert!(
            snapshot
                .diagnostics
                .contains("prophesee-events: fixture MCAP failure"),
            "{}",
            snapshot.diagnostics
        );
        assert_eq!(
            std::fs::read(&source).expect("reread source fixture"),
            b"immutable failure fixture"
        );
        assert!(!destination.exists());
    }

    #[test]
    fn native_job_preflight_names_missing_viewer_source_and_cli() {
        let scratch = ScratchDirectory::new();
        let source = scratch.0.join("source.mcap");
        std::fs::write(&source, b"immutable preflight source").expect("write source fixture");

        let manager = NativeEventJobManager::default();
        let error = manager
            .preflight(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                &source,
            )
            .expect_err("unconfigured viewer must be refused");
        assert!(
            error.contains("No packaged Rerun viewer is configured"),
            "{error}"
        );
        assert!(error.contains("Reinstall Prophesee Capture"), "{error}");

        let incomplete = scratch.0.join("incomplete.app");
        std::fs::create_dir(&incomplete).expect("create incomplete viewer bundle");
        let manager = NativeEventJobManager::with_rerun_viewer(incomplete);
        let error = manager
            .preflight(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                &source,
            )
            .expect_err("viewer without its executable must be refused");
        assert!(error.contains("missing its Rerun executable"), "{error}");
        assert!(error.contains("Contents/MacOS/Rerun"), "{error}");

        let manager = NativeEventJobManager::with_rerun_viewer(fake_viewer_application(&scratch.0));
        let error = manager
            .preflight(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                &scratch.0.join("missing.mcap"),
            )
            .expect_err("missing source must be refused");
        assert!(error.contains("replay MCAP is missing at"), "{error}");
        assert!(error.contains("Reselect the recording"), "{error}");

        let error = manager
            .preflight(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                Path::new(""),
            )
            .expect_err("empty source must be refused");
        assert!(error.contains("Select a recorded MCAP"), "{error}");

        let empty = scratch.0.join("empty.mcap");
        std::fs::write(&empty, b"").expect("write empty source fixture");
        let error = manager
            .preflight(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                &empty,
            )
            .expect_err("empty source must be refused");
        assert!(error.contains("replay MCAP is empty"), "{error}");
        assert!(error.contains("source file was not changed"), "{error}");

        let directory = scratch.0.join("directory.mcap");
        std::fs::create_dir(&directory).expect("create directory source fixture");
        let error = manager
            .preflight(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                &directory,
            )
            .expect_err("directory source must be refused");
        assert!(error.contains("not an MCAP file"), "{error}");

        let missing_cli = scratch.0.join("missing-event-cli");
        let error = manager
            .start(
                missing_cli,
                NativeEventJobKind::ExportArrays,
                source.clone(),
                Some(scratch.0.join("export")),
            )
            .expect_err("missing event CLI must be refused");
        assert!(error.contains("event tool is missing"), "{error}");
        assert!(error.contains("Reinstall Prophesee Capture"), "{error}");
        assert_eq!(
            std::fs::read(&source).expect("reread preflight source"),
            b"immutable preflight source"
        );
    }

    #[test]
    fn native_job_refuses_another_start_while_a_job_is_active() {
        let manager = NativeEventJobManager::default();
        seed_active_job(
            &manager,
            job_descriptor(21),
            NativeEventJobStatus::Running {
                stage: NativeEventJobStage::ExportStarting,
                percent: Some(0),
                completed_bytes: 0,
                total_bytes: 0,
            },
        );
        let error = manager
            .preflight(
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                Path::new("/missing/source.mcap"),
            )
            .expect_err("an active job must be reported before source validation");
        assert!(error.contains("Export arrays is still running"), "{error}");
        assert!(
            error.contains("Cancel it or wait for it to finish"),
            "{error}"
        );
        assert!(error.contains("Open in Rerun"), "{error}");
        let snapshot = manager.snapshot();
        assert_eq!(
            snapshot.id,
            Some(JobDescriptor::new(21).expect("native event job test operation"))
        );
        assert!(snapshot.status.is_active());
        assert_eq!(
            manager
                .start(
                    PathBuf::from("/missing/event-cli"),
                    NativeEventJobKind::AnalyzeRerun {
                        start_us: 0,
                        roi: None
                    },
                    PathBuf::from("/missing/source.mcap"),
                    Some(PathBuf::from("/missing/export")),
                )
                .expect_err("an active job must refuse a second start"),
            error
        );
        assert_eq!(
            manager.snapshot().id,
            Some(JobDescriptor::new(21).expect("native event job test operation"))
        );
    }

    #[test]
    fn viewer_job_without_a_reported_endpoint_fails_instead_of_claiming_success() {
        let scratch = ScratchDirectory::new();
        let source = scratch.0.join("source.mcap");
        std::fs::write(&source, b"immutable viewer source").expect("write source fixture");
        let cli = scratch.0.join("silent-event-cli");
        crate::install_test_child(&cli);
        let manager = NativeEventJobManager::with_rerun_viewer(fake_viewer_application(&scratch.0));
        let subscription = manager.subscribe();
        let id = manager
            .start(
                cli,
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                source.clone(),
                None,
            )
            .expect("start viewer fixture");
        let snapshot = wait_for_terminal(&manager, subscription);
        assert_eq!(snapshot.id, Some(id));
        assert_eq!(snapshot.viewer_endpoint, None);
        match snapshot.status {
            NativeEventJobStatus::Failed { message } => {
                assert!(
                    message.contains("did not report a playback endpoint"),
                    "{message}"
                );
                assert!(
                    message.contains("Capture cannot confirm that the source opened"),
                    "{message}"
                );
                assert!(message.contains("Reinstall Prophesee Capture"), "{message}");
            }
            status => panic!("missing endpoint was treated as success: {status:?}"),
        }
        assert_eq!(
            std::fs::read(&source).expect("reread viewer source"),
            b"immutable viewer source"
        );
    }

    #[test]
    fn viewer_job_publishes_only_the_first_endpoint_rerun_reported() {
        let scratch = ScratchDirectory::new();
        let source = scratch.0.join("source.mcap");
        std::fs::write(&source, b"immutable endpoint source").expect("write source fixture");
        let cli = scratch.0.join("reporting-event-cli");
        crate::install_test_child(&cli);
        let manager = NativeEventJobManager::with_rerun_viewer(fake_viewer_application(&scratch.0));
        let subscription = manager.subscribe();
        let id = manager
            .start(
                cli,
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                source.clone(),
                None,
            )
            .expect("start endpoint fixture");
        let snapshot = wait_for_terminal(&manager, subscription);
        assert_eq!(snapshot.id, Some(id));
        assert_eq!(
            snapshot.viewer_endpoint.as_deref(),
            Some("http://127.0.0.1:4321")
        );
        match snapshot.status {
            NativeEventJobStatus::Completed { summary } => {
                assert!(summary.contains("http://127.0.0.1:4321"), "{summary}");
                assert!(summary.contains("Choose Link Playback"), "{summary}");
            }
            status => panic!("reported endpoint did not complete: {status:?}"),
        }
        assert!(
            snapshot
                .diagnostics
                .contains("Ignored a second Rerun playback endpoint"),
            "{}",
            snapshot.diagnostics
        );
        assert_eq!(
            std::fs::read(&source).expect("reread endpoint source"),
            b"immutable endpoint source"
        );
    }

    #[test]
    fn early_viewer_exit_names_the_cli_cause_and_keeps_the_source() {
        let scratch = ScratchDirectory::new();
        let source = scratch.0.join("source.mcap");
        std::fs::write(&source, b"immutable early exit source").expect("write source fixture");
        let cli = scratch.0.join("early-exit-event-cli");
        crate::install_test_child(&cli);
        let manager = NativeEventJobManager::with_rerun_viewer(fake_viewer_application(&scratch.0));
        let subscription = manager.subscribe();
        let id = manager
            .start(
                cli,
                NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                source.clone(),
                None,
            )
            .expect("start early exit fixture");
        let snapshot = wait_for_terminal(&manager, subscription);
        assert_eq!(snapshot.id, Some(id));
        let NativeEventJobStatus::Failed { message } = snapshot.status else {
            panic!("early viewer exit did not fail: {:?}", snapshot.status);
        };
        assert!(
            message.starts_with(&format!(
                "Open in Rerun failed for primary MCAP {}",
                source.display()
            )),
            "{message}"
        );
        assert!(
            message.contains("Rerun exited before opening the original source"),
            "{message}"
        );
        assert!(
            message.contains("The source MCAP was not changed"),
            "{message}"
        );
        assert!(
            message.contains("Fix the cause, then try again"),
            "{message}"
        );
        assert_eq!(
            std::fs::read(&source).expect("reread early exit source"),
            b"immutable early exit source"
        );
    }

    #[test]
    fn a_viewer_ready_port_alone_does_not_publish_a_playback_endpoint() {
        let manager = NativeEventJobManager::default();
        seed_active_job(&manager, job_descriptor(1), NativeEventJobStatus::Starting);
        accept_stdout_line(
            "PCAP_EVENT_VIEWER_READY\t9876",
            &manager.inner,
            job_descriptor(1),
        );
        let snapshot = manager.snapshot();
        assert_eq!(snapshot.viewer_endpoint, None);
        assert!(matches!(
            snapshot.status,
            NativeEventJobStatus::Running {
                percent: Some(0),
                ..
            }
        ));
    }

    #[test]
    fn a_late_viewer_endpoint_after_cancellation_is_not_published() {
        let manager = NativeEventJobManager::default();
        seed_active_job(
            &manager,
            job_descriptor(31),
            NativeEventJobStatus::CancelRequested,
        );
        accept_stdout_line(
            "PCAP_EVENT_SOURCE_VIEWER\t4321",
            &manager.inner,
            job_descriptor(31),
        );
        let snapshot = manager.snapshot();
        assert_eq!(snapshot.viewer_endpoint, None);
        assert!(
            snapshot
                .diagnostics
                .contains("playback linking stays disabled"),
            "{}",
            snapshot.diagnostics
        );
    }

    fn job_descriptor(value: u64) -> JobDescriptor {
        JobDescriptor::new(value).expect("test job descriptor")
    }

    fn seed_active_job(
        manager: &NativeEventJobManager,
        id: JobDescriptor,
        status: NativeEventJobStatus,
    ) {
        let mut state = manager
            .inner
            .state
            .lock()
            .expect("native event job test operation");
        state.snapshot = NativeEventJobSnapshot {
            id: Some(id),
            kind: Some(NativeEventJobKind::ExportArrays),
            source: Some(PathBuf::from("/tmp/source.mcap")),
            destination: Some(PathBuf::from("/tmp/output")),
            status,
            diagnostics: String::new(),
            viewer_endpoint: None,
        };
        state.cancellation = Some(Arc::new(
            lifecycle::Cancellation::new().expect("test cancellation queue"),
        ));
    }

    #[test]
    fn lifecycle_failure_is_terminal_failed_instead_of_stuck_cancelling() {
        let manager = NativeEventJobManager::default();
        seed_active_job(
            &manager,
            job_descriptor(7),
            NativeEventJobStatus::Running {
                stage: NativeEventJobStage::ExportStarting,
                percent: None,
                completed_bytes: 0,
                total_bytes: 0,
            },
        );
        finish_lifecycle_failure(
            &manager.inner,
            job_descriptor(7),
            "CLI reaping is unconfirmed".into(),
        );
        let snapshot = manager.snapshot();
        assert_eq!(
            snapshot.id,
            Some(JobDescriptor::new(7).expect("native event job test operation"))
        );
        assert!(matches!(
            snapshot.status,
            NativeEventJobStatus::Failed { ref message }
                if message.contains("CLI reaping is unconfirmed")
        ));
        assert!(!snapshot.status.is_active());
        assert!(
            manager
                .inner
                .state
                .lock()
                .expect("native event job test operation")
                .cancellation
                .is_none()
        );
        assert!(manager.can_start());
    }

    #[test]
    fn panicked_job_is_terminal_failed_without_overwriting_an_existing_terminal_result() {
        let manager = NativeEventJobManager::default();
        seed_active_job(&manager, job_descriptor(8), NativeEventJobStatus::Starting);
        fail_panicked_job(&manager.inner, job_descriptor(8));
        let failed = manager.snapshot();
        assert!(matches!(
            failed.status,
            NativeEventJobStatus::Failed { ref message }
                if message.contains("thread panicked")
        ));
        assert!(!failed.status.is_active());
        assert!(
            manager
                .inner
                .state
                .lock()
                .expect("native event job test operation")
                .cancellation
                .is_none()
        );

        seed_active_job(
            &manager,
            job_descriptor(9),
            NativeEventJobStatus::Completed {
                summary: "already complete".into(),
            },
        );
        fail_panicked_job(&manager.inner, job_descriptor(9));
        assert!(matches!(
            manager.snapshot().status,
            NativeEventJobStatus::Completed { .. }
        ));
    }
}
