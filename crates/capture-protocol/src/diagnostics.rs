use crate::{ProtocolError, wire};

#[derive(Clone, Debug, PartialEq)]
pub struct AcquisitionDiagnostics {
    pub sensor_clock_us: Option<u64>,
    pub total_events: Option<u64>,
    pub positive_events: Option<u64>,
    pub negative_events: Option<u64>,
    pub total_rate_hz: Option<f64>,
    pub positive_rate_hz: Option<f64>,
    pub negative_rate_hz: Option<f64>,
    pub backlog: Option<u32>,
    pub dropped_packets: Option<u64>,
    pub dropped_packets_available: bool,
    pub delivery_latency_ms: Option<f64>,
    pub driver_status_available: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawEvidenceDiagnostics {
    pub phase: Option<wire::RawEvidencePhase>,
    pub path: Option<String>,
    pub bytes_written: Option<u64>,
    pub blocks_written: Option<u64>,
    pub blocks_admitted: Option<u64>,
    pub finalized: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DerivedMcapDiagnostics {
    pub phase: Option<wire::DerivedMcapPhase>,
    pub path: Option<String>,
    pub events_written: Option<u64>,
    pub triggers_written: Option<u64>,
    pub bytes_written: Option<u64>,
    pub queue_bytes: Option<u64>,
    pub queue_high_water_bytes: Option<u64>,
    pub live_failures: Option<u64>,
    pub admission_failures: Option<u64>,
    pub recovery_attempts: u32,
    pub derivation_elapsed_ms: Option<u64>,
    pub finalized: bool,
    pub error: Option<String>,
    pub piezo_samples_written: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PiezoDiagnostics {
    pub phase: Option<wire::PiezoPhase>,
    pub port: Option<String>,
    pub message: Option<String>,
    pub samples_received: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordingDiagnostics {
    pub phase: Option<wire::RecordingPhase>,
    pub path: Option<String>,
    pub bytes_written: Option<u64>,
    pub events_written: Option<u64>,
    pub triggers_written: Option<u64>,
    pub queue_bytes: Option<u64>,
    pub finalized: bool,
    pub error: Option<String>,
    pub outcome: wire::RecordingOutcome,
    pub raw_evidence: RawEvidenceDiagnostics,
    pub derived_mcap: DerivedMcapDiagnostics,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayAdjustmentDiagnostics {
    pub applied_accumulation_ms: u32,
    pub mode: wire::DisplayMode,
    pub preset: wire::DisplayPreset,
    pub reason: wire::DisplayAdjustmentReason,
    pub provenance: wire::DisplayAdjustmentProvenance,
    pub observed_batches: Option<u32>,
    pub median_events_per_us: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreviewDiagnostics {
    pub sequence: Option<u64>,
    pub fps: Option<f64>,
    pub accumulation_ms: Option<u32>,
    pub paused: bool,
    pub skipped_batches: Option<u64>,
    pub processing_ms: Option<f64>,
    pub display_adjustment: Option<DisplayAdjustmentDiagnostics>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisualizationDiagnostics {
    pub phase: Option<wire::VisualizationPhase>,
    pub sampled_events: Option<u64>,
    pub skipped_batches: Option<u64>,
    pub queue_bytes: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostics {
    pub acquisition: AcquisitionDiagnostics,
    pub recording: RecordingDiagnostics,
    pub preview: PreviewDiagnostics,
    pub visualization: VisualizationDiagnostics,
    pub piezo: PiezoDiagnostics,
    pub session_generation: u64,
    pub diagnostic_sequence: u64,
}

impl RecordingDiagnostics {
    pub fn terminal_outcome(&self) -> wire::RecordingOutcome {
        self.outcome
    }

    pub fn retry_allowed(&self) -> bool {
        match self.phase {
            Some(wire::RecordingPhase::Idle | wire::RecordingPhase::Completed) => true,
            Some(wire::RecordingPhase::Failed) => self.outcome == wire::RecordingOutcome::Rejected,
            _ => false,
        }
    }

    pub fn terminal_failure_incomplete(&self) -> bool {
        self.phase == Some(wire::RecordingPhase::Failed)
            && matches!(
                self.outcome,
                wire::RecordingOutcome::FailedIncomplete
                    | wire::RecordingOutcome::AbortedIncomplete
            )
    }
}

pub fn decode_diagnostics(item: wire::Diagnostics<'_>) -> Result<Diagnostics, ProtocolError> {
    let acquisition = item.acquisition();
    let driver_health = acquisition.filter(|value| value.driver_status_available());
    let recording = item.recording();
    let raw_evidence = recording.and_then(|value| value.raw_evidence());
    let derived_mcap = recording.and_then(|value| value.derived_mcap());
    let preview = item.preview();
    let visualization = item.visualization();
    Ok(Diagnostics {
        acquisition: AcquisitionDiagnostics {
            sensor_clock_us: acquisition.map(|value| value.sensor_clock_us()),
            total_events: acquisition.map(|value| value.total_events()),
            positive_events: acquisition.map(|value| value.positive_events()),
            negative_events: acquisition.map(|value| value.negative_events()),
            total_rate_hz: acquisition.map(|value| value.total_rate_hz()),
            positive_rate_hz: acquisition.map(|value| value.positive_rate_hz()),
            negative_rate_hz: acquisition.map(|value| value.negative_rate_hz()),
            backlog: driver_health
                .filter(|value| value.driver_status_available())
                .map(|value| value.backlog()),
            dropped_packets: acquisition
                .filter(|value| value.dropped_packets_available())
                .map(|value| value.dropped_packets()),
            dropped_packets_available: acquisition
                .is_some_and(|value| value.dropped_packets_available()),
            delivery_latency_ms: driver_health
                .filter(|value| value.driver_status_available())
                .map(|value| value.delivery_latency_ms()),
            driver_status_available: driver_health
                .is_some_and(|value| value.driver_status_available()),
        },
        recording: RecordingDiagnostics {
            phase: recording.map(|value| value.phase()),
            path: recording.and_then(|value| value.path().map(str::to_owned)),
            bytes_written: recording.map(|value| value.bytes_written()),
            events_written: recording.map(|value| value.events_written()),
            triggers_written: recording.map(|value| value.triggers_written()),
            queue_bytes: recording.map(|value| value.queue_bytes()),
            finalized: recording.is_some_and(|value| value.finalized()),
            error: recording.and_then(|value| value.error().map(str::to_owned)),
            outcome: recording.map_or(wire::RecordingOutcome::Unknown, |value| value.outcome()),
            raw_evidence: RawEvidenceDiagnostics {
                phase: raw_evidence.map(|value| value.phase()),
                path: raw_evidence.and_then(|value| value.path().map(str::to_owned)),
                bytes_written: raw_evidence.map(|value| value.bytes_written()),
                blocks_written: raw_evidence.map(|value| value.blocks_written()),
                blocks_admitted: raw_evidence.map(|value| value.blocks_admitted()),
                finalized: raw_evidence.is_some_and(|value| value.finalized()),
                error: raw_evidence.and_then(|value| value.error().map(str::to_owned)),
            },
            derived_mcap: DerivedMcapDiagnostics {
                phase: derived_mcap.map(|value| value.phase()),
                path: derived_mcap.and_then(|value| value.path().map(str::to_owned)),
                events_written: derived_mcap.map(|value| value.events_written()),
                triggers_written: derived_mcap.map(|value| value.triggers_written()),
                bytes_written: derived_mcap.map(|value| value.bytes_written()),
                queue_bytes: derived_mcap.map(|value| value.queue_bytes()),
                queue_high_water_bytes: derived_mcap.map(|value| value.queue_high_water_bytes()),
                live_failures: derived_mcap.map(|value| value.live_failures()),
                admission_failures: derived_mcap.map(|value| value.admission_failures()),
                recovery_attempts: derived_mcap.map_or(0, |value| value.recovery_attempts()),
                derivation_elapsed_ms: derived_mcap.map(|value| value.derivation_elapsed_ms()),
                finalized: derived_mcap.is_some_and(|value| value.finalized()),
                error: derived_mcap.and_then(|value| value.error().map(str::to_owned)),
                piezo_samples_written: derived_mcap.map(|value| value.piezo_samples_written()),
            },
        },
        preview: PreviewDiagnostics {
            sequence: preview.map(|value| value.sequence()),
            fps: preview.map(|value| value.fps()),
            accumulation_ms: preview.map(|value| value.accumulation_ms()),
            paused: preview.is_some_and(|value| value.paused()),
            skipped_batches: preview.map(|value| value.skipped_batches()),
            processing_ms: preview.map(|value| value.processing_ms()),
            display_adjustment: preview
                .and_then(|value| value.display_adjustment())
                .map(decode_display_adjustment)
                .transpose()?,
        },
        visualization: VisualizationDiagnostics {
            phase: visualization.map(|value| value.phase()),
            sampled_events: visualization.map(|value| value.sampled_events()),
            skipped_batches: visualization.map(|value| value.skipped_batches()),
            queue_bytes: visualization.map(|value| value.queue_bytes()),
            error: visualization.and_then(|value| value.error().map(str::to_owned)),
        },
        piezo: {
            let piezo = item.piezo();
            PiezoDiagnostics {
                phase: piezo.map(|value| value.phase()),
                port: piezo.and_then(|value| value.port().map(str::to_owned)),
                message: piezo.and_then(|value| value.message().map(str::to_owned)),
                samples_received: piezo.map(|value| value.samples_received()),
            }
        },
        session_generation: item.session_generation(),
        diagnostic_sequence: item.diagnostic_sequence(),
    })
}

pub fn decode_display_adjustment(
    value: wire::DisplayAdjustmentDiagnostics<'_>,
) -> Result<DisplayAdjustmentDiagnostics, ProtocolError> {
    if !(1..=10_000).contains(&value.applied_accumulation_ms())
        || value.mode().variant_name().is_none()
        || value.preset().variant_name().is_none()
        || value.reason().variant_name().is_none()
        || value.provenance().variant_name().is_none()
        || value
            .median_events_per_us()
            .is_some_and(|rate| !rate.is_finite() || rate <= 0.0)
        || (value.median_events_per_us().is_some() && value.observed_batches() == Some(0))
    {
        return Err(ProtocolError::InvalidDisplayAdjustment);
    }
    Ok(DisplayAdjustmentDiagnostics {
        applied_accumulation_ms: value.applied_accumulation_ms(),
        mode: value.mode(),
        preset: value.preset(),
        reason: value.reason(),
        provenance: value.provenance(),
        observed_batches: value.observed_batches(),
        median_events_per_us: value.median_events_per_us(),
    })
}
