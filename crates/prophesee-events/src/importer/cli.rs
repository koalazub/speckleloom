use std::{
    ffi::OsString,
    fs,
    io::{self, Read},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode, ExitStatus, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rerun::{RecordingStreamBuilder, log::ChunkBatcherConfig};

use crate::analysis::MAX_RRD_BYTES;
use crate::cancellation::Cancellation;
use crate::process::{OwnedChild, parent_pid};
use crate::retry::{RetryPolicy, RetrySchedule};
use crate::rrd_output::RrdOutput;
use crate::viewer_control::{
    ControlError, ViewerConnection, sensor_timeline_range, source_recording,
};

const VIEWER_STARTUP_RETRY: RetryPolicy = RetryPolicy::new(
    Duration::from_secs(10),
    Duration::from_millis(25),
    Duration::from_millis(100),
);

use super::PIPELINE_BYTES;
use super::coverage::{
    DisplayCoverage, SourceSummary, expects_sensor_timeline, source_application_id,
};
use super::roi::SpatialRoi;
use super::stream::stream_source_while_with_cancellation;

pub(crate) struct SourceReference(pub(crate) PathBuf);

impl SourceReference {
    pub(crate) fn new(input: &Path) -> Result<Self, String> {
        let source = input
            .canonicalize()
            .map_err(|error| format!("Cannot resolve original MCAP: {error}"))?;
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| format!("Cannot allocate a source reference: {error}"))?
            .as_nanos();
        let reference = std::env::temp_dir().join(format!(
            "prophesee-source-{}-{unique}.prophesee",
            std::process::id()
        ));
        std::os::unix::fs::symlink(source, &reference)
            .map_err(|error| format!("Cannot reference original MCAP for Rerun: {error}"))?;
        Ok(Self(reference))
    }
}

impl Drop for SourceReference {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!(
                "prophesee-events: cannot remove source reference {}: {error}",
                self.0.display()
            );
        }
    }
}

fn inherited_coverage(input: &Path) -> Result<DisplayCoverage, String> {
    if std::env::var("PROPHESEE_RERUN_SOURCE").ok().as_deref()
        != Some(source_application_id(input)?.as_str())
    {
        return Ok(DisplayCoverage::default());
    }
    let mut coverage = DisplayCoverage::default();
    for (key, value) in [
        ("PROPHESEE_RERUN_START_US", &mut coverage.start_us),
        ("PROPHESEE_RERUN_STRIDE", &mut coverage.stride),
    ] {
        if let Ok(raw) = std::env::var(key) {
            *value = raw
                .parse()
                .map_err(|error| format!("Invalid {key}: {error}"))?;
        }
    }
    if let Ok(raw) = std::env::var("PROPHESEE_RERUN_END_US") {
        coverage.end_us_exclusive = raw
            .parse()
            .map_err(|error| format!("Invalid display endpoint: {error}"))?;
    }
    if let Ok(raw) = std::env::var("PROPHESEE_RERUN_ROI")
        && !raw.is_empty()
    {
        coverage.roi = Some(SpatialRoi::parse(&raw)?);
    }
    if let Ok(raw) = std::env::var("PROPHESEE_RERUN_COMPARE_ROI")
        && !raw.is_empty()
    {
        coverage.compare_roi = Some(SpatialRoi::parse(&raw)?);
    }
    if let Ok(raw) = std::env::var("PROPHESEE_RERUN_ANCHOR_US")
        && !raw.is_empty()
    {
        coverage.anchor_us = Some(
            raw.parse()
                .map_err(|error| format!("Invalid PROPHESEE_RERUN_ANCHOR_US: {error}"))?,
        );
    }
    coverage.validate()
}

pub fn run_importer(arguments: impl IntoIterator<Item = OsString>) -> ExitCode {
    let viewer_pid = parent_pid();
    let mut args = arguments.into_iter();
    let Some(input) = args.next().map(PathBuf::from) else {
        return ExitCode::from(66);
    };
    if input
        .extension()
        .is_none_or(|extension| extension != "mcap" && extension != "prophesee")
    {
        return ExitCode::from(66);
    }
    let input = match input.canonicalize() {
        Ok(input) => input,
        Err(error) => {
            eprintln!("prophesee-importer: Cannot resolve original source: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut recording_id = None;
    while let Some(option) = args.next() {
        match option.to_str() {
            Some("--recording-id") => {
                recording_id = args.next().and_then(|value| value.into_string().ok())
            }
            Some(
                "--application-id"
                | "--opened-application-id"
                | "--opened-recording-id"
                | "--entity-path-prefix"
                | "--time_sequence"
                | "--time_duration_nanos"
                | "--time_timestamp_nanos"
                | "--sequence"
                | "--time",
            ) => {
                let _skipped_value = args.next();
            }
            Some("--static" | "--timeless") => {}
            _ => {
                eprintln!("Unsupported importer option: {}", option.to_string_lossy());
                return ExitCode::FAILURE;
            }
        }
    }
    let result = (|| {
        let mut header = [0_u8; 8];
        fs::File::open(&input)
            .and_then(|mut file| file.read_exact(&mut header))
            .map_err(|error| format!("Cannot read MCAP header: {error}"))?;
        if header != *b"\x89MCAP0\r\n" {
            return Err("Input does not have MCAP magic.".into());
        }
        let application_id = rerun::ApplicationId::try_new(source_application_id(&input)?)
            .map_err(|error| format!("Cannot identify imported recording: {error}"))?;
        let mut builder =
            RecordingStreamBuilder::new(application_id).batcher_config(ChunkBatcherConfig {
                max_bytes_in_flight: PIPELINE_BYTES,
                ..ChunkBatcherConfig::LOW_LATENCY
            });
        if let Some(recording_id) = recording_id {
            builder = builder.recording_id(recording_id);
        }
        let rec = builder
            .stdout()
            .map_err(|error| format!("Cannot open viewer-owned importer output: {error}"))?;
        stream_source_while_with_cancellation(
            &input,
            rec,
            inherited_coverage(&input)?,
            Cancellation::none(),
            || viewer_pid > 1 && parent_pid() == viewer_pid,
        )
        .map(|_| ())
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("prophesee-importer: {error}");
            ExitCode::FAILURE
        }
    }
}

enum StartupAttempt {
    Ready,
    Pending,
    SourceLoading,
    ConnectionFailed(ControlError),
    StateFailed(ControlError),
}

#[derive(Default)]
struct StartupDiagnostics {
    source_seen: bool,
    last_connection_error: Option<ControlError>,
    last_state_error: Option<ControlError>,
}

impl StartupDiagnostics {
    fn record(&mut self, attempt: StartupAttempt) -> bool {
        match attempt {
            StartupAttempt::Ready => return true,
            StartupAttempt::Pending => {}
            StartupAttempt::SourceLoading => self.source_seen = true,
            StartupAttempt::ConnectionFailed(error) => self.last_connection_error = Some(error),
            StartupAttempt::StateFailed(error) => self.last_state_error = Some(error),
        }
        false
    }

    fn timeout_message(&self) -> String {
        let message = if self.source_seen {
            "Rerun opened the source but did not acknowledge any sensor-time event or trigger rows within its startup deadline. The recording is not reported as loaded."
        } else {
            "Rerun did not acknowledge the original source within its startup deadline. No event-view or playback-link success is claimed."
        };
        let connection = self
            .last_connection_error
            .as_ref()
            .map_or_else(|| "none".to_owned(), ToString::to_string);
        let state = self
            .last_state_error
            .as_ref()
            .map_or_else(|| "none".to_owned(), ToString::to_string);
        format!("{message} Last connection error: {connection}. Last state error: {state}.")
    }
}

trait StartupRuntime {
    fn now(&self) -> Instant;
    fn poll_child_exit(&mut self) -> io::Result<Option<ExitStatus>>;
    fn wait_child_exit(&mut self, timeout: Duration) -> io::Result<Option<ExitStatus>>;
}

struct ViewerChildRuntime<'a> {
    child: &'a mut OwnedChild,
}

impl StartupRuntime for ViewerChildRuntime<'_> {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn poll_child_exit(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    fn wait_child_exit(&mut self, timeout: Duration) -> io::Result<Option<ExitStatus>> {
        self.child.wait_timeout(timeout)
    }
}

fn viewer_exited_error(status: ExitStatus) -> String {
    format!("Rerun exited before opening the original source: {status}")
}

fn await_viewer_startup(
    policy: RetryPolicy,
    cancellation: Cancellation<'_>,
    runtime: &mut impl StartupRuntime,
    mut attempt: impl FnMut() -> StartupAttempt,
) -> Result<(), String> {
    let mut schedule = RetrySchedule::new(policy, runtime.now());
    let mut diagnostics = StartupDiagnostics::default();
    loop {
        cancellation.check()?;
        if let Some(status) = runtime
            .poll_child_exit()
            .map_err(|error| format!("Cannot inspect Rerun startup: {error}"))?
        {
            return Err(viewer_exited_error(status));
        }
        if diagnostics.record(attempt()) {
            return Ok(());
        }
        cancellation.check()?;
        let Some(delay) = schedule.next_delay(runtime.now()) else {
            return Err(diagnostics.timeout_message());
        };
        if let Some(status) = runtime
            .wait_child_exit(delay)
            .map_err(|error| format!("Cannot inspect Rerun startup: {error}"))?
        {
            return Err(viewer_exited_error(status));
        }
    }
}

struct ViewerStartup {
    endpoint: String,
    source_id: String,
    expects_timeline: bool,
    connection: Option<ViewerConnection>,
}

impl ViewerStartup {
    fn attempt(&mut self) -> StartupAttempt {
        if self.connection.is_none() {
            match ViewerConnection::connect(&self.endpoint) {
                Ok(connection) => self.connection = Some(connection),
                Err(error) => return StartupAttempt::ConnectionFailed(error),
            }
        }
        let Some(viewer) = self.connection.as_mut() else {
            return StartupAttempt::StateFailed(ControlError::Source(
                "viewer connection is unavailable".to_owned(),
            ));
        };
        match viewer.state() {
            Ok(state) => {
                let Some(recording) = source_recording(&state, &self.source_id) else {
                    return StartupAttempt::Pending;
                };
                if !self.expects_timeline || sensor_timeline_range(recording).is_some() {
                    StartupAttempt::Ready
                } else {
                    StartupAttempt::SourceLoading
                }
            }
            Err(error) => {
                self.connection = None;
                StartupAttempt::StateFailed(error)
            }
        }
    }
}

pub(crate) fn open_viewer(
    input: &Path,
    application: &Path,
    importer: &Path,
    coverage: DisplayCoverage,
    headless: bool,
    cancellation: Cancellation<'_>,
) -> Result<u16, String> {
    let coverage = coverage.validate()?;
    let source_id = source_application_id(input)?;
    let expects_timeline = expects_sensor_timeline(input);
    let executable = application.join("Contents/MacOS/Rerun");
    if !executable.is_file() {
        return Err(format!(
            "Packaged Rerun viewer executable is missing at {}",
            executable.display()
        ));
    }
    if !importer.is_file() {
        return Err(format!(
            "Packaged native Rerun importer is missing at {}",
            importer.display()
        ));
    }
    let address = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .map_err(|error| format!("Cannot reserve a local playback endpoint: {error}"))?;
    let port = address
        .local_addr()
        .map_err(|error| format!("Cannot identify local playback endpoint: {error}"))?
        .port();
    drop(address);
    let parent = importer
        .parent()
        .ok_or_else(|| "Importer has no executable directory.".to_owned())?;
    let paths = std::iter::once(parent.to_path_buf()).chain(
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>()),
    );
    let path = std::env::join_paths(paths)
        .map_err(|error| format!("Cannot register the packaged importer: {error}"))?;
    let reference = SourceReference::new(input)?;
    let mut command = Command::new(executable);
    command
        .arg(&reference.0)
        .args([
            "--port",
            &port.to_string(),
            "--memory-limit",
            "512MB",
            "--hide-welcome-screen",
            "--bind",
            "127.0.0.1",
        ])
        .env("PATH", path)
        .env("PROPHESEE_RERUN_SOURCE", &source_id)
        .env("PROPHESEE_RERUN_START_US", coverage.start_us.to_string())
        .env(
            "PROPHESEE_RERUN_END_US",
            coverage.end_us_exclusive.to_string(),
        )
        .env("PROPHESEE_RERUN_STRIDE", coverage.stride.to_string())
        .env_remove("PROPHESEE_RERUN_ROI")
        .env_remove("PROPHESEE_RERUN_COMPARE_ROI")
        .env_remove("PROPHESEE_RERUN_ANCHOR_US")
        .env_remove("PROPHESEE_EVENTS_PROGRESS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(roi) = coverage.roi {
        command.env("PROPHESEE_RERUN_ROI", roi.format_compact());
    }
    if let Some(compare_roi) = coverage.compare_roi {
        command.env("PROPHESEE_RERUN_COMPARE_ROI", compare_roi.format_compact());
    }
    if let Some(anchor_us) = coverage.anchor_us {
        command.env("PROPHESEE_RERUN_ANCHOR_US", anchor_us.to_string());
    }
    if headless {
        command.arg("--headless");
    }
    let mut child = OwnedChild::spawn(&mut command)
        .map_err(|error| format!("Cannot open independent Rerun viewer: {error}"))?;
    let mut startup = ViewerStartup {
        endpoint: format!("http://127.0.0.1:{port}"),
        source_id,
        expects_timeline,
        connection: None,
    };
    let ready = {
        let mut runtime = ViewerChildRuntime { child: &mut child };
        await_viewer_startup(VIEWER_STARTUP_RETRY, cancellation, &mut runtime, || {
            startup.attempt()
        })
    };
    if let Err(error) = ready {
        return Err(match child.terminate() {
            Ok(()) => error,
            Err(cleanup) => format!("{error}; cannot stop Rerun viewer: {cleanup}"),
        });
    }
    if let Some(mut viewer) = startup.connection
        && let Err(error) = viewer.seek_source_start_when_ready(input, coverage.start_us)
    {
        let message = format!(
            "Rerun opened the source but did not move to its first sensor frame: {error}. The original MCAP was not changed; reopen it in Rerun or choose the recording again."
        );
        return Err(match child.terminate() {
            Ok(()) => message,
            Err(cleanup) => format!("{message}; cannot stop Rerun viewer: {cleanup}"),
        });
    }
    child.release();
    Ok(port)
}

#[cfg(test)]
pub(crate) fn run_to_rrd(
    input: &Path,
    output: &Path,
    coverage: DisplayCoverage,
) -> Result<SourceSummary, String> {
    run_to_rrd_with_cancellation(input, output, coverage, Cancellation::none())
}

pub(crate) fn run_to_rrd_with_cancellation(
    input: &Path,
    output: &Path,
    coverage: DisplayCoverage,
    cancellation: Cancellation<'_>,
) -> Result<SourceSummary, String> {
    let coverage = coverage.validate()?;
    let mut reservation =
        RrdOutput::create(output, MAX_RRD_BYTES).map_err(|error| error.to_string())?;
    let rec = RecordingStreamBuilder::new("prophesee_observation")
        .batcher_config(ChunkBatcherConfig {
            flush_num_bytes: 1024 * 1024,
            max_bytes_in_flight: PIPELINE_BYTES,
            ..ChunkBatcherConfig::DEFAULT
        })
        .save(reservation.path())
        .map_err(|error| format!("Cannot create observation RRD: {error}"))?;
    let summary =
        stream_source_while_with_cancellation(input, rec, coverage, cancellation, || true)?;
    reservation.commit().map_err(|error| error.to_string())?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        os::unix::process::ExitStatusExt,
        sync::atomic::{AtomicBool, Ordering},
    };

    struct FakeStartupRuntime {
        now: Instant,
        waits: Vec<Duration>,
        poll_results: VecDeque<io::Result<Option<ExitStatus>>>,
        wait_results: VecDeque<io::Result<Option<ExitStatus>>>,
    }

    impl FakeStartupRuntime {
        fn new() -> Self {
            Self {
                now: Instant::now(),
                waits: Vec::new(),
                poll_results: VecDeque::new(),
                wait_results: VecDeque::new(),
            }
        }
    }

    impl StartupRuntime for FakeStartupRuntime {
        fn now(&self) -> Instant {
            self.now
        }

        fn poll_child_exit(&mut self) -> io::Result<Option<ExitStatus>> {
            self.poll_results.pop_front().unwrap_or(Ok(None))
        }

        fn wait_child_exit(&mut self, timeout: Duration) -> io::Result<Option<ExitStatus>> {
            self.waits.push(timeout);
            let result = self.wait_results.pop_front().unwrap_or(Ok(None));
            if matches!(&result, Ok(None)) {
                self.now += timeout;
            }
            result
        }
    }

    fn startup_policy(budget_ms: u64) -> RetryPolicy {
        RetryPolicy::new(
            Duration::from_millis(budget_ms),
            Duration::from_millis(25),
            Duration::from_millis(100),
        )
    }

    fn exit_status(code: i32) -> ExitStatus {
        ExitStatus::from_raw(code << 8)
    }

    #[test]
    fn viewer_startup_timeout_records_typed_connection_and_state_errors() {
        let mut runtime = FakeStartupRuntime::new();
        let mut attempts = 0;
        let result = await_viewer_startup(
            startup_policy(120),
            Cancellation::none(),
            &mut runtime,
            || {
                attempts += 1;
                if attempts == 1 {
                    StartupAttempt::ConnectionFailed(ControlError::InvalidEndpoint)
                } else {
                    StartupAttempt::StateFailed(ControlError::Rpc(tonic::Status::unavailable(
                        "starting",
                    )))
                }
            },
        );
        let error = result.expect_err("viewer startup must time out");
        assert_eq!(attempts, 4);
        assert_eq!(
            runtime.waits,
            vec![
                Duration::from_millis(25),
                Duration::from_millis(50),
                Duration::from_millis(45),
            ]
        );
        assert!(error.contains(
            "Rerun did not acknowledge the original source within its startup deadline."
        ));
        assert!(error.contains(
            "Last connection error: Playback requires an explicit HTTP loopback endpoint and port."
        ));
        assert!(error.contains("Last state error: Rerun playback request failed:"));
        assert!(error.contains("starting"));
    }

    #[test]
    fn viewer_startup_timeout_distinguishes_loading_source_from_missing_source() {
        let mut runtime = FakeStartupRuntime::new();
        let mut attempts = 0;
        let result = await_viewer_startup(
            startup_policy(50),
            Cancellation::none(),
            &mut runtime,
            || {
                attempts += 1;
                StartupAttempt::SourceLoading
            },
        );
        let error = result.expect_err("loading source must time out");
        assert_eq!(attempts, 3);
        assert_eq!(
            runtime.waits,
            vec![Duration::from_millis(25), Duration::from_millis(25)]
        );
        assert!(error.contains(
            "Rerun opened the source but did not acknowledge any sensor-time event or trigger rows within its startup deadline."
        ));
        assert!(error.contains("Last connection error: none. Last state error: none."));
    }

    #[test]
    fn viewer_startup_waits_on_backoff_schedule_until_ready() {
        let mut runtime = FakeStartupRuntime::new();
        let mut attempts = 0;
        let result = await_viewer_startup(
            startup_policy(1_000),
            Cancellation::none(),
            &mut runtime,
            || {
                attempts += 1;
                match attempts {
                    1 => StartupAttempt::ConnectionFailed(ControlError::InvalidEndpoint),
                    2 => StartupAttempt::Pending,
                    _ => StartupAttempt::Ready,
                }
            },
        );
        result.expect("viewer startup becomes ready");
        assert_eq!(attempts, 3);
        assert_eq!(
            runtime.waits,
            vec![Duration::from_millis(25), Duration::from_millis(50)]
        );
    }

    #[test]
    fn viewer_startup_cancellation_stops_before_retry_and_wait() {
        let flag = AtomicBool::new(false);
        let mut runtime = FakeStartupRuntime::new();
        let mut attempts = 0;
        let result = await_viewer_startup(
            startup_policy(1_000),
            Cancellation::from_flag(&flag),
            &mut runtime,
            || {
                attempts += 1;
                flag.store(true, Ordering::SeqCst);
                StartupAttempt::ConnectionFailed(ControlError::InvalidEndpoint)
            },
        );
        assert_eq!(
            result.expect_err("cancellation stops startup"),
            "export cancelled by Ctrl-C; incomplete output will be removed"
        );
        assert_eq!(attempts, 1);
        assert!(runtime.waits.is_empty());

        let pre_cancelled = AtomicBool::new(true);
        let mut runtime = FakeStartupRuntime::new();
        let mut attempts = 0;
        let result = await_viewer_startup(
            startup_policy(1_000),
            Cancellation::from_flag(&pre_cancelled),
            &mut runtime,
            || {
                attempts += 1;
                StartupAttempt::Ready
            },
        );
        assert_eq!(
            result.expect_err("pre-cancelled startup returns cancellation"),
            "export cancelled by Ctrl-C; incomplete output will be removed"
        );
        assert_eq!(attempts, 0);
        assert!(runtime.waits.is_empty());
    }

    #[test]
    fn viewer_startup_reports_child_exit_before_attempt_and_during_wait() {
        let mut runtime = FakeStartupRuntime::new();
        runtime.poll_results.push_back(Ok(Some(exit_status(7))));
        let mut attempts = 0;
        let result = await_viewer_startup(
            startup_policy(1_000),
            Cancellation::none(),
            &mut runtime,
            || {
                attempts += 1;
                StartupAttempt::Ready
            },
        );
        assert_eq!(
            result.expect_err("exited child fails startup"),
            "Rerun exited before opening the original source: exit status: 7"
        );
        assert_eq!(attempts, 0);

        let mut runtime = FakeStartupRuntime::new();
        runtime.wait_results.push_back(Ok(Some(exit_status(9))));
        let mut attempts = 0;
        let result = await_viewer_startup(
            startup_policy(1_000),
            Cancellation::none(),
            &mut runtime,
            || {
                attempts += 1;
                StartupAttempt::ConnectionFailed(ControlError::InvalidEndpoint)
            },
        );
        assert_eq!(
            result.expect_err("child exit during wait fails startup"),
            "Rerun exited before opening the original source: exit status: 9"
        );
        assert_eq!(attempts, 1);
        assert_eq!(runtime.waits, vec![Duration::from_millis(25)]);
    }

    #[test]
    fn owned_child_wait_timeout_notifies_on_process_exit() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exit 7"]);
        let mut child = OwnedChild::spawn(&mut command).expect("spawn child fixture");
        let status = child
            .wait_timeout(Duration::from_secs(5))
            .expect("watch child exit")
            .expect("child exits");
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn owned_child_wait_timeout_returns_without_blocking_for_running_child() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 30"]);
        let mut child = OwnedChild::spawn(&mut command).expect("spawn child fixture");
        assert_eq!(
            child
                .wait_timeout(Duration::ZERO)
                .expect("zero-timeout poll succeeds"),
            None
        );
        child.terminate().expect("terminate owned child fixture");
    }
}
