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
    CONFIGURATION_COMPLETION_TIMEOUT_NS, CameraAmbiguityResolutionError, CameraCapabilities,
    CameraCatalog, CameraConfigurationCallStatus, CameraConfigurationDecision,
    CameraConfigurationRuntime, CameraConfigurationState, CameraConfigurationSubmission,
    CameraConfigurationSubmissionError, CameraConfigurationTicket, CameraConnection,
    CameraDeviceEnumerator, CameraDiscoveryError, CameraFailureClass, CameraIdentity,
    CameraModelId, CameraProbeOutcome, CameraReconcileAction, CameraReconcileTrigger,
    CameraReconciler, CameraSelector, CameraSerial, CameraSessionCore, CameraSessionState,
    CameraSupport, CameraTopology, CameraUsbSpeed, DiscoveredCamera, DisplayCall, EnumeratedCamera,
    PendingDisplayConfiguration, PendingSensorConfiguration, ReconcileGeneration, SensorCall,
    camera_reopen_block_reason, default_evk4_capabilities, device_provider, match_serial,
    recording_freezes_sensor_configuration, selector_for, serial_known, speed_label,
};
pub use capture_protocol_core::wire::RecordingOutcome;
pub use category::FailureCategory;
pub use config::{
    BiasField, ConfigurationError, ConfigurationState, DeviceSensorConfiguration, RecordingState,
    RingConfiguration, SensorMaskField, TransportOptions, VisualizationSettings,
    driver_call_returned_state, evk3_hd_capabilities, evk4_capabilities, failed_state,
    initial_state_from_sensor, native_transport_options, next_session_generation, pending_state,
    rejected_state, reopened_state_from_sensor, session_generation_from_nanoseconds,
    unchanged_sensor_state, validate_visualization_settings,
};
pub use display_policy::{
    AdjustmentReason, AppliedDisplay, AppliedWindow, AutomaticDisplayController,
    AutomaticDisplayState, DisplayObjective, DisplayPolicy, DisplayPolicyError, DisplayProvenance,
    DisplayReason, DisplayWindowBounds, ManualDisplay, PolicyProvenance, SensorBatch,
    display_cadence_for,
};
pub use hot_pixel::{
    HotPixelBaselineReport, HotPixelBaselineStatus, HotPixelCandidate, HotPixelDetector,
    HotPixelEvidenceState, HotPixelGeometryError, HotPixelProfileState, HotPixelRecordingEvidence,
    HotPixelRuntime, hot_pixel_baseline_metadata, hot_pixel_report_packet,
    rejected_hot_pixel_report,
};
pub use output::{
    DiagnosticsCoalescerCore, DiagnosticsCounters, DiagnosticsPriority, DiagnosticsScheduled,
    DiagnosticsTicket, OutputBusCore, OutputFailure, OutputItem, OutputLimits, OutputPublishError,
};
pub use piezo::{
    BATCH_CAPACITY, BATCH_MAX_AGE, BatchBuffers, CHANNEL_CAPACITY, LineBuffer, PiezoCore,
    PiezoCoreError, PiezoLink, PiezoMachine, PiezoPhase, PiezoStep, PiezoStepOutput,
    PiezoTransitionError, READ_BUFFER_BYTES, READ_TIMEOUT, READY_TIMEOUT, RECYCLE_CAPACITY,
    ReaderClock, ReaderWaiter, SystemReaderClock, TICKS_PERIOD_US, TickUnwrapper,
    parse_sample_line,
};
pub use pipeline::{
    AcceptedBatch, AcquisitionCore, AcquisitionCounters, BatchRejection, BatchRouting,
    BatchRoutingState, ChannelFailureTransition, DIAGNOSTIC_INTERVAL_US, PiezoAdmissionError,
    PiezoBatchOutcome, PiezoBatchRoute, PiezoBatchSink, PiezoDrainOutcome, PiezoStatus,
    PiezoStatusUpdate, RERUN_QUEUE_BYTES_LIMIT, RawRecordingCompletion,
    RawRecordingCompletionOutcome, RecordingAdmissionError, RecordingBatchOutcome,
    RecordingBatchRoute, RecordingBatchSink, RecordingMembership, RerunActor, RerunCommand,
    RerunLifecycle, RerunSubmission, RoutingBatch, VisualizationState, route_piezo_batch,
    route_recording_batch,
};
pub use ports::{
    AcquisitionFailure, AcquisitionFailureKind, CameraBlock, CameraConfigurationResult,
    CameraDecoder, CameraOpenErrorKind, CameraOpenFailure, CameraRuntime, CameraRuntimeEvent,
    CapturedBatch, DEFAULT_CAMERA_READ_TIMEOUT, Evt3StateSnapshot, McapStorageReceipt,
    RawBlockReceipt, RawEvidenceDerivationError, RawStorageAbort, RawStorageReceipt,
    RecordedStorageBatch, RecordingStorage, RecordingStorageError, RecordingStorageFailure,
    RecordingStorageHandle, RecordingStorageOperation, RecordingStorageRequest,
    RecordingStorageSourceError, StorageAbort, io_timeout,
};
pub use preview::{
    DisplayCadenceCore, FrameImage, FramePacketInfo, MAX_ACCUMULATION_MS, PREVIEW_SLOT_BYTES_LIMIT,
    PreviewBackend, PreviewBackendError, PreviewCore, PreviewFailure, PreviewFailureKind,
    PreviewFrameView, PreviewInput, PreviewLifecycleState, PreviewPipeline, PreviewRenderer,
    PreviewSettings, PreviewSlotItem, PreviewState, PreviewStats, PreviewSubmitOutcome,
    PreviewWorkerOutput, RenderedPreviewFrame, ReplaceLatestSlot, RetainedBytes, SlotCounters,
    SlotError, validate_frame_contract,
};
pub use queue::{
    AdmissionFailure, MAX_NATIVE_RECORDING_BYTES, QueueError, QueueLifecycle,
    RAW_PIEZO_PENDING_BYTES_LIMIT, RECORDER_ERROR_BYTES_LIMIT, RECORDER_QUEUE_CAPACITY,
    RECORDER_QUEUE_CONTROL_LIMIT, RECORDER_QUEUE_FAILURE_RESERVE,
    RECORDER_QUEUE_FIXED_RESERVE_BYTES, RECORDER_START_CONFIGURATION_BYTES_LIMIT,
    RECORDING_BATCH_HANDOFF_OVERHEAD, RECORDING_PENDING_BYTES_LIMIT, RecordingQueueCore,
    RecordingQueueEntry, RecordingQueueEntryKind, RecordingQueueItem, RecordingQueueLimits,
    RecordingQueueSnapshot, bounded_recording_error, recorder_start_retained_bytes,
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
    RawRecordingSlot, RawSlotState, RecordEpoch, RecordingConfigurationError, RecordingLifecycle,
    RecordingRequestState, RecordingRuntimeCore, RecordingStartFailure, RecordingStartFailureKind,
    RecordingStats, RecordingStatsProjection, recording_lifecycle_transition_legal,
    recording_requires_reopen, recording_start_configuration, validate_recording_destination,
};
pub use time::{HostClock, HostTime, MonoDuration, MonoTime};
