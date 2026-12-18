use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use rune::{App, AppSpec, CloseResponse, Cx, El, KeyEvent, QuitReason, QuitResponse, Tx, Waker};

use crate::rune_app::{
    bridge::ShutdownIntent,
    menus::{self, MenuState, MenuSyncError},
    preview, settings, shell,
    state::AppState,
    windows::{self, GateDecision},
};

pub fn spec() -> AppSpec<AppState> {
    AppSpec {
        min_size: Some(windows::PRIMARY_MIN_SIZE),
        setup: Some(app_setup),
        poll: Some(app_poll),
        on_key: Some(app_on_key),
        ..AppSpec::new(
            windows::PRIMARY_TITLE,
            windows::PRIMARY_SIZE,
            AppState::default,
            root_view,
        )
    }
}

pub fn app() -> App<AppState> {
    let base = preview::attach(App::new(spec()).window_key(windows::WindowKey::CAPTURE.as_str()));
    let handle = base.handle();
    let startup_error: Rc<Cell<Option<MenuSyncError>>> = Rc::new(Cell::new(None));
    let base = match menus::menu_items(&MenuState::default()) {
        Ok(items) => items
            .into_iter()
            .fold(base, |app, item| app.menu_item(item)),
        Err(error) => {
            startup_error.set(Some(error));
            base
        }
    };
    let init_handle = handle.clone();
    let init_error = Rc::clone(&startup_error);
    let app = base.init(move || {
        let mut state = AppState::default();
        state.windows.attach_app_handle(init_handle);
        if let Some(error) = init_error.take() {
            state.windows.record_menu_error(error);
        }
        let preferences_path = settings::preferences_file_path();
        if let Err(error) = state.settings.load_from_path(preferences_path) {
            state.settings.note(error.to_string());
        }
        state
    });
    let ready_handle = handle;
    app.on_ready(move |_window| {
        ready_handle.update(|state: &mut AppState, _tx: &mut Tx| {
            state.windows.mark_primary_ready(true);
        });
    })
    .on_close_request(on_close_request)
    .on_quit_request_with_reason(on_quit_request)
    .on_quit(on_quit)
    .on_open_files(on_open_files)
    .on_file_drag(on_file_drag)
    .standard_menus()
}

pub fn run() {
    app().run();
}

fn app_setup(state: &mut AppState, waker: Waker) {
    AppState::setup(state, waker);
    state.windows.on_setup();
    let usb_handle = state.windows.app_handle_for_platform();
    if let Some(handle) = usb_handle {
        let install_result = crate::native_usb::install(move |event| {
            super::integration::record_usb_event(event);
            handle.wake();
        });
        if let Err(error) = install_result {
            state
                .shell
                .set_status(format!("USB watcher unavailable: {error}"));
        }
    }
}

fn app_poll(state: &mut AppState, clock: f64, tx: &mut Tx) -> bool {
    let state_changed = AppState::poll(state, clock, tx);
    let windows_changed = state.windows.poll(clock, tx);
    state_changed || windows_changed
}

fn app_on_key(state: &mut AppState, event: &KeyEvent, tx: &mut Tx) -> bool {
    AppState::on_key(state, event, tx)
}

fn root_view(state: &AppState, cx: &mut Cx<AppState>) -> El {
    shell::view(state, cx).on_drop_files(|state: &mut AppState, paths: &[PathBuf], _tx: &mut Tx| {
        if let Err(error) = state.windows.route_dropped_files(paths) {
            state.windows.note_command_overflow(error);
        }
    })
}

fn on_close_request(state: &mut AppState, tx: &mut Tx) -> CloseResponse {
    let action = state
        .bridge_mut()
        .request_shutdown(ShutdownIntent::CloseWindow, tx.clock());
    match action {
        crate::rune_app::bridge::ShutdownAction::Approved => CloseResponse::Close,
        crate::rune_app::bridge::ShutdownAction::Wait => CloseResponse::Defer,
        crate::rune_app::bridge::ShutdownAction::Rejected(_)
        | crate::rune_app::bridge::ShutdownAction::None => {
            if state.windows.handle_close_request(tx.clock()) == GateDecision::Allow {
                CloseResponse::Close
            } else {
                CloseResponse::Defer
            }
        }
    }
}

fn on_quit_request(state: &mut AppState, reason: QuitReason, tx: &mut Tx) -> QuitResponse {
    if reason == QuitReason::SessionEnd {
        return QuitResponse::Quit;
    }
    let action = state
        .bridge_mut()
        .request_shutdown(ShutdownIntent::QuitApplication, tx.clock());
    match action {
        crate::rune_app::bridge::ShutdownAction::Approved => QuitResponse::Quit,
        crate::rune_app::bridge::ShutdownAction::Wait => QuitResponse::Defer,
        crate::rune_app::bridge::ShutdownAction::Rejected(_)
        | crate::rune_app::bridge::ShutdownAction::None => {
            if state.windows.handle_quit_request(tx.clock(), reason) == GateDecision::Allow {
                QuitResponse::Quit
            } else {
                QuitResponse::Defer
            }
        }
    }
}

fn on_quit(state: &mut AppState, tx: &mut Tx) {
    state.windows.note_quit_accepted(tx);
    if let Err(error) = crate::native_usb::remove() {
        eprintln!("native USB watcher could not be removed during quit: {error}");
    }
}

fn on_open_files(state: &mut AppState, paths: &[PathBuf], _tx: &mut Tx) {
    if let Err(error) = state.windows.route_opened_files(paths) {
        state.windows.note_command_overflow(error);
    }
}

fn on_file_drag(state: &mut AppState, active: bool, _tx: &mut Tx) {
    state.windows.set_file_drag_active(active);
}

#[cfg(test)]
mod tests {
    use super::spec;

    #[test]
    fn primary_spec_registers_hooks_and_window_geometry() {
        let spec = spec();
        assert_eq!(&*spec.title, "Prophesee Capture");
        assert_eq!(spec.size, (1100.0, 800.0));
        assert_eq!(spec.min_size, Some((640.0, 480.0)));
        assert!(spec.setup.is_some());
        assert!(spec.poll.is_some());
        assert!(spec.on_key.is_some());
    }
}
