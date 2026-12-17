#![forbid(unsafe_code)]

mod gfx;
mod smoke;

use rune::tok::{self, type_};
use rune::{App, AppSpec, Cx, El, Runtime, col, text};
use std::fmt;

#[derive(Default)]
struct State;

fn view(_: &State, _: &mut Cx<State>) -> El {
    let t = tok::theme(true);
    col()
        .w_full()
        .h_full()
        .center()
        .gap(12.0)
        .fill(t.bg)
        .child(text("Rune GPU smoke").font(type_::TITLE).color(t.text))
        .child(
            rune::effect(gfx::SLOT)
                .key("pattern")
                .size(gfx::WIDTH, gfx::HEIGHT),
        )
}

fn spec() -> AppSpec<State> {
    AppSpec::<State> {
        scenes: &[("on", |_| {})],
        ..AppSpec::new("Rune GPU Smoke", (400.0, 300.0), State::default, view)
    }
}

#[derive(Debug)]
enum SmokeFailure {
    MissingEffectSlot,
}

impl fmt::Display for SmokeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEffectSlot => {
                write!(
                    formatter,
                    "headless runtime did not lay out the effect slot"
                )
            }
        }
    }
}

impl std::error::Error for SmokeFailure {}

fn self_check() -> Result<(), SmokeFailure> {
    let env = rune::Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut runtime = Runtime::new(State, view, (400.0, 300.0), env);
    runtime.frame(0.0);
    if runtime.presented("pattern").is_none() {
        return Err(SmokeFailure::MissingEffectSlot);
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("RUNE_SMOKE_SELF_CHECK").is_some() {
        self_check()?;
        println!("rune-gpu-smoke self-check ok");
        return Ok(());
    }
    let app = App::new(spec()).compositor(gfx::Pattern::new());
    if let Some(delay) = smoke::native_window_quit_delay_ms() {
        smoke::schedule_auto_quit(app.handle(), delay);
    }
    app.run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_runtime_lays_out_effect_slot() {
        assert!(self_check().is_ok());
    }
}
