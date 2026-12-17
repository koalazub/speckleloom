#![forbid(unsafe_code)]

mod smoke;

use rune::AppHandle;
use rune::tok::{self, motion, type_};
use rune::{App, AppSpec, Cx, El, Runtime, col, el, text};
use std::fmt;
use std::time::Duration;

#[derive(Default)]
struct State {
    on: bool,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let t = tok::theme(true);
    let label = text(if s.on {
        "Rune smoke on"
    } else {
        "Rune smoke off"
    })
    .font(type_::TITLE)
    .color(t.text);
    let knob = el()
        .key("knob")
        .size(18.0, 18.0)
        .radius(9.0)
        .fill(t.knob)
        .absolute(if s.on { 18.0 } else { 2.0 }, 2.0);
    let switch = el()
        .key("switch")
        .role("switch")
        .label("Rune smoke")
        .checked(s.on)
        .focusable(true)
        .size(38.0, 22.0)
        .radius(11.0)
        .fill(if s.on {
            tok::accent(0, true)
        } else {
            t.control_off
        })
        .motion(motion::SNAPPY)
        .on_press(|s: &mut State| s.on = !s.on)
        .child(knob);
    col()
        .w_full()
        .h_full()
        .center()
        .gap(16.0)
        .fill(t.bg)
        .child(label)
        .child(switch)
}

fn spec() -> AppSpec<State> {
    AppSpec::<State> {
        scenes: &[("on", |s| s.on = true)],
        ..AppSpec::new("Rune Smoke", (320.0, 200.0), State::default, view)
    }
}

#[derive(Debug)]
enum SmokeFailure {
    MissingSwitch,
}

impl fmt::Display for SmokeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSwitch => write!(formatter, "headless runtime did not lay out the switch"),
        }
    }
}

impl std::error::Error for SmokeFailure {}

fn self_check() -> Result<(), SmokeFailure> {
    let env = rune::Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut runtime = Runtime::new(State::default(), view, (320.0, 200.0), env);
    runtime.frame(0.0);
    if runtime.presented("switch").is_none() {
        return Err(SmokeFailure::MissingSwitch);
    }
    Ok(())
}

fn schedule_auto_quit<S: 'static>(handle: AppHandle<S>, delay_ms: u64) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(delay_ms));
        handle.quit();
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("RUNE_SMOKE_SELF_CHECK").is_some() {
        self_check()?;
        println!("rune-smoke self-check ok");
        return Ok(());
    }
    let app = App::new(spec());
    if let Some(delay) = smoke::native_window_quit_delay_ms() {
        schedule_auto_quit(app.handle(), delay);
    }
    app.run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_runtime_lays_out_switch() {
        assert!(self_check().is_ok());
    }
}
