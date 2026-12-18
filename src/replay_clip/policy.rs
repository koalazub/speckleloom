use event_filters::FilterSpec;
use mcap::records::Metadata;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const CHUNK_BYTES: u64 = 1024 * 1024;
pub(super) const MAX_METADATA_RECORDS: usize = 8;
pub(super) const MAX_METADATA_FIELDS: usize = 32;
pub(super) const MAX_METADATA_TEXT: usize = 4096;
pub(super) const MAX_DECODED_SENSOR_BYTES: u64 = 256 * 1024 * 1024 * 1024;
pub(super) const MAX_OUTPUT_PAYLOAD_BYTES: u64 = 64 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipMode {
    OriginalEvents,
    FilteredDerived,
}

impl ClipMode {
    pub fn clip_type(self) -> &'static str {
        match self {
            Self::OriginalEvents => "original_unfiltered",
            Self::FilteredDerived => "derived_filtered",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipInputIdentity {
    pub path: String,
    pub device: u64,
    pub inode: u64,
    pub size_bytes: u64,
    pub modified_ns: u64,
    pub capture_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipProgress {
    pub input_events: u64,
    pub input_triggers: u64,
    pub selected_events: u64,
    pub selected_triggers: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipReceipt {
    pub input_identity: ClipInputIdentity,
    pub output_path: PathBuf,
    pub start_sensor_time_us: u64,
    pub end_sensor_time_us_exclusive: u64,
    pub clip_type: ClipMode,
    pub events_written: u64,
    pub triggers_written: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
    pub output_file_bytes: u64,
    pub applied_filters_json: String,
}

#[derive(Debug)]
pub enum ClipError {
    Cancelled,
    Rejected(String),
}

impl std::fmt::Display for ClipError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("clip export was cancelled"),
            Self::Rejected(message) => formatter.write_str(message),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ExportWindow {
    pub(super) start_us: u64,
    pub(super) end_us_exclusive: u64,
}

impl ExportWindow {
    pub(super) fn new(start_us: u64, end_us_exclusive: u64) -> Result<Self, ClipError> {
        if end_us_exclusive <= start_us {
            return Err(ClipError::Rejected(
                "end_sensor_time_us_exclusive must be greater than start".into(),
            ));
        }
        Ok(Self {
            start_us,
            end_us_exclusive,
        })
    }
}

pub(super) fn validate_export_policy(
    _window: ExportWindow,
    mode: ClipMode,
    filters: &[FilterSpec],
) -> Result<(), ClipError> {
    if mode == ClipMode::FilteredDerived && filters.is_empty() {
        return Err(ClipError::Rejected(
            "filtered exports require at least one explicit filter".into(),
        ));
    }
    Ok(())
}

pub(super) fn validate_export_arguments(
    start_us: u64,
    end_us_exclusive: u64,
    mode: ClipMode,
    filters: &[FilterSpec],
) -> Result<ExportWindow, ClipError> {
    let window = ExportWindow::new(start_us, end_us_exclusive)?;
    validate_export_policy(window, mode, filters)?;
    Ok(window)
}

pub(super) fn metadata_with_provenance(
    records: &[Metadata],
    provenance: BTreeMap<String, String>,
) -> Result<Vec<Metadata>, ClipError> {
    if records.len() > MAX_METADATA_RECORDS {
        return Err(ClipError::Rejected(
            "clip metadata exceeds the replay record limit".into(),
        ));
    }
    let names = records
        .iter()
        .map(|record| record.name.as_str())
        .collect::<Vec<_>>();
    let mut preserved = records
        .iter()
        .filter(|record| record.name != "run_stats")
        .cloned()
        .collect::<Vec<_>>();
    if preserved.len() + 2 <= MAX_METADATA_RECORDS {
        let mut name = "clip_provenance".to_owned();
        let mut suffix = 2;
        while names.contains(&name.as_str()) {
            name = format!("clip_provenance_{suffix}");
            suffix += 1;
        }
        preserved.push(Metadata {
            name,
            metadata: provenance,
        });
    } else {
        let bench = preserved
            .iter_mut()
            .find(|record| record.name == "bench")
            .ok_or_else(|| ClipError::Rejected("MCAP metadata has no bench record".into()))?;
        for (key, value) in provenance {
            bench.metadata.insert(format!("clip_{key}"), value);
        }
        if bench.metadata.len() > MAX_METADATA_FIELDS {
            return Err(ClipError::Rejected(
                "no bounded metadata space remains for clip provenance".into(),
            ));
        }
    }
    Ok(preserved)
}

pub(super) fn clip_provenance(
    identity: &ClipInputIdentity,
    window: ExportWindow,
    clip_type: &str,
    applied_filters_json: &str,
) -> BTreeMap<String, String> {
    let mut provenance = BTreeMap::from([
        ("clip_type".into(), clip_type.to_owned()),
        (
            "selection_start_sensor_time_us".into(),
            window.start_us.to_string(),
        ),
        (
            "selection_end_sensor_time_us_exclusive".into(),
            window.end_us_exclusive.to_string(),
        ),
        (
            "selection_semantics".into(),
            "start_inclusive_end_exclusive".into(),
        ),
        ("input_path".into(), identity.path.clone()),
        ("input_device".into(), identity.device.to_string()),
        ("input_inode".into(), identity.inode.to_string()),
        ("input_size_bytes".into(), identity.size_bytes.to_string()),
        ("input_mtime_ns".into(), identity.modified_ns.to_string()),
        (
            "input_identity_method".into(),
            "resolved_path+st_dev+st_ino+st_size+st_mtime_ns; no content hash".into(),
        ),
        (
            "applied_filters_json".into(),
            applied_filters_json.to_owned(),
        ),
        (
            "derived_channels_policy".into(),
            "rates_and_frames_omitted_not_copied".into(),
        ),
        (
            "sensor_timestamp_policy".into(),
            "absolute_sensor_clock_microseconds_preserved".into(),
        ),
        (
            "mcap_log_time_policy".into(),
            "regenerated_wall_clock_nanoseconds".into(),
        ),
    ]);
    if let Some(capture_id) = &identity.capture_id {
        provenance.insert("source_capture_id".into(), capture_id.clone());
    }
    provenance
}

pub(super) fn filters_json(filters: &[FilterSpec]) -> String {
    let descriptors = filters
        .iter()
        .map(|filter| match filter {
            FilterSpec::TemporalRange {
                start_us,
                end_us_exclusive,
            } => format!(
                "{{\"name\":\"TemporalRangeFilter\",\"parameters\":{{\"end_us_exclusive\":{end_us_exclusive},\"start_us\":{start_us}}}}}"
            ),
            FilterSpec::SpatialRoi {
                x_min,
                y_min,
                x_max_exclusive,
                y_max_exclusive,
            } => format!(
                "{{\"name\":\"SpatialROIFilter\",\"parameters\":{{\"x_max_exclusive\":{x_max_exclusive},\"x_min\":{x_min},\"y_max_exclusive\":{y_max_exclusive},\"y_min\":{y_min}}}}}"
            ),
            FilterSpec::Polarity {
                include_on,
                include_off,
            } => format!(
                "{{\"name\":\"PolarityFilter\",\"parameters\":{{\"include_off\":{include_off},\"include_on\":{include_on}}}}}"
            ),
            FilterSpec::PerPixelRefractory { refractory_us } => format!(
                "{{\"name\":\"PerPixelRefractoryFilter\",\"parameters\":{{\"refractory_us\":{refractory_us}}}}}"
            ),
            FilterSpec::SpatiotemporalNeighbor {
                time_window_us,
                radius_px,
                min_neighbors,
            } => format!(
                "{{\"name\":\"SpatiotemporalNeighborFilter\",\"parameters\":{{\"min_neighbors\":{min_neighbors},\"radius_px\":{radius_px},\"time_window_us\":{time_window_us}}}}}"
            ),
        })
        .collect::<Vec<_>>();
    format!("[{}]", descriptors.join(","))
}

pub(super) fn temporary_path(output: &Path) -> Result<PathBuf, ClipError> {
    let name = match output
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
    {
        Some(name) => name,
        None => "clip".into(),
    };
    let unique = wallclock_ns()?;
    Ok(output.with_file_name(format!(".{name}.{}.{unique}.partial", std::process::id())))
}

pub(super) fn wallclock_ns() -> Result<u64, ClipError> {
    let duration = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration,
        Err(error) => {
            return Err(ClipError::Rejected(format!(
                "system clock is invalid: {error}"
            )));
        }
    };
    Ok(duration.as_nanos().min(u128::from(u64::MAX)) as u64)
}

pub(super) fn rejected(error: impl std::fmt::Display) -> ClipError {
    ClipError::Rejected(error.to_string())
}
