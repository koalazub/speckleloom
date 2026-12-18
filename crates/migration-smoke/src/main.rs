#![forbid(unsafe_code)]

mod smoke;

use rune::AppHandle;
use rune::tok::{self, motion, type_};
use rune::{App, AppSpec, Cx, El, Runtime, col, el, text};
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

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
    Presentation(String),
}

impl fmt::Display for SmokeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSwitch => write!(formatter, "headless runtime did not lay out the switch"),
            Self::Presentation(message) => formatter.write_str(message),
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

#[derive(Default)]
struct SmokeProbeState {
    built: bool,
    presented: bool,
    failure: Option<String>,
}

#[derive(Default)]
struct SmokeProbe {
    state: Mutex<SmokeProbeState>,
    changed: Condvar,
}

impl SmokeProbe {
    fn lock(&self) -> std::sync::MutexGuard<'_, SmokeProbeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn built(&self) {
        let mut state = self.lock();
        state.built = true;
        self.changed.notify_all();
    }

    fn presented(&self) {
        let mut state = self.lock();
        state.presented = true;
        self.changed.notify_all();
    }

    fn fail(&self, message: impl Into<String>) {
        let mut state = self.lock();
        if state.failure.is_none() {
            state.failure = Some(message.into());
        }
        self.changed.notify_all();
    }

    fn result(&self) -> Result<(), String> {
        let state = self.lock();
        if let Some(message) = &state.failure {
            return Err(message.clone());
        }
        if state.presented {
            Ok(())
        } else if state.built {
            Err("rune window drew a frame but did not present one before exit".to_owned())
        } else {
            Err("rune window did not build and draw a frame before exit".to_owned())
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
                    "rune window drew a frame but did not present it before timeout".to_owned()
                } else {
                    "rune window did not build and draw a frame before timeout".to_owned()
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("RUNE_SMOKE_SELF_CHECK").is_some() {
        self_check()?;
        println!("rune-smoke self-check ok");
        return Ok(());
    }
    let quit_delay = smoke::native_window_quit_delay_ms();
    let probe = quit_delay.map(|_| Arc::new(SmokeProbe::default()));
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
        schedule_auto_quit_verified(app.handle(), delay, probe);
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
    fn headless_runtime_lays_out_switch() {
        assert!(self_check().is_ok());
    }
}
