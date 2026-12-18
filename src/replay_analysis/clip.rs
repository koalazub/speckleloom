use super::filter::ReplayFilterChain;
use super::model::{
    ReplayAnalysisRequest, ReplayAnalysisSnapshot, ReplayControllerError, ReplayOperation,
    ReplayRequestId, ReplaySessionGeneration,
};
use super::timeline::SensorTimeRange;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipExportMode {
    OriginalEvents,
    FilteredDerived,
}

impl ClipExportMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::OriginalEvents => "Original events",
            Self::FilteredDerived => "Filtered derived",
        }
    }

    pub fn producer_clip_type(self) -> &'static str {
        match self {
            Self::OriginalEvents => "original_unfiltered",
            Self::FilteredDerived => "derived_filtered",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipInputIdentity {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub size_bytes: u64,
    pub modified_ns: u64,
    pub capture_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipExportProgress {
    pub input_events: u64,
    pub input_triggers: u64,
    pub selected_events: u64,
    pub selected_triggers: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
}

impl ClipExportProgress {
    pub(super) fn is_valid_after(&self, previous: Option<&Self>) -> bool {
        let previous = previous.cloned().unwrap_or_default();
        self.selected_events <= self.input_events
            && self.selected_triggers <= self.input_triggers
            && self.input_events >= previous.input_events
            && self.input_triggers >= previous.input_triggers
            && self.selected_events >= previous.selected_events
            && self.selected_triggers >= previous.selected_triggers
            && self.decoded_sensor_bytes >= previous.decoded_sensor_bytes
            && self.output_payload_bytes >= previous.output_payload_bytes
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipExportReceipt {
    pub input_identity: ClipInputIdentity,
    pub output_path: PathBuf,
    pub start_sensor_time_us: u64,
    pub end_sensor_time_us_exclusive: u128,
    pub clip_type: ClipExportMode,
    pub events_written: u64,
    pub triggers_written: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
    pub output_file_bytes: u64,
    pub applied_filters_json: String,
}

pub(super) fn validate_clip_export_request(
    snapshot: &ReplayAnalysisSnapshot,
    mode: ClipExportMode,
    filters_dirty: bool,
    export_directory: &Path,
) -> Result<SensorTimeRange, ReplayControllerError> {
    let range = snapshot
        .timeline
        .selection()?
        .ok_or(ReplayControllerError::NoSelection)?;
    if export_directory.as_os_str().is_empty() {
        return Err(ReplayControllerError::InvalidParameters(
            super::model::ReplayParameterError::ExportDirectoryRequired,
        ));
    }
    if mode == ClipExportMode::FilteredDerived && snapshot.filters.filters.is_empty() {
        return Err(ReplayControllerError::InvalidParameters(
            super::model::ReplayParameterError::FilteredExportNeedsFilter,
        ));
    }
    if mode == ClipExportMode::FilteredDerived && filters_dirty {
        return Err(ReplayControllerError::InvalidParameters(
            super::model::ReplayParameterError::FilteredExportDraftDirty,
        ));
    }
    Ok(range)
}

pub(super) fn clip_filter_specs(
    snapshot: &ReplayAnalysisSnapshot,
    mode: ClipExportMode,
) -> ReplayFilterChain {
    if mode == ClipExportMode::FilteredDerived {
        snapshot.filters.clone()
    } else {
        ReplayFilterChain::empty()
    }
}

pub(super) fn clip_output_path(
    input_path: &Path,
    output_directory: &Path,
    range: SensorTimeRange,
    mode: ClipExportMode,
    generation: ReplaySessionGeneration,
    request_id: ReplayRequestId,
) -> PathBuf {
    let stem = match input_path.file_stem() {
        Some(stem) => {
            let stem = stem.to_string_lossy();
            if stem.is_empty() {
                "replay".to_owned()
            } else {
                stem.into_owned()
            }
        }
        None => "replay".to_owned(),
    };
    output_directory.join(format!(
        "{stem}-clip-{}-{}-{}-g{}-r{}.mcap",
        range.start_us,
        range.end_us_exclusive,
        mode.producer_clip_type(),
        generation.0,
        request_id.0
    ))
}

pub(super) fn receipt_matches_export(
    request: &ReplayAnalysisRequest,
    receipt: &ClipExportReceipt,
    export_directory: &Path,
) -> bool {
    let ReplayOperation::ExportClip {
        range,
        mode,
        filter_specs,
        output_path,
        ..
    } = &request.operation
    else {
        return false;
    };
    if receipt.clip_type != *mode
        || receipt.start_sensor_time_us != range.start_us
        || receipt.end_sensor_time_us_exclusive != range.end_us_exclusive
        || receipt.input_identity.path != request.input_path
        || receipt.output_path != *output_path
        || receipt.output_path == receipt.input_identity.path
        || receipt.output_path.parent() != Some(export_directory)
    {
        return false;
    }
    let applied_filters = receipt.applied_filters_json.trim();
    match mode {
        ClipExportMode::OriginalEvents => applied_filters == "[]",
        ClipExportMode::FilteredDerived => {
            !filter_specs.filters.is_empty()
                && !applied_filters.is_empty()
                && applied_filters != "[]"
        }
    }
}
