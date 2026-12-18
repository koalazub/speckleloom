use rune::{App, AppSpec};

use crate::rune_app::{preview, shell, state::AppState};

pub fn spec() -> AppSpec<AppState> {
    AppSpec {
        min_size: Some((640.0, 480.0)),
        setup: Some(AppState::setup),
        poll: Some(AppState::poll),
        on_key: Some(AppState::on_key),
        ..AppSpec::new(
            "Prophesee Capture",
            (1100.0, 800.0),
            AppState::default,
            shell::view,
        )
    }
}

pub fn app() -> App<AppState> {
    preview::attach(App::new(spec()).window_key("capture"))
}

pub fn run() {
    app().run();
}
