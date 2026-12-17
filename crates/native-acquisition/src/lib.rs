mod camera;
mod category;
mod config;
mod display_policy;
mod hot_pixel;
mod output;
mod piezo;
mod pipeline;
mod ports;
mod preview;
mod queue;
mod recording;
mod time;

pub use camera::{
    CameraCapabilities, CameraCatalog, CameraConfigurationCallStatus,
    CameraConfigurationDecision, CameraConfigurationRuntime, CameraConfigurationState,
    CameraConfigurationSubmission, CameraConfigurationTicket, CameraConnection,
    CameraDeviceEnumerator, CameraDiscoveryError, CameraFailureClass, CameraIdentity,
    CameraModelId, CameraProbeOutcome, CameraReconcileAction, CameraReconcileTrigger,
    CameraReconciler, CameraSelector, CameraSessionCore, CameraSessionState, CameraSupport,
    CameraTopology, CameraUsbSpeed, DisplayCall, DiscoveredCamera, EnumeratedCamera,
    PendingDisplayConfiguration, PendingSensorConfiguration, ReconcileGeneration, SensorCall,
    camera_reopen_block_reason, recording_freezes_sensor_configuration,
};
pub use category::FailureCategory;
pub use config::{
    BiasField, ConfigurationError, ConfigurationState, DeviceSensorConfiguration, RecordingState,
    RingConfiguration, SensorMaskField, TransportOptions, VisualizationSettings,
    driver_call_returned_state, failed_state, initial_state_from_sensor, native_transport_options,
    next_session_generation, pending_state, rejected_state, reopened_state_from_sensor,
    session_generation_from_nanoseconds, unchanged_sensor_state,
    validate_visualization_settings,
};
pub use display_policy::{
    AdjustmentReason, AppliedDisplay, AppliedWindow, AutomaticDisplayController,
    AutomaticDisplayState, DisplayObjective, DisplayPolicy, DisplayPolicyError,
    DisplayProvenance, DisplayReason, DisplayWindowBounds, ManualDisplay, PolicyProvenance,
};
pub use hot_pixel::{
    HotPixelBaselineReport, HotPixelBaselineStatus, HotPixelCandidate, HotPixelDetector,
    HotPixelEvidenceState, HotPixelGeometryError, HotPixelProfileState,
    HotPixelRecordingEvidence, HotPixelRuntime, hot_pixel_baseline_metadata,
    hot_pixel_report_packet,
};
pub use output::{
    DiagnosticsCoalescerCore, DiagnosticsCounters, DiagnosticsPriority, DiagnosticsScheduled,
    DiagnosticsTicket, OutputBusCore, OutputFailure, OutputItem, OutputLimits,
};
pub use piezo::{
    BATCH_CAPACITY, BATCH_MAX_AGE, BatchBuffers, CHANNEL_CAPACITY, LineBuffer, PiezoCore,
    PiezoCoreError, PiezoLink, PiezoMachine, PiezoPhase, PiezoStep, PiezoStepOutput, READ_TIMEOUT,
    READ_BUFFER_BYTES, READY_TIMEOUT, RECYCLE_CAPACITY, ReaderClock, ReaderWaiter,
    SystemReaderClock, TICKS_PERIOD_US, TickUnwrapper, parse_sample_line,
};
pub use pipeline::{
    AcquisitionCore, AcquisitionCounters, BatchRouting, DIAGNOSTIC_INTERVAL_US, PiezoDrainOutcome,
    RERUN_QUEUE_BYTES_LIMIT, RerunActor, RerunCommand, RerunLifecycle, VisualizationState,
};
pub use ports::{
    AcquisitionFailure, AcquisitionFailureKind, CameraBlock, CameraDecoder,
    CameraOpenErrorKind, CameraOpenFailure, CameraRuntime, CameraRuntimeEvent, CapturedBatch,
    Evt3StateSnapshot, McapStorageReceipt, RawBlockReceipt, RawStorageAbort, RawStorageReceipt,
    RecordedStorageBatch, RecordingStorage, RecordingStorageError, RecordingStorageHandle,
    RecordingStorageRequest, StorageAbort, DEFAULT_CAMERA_READ_TIMEOUT,
};
pub use time::{HostClock, HostTime, MonoDuration, MonoTime};
pub use preview::{
    DisplayCadenceCore, FrameImage, FramePacketInfo, PreviewCore, PreviewFailure,
    PreviewFailureKind, PreviewInput, PreviewLifecycleState, PreviewPipeline, PreviewRenderer,
    PreviewSettings, PreviewState, PreviewStats, PreviewSubmitOutcome, PreviewWorkerOutput,
    RenderedPreviewFrame, ReplaceLatestSlot, RetainedBytes, SlotCounters, SlotError,
    MAX_ACCUMULATION_MS, PREVIEW_SLOT_BYTES_LIMIT,
};
pub use queue::{
    AdmissionFailure, QueueError, QueueLifecycle, RecordingQueueCore, RecordingQueueEntry,
    RecordingQueueEntryKind, RecordingQueueLimits, RecordingQueueSnapshot,
    bounded_recording_error, recorder_start_retained_bytes, MAX_NATIVE_RECORDING_BYTES,
    RECORDER_ERROR_BYTES_LIMIT, RECORDER_QUEUE_CAPACITY, RECORDER_QUEUE_CONTROL_LIMIT,
    RECORDER_QUEUE_FAILURE_RESERVE, RECORDER_QUEUE_FIXED_RESERVE_BYTES,
    RECORDER_START_CONFIGURATION_BYTES_LIMIT, RECORDING_BATCH_HANDOFF_OVERHEAD,
    RECORDING_PENDING_BYTES_LIMIT, RAW_PIEZO_PENDING_BYTES_LIMIT,
};
pub use recording::channel::{
    ChannelHealth, ChannelHealthState, ChannelId, ChannelRegistry, FailureRecord,
};
pub use recording::ledger::{LedgerSummary, LedgerViolation, LosslessLedger, TrialLedger};
pub use recording::mcap::{
    DerivedMcapPhase, DerivedMcapStats, DerivedOutputFailure, DerivedOutputFailureKind,
};
pub use recording::raw::{
    RawAbortReason, RawFinalizeFailure, RawFinalizeFailureKind, RawTrialPhase, RawTrialState,
};
pub use recording::{
    RawSlotState, RecordEpoch, RecordingLifecycle, RecordingRequestState, RecordingRuntimeCore,
    RecordingStartFailure, RecordingStartFailureKind, RecordingStats, RawRecordingSlot,
    recording_lifecycle_transition_legal, recording_start_configuration,
    validate_recording_destination,
};
pub use capture_protocol_core::wire::RecordingOutcome;
