use std::path::PathBuf;

use event_filters::FilterSpec;

use crate::replay_protocol::wire;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayClipMode {
    OriginalEvents,
    FilteredDerived,
}

impl ReplayClipMode {
    pub fn from_wire(mode: wire::ClipExportMode) -> Option<Self> {
        match mode {
            wire::ClipExportMode::OriginalEvents => Some(Self::OriginalEvents),
            wire::ClipExportMode::FilteredDerived => Some(Self::FilteredDerived),
            _ => None,
        }
    }

    pub const fn to_wire(self) -> wire::ClipExportMode {
        match self {
            Self::OriginalEvents => wire::ClipExportMode::OriginalEvents,
            Self::FilteredDerived => wire::ClipExportMode::FilteredDerived,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayExportRequest {
    pub request_id: u64,
    pub generation: u64,
    pub input_path: PathBuf,
    pub output_path: PathBuf,
    pub start_us: u64,
    pub end_us_exclusive: u64,
    pub clip_mode: ReplayClipMode,
    pub filters: Vec<FilterSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ReplayExportChildError {
    message: String,
}

impl ReplayExportChildError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayExportCompletion {
    pub request_id: u64,
    pub result: Result<(), ReplayExportChildError>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplayExportLifecycle {
    #[default]
    Idle,
    Active {
        request_id: u64,
        generation: u64,
        cancelled: bool,
    },
}

impl ReplayExportLifecycle {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Active { .. })
    }

    pub fn request_id(self) -> Option<u64> {
        match self {
            Self::Active { request_id, .. } => Some(request_id),
            Self::Idle => None,
        }
    }

    pub fn matches_cancel(self, generation: u64, request_id: u64) -> bool {
        matches!(
            self,
            Self::Active {
                request_id: active_request,
                generation: active_generation,
                ..
            } if active_request == request_id && active_generation == generation
        )
    }
}
