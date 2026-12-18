use super::evidence::{PaintedFrameEvidence, ProbeEvidence, ReplayTimelineEvidence};
use super::request::{
    MAX_REQUEST_BYTES, ProbeCommand, ProbeRequest, ResizeTarget, SettingsCommand, parse_request,
    synthetic_release_command,
};
use crate::{CaptureWindow, app_menu};
use gpui::{Context, Window};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    task::{Context as TaskContext, Poll, Waker},
};

#[cfg(target_os = "macos")]
use std::fs::File;
#[cfg(target_os = "macos")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "macos")]
use std::thread::{self, JoinHandle};

#[cfg(target_os = "macos")]
use crate::unix_lifecycle::{Event, EventFflags, EventFilter, EventFlags, Kqueue};

#[derive(Clone)]
struct EventNotifier {
    sender: SyncSender<()>,
    waker: Arc<Mutex<Option<Waker>>>,
}

fn lock_waker(waker: &Mutex<Option<Waker>>) -> MutexGuard<'_, Option<Waker>> {
    match waker.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            eprintln!("software-test event waker lock was poisoned: {poisoned}");
            poisoned.into_inner()
        }
    }
}

impl EventNotifier {
    fn notify(&self) {
        if self.sender.try_send(()).is_ok()
            && let Some(waker) = lock_waker(&self.waker).take()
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
        *lock_waker(&this.waker) = Some(context.waker().clone());
        match this.receiver.try_recv() {
            Ok(()) => {
                lock_waker(&this.waker).take();
                Poll::Ready(true)
            }
            Err(TryRecvError::Disconnected) => Poll::Ready(false),
            Err(TryRecvError::Empty) => Poll::Pending,
        }
    }
}

impl Drop for EventReceiver {
    fn drop(&mut self) {
        lock_waker(&self.waker).take();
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

enum NotifierSlot {
    Empty,
    Active(ActiveNotifier),
}

static ACTIVE_NOTIFIER: Mutex<NotifierSlot> = Mutex::new(NotifierSlot::Empty);
static NEXT_NOTIFIER_ID: AtomicU64 = AtomicU64::new(1);

fn lock_notifier() -> MutexGuard<'static, NotifierSlot> {
    match ACTIVE_NOTIFIER.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            eprintln!("software-test notifier slot lock was poisoned: {poisoned}");
            poisoned.into_inner()
        }
    }
}

pub(crate) fn enabled() -> bool {
    matches!(&*lock_notifier(), NotifierSlot::Active(_))
}

pub(crate) fn notify() {
    let slot = lock_notifier();
    if let NotifierSlot::Active(active) = &*slot {
        active.notifier.notify();
    }
}

fn activate_notifier(notifier: EventNotifier) -> u64 {
    let id = NEXT_NOTIFIER_ID.fetch_add(1, Ordering::Relaxed);
    *lock_notifier() = NotifierSlot::Active(ActiveNotifier { id, notifier });
    id
}

fn clear_notifier(id: u64) {
    let mut slot = lock_notifier();
    if matches!(&*slot, NotifierSlot::Active(active) if active.id == id) {
        *slot = NotifierSlot::Empty;
    }
}

fn request_contents(directory: &Path) -> Option<Vec<u8>> {
    let path = directory.join("request.tsv");
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!("software-test request metadata is unavailable: {error}");
            return None;
        }
    };
    if metadata.len() > MAX_REQUEST_BYTES as u64 {
        return None;
    }
    let contents = match std::fs::read(path) {
        Ok(contents) => contents,
        Err(error) => {
            eprintln!("software-test request file could not be read: {error}");
            return None;
        }
    };
    (contents.len() <= MAX_REQUEST_BYTES).then_some(contents)
}

fn next_request(directory: &Path, last_id: u64) -> Option<ProbeRequest> {
    parse_request(&request_contents(directory)?, last_id)
}

fn write_evidence(directory: &Path, evidence: &str) -> std::io::Result<()> {
    let path = directory.join("evidence.txt");
    let temporary = directory.join("evidence.tmp");
    std::fs::write(&temporary, evidence)?;
    std::fs::rename(temporary, path)
}

#[cfg(target_os = "macos")]
const STOP_EVENT_ID: usize = 1;

#[cfg(target_os = "macos")]
fn vnode_event(ident: usize) -> std::io::Result<Event> {
    Event::new(
        ident,
        EventFilter::Vnode,
        EventFlags::ADD | EventFlags::ENABLE | EventFlags::CLEAR,
        EventFflags::WRITE
            | EventFflags::EXTEND
            | EventFflags::ATTRIB
            | EventFflags::RENAME
            | EventFflags::DELETE,
    )
}

#[cfg(target_os = "macos")]
fn user_event(flags: EventFlags, fflags: EventFflags) -> std::io::Result<Event> {
    Event::new(STOP_EVENT_ID, EventFilter::User, flags, fflags)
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
            vnode_event(
                usize::try_from(directory_file.as_raw_fd()).map_err(|error| {
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, error)
                })?,
            )?,
            user_event(
                EventFlags::ADD | EventFlags::ENABLE | EventFlags::CLEAR,
                EventFflags::NONE,
            )?,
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
        match user_event(
            EventFlags::ADD | EventFlags::ENABLE | EventFlags::CLEAR,
            EventFflags::TRIGGER,
        ) {
            Ok(event) => {
                if let Err(error) = self.queue.register_changes(&[event]) {
                    eprintln!(
                        "could not signal the software-test request watcher to stop: {error}"
                    );
                }
            }
            Err(error) => {
                eprintln!("could not build the software-test watcher stop event: {error}");
            }
        }
        if worker.join().is_err() {
            eprintln!("software-test request watcher thread panicked while stopping");
        }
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
        let mut events = [Event::empty()];
        let count = match queue.wait(&mut events, None) {
            Ok(count) => count,
            Err(error) => {
                eprintln!("software-test request watcher queue failed: {error}");
                break;
            }
        };
        if count == 0 {
            continue;
        }
        let Some(observed) = events.first().copied() else {
            continue;
        };
        if observed.filter() == EventFilter::User && observed.ident() == STOP_EVENT_ID {
            break;
        }
        if observed.filter() == EventFilter::Vnode {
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

async fn ensure_settings_window(
    this: &gpui::WeakEntity<CaptureWindow>,
    cx: &mut gpui::AsyncWindowContext,
) -> Result<gpui::WindowHandle<crate::SettingsShell>, String> {
    let existing_or_task = match this.update(cx, |view, cx| {
        if let Some(handle) = view.settings_handle.live_handle(cx) {
            if let Err(error) = handle.update(cx, |_, window, _| window.activate_window()) {
                eprintln!("could not activate the Settings window: {error}");
            }
            if enabled() {
                notify();
            }
            return Ok(handle);
        }
        let _closed_handle = view.settings_handle.close();
        Err(view.build_settings_window_task(cx))
    }) {
        Ok(outcome) => outcome,
        Err(error) => return Err(error.to_string()),
    };
    match existing_or_task {
        Ok(handle) => Ok(handle),
        Err(open_task) => {
            let handle = open_task.await.map_err(|e| e.to_string())?;
            match this.update(cx, |view, cx| {
                if let Some(existing) = view.settings_handle.live_handle(cx) {
                    if let Err(error) = handle.update(cx, |_, window, _| window.remove_window()) {
                        eprintln!("could not remove duplicate Settings window: {error}");
                    }
                    return existing;
                }
                if let Some(previous) = view.settings_handle.replace_open(handle)
                    && let Err(error) = previous.update(cx, |_, window, _| window.remove_window())
                {
                    eprintln!("could not remove replaced Settings window: {error}");
                }
                view.attach_settings_observer(handle, cx);
                handle
            }) {
                Ok(updated) => Ok(updated),
                Err(error) => Err(error.to_string()),
            }
        }
    }
}

pub(crate) fn start(window: &Window, cx: &mut Context<'_, CaptureWindow>) {
    let Some(directory) = std::env::var_os("PROPHESEE_UI_TEST_DIR").map(PathBuf::from) else {
        return;
    };
    let directory = match directory.canonicalize() {
        Ok(directory) => directory,
        Err(error) => {
            eprintln!("software-test request directory is unavailable: {error}");
            return;
        }
    };
    let scratch = match std::env::var_os("TMPDIR").map(PathBuf::from) {
        Some(scratch) => match scratch.canonicalize() {
            Ok(scratch) => Some(scratch),
            Err(error) => {
                eprintln!("software-test scratch directory is unavailable: {error}");
                None
            }
        },
        None => None,
    };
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
            if let Some(ProbeRequest { id, command }) = next_request(&directory, last_id) {
                last_id = id;
                error.clear();
                let outcome: Result<(), String> = match command {
                    ProbeCommand::OpenSettings => {
                        ensure_settings_window(&this, cx).await.map(|_| ())
                    }
                    ProbeCommand::ApplySettings(change) => {
                        match ensure_settings_window(&this, cx).await {
                            Ok(handle) => {
                                let applied = handle
                                    .update(cx, |settings, _, cx| match change {
                                        SettingsCommand::Accumulation(accumulation_ms) => settings
                                            .apply(Some(accumulation_ms), None, None, None, cx),
                                        SettingsCommand::FitToWindow(fit_to_window) => settings
                                            .apply(None, Some(fit_to_window), None, None, cx),
                                        SettingsCommand::OutputDirectory(output_dir) => {
                                            settings.apply(None, None, Some(output_dir), None, cx)
                                        }
                                        SettingsCommand::WindowSizePreset(window_size) => {
                                            settings.apply(None, None, None, Some(window_size), cx)
                                        }
                                        SettingsCommand::Invalid(error) => Err(error.to_string()),
                                    })
                                    .map_err(|e| e.to_string())
                                    .and_then(|inner| inner);
                                if let Err(error) = this.update(cx, |_, cx| cx.notify()) {
                                    eprintln!("could not notify Settings after apply: {error}");
                                }
                                applied
                            }
                            Err(err) => Err(err),
                        }
                    }
                    ProbeCommand::Invalid(error) => Err(error.to_string()),
                    ProbeCommand::Status => this
                        .update(cx, |_, cx| -> Result<(), String> {
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner),
                    ProbeCommand::Resize {
                        target,
                        width,
                        height,
                    } => this
                        .update(cx, |view, cx| -> Result<(), String> {
                            let dimensions = gpui::size(gpui::px(width), gpui::px(height));
                            match target {
                                ResizeTarget::Main => main_window
                                    .update(cx, |_, window, _| window.resize(dimensions))
                                    .map_err(|e| e.to_string())?,
                                ResizeTarget::Settings => view
                                    .settings_handle
                                    .live_handle(cx)
                                    .ok_or("Settings is not open")?
                                    .update(cx, |_, window, _| window.resize(dimensions))
                                    .map_err(|e| e.to_string())?,
                            }
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner),
                    ProbeCommand::CloseSettings => {
                        match this.update(cx, |view, cx| -> Result<(), String> {
                            if let Some(handle) = view.settings_handle.close()
                                && let Err(error) =
                                    handle.update(cx, |_, window, _| window.remove_window())
                            {
                                eprintln!("could not remove Settings window: {error}");
                            }
                            cx.notify();
                            Ok(())
                        }) {
                            Ok(inner) => inner,
                            Err(error) => Err(error.to_string()),
                        }
                    }
                    ProbeCommand::StartSynthetic => this
                        .update(cx, |view, cx| -> Result<(), String> {
                            view.start_demo(cx);
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner),
                    ProbeCommand::ReleaseSynthetic => {
                        match this.update(cx, |view, cx| -> Result<(), String> {
                            let command = synthetic_release_command(
                                view.source_mode.session_source(),
                                view.preview_is_paused(),
                            )?;
                            let accumulation_ms = match view.preferences.lock() {
                                Ok(preferences) => preferences.accumulation_ms(),
                                Err(error) => {
                                    return Err(format!("Preferences are unavailable: {error}"));
                                }
                            };
                            view.supervisor
                                .command(command, String::new(), accumulation_ms)?;
                            cx.notify();
                            Ok(())
                        }) {
                            Ok(inner) => inner,
                            Err(error) => Err(error.to_string()),
                        }
                    }
                    ProbeCommand::StartCamera => this
                        .update(cx, |view, cx| -> Result<(), String> {
                            view.start_camera(cx);
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner),
                    ProbeCommand::StartRecording => this
                        .update(cx, |view, cx| -> Result<(), String> {
                            view.start_recording(cx).map(|_| ())?;
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner),
                    ProbeCommand::StopRecording => this
                        .update(cx, |view, cx| -> Result<(), String> {
                            view.stop_recording(cx);
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner),
                    ProbeCommand::StopSave => this
                        .update(cx, |view, cx| -> Result<(), String> {
                            view.stop(cx);
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner),
                    ProbeCommand::PausePreview => this
                        .update(cx, |view, cx| -> Result<(), String> {
                            if !view.preview_is_paused() {
                                view.toggle_preview(cx);
                            }
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner),
                    ProbeCommand::ResumePreview => this
                        .update(cx, |view, cx| -> Result<(), String> {
                            if view.preview_is_paused() {
                                view.toggle_preview(cx);
                            }
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner),
                    ProbeCommand::Replay(path) => this
                        .update(cx, |view, cx| -> Result<(), String> {
                            view.begin(crate::capture_protocol::Source::Replay, Some(path), cx);
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner),
                    ProbeCommand::Quit => {
                        quit = true;
                        this.update(cx, |_, cx| -> Result<(), String> {
                            cx.notify();
                            Ok(())
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|inner| inner)
                    }
                };
                error = match outcome {
                    Ok(()) => String::new(),
                    Err(e) => e,
                };
            }
            let (viewport, window_bounds) = match main_window
                .update(cx, |_, window, _| (window.viewport_size(), window.bounds()))
            {
                Ok(bounds) => bounds,
                Err(error) => {
                    eprintln!("could not inspect the software-test window bounds: {error}");
                    break;
                }
            };
            let evidence = this.update(cx, |view, cx| {
                let s = view.supervisor.snapshot();
                let prefs = match view.preferences.lock() {
                    Ok(prefs) => prefs.clone(),
                    Err(poisoned) => {
                        eprintln!("software-test preferences lock was poisoned: {poisoned}");
                        poisoned.into_inner().clone()
                    }
                };
                let (paint_sequence, positive, negative) = view.paint_evidence.get();
                let settings_open = view.settings_handle.is_open(cx);
                let panel = view.replay_analysis.read(cx);
                let controller = panel.controller();
                let probe_evidence = ProbeEvidence {
                    request_id: last_id,
                    pid: std::process::id(),
                    phase: format!("{:?}", s.phase),
                    source_label: view.source_mode.session_source().label().to_owned(),
                    total_events: s.total_events,
                    output_bytes: s.output_bytes,
                    frame_sequence: s.frame.as_ref().map(|frame| frame.sequence),
                    paint_sequence,
                    positive_count: positive,
                    negative_count: negative,
                    preview_paused: view.preview_is_paused(),
                    settings_open,
                    accumulation_ms: prefs.accumulation_ms(),
                    fit_to_window: prefs.fit_to_window(),
                    output_directory: prefs.output_dir().display().to_string(),
                    recording_output_path: view.output_path.display().to_string(),
                    error: error.clone(),
                    selected_source_label: view.source_mode.selected_source().label().to_owned(),
                    phase_label: crate::ui_design::phase_label(
                        view.source_mode.session_source(),
                        &s.phase,
                    )
                    .to_owned(),
                    primary_label: crate::ui_design::primary_action_label(
                        view.source_mode.selected_source(),
                        matches!(
                            s.phase,
                            crate::process_supervisor::Phase::Starting
                                | crate::process_supervisor::Phase::Running
                        ),
                        s.phase == crate::process_supervisor::Phase::Stopping,
                    )
                    .to_owned(),
                    viewport_width: f32::from(viewport.width),
                    viewport_height: f32::from(viewport.height),
                    replay_analysis_generation: s
                        .replay_analysis_ready
                        .as_ref()
                        .map(|ready| ready.generation.0),
                    window_x: f32::from(window_bounds.origin.x),
                    window_y: f32::from(window_bounds.origin.y),
                    window_height: f32::from(window_bounds.size.height),
                    painted_frame: s
                        .frame
                        .as_ref()
                        .filter(|frame| frame.sequence == paint_sequence)
                        .map(|frame| PaintedFrameEvidence {
                            sequence: frame.sequence,
                            sensor_clock_us: frame.sensor_clock_us,
                            positive_count: frame.positive_count,
                            negative_count: frame.negative_count,
                        }),
                    replay_track_bounds: panel.observed_track_bounds(),
                    replay_scrub_target_us: controller.scrub_target_us(),
                    replay_request_pending: controller.pending_request().is_some(),
                    replay_timeline: controller.snapshot().map(|snapshot| {
                        let timeline = &snapshot.timeline;
                        ReplayTimelineEvidence {
                            cursor_us: timeline.cursor_us,
                            start_us: timeline.sensor_time_range.start_us,
                            end_us_inclusive: timeline.sensor_time_range.end_us_inclusive,
                            playing: timeline.playing,
                            in_point_us: timeline.in_point_us(),
                            out_point_us_exclusive: timeline.out_point_us_exclusive(),
                        }
                    }),
                    replay_seek_to_paint_ms: controller
                        .last_scrub_paint_latency()
                        .map(|latency| latency.as_secs_f64() * 1000.0),
                    diagnostics: s.diagnostics.as_ref(),
                };
                probe_evidence.render()
            });
            let evidence = match evidence {
                Ok(evidence) => evidence,
                Err(error) => {
                    eprintln!("could not render software-test evidence: {error}");
                    break;
                }
            };
            let output_directory = directory.clone();
            if let Err(write_error) = cx
                .background_executor()
                .spawn(async move { write_evidence(&output_directory, &evidence) })
                .await
            {
                eprintln!("Could not publish software-test evidence: {write_error}");
                break;
            }
            if quit
                && let Err(error) =
                    cx.update(|window, cx| window.dispatch_action(Box::new(app_menu::QuitApp), cx))
            {
                eprintln!("could not dispatch the software-test quit action: {error}");
            }
        }
    })
    .detach();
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
        fn new() -> std::io::Result<Self> {
            static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "ui-test-event-{}-{}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("could not remove runtime probe watcher test directory: {error}");
            }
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
            {
                let mut notified = match self.notified.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                *notified = true;
            }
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
            let mut notified = match waiter.notified.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            while !*notified {
                let (next, result) = match waiter.changed.wait_timeout(notified, remaining) {
                    Ok(outcome) => outcome,
                    Err(poisoned) => poisoned.into_inner(),
                };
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
        action: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<bool> {
        let waiter = Arc::new(ThreadWake {
            notified: Mutex::new(false),
            changed: Condvar::new(),
        });
        let waker = Waker::from(Arc::clone(&waiter));
        let mut context = TestContext::from_waker(&waker);
        assert!(Pin::new(&mut *receiver).poll(&mut context).is_pending());
        action()?;
        Ok(wait_with_waker(receiver, &waiter, &waker, timeout))
    }

    fn replace_request(directory: &Path, id: u64) -> std::io::Result<()> {
        let temporary = directory.join("request.tmp");
        std::fs::write(&temporary, format!("{id}\tstatus\t\n"))?;
        std::fs::rename(temporary, directory.join("request.tsv"))?;
        Ok(())
    }

    #[test]
    fn existing_atomic_request_wakes_before_the_receiver_waits()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TestDirectory::new()?;
        replace_request(&directory.0, 7)?;
        let (notifier, mut receiver) = event_channel();
        let watcher = RequestWatcher::start(&directory.0, notifier)
            .expect("runtime probe watcher test operation");
        assert!(await_signal(&mut receiver, Duration::from_secs(3)));
        assert_eq!(
            next_request(&directory.0, 0)
                .expect("runtime probe watcher test operation")
                .id,
            7
        );
        drop(watcher);
        Ok(())
    }

    #[test]
    fn atomic_state_publication_wakes_before_the_receiver_waits()
    -> Result<(), Box<dyn std::error::Error>> {
        let _serial = TEST_NOTIFIER_LOCK
            .lock()
            .expect("runtime probe watcher test operation");
        let directory = TestDirectory::new()?;
        let (notifier, mut receiver) = event_channel();
        let notifier_id = activate_notifier(notifier);
        let evidence = "id=0\npid=42\nphase=Idle\n";
        write_evidence(&directory.0, evidence).expect("runtime probe watcher test operation");
        notify();
        assert!(await_signal(&mut receiver, Duration::from_secs(3)));
        assert_eq!(
            std::fs::read_to_string(directory.0.join("evidence.txt"))
                .expect("runtime probe watcher test operation"),
            evidence
        );
        clear_notifier(notifier_id);
        Ok(())
    }

    #[test]
    fn atomic_state_publication_wakes_a_registered_receiver()
    -> Result<(), Box<dyn std::error::Error>> {
        let _serial = TEST_NOTIFIER_LOCK
            .lock()
            .expect("runtime probe watcher test operation");
        let directory = TestDirectory::new()?;
        let (notifier, mut receiver) = event_channel();
        let notifier_id = activate_notifier(notifier);
        let evidence = "id=3\npid=42\nphase=Running\n";
        assert!(await_signal_after(
            &mut receiver,
            Duration::from_secs(3),
            || {
                write_evidence(&directory.0, evidence)?;
                notify();
                Ok(())
            }
        )?);
        assert_eq!(
            std::fs::read_to_string(directory.0.join("evidence.txt"))
                .expect("runtime probe watcher test operation"),
            evidence
        );
        clear_notifier(notifier_id);
        Ok(())
    }

    #[test]
    fn coalesced_atomic_requests_wake_a_registered_waiter_with_the_latest_id()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TestDirectory::new()?;
        let (notifier, mut receiver) = event_channel();
        let watcher = RequestWatcher::start(&directory.0, notifier)
            .expect("runtime probe watcher test operation");
        assert!(await_signal_after(
            &mut receiver,
            Duration::from_secs(3),
            || {
                replace_request(&directory.0, 1)?;
                replace_request(&directory.0, 2)?;
                Ok(())
            }
        )?);
        assert_eq!(
            next_request(&directory.0, 0)
                .expect("runtime probe watcher test operation")
                .id,
            2
        );
        drop(watcher);
        Ok(())
    }

    #[test]
    fn notifier_slot_is_the_single_enabled_source() {
        let _serial = TEST_NOTIFIER_LOCK
            .lock()
            .expect("runtime probe watcher test operation");
        let (notifier, _receiver) = event_channel();
        assert!(!enabled());
        let notifier_id = activate_notifier(notifier);
        assert!(enabled());
        clear_notifier(notifier_id.wrapping_add(1));
        assert!(enabled());
        clear_notifier(notifier_id);
        assert!(!enabled());
    }
}
