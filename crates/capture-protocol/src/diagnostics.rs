use crate::{ProtocolError, UnknownWireEnum, wire};

fn decode_wire_enum<T, W>(value: W) -> Result<T, ProtocolError>
where
    T: TryFrom<W, Error = UnknownWireEnum>,
{
    T::try_from(value).map_err(ProtocolError::UnknownEnum)
}

pub const MAX_REPRESENTATIVE_WINDOW_BUCKETS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability<T> {
    Available(T),
    Unavailable,
}

impl<T: Copy> Availability<T> {
    pub fn from_option(value: Option<T>) -> Self {
        match value {
            Some(value) => Self::Available(value),
            None => Self::Unavailable,
        }
    }

    pub fn option(self) -> Option<T> {
        match self {
            Self::Available(value) => Some(value),
            Self::Unavailable => None,
        }
    }

    pub fn is_available(self) -> bool {
        matches!(self, Self::Available(_))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RepresentativeEventWindowBucketDiagnostics {
    pub start_us: u64,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RepresentativeEventWindowDiagnostics {
    pub bucket_duration_us: u64,
    pub window_duration_us: u64,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
    pub total_rate_hz: f64,
    pub positive_rate_hz: f64,
    pub negative_rate_hz: f64,
    pub buckets: Vec<RepresentativeEventWindowBucketDiagnostics>,
}

#[derive(Clone, Debug, Default, PartialEq)]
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
    pub representative_window: Option<RepresentativeEventWindowDiagnostics>,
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
    pub error_category: Option<String>,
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
    pub error_category: Option<String>,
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
    pub error_category: Option<String>,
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
    let driver =
        Availability::from_option(acquisition.filter(|value| value.driver_status_available()));
    let dropped =
        Availability::from_option(acquisition.filter(|value| value.dropped_packets_available()));
    let recording = item.recording();
    let raw_evidence = recording.and_then(|value| value.raw_evidence());
    let derived_mcap = recording.and_then(|value| value.derived_mcap());
    let preview = item.preview();
    let visualization = item.visualization();
    let piezo = item.piezo();
    let recording_phase = recording.map(|value| value.phase());
    let recording_outcome = recording.map(|value| value.outcome());
    let raw_evidence_phase = raw_evidence.map(|value| value.phase());
    let derived_mcap_phase = derived_mcap.map(|value| value.phase());
    let visualization_phase = visualization.map(|value| value.phase());
    let piezo_phase = piezo.map(|value| value.phase());
    Ok(Diagnostics {
        acquisition: AcquisitionDiagnostics {
            sensor_clock_us: acquisition.map(|value| value.sensor_clock_us()),
            total_events: acquisition.map(|value| value.total_events()),
            positive_events: acquisition.map(|value| value.positive_events()),
            negative_events: acquisition.map(|value| value.negative_events()),
            total_rate_hz: acquisition.map(|value| value.total_rate_hz()),
            positive_rate_hz: acquisition.map(|value| value.positive_rate_hz()),
            negative_rate_hz: acquisition.map(|value| value.negative_rate_hz()),
            backlog: driver.option().map(|value| value.backlog()),
            dropped_packets: dropped.option().map(|value| value.dropped_packets()),
            dropped_packets_available: dropped.is_available(),
            delivery_latency_ms: driver.option().map(|value| value.delivery_latency_ms()),
            driver_status_available: driver.is_available(),
            representative_window: acquisition
                .and_then(|value| value.representative_window())
                .map(decode_representative_window)
                .transpose()?,
        },
        recording: RecordingDiagnostics {
            phase: recording_phase.map(decode_wire_enum).transpose()?,
            path: recording.and_then(|value| value.path().map(str::to_owned)),
            bytes_written: recording.map(|value| value.bytes_written()),
            events_written: recording.map(|value| value.events_written()),
            triggers_written: recording.map(|value| value.triggers_written()),
            queue_bytes: recording.map(|value| value.queue_bytes()),
            finalized: recording.is_some_and(|value| value.finalized()),
            error: recording.and_then(|value| value.error().map(str::to_owned)),
            error_category: recording.and_then(|value| value.error_category().map(str::to_owned)),
            outcome: match recording_outcome.map(decode_wire_enum).transpose()? {
                Some(outcome) => outcome,
                None => wire::RecordingOutcome::default(),
            },
            raw_evidence: RawEvidenceDiagnostics {
                phase: raw_evidence_phase.map(decode_wire_enum).transpose()?,
                path: raw_evidence.and_then(|value| value.path().map(str::to_owned)),
                bytes_written: raw_evidence.map(|value| value.bytes_written()),
                blocks_written: raw_evidence.map(|value| value.blocks_written()),
                blocks_admitted: raw_evidence.map(|value| value.blocks_admitted()),
                finalized: raw_evidence.is_some_and(|value| value.finalized()),
                error: raw_evidence.and_then(|value| value.error().map(str::to_owned)),
                error_category: raw_evidence
                    .and_then(|value| value.error_category().map(str::to_owned)),
            },
            derived_mcap: DerivedMcapDiagnostics {
                phase: derived_mcap_phase.map(decode_wire_enum).transpose()?,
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
                error_category: derived_mcap
                    .and_then(|value| value.error_category().map(str::to_owned)),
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
            phase: visualization_phase.map(decode_wire_enum).transpose()?,
            sampled_events: visualization.map(|value| value.sampled_events()),
            skipped_batches: visualization.map(|value| value.skipped_batches()),
            queue_bytes: visualization.map(|value| value.queue_bytes()),
            error: visualization.and_then(|value| value.error().map(str::to_owned)),
        },
        piezo: PiezoDiagnostics {
            phase: piezo_phase.map(decode_wire_enum).transpose()?,
            port: piezo.and_then(|value| value.port().map(str::to_owned)),
            message: piezo.and_then(|value| value.message().map(str::to_owned)),
            samples_received: piezo.map(|value| value.samples_received()),
        },
        session_generation: item.session_generation(),
        diagnostic_sequence: item.diagnostic_sequence(),
    })
}

fn decode_representative_window(
    value: wire::RepresentativeEventWindow<'_>,
) -> Result<RepresentativeEventWindowDiagnostics, ProtocolError> {
    let bucket_duration_us = value.bucket_duration_us();
    let window_duration_us = value.window_duration_us();
    let total_rate_hz = value.total_rate_hz();
    let positive_rate_hz = value.positive_rate_hz();
    let negative_rate_hz = value.negative_rate_hz();
    if [total_rate_hz, positive_rate_hz, negative_rate_hz]
        .into_iter()
        .any(|rate| !rate.is_finite() || rate < 0.0)
    {
        return Err(ProtocolError::InvalidAcquisitionWindow);
    }
    let wire_buckets = value.buckets();
    let bucket_count = wire_buckets.map_or(0, |buckets| buckets.len());
    if bucket_count > MAX_REPRESENTATIVE_WINDOW_BUCKETS {
        return Err(ProtocolError::InvalidAcquisitionWindow);
    }
    let mut buckets = Vec::with_capacity(bucket_count);
    let mut total_events = 0_u64;
    let mut positive_events = 0_u64;
    let mut negative_events = 0_u64;
    let mut previous_start_us = None;
    if let Some(wire_buckets) = wire_buckets {
        for bucket in wire_buckets.iter() {
            let start_us = bucket.start_us();
            let bucket_total = bucket.total_events();
            let bucket_positive = bucket.positive_events();
            let bucket_negative = bucket.negative_events();
            if bucket_positive.checked_add(bucket_negative) != Some(bucket_total) {
                return Err(ProtocolError::InvalidAcquisitionWindow);
            }
            if previous_start_us.is_some_and(|previous| start_us <= previous) {
                return Err(ProtocolError::InvalidAcquisitionWindow);
            }
            previous_start_us = Some(start_us);
            total_events = total_events
                .checked_add(bucket_total)
                .ok_or(ProtocolError::InvalidAcquisitionWindow)?;
            positive_events = positive_events
                .checked_add(bucket_positive)
                .ok_or(ProtocolError::InvalidAcquisitionWindow)?;
            negative_events = negative_events
                .checked_add(bucket_negative)
                .ok_or(ProtocolError::InvalidAcquisitionWindow)?;
            buckets.push(RepresentativeEventWindowBucketDiagnostics {
                start_us,
                total_events: bucket_total,
                positive_events: bucket_positive,
                negative_events: bucket_negative,
            });
        }
    }
    if total_events != value.total_events()
        || positive_events != value.positive_events()
        || negative_events != value.negative_events()
    {
        return Err(ProtocolError::InvalidAcquisitionWindow);
    }
    if bucket_count == 0 {
        if bucket_duration_us != 0 || window_duration_us != 0 || total_events != 0 {
            return Err(ProtocolError::InvalidAcquisitionWindow);
        }
    } else {
        if bucket_duration_us == 0 {
            return Err(ProtocolError::InvalidAcquisitionWindow);
        }
        let maximum_span = bucket_duration_us
            .checked_mul(bucket_count as u64)
            .ok_or(ProtocolError::InvalidAcquisitionWindow)?;
        if window_duration_us > maximum_span {
            return Err(ProtocolError::InvalidAcquisitionWindow);
        }
    }
    Ok(RepresentativeEventWindowDiagnostics {
        bucket_duration_us,
        window_duration_us,
        total_events,
        positive_events,
        negative_events,
        total_rate_hz,
        positive_rate_hz,
        negative_rate_hz,
        buckets,
    })
}

pub fn decode_display_adjustment(
    value: wire::DisplayAdjustmentDiagnostics<'_>,
) -> Result<DisplayAdjustmentDiagnostics, ProtocolError> {
    let mode: wire::DisplayMode = decode_wire_enum(value.mode())?;
    let preset: wire::DisplayPreset = decode_wire_enum(value.preset())?;
    let reason: wire::DisplayAdjustmentReason = decode_wire_enum(value.reason())?;
    let provenance: wire::DisplayAdjustmentProvenance = decode_wire_enum(value.provenance())?;
    if !(1..=10_000).contains(&value.applied_accumulation_ms())
        || value
            .median_events_per_us()
            .is_some_and(|rate| !rate.is_finite() || rate <= 0.0)
        || (value.median_events_per_us().is_some() && value.observed_batches() == Some(0))
    {
        return Err(ProtocolError::InvalidDisplayAdjustment);
    }
    Ok(DisplayAdjustmentDiagnostics {
        applied_accumulation_ms: value.applied_accumulation_ms(),
        mode,
        preset,
        reason,
        provenance,
        observed_batches: value.observed_batches(),
        median_events_per_us: value.median_events_per_us(),
    })
}
