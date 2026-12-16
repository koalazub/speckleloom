use super::request::ReplayRequest;
use std::{fmt, path::PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayCompletion {
    NaturalEnd,
    OperatorStop,
    Failure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorTimeRange {
    pub start_us: u64,
    pub end_us_exclusive: u128,
}

const SENSOR_TIME_END_EXCLUSIVE_MAX: u128 = 1_u128 << 64;

impl SensorTimeRange {
    pub fn new(start_us: u64, end_us_exclusive: u128) -> Result<Self, PlaybackSelectionError> {
        if end_us_exclusive > SENSOR_TIME_END_EXCLUSIVE_MAX
            || end_us_exclusive <= u128::from(start_us)
        {
            return Err(PlaybackSelectionError::EmptyRange {
                start_us,
                end_us_exclusive,
            });
        }
        Ok(Self {
            start_us,
            end_us_exclusive,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackSelection {
    #[default]
    Empty,
    InPoint {
        in_point_us: u64,
    },
    OutPointExclusive {
        out_point_us_exclusive: u128,
    },
    Committed(SensorTimeRange),
}

impl PlaybackSelection {
    pub fn from_endpoints(
        in_point_us: Option<u64>,
        out_point_us_exclusive: Option<u128>,
    ) -> Result<Self, PlaybackSelectionError> {
        match (in_point_us, out_point_us_exclusive) {
            (Some(in_point_us), Some(out_point_us_exclusive)) => Ok(Self::Committed(
                SensorTimeRange::new(in_point_us, out_point_us_exclusive)?,
            )),
            (Some(in_point_us), None) => Ok(Self::InPoint { in_point_us }),
            (None, Some(out_point_us_exclusive)) => Ok(Self::OutPointExclusive {
                out_point_us_exclusive,
            }),
            (None, None) => Ok(Self::Empty),
        }
    }

    pub fn committed(self) -> Option<SensorTimeRange> {
        match self {
            Self::Committed(range) => Some(range),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackSelectionError {
    EmptyRange {
        start_us: u64,
        end_us_exclusive: u128,
    },
}

impl fmt::Display for PlaybackSelectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRange { .. } => write!(
                formatter,
                "The playback in point must come before the exclusive out point."
            ),
        }
    }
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
