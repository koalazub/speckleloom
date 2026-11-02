use native_preview::LatestSlot;
use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeBatch, NativeEvent};
use rerun::{
    Color, Image, Points2D, Points3D, RecordingStream, RecordingStreamBuilder, Scalars, TextLog,
    blueprint::{
        Blueprint, Horizontal, Spatial2DView, Spatial3DView, Tabs, TextLogView, TimeSeriesView,
        Vertical,
    },
    log::ChunkBatcherConfig,
    sink::{FileSink, GrpcSink},
};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const TIMELINE: &str = "sensor_time_rel_us";
const MAX_POINTS_PER_POLARITY: usize = 4096;
const MAX_SENSOR_PIXELS: usize = 1_000_000;
const DISPLAY_WINDOW_US: u64 = 10_000;
const XYT_WINDOW_US: u64 = 400_000;
const RERUN_PIPELINE_BYTES: u64 = 16 * 1024 * 1024;
const FLUSH_TIMEOUT: Duration = Duration::from_secs(3);
const RRD_STOP_THRESHOLD_BYTES: u64 = 64 * 1024 * 1024;
const SESSION_STOP_THRESHOLD: Duration = Duration::from_secs(600);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
static NEXT_VIEWER_LAUNCH: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Disabled,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub generation: u64,
    pub phase: Phase,
    pub sampled_events: u64,
    pub skipped_batches: u64,
    pub queue_bytes: usize,
    pub error: Option<String>,
    pub file_path: Option<PathBuf>,
    pub file_finalized: bool,
}

type Status = Arc<(Mutex<Snapshot>, Condvar)>;

pub struct NativeRerun {
    input: Arc<LatestSlot<Arc<NativeBatch>>>,
    status: Status,
    worker: Option<JoinHandle<()>>,
}

impl NativeRerun {
    pub fn start(
        path: Option<PathBuf>,
        live: bool,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        if path.is_none() && !live {
            return Err("native Rerun session requires a viewer or RRD sink".into());
        }
        validate_geometry(width, height)?;
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let status = Arc::new((
            Mutex::new(Snapshot {
                generation,
                phase: Phase::Connecting,
                sampled_events: 0,
                skipped_batches: 0,
                queue_bytes: 0,
                error: None,
                file_path: path.clone(),
                file_finalized: false,
            }),
            Condvar::new(),
        ));
        let input = Arc::new(LatestSlot::new());
        let worker_input = input.clone();
        let worker_status = status.clone();
        let worker = thread::Builder::new()
            .name(format!("native-rerun-{generation}"))
            .spawn(move || {
                if let Err(error) = run_session(
                    worker_input.clone(),
                    worker_status.clone(),
                    path,
                    live,
                    width,
                    height,
                ) {
                    worker_input.close();
                    fail(&worker_status, error);
                }
            })
            .map_err(|error| format!("cannot start native Rerun worker: {error}"))?;
        Ok(Self {
            input,
            status,
            worker: Some(worker),
        })
    }

    pub fn submit(&self, batch: Arc<NativeBatch>) {
        if batch.events.len() > MAX_NATIVE_BATCH_EVENTS
            || batch.triggers.len() > MAX_NATIVE_BATCH_EVENTS
        {
            self.input.close();
            fail(
                &self.status,
                "Rerun batch exceeds the bounded event or trigger limit".into(),
            );
            return;
        }
        if let Ok(replaced) = self.input.publish(batch) {
            let mut snapshot = self
                .status
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            snapshot.skipped_batches = snapshot
                .skipped_batches
                .saturating_add(u64::from(replaced.is_some()));
            snapshot.queue_bytes = self.input.counters().pending_bytes;
            self.status.1.notify_all();
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = self
            .status
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        snapshot.queue_bytes = self.input.counters().pending_bytes;
        snapshot
    }

    pub fn wait_for_samples(&self, count: u64, timeout: Duration) -> bool {
        let snapshot = self
            .status
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (snapshot, _) = self
            .status
            .1
            .wait_timeout_while(snapshot, timeout, |snapshot| {
                snapshot.sampled_events < count && snapshot.phase != Phase::Failed
            })
            .unwrap_or_else(|error| error.into_inner());
        snapshot.sampled_events >= count
    }

    pub fn request_shutdown(&self) {
        self.input.close();
        let mut snapshot = self
            .status
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if snapshot.phase != Phase::Failed {
            snapshot.phase = Phase::Disabled;
        }
        self.status.1.notify_all();
    }

    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn shutdown(mut self) -> Snapshot {
        self.request_shutdown();
        if let Some(worker) = self.worker.take() {
            if worker.join().is_err() {
                fail(&self.status, "native Rerun worker panicked".into());
            }
        }
        self.snapshot()
    }
}

impl Drop for NativeRerun {
    fn drop(&mut self) {
        self.input.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn fail(status: &Status, error: String) {
    let mut snapshot = status.0.lock().unwrap_or_else(|error| error.into_inner());
    snapshot.phase = Phase::Failed;
    snapshot.error = Some(error.chars().take(512).collect());
    status.1.notify_all();
}

struct ViewerProcess {
    group: i32,
    port: u16,
    launcher: PathBuf,
    stopped: bool,
}

impl ViewerProcess {
    fn start() -> Result<Self, String> {
        let application = crate::backend_paths::rerun_app();
        let directory = application.join("Contents/MacOS");
        let executable = ["Rerun", "rerun"]
            .into_iter()
            .map(|name| directory.join(name))
            .find(|path| path.is_file())
            .ok_or_else(|| {
                format!(
                    "packaged Rerun executable is missing from {}",
                    directory.display()
                )
            })?;
        let quoted = format!("'{}'", executable.to_string_lossy().replace('\'', "'\\''"));
        let body = format!("#!/bin/sh\nexec </dev/null >/dev/null 2>&1\nexec {quoted} \"$@\"\n");
        let mut reserved = None;
        for _ in 0..32 {
            let serial = NEXT_VIEWER_LAUNCH.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("prophesee-rerun-{}-{serial}", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let initialized = file
                        .write_all(body.as_bytes())
                        .and_then(|()| file.sync_all())
                        .and_then(|()| {
                            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                        });
                    if let Err(error) = initialized {
                        let _ = fs::remove_file(&path);
                        return Err(format!("cannot initialise Rerun launcher: {error}"));
                    }
                    reserved = Some(path);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("cannot reserve Rerun launcher: {error}")),
            }
        }
        let launcher =
            reserved.ok_or_else(|| "cannot allocate a unique Rerun launcher".to_string())?;
        let result = rerun::spawn(&rerun::SpawnOptions {
            executable_path: Some(launcher.to_string_lossy().into_owned()),
            new: true,
            wait_for_bind: false,
            detach_process: false,
            hide_welcome_screen: true,
            ..Default::default()
        });
        match result {
            Ok(spawned) => match spawned.child_pid.and_then(|pid| i32::try_from(pid).ok()) {
                Some(group) => Ok(Self {
                    group,
                    port: spawned.port,
                    launcher,
                    stopped: false,
                }),
                None => {
                    let _ = fs::remove_file(&launcher);
                    Err("Rerun did not return an owned viewer process".into())
                }
            },
            Err(error) => {
                let _ = fs::remove_file(&launcher);
                Err(format!("cannot start packaged Rerun viewer: {error}"))
            }
        }
    }

    fn group_exists(&self) -> bool {
        let result = unsafe { libc::kill(-self.group, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    fn exited(&self) -> bool {
        let mut status = 0;
        unsafe {
            libc::waitpid(self.group, &mut status, libc::WNOHANG);
        }
        !self.group_exists()
    }

    fn stop(&mut self) -> Result<(), String> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        unsafe {
            libc::kill(-self.group, libc::SIGINT);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !self.exited() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }
        if self.group_exists() {
            unsafe {
                libc::kill(-self.group, libc::SIGKILL);
            }
            let deadline = Instant::now() + Duration::from_millis(500);
            while !self.exited() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(25));
            }
        }
        let exited = self.exited();
        fs::remove_file(&self.launcher)
            .map_err(|error| format!("cannot remove Rerun launcher: {error}"))?;
        if !exited {
            return Err("owned Rerun viewer did not exit within the cleanup deadline".into());
        }
        Ok(())
    }
}

impl Drop for ViewerProcess {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn run_session(
    input: Arc<LatestSlot<Arc<NativeBatch>>>,
    status: Status,
    path: Option<PathBuf>,
    live: bool,
    width: u32,
    height: u32,
) -> Result<(), String> {
    let reservation = path.as_deref().map(reserve_rrd).transpose()?;
    let file_sink = path
        .as_deref()
        .map(FileSink::new)
        .transpose()
        .map_err(|error| format!("cannot open native RRD sink: {error}"))?;
    let mut viewer = if live {
        Some(ViewerProcess::start()?)
    } else {
        None
    };
    let grpc_sink = viewer
        .as_ref()
        .map(|viewer| {
            let uri = format!("rerun+http://127.0.0.1:{}/proxy", viewer.port)
                .parse::<rerun::external::re_uri::ProxyUri>()
                .map_err(|error| format!("invalid Rerun receiver URI: {error}"))?;
            Ok::<_, String>(GrpcSink::new(uri))
        })
        .transpose()?;
    let builder = RecordingStreamBuilder::new("prophesee_capture")
        .with_blueprint(make_blueprint())
        .batcher_config(ChunkBatcherConfig {
            flush_num_bytes: 1024 * 1024,
            max_bytes_in_flight: RERUN_PIPELINE_BYTES,
            ..ChunkBatcherConfig::DEFAULT
        });
    let rec = match (file_sink, grpc_sink) {
        (Some(file), Some(grpc)) => builder.set_sinks((file, grpc)),
        (Some(file), None) => builder.set_sinks((file,)),
        (None, Some(grpc)) => builder.set_sinks((grpc,)),
        (None, None) => return Err("native Rerun has no output sink".into()),
    }
    .map_err(|error| format!("cannot create native Rerun stream: {error}"))?;
    rec.log_static("analysis/provenance", &TextLog::new("Live native camera projection. MCAP remains the full event/trigger record. Views are sampled, replace-latest batches may be skipped, and viewer acknowledgement is unavailable. Contact metadata is not inferred."))
        .map_err(|error| format!("cannot log Rerun provenance: {error}"))?;
    let mut projection = Projection::new(width, height)?;
    let started = Instant::now();
    let mut viewer_closed = false;
    loop {
        if started.elapsed() >= SESSION_STOP_THRESHOLD {
            break;
        }
        if let Some(path) = path.as_deref() {
            if fs::metadata(path)
                .map_err(|error| format!("cannot inspect native RRD: {error}"))?
                .len()
                >= RRD_STOP_THRESHOLD_BYTES
            {
                break;
            }
        }
        if viewer.as_ref().is_some_and(ViewerProcess::exited) {
            viewer_closed = true;
            break;
        }
        let Some(batch) = input.wait_take_timeout(Duration::from_millis(250)) else {
            if input.counters().closed {
                break;
            }
            continue;
        };
        let skipped = status
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .skipped_batches;
        let sampled = log_batch(&rec, &batch, &mut projection, skipped)?;
        let mut snapshot = status.0.lock().unwrap_or_else(|error| error.into_inner());
        snapshot.sampled_events = snapshot.sampled_events.saturating_add(sampled as u64);
        snapshot.queue_bytes = input.counters().pending_bytes;
        status.1.notify_all();
    }
    input.close();
    if projection.origin_us.is_none() {
        rec.log_static(
            "events/window/status",
            &TextLog::new("Empty session. No sensor timestamps or rate coverage observed."),
        )
        .map_err(|error| format!("cannot log empty Rerun session: {error}"))?;
    }
    rec.flush_with_timeout(FLUSH_TIMEOUT)
        .map_err(|error| format!("native Rerun flush failed: {error}"))?;
    drop(rec);
    if let (Some(path), Some(marker)) = (path.as_deref(), reservation.as_deref()) {
        finalize_rrd(path, marker)?;
        status
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file_finalized = true;
    }
    if let Some(viewer) = viewer.as_mut() {
        viewer.stop()?;
    }
    if viewer_closed {
        return Err(
            "Rerun viewer exited. Camera acquisition and MCAP recording remain independent.".into(),
        );
    }
    let mut snapshot = status.0.lock().unwrap_or_else(|error| error.into_inner());
    if snapshot.phase != Phase::Failed {
        snapshot.phase = Phase::Disabled;
    }
    snapshot.queue_bytes = 0;
    status.1.notify_all();
    Ok(())
}

fn validate_geometry(width: u32, height: u32) -> Result<(), String> {
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .unwrap_or(usize::MAX);
    if width == 0 || height == 0 || pixels > MAX_SENSOR_PIXELS {
        return Err(format!(
            "sensor geometry {width}x{height} exceeds bounded visualization limits"
        ));
    }
    Ok(())
}

struct Projection {
    width: usize,
    height: usize,
    display_width: usize,
    display_height: usize,
    last_on: Vec<Option<u64>>,
    last_off: Vec<Option<u64>>,
    history: VecDeque<NativeEvent>,
    origin_us: Option<u64>,
    coverage_start_us: Option<u64>,
    previous_time_us: Option<u64>,
    skipped_batches: u64,
    xy_anchor_us: Option<u64>,
}

impl Projection {
    fn new(width: u32, height: u32) -> Result<Self, String> {
        validate_geometry(width, height)?;
        let scale = (native_preview::MAX_PREVIEW_EDGE as f64 / width as f64)
            .min(native_preview::MAX_PREVIEW_EDGE as f64 / height as f64)
            .min(1.0);
        let display_width = ((width as f64 * scale) as usize).max(1);
        let display_height = ((height as f64 * scale) as usize).max(1);
        let pixels = width as usize * height as usize;
        Ok(Self {
            width: width as usize,
            height: height as usize,
            display_width,
            display_height,
            last_on: vec![None; pixels],
            last_off: vec![None; pixels],
            history: VecDeque::new(),
            origin_us: None,
            coverage_start_us: None,
            previous_time_us: None,
            skipped_batches: 0,
            xy_anchor_us: None,
        })
    }

    fn display_index(&self, x: usize, y: usize) -> usize {
        (y * self.display_height / self.height) * self.display_width
            + x * self.display_width / self.width
    }
}

fn make_blueprint() -> Blueprint {
    let overview = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("ON / OFF activity")
                .with_origin("events/activity")
                .into(),
            Spatial2DView::new("Last-event age")
                .with_origin("events/age")
                .into(),
        ])
        .into(),
        TimeSeriesView::new("Sensor-time rates; incomplete windows are unavailable")
            .with_origin("events/temporal/rates")
            .with_contents(["events/temporal/rates/**"])
            .into(),
        TimeSeriesView::new("Trigger edges")
            .with_origin("triggers/edges")
            .with_contents(["triggers/edges/**"])
            .into(),
    ])
    .with_name("Overview");
    Blueprint::new(Tabs::new([
        overview.into(),
        Horizontal::new([
            Spatial2DView::new("ON activity")
                .with_origin("events/activity_on")
                .into(),
            Spatial2DView::new("OFF activity")
                .with_origin("events/activity_off")
                .into(),
        ])
        .with_name("Polarity")
        .into(),
        Horizontal::new([
            Spatial2DView::new("ON age (ms)")
                .with_origin("events/age_on_ms")
                .into(),
            Spatial2DView::new("OFF age (ms)")
                .with_origin("events/age_off_ms")
                .into(),
        ])
        .with_name("Age")
        .into(),
        Vertical::new([
            TimeSeriesView::new("Window counts")
                .with_origin("events/window")
                .with_contents(["events/window/*_events"])
                .into(),
            TextLogView::new("Window coverage")
                .with_origin("events/window/status")
                .into(),
        ])
        .with_name("Temporal")
        .into(),
        Vertical::new([
            Spatial3DView::new("Trigger-aligned XY-time (relative ms)")
                .with_origin("events/xy_time")
                .into(),
            TextLogView::new("XY-time status")
                .with_origin("events/xy_time/status")
                .into(),
        ])
        .with_name("XY-time")
        .into(),
    ]))
    .with_auto_layout(false)
    .with_auto_views(false)
}

fn sampled_points(batch: &NativeBatch) -> (Vec<[f32; 2]>, Vec<[f32; 2]>) {
    let sample = |on: bool| {
        let count = batch.events.iter().filter(|event| event.on == on).count();
        batch
            .events
            .iter()
            .filter(|event| event.on == on)
            .step_by(count.div_ceil(MAX_POINTS_PER_POLARITY).max(1))
            .take(MAX_POINTS_PER_POLARITY)
            .map(|event| [f32::from(event.x), f32::from(event.y)])
            .collect()
    };
    (sample(true), sample(false))
}

fn log_batch(
    rec: &RecordingStream,
    batch: &NativeBatch,
    state: &mut Projection,
    skipped: u64,
) -> Result<usize, String> {
    if batch.events.len() > MAX_NATIVE_BATCH_EVENTS
        || batch.triggers.len() > MAX_NATIVE_BATCH_EVENTS
    {
        return Err("native Rerun batch exceeds the bounded event or trigger limit".into());
    }
    if batch
        .events
        .windows(2)
        .any(|pair| pair[1].t_us < pair[0].t_us)
        || batch
            .triggers
            .windows(2)
            .any(|pair| pair[1].t_us < pair[0].t_us)
    {
        return Err("native sensor timestamps are unordered".into());
    }
    let first = batch
        .events
        .first()
        .map(|event| event.t_us)
        .into_iter()
        .chain(batch.triggers.first().map(|trigger| trigger.t_us))
        .min()
        .unwrap_or(batch.sensor_clock_us);
    let origin = *state.origin_us.get_or_insert(first);
    let now = batch
        .events
        .last()
        .map(|event| event.t_us)
        .into_iter()
        .chain(batch.triggers.last().map(|trigger| trigger.t_us))
        .fold(batch.sensor_clock_us, u64::max);
    if state
        .previous_time_us
        .is_some_and(|previous| now < previous)
    {
        return Err("native sensor clock regressed during visualization".into());
    }
    state.coverage_start_us.get_or_insert(first);
    if skipped > state.skipped_batches {
        state.coverage_start_us = Some(now);
    }
    for event in &batch.events {
        let (x, y) = (usize::from(event.x), usize::from(event.y));
        if x >= state.width || y >= state.height {
            return Err("event coordinate exceeds sensor geometry".into());
        }
        let index = y * state.width + x;
        if event.on {
            state.last_on[index] = Some(event.t_us);
        } else {
            state.last_off[index] = Some(event.t_us);
        }
        state.history.push_back(*event);
        if state.history.len() > MAX_NATIVE_BATCH_EVENTS {
            if let Some(old) = state.history.pop_front() {
                if now.saturating_sub(old.t_us) < DISPLAY_WINDOW_US {
                    state.coverage_start_us = Some(now);
                }
            }
        }
    }
    while state
        .history
        .front()
        .is_some_and(|event| now.saturating_sub(event.t_us) >= XYT_WINDOW_US)
    {
        state.history.pop_front();
    }
    let relative = |time: u64| -> Result<i64, String> {
        i64::try_from(
            time.checked_sub(origin)
                .ok_or_else(|| "sensor time precedes the observed origin".to_string())?,
        )
        .map_err(|error| format!("relative sensor time exceeds Rerun range: {error}"))
    };
    for trigger in &batch.triggers {
        if trigger.rising {
            state.xy_anchor_us = Some(trigger.t_us);
        }
        rec.set_time_sequence(TIMELINE, relative(trigger.t_us)?);
        let edge = if trigger.rising { "rising" } else { "falling" };
        rec.log(format!("triggers/edges/{edge}"), &Scalars::new([1.0]))
            .map_err(|error| error.to_string())?;
        rec.log(
            "triggers/markers",
            &TextLog::new(format!(
                "sensor_time_us={} channel={} edge={edge}",
                trigger.t_us, trigger.id
            )),
        )
        .map_err(|error| error.to_string())?;
    }
    rec.set_time_sequence(TIMELINE, relative(now)?);
    let display_pixels = state.display_width * state.display_height;
    let mut counts = vec![[0_u32; 2]; display_pixels];
    let mut on_count = 0_u64;
    let mut off_count = 0_u64;
    for event in &state.history {
        if now.saturating_sub(event.t_us) < DISPLAY_WINDOW_US {
            let index = state.display_index(event.x as usize, event.y as usize);
            counts[index][usize::from(!event.on)] += 1;
            if event.on {
                on_count += 1;
            } else {
                off_count += 1;
            }
        }
    }
    let mut ages = vec![[0_f32; 2]; display_pixels];
    for (on, last) in [(true, &state.last_on), (false, &state.last_off)] {
        let seen = last
            .iter()
            .enumerate()
            .filter_map(|(index, time)| time.map(|time| (index, time)))
            .collect::<Vec<_>>();
        let stride = seen.len().div_ceil(MAX_POINTS_PER_POLARITY).max(1);
        let sampled = seen
            .iter()
            .step_by(stride)
            .take(MAX_POINTS_PER_POLARITY)
            .collect::<Vec<_>>();
        let positions = sampled
            .iter()
            .map(|(index, _)| [(*index % state.width) as f32, (*index / state.width) as f32])
            .collect::<Vec<_>>();
        let labels = sampled
            .iter()
            .map(|(_, time)| {
                format!(
                    "{} age {:.3} ms",
                    if on { "ON" } else { "OFF" },
                    now.saturating_sub(*time) as f64 / 1000.0
                )
            })
            .collect::<Vec<_>>();
        let colors = sampled
            .iter()
            .map(|(_, time)| {
                if now.saturating_sub(*time) <= DISPLAY_WINDOW_US {
                    if on {
                        Color::from_rgb(255, 165, 0)
                    } else {
                        Color::from_rgb(0, 210, 255)
                    }
                } else {
                    Color::from_rgb(105, 105, 105)
                }
            })
            .collect::<Vec<_>>();
        rec.log(
            if on {
                "events/age_on_ms"
            } else {
                "events/age_off_ms"
            },
            &Points2D::new(positions)
                .with_colors(colors)
                .with_labels(labels),
        )
        .map_err(|error| error.to_string())?;
        for (index, time) in seen {
            let pixel = state.display_index(index % state.width, index / state.width);
            let brightness =
                (1.0 - now.saturating_sub(time) as f32 / DISPLAY_WINDOW_US as f32).clamp(0.0, 1.0);
            ages[pixel][usize::from(!on)] = ages[pixel][usize::from(!on)].max(brightness);
        }
    }
    let rgb = |on: f32, off: f32| {
        [
            (on * 255.0).round() as u8,
            (on * 165.0 + off * 210.0).min(255.0).round() as u8,
            (off * 255.0).round() as u8,
        ]
    };
    let activity = counts
        .iter()
        .flat_map(|counts| {
            rgb(
                (counts[0] as f32).ln_1p() / 255.0_f32.ln_1p(),
                (counts[1] as f32).ln_1p() / 255.0_f32.ln_1p(),
            )
        })
        .collect::<Vec<_>>();
    let age = ages
        .iter()
        .flat_map(|ages| rgb(ages[0], ages[1]))
        .collect::<Vec<_>>();
    for (path, pixels) in [("events/activity", activity), ("events/age", age)] {
        rec.log(
            path,
            &Image::from_rgb24(
                pixels,
                [state.display_width as u32, state.display_height as u32],
            ),
        )
        .map_err(|error| error.to_string())?;
    }
    let (on, off) = sampled_points(batch);
    let sampled = on.len() + off.len();
    for (path, points, color) in [
        ("events/activity_on", on, Color::from_rgb(255, 165, 0)),
        ("events/activity_off", off, Color::from_rgb(0, 210, 255)),
    ] {
        let len = points.len();
        rec.log(
            path,
            &Points2D::new(points).with_colors(std::iter::repeat_n(color, len)),
        )
        .map_err(|error| error.to_string())?;
    }
    let xy = state
        .history
        .iter()
        .filter(|event| {
            state
                .xy_anchor_us
                .is_some_and(|anchor| event.t_us.abs_diff(anchor) <= XYT_WINDOW_US / 2)
        })
        .collect::<Vec<_>>();
    let xy = xy
        .iter()
        .step_by(xy.len().div_ceil(MAX_POINTS_PER_POLARITY).max(1))
        .take(MAX_POINTS_PER_POLARITY)
        .collect::<Vec<_>>();
    if let Some(anchor) = state.xy_anchor_us {
        let positions = xy
            .iter()
            .map(|event| {
                [
                    event.x as f32,
                    event.y as f32,
                    (i128::from(event.t_us) - i128::from(anchor)) as f32 / 1000.0,
                ]
            })
            .collect::<Vec<_>>();
        let colors = xy
            .iter()
            .map(|event| {
                if event.on {
                    Color::from_rgb(255, 165, 0)
                } else {
                    Color::from_rgb(0, 210, 255)
                }
            })
            .collect::<Vec<_>>();
        rec.log(
            "events/xy_time",
            &Points3D::new(positions).with_colors(colors),
        )
        .map_err(|error| error.to_string())?;
        rec.log("events/xy_time/status", &TextLog::new(format!("rising_trigger_sensor_time_us={anchor}; sampled_points={}; slab_us={XYT_WINDOW_US}; no contact label inferred", xy.len()))).map_err(|error| error.to_string())?;
    } else {
        rec.log("events/xy_time", &Points3D::clear_fields())
            .map_err(|error| error.to_string())?;
        rec.log(
            "events/xy_time/status",
            &TextLog::new("No rising trigger observed. XY-time contact alignment is unavailable."),
        )
        .map_err(|error| error.to_string())?;
    }
    let complete = state
        .coverage_start_us
        .is_some_and(|start| now.saturating_sub(start) >= DISPLAY_WINDOW_US);
    for (name, count) in [
        ("total", on_count + off_count),
        ("on", on_count),
        ("off", off_count),
    ] {
        rec.log(
            format!("events/window/{name}_events"),
            &Scalars::new([count as f64]),
        )
        .map_err(|error| error.to_string())?;
        for parent in ["signals/rates", "events/temporal/rates"] {
            let value = if complete {
                Scalars::new([count as f64 * 1_000_000.0 / DISPLAY_WINDOW_US as f64])
            } else {
                Scalars::clear_fields()
            };
            rec.log(format!("{parent}/{name}_hz"), &value)
                .map_err(|error| error.to_string())?;
        }
    }
    let balance = if complete && on_count + off_count > 0 {
        Scalars::new([(on_count as f64 - off_count as f64) / (on_count + off_count) as f64])
    } else {
        Scalars::clear_fields()
    };
    rec.log("events/temporal/polarity_balance", &balance)
        .map_err(|error| error.to_string())?;
    rec.log(
        "events/window/coverage_complete",
        &Scalars::new([if complete { 1.0 } else { 0.0 }]),
    )
    .map_err(|error| error.to_string())?;
    rec.log("events/window/status", &TextLog::new(format!("window_us={DISPLAY_WINDOW_US}; coverage={}; skipped_batches={skipped}; derived visualization, not the complete record", if complete { "complete" } else { "partial or skipped; rates unavailable" }))).map_err(|error| error.to_string())?;
    state.previous_time_us = Some(now);
    state.skipped_batches = skipped;
    Ok(sampled)
}

fn reserve_rrd(path: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create RRD directory: {error}"))?;
    }
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("cannot exclusively reserve RRD {}: {error}", path.display()))?;
    let mut marker_name = path.as_os_str().to_os_string();
    marker_name.push(".INCOMPLETE.txt");
    let marker = PathBuf::from(marker_name);
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
    {
        Ok(file) => file,
        Err(error) => {
            let _ = fs::remove_file(path);
            return Err(format!("cannot exclusively reserve RRD marker: {error}"));
        }
    };
    output
        .sync_all()
        .and_then(|()| file.write_all(b"This derived Rerun recording is not finalized.\n"))
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("cannot sync RRD reservation: {error}"))?;
    if let Some(parent) = path.parent() {
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| error.to_string())?;
    }
    Ok(marker)
}

fn finalize_rrd(path: &Path, marker: &Path) -> Result<(), String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    if file.metadata().map_err(|error| error.to_string())?.len() == 0 {
        return Err("native RRD is empty".into());
    }
    file.sync_all().map_err(|error| error.to_string())?;
    fs::remove_file(marker).map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent() {
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "native_rerun_tests.rs"]
mod tests;
