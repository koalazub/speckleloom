use rune::AppHandle;
use std::{
    env::VarError,
    error::Error,
    fmt::{self, Display, Formatter},
    num::ParseIntError,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PresentationTarget {
    Switch,
    EffectSlot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PresentationSubject {
    RuneWindow,
    GpuPattern,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PresentationFailure {
    MissingLayoutTarget(PresentationTarget),
    FrameNotPresented {
        subject: PresentationSubject,
        built: bool,
        timed_out: bool,
    },
    GpuDeviceLost,
    GpuEngineNotBuilt,
    GpuInitializationPanicked,
    ProbePoisoned,
}

impl Display for PresentationFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match *self {
            Self::MissingLayoutTarget(PresentationTarget::Switch) => {
                formatter.write_str("headless runtime did not lay out the switch")
            }
            Self::MissingLayoutTarget(PresentationTarget::EffectSlot) => {
                formatter.write_str("headless runtime did not lay out the effect slot")
            }
            Self::FrameNotPresented {
                subject: PresentationSubject::RuneWindow,
                built: true,
                timed_out: false,
            } => {
                formatter.write_str("rune window drew a frame but did not present one before exit")
            }
            Self::FrameNotPresented {
                subject: PresentationSubject::RuneWindow,
                built: false,
                timed_out: false,
            } => formatter.write_str("rune window did not build and draw a frame before exit"),
            Self::FrameNotPresented {
                subject: PresentationSubject::RuneWindow,
                built: true,
                timed_out: true,
            } => formatter
                .write_str("rune window drew a frame but did not present it before timeout"),
            Self::FrameNotPresented {
                subject: PresentationSubject::RuneWindow,
                built: false,
                timed_out: true,
            } => formatter.write_str("rune window did not build and draw a frame before timeout"),
            Self::FrameNotPresented {
                subject: PresentationSubject::GpuPattern,
                built: false,
                timed_out: true,
            } => formatter.write_str("GPU pattern engine did not build before timeout"),
            Self::FrameNotPresented {
                subject: PresentationSubject::GpuPattern,
                timed_out: true,
                ..
            } => formatter.write_str("GPU pattern did not present a frame before timeout"),
            Self::FrameNotPresented {
                subject: PresentationSubject::GpuPattern,
                timed_out: false,
                ..
            } => formatter.write_str("GPU pattern did not present a frame before exit"),
            Self::GpuDeviceLost => {
                formatter.write_str("GPU device was lost before the pattern engine was ready")
            }
            Self::GpuEngineNotBuilt => formatter.write_str("GPU pattern engine could not be built"),
            Self::GpuInitializationPanicked => {
                formatter.write_str("GPU pattern engine panicked during initialization")
            }
            Self::ProbePoisoned => formatter.write_str("smoke probe mutex was poisoned"),
        }
    }
}

impl Error for PresentationFailure {}

#[derive(Debug)]
pub(super) enum QuitDelayError {
    EnvironmentNotUnicode {
        name: &'static str,
        source: VarError,
    },
    InvalidNumber {
        value: String,
        source: ParseIntError,
    },
}

impl Display for QuitDelayError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::EnvironmentNotUnicode { name, source } => {
                write!(formatter, "{name} is not valid Unicode: {source}")
            }
            Self::InvalidNumber { value, source } => {
                write!(
                    formatter,
                    "RUNE_SMOKE_QUIT_MS value {value:?} is not an unsigned integer: {source}"
                )
            }
        }
    }
}

impl Error for QuitDelayError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::EnvironmentNotUnicode { source, .. } => Some(source),
            Self::InvalidNumber { source, .. } => Some(source),
        }
    }
}

pub(super) fn native_window_quit_delay_ms() -> Result<Option<u64>, QuitDelayError> {
    match std::env::var("RUNE_SMOKE_NATIVE_WINDOW") {
        Ok(value) if value == "1" => {}
        Ok(_) | Err(VarError::NotPresent) => return Ok(None),
        Err(source @ VarError::NotUnicode(_)) => {
            return Err(QuitDelayError::EnvironmentNotUnicode {
                name: "RUNE_SMOKE_NATIVE_WINDOW",
                source,
            });
        }
    }
    match std::env::var("RUNE_SMOKE_QUIT_MS") {
        Ok(value) => {
            let delay = value
                .parse::<u64>()
                .map_err(|source| QuitDelayError::InvalidNumber {
                    value: value.clone(),
                    source,
                })?;
            Ok(Some(delay))
        }
        Err(VarError::NotPresent) => Ok(Some(5000)),
        Err(source @ VarError::NotUnicode(_)) => Err(QuitDelayError::EnvironmentNotUnicode {
            name: "RUNE_SMOKE_QUIT_MS",
            source,
        }),
    }
}

#[derive(Default)]
struct SmokeProbeState {
    built: bool,
    presented: bool,
    failure: Option<PresentationFailure>,
}

pub(crate) struct SmokeProbe {
    subject: PresentationSubject,
    state: Mutex<SmokeProbeState>,
    changed: Condvar,
}

impl SmokeProbe {
    pub(crate) fn new(subject: PresentationSubject) -> Self {
        Self {
            subject,
            state: Mutex::new(SmokeProbeState::default()),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, SmokeProbeState>, PresentationFailure> {
        match self.state.lock() {
            Ok(state) => Ok(state),
            Err(_) => Err(PresentationFailure::ProbePoisoned),
        }
    }

    pub(crate) fn built(&self) {
        match self.lock() {
            Ok(mut state) => {
                state.built = true;
                self.changed.notify_all();
            }
            Err(_) => self.changed.notify_all(),
        }
    }

    pub(crate) fn presented(&self) {
        match self.lock() {
            Ok(mut state) => {
                state.presented = true;
                self.changed.notify_all();
            }
            Err(_) => self.changed.notify_all(),
        }
    }

    pub(crate) fn fail(&self, failure: PresentationFailure) {
        match self.lock() {
            Ok(mut state) => {
                if state.failure.is_none() {
                    state.failure = Some(failure);
                }
                self.changed.notify_all();
            }
            Err(_) => self.changed.notify_all(),
        }
    }

    pub(crate) fn result(&self) -> Result<(), PresentationFailure> {
        let state = self.lock()?;
        if let Some(failure) = state.failure {
            return Err(failure);
        }
        if state.presented {
            Ok(())
        } else {
            Err(PresentationFailure::FrameNotPresented {
                subject: self.subject,
                built: state.built,
                timed_out: false,
            })
        }
    }

    fn wait_for_presentation(&self, timeout: Duration) -> Result<(), PresentationFailure> {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock()?;
        loop {
            if let Some(failure) = state.failure {
                return Err(failure);
            }
            if state.presented {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(PresentationFailure::FrameNotPresented {
                    subject: self.subject,
                    built: state.built,
                    timed_out: true,
                });
            }
            let (next, _) = match self.changed.wait_timeout(state, deadline - now) {
                Ok(result) => result,
                Err(_) => return Err(PresentationFailure::ProbePoisoned),
            };
            state = next;
        }
    }
}

pub(super) fn schedule_auto_quit_verified<S: 'static>(
    handle: AppHandle<S>,
    delay_ms: u64,
    probe: Arc<SmokeProbe>,
) {
    std::thread::spawn(move || {
        match probe.wait_for_presentation(Duration::from_millis(delay_ms)) {
            Ok(()) => std::thread::sleep(Duration::from_millis(250)),
            Err(failure) => probe.fail(failure),
        }
        handle.quit();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[test]
    fn probe_reports_typed_timeout_and_failure() -> Result<(), PresentationFailure> {
        let probe = SmokeProbe::new(PresentationSubject::RuneWindow);
        assert!(matches!(
            probe.wait_for_presentation(Duration::ZERO),
            Err(PresentationFailure::FrameNotPresented {
                subject: PresentationSubject::RuneWindow,
                built: false,
                timed_out: true,
            })
        ));
        assert!(matches!(
            probe.result(),
            Err(PresentationFailure::FrameNotPresented {
                subject: PresentationSubject::RuneWindow,
                built: false,
                timed_out: false,
            })
        ));
        probe.fail(PresentationFailure::GpuDeviceLost);
        assert!(matches!(
            probe.result(),
            Err(PresentationFailure::GpuDeviceLost)
        ));
        probe.presented();
        assert!(matches!(
            probe.result(),
            Err(PresentationFailure::GpuDeviceLost)
        ));
        Ok(())
    }

    #[test]
    fn probe_reports_poison_without_recovering_guard() {
        let probe = Arc::new(SmokeProbe::new(PresentationSubject::GpuPattern));
        let poisoned = Arc::clone(&probe);
        let outcome = catch_unwind(AssertUnwindSafe(move || match poisoned.lock() {
            Ok(_guard) => std::panic::resume_unwind(Box::new("poison probe lock")),
            Err(_) => {}
        }));
        assert!(outcome.is_err());
        assert!(matches!(
            probe.result(),
            Err(PresentationFailure::ProbePoisoned)
        ));
        assert!(matches!(
            probe.wait_for_presentation(Duration::ZERO),
            Err(PresentationFailure::ProbePoisoned)
        ));
    }

    #[test]
    fn quit_delay_error_preserves_parse_source() -> Result<(), Box<dyn std::error::Error>> {
        let value = "not-a-number";
        let error = match value.parse::<u64>() {
            Ok(_) => {
                return Err(std::io::Error::other("fixture must fail integer parsing").into());
            }
            Err(source) => QuitDelayError::InvalidNumber {
                value: value.to_owned(),
                source,
            },
        };
        assert!(matches!(
            &error,
            QuitDelayError::InvalidNumber { value, .. } if value.as_str() == "not-a-number"
        ));
        let Some(source) = error.source() else {
            return Err(
                std::io::Error::other("quit delay error must preserve parse source").into(),
            );
        };
        assert!(source.downcast_ref::<std::num::ParseIntError>().is_some());
        Ok(())
    }
}
