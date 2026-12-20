use std::cell::Cell;
use std::ffi::OsString;
use std::path::PathBuf;
use std::rc::Rc;

use rune::{App, AppSpec, CloseResponse, Cx, El, KeyEvent, QuitReason, QuitResponse, Tx, Waker};

use crate::rune_app::{
    bridge::ShutdownIntent,
    headless,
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
        scenes: headless::SCENES,
        ..AppSpec::new(
            windows::PRIMARY_TITLE,
            windows::PRIMARY_SIZE,
            AppState::default,
            root_view,
        )
    }
}

pub fn app() -> App<AppState> {
    build_app(
        || {
            let mut state = AppState::default();
            let preferences_path = settings::preferences_file_path();
            if let Err(error) = state.settings.load_from_path(preferences_path) {
                state.settings.note(error.to_string());
            }
            state
        },
        true,
    )
}

pub fn headless_app(state: AppState) -> App<AppState> {
    build_app(move || state, false)
}

fn build_app(init: impl FnOnce() -> AppState + 'static, attach_handle: bool) -> App<AppState> {
    let base = preview::attach(
        App::new(spec())
            .chrome(windows::STANDARD_CHROME)
            .window_key(windows::WindowKey::CAPTURE.as_str()),
    );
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
        let mut state = init();
        if attach_handle {
            state.windows.attach_app_handle(init_handle);
        }
        if let Some(error) = init_error.take() {
            state.windows.record_menu_error(error);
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
    .on_focus(on_focus)
    .standard_menus()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CliAction {
    McpServer,
    VoiceCommands,
    BenchProbe,
}

fn cli_action(args: &[OsString]) -> Option<CliAction> {
    if crate::mcp_server::invocation_requests_server(args) {
        return Some(CliAction::McpServer);
    }
    if crate::voice_commands::invocation_requests_voice_commands(args) {
        return Some(CliAction::VoiceCommands);
    }
    if args.iter().any(|arg| arg.to_str() == Some("--bench-probe")) {
        return Some(CliAction::BenchProbe);
    }
    None
}

pub fn run() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if let Some(action) = cli_action(&args) {
        match action {
            CliAction::McpServer => std::process::exit(crate::mcp_server::run()),
            CliAction::VoiceCommands => std::process::exit(crate::voice_commands::run()),
            CliAction::BenchProbe => {
                for line in native_instruments::bench_probe::report() {
                    println!("{line}");
                }
                std::process::exit(0);
            }
        }
    }
    app().run();
}

fn app_setup(state: &mut AppState, waker: Waker) {
    AppState::setup(state, waker);
    state.windows.on_setup();
    if !crate::rune_app::state::headless_runtime_active() {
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
}

fn app_poll(state: &mut AppState, clock: f64, tx: &mut Tx) -> bool {
    let state_changed = AppState::poll(state, clock, tx);
    let windows_changed = state.windows.poll(clock, tx);
    let scene_changed = headless::poll_scene_motion(state, clock, tx);
    state_changed || windows_changed || scene_changed
}

fn app_on_key(state: &mut AppState, event: &KeyEvent, tx: &mut Tx) -> bool {
    AppState::on_key(state, event, tx)
}

fn on_focus(state: &mut AppState, focused: bool, _tx: &mut Tx) {
    state.set_voice_window_active(focused);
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
    use std::ffi::OsString;

    use super::{CliAction, build_app, cli_action, headless_app, spec};
    use crate::rune_app::{state::AppState, windows};

    #[test]
    fn primary_spec_registers_hooks_and_window_geometry() {
        let spec = spec();
        assert_eq!(&*spec.title, "Prophesee Capture");
        assert_eq!(spec.size, (1100.0, 800.0));
        assert_eq!(spec.min_size, Some((640.0, 480.0)));
        assert!(spec.setup.is_some());
        assert!(spec.poll.is_some());
        assert!(spec.on_key.is_some());
        assert_eq!(spec.scenes.len(), super::headless::HeadlessScene::ALL.len());
    }

    #[test]
    fn primary_app_builder_uses_standard_native_chrome() {
        let app = build_app(AppState::default, true);
        assert_eq!(app.chrome, windows::STANDARD_CHROME);
        assert!(!app.chrome.full_size_content);
        assert!(app.chrome.traffic_lights.is_none());
        assert!(!app.chrome.drag_regions);
        assert_eq!(app.chrome.titlebar_inset(), 0.0);
        assert!(app.chrome.traffic_light_rects().is_none());
        let headless = headless_app(AppState::default());
        assert_eq!(headless.chrome, windows::STANDARD_CHROME);
    }

    #[test]
    fn cli_dispatch_parses_legacy_tool_flags_before_gui_startup() {
        assert_eq!(cli_action(&[OsString::from("prophesee-capture")]), None);
        assert_eq!(
            cli_action(&[
                OsString::from("prophesee-capture"),
                OsString::from(crate::mcp_server::MCP_SERVER_FLAG),
            ]),
            Some(CliAction::McpServer)
        );
        assert_eq!(
            cli_action(&[
                OsString::from("prophesee-capture"),
                OsString::from(crate::voice_commands::VOICE_COMMANDS_FLAG),
            ]),
            Some(CliAction::VoiceCommands)
        );
        assert_eq!(
            cli_action(&[
                OsString::from("prophesee-capture"),
                OsString::from("--bench-probe"),
            ]),
            Some(CliAction::BenchProbe)
        );
    }
}
