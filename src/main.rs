use gpui::prelude::FluentBuilder;
use gpui::*;
mod app_info;
mod app_menu;
mod backend_paths;
mod capture_protocol;
mod command_state;
mod device_controls_ui;
mod event_view;
mod native_event_job;
mod output_folder;
mod preview_texture;
mod process_supervisor;
mod recording_policy;
mod replay_analysis_ui;
pub(crate) mod replay_analysis_wire;
mod replay_selection;
mod rerun_link;
mod runtime_probe;
mod session_diagnostics;
mod settings;
mod telemetry_ui;
mod ui_design;
use capture_protocol::Source;
use process_supervisor::{Launch, Phase, Snapshot, SnapshotSubscription, Supervisor};
use std::{
    future::{Future, poll_fn},
    path::{Path, PathBuf},
    process::Command,
    task::Poll,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

type CameraControlsHandle =
    std::rc::Rc<std::cell::RefCell<Option<WindowHandle<device_controls_ui::DeviceControlsWindow>>>>;

#[derive(Clone, Default)]
struct LayoutObservations(std::rc::Rc<std::cell::RefCell<Vec<(&'static str, Bounds<Pixels>)>>>);

struct CaptureWindow {
    status: String,
    focus_handle: FocusHandle,
    device: String,
    device_available: bool,
    preferences: std::sync::Arc<std::sync::Mutex<settings::Settings>>,
    settings_load_warning: Option<String>,
    settings_recovery_path: Option<PathBuf>,
    settings_handle: Option<WindowHandle<SettingsShell>>,
    settings_subscription: Option<Subscription>,
    camera_controls_handle: CameraControlsHandle,
    supervisor: Supervisor,
    _snapshot_subscription: SnapshotSubscription,
    _snapshot_task: Task<()>,
    close_state: std::rc::Rc<std::cell::RefCell<CloseWaitState>>,
    source: Source,
    replay_analysis: Entity<replay_analysis_ui::ReplayAnalysisPanel>,
    telemetry: Entity<telemetry_ui::TelemetryPanel>,
    selected_source: Source,
    replay_selection_generation: u64,
    command_state: command_state::CommandState,
    preview_paused: bool,
    frozen_frame: Option<std::sync::Arc<process_supervisor::PreviewFrame>>,
    show_event_view: bool,
    show_telemetry_details: bool,
    show_error_details: bool,
    error_details_focus_handle: FocusHandle,
    error_retry_focus_handle: FocusHandle,
    connection_focus_handle: FocusHandle,
    layout_observations: Option<LayoutObservations>,
    full_screen: bool,
    output_path: PathBuf,
    replay_path: Option<PathBuf>,
    paint_evidence: std::rc::Rc<std::cell::Cell<(u64, u64, u64)>>,
    preview_textures: std::rc::Rc<std::cell::RefCell<preview_texture::PreviewTextureKeeper>>,
    preview_errors: std::rc::Rc<std::cell::RefCell<PreviewRendererErrors>>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Default)]
struct PreviewRendererErrors {
    paint: Option<String>,
    release: Option<String>,
}

#[derive(Default)]
struct CloseWaitState {
    task: Option<Task<()>>,
    subscription: Option<SnapshotSubscription>,
    pending: bool,
    quit: bool,
}

fn supervisor_is_active(supervisor: &Supervisor) -> bool {
    phase_is_active(&supervisor.snapshot().phase)
}

fn phase_is_active(phase: &Phase) -> bool {
    matches!(phase, Phase::Starting | Phase::Running | Phase::Stopping)
}

fn source_from_default(default_source: settings::DefaultSource) -> Source {
    match default_source {
        settings::DefaultSource::Camera => Source::Camera,
        settings::DefaultSource::Replay => Source::Replay,
    }
}

fn session_source_choice(requested: Source, phase: &Phase) -> Option<Source> {
    (!phase_is_active(phase)).then_some(requested)
}

fn replay_analysis_failure(source: Source, snapshot: &Snapshot) -> Option<String> {
    if source != Source::Replay {
        return None;
    }
    match (&snapshot.phase, snapshot.message.as_str()) {
        (Phase::Error, _) => Some(
            session_diagnostics::SessionDiagnostic::primary(&snapshot.session_errors).map_or_else(
                || snapshot.message.clone(),
                |diagnostic| diagnostic.copy_text(),
            ),
        ),
        (Phase::Completed, "Completed") => {
            Some("Replay analysis exited unexpectedly: Completed".into())
        }
        _ => None,
    }
}

fn replay_worker_arguments(
    replay_path: &Path,
    worker_path: &Path,
    accumulation_ms: u32,
) -> Vec<String> {
    vec![
        "-I".into(),
        "-B".into(),
        worker_path.display().to_string(),
        "replay".into(),
        "--input".into(),
        replay_path.display().to_string(),
        "--accumulation-ms".into(),
        accumulation_ms.to_string(),
        "--replay-analysis".into(),
    ]
}

#[cfg(test)]
mod replay_analysis_wiring_tests {
    use super::{replay_analysis_failure, replay_worker_arguments};
    use crate::{
        capture_protocol::Source,
        process_supervisor::{Phase, Snapshot},
        session_diagnostics::SessionDiagnostic,
    };
    use gpui::TestAppContext;
    use std::path::Path;

    #[gpui::test]
    fn replay_launch_arguments_and_terminal_errors_follow_the_analysis_contract(
        _cx: &mut TestAppContext,
    ) {
        assert_eq!(
            replay_worker_arguments(
                Path::new("/captures/replay with spaces 事件.mcap"),
                Path::new("/resources/capture_worker.py"),
                25,
            ),
            [
                "-I",
                "-B",
                "/resources/capture_worker.py",
                "replay",
                "--input",
                "/captures/replay with spaces 事件.mcap",
                "--accumulation-ms",
                "25",
                "--replay-analysis",
            ]
        );

        let failed = Snapshot {
            phase: Phase::Error,
            message: "worker failure".into(),
            stderr: "  traceback details  ".into(),
            ..Snapshot::default()
        };
        assert_eq!(
            replay_analysis_failure(Source::Replay, &failed),
            Some("worker failure".into())
        );
        assert_eq!(replay_analysis_failure(Source::Camera, &failed), None);

        let diagnostic =
            SessionDiagnostic::from_worker("replay_worker", "MCAP decoder rejected the recording");
        let typed_failure = Snapshot {
            phase: Phase::Error,
            message: "MCAP decoder rejected the recording".into(),
            stderr: "MCAP decoder rejected the recording".into(),
            session_errors: vec![diagnostic.clone()],
            ..Snapshot::default()
        };
        let presentation = replay_analysis_failure(Source::Replay, &typed_failure).unwrap();
        assert_eq!(presentation, diagnostic.copy_text());
        assert_eq!(
            presentation
                .matches("MCAP decoder rejected the recording")
                .count(),
            1
        );

        let natural_exit = Snapshot {
            phase: Phase::Completed,
            message: "Completed".into(),
            ..Snapshot::default()
        };
        assert_eq!(
            replay_analysis_failure(Source::Replay, &natural_exit),
            Some("Replay analysis exited unexpectedly: Completed".into())
        );
        let intentional_exit = Snapshot {
            phase: Phase::Completed,
            message: "Completed; output flushed and process reaped".into(),
            stderr: "normal shutdown".into(),
            ..Snapshot::default()
        };
        assert_eq!(
            replay_analysis_failure(Source::Replay, &intentional_exit),
            None
        );
    }
}

pub(crate) fn spawn_snapshot_updates<T>(
    cx: &mut Context<T>,
    supervisor: Supervisor,
    subscription: SnapshotSubscription,
    mut update: impl FnMut(&mut T, &Snapshot, &mut Context<T>) + 'static,
) -> Task<()>
where
    T: 'static,
{
    cx.spawn(async move |this, cx| {
        while subscription.changed().await {
            let snapshot = supervisor.snapshot();
            if this
                .update(cx, |view, cx| update(view, &snapshot, cx))
                .is_err()
            {
                break;
            }
            if runtime_probe::enabled() {
                runtime_probe::notify();
            }
        }
    })
}

pub(crate) async fn wait_for_supervisor_terminal(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
) -> bool {
    loop {
        if !supervisor_is_active(supervisor) {
            return true;
        }
        if !subscription.changed().await {
            return !supervisor_is_active(supervisor);
        }
    }
}

async fn wait_for_owned_jobs_with_deadline(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
    jobs: &native_event_job::NativeEventJobManager,
    executor: &BackgroundExecutor,
    timeout: Duration,
) -> bool {
    let mut terminal = Box::pin(wait_for_supervisor_terminal(supervisor, subscription));
    let mut job_subscription = jobs.subscribe();
    let mut job_terminal = Box::pin(async {
        while jobs.snapshot().status.is_active() {
            if !job_subscription.changed().await {
                return !jobs.snapshot().status.is_active();
            }
        }
        true
    });
    let mut timer = Box::pin(executor.timer(timeout));
    let mut capture_stopped = false;
    let mut job_stopped = false;
    poll_fn(|cx| {
        if !capture_stopped && let Poll::Ready(stopped) = terminal.as_mut().poll(cx) {
            if !stopped {
                return Poll::Ready(false);
            }
            capture_stopped = true;
        }
        if !job_stopped && let Poll::Ready(stopped) = job_terminal.as_mut().poll(cx) {
            if !stopped {
                return Poll::Ready(false);
            }
            job_stopped = true;
        }
        if capture_stopped && job_stopped {
            return Poll::Ready(true);
        }
        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(
                !supervisor_is_active(supervisor) && !jobs.snapshot().status.is_active(),
            );
        }
        Poll::Pending
    })
    .await
}

fn begin_close_when_stopped(
    supervisor: Supervisor,
    native_jobs: native_event_job::NativeEventJobManager,
    close_state: &std::rc::Rc<std::cell::RefCell<CloseWaitState>>,
    window: &mut Window,
    cx: &mut App,
    quit: bool,
    timeout: Duration,
) {
    if !supervisor_is_active(&supervisor) && !native_jobs.snapshot().status.is_active() {
        if quit {
            cx.quit();
        } else {
            window.remove_window();
        }
        return;
    }
    let subscription = supervisor.subscribe();
    {
        let mut state = close_state.borrow_mut();
        if state.pending {
            state.quit |= quit;
            return;
        }
        state.pending = true;
        state.quit = quit;
        state.subscription = Some(subscription.clone());
    }
    supervisor.stop();
    let _ = native_jobs.cancel();
    let executor = cx.background_executor().clone();
    let close_state_weak = std::rc::Rc::downgrade(close_state);
    let task = window.spawn(cx, async move |cx| {
        let terminal = wait_for_owned_jobs_with_deadline(
            &supervisor,
            &subscription,
            &native_jobs,
            &executor,
            timeout,
        )
        .await;
        let quit = close_state_weak
            .upgrade()
            .map(|state| {
                let mut state = state.borrow_mut();
                state.pending = false;
                state.subscription = None;
                state.quit
            })
            .unwrap_or(quit);
        if terminal {
            let _ = cx.update(|window, app| {
                if quit {
                    app.quit();
                } else {
                    window.remove_window();
                }
            });
        }
    });
    close_state.borrow_mut().task = Some(task);
}

struct SettingsShell {
    settings: Entity<settings::SettingsWindow>,
    supervisor: Supervisor,
    camera_controls_handle: CameraControlsHandle,
    _bounds_subscription: Option<Subscription>,
}

impl SettingsShell {
    fn apply(
        &mut self,
        accumulation: Option<u32>,
        fit: Option<bool>,
        output: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.settings
            .update(cx, |settings, cx| {
                settings.apply(accumulation, fit, output, None, cx)
            })
            .map_err(|error| error.to_string())
    }

    fn open_camera_controls(&mut self, cx: &mut App) {
        open_camera_controls(self.supervisor.clone(), &self.camera_controls_handle, cx);
    }
}

fn open_camera_controls(
    supervisor: Supervisor,
    camera_controls_handle: &CameraControlsHandle,
    cx: &mut App,
) {
    let existing = *camera_controls_handle.borrow();
    if let Some(handle) = existing {
        if handle.read(cx).is_ok() {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
    }
    match device_controls_ui::open_window(supervisor, cx) {
        Ok(handle) => *camera_controls_handle.borrow_mut() = Some(handle),
        Err(error) => eprintln!("Could not open camera controls: {error}"),
    }
}

impl Render for SettingsShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self._bounds_subscription.is_none() && runtime_probe::enabled() {
            self._bounds_subscription = Some(cx.observe_window_bounds(_window, |_, _, cx| {
                runtime_probe::notify();
                cx.notify();
            }));
        }
        let p = ui_design::Palette::for_appearance(_window.appearance());
        div()
            .id("settings-shell")
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .bg(rgb(p.background))
            .text_color(rgb(p.text))
            .child(
                div()
                    .id("settings-camera-controls")
                    .min_h(px(40.))
                    .px_3()
                    .py_2()
                    .border_1()
                    .border_color(rgb(p.border))
                    .rounded_md()
                    .bg(rgb(p.inset))
                    .cursor_pointer()
                    .child("Camera controls")
                    .on_click(cx.listener(|this, _, _, cx| this.open_camera_controls(cx))),
            )
            .child(self.settings.clone())
    }
}

impl PreviewRendererErrors {
    fn message(&self) -> Option<String> {
        match (&self.paint, &self.release) {
            (Some(paint), Some(release)) => Some(format!(
                "Preview paint failed: {paint}; texture cleanup failed: {release}"
            )),
            (Some(paint), None) => Some(format!("Preview paint failed: {paint}")),
            (None, Some(release)) => Some(format!("Preview texture cleanup failed: {release}")),
            (None, None) => None,
        }
    }
}

fn schedule_preview_retirement(
    window: &mut Window,
    view_id: EntityId,
    textures: std::rc::Rc<std::cell::RefCell<preview_texture::PreviewTextureKeeper>>,
    errors: std::rc::Rc<std::cell::RefCell<PreviewRendererErrors>>,
) {
    let Some(retired) = textures.borrow_mut().schedule_retirement() else {
        return;
    };
    window.on_next_frame(move |window, cx| {
        let result = window.drop_image(retired.image.clone());
        textures
            .borrow_mut()
            .complete_retirement(&retired, result.is_ok());
        match result {
            Ok(()) => errors.borrow_mut().release = None,
            Err(error) => errors.borrow_mut().release = Some(error.to_string()),
        }
        cx.notify(view_id);
    });
}

impl CaptureWindow {
    fn activate_connection(&mut self, cx: &mut Context<Self>) {
        if supervisor_is_active(&self.supervisor) {
            self.show_camera_controls(cx);
        } else {
            self.retry_camera(cx);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if supervisor_is_active(&self.supervisor) {
            return;
        }
        self.status = if self.device_available {
            "Camera was previously connected. Use Connect camera to start a new preview."
        } else {
            "Camera availability is unknown until you choose Connect camera."
        }
        .into();
        cx.notify();
    }

    fn choose_output(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.supervisor.snapshot().phase,
            Phase::Starting | Phase::Running | Phase::Stopping
        ) {
            return;
        }
        self.status = "Choose a recording folder…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { Command::new("/usr/bin/osascript").args(["-e", r#"POSIX path of (choose folder with prompt "Choose recording destination")"#]).output() }).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(output) if output.status.success() => {
                        let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
                        if let Ok(mut prefs) = this.preferences.lock() { prefs.output_dir = path; } else { this.status = "Settings are busy.".into(); cx.notify(); return; }
                        this.status = "Saving output destination…".into();
                        let shared = this.preferences.clone();
                        cx.spawn(async move |this, cx| {
                            let result = cx.background_executor().spawn(async move { settings::Settings::save_shared(&shared) }).await;
                            let _ = this.update(cx, |this, cx| { this.status = match result { Ok(()) => "Output destination updated and saved.".into(), Err(error) => format!("Destination selected, but settings could not be saved: {error}") }; cx.notify(); });
                        }).detach();
                    }
                    Ok(_) => this.status = "Folder selection cancelled or unavailable.".into(),
                    Err(error) => this.status = format!("Folder chooser failed: {error}"),
                }
                cx.notify();
            });
        }).detach();
    }

    fn observe_settings(
        &mut self,
        settings: &Entity<settings::SettingsWindow>,
        cx: &mut Context<Self>,
    ) {
        self.settings_subscription = Some(cx.subscribe(
            settings,
            |this, _, _: &settings::SettingsChanged, cx| {
                let snapshot = this.supervisor.snapshot();
                this.sync_replay_panel(&snapshot, cx);
                cx.notify();
            },
        ));
    }

    fn show_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.settings_handle {
            if handle.read(cx).is_ok() {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
                if runtime_probe::enabled() {
                    runtime_probe::notify();
                }
                return;
            }
        }
        let shared = self.preferences.clone();
        let recovery = self
            .settings_recovery_path
            .clone()
            .zip(self.settings_load_warning.clone());
        let supervisor = self.supervisor.clone();
        let camera_controls_handle = self.camera_controls_handle.clone();
        let settings_bounds = Bounds::centered(None, size(px(520.), px(580.)), cx);
        if let Ok(handle) = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(settings_bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Settings".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let settings =
                    cx.new(|cx| settings::SettingsWindow::new(shared, recovery, window, cx));
                cx.new(|_| SettingsShell {
                    settings,
                    supervisor,
                    camera_controls_handle,
                    _bounds_subscription: None,
                })
            },
        ) {
            if let Ok(shell) = handle.read(cx) {
                let settings = shell.settings.clone();
                self.observe_settings(&settings, cx);
            }
            self.settings_handle = Some(handle);
            if runtime_probe::enabled() {
                runtime_probe::notify();
            }
        }
    }

    fn show_camera_controls(&mut self, cx: &mut App) {
        open_camera_controls(self.supervisor.clone(), &self.camera_controls_handle, cx);
    }

    fn fit_preview(&mut self, cx: &mut Context<Self>) {
        if let Ok(mut preferences) = self.preferences.lock() {
            preferences.fit_to_window = true;
        }
        let shared = self.preferences.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { settings::Settings::save_shared(&shared) })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |this, cx| {
                    this.status = error;
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn output_folder(&mut self, cx: &mut Context<Self>) {
        let folder = match self.preferences.lock() {
            Ok(preferences) => preferences.output_dir.clone(),
            Err(_) => {
                self.status = "Settings are unavailable; the output folder cannot open.".into();
                cx.notify();
                return;
            }
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { output_folder::open(folder) })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |this, cx| {
                    this.status = error;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn copy_diagnostics(&self, cx: &mut App) {
        let s = self.supervisor.snapshot();
        let clusters = s.diagnostics.as_ref().map(|d| format!(
            "Acquisition: {} events, positive {}, negative {}, rate {} Hz, backlog {}, dropped {}, delivery {} ms.\nRecording: {:?}, {} bytes, {} events, {} triggers, finalized {}, error {}.\nPreview: frame {}, {} fps, {} ms accumulation, paused {}, skipped {}, processing {} ms.\nVisualization: {:?}, sampled {}, skipped {}, queue {} bytes, error {}.\n",
            display(d.acquisition.total_events), display(d.acquisition.positive_events), display(d.acquisition.negative_events), display(d.acquisition.total_rate_hz), display(d.acquisition.backlog), display(d.acquisition.dropped_packets), display(d.acquisition.delivery_latency_ms),
            d.recording.phase, display(d.recording.bytes_written), display(d.recording.events_written), display(d.recording.triggers_written), d.recording.finalized, d.recording.error.as_deref().unwrap_or("Unavailable"),
            display(d.preview.sequence), display(d.preview.fps), display(d.preview.accumulation_ms), d.preview.paused, display(d.preview.skipped_batches), display(d.preview.processing_ms),
            d.visualization.phase, display(d.visualization.sampled_events), display(d.visualization.skipped_batches), display(d.visualization.queue_bytes), d.visualization.error.as_deref().unwrap_or("Unavailable")
        )).unwrap_or_else(|| "Acquisition diagnostics: Unavailable.\nRecording diagnostics: Unavailable.\nPreview diagnostics: Unavailable.\nVisualization diagnostics: Unavailable.\n".into());
        let text = format!(
            "Source: {}\nPhase: {:?}\nOutput: {} bytes\nStatus: {}\n{}",
            self.source.label(),
            s.phase,
            s.output_bytes,
            s.message,
            clusters
        );
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn close_when_stopped(&mut self, window: &mut Window, cx: &mut App, quit: bool) {
        begin_close_when_stopped(
            self.supervisor.clone(),
            self.replay_analysis.read(cx).native_jobs(),
            &self.close_state,
            window,
            cx,
            quit,
            Duration::from_secs(8),
        );
    }

    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        let Some(paused) = self.command_state.preview_paused() else {
            self.status = "Preview state is unknown; waiting for worker diagnostics.".into();
            cx.notify();
            return;
        };
        if self.command_state.preview_pending() {
            return;
        }
        let target = !paused;
        let command = if target {
            capture_protocol::UiCommand::PausePreview
        } else {
            capture_protocol::UiCommand::ResumePreview
        };
        match self.supervisor.command(command, String::new(), 0) {
            Ok(()) => self.command_state.request_preview(target),
            Err(error) => self.command_state.reject_preview(&error),
        }
        cx.notify();
    }

    fn toggle_telemetry_details(&mut self, cx: &mut Context<Self>) {
        self.show_telemetry_details = !self.show_telemetry_details;
        cx.notify();
    }

    fn toggle_error_details(&mut self, cx: &mut Context<Self>) {
        self.show_error_details = !self.show_error_details;
        cx.notify();
    }

    fn retry_camera(&mut self, cx: &mut Context<Self>) {
        self.show_error_details = false;
        self.begin(Source::Camera, None, cx);
    }

    fn copy_session_error_details(&self, cx: &mut App) {
        let snapshot = self.supervisor.snapshot();
        if let Some(diagnostic) =
            session_diagnostics::SessionDiagnostic::primary(&snapshot.session_errors)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(diagnostic.copy_text()));
        }
    }

    fn start_recording(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.supervisor.snapshot().phase, Phase::Running)
            || !self.command_state.recording_can_start()
        {
            self.status = "Recording state is unavailable or already active.".into();
            cx.notify();
            return;
        }
        let prefs = self
            .preferences
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default();
        let output = recording_policy::session_stem(
            &prefs.output_dir,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        )
        .with_extension("mcap");
        let output_path = output.display().to_string();
        match self.supervisor.command(
            capture_protocol::UiCommand::StartRecording,
            output_path.clone(),
            prefs.accumulation_ms,
        ) {
            Ok(()) => {
                self.output_path = output;
                self.command_state.request_recording_start(output_path);
            }
            Err(error) => self.command_state.reject_recording(&error),
        }
        cx.notify();
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        if self.command_state.recording_phase()
            != Some(capture_protocol::wire::RecordingPhase::Recording)
            || self.command_state.recording_pending()
        {
            return;
        }
        let Some(path) = self.command_state.recording_path().map(str::to_owned) else {
            self.command_state
                .reject_recording("current recording path is unavailable");
            cx.notify();
            return;
        };
        match self
            .supervisor
            .command(capture_protocol::UiCommand::StopRecording, String::new(), 0)
        {
            Ok(()) => self.command_state.request_recording_stop(path),
            Err(error) => self.command_state.reject_recording(&error),
        }
        cx.notify();
    }

    fn toggle_rerun(&mut self, cx: &mut Context<Self>) {
        let Some((command, target)) = self.command_state.rerun_command_target() else {
            return;
        };
        match self.supervisor.command(command, String::new(), 0) {
            Ok(()) => self.command_state.request_rerun(target),
            Err(error) => self.command_state.reject_rerun(&error),
        }
        cx.notify();
    }

    fn source_label(&self) -> &'static str {
        self.selected_source.label()
    }

    fn select_source(&mut self, source: Source, cx: &mut Context<Self>) {
        let phase = self.supervisor.snapshot().phase;
        let Some(source) = session_source_choice(source, &phase) else {
            return;
        };
        self.selected_source = source;
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        cx.notify();
    }

    fn activate_primary(&mut self, cx: &mut Context<Self>) {
        match self.supervisor.snapshot().phase {
            Phase::Starting | Phase::Running => self.stop(cx),
            Phase::Stopping => {}
            _ if self.selected_source == Source::Camera => self.start_camera(cx),
            _ if self.selected_source == Source::Replay => self.open_recording(cx),
            _ => self.start_demo(cx),
        }
    }

    fn start_demo(&mut self, cx: &mut Context<Self>) {
        self.begin(Source::Synthetic, None, cx);
    }

    fn start_camera(&mut self, cx: &mut Context<Self>) {
        if supervisor_is_active(&self.supervisor) {
            return;
        }
        self.begin(Source::Camera, None, cx);
    }

    fn receive_replay_drop(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        if supervisor_is_active(&self.supervisor)
            || self.command_state.recording_active() == Some(true)
        {
            self.status =
                "Stop the active session or recording before replaying another file.".into();
            cx.notify();
            return;
        }
        let paths = paths.paths().to_vec();
        self.status = "Checking the selected MCAP recording…".into();
        self.select_replay(cx, move || {
            Ok(
                match replay_selection::ReplayRequest::from_external_paths(&paths) {
                    Ok(request) => replay_selection::PickerOutcome::Selected(request),
                    Err(error) => replay_selection::PickerOutcome::Rejected(error),
                },
            )
        });
    }

    fn finish_replay_selection(
        &mut self,
        generation: u64,
        result: Result<replay_selection::PickerOutcome, String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.replay_selection_generation || self.close_state.borrow().pending {
            return;
        }
        match result {
            Ok(replay_selection::PickerOutcome::Selected(request)) => {
                self.begin_validated(Source::Replay, Some(request), cx)
            }
            Ok(replay_selection::PickerOutcome::Cancelled) => {
                self.status = "Replay file selection cancelled.".into();
            }
            Ok(replay_selection::PickerOutcome::Rejected(error)) => self.status = error.to_string(),
            Ok(replay_selection::PickerOutcome::Failed(error)) | Err(error) => {
                self.status = format!("Replay file selection failed: {error}");
            }
        }
        cx.notify();
    }

    fn select_replay(
        &mut self,
        cx: &mut Context<Self>,
        operation: impl FnOnce() -> Result<replay_selection::PickerOutcome, String> + Send + 'static,
    ) {
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        let generation = self.replay_selection_generation;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { operation() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_replay_selection(generation, result, cx)
            });
        })
        .detach();
    }

    fn open_recording(&mut self, cx: &mut Context<Self>) {
        if supervisor_is_active(&self.supervisor)
            || self.command_state.recording_active() == Some(true)
        {
            self.status =
                "Stop the active session or recording before opening a replay file.".into();
            cx.notify();
            return;
        }
        let output_directory = match self.preferences.lock() {
            Ok(preferences) => preferences.output_dir.clone(),
            Err(_) => {
                self.status = "Settings are busy; the replay file picker cannot open.".into();
                cx.notify();
                return;
            }
        };
        self.status = "Choose an MCAP recording…".into();
        self.select_replay(cx, move || {
            let picker = replay_selection::ReplayPicker::new(output_directory)
                .map_err(|error| format!("Replay destination is unavailable: {error}"))?;
            picker.choose().map_err(|error| error.to_string())
        });
    }

    fn sync_replay_panel(&mut self, snapshot: &Snapshot, cx: &mut Context<Self>) {
        let export_directory = match self.preferences.lock() {
            Ok(settings) => settings.output_dir.clone(),
            Err(_) => {
                self.status =
                    "Settings are unavailable; replay export destination cannot be updated.".into();
                cx.notify();
                return;
            }
        };
        let host = replay_analysis_ui::ReplayHostContext {
            source: self.source,
            live_session_active: self.source != Source::Replay
                && matches!(
                    snapshot.phase,
                    Phase::Starting | Phase::Running | Phase::Stopping
                ),
            live_recording_active: self.command_state.recording_active() == Some(true),
            recording_active: self.command_state.recording_active() != Some(false),
            replay_session_active: self.source == Source::Replay
                && matches!(snapshot.phase, Phase::Starting | Phase::Running),
            source_generation: snapshot
                .replay_analysis_ready
                .as_ref()
                .map(|ready| ready.generation.0),
            replay_analysis_error: replay_analysis_failure(self.source, snapshot),
            export_directory,
        };
        let panel = self.replay_analysis.clone();
        let supervisor = self.supervisor.clone();
        let replay_path = self.replay_path.clone();
        let _ = panel.update(cx, |panel, cx| {
            panel.set_supervisor(supervisor.clone());
            panel.set_native_source_path(replay_path.clone(), cx);
            panel.set_host_context(host, cx);
            if let Some(ready) = snapshot.replay_analysis_ready.as_ref() {
                if panel.connected_generation() != Some(ready.generation) {
                    let _ = panel.accept_timeline_for_source(
                        ready.generation.0,
                        ready.generation,
                        ready.snapshot.clone(),
                        cx,
                    );
                }
            }
            for event in supervisor.take_replay_analysis_events() {
                match event {
                    process_supervisor::ReplayAnalysisEvent::Progress(progress) => {
                        panel.receive_progress(progress, cx);
                    }
                    process_supervisor::ReplayAnalysisEvent::Result(result) => {
                        panel.receive_result_with_preview(
                            result,
                            snapshot.frame.as_ref().map(|frame| frame.sequence),
                            cx,
                        );
                    }
                }
            }
            panel.dispatch_requests(&supervisor, cx);
        });
    }

    fn begin(&mut self, source: Source, input: Option<PathBuf>, cx: &mut Context<Self>) {
        let replay = match (source, input) {
            (Source::Replay, Some(path)) => {
                self.receive_replay_drop(&ExternalPaths(vec![path].into()), cx);
                return;
            }
            (Source::Replay, None) => {
                self.status = "Replay requires a validated MCAP recording.".into();
                cx.notify();
                return;
            }
            (_, Some(_)) => {
                self.status = "A replay file cannot be used for a live capture source.".into();
                cx.notify();
                return;
            }
            (_, None) => None,
        };
        self.begin_validated(source, replay, cx);
    }

    fn begin_validated(
        &mut self,
        source: Source,
        replay: Option<replay_selection::ReplayRequest>,
        cx: &mut Context<Self>,
    ) {
        if supervisor_is_active(&self.supervisor)
            || self.command_state.recording_active() == Some(true)
        {
            self.status =
                "An active capture or recording must stop before changing sources.".into();
            cx.notify();
            return;
        }
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        let replay_path = match (source, replay) {
            (Source::Replay, Some(request)) => Some(request.path().to_path_buf()),
            (Source::Replay, None) => {
                self.status = "Replay requires a validated MCAP recording.".into();
                cx.notify();
                return;
            }
            (_, Some(_)) => {
                self.status = "A replay file cannot be used for a live capture source.".into();
                cx.notify();
                return;
            }
            (_, None) => None,
        };
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let prefs = self
            .preferences
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default();
        let output = if source != Source::Replay {
            recording_policy::session_stem(&prefs.output_dir, stamp).with_extension("mcap")
        } else {
            PathBuf::new()
        };
        let mut args = Vec::new();
        match source {
            Source::Camera => args.extend([
                "camera".into(),
                "--accumulation-ms".into(),
                prefs.accumulation_ms.to_string(),
            ]),
            Source::Synthetic => args.extend([
                "-I".into(),
                "-B".into(),
                backend_paths::resource("capture_worker.py")
                    .display()
                    .to_string(),
                "synthetic".into(),
                "--duration".into(),
                "3600".into(),
                "--accumulation-ms".into(),
                prefs.accumulation_ms.to_string(),
            ]),
            Source::Replay => {
                let Some(path) = replay_path.as_ref() else {
                    self.status = "Replay requires a validated MCAP recording.".into();
                    cx.notify();
                    return;
                };
                args.extend(replay_worker_arguments(
                    path,
                    &backend_paths::resource("capture_worker.py"),
                    prefs.accumulation_ms,
                ));
            }
        }
        let launch = Launch {
            program: backend_paths::program_for(source),
            args,
            output: PathBuf::new(),
            telemetry: true,
        };
        match self.supervisor.start_source(launch, Some(source)) {
            Ok(()) => {
                self.command_state.begin_source(source);
                self.output_path = output.clone();
                self.replay_path = replay_path.clone();
                self.source = source;
                self.selected_source = source;
                self.frozen_frame = None;
                self.status = if source == Source::Replay {
                    format!(
                        "Replaying {}",
                        replay_path.as_ref().map_or_else(
                            || "unavailable".to_owned(),
                            |path| path.display().to_string(),
                        )
                    )
                } else {
                    format!(
                        "Starting {} preview only; no recording file is open.",
                        source.label()
                    )
                };
            }
            Err(error) => self.status = format!("Could not start {}: {error}", source.label()),
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.supervisor.snapshot().phase,
            Phase::Starting | Phase::Running
        ) {
            self.supervisor.stop();
            self.status = if self.source == Source::Replay {
                "Stopping replay…".into()
            } else {
                "Stopping and flushing output…".into()
            };
            cx.notify();
        }
    }
}

impl Drop for CaptureWindow {
    fn drop(&mut self) {
        let supervisor = self.supervisor.clone();
        if matches!(
            supervisor.snapshot().phase,
            Phase::Starting | Phase::Running | Phase::Stopping
        ) {
            supervisor.stop();
            // The supervisor worker owns bounded flush/kill/reap. Never wait on the UI thread.
        }
    }
}

impl Render for CaptureWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view_id = cx.entity_id();
        if !self.show_event_view {
            self.preview_textures.borrow_mut().record_painted(None);
            schedule_preview_retirement(
                window,
                view_id,
                self.preview_textures.clone(),
                self.preview_errors.clone(),
            );
        }
        let p = ui_design::Palette::for_appearance(window.appearance());
        let viewport = window.viewport_size();
        let viewport_width: f32 = viewport.width.into();
        let viewport_height: f32 = viewport.height.into();
        let layout = ui_design::capture_layout(viewport_width, viewport_height);
        let s = self.supervisor.snapshot();
        let active = matches!(s.phase, Phase::Starting | Phase::Running | Phase::Stopping);
        let preferences = self
            .preferences
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default();
        cx.set_menus(app_menu::menus(
            active,
            self.device_available,
            self.command_state.preview_paused() == Some(true),
            self.full_screen,
        ));
        let phase = ui_design::phase_label(self.source, &s.phase);
        let connection = ui_design::CameraConnectionState::from_snapshot(&s);
        let connection_color = connection.color(p);
        let primary_label = ui_design::primary_action_label(
            self.selected_source,
            matches!(s.phase, Phase::Starting | Phase::Running),
            s.phase == Phase::Stopping,
        );
        let primary_enabled = ui_design::primary_action_enabled(
            self.selected_source == Source::Camera,
            self.device_available || self.selected_source == Source::Camera,
            active,
            s.phase == Phase::Stopping,
        );
        let status_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Prophesee Capture"),
            )
            .when(self.selected_source == Source::Camera, |row| {
                row.child(
                    button(
                        "camera-connection",
                        connection.label(),
                        p,
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.activate_connection(cx);
                        }),
                        !matches!(s.phase, Phase::Starting | Phase::Stopping),
                    )
                    .track_focus(
                        &self
                            .connection_focus_handle
                            .clone()
                            .tab_stop(!matches!(s.phase, Phase::Starting | Phase::Stopping)),
                    )
                    .role(Role::Button)
                    .aria_description(connection.description())
                    .text_color(rgb(connection_color))
                    .border_color(rgb(connection_color))
                    .on_key_down(cx.listener(
                        |this, event: &KeyDownEvent, _, cx| {
                            if !event.is_held
                                && matches!(event.keystroke.key.as_str(), "enter" | "space")
                                && !matches!(
                                    this.supervisor.snapshot().phase,
                                    Phase::Starting | Phase::Stopping
                                )
                            {
                                this.activate_connection(cx);
                                cx.stop_propagation();
                            }
                        },
                    )),
                )
            })
            .when(self.selected_source != Source::Camera, |row| {
                row.child(div().text_color(rgb(p.secondary)).child(format!(
                    "{} · {}",
                    self.source_label(),
                    phase
                )))
            });
        let compact_toolbar = viewport_width < ui_design::MIN_SINGLE_ROW_TOOLBAR_WIDTH;
        let camera_choice = observe_layout(
            source_choice(
                "source-camera",
                "Camera",
                p,
                self.selected_source == Source::Camera,
                !active,
                cx.listener(|this, _, _, cx| this.select_source(Source::Camera, cx)),
            ),
            "source-camera",
            self.layout_observations.clone(),
        );
        let synthetic_choice = observe_layout(
            source_choice(
                "source-synthetic",
                "Synthetic demo",
                p,
                self.selected_source == Source::Synthetic,
                !active,
                cx.listener(|this, _, _, cx| this.select_source(Source::Synthetic, cx)),
            ),
            "source-synthetic",
            self.layout_observations.clone(),
        );
        let camera_controls = observe_layout(
            button(
                "camera-controls",
                "Camera controls",
                p,
                false,
                cx.listener(|this, _, _, cx| this.show_camera_controls(cx)),
                true,
            ),
            "camera-controls",
            self.layout_observations.clone(),
        );
        let primary_capture = observe_layout(
            button(
                "primary-capture",
                if self.selected_source == Source::Camera && !active {
                    "Connect camera"
                } else {
                    primary_label
                },
                p,
                true,
                cx.listener(|this, _, _, cx| this.activate_primary(cx)),
                primary_enabled,
            ),
            "primary-capture",
            self.layout_observations.clone(),
        );
        let record_toggle = observe_layout(
            button(
                "record-toggle",
                self.command_state.recording_label(),
                p,
                true,
                cx.listener(|this, _, _, cx| {
                    if this.command_state.recording_can_stop() {
                        this.stop_recording(cx)
                    } else if this.command_state.recording_can_start() {
                        this.start_recording(cx)
                    }
                }),
                matches!(s.phase, Phase::Running)
                    && self.source != Source::Replay
                    && (self.command_state.recording_can_start()
                        || self.command_state.recording_can_stop()),
            ),
            "record-toggle",
            self.layout_observations.clone(),
        );
        let rerun_toggle = observe_layout(
            button(
                "rerun-toggle",
                self.command_state.rerun_label(),
                p,
                false,
                cx.listener(|this, _, _, cx| this.toggle_rerun(cx)),
                matches!(s.phase, Phase::Running) && self.command_state.rerun_action_available(),
            ),
            "rerun-toggle",
            self.layout_observations.clone(),
        );
        let toolbar_actions = if self.source == Source::Replay {
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(primary_capture)
        } else if compact_toolbar {
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(camera_choice)
                        .child(synthetic_choice)
                        .child(camera_controls),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_nowrap()
                        .items_stretch()
                        .gap_1()
                        .child(primary_capture.flex_1().min_w_0())
                        .child(record_toggle.flex_1().min_w_0())
                        .child(rerun_toggle.flex_1().min_w_0()),
                )
        } else {
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(camera_choice)
                .child(synthetic_choice)
                .child(camera_controls)
                .child(primary_capture)
                .child(record_toggle)
                .child(rerun_toggle)
        };
        let top_bar = div()
            .id("capture-toolbar")
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .rounded_lg()
            .child(status_row)
            .child(toolbar_actions)
            .when(compact_toolbar, |bar| bar.gap_1().py_2())
            .when_some(self.layout_observations.clone(), |bar, observations| {
                bar.child(layout_marker("capture-toolbar", observations))
            });

        let setup = card(card_title("Setup"), p)
            .child(div().text_color(rgb(p.secondary)).child("DEVICE"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(
                        if connection == ui_design::CameraConnectionState::Connected {
                            self.device.clone()
                        } else {
                            connection.description().to_owned()
                        },
                    ))
                    .child(observe_layout(
                        button(
                            "refresh-devices",
                            "Connection info",
                            p,
                            false,
                            cx.listener(|this, _, _, cx| this.refresh(cx)),
                            !active,
                        ),
                        "refresh-devices",
                        self.layout_observations.clone(),
                    )),
            )
            .child(
                div()
                    .mt_1()
                    .text_color(rgb(p.secondary))
                    .child("DESTINATION"),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .child(preferences.output_dir.display().to_string()),
            )
            .child(button(
                "choose-folder",
                "Change destination…",
                p,
                false,
                cx.listener(|this, _, _, cx| this.choose_output(cx)),
                !active,
            ))
            .child(button(
                "open-recording",
                "Open recording for replay…",
                p,
                false,
                cx.listener(|this, _, _, cx| this.open_recording(cx)),
                !active,
            ))
            .child(div().text_color(rgb(p.secondary)).child(
                "Camera requires a connected EVK4 or EVK3 HD. Synthetic demo is labeled test data.",
            ));

        let preview_frame = if !active || !self.show_event_view {
            None
        } else if self.command_state.preview_paused() == Some(true) {
            self.frozen_frame.clone()
        } else {
            s.frame.clone()
        };
        if active && self.command_state.preview_paused() != Some(true) && s.frame.is_some() {
            self.frozen_frame = s.frame.clone();
        }
        let paint_evidence = self.paint_evidence.clone();
        let telemetry = self.telemetry.clone();
        let replay_analysis = self.replay_analysis.clone();
        let preview_source = self.source;
        let preview_textures = self.preview_textures.clone();
        let preview_errors = self.preview_errors.clone();
        let canvas_frame = preview_frame.clone();
        let preview_height = layout.preview_height;
        let preview_legend = div()
            .flex()
            .flex_wrap()
            .gap_4()
            .text_color(rgb(p.secondary))
            .child("Positive · amber")
            .child("Negative · cyan")
            .when(preview_frame.is_some() && !layout.compact_preview, |row| {
                row.child(div().child(format!(
                    "Preview {}×{}",
                    preview_frame.as_ref().unwrap().width,
                    preview_frame.as_ref().unwrap().height
                )))
            });
        let preview_title = if self.source == Source::Replay {
            div()
        } else if layout.compact_preview {
            card_title("Event preview")
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .text_size(px(ui_design::METRIC_FONT_SIZE))
                        .line_height(px(20.))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(rgb(p.secondary))
                        .child("Positive · amber")
                        .child("Negative · cyan"),
                )
        } else {
            card_title("Event preview")
        };
        let preview = card(preview_title, p)
            .when(layout.compact_preview, |preview| preview.py_2().gap_2())
            .when(self.source == Source::Replay, |preview| {
                preview.p_2().gap_1().flex_1().min_h_0()
            })
            .when(self.source == Source::Replay, |preview| {
                preview.child(replay_panel_slot(
                    self.replay_analysis.clone(),
                    self.layout_observations.clone(),
                ))
            })
            .when(self.source != Source::Replay, |preview| {
                preview.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().text_color(rgb(p.secondary)).child(
                            if let Some(frame) = canvas_frame.as_ref() {
                                format!("{}×{} sensor", frame.sensor_width, frame.sensor_height)
                            } else if s.phase == Phase::Error {
                                "Preview unavailable. See session status.".to_string()
                            } else if !active {
                                "Select a source to start preview.".to_string()
                            } else {
                                "Waiting for events…".to_string()
                            },
                        ))
                        .when(self.source != Source::Replay, |row| {
                            row.child(button(
                                "toggle-preview",
                                self.command_state.preview_label(),
                                p,
                                false,
                                cx.listener(|this, _, _, cx| this.toggle_preview(cx)),
                                matches!(s.phase, Phase::Running)
                                    && self.command_state.preview_action_available(),
                            ))
                        })
                        .child(button(
                            "fit-preview",
                            "Fit",
                            p,
                            false,
                            cx.listener(|this, _, _, cx| this.fit_preview(cx)),
                            !preferences.fit_to_window,
                        )),
                )
            })
            .child(
                div()
                    .id("event-image")
                    .h(px(preview_height))
                    .when(self.source == Source::Replay, |image| {
                        image.flex_1().min_h(px(ui_design::MIN_PREVIEW_HEIGHT))
                    })
                    .w_full()
                    .bg(rgb(p.inset))
                    .rounded_md()
                    .child(
                        canvas(
                            move |_, _, _| {},
                            move |bounds, _, window, cx| {
                                let target = preview_textures
                                    .borrow()
                                    .target_for_paint(canvas_frame.as_ref());
                                let Some(frame) = target else {
                                    preview_textures.borrow_mut().record_painted(None);
                                    schedule_preview_retirement(
                                        window,
                                        view_id,
                                        preview_textures.clone(),
                                        preview_errors.clone(),
                                    );
                                    return;
                                };
                                let rect = if preferences.fit_to_window {
                                    event_view::aspect_fit(
                                        frame.width,
                                        frame.height,
                                        bounds.size.width.into(),
                                        bounds.size.height.into(),
                                    )
                                } else {
                                    Some(event_view::FitRect {
                                        x: 0.0,
                                        y: 0.0,
                                        width: bounds.size.width.into(),
                                        height: bounds.size.height.into(),
                                    })
                                };
                                if let Some(rect) = rect {
                                    let image_bounds = Bounds::new(
                                        bounds.origin + point(px(rect.x), px(rect.y)),
                                        size(px(rect.width), px(rect.height)),
                                    );
                                    match window.paint_image(
                                        bounds,
                                        image_bounds,
                                        Default::default(),
                                        frame.image.clone(),
                                        0,
                                        false,
                                    ) {
                                        Ok(()) => {
                                            preview_textures
                                                .borrow_mut()
                                                .record_painted(Some(frame.clone()));
                                            let changed = {
                                                let mut errors = preview_errors.borrow_mut();
                                                errors.paint.take().is_some()
                                            };
                                            if changed {
                                                cx.notify(view_id);
                                            }
                                            schedule_preview_retirement(
                                                window,
                                                view_id,
                                                preview_textures.clone(),
                                                preview_errors.clone(),
                                            );
                                            let is_requested =
                                                canvas_frame.as_ref().is_some_and(|requested| {
                                                    std::sync::Arc::ptr_eq(requested, &frame)
                                                });
                                            if is_requested {
                                                let _ = telemetry.update(cx, |panel, cx| {
                                                    panel.observe_painted_frame(
                                                        preview_source,
                                                        frame.sequence,
                                                        cx,
                                                    )
                                                });
                                                let positive = frame
                                                    .pixels
                                                    .iter()
                                                    .filter(|value| **value == 1)
                                                    .count()
                                                    as u64;
                                                let negative = frame
                                                    .pixels
                                                    .iter()
                                                    .filter(|value| **value == 2)
                                                    .count()
                                                    as u64;
                                                paint_evidence.set((
                                                    frame.sequence,
                                                    positive,
                                                    negative,
                                                ));
                                                if preview_source == Source::Replay {
                                                    let _ =
                                                        replay_analysis.update(cx, |panel, cx| {
                                                            panel.preview_frame_painted(
                                                                frame.sequence,
                                                                frame.sensor_clock_us,
                                                                cx,
                                                            )
                                                        });
                                                }
                                                if runtime_probe::enabled() {
                                                    runtime_probe::notify();
                                                }
                                            }
                                        }
                                        Err(error) => {
                                            let message = error.to_string();
                                            let changed = {
                                                let mut errors = preview_errors.borrow_mut();
                                                if errors.paint.as_deref() == Some(message.as_str())
                                                {
                                                    false
                                                } else {
                                                    errors.paint = Some(message);
                                                    true
                                                }
                                            };
                                            if changed {
                                                cx.notify(view_id);
                                            }
                                        }
                                    }
                                }
                            },
                        )
                        .size_full(),
                    )
                    .when_some(self.layout_observations.clone(), |image, observations| {
                        image.child(layout_marker("event-image", observations))
                    }),
            )
            .when(
                !layout.compact_preview && self.source != Source::Replay,
                |preview| preview.child(preview_legend),
            );

        let telemetry_summary_text = self.telemetry.read(cx).compact_summary();
        let telemetry_summary = div()
            .id("telemetry-summary")
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .rounded_md()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(ui_design::METRIC_FONT_FAMILY)
                    .text_size(px(ui_design::METRIC_FONT_SIZE))
                    .line_height(px(20.))
                    .text_color(rgb(p.secondary))
                    .child(telemetry_summary_text),
            )
            .child(observe_layout(
                button(
                    "telemetry-details-toggle",
                    telemetry_details_label(self.show_telemetry_details),
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.toggle_telemetry_details(cx)),
                    true,
                ),
                "telemetry-details-toggle",
                self.layout_observations.clone(),
            ))
            .when_some(self.layout_observations.clone(), |summary, observations| {
                summary.child(layout_marker("telemetry-summary", observations))
            });
        let telemetry_details = div()
            .id("telemetry-details")
            .w_full()
            .min_w_0()
            .child(self.telemetry.clone())
            .when_some(self.layout_observations.clone(), |details, observations| {
                details.child(layout_marker("telemetry-details", observations))
            });
        let preview_error = self.preview_errors.borrow().message();
        let preview_failed = preview_error.is_some();
        let command_message = self.command_state.message().map(str::to_owned);
        let replay_error_presented_in_panel = self.source == Source::Replay
            && replay_analysis_failure(self.source, &s).is_some()
            && !preview_failed
            && !self.command_state.has_error();
        let session_diagnostic = session_diagnostics::SessionDiagnostic::primary(&s.session_errors)
            .cloned()
            .or_else(|| {
                (s.phase == Phase::Error).then(|| {
                    session_diagnostics::SessionDiagnostic::from_terminal(s.source, &s.message)
                })
            });
        let session_message = if let Some(diagnostic) = session_diagnostic {
            let camera_disconnected =
                diagnostic.kind == session_diagnostics::DiagnosticKind::CameraUnavailable;
            let retry_enabled = diagnostic.can_retry_camera() && !active;
            let details_toggle = observe_layout(
                button(
                    "session-error-details-toggle",
                    if self.show_error_details {
                        "Hide details"
                    } else {
                        "Show details"
                    },
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.toggle_error_details(cx)),
                    true,
                )
                .role(Role::Button)
                .aria_expanded(self.show_error_details)
                .track_focus(&self.error_details_focus_handle.clone().tab_stop(true)),
                "session-error-details-toggle",
                self.layout_observations.clone(),
            );
            let copy_button = observe_layout(
                button(
                    "session-error-copy",
                    "Copy details",
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.copy_session_error_details(cx)),
                    true,
                ),
                "session-error-copy",
                self.layout_observations.clone(),
            );
            let retry_button = observe_layout(
                button(
                    "session-error-retry",
                    "Retry camera",
                    p,
                    true,
                    cx.listener(|this, _, _, cx| this.retry_camera(cx)),
                    retry_enabled,
                )
                .track_focus(
                    &self
                        .error_retry_focus_handle
                        .clone()
                        .tab_stop(retry_enabled),
                ),
                "session-error-retry",
                self.layout_observations.clone(),
            );
            let actions = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .when(retry_enabled, |actions| actions.child(retry_button))
                .child(details_toggle)
                .child(copy_button);
            let panel = div()
                .id("session-error-panel")
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .bg(rgb(p.surface))
                .border_1()
                .border_color(rgb(if camera_disconnected {
                    p.warning
                } else {
                    p.danger
                }))
                .rounded_md()
                .text_color(rgb(p.text))
                .child(
                    div()
                        .id("session-error-title")
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(diagnostic.title()),
                )
                .when(!camera_disconnected, |panel| {
                    panel.child(div().id("session-error-cause").child(diagnostic.cause()))
                })
                .child(
                    div()
                        .id("session-error-recovery")
                        .text_color(rgb(p.secondary))
                        .child(diagnostic.recovery()),
                )
                .child(actions)
                .when(self.show_error_details, |panel| {
                    panel.child(
                        div()
                            .id("session-error-details")
                            .w_full()
                            .min_w_0()
                            .max_h(px(120.))
                            .overflow_y_scroll()
                            .font_family(ui_design::METRIC_FONT_FAMILY)
                            .text_size(px(ui_design::METRIC_FONT_SIZE))
                            .line_height(px(18.))
                            .text_color(rgb(p.secondary))
                            .child(diagnostic.display_detail())
                            .when_some(
                                self.layout_observations.clone(),
                                |details, observations| {
                                    details.child(layout_marker(
                                        "session-error-detail-text",
                                        observations,
                                    ))
                                },
                            ),
                    )
                })
                .when_some(self.layout_observations.clone(), |panel, observations| {
                    panel.child(layout_marker("session-error-panel-bounds", observations))
                });
            div()
                .id("session-status")
                .w_full()
                .min_w_0()
                .child(panel)
                .when_some(self.layout_observations.clone(), |status, observations| {
                    status.child(layout_marker("session-status", observations))
                })
        } else {
            div()
                .id("session-status")
                .w_full()
                .min_w_0()
                .text_color(rgb(
                    if s.phase == Phase::Error || preview_failed || self.command_state.has_error() {
                        p.danger
                    } else {
                        p.secondary
                    },
                ))
                .child(preview_error.unwrap_or_else(|| {
                    command_message.unwrap_or_else(|| {
                        if self.status.is_empty() {
                            s.message.clone()
                        } else {
                            self.status.clone()
                        }
                    })
                }))
                .when_some(self.layout_observations.clone(), |status, observations| {
                    status.child(layout_marker("session-status", observations))
                })
        };
        let camera_error = self.source == Source::Camera && s.phase == Phase::Error;
        let mut session_message = Some(session_message);
        let mut details = div()
            .flex()
            .flex_col()
            .gap_3()
            .when(layout.compact_preview, |details| details.gap_2())
            .min_w_0()
            .flex_1()
            .when(self.source == Source::Replay, |details| {
                details.h_full().min_h_0()
            });
        if camera_error && !replay_error_presented_in_panel {
            if let Some(message) = session_message.take() {
                details = details.child(message);
            }
        }
        if self.show_event_view {
            details = details.child(preview);
        }
        if self.source != Source::Replay {
            if let Some(warning) = self.settings_load_warning.clone() {
                details = details.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_color(rgb(p.danger))
                        .child(format!("Preferences warning: {warning}")),
                );
            }
            if !camera_error {
                details = details.child(telemetry_summary);
            }
        }
        if !camera_error && !replay_error_presented_in_panel {
            if let Some(message) = session_message.take() {
                details = details.child(message);
            }
        }
        if self.source != Source::Replay && !camera_error && self.show_telemetry_details {
            details = details.child(telemetry_details);
        }
        let workspace = if self.source == Source::Replay {
            details
        } else if layout.side_panel {
            div().flex().gap_4().items_start().child(details).child(
                div()
                    .w(px(ui_design::SETUP_SIDEBAR_WIDTH))
                    .flex_shrink_0()
                    .child(setup),
            )
        } else {
            div().flex().flex_col().gap_3().child(details).child(setup)
        };
        let workspace_content = div()
            .w_full()
            .p_3()
            .when(self.source == Source::Replay, |content| content.h_full())
            .child(workspace);

        div()
            .id("capture-root")
            .track_focus(&self.focus_handle)
            .tab_group()
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .relative()
            .w(window.viewport_size().width)
            .h(window.viewport_size().height)
            .bg(rgb(p.background))
            .text_color(rgb(p.text))
            .font_family("Helvetica")
            .text_size(px(ui_design::FONT_SIZE))
            .line_height(px(21.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(div().w_full().p_3().pb_0().flex_shrink_0().child(top_bar))
            .child(
                div()
                    .id("capture-body")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_stretch()
                    .overflow_hidden()
                    .gap_4()
                    .child(
                        div()
                            .id("capture-scroll")
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(workspace_content)
                            .when_some(self.layout_observations.clone(), |scroll, observations| {
                                scroll.child(layout_marker("capture-scroll", observations))
                            }),
                    )
                    .when_some(self.layout_observations.clone(), |body, observations| {
                        body.child(layout_marker("capture-body", observations))
                    }),
            )
            .child(
                div()
                    .id("replay-drop-feedback")
                    .absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .left_0()
                    .invisible()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(p.background))
                    .text_color(rgb(p.text))
                    .child(
                        div()
                            .p_6()
                            .border_2()
                            .border_color(rgb(p.accent))
                            .rounded_lg()
                            .bg(rgb(p.surface))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_2()
                            .child("Drop one MCAP recording to replay")
                            .child(div().text_color(rgb(p.secondary)).child(
                                "Directories, multiple files, and other formats are not supported.",
                            )),
                    )
                    .drag_over::<ExternalPaths>(|style, _, _, _| style.visible()),
            )
            .on_drop(
                cx.listener(|this, paths: &ExternalPaths, _, cx| {
                    this.receive_replay_drop(paths, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &app_menu::OpenSettings, _, cx| this.show_settings(cx)),
            )
            .on_action(
                cx.listener(|this, _: &app_menu::OpenRecording, _, cx| this.open_recording(cx)),
            )
            .on_action(cx.listener(|this, _: &app_menu::OpenRerun, _, cx| this.toggle_rerun(cx)))
            .on_action(cx.listener(|this, _: &app_menu::StartCamera, _, cx| this.start_camera(cx)))
            .on_action(cx.listener(|this, _: &app_menu::StartSynthetic, _, cx| this.start_demo(cx)))
            .on_action(cx.listener(|this, _: &app_menu::StopAndSave, _, cx| this.stop(cx)))
            .on_action(
                cx.listener(|this, _: &app_menu::OpenOutputFolder, _, cx| this.output_folder(cx)),
            )
            .on_action(
                cx.listener(|this, _: &app_menu::TogglePreview, _, cx| this.toggle_preview(cx)),
            )
            .on_action(cx.listener(|this, _: &app_menu::ToggleEventView, _, cx| {
                this.show_event_view = !this.show_event_view;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &app_menu::FitPreview, _, cx| this.fit_preview(cx)))
            .on_action(
                cx.listener(|this, _: &app_menu::ToggleFullScreen, window, cx| {
                    window.toggle_fullscreen();
                    this.full_screen = !this.full_screen;
                    cx.notify();
                }),
            )
            .on_action(
                cx.listener(|this, _: &app_menu::CopyDiagnostics, _, cx| this.copy_diagnostics(cx)),
            )
            .on_action(cx.listener(|this, _: &app_menu::CloseWindow, window, cx| {
                this.close_when_stopped(window, cx, false)
            }))
            .on_action(cx.listener(|this, _: &app_menu::QuitApp, window, cx| {
                this.close_when_stopped(window, cx, true)
            }))
            .on_action(cx.listener(|_, _: &app_menu::HideApp, _, cx| cx.hide()))
            .on_action(cx.listener(|_, _: &app_menu::HideOthers, _, cx| cx.hide_other_apps()))
            .on_action(cx.listener(|_, _: &app_menu::ShowAll, _, cx| cx.unhide_other_apps()))
            .on_action(cx.listener(|_, _: &app_menu::About, _, cx| {
                if let Err(error) = app_info::open_about(cx) {
                    eprintln!("Could not open About window: {error}");
                }
            }))
            .when_some(self.layout_observations.clone(), |root, observations| {
                root.child(layout_marker("capture-root", observations))
            })
    }
}

fn display<T: std::fmt::Display>(value: Option<T>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "Unavailable".into())
}

fn telemetry_details_label(showing: bool) -> &'static str {
    if showing {
        "Hide detailed telemetry"
    } else {
        "Show detailed telemetry"
    }
}

fn layout_marker(name: &'static str, observations: LayoutObservations) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, _, _| observations.0.borrow_mut().push((name, bounds)),
    )
    .absolute()
    .top_0()
    .left_0()
    .w_full()
    .h_full()
}

fn replay_panel_slot(
    panel: Entity<replay_analysis_ui::ReplayAnalysisPanel>,
    observations: Option<LayoutObservations>,
) -> Stateful<Div> {
    div()
        .id("replay-analysis-slot")
        .w_full()
        .min_w_0()
        .child(panel)
        .when_some(observations, |slot, observations| {
            slot.child(layout_marker("replay-panel-mount", observations))
        })
}

fn observe_layout(
    element: Stateful<Div>,
    name: &'static str,
    observations: Option<LayoutObservations>,
) -> Stateful<Div> {
    element.when_some(observations, |element, observations| {
        element.relative().child(layout_marker(name, observations))
    })
}

fn card_title(title: &'static str) -> Div {
    div()
        .text_size(px(16.))
        .line_height(px(24.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
}

fn card(title: impl IntoElement, p: ui_design::Palette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .bg(rgb(p.surface))
        .border_1()
        .border_color(rgb(p.border))
        .rounded_lg()
        .child(title)
}

fn source_choice(
    id: &'static str,
    label: &'static str,
    p: ui_design::Palette,
    selected: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    button(id, label, p, selected, click, enabled)
        .role(Role::RadioButton)
        .aria_toggled(if selected {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
}

fn button(
    id: &'static str,
    label: &'static str,
    p: ui_design::Palette,
    primary: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
) -> Stateful<Div> {
    let (background, foreground) = if !enabled {
        (p.disabled, p.disabled_text)
    } else if primary {
        (p.accent, p.on_accent)
    } else {
        (p.surface, p.text)
    };
    div()
        .id(id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(label)
        .focus_visible(|style| {
            style.border_color(rgb(if primary { p.on_accent } else { p.accent }))
        })
        .min_h(px(38.))
        .px_2()
        .py_2()
        .rounded_md()
        .border_2()
        .border_color(rgb(if primary && enabled {
            p.accent
        } else {
            p.control_border
        }))
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .text_size(px(ui_design::FONT_SIZE))
        .line_height(px(21.))
        .font_weight(FontWeight::MEDIUM)
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(p.accent)))
        })
        .child(label)
        .on_click(move |event, window, cx| {
            if enabled {
                click(event, window, cx);
            }
        })
}

#[cfg(test)]
#[path = "source_default_tests.rs"]
mod source_default_tests;

fn main() {
    let settings_path = settings::Settings::file_path();
    let (settings_value, settings_load_warning, settings_recovery_path) =
        match settings::Settings::load_outcome_from(&settings_path) {
            Ok(Some(settings)) => (settings, None, None),
            Ok(None) => (settings::Settings::default(), None, None),
            Err(error) => (
                settings::Settings::default(),
                Some(error.to_string()),
                Some(settings_path),
            ),
        };
    let selected_source = source_from_default(settings_value.default_source);
    let settings = std::sync::Arc::new(std::sync::Mutex::new(settings_value));
    let global_capture =
        std::rc::Rc::new(std::cell::RefCell::new(None::<WindowHandle<CaptureWindow>>));
    let action_capture = global_capture.clone();
    gpui_platform::application().run(move |cx| {
            cx.set_menus(app_menu::menus(false, false, false, false));
            let capture = action_capture.clone();
            cx.on_action(move |_: &app_menu::OpenSettings, cx| {
                if let Some(handle) = *capture.borrow() {
                    let _ = handle.update(cx, |this, _, cx| this.show_settings(cx));
                }
            });
            let capture = action_capture.clone();
            cx.on_action(move |_: &app_menu::QuitApp, cx| {
                if let Some(handle) = *capture.borrow() {
                    let _ = handle.update(cx, |this, window, cx| this.close_when_stopped(window, cx, true));
                } else { cx.quit(); }
            });
            let capture = action_capture.clone();
            cx.on_action(move |_: &app_menu::CloseWindow, cx| {
                if let Some(handle) = *capture.borrow() {
                    let _ = handle.update(cx, |this, window, cx| {
                        let controls = *this.camera_controls_handle.borrow();
                        if let Some(settings) = this.settings_handle.filter(|h| cx.active_window() == Some((*h).into())) {
                            this.settings_handle = None;
                            let _ = settings.update(cx, |_, window, _| window.remove_window());
                            if runtime_probe::enabled() {
                                runtime_probe::notify();
                            }
                        } else if let Some(controls) = controls.filter(|h| cx.active_window() == Some((*h).into())) {
                            this.camera_controls_handle.borrow_mut().take();
                            let _ = controls.update(cx, |_, window, _| window.remove_window());
                        } else {
                            this.close_when_stopped(window, cx, false);
                        }
                    });
                }
            });
            cx.on_action(move |_: &app_menu::About, cx| {
                if let Err(error) = app_info::open_about(cx) {
                    eprintln!("Could not open About window: {error}");
                }
            });
            cx.on_action(|_: &app_menu::HideApp, cx| cx.hide());
            cx.on_action(|_: &app_menu::HideOthers, cx| cx.hide_other_apps());
            cx.on_action(|_: &app_menu::ShowAll, cx| cx.unhide_other_apps());
            macro_rules! capture_action {
                ($action:ty, $body:expr) => {{
                    let capture = action_capture.clone();
                    cx.on_action(move |_: &$action, cx| {
                        if let Some(handle) = *capture.borrow() {
                            let _ = handle.update(cx, $body);
                        }
                    });
                }};
            }
            capture_action!(app_menu::OpenRecording, |this, _: &mut Window, cx: &mut Context<CaptureWindow>| this.open_recording(cx));
            capture_action!(app_menu::OpenRerun, |this, _: &mut Window, cx: &mut Context<CaptureWindow>| this.toggle_rerun(cx));
            capture_action!(app_menu::StartCamera, |this, _: &mut Window, cx: &mut Context<CaptureWindow>| this.start_camera(cx));
            capture_action!(app_menu::StartSynthetic, |this, _: &mut Window, cx: &mut Context<CaptureWindow>| this.start_demo(cx));
            capture_action!(app_menu::StopAndSave, |this, _: &mut Window, cx: &mut Context<CaptureWindow>| this.stop(cx));
            capture_action!(app_menu::OpenOutputFolder, |this, _: &mut Window, cx: &mut Context<CaptureWindow>| this.output_folder(cx));
            capture_action!(app_menu::TogglePreview, |this, _: &mut Window, cx: &mut Context<CaptureWindow>| this.toggle_preview(cx));
            capture_action!(app_menu::ToggleEventView, |this: &mut CaptureWindow, _: &mut Window, cx: &mut Context<CaptureWindow>| { this.show_event_view = !this.show_event_view; cx.notify(); });
            capture_action!(app_menu::FitPreview, |this, _: &mut Window, cx: &mut Context<CaptureWindow>| this.fit_preview(cx));
            capture_action!(app_menu::CopyDiagnostics, |this, _: &mut Window, cx: &mut Context<CaptureWindow>| this.copy_diagnostics(cx));
            capture_action!(app_menu::ToggleFullScreen, |this: &mut CaptureWindow, window: &mut Window, cx: &mut Context<CaptureWindow>| { window.toggle_fullscreen(); this.full_screen = !this.full_screen; cx.notify(); });
            cx.bind_keys([
                KeyBinding::new("cmd-,", app_menu::OpenSettings, None),
                KeyBinding::new("cmd-o", app_menu::OpenRecording, None),
                KeyBinding::new("cmd-w", app_menu::CloseWindow, None),
                KeyBinding::new("cmd-q", app_menu::QuitApp, None),
                KeyBinding::new("cmd-c", app_menu::CopyDiagnostics, None),
                KeyBinding::new("cmd-h", app_menu::HideApp, None),
                KeyBinding::new("cmd-alt-h", app_menu::HideOthers, None),
            ]);
        let camera_controls_handle: CameraControlsHandle =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        // No forced theme. The window's effective macOS appearance is the authority.
        cx.set_window_appearance(None);
        cx.activate(true);
        let main_handle = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(ui_design::DEFAULT_WIDTH), px(ui_design::DEFAULT_HEIGHT)),
                    cx,
                ))),
                window_min_size: Some(size(px(ui_design::MIN_WIDTH), px(ui_design::MIN_HEIGHT))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Prophesee Capture".into()),
                    appears_transparent: false,
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| {
                    window.set_rem_size(px(16.));
                    if std::env::var_os("PROPHESEE_TEXT_DIAGNOSTIC").is_some() {
                        let text: SharedString = "Prophesee Capture".into();
                        let line = window.text_system().shape_line(
                            text.clone(),
                            px(24.),
                            &[TextRun {
                                len: text.len(),
                                font: font("Helvetica"),
                                color: white(),
                                ..Default::default()
                            }],
                            None,
                        );
                        let glyphs: std::collections::HashSet<_> = line
                            .runs
                            .iter()
                            .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.id))
                            .collect();
                        assert!(
                            glyphs.len() > 4 && line.width > px(0.),
                            "GPUI has no real font backend. Enable gpui_platform/font-kit."
                        );
                        eprintln!("GPUI text backend: PASS, {} distinct glyphs", glyphs.len());
                    }
                    let supervisor = Supervisor::new();
                    let replay_analysis = cx.new(|cx| replay_analysis_ui::ReplayAnalysisPanel::new(cx));
                    let closing_native_jobs = replay_analysis.read(cx).native_jobs();
                    let closing_supervisor = supervisor.clone();
                    let close_state =
                        std::rc::Rc::new(std::cell::RefCell::new(CloseWaitState::default()));
                    let close_state_weak = std::rc::Rc::downgrade(&close_state);
                    window.on_window_should_close(cx, move |window, cx| {
                        if !supervisor_is_active(&closing_supervisor) && !closing_native_jobs.snapshot().status.is_active() {
                            return true;
                        }
                        let Some(close_state) = close_state_weak.upgrade() else {
                            return true;
                        };
                        begin_close_when_stopped(
                            closing_supervisor.clone(),
                            closing_native_jobs.clone(),
                            &close_state,
                            window,
                            cx,
                            false,
                            Duration::from_secs(6),
                        );
                        false
                    });
                    let appearance = cx.observe_window_appearance(window, |_: &mut CaptureWindow, _, cx| cx.notify());
                    let bounds = cx.observe_window_bounds(window, |_, _, cx| {
                        if runtime_probe::enabled() {
                            runtime_probe::notify();
                        }
                        cx.notify();
                    });
                    let focus_handle = cx.focus_handle();
                    focus_handle.focus(window, cx);
                    let telemetry = cx.new(|cx| telemetry_ui::TelemetryPanel::new(window, cx));
                    let replay_subscription = cx.observe(&replay_analysis, |this: &mut CaptureWindow, panel, cx| {
                        let supervisor = this.supervisor.clone();
                        panel.update(cx, |panel, cx| panel.dispatch_requests(&supervisor, cx));
                    });
                    let snapshot_subscription = supervisor.subscribe();
                    let snapshot_task = spawn_snapshot_updates(
                        cx,
                        supervisor.clone(),
                        snapshot_subscription.clone(),
                        |this, snapshot, cx| {
                            if this.source == Source::Camera {
                                this.device_available = snapshot.camera_ready;
                                this.device = if snapshot.camera_ready {
                                    "Native camera connected".into()
                                } else {
                                    "Camera is not open".into()
                                };
                            }
                            let previous_generation = this.command_state.source_generation();
                            let source_changed = snapshot.source.is_some_and(|source| source != this.source);
                            let previous_paused = this.command_state.preview_paused();
                            this.command_state.reconcile(snapshot);
                            if snapshot.phase == Phase::Starting
                                || source_changed
                                || previous_generation != this.command_state.source_generation()
                            {
                                this.show_error_details = false;
                            }
                            if let Some(paused) = this.command_state.preview_paused() {
                                this.preview_paused = paused;
                            }
                            if previous_paused != this.command_state.preview_paused() {
                                this.frozen_frame =
                                    if this.command_state.preview_paused() == Some(true) {
                                        snapshot.frame.clone()
                                    } else {
                                        None
                                    };
                            }
                            if this.command_state.message().is_none() && snapshot.phase != Phase::Idle {
                                this.status = snapshot.message.clone();
                            }
                            this.sync_replay_panel(snapshot, cx);
                            let telemetry = this.telemetry.clone();
                            let _ = telemetry.update(cx, |panel, cx| {
                                panel.update_snapshot(snapshot, cx)
                            });
                            cx.notify();
                        },
                    );
                    CaptureWindow {
                        focus_handle,
                        status: settings_load_warning.as_ref().map_or_else(
                            || "Ready. Choose Camera, Synthetic demo, or open an existing recording.".into(),
                            |warning| format!("Settings could not be loaded; defaults are active. {warning}"),
                        ),
                        device: "Not checked".into(),
                        device_available: false,
                        settings_load_warning,
                        settings_recovery_path,
                        preferences: settings.clone(),
                        settings_handle: None,
                        settings_subscription: None,
                        camera_controls_handle,
                        supervisor,
                        _snapshot_subscription: snapshot_subscription,
                        _snapshot_task: snapshot_task,
                        close_state,
                        source: Source::Camera,
                        replay_analysis,
                        telemetry,
                        selected_source,
                        replay_selection_generation: 0,
                        command_state: command_state::CommandState::default(),
                        preview_paused: false,
                        frozen_frame: None,
                        show_event_view: true,
                        show_telemetry_details: false,
                        show_error_details: false,
                        error_details_focus_handle: cx.focus_handle(),
                        error_retry_focus_handle: cx.focus_handle(),
                        connection_focus_handle: cx.focus_handle(),
                        layout_observations: None,
                        full_screen: false,
                        output_path: PathBuf::new(),
                        replay_path: None,
                        paint_evidence: Default::default(),
                        preview_textures: Default::default(),
                        preview_errors: Default::default(),
                        _subscriptions: vec![appearance, bounds, replay_subscription],
                    }
                })
            },
        ).expect("failed to open GPUI window");
        *global_capture.borrow_mut() = Some(main_handle);
        let _ = main_handle.update(cx, |_, window, cx| runtime_probe::start(window, cx));
    });
}

#[cfg(test)]
mod replay_drop_tests {
    use super::{
        CaptureWindow, CloseWaitState, Launch, Phase, Source, Supervisor, settings,
        wait_for_supervisor_terminal,
    };
    use gpui::{
        AppContext, ExternalPaths, FileDropEvent, InputEvent, TestAppContext, WindowOptions, point,
        px,
    };
    use std::{
        fs,
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "native-replay-drop-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn mcap(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            let fixture_module = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
            let output = std::process::Command::new(crate::backend_paths::python())
                .args([
                    "-I",
                    "-B",
                    "-c",
                    "import pathlib, sys; sys.path.insert(0, sys.argv[1]); from test_capture_replay import _record_fixture; _record_fixture(pathlib.Path(sys.argv[2]))",
                ])
                .arg(fixture_module)
                .arg(&path)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "RecordingSink MCAP fixture failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn external_paths(paths: impl IntoIterator<Item = PathBuf>) -> ExternalPaths {
        ExternalPaths(paths.into_iter().collect())
    }

    #[gpui::test]
    async fn root_dispatches_external_path_drop_and_preserves_active_session(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let preferences = Arc::new(Mutex::new(settings::Settings::default()));
        let root = cx.update(|app| {
            app.open_window(WindowOptions::default(), {
                let supervisor = supervisor.clone();
                let preferences = preferences.clone();
                move |window, app| {
                    app.new(|view_cx| {
                        let focus_handle = view_cx.focus_handle();
                        focus_handle.focus(window, view_cx);
                        let subscription = supervisor.subscribe();
                        let task = view_cx.spawn(async move |_, _| {});
                        CaptureWindow {
                            status: "Ready".into(),
                            focus_handle,
                            device: "Not checked".into(),
                            device_available: false,
                            preferences,
                            settings_load_warning: None,
                            settings_recovery_path: None,
                            settings_handle: None,
                            settings_subscription: None,
                            camera_controls_handle: std::rc::Rc::new(std::cell::RefCell::new(None)),
                            supervisor: supervisor.clone(),
                            _snapshot_subscription: subscription,
                            _snapshot_task: task,
                            close_state: std::rc::Rc::new(std::cell::RefCell::new(
                                CloseWaitState::default(),
                            )),
                            source: Source::Camera,
                            replay_analysis: view_cx
                                .new(|cx| crate::replay_analysis_ui::ReplayAnalysisPanel::new(cx)),
                            telemetry: view_cx
                                .new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx)),
                            selected_source: Source::Camera,
                            replay_selection_generation: 0,
                            command_state: super::command_state::CommandState::default(),
                            preview_paused: false,
                            frozen_frame: None,
                            show_event_view: true,
                            show_telemetry_details: false,
                            show_error_details: false,
                            error_details_focus_handle: view_cx.focus_handle(),
                            error_retry_focus_handle: view_cx.focus_handle(),
                            connection_focus_handle: view_cx.focus_handle(),
                            layout_observations: None,
                            full_screen: false,
                            output_path: PathBuf::new(),
                            replay_path: None,
                            paint_evidence: Default::default(),
                            preview_textures: Default::default(),
                            preview_errors: Default::default(),
                            _subscriptions: Vec::new(),
                        }
                    })
                }
            })
            .unwrap()
        });
        let fixture = Fixture::new();
        let recording = fixture.mcap("Replay with spaces 事件.mcap");
        let ready_subscription = supervisor.subscribe();
        const READY_MARKER: &str = "replay-drop-active-session-ready";
        supervisor
            .start(Launch {
                program: super::backend_paths::python(),
                args: vec![
                    "-c".into(),
                    format!(
                        "import signal,sys; signal.signal(signal.SIGINT, lambda *_: sys.exit(0)); print('{READY_MARKER}', file=sys.stderr, flush=True); sys.stdin.buffer.read(1)"
                    ),
                ],
                output: PathBuf::new(),
                telemetry: false,
            })
            .unwrap();
        loop {
            let snapshot = supervisor.snapshot();
            if snapshot.phase == Phase::Running && snapshot.stderr.contains(READY_MARKER) {
                break;
            }
            assert!(
                ready_subscription.changed().await,
                "supervisor subscription closed"
            );
        }
        cx.update_window(root.into(), |_, window, cx| {
            window.dispatch_event(
                FileDropEvent::Entered {
                    position: point(px(20.), px(20.)),
                    paths: external_paths([recording]),
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                FileDropEvent::Submit {
                    position: point(px(20.), px(20.)),
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        let status = root.read_with(cx, |view, _| view.status.clone()).unwrap();
        assert_eq!(
            status,
            "Stop the active session or recording before replaying another file."
        );
        assert_eq!(supervisor.snapshot().phase, Phase::Running);
        supervisor.stop();
        assert!(wait_for_supervisor_terminal(&supervisor, &ready_subscription).await);
        let replay_subscription = supervisor.subscribe();
        cx.update_window(root.into(), |_, window, cx| {
            window.dispatch_event(
                FileDropEvent::Entered {
                    position: point(px(20.), px(20.)),
                    paths: external_paths([fixture.0.join("Replay with spaces 事件.mcap")]),
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                FileDropEvent::Submit {
                    position: point(px(20.), px(20.)),
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        loop {
            let snapshot = supervisor.snapshot();
            if snapshot.source == Some(Source::Replay) {
                assert!(
                    !matches!(snapshot.phase, Phase::Completed | Phase::Error),
                    "Replay analysis ended before readiness: {} {}",
                    snapshot.message,
                    snapshot.stderr
                );
                if snapshot.replay_analysis_ready.is_some() {
                    assert_eq!(snapshot.phase, Phase::Running);
                    break;
                }
            }
            assert!(
                replay_subscription.changed().await,
                "supervisor subscription closed before replay analysis readiness"
            );
        }
        assert_eq!(
            root.read_with(cx, |view, _| view.source).unwrap(),
            Source::Replay
        );
        supervisor.stop();
        assert!(wait_for_supervisor_terminal(&supervisor, &replay_subscription).await);
        assert_eq!(supervisor.snapshot().phase, Phase::Completed);
        cx.update_window(root.into(), |_, window, _| window.remove_window())
            .unwrap();
    }
}

#[cfg(test)]
mod notification_tests {
    use super::{
        Launch, Phase, Snapshot, SnapshotSubscription, Supervisor, spawn_snapshot_updates,
        wait_for_supervisor_terminal,
    };
    use gpui::{AppContext, Context, Render, Styled, Task, TestAppContext, Window, div};
    use std::{
        future::Future,
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        task::Poll,
    };

    const READY_MARKER: &str = "native-ui-supervisor-ready";

    struct DeferredRetirementProbe {
        textures: std::rc::Rc<std::cell::RefCell<crate::preview_texture::PreviewTextureKeeper>>,
        errors: std::rc::Rc<std::cell::RefCell<super::PreviewRendererErrors>>,
    }

    impl Render for DeferredRetirementProbe {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> impl gpui::IntoElement {
            super::schedule_preview_retirement(
                window,
                cx.entity_id(),
                self.textures.clone(),
                self.errors.clone(),
            );
            div().size_full()
        }
    }

    #[gpui::test]
    async fn deferred_image_retirement_notifies_captured_entity_after_next_frame(
        cx: &mut TestAppContext,
    ) {
        use crate::process_supervisor::PreviewFrame;
        use std::sync::Arc;

        let first = Arc::new(PreviewFrame {
            width: 1,
            height: 1,
            sequence: 1,
            sensor_clock_us: 1,
            pixels: vec![0],
            image: Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(1, 1),
            )])),
            sensor_width: 1,
            sensor_height: 1,
        });
        let second = Arc::new(PreviewFrame {
            width: 1,
            height: 1,
            sequence: 2,
            sensor_clock_us: 2,
            pixels: vec![0],
            image: Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(1, 1),
            )])),
            sensor_width: 1,
            sensor_height: 1,
        });
        let textures = std::rc::Rc::new(std::cell::RefCell::new(
            crate::preview_texture::PreviewTextureKeeper::default(),
        ));
        textures.borrow_mut().record_painted(Some(first));
        textures.borrow_mut().record_painted(Some(second));
        let errors = std::rc::Rc::new(std::cell::RefCell::new(
            super::PreviewRendererErrors::default(),
        ));
        let (_, cx) = cx.add_window_view(|_, _| DeferredRetirementProbe {
            textures: textures.clone(),
            errors: errors.clone(),
        });

        cx.update(|window, app| window.draw(app).clear(app));
        cx.run_until_parked();

        assert_eq!(textures.borrow().retained_texture_count(), 2);
        assert!(errors.borrow().release.is_none());
    }

    struct SnapshotConsumerProbe {
        latest: Snapshot,
        updates: Arc<AtomicUsize>,
        _subscription: SnapshotSubscription,
        _task: Task<()>,
    }

    impl SnapshotConsumerProbe {
        fn new(cx: &mut Context<Self>, supervisor: Supervisor) -> Self {
            let subscription = supervisor.subscribe();
            let updates = Arc::new(AtomicUsize::new(0));
            let updates_in_task = updates.clone();
            let task = spawn_snapshot_updates(
                cx,
                supervisor.clone(),
                subscription.clone(),
                move |this, snapshot, cx| {
                    this.latest = snapshot.clone();
                    updates_in_task.fetch_add(1, Ordering::Relaxed);
                    cx.notify();
                },
            );
            Self {
                latest: Snapshot::default(),
                updates,
                _subscription: subscription,
                _task: task,
            }
        }
    }

    async fn wait_for_snapshot(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
        predicate: impl Fn(&Snapshot) -> bool,
    ) -> Snapshot {
        loop {
            let snapshot = supervisor.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            assert!(
                subscription.changed().await,
                "supervisor subscription closed"
            );
        }
    }

    #[gpui::test]
    async fn independent_snapshot_consumers_and_terminal_wait_follow_real_child_events(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let first = cx.new(|cx| SnapshotConsumerProbe::new(cx, supervisor.clone()));
        let second = cx.new(|cx| SnapshotConsumerProbe::new(cx, supervisor.clone()));
        let ready_subscription = supervisor.subscribe();
        cx.run_until_parked();
        supervisor
            .start(Launch {
                program: super::backend_paths::python(),
                args: vec![
                    "-c".into(),
                    format!(
                        "import signal,sys; signal.signal(signal.SIGINT, lambda *_: sys.exit(0)); print('{READY_MARKER}', file=sys.stderr, flush=True); sys.stdin.buffer.read(1)"
                    ),
                ],
                output: PathBuf::new(),
                telemetry: false,
            })
            .unwrap();
        let ready = wait_for_snapshot(&supervisor, &ready_subscription, |snapshot| {
            snapshot.stderr.contains(READY_MARKER)
        })
        .await;
        assert_eq!(ready.phase, Phase::Running);
        cx.run_until_parked();
        assert!(first.read_with(cx, |view, _| view.latest.stderr.contains(READY_MARKER)));
        let updates_before_release =
            second.read_with(cx, |view, _| view.updates.load(Ordering::Relaxed));
        assert!(updates_before_release > 0);
        drop(first);
        let close_subscription = supervisor.subscribe();
        let mut close_wait = Box::pin(wait_for_supervisor_terminal(
            &supervisor,
            &close_subscription,
        ));
        std::future::poll_fn(|cx| match close_wait.as_mut().poll(cx) {
            Poll::Pending => Poll::Ready(()),
            Poll::Ready(_) => panic!("child was terminal before the stop release"),
        })
        .await;
        supervisor.stop();
        assert!(close_wait.await);
        let terminal = wait_for_snapshot(&supervisor, &ready_subscription, |snapshot| {
            matches!(snapshot.phase, Phase::Completed | Phase::Error)
        })
        .await;
        assert_eq!(terminal.phase, Phase::Completed);
        cx.run_until_parked();
        let updates_after_release =
            second.read_with(cx, |view, _| view.updates.load(Ordering::Relaxed));
        assert!(updates_after_release > updates_before_release);
        assert_eq!(
            second.read_with(cx, |view, _| view.latest.phase.clone()),
            Phase::Completed
        );
    }
}

#[cfg(test)]
mod responsive_layout_tests {
    use super::{
        CaptureWindow, CloseWaitState, Launch, LayoutObservations, Phase, Source, Supervisor,
        settings, telemetry_details_label,
    };
    use crate::ui_design;
    use gpui::{AppContext, Bounds, Pixels, TestAppContext, px, size};
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };

    type LayoutRecord = (&'static str, Bounds<Pixels>);

    fn bounds_for(records: &[LayoutRecord], name: &'static str) -> Bounds<Pixels> {
        records
            .iter()
            .rev()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, bounds)| bounds.clone())
            .unwrap_or_else(|| panic!("missing laid-out element {name}"))
    }

    fn edges(bounds: &Bounds<Pixels>) -> (f32, f32, f32, f32) {
        (
            bounds.origin.x.into(),
            bounds.origin.y.into(),
            (bounds.origin.x + bounds.size.width).into(),
            (bounds.origin.y + bounds.size.height).into(),
        )
    }

    fn assert_inside(
        outer: &Bounds<Pixels>,
        inner: &Bounds<Pixels>,
        name: &str,
        records: &[LayoutRecord],
    ) {
        let (left, top, right, bottom) = edges(inner);
        let (outer_left, outer_top, outer_right, outer_bottom) = edges(outer);
        let layout_context = [
            "capture-toolbar",
            "capture-body",
            "capture-scroll",
            "source-camera",
            "source-synthetic",
            "camera-controls",
            "primary-capture",
            "record-toggle",
            "rerun-toggle",
            "event-image",
            "telemetry-summary",
            "session-status",
        ]
        .into_iter()
        .filter_map(|target| {
            records
                .iter()
                .rev()
                .find(|(candidate, _)| *candidate == target)
                .map(|(_, bounds)| format!("{target}={bounds:?}"))
        })
        .collect::<Vec<_>>()
        .join(", ");
        assert!(left >= outer_left - 1.0, "{name} escaped the leading edge");
        assert!(top >= outer_top - 1.0, "{name} escaped the top edge");
        assert!(right <= outer_right + 1.0, "{name} overflowed horizontally");
        assert!(
            bottom <= outer_bottom + 1.0,
            "{name} overflowed vertically: inner={inner:?}, outer={outer:?}; {layout_context}"
        );
        assert!(inner.size.width > px(0.0), "{name} has no laid-out width");
        assert!(inner.size.height > px(0.0), "{name} has no laid-out height");
    }

    fn overlaps(left: &Bounds<Pixels>, right: &Bounds<Pixels>) -> bool {
        let (left_x, left_y, left_right, left_bottom) = edges(left);
        let (right_x, right_y, right_right, right_bottom) = edges(right);
        left_x < right_right
            && right_x < left_right
            && left_y < right_bottom
            && right_y < left_bottom
    }

    fn camera_unavailable_fixture_packet() -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let category = builder.create_string("camera_unavailable");
        let detail = builder.create_string(&format!(
            "could not open a Prophesee EVK4 or EVK3 HD camera; EVK4: device not found; EVK3 HD: device not found; fixture detail {}",
            "USB lookup".repeat(80)
        ));
        let error = crate::capture_protocol::wire::SessionError::create(
            &mut builder,
            &crate::capture_protocol::wire::SessionErrorArgs {
                category: Some(category),
                message: Some(detail),
            },
        );
        let envelope = crate::capture_protocol::wire::Envelope::create(
            &mut builder,
            &crate::capture_protocol::wire::EnvelopeArgs {
                version: 1,
                payload_type: crate::capture_protocol::wire::Payload::SessionError,
                payload: Some(error.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }

    fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &str) {
        for key in keys.split_whitespace() {
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            window_cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            window_cx.simulate_event(gpui::KeyUpEvent { keystroke });
            window_cx.update(|window, app| window.draw(app).clear(app));
        }
    }

    #[gpui::test]
    fn mounted_capture_view_reflows_controls_preview_telemetry_and_replay(cx: &mut TestAppContext) {
        let observations = LayoutObservations::default();
        let supervisor = Supervisor::new();
        let preferences = Arc::new(Mutex::new(settings::Settings::default()));
        let supervisor_for_view = supervisor.clone();
        let preferences_for_view = preferences.clone();
        let observations_for_view = observations.clone();
        let (capture, window_cx) = cx.add_window_view(move |window, view_cx| {
            let supervisor = supervisor_for_view.clone();
            let preferences = preferences_for_view.clone();
            let focus_handle = view_cx.focus_handle();
            focus_handle.focus(window, view_cx);
            let subscription = supervisor.subscribe();
            let task = view_cx.spawn(async move |_, _| {});
            let replay_analysis =
                view_cx.new(|cx| crate::replay_analysis_ui::ReplayAnalysisPanel::new(cx));
            let telemetry = view_cx.new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx));
            CaptureWindow {
                status: "Layout regression fixture".into(),
                focus_handle,
                device: "Not checked".into(),
                device_available: false,
                preferences,
                settings_load_warning: None,
                settings_recovery_path: None,
                settings_handle: None,
                settings_subscription: None,
                camera_controls_handle: std::rc::Rc::new(std::cell::RefCell::new(None)),
                supervisor,
                _snapshot_subscription: subscription,
                _snapshot_task: task,
                close_state: std::rc::Rc::new(std::cell::RefCell::new(CloseWaitState::default())),
                source: Source::Synthetic,
                replay_analysis,
                telemetry,
                selected_source: Source::Synthetic,
                replay_selection_generation: 0,
                command_state: crate::command_state::CommandState::default(),
                preview_paused: false,
                frozen_frame: None,
                show_event_view: true,
                show_telemetry_details: false,
                show_error_details: false,
                error_details_focus_handle: view_cx.focus_handle(),
                error_retry_focus_handle: view_cx.focus_handle(),
                connection_focus_handle: view_cx.focus_handle(),
                layout_observations: Some(observations_for_view),
                full_screen: false,
                output_path: PathBuf::new(),
                replay_path: None,
                paint_evidence: Default::default(),
                preview_textures: Default::default(),
                preview_errors: Default::default(),
                _subscriptions: Vec::new(),
            }
        });
        let window_handle = window_cx
            .windows()
            .into_iter()
            .next()
            .expect("capture fixture window");

        for (width, height, source) in [
            (640.0, 480.0, Source::Synthetic),
            (1024.0, 768.0, Source::Synthetic),
            (640.0, 480.0, Source::Replay),
            (1024.0, 768.0, Source::Replay),
            (1280.0, 480.0, Source::Replay),
            (1440.0, 900.0, Source::Replay),
        ] {
            capture.update(window_cx, |view, cx| {
                view.source = source;
                view.selected_source = if source == Source::Replay {
                    Source::Replay
                } else {
                    Source::Synthetic
                };
                view.show_telemetry_details = false;
                cx.notify();
            });
            window_cx.simulate_window_resize(window_handle, size(px(width), px(height)));
            observations.0.borrow_mut().clear();
            window_cx.update(|window, app| {
                window.draw(app).clear(app);
            });
            let records = observations.0.borrow().clone();
            let root = bounds_for(&records, "capture-root");
            let preview = bounds_for(&records, "event-image");
            let primary = bounds_for(&records, "primary-capture");
            for name in ["capture-toolbar", "primary-capture", "session-status"] {
                assert_inside(&root, &bounds_for(&records, name), name, &records);
            }
            assert_inside(&root, &preview, "event-image", &records);
            assert!(preview.size.height >= px(ui_design::MIN_PREVIEW_HEIGHT));
            assert!(!overlaps(&primary, &preview));
            assert_eq!(
                records
                    .iter()
                    .filter(|(name, _)| *name == "capture-scroll")
                    .count(),
                1
            );

            if source == Source::Replay {
                for name in [
                    "camera-controls",
                    "record-toggle",
                    "rerun-toggle",
                    "telemetry-summary",
                    "telemetry-details-toggle",
                    "settings-sidebar",
                ] {
                    assert!(
                        records.iter().all(|(actual, _)| *actual != name),
                        "replay rendered camera-only control {name}: {records:?}"
                    );
                }
                let panel = bounds_for(&records, "replay-panel-mount");
                let scroll = bounds_for(&records, "capture-scroll");
                let (panel_left, panel_top, panel_right, panel_bottom) = edges(&panel);
                let (scroll_left, _, scroll_right, _) = edges(&scroll);
                assert_inside(&root, &panel, "replay-panel-mount", &records);
                assert!(panel_left >= scroll_left - 1.0);
                assert!(panel_right <= scroll_right + 1.0);
                assert!(panel_bottom <= edges(&preview).1 + 1.0);
                assert!(panel_top < edges(&preview).1);
                assert!(panel.size.width > px(900.0) || width < 900.0);
            } else {
                let summary = bounds_for(&records, "telemetry-summary");
                let disclosure = bounds_for(&records, "telemetry-details-toggle");
                for name in [
                    "source-camera",
                    "source-synthetic",
                    "camera-controls",
                    "record-toggle",
                    "rerun-toggle",
                    "telemetry-summary",
                    "telemetry-details-toggle",
                ] {
                    assert_inside(&root, &bounds_for(&records, name), name, &records);
                }
                assert_inside(&summary, &disclosure, "telemetry-details-toggle", &records);
                assert!(edges(&summary).1 >= edges(&preview).3 - 1.0);
                if width < ui_design::MIN_SINGLE_ROW_TOOLBAR_WIDTH {
                    let source_row_y = edges(&bounds_for(&records, "source-camera")).1;
                    let action_row_y = edges(&primary).1;
                    for name in ["source-synthetic", "camera-controls"] {
                        assert!((edges(&bounds_for(&records, name)).1 - source_row_y).abs() < 1.0);
                    }
                    for name in ["record-toggle", "rerun-toggle"] {
                        let bounds = bounds_for(&records, name);
                        assert!(
                            (edges(&bounds).1 - action_row_y).abs() < 1.0,
                            "{name} is outside the primary-action row at {width}x{height}: action={primary:?}, control={bounds:?}; records={records:?}"
                        );
                    }
                    assert!(action_row_y > source_row_y);
                }
                assert_eq!(telemetry_details_label(false), "Show detailed telemetry");
                assert!(disclosure.size.width > px(0.0));
                assert!(
                    records
                        .iter()
                        .all(|(name, _)| *name != "replay-analysis-sidebar")
                );
            }

            let replay_mounts = records
                .iter()
                .filter(|(name, _)| *name == "replay-panel-mount")
                .count();
            assert_eq!(replay_mounts, usize::from(source == Source::Replay));
        }

        capture.update(window_cx, |view, cx| {
            view.source = Source::Synthetic;
            view.selected_source = Source::Synthetic;
            view.toggle_telemetry_details(cx);
        });
        observations.0.borrow_mut().clear();
        window_cx.simulate_window_resize(window_handle, size(px(1500.0), px(1400.0)));
        window_cx.update(|window, app| {
            window.draw(app).clear(app);
        });
        let records = observations.0.borrow().clone();
        let root = bounds_for(&records, "capture-root");
        let details = bounds_for(&records, "telemetry-details");
        assert_inside(&root, &details, "telemetry-details", &records);
        assert_eq!(telemetry_details_label(true), "Hide detailed telemetry");

        window_cx.update(|window, app| {
            capture.update(app, |view, cx| {
                view.source = Source::Synthetic;
                view.selected_source = Source::Synthetic;
                view.show_telemetry_details = false;
                view.focus_handle.focus(window, cx);
                cx.notify();
            });
            window.draw(app).clear(app);
        });
        press_and_release_keys(window_cx, "tab enter");
        assert_eq!(
            capture.read_with(window_cx, |view, _| view.selected_source),
            Source::Camera
        );
        assert_eq!(
            supervisor.snapshot().phase,
            crate::process_supervisor::Phase::Idle
        );
        press_and_release_keys(window_cx, "tab space");
        assert_eq!(
            capture.read_with(window_cx, |view, _| view.selected_source),
            Source::Synthetic
        );
        assert_eq!(
            supervisor.snapshot().phase,
            crate::process_supervisor::Phase::Idle
        );
        press_and_release_keys(window_cx, "tab tab tab enter");
        assert!(capture.read_with(window_cx, |view, _| view.show_telemetry_details));
        press_and_release_keys(window_cx, "space");
        assert!(!capture.read_with(window_cx, |view, _| view.show_telemetry_details));
    }

    #[gpui::test]
    fn mounted_minimum_window_camera_error_exposes_keyboard_details_and_retry(
        cx: &mut gpui::TestAppContext,
    ) {
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        let bytes = camera_unavailable_fixture_packet();
        let encoded = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        supervisor
            .start_source(
                Launch {
                    program: super::backend_paths::python(),
                    args: vec![
                        "-I".into(),
                        "-B".into(),
                        "-c".into(),
                        format!(
                            "import sys; sys.stdout.buffer.write(bytes.fromhex('{encoded}')); sys.stdout.flush()"
                        ),
                    ],
                    output: PathBuf::new(),
                    telemetry: false,
                },
                Some(Source::Camera),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let snapshot = loop {
            let snapshot = supervisor.snapshot();
            if snapshot.phase == Phase::Error && !snapshot.session_errors.is_empty() {
                break snapshot;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "camera diagnostic fixture timed out: {snapshot:?}"
            );
            assert!(subscription.wait_timeout(remaining));
        };
        assert_eq!(snapshot.session_errors[0].title(), "No camera connected");
        assert_eq!(snapshot.session_errors[0].category, "camera_unavailable");
        assert!(
            snapshot.session_errors[0].detail.len()
                <= crate::session_diagnostics::MAX_DIAGNOSTIC_DETAIL_BYTES
        );
        assert_eq!(snapshot.session_errors.len(), 1);

        let observations = LayoutObservations::default();
        let preferences = Arc::new(Mutex::new(settings::Settings::default()));
        let (capture, window_cx) = cx.add_window_view({
            let supervisor = supervisor.clone();
            let preferences = preferences.clone();
            let observations = observations.clone();
            move |window, view_cx| {
                let focus_handle = view_cx.focus_handle();
                focus_handle.focus(window, view_cx);
                let subscription = supervisor.subscribe();
                let task = view_cx.spawn(async move |_, _| {});
                CaptureWindow {
                    status: "Camera diagnostic fixture".into(),
                    focus_handle,
                    device: "Not checked".into(),
                    device_available: false,
                    preferences,
                    settings_load_warning: None,
                    settings_recovery_path: None,
                    settings_handle: None,
                    settings_subscription: None,
                    camera_controls_handle: std::rc::Rc::new(std::cell::RefCell::new(None)),
                    supervisor,
                    _snapshot_subscription: subscription,
                    _snapshot_task: task,
                    close_state: std::rc::Rc::new(std::cell::RefCell::new(
                        CloseWaitState::default(),
                    )),
                    source: Source::Camera,
                    replay_analysis: view_cx
                        .new(|cx| crate::replay_analysis_ui::ReplayAnalysisPanel::new(cx)),
                    telemetry: view_cx
                        .new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx)),
                    selected_source: Source::Camera,
                    replay_selection_generation: 0,
                    command_state: crate::command_state::CommandState::default(),
                    preview_paused: false,
                    frozen_frame: None,
                    show_event_view: true,
                    show_telemetry_details: false,
                    show_error_details: false,
                    error_details_focus_handle: view_cx.focus_handle(),
                    error_retry_focus_handle: view_cx.focus_handle(),
                    connection_focus_handle: view_cx.focus_handle(),
                    layout_observations: Some(observations),
                    full_screen: false,
                    output_path: PathBuf::new(),
                    replay_path: None,
                    paint_evidence: Default::default(),
                    preview_textures: Default::default(),
                    preview_errors: Default::default(),
                    _subscriptions: Vec::new(),
                }
            }
        });
        let window_handle = window_cx.windows().into_iter().next().unwrap();
        window_cx.simulate_window_resize(window_handle, size(px(640.0), px(480.0)));
        window_cx.update(|window, app| window.draw(app).clear(app));
        let records = observations.0.borrow().clone();
        let root = bounds_for(&records, "capture-root");
        let panel = bounds_for(&records, "session-error-panel-bounds");
        let retry = bounds_for(&records, "session-error-retry");
        let details_toggle = bounds_for(&records, "session-error-details-toggle");
        assert_inside(&root, &panel, "session-error-panel", &records);
        assert_inside(&panel, &retry, "session-error-retry", &records);
        assert_inside(
            &panel,
            &details_toggle,
            "session-error-details-toggle",
            &records,
        );

        let (details_focus, retry_focus) = capture.read_with(window_cx, |view, _| {
            (
                view.error_details_focus_handle.clone(),
                view.error_retry_focus_handle.clone(),
            )
        });
        window_cx.update(|window, app| details_focus.focus(window, app));
        press_and_release_keys(window_cx, "enter");
        assert!(capture.read_with(window_cx, |view, _| view.show_error_details));
        press_and_release_keys(window_cx, "shift-tab");
        let (retry_focused, focused) = window_cx.update(|window, app| {
            (
                retry_focus.contains_focused(window, app),
                window.focused(app),
            )
        });
        assert!(
            retry_focused,
            "Retry camera is not reachable by keyboard: focused={focused:?}, retry={retry_focus:?}, details={details_focus:?}"
        );
        assert!(supervisor.snapshot().session_errors[0].can_retry_camera());
        assert_eq!(supervisor.snapshot().source, Some(Source::Camera));
    }
}
