use crate::capture_protocol::{Diagnostics, Source, UiCommand};
use crate::{CaptureWindow, app_menu};
use gpui::{Context, Window};
use std::fmt::Display;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll, Waker};

#[cfg(target_os = "macos")]
use std::fs::File;
#[cfg(target_os = "macos")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "macos")]
use std::thread::{self, JoinHandle};

#[cfg(target_os = "macos")]
use crate::unix_lifecycle::{Kqueue, event};

#[derive(Clone)]
struct EventNotifier {
    sender: SyncSender<()>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl EventNotifier {
    fn notify(&self) {
        if self.sender.try_send(()).is_ok()
            && let Some(waker) = self
                .waker
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
        {
            waker.wake();
        }
    }
}

struct EventReceiver {
    receiver: Receiver<()>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl Future for EventReceiver {
    type Output = bool;

    fn poll(self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match this.receiver.try_recv() {
            Ok(()) => return Poll::Ready(true),
            Err(TryRecvError::Disconnected) => return Poll::Ready(false),
            Err(TryRecvError::Empty) => {}
        }
        *this
            .waker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(context.waker().clone());
        match this.receiver.try_recv() {
            Ok(()) => {
                this.waker
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                Poll::Ready(true)
            }
            Err(TryRecvError::Disconnected) => Poll::Ready(false),
            Err(TryRecvError::Empty) => Poll::Pending,
        }
    }
}

impl Drop for EventReceiver {
    fn drop(&mut self) {
        let mut waker = self
            .waker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        waker.take();
    }
}

fn event_channel() -> (EventNotifier, EventReceiver) {
    let (sender, receiver) = mpsc::sync_channel(1);
    let waker = Arc::new(Mutex::new(None));
    (
        EventNotifier {
            sender,
            waker: Arc::clone(&waker),
        },
        EventReceiver { receiver, waker },
    )
}

struct ActiveNotifier {
    id: u64,
    notifier: EventNotifier,
}

static ACTIVE_NOTIFIER: Mutex<Option<ActiveNotifier>> = Mutex::new(None);
static ACTIVE_NOTIFIER_ENABLED: AtomicBool = AtomicBool::new(false);
static NEXT_NOTIFIER_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn enabled() -> bool {
    ACTIVE_NOTIFIER_ENABLED.load(Ordering::Acquire)
}

pub(crate) fn notify() {
    if !enabled() {
        return;
    }
    if let Ok(active) = ACTIVE_NOTIFIER.lock()
        && let Some(active) = active.as_ref()
    {
        active.notifier.notify();
    }
}

fn activate_notifier(notifier: EventNotifier) -> u64 {
    let id = NEXT_NOTIFIER_ID.fetch_add(1, Ordering::Relaxed);
    *ACTIVE_NOTIFIER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ActiveNotifier { id, notifier });
    ACTIVE_NOTIFIER_ENABLED.store(true, Ordering::Release);
    id
}

fn clear_notifier(id: u64) {
    let Ok(mut active) = ACTIVE_NOTIFIER.lock() else {
        return;
    };
    if active.as_ref().is_some_and(|active| active.id == id) {
        *active = None;
        ACTIVE_NOTIFIER_ENABLED.store(false, Ordering::Release);
    }
}

fn request_contents(directory: &Path) -> Option<Vec<u8>> {
    let path = directory.join("request.tsv");
    let metadata = std::fs::metadata(&path).ok()?;
    if metadata.len() > 8192 {
        return None;
    }
    let contents = std::fs::read(path).ok()?;
    (contents.len() <= 8192).then_some(contents)
}

#[derive(Debug, PartialEq, Eq)]
struct Request {
    id: u64,
    action: String,
    argument: String,
}

fn next_request(directory: &Path, last_id: u64) -> Option<Request> {
    let request = String::from_utf8(request_contents(directory)?).ok()?;
    let fields: Vec<_> = request.trim_end().splitn(3, '\t').collect();
    let id = fields
        .first()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if id <= last_id || fields.len() < 2 {
        return None;
    }
    Some(Request {
        id,
        action: fields[1].to_owned(),
        argument: fields.get(2).copied().unwrap_or("").to_owned(),
    })
}

fn write_evidence(directory: &Path, evidence: &str) -> std::io::Result<()> {
    let path = directory.join("evidence.txt");
    let temporary = directory.join("evidence.tmp");
    std::fs::write(&temporary, evidence)?;
    std::fs::rename(temporary, path)
}

const UNKNOWN_EVIDENCE_VALUE: &str = "unknown";

fn evidence_value<T: Display>(value: Option<T>) -> String {
    value.map_or_else(
        || UNKNOWN_EVIDENCE_VALUE.to_owned(),
        |value| value.to_string(),
    )
}

fn paint_evidence_value(paint_sequence: u64, value: u64) -> String {
    evidence_value((paint_sequence != 0).then_some(value))
}

fn diagnostics_evidence(diagnostics: Option<&Diagnostics>) -> String {
    match diagnostics {
        Some(diagnostics) => format!(
            "recording_phase={:?}\nrecording_finalized={}\nrecorded_events={}\nrecorded_triggers={}\npreview_fps={}\ndriver_to_worker_ms={}\n",
            diagnostics.recording.phase,
            diagnostics.recording.finalized,
            evidence_value(diagnostics.recording.events_written),
            evidence_value(diagnostics.recording.triggers_written),
            evidence_value(diagnostics.preview.fps),
            evidence_value(diagnostics.acquisition.delivery_latency_ms),
        ),
        None => format!(
            "recording_phase={}\nrecording_finalized={}\nrecorded_events={}\nrecorded_triggers={}\npreview_fps={}\ndriver_to_worker_ms={}\n",
            UNKNOWN_EVIDENCE_VALUE,
            UNKNOWN_EVIDENCE_VALUE,
            UNKNOWN_EVIDENCE_VALUE,
            UNKNOWN_EVIDENCE_VALUE,
            UNKNOWN_EVIDENCE_VALUE,
            UNKNOWN_EVIDENCE_VALUE,
        ),
    }
}

#[cfg(target_os = "macos")]
const STOP_EVENT_ID: usize = 1;

#[cfg(target_os = "macos")]
fn vnode_event(ident: usize) -> libc::kevent {
    event(
        ident,
        libc::EVFILT_VNODE,
        libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
        libc::NOTE_WRITE
            | libc::NOTE_EXTEND
            | libc::NOTE_ATTRIB
            | libc::NOTE_RENAME
            | libc::NOTE_DELETE,
    )
}

#[cfg(target_os = "macos")]
fn user_event(flags: u16, fflags: u32) -> libc::kevent {
    event(STOP_EVENT_ID, libc::EVFILT_USER, flags, fflags)
}

#[cfg(target_os = "macos")]
struct RequestWatcher {
    queue: Arc<Kqueue>,
    worker: Option<JoinHandle<()>>,
}

#[cfg(target_os = "macos")]
impl RequestWatcher {
    fn start(directory: &Path, notifier: EventNotifier) -> std::io::Result<Self> {
        let directory_file = File::open(directory)?;
        let queue = Arc::new(Kqueue::new()?);
        queue.register_changes(&[
            vnode_event(directory_file.as_raw_fd() as usize),
            user_event(libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR, 0),
        ])?;
        let worker_queue = Arc::clone(&queue);
        let directory = directory.to_path_buf();
        let worker = thread::Builder::new()
            .name("ui-test-request-events".into())
            .spawn(move || watch_directory(worker_queue, directory_file, &directory, notifier))?;
        Ok(Self {
            queue,
            worker: Some(worker),
        })
    }

    fn stop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let _ = self.queue.register_changes(&[user_event(
            libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
            libc::NOTE_TRIGGER,
        )]);
        let _ = worker.join();
    }
}

#[cfg(target_os = "macos")]
impl Drop for RequestWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "macos")]
fn watch_directory(
    queue: Arc<Kqueue>,
    _directory_file: File,
    directory: &Path,
    notifier: EventNotifier,
) {
    let mut last_request = request_contents(directory);
    if last_request.is_some() {
        notifier.notify();
    }
    loop {
        let mut events = [event(0, 0, 0, 0)];
        let count = match queue.wait(&mut events, None) {
            Ok(count) => count,
            Err(_) => break,
        };
        if count == 0 {
            continue;
        }
        let observed = events[0];
        if observed.filter == libc::EVFILT_USER
            && observed.ident == STOP_EVENT_ID as libc::uintptr_t
        {
            break;
        }
        if observed.filter == libc::EVFILT_VNODE {
            let current_request = request_contents(directory);
            if current_request != last_request {
                last_request = current_request;
                if last_request.is_some() {
                    notifier.notify();
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
struct ProbeGuard {
    notifier_id: u64,
    _watcher: RequestWatcher,
}

#[cfg(target_os = "macos")]
impl Drop for ProbeGuard {
    fn drop(&mut self) {
        clear_notifier(self.notifier_id);
    }
}

fn synthetic_release_command(source: Source, paused: bool) -> Result<UiCommand, String> {
    if source != Source::Synthetic {
        return Err("Synthetic batch release requires the synthetic source".into());
    }
    Ok(if paused {
        UiCommand::PausePreview
    } else {
        UiCommand::ResumePreview
    })
}

async fn ensure_settings_window(
    this: &gpui::WeakEntity<CaptureWindow>,
    cx: &mut gpui::AsyncWindowContext,
) -> Result<gpui::WindowHandle<crate::SettingsShell>, String> {
    let existing_or_task = this
        .update(cx, |view, cx| {
            if let Some(handle) = view.settings_handle.live_handle(cx) {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
                if enabled() {
                    notify();
                }
                return Ok(handle);
            }
            let _ = view.settings_handle.close();
            Err(view.build_settings_window_task(cx))
        })
        .map_err(|e| e.to_string())?;
    match existing_or_task {
        Ok(handle) => Ok(handle),
        Err(open_task) => {
            let handle = open_task.await.map_err(|e| e.to_string())?;
            this.update(cx, |view, cx| {
                if let Some(existing) = view.settings_handle.live_handle(cx) {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                    return existing;
                }
                if let Some(previous) = view.settings_handle.replace_open(handle) {
                    let _ = previous.update(cx, |_, window, _| window.remove_window());
                }
                view.attach_settings_observer(handle, cx);
                handle
            })
            .map_err(|e| e.to_string())
        }
    }
}

pub fn start(window: &Window, cx: &mut Context<'_, CaptureWindow>) {
    let Some(directory) = std::env::var_os("PROPHESEE_UI_TEST_DIR").map(PathBuf::from) else {
        return;
    };
    let Ok(directory) = directory.canonicalize() else {
        return;
    };
    let scratch = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .and_then(|p| p.canonicalize().ok());
    if !directory.is_dir() || !scratch.is_some_and(|p| directory.starts_with(p)) {
        return;
    }
    let (notifier, mut events) = event_channel();
    #[cfg(target_os = "macos")]
    let watcher = match RequestWatcher::start(&directory, notifier.clone()) {
        Ok(watcher) => watcher,
        Err(error) => {
            eprintln!("Could not start the software-test request watcher: {error}");
            return;
        }
    };
    let main_window = window.window_handle();
    cx.spawn_in(window, async move |this, cx| {
        let notifier_id = activate_notifier(notifier.clone());
        let _guard = ProbeGuard {
            notifier_id,
            _watcher: watcher,
        };
        let mut last_id = 0u64;
        let mut error = String::new();
        notifier.notify();
        loop {
            if !(&mut events).await {
                break;
            }
            let mut quit = false;
            if let Some(request) = next_request(&directory, last_id) {
                    last_id = request.id;
                    error.clear();
                    let action = request.action.as_str();
                    let argument = request.argument;
                    let outcome: Result<(), String> = match action {
                        "open_settings" => ensure_settings_window(&this, cx).await.map(|_| ()),
                        "settings_accumulation" | "settings_fit" | "settings_output" | "settings_window_size" => {
                            match ensure_settings_window(&this, cx).await {
                                Ok(handle) => {
                                    let applied = handle.update(cx, |settings, _, cx| {
                                        match action {
                                            "settings_accumulation" => argument.parse::<u32>().map_err(|e| e.to_string()).and_then(|v| settings.apply(Some(v), None, None, None, cx)),
                                            "settings_fit" => argument.parse::<bool>().map_err(|e| e.to_string()).and_then(|v| settings.apply(None, Some(v), None, None, cx)),
                                            "settings_window_size" => crate::settings::WindowSize::parse(&argument).ok_or_else(|| format!("Unknown window size: {argument}")).and_then(|v| settings.apply(None, None, None, Some(v), cx)),
                                            _ => settings.apply(None, None, Some(PathBuf::from(&argument)), None, cx),
                                        }
                                    }).map_err(|e| e.to_string()).and_then(|inner| inner);
                                    let _ = this.update(cx, |_, cx| cx.notify());
                                    applied
                                }
                                Err(err) => Err(err),
                            }
                        }
                        _ => this.update(cx, |view, cx| -> Result<(), String> {
                            match action {
                                "status" => {},
                                "resize_main" | "resize_settings" => {
                                    let (width, height) = argument.split_once('x').ok_or("Expected WIDTHxHEIGHT")?;
                                    let width = width.parse::<f32>().map_err(|e| e.to_string())?;
                                    let height = height.parse::<f32>().map_err(|e| e.to_string())?;
                                    let (minimum_width, minimum_height) = if action == "resize_main" { (640.0, 480.0) } else { (420.0, 400.0) };
                                    if !(width >= minimum_width && width <= 1600.0 && height >= minimum_height && height <= 1200.0) {
                                        return Err("Test resize is outside bounded window dimensions".into());
                                    }
                                    let dimensions = gpui::size(gpui::px(width), gpui::px(height));
                                    if action == "resize_main" {
                                        main_window.update(cx, |_, window, _| window.resize(dimensions)).map_err(|e| e.to_string())?;
                                    } else {
                                        view.settings_handle.live_handle(cx).ok_or("Settings is not open")?
                                            .update(cx, |_, window, _| window.resize(dimensions)).map_err(|e| e.to_string())?;
                                    }
                                },
                                "close_settings" => {
                                    if let Some(handle) = view.settings_handle.close() {
                                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                                    }
                                },

                                "start_synthetic" => view.start_demo(cx),
                                "release_synthetic" => {
                                    let command = synthetic_release_command(view.source, view.preview_is_paused())?;
                                    let accumulation_ms = view.preferences.lock()
                                        .map_err(|_| "Preferences are unavailable".to_owned())?
                                        .accumulation_ms();
                                    view.supervisor.command(command, String::new(), accumulation_ms)?;
                                },
                                "start_camera" => view.start_camera(cx),
                                "start_recording" => view.start_recording(cx).map(|_| ())?,
                                "stop_recording" => view.stop_recording(cx),
                                "stop_save" => view.stop(cx),
                                "pause_preview" if !view.preview_is_paused() => view.toggle_preview(cx),
                                "resume_preview" if view.preview_is_paused() => view.toggle_preview(cx),
                                "pause_preview" | "resume_preview" => {},
                                "replay" => view.begin(crate::capture_protocol::Source::Replay, Some(PathBuf::from(&argument)), cx),
                                "quit" => quit = true,
                                _ => return Err(format!("Unsupported software-test action: {action}")),
                            }
                            cx.notify();
                            Ok(())
                        }).map_err(|e| e.to_string()).and_then(|inner| inner),
                    };
                    error = match outcome { Ok(()) => String::new(), Err(e) => e };
            }
            let Ok((viewport, window_bounds)) = main_window.update(cx, |_, window, _| (window.viewport_size(), window.bounds())) else { break; };
            let evidence = this.update(cx, |view, cx| {
                let s = view.supervisor.snapshot();
                let prefs = view
            .preferences
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
                let (paint_sequence, positive, negative) = view.paint_evidence.get();
                let frame_sequence = evidence_value(s.frame.as_ref().map(|frame| frame.sequence));
                let paint_sequence_evidence = paint_evidence_value(paint_sequence, paint_sequence);
                let positive_evidence = paint_evidence_value(paint_sequence, positive);
                let negative_evidence = paint_evidence_value(paint_sequence, negative);
                let settings_open = view.settings_handle.is_open(cx);
                let mut evidence = format!("id={last_id}\npid={}\nphase={:?}\nsource={}\ntotal={}\nbytes={}\nframe={}\npaint_sequence={}\npositive={}\nnegative={}\npaused={}\nsettings_open={}\naccumulation={}\nfit={}\noutput={}\nrecording={}\nerror={}\nselected_source={}\nphase_label={}\nprimary_label={}\nviewport_width={}\nviewport_height={}\n",
                    std::process::id(), s.phase, view.source.label(), s.total_events, s.output_bytes,
                    frame_sequence, paint_sequence_evidence, positive_evidence, negative_evidence,
                    view.preview_is_paused(), settings_open, prefs.accumulation_ms(), prefs.fit_to_window(),
                    prefs.output_dir().display(), view.output_path.display(), error.replace(['\n','\r'], " "),
                    view.selected_source.label(), crate::ui_design::phase_label(view.source, &s.phase),
                    crate::ui_design::primary_action_label(view.selected_source,
                        matches!(s.phase, crate::process_supervisor::Phase::Starting | crate::process_supervisor::Phase::Running),
                        s.phase == crate::process_supervisor::Phase::Stopping),
                    f32::from(viewport.width), f32::from(viewport.height));
                evidence.push_str(&format!("replay_analysis_ready={}\nreplay_analysis_generation={}\n",
                    s.replay_analysis_ready.is_some(),
                    evidence_value(s.replay_analysis_ready.as_ref().map(|ready| ready.generation.0))));
                evidence.push_str(&format!("window_x={}\nwindow_y={}\nwindow_height={}\n",
                    f32::from(window_bounds.origin.x), f32::from(window_bounds.origin.y),
                    f32::from(window_bounds.size.height)));
                if let Some(frame) = s.frame.as_ref().filter(|frame| frame.sequence == paint_sequence) {
                    let mut digest = std::hash::DefaultHasher::new();
                    for value in [
                        frame.sequence,
                        frame.sensor_clock_us,
                        frame.positive_count,
                        frame.negative_count,
                    ] {
                        value.hash(&mut digest);
                    }
                    evidence.push_str(&format!("painted_frame_digest={}\npainted_sensor_clock_us={}\n", digest.finish(), frame.sensor_clock_us));
                }
                let panel = view.replay_analysis.read(cx);
                if let Some([left, top, width, height]) = panel.observed_track_bounds() {
                    evidence.push_str(&format!("replay_track_left={left}\nreplay_track_top={top}\nreplay_track_width={width}\nreplay_track_height={height}\n"));
                }
                let controller = panel.controller();
                evidence.push_str(&format!("replay_scrubbing={}\nreplay_scrub_target={}\nreplay_request_pending={}\n",
                    controller.scrub_target_us().is_some(),
                    evidence_value(controller.scrub_target_us()),
                    controller.pending_request().is_some()));
                if let Some(snapshot) = controller.snapshot() {
                    let timeline = &snapshot.timeline;
                    evidence.push_str(&format!("replay_cursor={}\nreplay_start={}\nreplay_end={}\nreplay_playing={}\nreplay_in={}\nreplay_out={}\n",
                        timeline.cursor_us, timeline.sensor_time_range.start_us,
                        timeline.sensor_time_range.end_us_inclusive, timeline.playing,
                        evidence_value(timeline.in_point_us()),
                        evidence_value(timeline.out_point_us_exclusive())));
                }
                if let Some(latency) = controller.last_scrub_paint_latency() {
                    evidence.push_str(&format!("replay_seek_to_paint_ms={}\n", latency.as_secs_f64() * 1000.0));
                }
                evidence.push_str(&diagnostics_evidence(s.diagnostics.as_ref()));
                evidence
            });
            let Ok(evidence) = evidence else { break; };
            let output_directory = directory.clone();
            if let Err(write_error) = cx.background_executor()
                .spawn(async move { write_evidence(&output_directory, &evidence) })
                .await
            {
                eprintln!("Could not publish software-test evidence: {write_error}");
                break;
            }
            if quit {
                let _ = cx.update(|window, cx| window.dispatch_action(Box::new(app_menu::QuitApp), cx));
            }
        }
    }).detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_release_preserves_pause_and_rejects_other_sources() {
        assert!(matches!(
            synthetic_release_command(Source::Synthetic, false),
            Ok(UiCommand::ResumePreview)
        ));
        assert!(matches!(
            synthetic_release_command(Source::Synthetic, true),
            Ok(UiCommand::PausePreview)
        ));
        for source in [Source::Camera, Source::Replay] {
            for paused in [false, true] {
                assert!(synthetic_release_command(source, paused).is_err());
            }
        }
    }

    #[test]
    fn missing_measurements_stay_unknown_and_reported_zeroes_stay_zero() {
        assert_eq!(evidence_value(None::<u64>), UNKNOWN_EVIDENCE_VALUE);
        assert_eq!(evidence_value(None::<f64>), UNKNOWN_EVIDENCE_VALUE);
        assert_eq!(evidence_value(Some(0_u64)), "0");
        assert_eq!(evidence_value(Some(60.0_f64)), "60");
        assert_eq!(paint_evidence_value(0, 0), UNKNOWN_EVIDENCE_VALUE);
        assert_eq!(paint_evidence_value(0, 7), UNKNOWN_EVIDENCE_VALUE);
        assert_eq!(paint_evidence_value(7, 0), "0");
        assert_eq!(paint_evidence_value(7, 7), "7");
    }

    #[test]
    fn absent_diagnostics_emit_unknown_recording_evidence() {
        assert_eq!(
            diagnostics_evidence(None),
            "recording_phase=unknown\nrecording_finalized=unknown\nrecorded_events=unknown\nrecorded_triggers=unknown\npreview_fps=unknown\ndriver_to_worker_ms=unknown\n"
        );
    }

    #[test]
    fn present_diagnostics_emit_reported_values_and_unknown_missing_measurements() {
        let diagnostics = Diagnostics {
            acquisition: crate::capture_protocol::AcquisitionDiagnostics {
                sensor_clock_us: None,
                total_events: None,
                positive_events: None,
                negative_events: None,
                total_rate_hz: None,
                positive_rate_hz: None,
                negative_rate_hz: None,
                backlog: None,
                dropped_packets: None,
                dropped_packets_available: false,
                delivery_latency_ms: Some(1.5),
                driver_status_available: false,
            },
            recording: crate::capture_protocol::RecordingDiagnostics {
                phase: Some(crate::capture_protocol::wire::RecordingPhase::Recording),
                path: None,
                bytes_written: None,
                events_written: None,
                triggers_written: Some(0),
                queue_bytes: None,
                finalized: false,
                error: None,
                outcome: crate::capture_protocol::wire::RecordingOutcome::Unknown,
                raw_evidence: Default::default(),
                derived_mcap: Default::default(),
            },
            preview: crate::capture_protocol::PreviewDiagnostics {
                sequence: None,
                fps: None,
                accumulation_ms: None,
                paused: false,
                skipped_batches: None,
                processing_ms: None,
                display_adjustment: None,
            },
            visualization: crate::capture_protocol::VisualizationDiagnostics {
                phase: None,
                sampled_events: None,
                skipped_batches: None,
                queue_bytes: None,
                error: None,
            },
            piezo: Default::default(),
            session_generation: 0,
            diagnostic_sequence: 0,
        };
        assert_eq!(
            diagnostics_evidence(Some(&diagnostics)),
            "recording_phase=Some(Recording)\nrecording_finalized=false\nrecorded_events=unknown\nrecorded_triggers=0\npreview_fps=unknown\ndriver_to_worker_ms=1.5\n"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod event_tests {
    use super::*;
    use std::sync::{Condvar, Mutex};
    use std::task::{Context as TestContext, Wake, Waker};
    use std::time::{Duration, Instant};

    static TEST_NOTIFIER_LOCK: Mutex<()> = Mutex::new(());

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "ui-test-event-{}-{}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct ThreadWake {
        notified: Mutex<bool>,
        changed: Condvar,
    }

    impl Wake for ThreadWake {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            *self.notified.lock().unwrap() = true;
            self.changed.notify_one();
        }
    }

    fn wait_with_waker(
        receiver: &mut EventReceiver,
        waiter: &Arc<ThreadWake>,
        waker: &Waker,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        let mut context = TestContext::from_waker(waker);
        loop {
            if let Poll::Ready(ready) = Pin::new(&mut *receiver).poll(&mut context) {
                return ready;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let mut notified = waiter.notified.lock().unwrap();
            while !*notified {
                let (next, result) = waiter.changed.wait_timeout(notified, remaining).unwrap();
                notified = next;
                if result.timed_out() && !*notified {
                    return false;
                }
            }
            *notified = false;
        }
    }

    fn await_signal(receiver: &mut EventReceiver, timeout: Duration) -> bool {
        let waiter = Arc::new(ThreadWake {
            notified: Mutex::new(false),
            changed: Condvar::new(),
        });
        let waker = Waker::from(Arc::clone(&waiter));
        wait_with_waker(receiver, &waiter, &waker, timeout)
    }

    fn await_signal_after(
        receiver: &mut EventReceiver,
        timeout: Duration,
        action: impl FnOnce(),
    ) -> bool {
        let waiter = Arc::new(ThreadWake {
            notified: Mutex::new(false),
            changed: Condvar::new(),
        });
        let waker = Waker::from(Arc::clone(&waiter));
        let mut context = TestContext::from_waker(&waker);
        assert!(Pin::new(&mut *receiver).poll(&mut context).is_pending());
        action();
        wait_with_waker(receiver, &waiter, &waker, timeout)
    }

    fn replace_request(directory: &Path, id: u64) {
        let temporary = directory.join("request.tmp");
        std::fs::write(&temporary, format!("{id}\tstatus\t\n")).unwrap();
        std::fs::rename(temporary, directory.join("request.tsv")).unwrap();
    }

    #[test]
    fn existing_atomic_request_wakes_before_the_receiver_waits() {
        let directory = TestDirectory::new();
        replace_request(&directory.0, 7);
        let (notifier, mut receiver) = event_channel();
        let watcher = RequestWatcher::start(&directory.0, notifier).unwrap();
        assert!(await_signal(&mut receiver, Duration::from_secs(3)));
        assert_eq!(next_request(&directory.0, 0).unwrap().id, 7);
        drop(watcher);
    }

    #[test]
    fn atomic_state_publication_wakes_before_the_receiver_waits() {
        let _serial = TEST_NOTIFIER_LOCK.lock().unwrap();
        let directory = TestDirectory::new();
        let (notifier, mut receiver) = event_channel();
        let notifier_id = activate_notifier(notifier);
        let evidence = "id=0\npid=42\nphase=Idle\n";
        write_evidence(&directory.0, evidence).unwrap();
        notify();
        assert!(await_signal(&mut receiver, Duration::from_secs(3)));
        assert_eq!(
            std::fs::read_to_string(directory.0.join("evidence.txt")).unwrap(),
            evidence
        );
        clear_notifier(notifier_id);
    }

    #[test]
    fn atomic_state_publication_wakes_a_registered_receiver() {
        let _serial = TEST_NOTIFIER_LOCK.lock().unwrap();
        let directory = TestDirectory::new();
        let (notifier, mut receiver) = event_channel();
        let notifier_id = activate_notifier(notifier);
        let evidence = "id=3\npid=42\nphase=Running\n";
        assert!(await_signal_after(
            &mut receiver,
            Duration::from_secs(3),
            || {
                write_evidence(&directory.0, evidence).unwrap();
                notify();
            }
        ));
        assert_eq!(
            std::fs::read_to_string(directory.0.join("evidence.txt")).unwrap(),
            evidence
        );
        clear_notifier(notifier_id);
    }

    #[test]
    fn coalesced_atomic_requests_wake_a_registered_waiter_with_the_latest_id() {
        let directory = TestDirectory::new();
        let (notifier, mut receiver) = event_channel();
        let watcher = RequestWatcher::start(&directory.0, notifier).unwrap();
        assert!(await_signal_after(
            &mut receiver,
            Duration::from_secs(3),
            || {
                replace_request(&directory.0, 1);
                replace_request(&directory.0, 2);
            }
        ));
        assert_eq!(next_request(&directory.0, 0).unwrap().id, 2);
        drop(watcher);
    }
}
