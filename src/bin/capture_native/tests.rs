use super::*;
use crate::{
    acquisition::{CameraReadProgress, CaptureWorkers},
    camera_configuration::{
        CameraConfigurationState, ConfigurationReconcileError, DisplayCall,
        PendingDisplayConfiguration, PendingSensorConfiguration, RecordingConfigurationError,
        SensorCall, camera_reopen_block_reason, reconcile_configuration_submission_result,
        reconcile_display_call, recording_configuration_snapshot,
        recording_freezes_sensor_configuration, recording_start_configuration,
    },
    camera_session::NativeWorkerFailure,
    control::*,
    entry::*,
    hot_pixel::*,
    interrupts::*,
    native_configuration,
    output::*,
    preview::*,
    rate_window::*,
    raw_recording::*,
    recorder_queue::*,
    recorder_worker::{
        RecordingCamera, RecordingStart, RecordingStartQueueError, finish_recording,
        queue_recording_start_typed, queue_recording_start_with_context, recorder_worker,
        reject_recording_start,
    },
    recording_error::{
        CameraTerminalFailure, CameraTerminalFailureKind, DerivedOutputFailure,
        NativeFinalizeFailureKind, RawFinalizeFailure, RawFinalizeFailureKind,
        RecordingFailureScope, RecordingLifecycleError, RecordingStartFailure,
        RecordingStartFailureCause, RecordingStartFailureKind,
    },
    recording_storage::ProductionRecordingStorage,
    rerun::*,
    runtime::RecordingRuntime,
    session::SessionStatus,
    state::*,
};
use capture_protocol_core::{configuration, recording_context, wire};
use native_acquisition::RecordingStorage as _;
use native_camera::{
    CameraModelId, NATIVE_TRANSPORT_BUDGET, NativeAcquisitionError, NativeConfigurationCallStatus,
    NativeConfigurationError, NativeConfigurationSubmission, NativeConfigurationTicket,
    NativeEvt3State, NativeRawAdmissionFailure, NativeRawAdmissionFailureKind,
    NativeRawBlockReceipt, NativeRawSinkTelemetry, NativeTransportTelemetry,
};
use native_raw_evt3::{
    AdmissionError, AttachmentKind, IncompleteReason, RawEvt3Outcome, RawEvt3PoolConfig,
    RawEvt3Receipt, RawEvt3Writer, SensorClockStartMicros, SourceKind, SourceModel,
};
use native_recording::NativeRecorder;
use native_stream_types::{
    HotPixelDetectionProfile, HotPixelProfile, MAX_NATIVE_BATCH_EVENTS, MAX_NATIVE_RECORDING_BYTES,
    NativeBatch, NativeDeviceInfo, NativeRecordingConfiguration, PiezoBatch, PiezoSample,
    PixelMaskEncoding, PixelMaskProfile, SensorGeometry,
};
use std::{
    collections::BTreeMap,
    env, io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

include!("tests_part1.rs");
include!("tests_part2.rs");
include!("tests_part3.rs");
include!("tests_part4.rs");
include!("tests_part5.rs");
include!("tests_part6.rs");
