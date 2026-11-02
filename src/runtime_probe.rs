//! Opt-in local software acceptance. Disabled unless an existing scratch directory is supplied.
use crate::capture_protocol::{Source, UiCommand};
use crate::{CaptureWindow, app_menu};
use gpui::{Context, Window};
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
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(target_os = "macos")]
use std::thread::{self, JoinHandle};

#[derive(Clone)]
struct EventNotifier {
    sender: SyncSender<()>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl EventNotifier {
    fn notify(&self) {
        if self.sender.try_send(()).is_ok()
            && let Some(waker) = self.waker.lock().ok().and_then(|mut slot| slot.take())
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
        *this.waker.lock().expect("runtime probe waker poisoned") = Some(context.waker().clone());
        match this.receiver.try_recv() {
            Ok(()) => {
                this.waker
                    .lock()
                    .expect("runtime probe waker poisoned")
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
        if let Ok(mut waker) = self.waker.lock() {
            waker.take();
        }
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
        .expect("runtime probe notifier poisoned") = Some(ActiveNotifier { id, notifier });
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

#[cfg(target_os = "macos")]
const STOP_EVENT_ID: usize = 1;

#[cfg(target_os = "macos")]
fn vnode_event(ident: usize) -> libc::kevent {
    libc::kevent {
        ident: ident as libc::uintptr_t,
        filter: libc::EVFILT_VNODE,
        flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
        fflags: libc::NOTE_WRITE
            | libc::NOTE_EXTEND
            | libc::NOTE_ATTRIB
            | libc::NOTE_RENAME
            | libc::NOTE_DELETE,
        data: 0,
        udata: std::ptr::null_mut(),
    }
}

#[cfg(target_os = "macos")]
fn user_event(flags: u16, fflags: u32) -> libc::kevent {
    libc::kevent {
        ident: STOP_EVENT_ID as libc::uintptr_t,
        filter: libc::EVFILT_USER,
        flags,
        fflags,
        data: 0,
        udata: std::ptr::null_mut(),
    }
}

#[cfg(target_os = "macos")]
fn register_events(queue: &File, events: &[libc::kevent]) -> std::io::Result<()> {
    let result = unsafe {
        libc::kevent(
            queue.as_raw_fd(),
            events.as_ptr(),
            events.len() as libc::c_int,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
struct RequestWatcher {
    queue: Arc<File>,
    worker: Option<JoinHandle<()>>,
}

#[cfg(target_os = "macos")]
impl RequestWatcher {
    fn start(directory: &Path, notifier: EventNotifier) -> std::io::Result<Self> {
        let directory_file = File::open(directory)?;
        let queue_fd = unsafe { libc::kqueue() };
        if queue_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let queue = Arc::new(unsafe { File::from_raw_fd(queue_fd) });
        register_events(
            &queue,
            &[
                vnode_event(directory_file.as_raw_fd() as usize),
                user_event(libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR, 0),
            ],
        )?;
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
        let _ = register_events(
            &self.queue,
            &[user_event(
                libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
                libc::NOTE_TRIGGER,
            )],
        );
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
    queue: Arc<File>,
    _directory_file: File,
    directory: &Path,
    notifier: EventNotifier,
) {
    let mut last_request = request_contents(directory);
    if last_request.is_some() {
        notifier.notify();
    }
    loop {
        let mut observed = std::mem::MaybeUninit::<libc::kevent>::uninit();
        let result = unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                std::ptr::null(),
                0,
                observed.as_mut_ptr(),
                1,
                std::ptr::null(),
            )
        };
        if result < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if result == 0 {
            continue;
        }
        let observed = unsafe { observed.assume_init() };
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

pub fn start(window: &Window, cx: &mut Context<CaptureWindow>) {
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
                    let result = this.update(cx, |view, cx| -> Result<(), String> {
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
                                    view.settings_handle.ok_or("Settings is not open")?
                                        .update(cx, |_, window, _| window.resize(dimensions)).map_err(|e| e.to_string())?;
                                }
                            },
                            "open_settings" => view.show_settings(cx),
                            "close_settings" => {
                                if let Some(handle) = view.settings_handle.take() {
                                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                                }
                            },
                            "start_synthetic" => view.start_demo(cx),
                            "release_synthetic" => {
                                let command = synthetic_release_command(view.source, view.preview_paused)?;
                                let accumulation_ms = view.preferences.lock()
                                    .map_err(|_| "Preferences are unavailable".to_owned())?
                                    .accumulation_ms;
                                view.supervisor.command(command, String::new(), accumulation_ms)?;
                            },
                            "start_camera" => view.start_camera(cx),
                            "start_recording" => view.start_recording(cx),
                            "stop_recording" => view.stop_recording(cx),
                            "stop_save" => view.stop(cx),
                            "pause_preview" if !view.preview_paused => view.toggle_preview(cx),
                            "resume_preview" if view.preview_paused => view.toggle_preview(cx),
                            "pause_preview" | "resume_preview" => {},
                            "replay" => view.begin(crate::capture_protocol::Source::Replay, Some(PathBuf::from(&argument)), cx),
                            "settings_accumulation" | "settings_fit" | "settings_output" => {
                                view.show_settings(cx);
                                let handle = view.settings_handle.ok_or("Settings did not open")?;
                                handle.update(cx, |settings, _, cx| {
                                    match action {
                                        "settings_accumulation" => argument.parse::<u32>().map_err(|e| e.to_string()).and_then(|v| settings.apply(Some(v), None, None, cx)),
                                        "settings_fit" => argument.parse::<bool>().map_err(|e| e.to_string()).and_then(|v| settings.apply(None, Some(v), None, cx)),
                                        _ => settings.apply(None, None, Some(PathBuf::from(&argument)), cx),
                                    }
                                }).map_err(|e| e.to_string())??;
                            },
                            "quit" => quit = true,
                            _ => return Err(format!("Unsupported software-test action: {action}")),
                        }
                        cx.notify();
                        Ok(())
                    });
                    error = match result { Ok(Ok(())) => String::new(), Ok(Err(e)) => e, Err(e) => e.to_string() };
            }
            let Ok((viewport, window_bounds)) = main_window.update(cx, |_, window, _| (window.viewport_size(), window.bounds())) else { break; };
            let evidence = this.update(cx, |view, cx| {
                let s = view.supervisor.snapshot();
                let prefs = view.preferences.lock().map(|p| p.clone()).unwrap_or_default();
                let (paint_sequence, positive, negative) = view.paint_evidence.get();
                let settings_open = view.settings_handle.is_some_and(|h| h.read(cx).is_ok());
                let mut evidence = format!("id={last_id}\npid={}\nphase={:?}\nsource={}\ntotal={}\nbytes={}\nframe={}\npaint_sequence={}\npositive={}\nnegative={}\npaused={}\nsettings_open={}\naccumulation={}\nfit={}\noutput={}\nrecording={}\nerror={}\nselected_source={}\nphase_label={}\nprimary_label={}\nviewport_width={}\nviewport_height={}\n",
                    std::process::id(), s.phase, view.source.label(), s.total_events, s.output_bytes,
                    s.frame.as_ref().map(|f| f.sequence).unwrap_or(0), paint_sequence, positive, negative,
                    view.preview_paused, settings_open, prefs.accumulation_ms, prefs.fit_to_window,
                    prefs.output_dir.display(), view.output_path.display(), error.replace(['\n','\r'], " "),
                    view.selected_source.label(), crate::ui_design::phase_label(view.source, &s.phase),
                    crate::ui_design::primary_action_label(view.selected_source,
                        matches!(s.phase, crate::process_supervisor::Phase::Starting | crate::process_supervisor::Phase::Running),
                        s.phase == crate::process_supervisor::Phase::Stopping),
                    f32::from(viewport.width), f32::from(viewport.height));
                evidence.push_str(&format!("replay_analysis_ready={}\nreplay_analysis_generation={}\n",
                    s.replay_analysis_ready.is_some(),
                    s.replay_analysis_ready.as_ref().map(|ready| ready.generation.0.to_string()).unwrap_or_default()));
                evidence.push_str(&format!("window_x={}\nwindow_y={}\nwindow_height={}\n",
                    f32::from(window_bounds.origin.x), f32::from(window_bounds.origin.y),
                    f32::from(window_bounds.size.height)));
                if let Some(frame) = s.frame.as_ref().filter(|frame| frame.sequence == paint_sequence) {
                    let mut digest = std::hash::DefaultHasher::new();
                    frame.pixels.hash(&mut digest);
                    evidence.push_str(&format!("painted_frame_digest={}\npainted_sensor_clock_us={}\n", digest.finish(), frame.sensor_clock_us));
                }
                let panel = view.replay_analysis.read(cx);
                if let Some([left, top, width, height]) = panel.observed_track_bounds() {
                    evidence.push_str(&format!("replay_track_left={left}\nreplay_track_top={top}\nreplay_track_width={width}\nreplay_track_height={height}\n"));
                }
                let controller = panel.controller();
                evidence.push_str(&format!("replay_scrubbing={}\nreplay_scrub_target={}\nreplay_request_pending={}\n",
                    controller.scrub_target_us().is_some(),
                    controller.scrub_target_us().map(|value| value.to_string()).unwrap_or_default(),
                    controller.pending_request().is_some()));
                if let Some(snapshot) = controller.snapshot() {
                    let timeline = &snapshot.timeline;
                    evidence.push_str(&format!("replay_cursor={}\nreplay_start={}\nreplay_end={}\nreplay_playing={}\nreplay_in={}\nreplay_out={}\n",
                        timeline.cursor_us, timeline.sensor_time_range.start_us,
                        timeline.sensor_time_range.end_us_inclusive, timeline.playing,
                        timeline.in_point_us.map(|value| value.to_string()).unwrap_or_default(),
                        timeline.out_point_us_exclusive.map(|value| value.to_string()).unwrap_or_default()));
                }
                if let Some(latency) = controller.last_scrub_paint_latency() {
                    evidence.push_str(&format!("replay_seek_to_paint_ms={}\n", latency.as_secs_f64() * 1000.0));
                }
                if let Some(diagnostics) = s.diagnostics.as_ref() {
                    evidence.push_str(&format!("recording_phase={:?}\nrecording_finalized={}\nrecorded_events={}\nrecorded_triggers={}\npreview_fps={}\ndriver_to_worker_ms={}\n",
                        diagnostics.recording.phase,
                        diagnostics.recording.finalized,
                        diagnostics.recording.events_written.unwrap_or(0),
                        diagnostics.recording.triggers_written.unwrap_or(0),
                        diagnostics.preview.fps.unwrap_or(f64::NAN),
                        diagnostics.acquisition.delivery_latency_ms.unwrap_or(f64::NAN)));
                }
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
