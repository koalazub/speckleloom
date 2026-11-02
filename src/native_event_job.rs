use std::{
    collections::HashMap,
    ffi::OsString,
    future::Future,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    pin::Pin,
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll, Waker},
    thread,
};

const MAX_DIAGNOSTIC_BYTES: usize = 8192;
const PROGRESS_PREFIX: &str = "PCAP_EVENT_PROGRESS";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeEventJobKind {
    AnalyzeRerun,
    InspectInterval {
        start_us: u64,
        end_us_exclusive: u128,
    },
    ExportArrays,
}

impl NativeEventJobKind {
    fn opens_viewer(self) -> bool {
        !matches!(self, Self::ExportArrays)
    }

    fn label(self) -> &'static str {
        match self {
            Self::AnalyzeRerun => "Rerun analysis",
            Self::InspectInterval { .. } => "interval inspection",
            Self::ExportArrays => "event export",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeEventJobStatus {
    Idle,
    Starting,
    Running {
        stage: String,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeEventJobSnapshot {
    pub id: u64,
    pub kind: Option<NativeEventJobKind>,
    pub source: Option<PathBuf>,
    pub destination: Option<PathBuf>,
    pub status: NativeEventJobStatus,
    pub diagnostics: String,
    pub viewer_endpoint: Option<String>,
}

impl Default for NativeEventJobSnapshot {
    fn default() -> Self {
        Self {
            id: 0,
            kind: None,
            source: None,
            destination: None,
            status: NativeEventJobStatus::Idle,
            diagnostics: String::new(),
            viewer_endpoint: None,
        }
    }
}

struct ManagerState {
    snapshot: NativeEventJobSnapshot,
    cancellation: Option<Arc<AtomicBool>>,
    process_id: Option<i32>,
}

struct JobInner {
    state: Mutex<ManagerState>,
    signal: Arc<JobSignal>,
    next_job_id: AtomicU64,
    rerun_application: Option<PathBuf>,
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
        Self {
            inner: Arc::new(JobInner {
                state: Mutex::new(ManagerState {
                    snapshot: NativeEventJobSnapshot::default(),
                    cancellation: None,
                    process_id: None,
                }),
                signal: Arc::new(JobSignal::default()),
                next_job_id: AtomicU64::new(1),
                rerun_application,
            }),
        }
    }
}

impl NativeEventJobManager {
    pub fn snapshot(&self) -> NativeEventJobSnapshot {
        self.inner
            .state
            .lock()
            .expect("native event job state poisoned")
            .snapshot
            .clone()
    }

    pub fn subscribe(&self) -> NativeEventJobSubscription {
        NativeEventJobSubscription {
            signal: Arc::clone(&self.inner.signal),
            observed: self
                .inner
                .signal
                .state
                .lock()
                .expect("native event job signal poisoned")
                .generation,
        }
    }

    pub fn start(
        &self,
        executable: PathBuf,
        kind: NativeEventJobKind,
        source: PathBuf,
        destination: Option<PathBuf>,
    ) -> Result<u64, String> {
        if kind.opens_viewer() && self.inner.rerun_application.is_none() {
            return Err("Packaged Rerun viewer is not configured for event viewing.".into());
        }
        let id = self.inner.next_job_id.fetch_add(1, Ordering::Relaxed);
        let cancellation = Arc::new(AtomicBool::new(false));
        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("native event job state poisoned");
            if state.snapshot.status.is_active() {
                return Err("A native event viewing/export job is already running.".into());
            }
            state.snapshot = NativeEventJobSnapshot {
                id,
                kind: Some(kind),
                source: Some(source.clone()),
                destination: destination.clone(),
                status: NativeEventJobStatus::Starting,
                diagnostics: String::new(),
                viewer_endpoint: None,
            };
            state.cancellation = Some(Arc::clone(&cancellation));
            state.process_id = None;
        }
        self.inner.signal.notify();
        let inner = Arc::clone(&self.inner);
        let spawn = thread::Builder::new()
            .name(format!("prophesee-event-job-{id}"))
            .spawn(move || {
                run_job(
                    inner,
                    id,
                    executable,
                    kind,
                    source,
                    destination,
                    cancellation,
                )
            });
        if let Err(error) = spawn {
            update_snapshot(&self.inner, id, |snapshot| {
                snapshot.status = NativeEventJobStatus::Failed {
                    message: format!("Could not start the native event job thread: {error}"),
                };
            });
            return Err(format!("Could not start the native event job: {error}"));
        }
        Ok(id)
    }

    pub fn cancel(&self) -> Result<bool, String> {
        let (cancellation, process_id, active) = {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("native event job state poisoned");
            if !state.snapshot.status.is_active() {
                return Ok(false);
            }
            state.snapshot.status = NativeEventJobStatus::CancelRequested;
            (
                state.cancellation.clone(),
                state.process_id,
                state.snapshot.id,
            )
        };
        if let Some(cancellation) = cancellation {
            cancellation.store(true, Ordering::SeqCst);
        }
        if let Some(process_id) = process_id {
            #[cfg(unix)]
            {
                let result = unsafe { libc::kill(process_id, libc::SIGINT) };
                if result != 0 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::ESRCH) {
                        update_snapshot(&self.inner, active, |snapshot| {
                            snapshot.diagnostics = append_bounded(
                                &snapshot.diagnostics,
                                &format!("Could not signal the native event CLI: {error}"),
                            );
                        });
                        return Err(format!("Could not cancel the native event job: {error}"));
                    }
                }
            }
            #[cfg(not(unix))]
            {
                return Err(
                    "Native event job cancellation is unsupported on this platform.".into(),
                );
            }
        }
        self.inner.signal.notify();
        Ok(true)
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
            let mut state = self.state.lock().expect("native event job signal poisoned");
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
            let mut state = self.state.lock().expect("native event job signal poisoned");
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
        self.state
            .lock()
            .expect("native event job signal poisoned")
            .wakers
            .remove(&waiter);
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
        let mut state = signal
            .state
            .lock()
            .expect("native event job signal poisoned");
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
    let source_name = source
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("replay");
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| format!("System clock is unavailable: {error}"))?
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
        NativeEventJobKind::AnalyzeRerun | NativeEventJobKind::InspectInterval { .. } => "view",
        NativeEventJobKind::ExportArrays => "export",
    };
    let mut arguments = vec![subcommand.into(), source.as_os_str().to_owned()];
    match kind {
        NativeEventJobKind::AnalyzeRerun | NativeEventJobKind::InspectInterval { .. } => {
            if destination.is_some() {
                return Err("Live Rerun analysis does not write an output file.".into());
            }
            let viewer = viewer_app.ok_or_else(|| {
                "Packaged Rerun viewer path is unavailable to native event CLI.".to_string()
            })?;
            arguments.push("--viewer-app".into());
            arguments.push(viewer.as_os_str().to_owned());
            if let NativeEventJobKind::InspectInterval {
                start_us,
                end_us_exclusive,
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
    id: u64,
    executable: PathBuf,
    kind: NativeEventJobKind,
    source: PathBuf,
    destination: Option<PathBuf>,
    cancellation: Arc<AtomicBool>,
) {
    if cancellation.load(Ordering::SeqCst) {
        update_snapshot(&inner, id, |snapshot| {
            snapshot.status = NativeEventJobStatus::Cancelled {
                message: "Cancelled before the native event CLI started.".into(),
            };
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
            update_snapshot(&inner, id, |snapshot| {
                snapshot.status = NativeEventJobStatus::Failed { message: error };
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
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            update_snapshot(&inner, id, |snapshot| {
                snapshot.status = NativeEventJobStatus::Failed {
                    message: format!(
                        "Could not launch native event CLI {} for {} on primary MCAP {}: {error}",
                        executable.display(),
                        kind.label(),
                        source.display()
                    ),
                };
            });
            return;
        }
    };
    let process_id = child.id() as i32;
    {
        let mut state = inner.state.lock().expect("native event job state poisoned");
        if state.snapshot.id == id {
            state.process_id = Some(process_id);
            if !matches!(state.snapshot.status, NativeEventJobStatus::CancelRequested) {
                state.snapshot.status = NativeEventJobStatus::Running {
                    stage: if kind.opens_viewer() {
                        "Starting packaged Rerun viewer".into()
                    } else {
                        "Starting native event export".into()
                    },
                    percent: Some(0),
                    completed_bytes: 0,
                    total_bytes: 0,
                };
            }
        }
    }
    inner.signal.notify();
    if cancellation.load(Ordering::SeqCst) {
        #[cfg(unix)]
        unsafe {
            libc::kill(process_id, libc::SIGINT);
        }
    }
    let stdout = child.stdout.take().expect("captured CLI stdout");
    let stderr = child.stderr.take().expect("captured CLI stderr");
    let stdout_inner = Arc::clone(&inner);
    let stdout_reader = thread::Builder::new()
        .name(format!("prophesee-event-job-{id}-stdout"))
        .spawn(move || read_stdout(stdout, stdout_inner, id));
    let stderr_inner = Arc::clone(&inner);
    let stderr_reader = thread::Builder::new()
        .name(format!("prophesee-event-job-{id}-stderr"))
        .spawn(move || read_stderr(stderr, stderr_inner, id));
    let status = child.wait();
    let stdout_result = stdout_reader
        .map_err(|error| format!("Could not drain native event CLI stdout: {error}"))
        .and_then(|reader| {
            reader
                .join()
                .map_err(|_| "Native event CLI stdout reader panicked.".to_owned())
                .and_then(|result| result)
        });
    let stderr_result = stderr_reader
        .map_err(|error| format!("Could not drain native event CLI stderr: {error}"))
        .and_then(|reader| {
            reader
                .join()
                .map_err(|_| "Native event CLI stderr reader panicked.".to_owned())
                .and_then(|result| result)
        });
    let mut state = inner.state.lock().expect("native event job state poisoned");
    if state.snapshot.id != id {
        return;
    }
    state.process_id = None;
    let was_cancelled = cancellation.load(Ordering::SeqCst);
    state.snapshot.status = if was_cancelled {
        NativeEventJobStatus::Cancelled {
            message: "Cancelled; any completed event export remains at its destination.".into(),
        }
    } else {
        match status {
            Ok(status) if status.success() && stdout_result.is_ok() && stderr_result.is_ok() => {
                NativeEventJobStatus::Completed {
                    summary: state.snapshot.diagnostics.clone(),
                }
            }
            Ok(status) => NativeEventJobStatus::Failed {
                message: failure_message(
                    status,
                    kind,
                    &source,
                    &state.snapshot.diagnostics,
                    stdout_result,
                    stderr_result,
                ),
            },
            Err(error) => NativeEventJobStatus::Failed {
                message: format!("Could not reap native event CLI: {error}"),
            },
        }
    };
    drop(state);
    inner.signal.notify();
}

fn read_stdout<R: Read>(reader: R, inner: Arc<JobInner>, id: u64) -> Result<(), String> {
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        let count = reader
            .read_line(&mut line)
            .map_err(|error| format!("Could not read native event CLI stdout: {error}"))?;
        if count == 0 {
            return Ok(());
        }
        let line = line.trim_end();
        if let Some(port) = line
            .strip_prefix("PCAP_EVENT_SOURCE_VIEWER\t")
            .and_then(|value| value.parse::<u16>().ok())
            .filter(|port| *port != 0)
        {
            update_snapshot(&inner, id, |snapshot| {
                snapshot.viewer_endpoint = Some(format!("http://127.0.0.1:{port}"));
                snapshot.diagnostics = append_bounded(
                    &snapshot.diagnostics,
                    "Rerun opened independently on the original MCAP. Its importer owns loading. Playback is unlinked.",
                );
            });
        } else if let Some((stage, percent)) = parse_live_status(line) {
            update_snapshot(&inner, id, |snapshot| {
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
            update_snapshot(&inner, id, |snapshot| {
                snapshot.diagnostics = append_bounded(&snapshot.diagnostics, line);
            });
        }
    }
}

fn parse_live_status(line: &str) -> Option<(String, Option<u8>)> {
    if let Some(port) = line.strip_prefix("PCAP_EVENT_VIEWER_READY\t") {
        let port = port.parse::<u16>().ok()?;
        if port == 0 {
            return None;
        }
        return Some((
            format!("Packaged Rerun viewer ready on port {port}; waiting for event data"),
            Some(0),
        ));
    }
    if line == "PCAP_EVENT_LIVE_DATA" {
        return Some((
            "Rerun receiver acknowledged first native event data".into(),
            Some(20),
        ));
    }
    None
}

fn read_stderr<R: Read>(reader: R, inner: Arc<JobInner>, id: u64) -> Result<(), String> {
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        let count = reader
            .read_line(&mut line)
            .map_err(|error| format!("Could not read native event CLI stderr: {error}"))?;
        if count == 0 {
            return Ok(());
        }
        let line = line.trim_end();
        if let Some((stage, completed_bytes, total_bytes)) = parse_progress(line) {
            update_snapshot(&inner, id, |snapshot| {
                if !matches!(snapshot.status, NativeEventJobStatus::CancelRequested) {
                    snapshot.status = NativeEventJobStatus::Running {
                        percent: progress_percent(&stage, completed_bytes, total_bytes),
                        stage: match stage.as_str() {
                            "analyze" => "Streaming native analysis to Rerun".into(),
                            "spatial" => "Finalizing sampled spatial views".into(),
                            "finalize" => "Finalizing validated analysis".into(),
                            _ => stage,
                        },
                        completed_bytes,
                        total_bytes,
                    };
                }
            });
        } else {
            update_snapshot(&inner, id, |snapshot| {
                snapshot.diagnostics = append_bounded(&snapshot.diagnostics, line);
            });
        }
    }
}

fn parse_progress(line: &str) -> Option<(String, u64, u64)> {
    let mut fields = line.split('\t');
    if fields.next()? != PROGRESS_PREFIX {
        return None;
    }
    let stage = fields.next()?;
    if !matches!(
        stage,
        "validate" | "export" | "analyze" | "spatial" | "finalize"
    ) {
        return None;
    }
    let completed_bytes = fields.next()?.parse().ok()?;
    let total_bytes = fields.next()?.parse().ok()?;
    if fields.next().is_some() {
        return None;
    }
    Some((stage.to_owned(), completed_bytes, total_bytes))
}

fn progress_percent(stage: &str, completed_bytes: u64, total_bytes: u64) -> Option<u8> {
    if stage == "finalize" {
        return Some(95);
    }
    if total_bytes == 0 {
        return None;
    }
    let fraction = (completed_bytes.min(total_bytes) as f64 / total_bytes as f64).clamp(0.0, 1.0);
    let (base, span) = match stage {
        "validate" => (0.0, 20.0),
        "export" | "analyze" => (20.0, 72.0),
        "spatial" => (92.0, 3.0),
        _ => return None,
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
                "CLI details: {}",
                crate::session_diagnostics::bounded_text(&context.join(" · "), 1024)
            ));
        }
    } else if !diagnostic_text.is_empty() {
        details.push(format!(
            "CLI details: {}",
            crate::session_diagnostics::bounded_text(diagnostic_text, 1024)
        ));
    }
    format!(
        "{} failed for primary MCAP {}: {}. The source MCAP was not replaced. Review the cause before retrying.",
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

fn update_snapshot(inner: &JobInner, id: u64, update: impl FnOnce(&mut NativeEventJobSnapshot)) {
    let mut state = inner.state.lock().expect("native event job state poisoned");
    if state.snapshot.id != id {
        return;
    }
    update(&mut state.snapshot);
    drop(state);
    inner.signal.notify();
}

#[cfg(test)]
mod tests {
    use super::{
        NativeEventJobKind, NativeEventJobManager, NativeEventJobStatus, cli_arguments,
        export_output_path, parse_live_status, parse_progress, progress_percent,
    };
    use crate::backend_paths;
    use native_recording::NativeRecorder;
    use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger};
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
            let _ = std::fs::remove_dir_all(&self.0);
        }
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
        let waker = Waker::from(Arc::new(CurrentThreadWaker(current.clone())));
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
            cli_arguments(NativeEventJobKind::AnalyzeRerun, source, None, Some(viewer))
                .expect("live viewer CLI arguments"),
            [
                "view",
                source.to_str().unwrap(),
                "--viewer-app",
                viewer.to_str().unwrap()
            ]
            .map(OsString::from)
        );
        assert_eq!(
            cli_arguments(NativeEventJobKind::ExportArrays, source, Some(output), None)
                .expect("export CLI arguments"),
            [
                "export",
                source.to_str().unwrap(),
                "--output",
                output.to_str().unwrap()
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
                source.to_str().unwrap(),
                "--viewer-app",
                viewer.to_str().unwrap(),
                "--start-us",
                "1500000",
                "--end-us",
                "2000000",
                "--stride",
                "1",
            ]
            .map(OsString::from)
        );
        assert!(
            cli_arguments(
                NativeEventJobKind::InspectInterval {
                    start_us: 1,
                    end_us_exclusive: 2,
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
        use std::os::unix::fs::PermissionsExt;

        let scratch = ScratchDirectory::new();
        let source = scratch.0.join("source.mcap");
        std::fs::write(&source, b"immutable source fixture").expect("write source fixture");
        let original = std::fs::read(&source).expect("read source fixture");
        let cli = scratch.0.join("slow-native-event-cli");
        std::fs::write(
            &cli,
            b"#!/bin/sh\ntrap 'exit 130' INT\nwhile :; do sleep 0.05; done\n",
        )
        .expect("write slow CLI fixture");
        let mut permissions = std::fs::metadata(&cli)
            .expect("stat slow CLI fixture")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&cli, permissions).expect("make slow CLI executable");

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
        assert_eq!(snapshot.id, id);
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
            parse_progress("PCAP_EVENT_PROGRESS\tanalyze\t50\t100"),
            Some(("analyze".into(), 50, 100))
        );
        assert_eq!(
            parse_progress("PCAP_EVENT_PROGRESS\tspatial\t100\t100"),
            Some(("spatial".into(), 100, 100))
        );
        assert_eq!(progress_percent("validate", 100, 100), Some(20));
        assert_eq!(progress_percent("analyze", 50, 100), Some(56));
        assert_eq!(progress_percent("spatial", 100, 100), Some(95));
        assert_eq!(progress_percent("finalize", 0, 0), Some(95));
        assert_eq!(parse_progress("PCAP_EVENT_PROGRESS\tother\t1\t2"), None);
        assert_eq!(parse_progress("PCAP_EVENT_PROGRESS\tanalyze\t1"), None);
        assert!(parse_live_status("PCAP_EVENT_VIEWER_READY\t9876").is_some());
        assert!(parse_live_status("PCAP_EVENT_LIVE_DATA").is_some());
        assert_eq!(parse_live_status("PCAP_EVENT_VIEWER_READY\t0"), None);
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
        let subscription = manager.subscribe();
        let id = manager
            .start(
                backend_paths::native_events_cli(),
                NativeEventJobKind::AnalyzeRerun,
                source.clone(),
                None,
            )
            .expect("launch app-owned Rust event job");
        let snapshot = wait_for_terminal(&manager, subscription);
        assert_eq!(snapshot.id, id);
        assert_eq!(snapshot.kind, Some(NativeEventJobKind::AnalyzeRerun));
        assert_eq!(snapshot.source.as_deref(), Some(source.as_path()));
        assert_eq!(snapshot.destination, None);
        match snapshot.status {
            NativeEventJobStatus::Failed { message } => {
                assert!(
                    message.contains("Packaged Rerun viewer executable is missing"),
                    "{message}"
                );
                assert!(message.contains("missing viewer.app"), "{message}");
            }
            status => panic!(
                "missing packaged viewer did not fail visibly: {status:?}; {}",
                snapshot.diagnostics
            ),
        }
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
        assert_eq!(export_snapshot.id, export_id);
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
        let source = scratch.0.join("missing-primary.mcap");
        let destination = scratch.0.join("missing-event-export");
        let manager = NativeEventJobManager::default();
        let subscription = manager.subscribe();
        let id = manager
            .start(
                backend_paths::native_events_cli(),
                NativeEventJobKind::ExportArrays,
                source.clone(),
                Some(destination.clone()),
            )
            .expect("launch production CLI with a missing MCAP input");
        let snapshot = wait_for_terminal(&manager, subscription);
        assert_eq!(snapshot.id, id);
        assert_eq!(snapshot.kind, Some(NativeEventJobKind::ExportArrays));
        assert_eq!(snapshot.source.as_deref(), Some(source.as_path()));
        let NativeEventJobStatus::Failed { message } = snapshot.status else {
            panic!("missing primary MCAP did not fail: {:?}", snapshot.status);
        };
        let expected_prefix = format!("event export failed for primary MCAP {}", source.display());
        assert!(message.starts_with(&expected_prefix), "{message}");
        assert!(message.contains("cannot open MCAP input"), "{message}");
        assert!(
            snapshot.diagnostics.contains("cannot open MCAP input"),
            "{}",
            snapshot.diagnostics
        );
        assert!(!destination.exists());
    }
}
