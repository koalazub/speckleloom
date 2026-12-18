use std::{process::ExitCode, sync::Arc, time::Duration};

pub(crate) use capture_protocol_core::configuration;
#[cfg(test)]
pub(crate) use capture_protocol_core::wire;
use prophesee_events::signals::SignalConfig;

#[path = "../runtime_paths.rs"]
mod backend_paths;
#[allow(dead_code)]
#[path = "../diagnostic_category.rs"]
mod diagnostic_category;
#[path = "../native_cleanup_owner.rs"]
mod native_cleanup_owner;
#[path = "../native_configuration.rs"]
mod native_configuration;
#[cfg(test)]
#[path = "../native_display_policy.rs"]
mod native_display_policy;
#[path = "../native_rerun.rs"]
mod native_rerun;
#[cfg(test)]
#[path = "../native_capture_rerun_tests.rs"]
mod rerun_integration_tests;
#[path = "../unix_lifecycle.rs"]
mod unix_lifecycle;

#[path = "capture_native/acquisition.rs"]
mod acquisition;
#[path = "capture_native/configuration.rs"]
mod camera_configuration;
#[path = "capture_native/camera_session.rs"]
mod camera_session;
#[path = "capture_native/control.rs"]
mod control;
#[path = "capture_native/entry.rs"]
mod entry;
#[path = "capture_native/hot_pixel.rs"]
mod hot_pixel;
#[path = "capture_native/interrupts.rs"]
mod interrupts;
#[path = "capture_native/mutex_poison.rs"]
mod mutex_poison;
#[path = "capture_native/output.rs"]
mod output;
#[path = "capture_native/preview.rs"]
mod preview;
#[path = "shared/rate_window.rs"]
mod rate_window;
#[path = "capture_native/raw_recording.rs"]
mod raw_recording;
#[path = "capture_native/recorder_queue.rs"]
mod recorder_queue;
#[path = "capture_native/recorder_worker.rs"]
mod recorder_worker;
#[path = "capture_native/recording_error.rs"]
mod recording_error;
#[path = "capture_native/recording_storage.rs"]
mod recording_storage;
#[path = "capture_native/rerun.rs"]
mod rerun;
#[path = "capture_native/runtime.rs"]
mod runtime;
#[path = "capture_native/session.rs"]
mod session;
#[path = "capture_native/state.rs"]
mod state;

const MAX_CONTROL_PATH_BYTES: usize = 4096;
const OUTPUT_CONTROL_LIMIT: usize = 32;
const OUTPUT_STALL_TIMEOUT: Duration = Duration::from_secs(3);
const DIAGNOSTICS_MIN_INTERVAL: Duration = Duration::from_millis(150);
const LIVE_SIGNAL_CONFIG: SignalConfig = SignalConfig::DEFAULT;

type SessionWake = Arc<dyn Fn() + Send + Sync>;

pub(crate) use preview::DisplayCadence;

fn main() -> ExitCode {
    entry::main()
}

#[cfg(test)]
use camera_configuration::recording_configuration_snapshot;
#[cfg(test)]
use control::WorkerCommand;
#[cfg(test)]
use hot_pixel::HotPixelRecordingEvidence;
#[cfg(test)]
use native_camera::NativeCameraRead;
#[cfg(test)]
use native_recording::NativeRecorder;
#[cfg(test)]
use native_stream_types::{NativeBatch, NativeDeviceInfo};
#[cfg(test)]
use output::{OutputBus, diagnostics_packet};
#[cfg(test)]
use preview::preview_worker;
#[cfg(test)]
use recorder_queue::{RecorderInput, RecorderQueue};
#[cfg(test)]
use recorder_worker::recorder_worker;
#[cfg(test)]
use rerun::{NativeRerunLifecycle, ViewerDeployment, handle_rerun_command, reap_native_rerun};
#[cfg(test)]
use runtime::RecordingRuntime;
#[cfg(test)]
use state::StreamStats;
#[cfg(test)]
use std::{path::PathBuf, sync::Mutex, thread, time::Instant};

#[cfg(test)]
fn route_native_batch(
    batch: &Arc<NativeBatch>,
    session: Option<&native_rerun::NativeRerun>,
    queue: &RecorderQueue,
    recording_requested: &mut bool,
    bus: &OutputBus,
) {
    let mut recording = RecordingRuntime::default();
    if *recording_requested {
        recording.activate_request();
    }
    acquisition::route_native_batch(batch, session, queue, &mut recording, bus);
    *recording_requested = recording.is_requested();
}

#[cfg(test)]
#[path = "capture_native/tests.rs"]
mod tests;
