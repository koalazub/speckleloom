#![forbid(unsafe_code)]

mod gfx;

use migration_smoke::smoke::{
    self, PresentationFailure, PresentationSubject, PresentationTarget, SmokeProbe,
};
use rune::tok::{self, type_};
use rune::{App, AppSpec, Cx, El, Runtime, col, text};
use std::error::Error;
use std::fmt;
use std::sync::Arc;

fn new_smoke_probe() -> Arc<SmokeProbe> {
    Arc::new(SmokeProbe::new(PresentationSubject::GpuPattern))
}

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
    Presentation(PresentationFailure),
}

impl fmt::Display for SmokeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEffectSlot => {
                write!(
                    formatter,
                    "{}",
                    PresentationFailure::MissingLayoutTarget(PresentationTarget::EffectSlot)
                )
            }
            Self::Presentation(failure) => failure.fmt(formatter),
        }
    }
}

impl Error for SmokeFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::MissingEffectSlot => None,
            Self::Presentation(failure) => Some(failure),
        }
    }
}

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
    let quit_delay = smoke::native_window_quit_delay_ms()?;
    let probe = quit_delay.map(|_| new_smoke_probe());
    let app = App::new(spec()).compositor(gfx::Pattern::new(probe.clone()));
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
    fn headless_runtime_lays_out_effect_slot() -> Result<(), SmokeFailure> {
        self_check()
    }
}
