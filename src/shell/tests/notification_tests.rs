use super::{
    Launch, Phase, Snapshot, SnapshotSubscription, Supervisor, spawn_snapshot_updates,
    wait_for_owned_jobs_with_deadline, wait_for_supervisor_terminal,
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

#[gpui::test]
async fn close_wait_includes_native_cli_escalation_and_reaping(cx: &mut TestAppContext) {
    use std::{fs, time::Duration};
    cx.executor().allow_parking();
    let scratch = tempfile::tempdir().expect("temporary directory");
    let executable = scratch.path().join("owned-cli");
    let source = scratch.path().join("source.mcap");
    fs::write(&source, b"unchanged fixture source").expect("fixture source");
    crate::install_test_child(&executable);
    let jobs = crate::native_event_job::NativeEventJobManager::default();
    let mut changes = jobs.subscribe();
    jobs.start(
        executable,
        crate::native_event_job::NativeEventJobKind::ExportArrays,
        source.clone(),
        Some(scratch.path().join("export")),
    )
    .expect("start native event job");
    let process_id = loop {
        let snapshot = jobs.snapshot();
        if let Some(process_id) = snapshot
            .diagnostics
            .lines()
            .find_map(|line| line.strip_prefix("CLOSE_JOB_PID="))
        {
            break process_id
                .parse::<i32>()
                .expect("native child process id");
        }
        assert!(snapshot.status.is_active());
        assert!(changes.changed().await);
    };
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    let mut close_wait = Box::pin(wait_for_owned_jobs_with_deadline(
        &supervisor,
        &subscription,
        &jobs,
        &cx.background_executor,
        Duration::from_secs(8),
    ));
    std::future::poll_fn(|cx| {
        assert!(close_wait.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    let capture_receiver = supervisor.install_test_control_channel(Snapshot {
        phase: Phase::Running,
        ..Snapshot::default()
    });
    jobs.cancel().expect("cancel native event job");
    while jobs.snapshot().status.is_active() {
        assert!(changes.changed().await);
    }
    std::future::poll_fn(|cx| {
        assert!(close_wait.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    drop(capture_receiver);
    drop(supervisor.install_test_control_channel(Snapshot::default()));
    assert!(close_wait.await);
    assert!(!jobs.snapshot().status.is_active());
    assert_eq!(unsafe { libc::kill(process_id, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert_eq!(
        fs::read(source).expect("fixture source remains readable"),
        b"unchanged fixture source"
    );
}

#[gpui::test]
async fn startup_window_state_tracks_closure_and_rejects_invalid_transitions(
    cx: &mut TestAppContext,
) {
    let first = cx
        .update(|app| {
            crate::gpui_task::open_window_task(app, gpui::WindowOptions::default(), |_, app| {
                app.new(|_| gpui::EmptyView)
            })
        })
        .await
        .expect("first fixture window");
    let other = cx
        .update(|app| {
            crate::gpui_task::open_window_task(app, gpui::WindowOptions::default(), |_, app| {
                app.new(|_| gpui::EmptyView)
            })
        })
        .await
        .expect("second fixture window");
    let main_handle = gpui::WindowHandle::<super::CaptureWindow>::new(first.window_id());
    let mut state = super::StartupWindowState::Opening;
    assert!(state.open_handle().is_none());
    assert!(!state.mark_closed(first.window_id()));
    assert!(state.finish_opening(main_handle));
    assert!(!state.finish_opening(main_handle));
    assert_eq!(state.open_handle(), Some(main_handle));
    assert!(!state.mark_closed(other.window_id()));
    assert_eq!(state.open_handle(), Some(main_handle));
    assert!(state.mark_closed(first.window_id()));
    assert_eq!(state, super::StartupWindowState::Closed);
    assert!(state.open_handle().is_none());
    assert!(!state.finish_opening(main_handle));
    assert!(!state.mark_closed(first.window_id()));
    assert!(state.request_quit().is_none());
    assert_eq!(state, super::StartupWindowState::Quitting);
    assert!(!state.finish_opening(main_handle));
    assert!(!state.mark_closed(first.window_id()));

    let mut failed = super::StartupWindowState::Opening;
    assert!(failed.mark_open_failed());
    assert_eq!(failed, super::StartupWindowState::Failed);
    assert!(!failed.mark_open_failed());
    assert!(failed.open_handle().is_none());
    assert!(!failed.finish_opening(main_handle));
    assert!(!failed.mark_closed(first.window_id()));
    assert!(failed.request_quit().is_none());
    assert_eq!(failed, super::StartupWindowState::Quitting);
    assert!(!failed.mark_closed(first.window_id()));
}

#[gpui::test]
async fn app_quit_without_window_settles_after_window_close_and_active_cleanup(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    let controls = supervisor.install_test_control_channel(Snapshot {
        phase: Phase::Running,
        ..Snapshot::default()
    });
    let jobs = crate::native_event_job::NativeEventJobManager::default();
    let coordinator = std::rc::Rc::new(std::cell::RefCell::new(
        super::ShutdownCoordinator::default(),
    ));
    let cleanup =
        super::ShutdownCleanup::new(supervisor.clone(), jobs.clone(), coordinator.clone());
    cx.update(|app| super::begin_app_quit_without_window(cleanup.clone(), app));
    assert!(coordinator.borrow().blocks_actions());
    assert!(!jobs.can_start());
    drop(controls);
    drop(supervisor.install_test_control_channel(Snapshot::default()));
    cx.run_until_parked();
    assert_eq!(
        coordinator.borrow().action(),
        super::ShutdownAction::QuitApplication
    );
}

struct DeferredRetirementProbe {
    textures: std::rc::Rc<std::cell::RefCell<crate::preview_texture::PreviewTextureKeeper>>,
    errors: std::rc::Rc<std::cell::RefCell<super::PreviewRendererErrors>>,
}

impl Render for DeferredRetirementProbe {
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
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
        sequence: 1,
        sensor_clock_us: 1,
        positive_count: 0,
        negative_count: 0,
        image: Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::new(1, 1),
        )])),
        sensor_width: 1,
        sensor_height: 1,
    });
    let second = Arc::new(PreviewFrame {
        sequence: 2,
        sensor_clock_us: 2,
        positive_count: 0,
        negative_count: 0,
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
    assert!(errors.borrow().release_message().is_none());
}

#[gpui::test]
fn failed_image_retirement_notifies_and_retries_while_idle(cx: &mut TestAppContext) {
    use crate::process_supervisor::PreviewFrame;
    use std::sync::Arc;

    let make_frame = |sequence: u64| {
        Arc::new(PreviewFrame {
            sequence,
            sensor_clock_us: sequence,
            positive_count: 0,
            negative_count: 0,
            image: Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(1, 1),
            )])),
            sensor_width: 1,
            sensor_height: 1,
        })
    };
    let textures = std::rc::Rc::new(std::cell::RefCell::new(
        crate::preview_texture::PreviewTextureKeeper::default(),
    ));
    textures.borrow_mut().record_painted(Some(make_frame(1)));
    textures.borrow_mut().record_painted(Some(make_frame(2)));
    let errors = std::rc::Rc::new(std::cell::RefCell::new(
        super::PreviewRendererErrors::default(),
    ));
    let (view, cx) = cx.add_window_view(|_, _| DeferredRetirementProbe {
        textures: textures.clone(),
        errors: errors.clone(),
    });
    let notifications = std::rc::Rc::new(std::cell::Cell::new(0_usize));
    let observed_notifications = notifications.clone();
    let _observation = cx.update(|_, app| {
        app.observe(&view, move |_, _| {
            observed_notifications.set(observed_notifications.get() + 1);
        })
    });

    cx.update(|window, app| window.draw(app).clear(app));
    cx.update(|window, app| {
        super::fail_next_preview_image_drop();
        assert!(window.simulate_next_frame(app) >= 1);
    });
    cx.run_until_parked();

    assert!(notifications.get() > 0);
    assert!(errors.borrow().message().is_some());
    assert!(
        errors
            .borrow()
            .release_message()
            .is_some_and(|message| message.contains("preview image drop failure fixture"))
    );
    assert_eq!(
        textures.borrow().retained_texture_count(),
        crate::preview_texture::MAX_RETAINED_TEXTURES
    );

    notifications.set(0);
    cx.update(|window, app| {
        assert!(window.simulate_next_frame(app) >= 1);
    });
    cx.run_until_parked();
    assert!(notifications.get() > 0);
    assert!(errors.borrow().release_message().is_none());
    assert_eq!(textures.borrow().retained_texture_count(), 1);
}

struct SnapshotConsumerProbe {
    latest: Snapshot,
    updates: Arc<AtomicUsize>,
    _subscription: SnapshotSubscription,
    _task: Task<()>,
}

impl SnapshotConsumerProbe {
    fn new(cx: &mut Context<'_, Self>, supervisor: Supervisor) -> Self {
        let subscription = supervisor.subscribe();
        let updates = Arc::new(AtomicUsize::new(0));
        let updates_in_task = updates.clone();
        let task = spawn_snapshot_updates(
            cx,
            supervisor.clone(),
            subscription.clone(),
            move |this, snapshot, cx| {
                this.latest = snapshot.as_ref().clone();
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
            program: super::backend_paths::native_replay_worker(),
            args: vec!["synthetic".into()],
            output: PathBuf::new(),
            telemetry: false,
        })
        .expect("start native replay worker");
    let ready = wait_for_snapshot(&supervisor, &ready_subscription, |snapshot| {
        snapshot.phase == Phase::Running && snapshot.diagnostics.is_some()
    })
    .await;
    assert_eq!(ready.phase, Phase::Running);
    cx.run_until_parked();
    assert!(first.read_with(cx, |view, _| matches!(view.latest.phase, Phase::Running)));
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
        Poll::Ready(_) => std::panic::resume_unwind(Box::new(
            "child was terminal before the stop release",
        )),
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
