#![forbid(unsafe_code)]

use migration_smoke::smoke;
use migration_smoke::smoke::{
    PresentationFailure, PresentationSubject, PresentationTarget, SmokeProbe,
};
use rune::tok::{self, motion, type_};
use rune::{App, AppSpec, Cx, El, Runtime, col, el, text};
use std::error::Error;
use std::fmt;
use std::sync::Arc;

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
    Presentation(PresentationFailure),
}

impl fmt::Display for SmokeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSwitch => {
                write!(
                    formatter,
                    "{}",
                    PresentationFailure::MissingLayoutTarget(PresentationTarget::Switch)
                )
            }
            Self::Presentation(failure) => failure.fmt(formatter),
        }
    }
}

impl Error for SmokeFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::MissingSwitch => None,
            Self::Presentation(failure) => Some(failure),
        }
    }
}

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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("RUNE_SMOKE_SELF_CHECK").is_some() {
        self_check()?;
        println!("rune-smoke self-check ok");
        return Ok(());
    }
    let quit_delay = smoke::native_window_quit_delay_ms()?;
    let probe = quit_delay.map(|_| Arc::new(SmokeProbe::new(PresentationSubject::RuneWindow)));
    let mut app = App::new(spec());
    if let Some(probe) = probe.clone() {
        let drawn_probe = Arc::clone(&probe);
        let presented_probe = Arc::clone(&probe);
        app = app
            .on_frame_drawn(move |_| drawn_probe.built())
            .on_frame_presented(move |_| presented_probe.presented());
    }
    if let Some(delay) = quit_delay
        && let Some(probe) = probe.clone()
    {
        smoke::schedule_auto_quit_verified(app.handle(), delay, probe);
    }
    app.run();
    if let Some(probe) = probe {
        probe.result().map_err(SmokeFailure::Presentation)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_runtime_lays_out_switch() -> Result<(), SmokeFailure> {
        self_check()
    }
}
