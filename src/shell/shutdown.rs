use crate::*;

pub(crate) fn apply_shutdown_action(
    cleanup: &ShutdownCleanup,
    window: Option<gpui::AnyWindowHandle>,
    app: &mut App,
) {
    let action = cleanup.coordinator().borrow().action();
    match action {
        ShutdownAction::RemoveWindow => {
            if let Some(window) = window
                && let Err(error) = window.update(app, |_, window, _| window.remove_window())
            {
                report_detached_ui_update("shutdown window removal", error);
            }
        }
        ShutdownAction::QuitApplication => app.quit(),
        ShutdownAction::ReplyToAppKit(_) => native_termination::wake_termination_hook(),
        ShutdownAction::None | ShutdownAction::Wait => {}
    }
}

pub(crate) fn apply_shutdown_settlement(
    cleanup: &ShutdownCleanup,
    settlement: ShutdownSettlement,
    window: Option<gpui::AnyWindowHandle>,
    app: &mut App,
) {
    let action = cleanup.coordinator().borrow().action();
    match action {
        ShutdownAction::RemoveWindow
        | ShutdownAction::QuitApplication
        | ShutdownAction::ReplyToAppKit(_) => {
            apply_shutdown_action(cleanup, window, app);
        }
        ShutdownAction::None | ShutdownAction::Wait => {
            if settlement.outcome.rejected()
                && !cleanup.coordinator().borrow().appkit_reply_pending()
                && let Some(window) = window
                && let Err(error) = window.update(app, |_, window, _| window.refresh())
            {
                report_detached_ui_update("shutdown window refresh", error);
            }
        }
    }
}

pub(crate) fn begin_close_when_stopped(
    supervisor: Supervisor,
    native_jobs: native_event_job::NativeEventJobManager,
    close_state: &std::rc::Rc<std::cell::RefCell<ShutdownCoordinator>>,
    window: &mut Window,
    cx: &mut App,
    intent: ShutdownIntent,
    timeout: Duration,
) {
    let cleanup = ShutdownCleanup::new(supervisor, native_jobs, close_state.clone());
    let window_handle = window.window_handle();
    match cleanup.begin(intent, timeout, std::time::Instant::now()) {
        ShutdownStart::Wait(wait) => {
            let generation = wait.generation();
            let executor = cx.background_executor().clone();
            let task = cx.spawn(async move |cx| {
                wait.wait(&executor).await;
                cx.update(|app| {
                    if let Some(settlement) = cleanup.settle(generation, std::time::Instant::now())
                    {
                        apply_shutdown_settlement(&cleanup, settlement, Some(window_handle), app);
                    }
                });
            });
            close_state.borrow_mut().store_task(task);
        }
        ShutdownStart::Immediate { generation } => {
            if let Some(settlement) = cleanup.settle(generation, std::time::Instant::now()) {
                apply_shutdown_settlement(&cleanup, settlement, Some(window_handle), cx);
            }
        }
        ShutdownStart::AlreadySettled => {
            apply_shutdown_action(&cleanup, Some(window_handle), cx);
        }
        ShutdownStart::Deferred { .. } => {}
    }
}

pub(crate) fn begin_app_quit_without_window(cleanup: ShutdownCleanup, cx: &mut App) {
    match cleanup.begin(
        ShutdownIntent::QuitApplication,
        native_termination::WINDOW_CLOSE_TIMEOUT,
        std::time::Instant::now(),
    ) {
        ShutdownStart::Wait(wait) => {
            let generation = wait.generation();
            let executor = cx.background_executor().clone();
            let coordinator = cleanup.coordinator().clone();
            let task = cx.spawn(async move |cx| {
                wait.wait(&executor).await;
                cx.update(|app| {
                    if let Some(settlement) = cleanup.settle(generation, std::time::Instant::now())
                    {
                        apply_shutdown_settlement(&cleanup, settlement, None, app);
                    }
                });
            });
            coordinator.borrow_mut().store_task(task);
        }
        ShutdownStart::Immediate { generation } => {
            if let Some(settlement) = cleanup.settle(generation, std::time::Instant::now()) {
                apply_shutdown_settlement(&cleanup, settlement, None, cx);
            }
        }
        ShutdownStart::AlreadySettled => {
            apply_shutdown_action(&cleanup, None, cx);
        }
        ShutdownStart::Deferred { .. } => {}
    }
}
