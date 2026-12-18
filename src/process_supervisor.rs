use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    fmt::{Display, Formatter},
    future::Future,
    io::{BufRead, BufReader},
    path::PathBuf,
    pin::Pin,
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    task::{Context as TaskContext, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use crate::capture_protocol::{
    self, Diagnostics, HotPixelBaselineReport, HotPixelCandidateReport, UiCommand,
    configuration::{self, ConfigurationState, Evk4DeviceCapabilities},
    recording_context::{self, RecordingContext},
};
use crate::command_state::ControlDeliveryFailure;
use crate::replay_analysis_ui::{
    ReplayAnalysisProgressEvent, ReplayAnalysisReady, ReplayAnalysisRequest, ReplayAnalysisResult,
    ReplayExportCancelRequest, ReplayOperation,
};
use crate::session_diagnostics::{MAX_SESSION_DIAGNOSTICS, SessionDiagnostic};
use native_stream_types::{HotPixelProfile, PixelMaskProfileError};

mod bench;
mod calibrated_recording;
mod control_pipe;
mod hot_pixel;
mod lifecycle;
mod notifications;
mod recording_preparation;
mod replay;
mod snapshot;
mod worker;

pub use bench::*;
pub use calibrated_recording::*;
pub use hot_pixel::*;
pub use lifecycle::*;
pub use notifications::*;
pub use recording_preparation::*;
pub use replay::*;
pub use snapshot::*;
pub use supervisor_core::{SupervisorWake as WakeReason, WakeSet};
pub use worker::*;

use control_pipe::ControlPipe;

pub(super) fn duration_ns(duration: Duration) -> u64 {
    match u64::try_from(duration.as_nanos()) {
        Ok(nanos) => nanos,
        Err(_) => u64::MAX,
    }
}

pub(super) fn elapsed_ns(origin: Instant, now: Instant) -> u64 {
    duration_ns(now.saturating_duration_since(origin))
}

#[cfg(test)]
#[path = "process_supervisor/cleanup_tests.rs"]
mod cleanup_tests;

#[cfg(test)]
#[path = "process_supervisor/recording_context_tests.rs"]
mod recording_context_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod camera_configuration_supervisor_tests;
