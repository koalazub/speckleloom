#![forbid(unsafe_code)]

mod gfx;
mod smoke;

use rune::AppHandle;
use rune::tok::{self, type_};
use rune::{App, AppSpec, Cx, El, Runtime, col, text};
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct SmokeProbeState {
    built: bool,
    presented: bool,
    failure: Option<String>,
}

#[derive(Default)]
pub(crate) struct SmokeProbe {
    state: Mutex<SmokeProbeState>,
    changed: Condvar,
}

impl SmokeProbe {
    fn lock(&self) -> std::sync::MutexGuard<'_, SmokeProbeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn built(&self) {
        let mut state = self.lock();
        state.built = true;
        self.changed.notify_all();
    }

    pub(crate) fn presented(&self) {
        let mut state = self.lock();
        state.presented = true;
        self.changed.notify_all();
    }

    pub(crate) fn fail(&self, message: impl Into<String>) {
        let mut state = self.lock();
        if state.failure.is_none() {
            state.failure = Some(message.into());
        }
        self.changed.notify_all();
    }

    pub(crate) fn result(&self) -> Result<(), String> {
        let state = self.lock();
        if let Some(message) = &state.failure {
            return Err(message.clone());
        }
        if state.presented {
            Ok(())
        } else {
            Err("GPU pattern did not present a frame before exit".to_owned())
        }
    }

    fn wait_for_presentation(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        loop {
            if let Some(message) = &state.failure {
                return Err(message.clone());
            }
            if state.presented {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(if state.built {
                    "GPU pattern did not present a frame before timeout".to_owned()
                } else {
                    "GPU pattern engine did not build before timeout".to_owned()
                });
            }
            let (next, _) = self
                .changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }
}

fn new_smoke_probe() -> Arc<SmokeProbe> {
    Arc::new(SmokeProbe::default())
}

fn schedule_auto_quit_verified<S: 'static>(
    handle: AppHandle<S>,
    delay_ms: u64,
    probe: Arc<SmokeProbe>,
) {
    std::thread::spawn(move || {
        match probe.wait_for_presentation(Duration::from_millis(delay_ms)) {
            Ok(()) => std::thread::sleep(Duration::from_millis(250)),
            Err(message) => probe.fail(message),
        }
        handle.quit();
    });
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
    Gpu(String),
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
            Self::Gpu(message) => formatter.write_str(message),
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
    let quit_delay = smoke::native_window_quit_delay_ms();
    let probe = quit_delay.map(|_| new_smoke_probe());
    let app = App::new(spec()).compositor(gfx::Pattern::new(probe.clone()));
    if let Some(delay) = quit_delay
        && let Some(probe) = probe.clone()
    {
        schedule_auto_quit_verified(app.handle(), delay, probe);
    }
    app.run();
    if let Some(probe) = probe {
        probe.result().map_err(SmokeFailure::Gpu)?;
    }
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
