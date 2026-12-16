use super::request::ReplayRequest;
pub use event_filters::replay::PlaybackSelection;
#[cfg(test)]
pub use event_filters::replay::{PlaybackSelectionError, SensorTimeRange};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayCompletion {
    NaturalEnd,
    OperatorStop,
    Failure,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ReplaySelection {
    #[default]
    Empty,
    Loaded {
        request: ReplayRequest,
        looping: bool,
        playback: PlaybackSelection,
    },
}

impl ReplaySelection {
    pub fn load(&mut self, request: ReplayRequest) {
        let looping = self.looping();
        let playback = match self {
            Self::Loaded {
                request: current,
                playback,
                ..
            } if *current == request => *playback,
            _ => PlaybackSelection::Empty,
        };
        *self = Self::Loaded {
            request,
            looping,
            playback,
        };
    }

    pub fn request(&self) -> Option<&ReplayRequest> {
        match self {
            Self::Empty => None,
            Self::Loaded { request, .. } => Some(request),
        }
    }

    pub fn path(&self) -> Option<&std::path::Path> {
        self.request().map(ReplayRequest::path)
    }

    pub fn display_path(&self) -> Option<&std::path::Path> {
        self.request().map(ReplayRequest::display_path)
    }

    pub fn source_kind(&self) -> Option<super::request::ReplaySourceKind> {
        self.request().map(ReplayRequest::source_kind)
    }

    pub fn evidence_path(&self) -> Option<&std::path::Path> {
        self.request().and_then(ReplayRequest::evidence_path)
    }

    pub fn relocate_source(
        &mut self,
        new_source: PathBuf,
    ) -> Result<(), super::request::ReplaySelectionError> {
        let Self::Loaded { request, .. } = self else {
            return Err(super::request::ReplaySelectionError::NoRecordingLoaded);
        };
        request.relocate_evidence(new_source)
    }

    pub fn is_loaded(&self) -> bool {
        matches!(self, Self::Loaded { .. })
    }

    pub fn looping(&self) -> bool {
        matches!(self, Self::Loaded { looping: true, .. })
    }

    pub fn set_looping(&mut self, looping: bool) {
        if let Self::Loaded {
            looping: current, ..
        } = self
        {
            *current = looping;
        }
    }

    pub fn toggle_looping(&mut self) -> bool {
        let looping = !self.looping();
        self.set_looping(looping);
        looping
    }

    pub fn playback_selection(&self) -> PlaybackSelection {
        match self {
            Self::Loaded { playback, .. } => *playback,
            Self::Empty => PlaybackSelection::Empty,
        }
    }

    pub fn set_playback_selection(&mut self, selection: PlaybackSelection) {
        if let Self::Loaded { playback, .. } = self {
            *playback = selection;
        }
    }

    pub fn restart_request(&self) -> Option<ReplayRequest> {
        self.request().cloned()
    }
}
