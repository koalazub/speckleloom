use crate::wire;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub name: String,
    pub serial: String,
    pub width: u32,
    pub height: u32,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RepresentativeEventWindowBucketReport {
    pub start_us: u64,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RepresentativeEventWindowReport {
    pub bucket_duration_us: u64,
    pub window_duration_us: u64,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
    pub total_rate_hz: f64,
    pub positive_rate_hz: f64,
    pub negative_rate_hz: f64,
    pub buckets: Vec<RepresentativeEventWindowBucketReport>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcquisitionReport {
    pub sensor_clock_us: u64,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
    pub total_rate_hz: f64,
    pub positive_rate_hz: f64,
    pub negative_rate_hz: f64,
    pub backlog: u32,
    pub dropped_packets: u64,
    pub dropped_packets_available: bool,
    pub delivery_latency_ms: f64,
    pub driver_status_available: bool,
    pub representative_window: Option<RepresentativeEventWindowReport>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RawEvidenceReport {
    pub phase: wire::RawEvidencePhase,
    pub path: Option<String>,
    pub bytes_written: u64,
    pub blocks_written: u64,
    pub blocks_admitted: u64,
    pub finalized: bool,
    pub error: Option<String>,
    pub error_category: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DerivedMcapReport {
    pub phase: wire::DerivedMcapPhase,
    pub path: Option<String>,
    pub events_written: u64,
    pub triggers_written: u64,
    pub bytes_written: u64,
    pub queue_bytes: u64,
    pub queue_high_water_bytes: u64,
    pub live_failures: u64,
    pub admission_failures: u64,
    pub recovery_attempts: u32,
    pub derivation_elapsed_ms: u64,
    pub finalized: bool,
    pub error: Option<String>,
    pub error_category: Option<String>,
    pub piezo_samples_written: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiezoReport {
    pub phase: wire::PiezoPhase,
    pub port: Option<String>,
    pub message: Option<String>,
    pub samples_received: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordingReport {
    pub phase: wire::RecordingPhase,
    pub path: Option<String>,
    pub bytes_written: u64,
    pub events_written: u64,
    pub triggers_written: u64,
    pub queue_bytes: u64,
    pub finalized: bool,
    pub error: Option<String>,
    pub error_category: Option<String>,
    pub outcome: wire::RecordingOutcome,
    pub raw_evidence: RawEvidenceReport,
    pub derived_mcap: DerivedMcapReport,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayAdjustmentReport {
    pub applied_accumulation_ms: u32,
    pub mode: wire::DisplayMode,
    pub preset: wire::DisplayPreset,
    pub reason: wire::DisplayAdjustmentReason,
    pub provenance: wire::DisplayAdjustmentProvenance,
    pub observed_batches: Option<u32>,
    pub median_events_per_us: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreviewReport {
    pub sequence: u64,
    pub fps: f64,
    pub accumulation_ms: u32,
    pub paused: bool,
    pub skipped_batches: u64,
    pub processing_ms: f64,
    pub display_adjustment: Option<DisplayAdjustmentReport>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisualizationReport {
    pub phase: wire::VisualizationPhase,
    pub sampled_events: u64,
    pub skipped_batches: u64,
    pub queue_bytes: u64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiagnosticsReport {
    pub acquisition: AcquisitionReport,
    pub recording: RecordingReport,
    pub preview: PreviewReport,
    pub visualization: VisualizationReport,
    pub piezo: PiezoReport,
    pub session_generation: u64,
    pub diagnostic_sequence: u64,
}
