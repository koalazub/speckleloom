use crate::settings::{CentreView, SettingsGroup};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaletteAction {
    OpenSettingsGroup(&'static str, &'static str),
    ToggleBenchDisplays,
    ToggleAutoSetupBench,
    ToggleRecording,
    TogglePreview,
    SetCentreView(CentreView),
    OpenCameraControls,
    FitPreview,
    ToggleRerun,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaletteEntry {
    pub(crate) title: &'static str,
    pub(crate) detail: String,
    pub(crate) keywords: &'static str,
    pub(crate) action: PaletteAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandRecordingState {
    Idle,
    Preparing,
    Recording,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PaletteContext {
    pub(crate) bench_darkening: bool,
    pub(crate) auto_setup_bench: bool,
    pub(crate) recording: CommandRecordingState,
}

impl PaletteContext {
    pub(crate) fn from_flags(
        bench_darkening: bool,
        auto_setup_bench: bool,
        recording_active: bool,
        preparation_active: bool,
    ) -> Self {
        let recording = if preparation_active {
            CommandRecordingState::Preparing
        } else if recording_active {
            CommandRecordingState::Recording
        } else {
            CommandRecordingState::Idle
        };
        Self {
            bench_darkening,
            auto_setup_bench,
            recording,
        }
    }
}

fn settings_group_entry(group: SettingsGroup) -> PaletteEntry {
    let (title, detail, keywords) = match group {
        SettingsGroup::Startup => (
            "Settings: Startup",
            "Open Settings at Startup.",
            "settings startup source launch window size default camera replay",
        ),
        SettingsGroup::Recordings => (
            "Settings: Recordings",
            "Open Settings at Recordings.",
            "settings recordings output folder save destination mcap path",
        ),
        SettingsGroup::Preview => (
            "Settings: Preview",
            "Open Settings at Preview.",
            "settings preview appearance theme accumulation fit window events",
        ),
        SettingsGroup::PlaybackShortcuts => (
            "Settings: Playback shortcuts",
            "Open Settings at Playback shortcuts.",
            "settings playback shortcuts keys keyboard replay controls",
        ),
        SettingsGroup::BenchInstruments => (
            "Settings: Bench instruments",
            "Open Settings at Bench instruments.",
            "settings bench instruments wavegen oscilloscope usb darken displays screen auto setup preset",
        ),
        SettingsGroup::Developer => (
            "Settings: Developer",
            "Open Settings at Developer.",
            "settings developer telemetry metrics diagnostics counters",
        ),
    };
    let (id, group_title) = group.palette_target();
    PaletteEntry {
        title,
        detail: detail.to_owned(),
        keywords,
        action: PaletteAction::OpenSettingsGroup(id, group_title),
    }
}

fn recording_entry(recording: CommandRecordingState) -> PaletteEntry {
    let (title, detail) = match recording {
        CommandRecordingState::Preparing => (
            "Cancel bench setup",
            "Stop recording preparation without starting.",
        ),
        CommandRecordingState::Recording => {
            ("Stop recording", "Finalize and stop the active recording.")
        }
        CommandRecordingState::Idle => (
            "Start recording",
            "Start recording the active preview to MCAP.",
        ),
    };
    PaletteEntry {
        title,
        detail: detail.to_owned(),
        keywords: "recording record mcap capture start stop finalize",
        action: PaletteAction::ToggleRecording,
    }
}

pub(crate) fn entries(query: &str, context: PaletteContext) -> Vec<PaletteEntry> {
    let mut catalogue = vec![
        PaletteEntry {
            title: "Darken bench displays",
            detail: if context.bench_darkening {
                "Currently on. Restore bench displays.".to_owned()
            } else {
                "Currently off. Blank bench screens while recording.".to_owned()
            },
            keywords: "bench displays darken wavegen oscilloscope usb screen blank instruments",
            action: PaletteAction::ToggleBenchDisplays,
        },
        PaletteEntry {
            title: "Auto-setup bench",
            detail: if context.auto_setup_bench {
                "Currently on. Disable automatic bench setup.".to_owned()
            } else {
                "Currently off. Stage bench on launch and arm on record.".to_owned()
            },
            keywords: "bench auto setup launch stage preset wavegen oscilloscope usb instruments",
            action: PaletteAction::ToggleAutoSetupBench,
        },
    ];
    catalogue.extend(SettingsGroup::ALL.map(settings_group_entry));
    catalogue.push(recording_entry(context.recording));
    catalogue.extend([
        PaletteEntry {
            title: "Pause or resume preview",
            detail: "Pause or resume the event preview.".to_owned(),
            keywords: "preview pause resume freeze hold events",
            action: PaletteAction::TogglePreview,
        },
        PaletteEntry {
            title: "Show Events centre view",
            detail: CentreView::Events.description().to_owned(),
            keywords: "centre view events pane show layout",
            action: PaletteAction::SetCentreView(CentreView::Events),
        },
        PaletteEntry {
            title: "Show Split centre view",
            detail: CentreView::Split.description().to_owned(),
            keywords: "centre view split panes show layout piezo graph",
            action: PaletteAction::SetCentreView(CentreView::Split),
        },
        PaletteEntry {
            title: "Show Contact centre view",
            detail: CentreView::Piezo.description().to_owned(),
            keywords: "centre view contact piezo graph pane show layout",
            action: PaletteAction::SetCentreView(CentreView::Piezo),
        },
        PaletteEntry {
            title: "Open camera controls",
            detail: "Open the camera controls window.".to_owned(),
            keywords: "camera controls biases device window settings",
            action: PaletteAction::OpenCameraControls,
        },
        PaletteEntry {
            title: "Fit preview to window",
            detail: "Fit the preview to the available pane.".to_owned(),
            keywords: "preview fit window zoom scale pane",
            action: PaletteAction::FitPreview,
        },
        PaletteEntry {
            title: "Toggle Rerun stream",
            detail: "Connect or disconnect the live Rerun stream.".to_owned(),
            keywords: "rerun stream viewer connect disconnect live",
            action: PaletteAction::ToggleRerun,
        },
    ]);
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return catalogue;
    }
    catalogue
        .into_iter()
        .filter(|entry| {
            format!("{} {} {}", entry.title, entry.detail, entry.keywords)
                .to_lowercase()
                .contains(&needle)
        })
        .collect()
}
