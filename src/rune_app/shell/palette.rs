use super::centre::CentreView;
use super::commands::SettingsGroup;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    OpenSettingsGroup(SettingsGroup),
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
pub struct PaletteEntry {
    pub title: &'static str,
    pub detail: String,
    pub keywords: &'static str,
    pub action: PaletteAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandRecordingState {
    Idle,
    Preparing,
    Recording,
}

impl CommandRecordingState {
    pub fn resolve(preparation_active: bool, recording_active: bool) -> Self {
        if preparation_active {
            Self::Preparing
        } else if recording_active {
            Self::Recording
        } else {
            Self::Idle
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteContext {
    pub bench_darkening: bool,
    pub auto_setup_bench: bool,
    pub recording: CommandRecordingState,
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
    PaletteEntry {
        title,
        detail: detail.to_owned(),
        keywords,
        action: PaletteAction::OpenSettingsGroup(group),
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

pub fn entries(query: &str, context: PaletteContext) -> Vec<PaletteEntry> {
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaletteState {
    pub open: bool,
    pub query: String,
    pub selected: usize,
}

impl PaletteState {
    pub fn open(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected = 0;
    }

    pub fn set_query(&mut self, query: String) {
        self.query = query;
        self.selected = 0;
    }

    pub fn move_selection(&mut self, delta: isize, count: usize) {
        if count == 0 {
            self.selected = 0;
            return;
        }
        let next = self.selected as isize + delta;
        self.selected = next.clamp(0, count as isize - 1) as usize;
    }

    pub fn selected_entry<'a>(
        &self,
        palette_entries: &'a [PaletteEntry],
    ) -> Option<&'a PaletteEntry> {
        palette_entries.get(self.selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> PaletteContext {
        PaletteContext {
            bench_darkening: false,
            auto_setup_bench: false,
            recording: CommandRecordingState::Idle,
        }
    }

    #[test]
    fn catalogue_has_sixteen_entries_in_stable_contract_order() -> Result<(), String> {
        let all = entries("", context());
        if all.len() != 16 {
            return Err(format!("expected 16 palette entries, got {}", all.len()));
        }
        let titles: Vec<&'static str> = all.iter().map(|entry| entry.title).collect();
        let expected = [
            "Darken bench displays",
            "Auto-setup bench",
            "Settings: Startup",
            "Settings: Recordings",
            "Settings: Preview",
            "Settings: Playback shortcuts",
            "Settings: Bench instruments",
            "Settings: Developer",
            "Start recording",
            "Pause or resume preview",
            "Show Events centre view",
            "Show Split centre view",
            "Show Contact centre view",
            "Open camera controls",
            "Fit preview to window",
            "Toggle Rerun stream",
        ];
        if titles != expected {
            return Err(format!("unexpected palette order: {titles:?}"));
        }
        Ok(())
    }

    #[test]
    fn dynamic_entries_reflect_context_and_filtering_preserves_order() -> Result<(), String> {
        let preparing = PaletteContext {
            bench_darkening: true,
            auto_setup_bench: true,
            recording: CommandRecordingState::Preparing,
        };
        let all = entries("", preparing);
        if all.first().map(|entry| entry.detail.as_str())
            != Some("Currently on. Restore bench displays.")
        {
            return Err("bench darkening detail did not reflect context".into());
        }
        if !all.iter().any(|entry| entry.title == "Cancel bench setup") {
            return Err("preparation context should offer cancel".into());
        }
        let with_idle = entries("bench", context());
        let idle_titles: Vec<&str> = with_idle.iter().map(|entry| entry.title).collect();
        let expected_idle = [
            "Darken bench displays",
            "Auto-setup bench",
            "Settings: Bench instruments",
        ];
        if idle_titles != expected_idle {
            return Err(format!("unexpected bench filter results: {idle_titles:?}"));
        }
        let preparing_titles: Vec<&str> = entries("bench", preparing)
            .iter()
            .map(|entry| entry.title)
            .collect();
        if !preparing_titles.contains(&"Cancel bench setup") {
            return Err("preparing context filter should include cancel bench setup".into());
        }
        let split = entries("  SPLIT  ", context());
        if split.len() != 1
            || split.first().map(|entry| entry.title) != Some("Show Split centre view")
        {
            return Err("case-insensitive trimmed filter failed".into());
        }
        if !entries("no-such-command", context()).is_empty() {
            return Err("unknown query should return no entries".into());
        }
        Ok(())
    }

    #[test]
    fn selection_resets_on_query_and_clamps_to_entry_count() {
        let mut state = PaletteState::default();
        state.open();
        assert!(state.open);
        state.move_selection(3, 4);
        assert_eq!(state.selected, 3);
        state.move_selection(9, 4);
        assert_eq!(state.selected, 3);
        state.move_selection(-9, 4);
        assert_eq!(state.selected, 0);
        state.move_selection(1, 0);
        assert_eq!(state.selected, 0);
        state.set_query("bench".into());
        assert_eq!(state.selected, 0);
        assert_eq!(state.query, "bench");
        let list = entries("", context());
        state.move_selection(2, list.len());
        assert_eq!(
            state.selected_entry(&list).map(|entry| entry.title),
            Some("Settings: Startup")
        );
        state.close();
        assert!(!state.open);
        assert!(state.query.is_empty());
        assert_eq!(state.selected, 0);
    }
}
