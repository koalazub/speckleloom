use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaptureSource {
    Camera,
    Synthetic,
    Replay,
}

impl CaptureSource {
    pub const ALL: [Self; 3] = [Self::Camera, Self::Synthetic, Self::Replay];

    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Synthetic => "Synthetic",
            Self::Replay => "Replay",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Camera => "Preview a connected event camera without recording.",
            Self::Synthetic => "Preview generated test events without a camera.",
            Self::Replay => "Open an MCAP or raw EVT3 recording.",
        }
    }

    pub fn is_live(self) -> bool {
        !self.is_replay()
    }

    pub fn is_replay(self) -> bool {
        matches!(self, Self::Replay)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsGroup {
    Startup,
    Recordings,
    Preview,
    PlaybackShortcuts,
    BenchInstruments,
    Developer,
}

impl SettingsGroup {
    pub const ALL: [Self; 6] = [
        Self::Startup,
        Self::Recordings,
        Self::Preview,
        Self::PlaybackShortcuts,
        Self::BenchInstruments,
        Self::Developer,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Startup => "settings-group-startup",
            Self::Recordings => "settings-group-recordings",
            Self::Preview => "settings-group-preview",
            Self::PlaybackShortcuts => "settings-group-playback",
            Self::BenchInstruments => "settings-group-bench",
            Self::Developer => "settings-group-developer",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Startup => "Startup",
            Self::Recordings => "Recordings",
            Self::Preview => "Preview",
            Self::PlaybackShortcuts => "Playback shortcuts",
            Self::BenchInstruments => "Bench instruments",
            Self::Developer => "Developer",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Startup => 0,
            Self::Recordings => 1,
            Self::Preview => 2,
            Self::PlaybackShortcuts => 3,
            Self::BenchInstruments => 4,
            Self::Developer => 5,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BenchSectionToggle {
    MasterAutoSetup,
    CameraConnect,
    HotPixelCalibration,
    Wavegen,
    Scope,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScopeChannel {
    One,
    Two,
    Three,
    #[default]
    Four,
}

impl ScopeChannel {
    pub const ALL: [Self; 4] = [Self::One, Self::Two, Self::Three, Self::Four];

    pub fn number(self) -> u8 {
        match self {
            Self::One => 1,
            Self::Two => 2,
            Self::Three => 3,
            Self::Four => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::One => "CH1",
            Self::Two => "CH2",
            Self::Three => "CH3",
            Self::Four => "CH4",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::One => "scope-channel-1",
            Self::Two => "scope-channel-2",
            Self::Three => "scope-channel-3",
            Self::Four => "scope-channel-4",
        }
    }

    pub fn from_number(number: u8) -> Option<Self> {
        match number {
            1 => Some(Self::One),
            2 => Some(Self::Two),
            3 => Some(Self::Three),
            4 => Some(Self::Four),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShakerAmplifierPower {
    #[default]
    Off,
    On,
}

impl ShakerAmplifierPower {
    pub fn is_on(self) -> bool {
        matches!(self, Self::On)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::On => "ON",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Off => Self::On,
            Self::On => Self::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlaybackShortcut {
    TogglePlayback,
    SeekBackward,
    SeekForward,
    SeekBackwardLong,
    SeekForwardLong,
    StepBackward,
    StepForward,
    JumpStart,
    JumpEnd,
    SpeedDown,
    SpeedUp,
    ToggleLoop,
    SetInPoint,
    SetOutPoint,
    ClearRange,
}

impl PlaybackShortcut {
    pub const ALL: [Self; 15] = [
        Self::TogglePlayback,
        Self::SeekBackward,
        Self::SeekForward,
        Self::SeekBackwardLong,
        Self::SeekForwardLong,
        Self::StepBackward,
        Self::StepForward,
        Self::JumpStart,
        Self::JumpEnd,
        Self::SpeedDown,
        Self::SpeedUp,
        Self::ToggleLoop,
        Self::SetInPoint,
        Self::SetOutPoint,
        Self::ClearRange,
    ];
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsUpdate {
    pub darken_bench_displays: Option<bool>,
    pub auto_setup_bench: Option<bool>,
    pub auto_setup_camera_connect: Option<bool>,
    pub auto_setup_hot_pixel_calibration: Option<bool>,
    pub auto_setup_wavegen: Option<bool>,
    pub auto_setup_scope: Option<bool>,
    pub fit_to_window: Option<bool>,
    pub output_dir: Option<PathBuf>,
}

impl SettingsUpdate {
    pub fn is_empty(&self) -> bool {
        self.darken_bench_displays.is_none()
            && self.auto_setup_bench.is_none()
            && self.auto_setup_camera_connect.is_none()
            && self.auto_setup_hot_pixel_calibration.is_none()
            && self.auto_setup_wavegen.is_none()
            && self.auto_setup_scope.is_none()
            && self.fit_to_window.is_none()
            && self.output_dir.is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RecordingRenameTarget {
    LoadedRecording,
    NextRecording,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseIntent {
    Window,
    Application,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShellCommand {
    SwitchSource {
        source: CaptureSource,
    },
    ConnectCamera,
    StartSession {
        source: CaptureSource,
    },
    StopSession,
    StartRecording {
        destination: Option<PathBuf>,
    },
    StopRecording,
    CalibrateAndRecord,
    CancelCalibration,
    CancelRecordingPreparation,
    TogglePreview,
    SetPreviewPaused {
        paused: bool,
    },
    ReconnectAll,
    ReconnectPiezo,
    RecheckBenchUsb,
    ApplyWavegenSettings,
    ApplyScopeSettings,
    OpenRecording,
    OpenRecordingFile {
        path: PathBuf,
    },
    InspectRecording,
    OpenOutputFolder,
    ChooseOutputFolder,
    ToggleRerun,
    ToggleReplayLoop,
    ReplayFromStart,
    ReplayPlaybackShortcut {
        shortcut: PlaybackShortcut,
    },
    RenameRecording {
        target: RecordingRenameTarget,
        destination: PathBuf,
    },
    SaveSettings {
        change: SettingsUpdate,
    },
    OpenSettings {
        group: Option<SettingsGroup>,
    },
    OpenCameraControls,
    OpenRecordingContext,
    OpenAbout,
    SaveNeedleCalibration,
    ClearNeedleCalibration,
    SetNeedleScopeChannel {
        channel: ScopeChannel,
    },
    ToggleVoiceCommands {
        enabled: bool,
    },
    FitPreview,
    RequestClose {
        intent: CloseIntent,
    },
}
