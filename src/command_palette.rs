mod catalog;
mod state;

pub(crate) use catalog::{CommandRecordingState, PaletteAction, PaletteContext, PaletteEntry};
pub(crate) use state::CommandPaletteState;

pub(crate) fn entries(query: &str, context: PaletteContext) -> Vec<PaletteEntry> {
    catalog::entries(query, context)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{CentreView, SettingsGroup};

    fn context(
        bench_darkening: bool,
        auto_setup_bench: bool,
        recording: CommandRecordingState,
    ) -> PaletteContext {
        PaletteContext {
            bench_darkening,
            auto_setup_bench,
            recording,
        }
    }

    fn idle_context() -> PaletteContext {
        context(false, false, CommandRecordingState::Idle)
    }

    fn entry(entries: &[PaletteEntry], index: usize) -> &PaletteEntry {
        entries.get(index).expect("palette entry")
    }

    #[test]
    fn empty_query_returns_the_full_catalogue_with_darken_first() {
        let found = entries("", idle_context());
        assert_eq!(found.len(), 16);
        assert_eq!(entry(&found, 0).title, "Darken bench displays");
        assert_eq!(entry(&found, 0).action, PaletteAction::ToggleBenchDisplays);
        assert_eq!(entry(&found, 1).title, "Auto-setup bench");
        assert_eq!(entry(&found, 1).action, PaletteAction::ToggleAutoSetupBench);
        for group in SettingsGroup::ALL {
            assert!(
                found
                    .iter()
                    .any(|entry| entry.action == PaletteAction::OpenSettingsGroup(group)),
                "missing settings group {}",
                group.id()
            );
        }
    }

    #[test]
    fn bench_query_ranks_darken_ahead_of_the_bench_settings_group() {
        let on = entries("bench", context(true, true, CommandRecordingState::Idle));
        assert_eq!(on.len(), 3);
        assert_eq!(entry(&on, 0).title, "Darken bench displays");
        assert_eq!(entry(&on, 0).action, PaletteAction::ToggleBenchDisplays);
        assert!(entry(&on, 0).detail.contains("Currently on"));
        assert_eq!(entry(&on, 1).title, "Auto-setup bench");
        assert_eq!(entry(&on, 1).action, PaletteAction::ToggleAutoSetupBench);
        assert!(entry(&on, 1).detail.contains("Currently on"));
        assert_eq!(entry(&on, 2).title, "Settings: Bench instruments");
        assert_eq!(
            entry(&on, 2).action,
            PaletteAction::OpenSettingsGroup(SettingsGroup::BenchInstruments)
        );

        let off = entries("BENCH", idle_context());
        assert_eq!(entry(&off, 0).action, PaletteAction::ToggleBenchDisplays);
        assert!(entry(&off, 0).detail.contains("Currently off"));
        assert_eq!(entry(&off, 1).action, PaletteAction::ToggleAutoSetupBench);
        assert!(entry(&off, 1).detail.contains("Currently off"));
    }

    #[test]
    fn auto_setup_bench_entry_reflects_state_and_matches_auto_setup_queries() {
        let off = entries("auto-setup", idle_context());
        assert_eq!(off.len(), 1);
        assert_eq!(entry(&off, 0).action, PaletteAction::ToggleAutoSetupBench);
        assert!(entry(&off, 0).detail.contains("Currently off"));

        let on = entries(
            "AUTO-SETUP",
            context(false, true, CommandRecordingState::Idle),
        );
        assert_eq!(on.len(), 1);
        assert_eq!(entry(&on, 0).action, PaletteAction::ToggleAutoSetupBench);
        assert!(entry(&on, 0).detail.contains("Currently on"));
    }

    #[test]
    fn filtering_is_case_insensitive_over_title_detail_and_keywords() {
        for query in ["wavegen", "WAVEGEN", "oscilloscope", "USB"] {
            let found = entries(query, idle_context());
            assert_eq!(found.len(), 3, "{query}");
            assert_eq!(
                entry(&found, 0).action,
                PaletteAction::ToggleBenchDisplays,
                "{query}"
            );
            assert_eq!(
                entry(&found, 1).action,
                PaletteAction::ToggleAutoSetupBench,
                "{query}"
            );
            assert_eq!(
                entry(&found, 2).action,
                PaletteAction::OpenSettingsGroup(SettingsGroup::BenchInstruments),
                "{query}"
            );
        }
        let darkening = entries("darken", idle_context());
        assert!(
            darkening
                .iter()
                .any(|entry| entry.action == PaletteAction::ToggleBenchDisplays)
        );
    }

    #[test]
    fn settings_query_keeps_the_six_groups_in_catalogue_order() {
        let found = entries("settings", idle_context());
        let titles: Vec<&str> = found.iter().map(|entry| entry.title).collect();
        assert_eq!(
            titles.get(..6).expect("six settings groups"),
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
        let found = entries("centre view", idle_context());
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
        let start = entries("recording", idle_context());
        let start = start
            .iter()
            .find(|entry| entry.action == PaletteAction::ToggleRecording)
            .expect("start recording entry");
        assert_eq!(start.title, "Start recording");
        assert!(start.detail.contains("MCAP"));

        let stop = entries(
            "recording",
            context(false, false, CommandRecordingState::Recording),
        );
        let stop = stop
            .iter()
            .find(|entry| entry.action == PaletteAction::ToggleRecording)
            .expect("stop recording entry");
        assert_eq!(stop.title, "Stop recording");
        assert!(stop.detail.contains("Finalize"));

        let preparing = entries(
            "recording",
            context(false, false, CommandRecordingState::Preparing),
        );
        let preparing = preparing
            .iter()
            .find(|entry| entry.action == PaletteAction::ToggleRecording)
            .expect("cancel bench setup entry");
        assert_eq!(preparing.title, "Cancel bench setup");
        assert_eq!(
            preparing.detail,
            "Stop recording preparation without starting."
        );

        let cancel_query = entries(
            "cancel",
            context(false, false, CommandRecordingState::Preparing),
        );
        assert_eq!(cancel_query.len(), 1);
        assert_eq!(entry(&cancel_query, 0).title, "Cancel bench setup");
        assert_eq!(
            entry(&cancel_query, 0).action,
            PaletteAction::ToggleRecording
        );
        assert!(entries("cancel", idle_context()).is_empty());

        assert_eq!(
            CommandRecordingState::resolve(true, true),
            CommandRecordingState::Preparing
        );
        let preparing_overrides_recording = entries(
            "recording",
            context(false, false, CommandRecordingState::resolve(true, true)),
        );
        let preparing_overrides_recording = preparing_overrides_recording
            .iter()
            .find(|entry| entry.action == PaletteAction::ToggleRecording)
            .expect("cancel bench setup entry while preparation active");
        assert_eq!(preparing_overrides_recording.title, "Cancel bench setup");
    }

    #[test]
    fn unmatched_query_returns_no_entries_and_no_selection() {
        let found = entries("zzzz-no-match", idle_context());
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
    fn palette_commands_mutate_query_and_keep_selection_in_range() {
        let found = entries("bench", idle_context());
        let mut state = CommandPaletteState::new();
        state.set_query("bench".to_owned());
        assert_eq!(state.query, "bench");
        state.move_selection(99, found.len());
        assert_eq!(state.selected, found.len() - 1);
        state.set_query("benc".to_owned());
        assert_eq!(state.query, "benc");
        assert_eq!(state.selected, 0);
        assert_eq!(
            state.selected_entry(&found).map(|entry| entry.title),
            Some("Darken bench displays")
        );
    }

    #[test]
    fn selected_entry_returns_none_when_selection_is_out_of_range() {
        let found = entries("bench", idle_context());
        let mut state = CommandPaletteState::new();
        state.selected = 99;
        assert!(state.selected_entry(&found).is_none());
        state.selected = 0;
        assert_eq!(
            state.selected_entry(&found).map(|entry| entry.title),
            Some("Darken bench displays")
        );
    }

    #[test]
    fn palette_context_models_recording_preparation_priority() {
        let context = context(false, true, CommandRecordingState::resolve(true, true));
        assert_eq!(context.recording, CommandRecordingState::Preparing);
        assert!(context.auto_setup_bench);
        let found = catalog::entries("cancel", context);
        assert_eq!(found.len(), 1);
        assert_eq!(entry(&found, 0).action, PaletteAction::ToggleRecording);
        assert_eq!(
            CommandRecordingState::resolve(false, true),
            CommandRecordingState::Recording
        );
        assert_eq!(
            CommandRecordingState::resolve(false, false),
            CommandRecordingState::Idle
        );
    }
}
