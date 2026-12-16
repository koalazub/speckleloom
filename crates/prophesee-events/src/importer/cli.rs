use std::{
    ffi::OsString,
    fs,
    io::Read,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rerun::{RecordingStreamBuilder, log::ChunkBatcherConfig};

use crate::analysis::MAX_RRD_BYTES;
use crate::cancellation::Cancellation;
use crate::process::{OwnedChild, parent_pid};
use crate::rrd_output::RrdOutput;
use crate::viewer_control::{ViewerConnection, sensor_timeline_range, source_recording};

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
        let _ = fs::remove_file(&self.0);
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
                let _ = args.next();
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
    let endpoint = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut connection = None;
    let mut source_seen = false;
    let ready = loop {
        if let Err(error) = cancellation.check() {
            break Err(error);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                break Err(format!(
                    "Rerun exited before opening the original source: {status}"
                ));
            }
            Ok(None) => {}
            Err(error) => break Err(format!("Cannot inspect Rerun startup: {error}")),
        }
        if connection.is_none() {
            connection = ViewerConnection::connect(&endpoint).ok();
        }
        if let Some(viewer) = connection.as_mut() {
            match viewer.state() {
                Ok(state) => {
                    if let Some(recording) = source_recording(&state, &source_id) {
                        source_seen = true;
                        if !expects_timeline || sensor_timeline_range(recording).is_some() {
                            break Ok(());
                        }
                    }
                }
                Err(_) => connection = None,
            }
        }
        if Instant::now() >= deadline {
            break Err(if source_seen {
                "Rerun opened the source but did not acknowledge any sensor-time event or trigger rows within its startup deadline. The recording is not reported as loaded.".to_owned()
            } else {
                "Rerun did not acknowledge the original source within its startup deadline. No event-view or playback-link success is claimed.".to_owned()
            });
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    if let Err(error) = ready {
        child.terminate();
        return Err(error);
    }
    if let Some(mut viewer) = connection
        && let Err(error) = viewer.seek_source_start_when_ready(input, coverage.start_us)
    {
        child.terminate();
        return Err(format!(
            "Rerun opened the source but did not move to its first sensor frame: {error}. The original MCAP was not changed; reopen it in Rerun or choose the recording again."
        ));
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
