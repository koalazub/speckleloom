use crate::settings::CentreView;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteAction {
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
pub struct PaletteEntry {
    pub title: &'static str,
    pub detail: String,
    pub keywords: &'static str,
    pub action: PaletteAction,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandPaletteState {
    pub query: String,
    pub selected: usize,
}

impl CommandPaletteState {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            selected: 0,
        }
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
        if palette_entries.is_empty() {
            return None;
        }
        let index = self.selected.min(palette_entries.len() - 1);
        Some(&palette_entries[index])
    }
}

pub fn entries(
    query: &str,
    bench_darkening: bool,
    auto_setup_bench: bool,
    recording_active: bool,
    preparation_active: bool,
) -> Vec<PaletteEntry> {
    let catalogue = vec![
        PaletteEntry {
            title: "Darken bench displays",
            detail: if bench_darkening {
                "Currently on. Restore bench displays.".to_owned()
            } else {
                "Currently off. Blank bench screens while recording.".to_owned()
            },
            keywords: "bench displays darken wavegen oscilloscope usb screen blank instruments",
            action: PaletteAction::ToggleBenchDisplays,
        },
        PaletteEntry {
            title: "Auto-setup bench",
            detail: if auto_setup_bench {
                "Currently on. Disable automatic bench setup.".to_owned()
            } else {
                "Currently off. Stage bench on launch and arm on record.".to_owned()
            },
            keywords: "bench auto setup launch stage preset wavegen oscilloscope usb instruments",
            action: PaletteAction::ToggleAutoSetupBench,
        },
        PaletteEntry {
            title: "Settings: Startup",
            detail: "Open Settings at Startup.".to_owned(),
            keywords: "settings startup source launch window size default camera replay",
            action: PaletteAction::OpenSettingsGroup("settings-group-startup", "Startup"),
        },
        PaletteEntry {
            title: "Settings: Recordings",
            detail: "Open Settings at Recordings.".to_owned(),
            keywords: "settings recordings output folder save destination mcap path",
            action: PaletteAction::OpenSettingsGroup("settings-group-recordings", "Recordings"),
        },
        PaletteEntry {
            title: "Settings: Preview",
            detail: "Open Settings at Preview.".to_owned(),
            keywords: "settings preview appearance theme accumulation fit window events",
            action: PaletteAction::OpenSettingsGroup("settings-group-preview", "Preview"),
        },
        PaletteEntry {
            title: "Settings: Playback shortcuts",
            detail: "Open Settings at Playback shortcuts.".to_owned(),
            keywords: "settings playback shortcuts keys keyboard replay controls",
            action: PaletteAction::OpenSettingsGroup(
                "settings-group-playback",
                "Playback shortcuts",
            ),
        },
        PaletteEntry {
            title: "Settings: Bench instruments",
            detail: "Open Settings at Bench instruments.".to_owned(),
            keywords: "settings bench instruments wavegen oscilloscope usb darken displays screen auto setup preset",
            action: PaletteAction::OpenSettingsGroup("settings-group-bench", "Bench instruments"),
        },
        PaletteEntry {
            title: "Settings: Developer",
            detail: "Open Settings at Developer.".to_owned(),
            keywords: "settings developer telemetry metrics diagnostics counters",
            action: PaletteAction::OpenSettingsGroup("settings-group-developer", "Developer"),
        },
        PaletteEntry {
            title: if preparation_active {
                "Cancel bench setup"
            } else if recording_active {
                "Stop recording"
            } else {
                "Start recording"
            },
            detail: if preparation_active {
                "Stop recording preparation without starting.".to_owned()
            } else if recording_active {
                "Finalize and stop the active recording.".to_owned()
            } else {
                "Start recording the active preview to MCAP.".to_owned()
            },
            keywords: "recording record mcap capture start stop finalize",
            action: PaletteAction::ToggleRecording,
        },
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
    ];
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_returns_the_full_catalogue_with_darken_first() {
        let found = entries("", false, false, false, false);
        assert_eq!(found.len(), 16);
        assert_eq!(found[0].title, "Darken bench displays");
        assert_eq!(found[0].action, PaletteAction::ToggleBenchDisplays);
        assert_eq!(found[1].title, "Auto-setup bench");
        assert_eq!(found[1].action, PaletteAction::ToggleAutoSetupBench);
        for (id, title) in [
            ("settings-group-startup", "Startup"),
            ("settings-group-recordings", "Recordings"),
            ("settings-group-preview", "Preview"),
            ("settings-group-playback", "Playback shortcuts"),
            ("settings-group-bench", "Bench instruments"),
            ("settings-group-developer", "Developer"),
        ] {
            assert!(
                found
                    .iter()
                    .any(|entry| entry.action == PaletteAction::OpenSettingsGroup(id, title)),
                "missing settings group {id}"
            );
        }
    }

    #[test]
    fn bench_query_ranks_darken_ahead_of_the_bench_settings_group() {
        let on = entries("bench", true, true, false, false);
        assert_eq!(on.len(), 3);
        assert_eq!(on[0].title, "Darken bench displays");
        assert_eq!(on[0].action, PaletteAction::ToggleBenchDisplays);
        assert!(on[0].detail.contains("Currently on"));
        assert_eq!(on[1].title, "Auto-setup bench");
        assert_eq!(on[1].action, PaletteAction::ToggleAutoSetupBench);
        assert!(on[1].detail.contains("Currently on"));
        assert_eq!(on[2].title, "Settings: Bench instruments");
        assert_eq!(
            on[2].action,
            PaletteAction::OpenSettingsGroup("settings-group-bench", "Bench instruments")
        );

        let off = entries("BENCH", false, false, false, false);
        assert_eq!(off[0].action, PaletteAction::ToggleBenchDisplays);
        assert!(off[0].detail.contains("Currently off"));
        assert_eq!(off[1].action, PaletteAction::ToggleAutoSetupBench);
        assert!(off[1].detail.contains("Currently off"));
    }

    #[test]
    fn auto_setup_bench_entry_reflects_state_and_matches_auto_setup_queries() {
        let off = entries("auto-setup", false, false, false, false);
        assert_eq!(off.len(), 1);
        assert_eq!(off[0].action, PaletteAction::ToggleAutoSetupBench);
        assert!(off[0].detail.contains("Currently off"));

        let on = entries("AUTO-SETUP", false, true, false, false);
        assert_eq!(on.len(), 1);
        assert_eq!(on[0].action, PaletteAction::ToggleAutoSetupBench);
        assert!(on[0].detail.contains("Currently on"));
    }

    #[test]
    fn filtering_is_case_insensitive_over_title_detail_and_keywords() {
        for query in ["wavegen", "WAVEGEN", "oscilloscope", "USB"] {
            let found = entries(query, false, false, false, false);
            assert_eq!(found.len(), 3, "{query}");
            assert_eq!(
                found[0].action,
                PaletteAction::ToggleBenchDisplays,
                "{query}"
            );
            assert_eq!(
                found[1].action,
                PaletteAction::ToggleAutoSetupBench,
                "{query}"
            );
            assert_eq!(
                found[2].action,
                PaletteAction::OpenSettingsGroup("settings-group-bench", "Bench instruments"),
                "{query}"
            );
        }
        let darkening = entries("darken", false, false, false, false);
        assert!(
            darkening
                .iter()
                .any(|entry| entry.action == PaletteAction::ToggleBenchDisplays)
        );
    }

    #[test]
    fn settings_query_keeps_the_six_groups_in_catalogue_order() {
        let found = entries("settings", false, false, false, false);
        let titles: Vec<&str> = found.iter().map(|entry| entry.title).collect();
        assert_eq!(
            &titles[..6],
            [
                "Settings: Startup",
                "Settings: Recordings",
                "Settings: Preview",
                "Settings: Playback shortcuts",
                "Settings: Bench instruments",
                "Settings: Developer",
            ]
        );
    }

    #[test]
    fn centre_view_query_returns_events_split_and_contact_in_order() {
        let found = entries("centre view", false, false, false, false);
        let actions: Vec<PaletteAction> = found.iter().map(|entry| entry.action).collect();
        assert_eq!(
            actions,
            [
                PaletteAction::SetCentreView(CentreView::Events),
                PaletteAction::SetCentreView(CentreView::Split),
                PaletteAction::SetCentreView(CentreView::Piezo),
            ]
        );
    }

    #[test]
    fn recording_entry_follows_preparation_and_recording_active() {
        let start = entries("recording", false, false, false, false);
        let start = start
            .iter()
            .find(|entry| entry.action == PaletteAction::ToggleRecording)
            .expect("start recording entry");
        assert_eq!(start.title, "Start recording");
        assert!(start.detail.contains("MCAP"));

        let stop = entries("recording", false, false, true, false);
        let stop = stop
            .iter()
            .find(|entry| entry.action == PaletteAction::ToggleRecording)
            .expect("stop recording entry");
        assert_eq!(stop.title, "Stop recording");
        assert!(stop.detail.contains("Finalize"));

        let preparing = entries("recording", false, false, false, true);
        let preparing = preparing
            .iter()
            .find(|entry| entry.action == PaletteAction::ToggleRecording)
            .expect("cancel bench setup entry");
        assert_eq!(preparing.title, "Cancel bench setup");
        assert_eq!(
            preparing.detail,
            "Stop recording preparation without starting."
        );

        let cancel_query = entries("cancel", false, false, false, true);
        assert_eq!(cancel_query.len(), 1);
        assert_eq!(cancel_query[0].title, "Cancel bench setup");
        assert_eq!(cancel_query[0].action, PaletteAction::ToggleRecording);
        assert!(entries("cancel", false, false, false, false).is_empty());

        let preparing_overrides_recording = entries("recording", false, false, true, true);
        let preparing_overrides_recording = preparing_overrides_recording
            .iter()
            .find(|entry| entry.action == PaletteAction::ToggleRecording)
            .expect("cancel bench setup entry while preparation active");
        assert_eq!(preparing_overrides_recording.title, "Cancel bench setup");
    }

    #[test]
    fn unmatched_query_returns_no_entries_and_no_selection() {
        let found = entries("zzzz-no-match", false, false, false, false);
        assert!(found.is_empty());
        let state = CommandPaletteState::new();
        assert!(state.selected_entry(&found).is_none());
    }

    #[test]
    fn selection_clamps_to_the_entry_count_and_resets_on_query_change() {
        let mut state = CommandPaletteState::new();
        assert_eq!(state.query, "");
        assert_eq!(state.selected, 0);
        state.set_query("bench".to_owned());
        assert_eq!(state.selected, 0);
        state.move_selection(10, 3);
        assert_eq!(state.selected, 2);
        state.move_selection(-5, 3);
        assert_eq!(state.selected, 0);
        state.move_selection(1, 0);
        assert_eq!(state.selected, 0);
        state.move_selection(2, 3);
        assert_eq!(state.selected, 2);
        state.set_query("wavegen".to_owned());
        assert_eq!(state.selected, 0);
        assert_eq!(state.query, "wavegen");
    }

    #[test]
    fn selected_entry_clamps_an_out_of_range_selection() {
        let found = entries("bench", false, false, false, false);
        let mut state = CommandPaletteState::new();
        state.selected = 99;
        assert_eq!(
            state.selected_entry(&found).map(|entry| entry.title),
            Some("Settings: Bench instruments")
        );
        state.selected = 0;
        assert_eq!(
            state.selected_entry(&found).map(|entry| entry.title),
            Some("Darken bench displays")
        );
    }
}
