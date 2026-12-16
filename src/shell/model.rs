use crate::*;
use gpui::Window;

const MAX_CACHED_PREFERENCES: usize = 2;
const MAX_CACHED_CAPTURE_SNAPSHOTS: usize = 4;

struct CachedPreferences {
    source: std::sync::Weak<std::sync::Mutex<settings::Settings>>,
    revision: u64,
    settings: std::sync::Arc<settings::Settings>,
}

struct CachedCaptureSnapshot {
    source: process_supervisor::SnapshotSource,
    snapshot: std::sync::Weak<Snapshot>,
}

thread_local! {
    static PREFERENCES_CACHE: std::cell::RefCell<Vec<CachedPreferences>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static CAPTURE_SNAPSHOTS: std::cell::RefCell<Vec<CachedCaptureSnapshot>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn capture_preferences(
    preferences: &std::sync::Arc<std::sync::Mutex<settings::Settings>>,
) -> std::sync::Arc<settings::Settings> {
    let revision = settings::preferences_revision();
    let pointer = std::sync::Arc::as_ptr(preferences);
    PREFERENCES_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|entry| entry.source.strong_count() > 0);
        if let Some(entry) = cache
            .iter_mut()
            .find(|entry| entry.source.as_ptr() == pointer)
        {
            if entry.revision == revision {
                return std::sync::Arc::clone(&entry.settings);
            }
            let settings = std::sync::Arc::new(
                preferences
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone(),
            );
            entry.revision = revision;
            entry.settings = std::sync::Arc::clone(&settings);
            return settings;
        }
        let settings = std::sync::Arc::new(
            preferences
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone(),
        );
        if cache.len() >= MAX_CACHED_PREFERENCES {
            cache.remove(0);
        }
        cache.push(CachedPreferences {
            source: std::sync::Arc::downgrade(preferences),
            revision,
            settings: std::sync::Arc::clone(&settings),
        });
        settings
    })
}

pub(crate) fn with_preferences<T>(
    preferences: &std::sync::Arc<std::sync::Mutex<settings::Settings>>,
    read: impl FnOnce(&settings::Settings) -> T,
) -> T {
    let preferences = preferences
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    read(&preferences)
}

pub(super) fn store_capture_snapshot(supervisor: &Supervisor, snapshot: std::sync::Arc<Snapshot>) {
    let source = supervisor.snapshot_source();
    CAPTURE_SNAPSHOTS.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|entry| entry.source.is_live() && !entry.source.matches(supervisor));
        if cache.len() >= MAX_CACHED_CAPTURE_SNAPSHOTS {
            cache.remove(0);
        }
        cache.push(CachedCaptureSnapshot {
            source,
            snapshot: std::sync::Arc::downgrade(&snapshot),
        });
    });
}

pub(super) fn forget_capture_snapshot(supervisor: &Supervisor) {
    CAPTURE_SNAPSHOTS.with(|cache| {
        cache
            .borrow_mut()
            .retain(|entry| entry.source.is_live() && !entry.source.matches(supervisor));
    });
}

fn cached_capture_snapshot(supervisor: &Supervisor) -> Option<std::sync::Arc<Snapshot>> {
    CAPTURE_SNAPSHOTS.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|entry| entry.source.is_live() && entry.snapshot.strong_count() > 0);
        cache
            .iter()
            .find(|entry| entry.source.matches(supervisor))
            .and_then(|entry| entry.snapshot.upgrade())
    })
}

fn capture_snapshot(supervisor: &Supervisor) -> std::sync::Arc<Snapshot> {
    cached_capture_snapshot(supervisor).unwrap_or_else(|| supervisor.snapshot_shared())
}

impl CaptureWindow {
    pub(crate) fn applied_snapshot(&self) -> std::sync::Arc<Snapshot> {
        capture_snapshot(&self.supervisor)
    }
}

pub(crate) struct CaptureViewModel {
    pub(crate) palette: ui_design::Palette,
    pub(crate) layout: ui_design::ShellLayout,
    pub(crate) snapshot: std::sync::Arc<Snapshot>,
    pub(crate) preferences: std::sync::Arc<settings::Settings>,
    pub(crate) developer_mode: bool,
    pub(crate) recording_phase: Option<capture_protocol::wire::RecordingPhase>,
    pub(crate) recording_live: bool,
    pub(crate) recording_elapsed_label: String,
    pub(crate) recording_color: u32,
    pub(crate) recording_status_text: String,
    pub(crate) active: bool,
    pub(crate) fit_to_window: bool,
    pub(crate) output_folder_name: String,
}

impl CaptureViewModel {
    pub(crate) fn capture(capture: &CaptureWindow, window: &Window) -> Self {
        let palette = ui_design::Palette::for_appearance(window.appearance());
        let viewport = window.viewport_size();
        let layout = ui_design::shell_layout(viewport.width.into(), viewport.height.into());
        let snapshot = capture_snapshot(&capture.supervisor);
        let sensor_clock_us = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.acquisition.sensor_clock_us);
        let recording_phase = capture.command_state.recording_phase();
        let recording_live = matches!(
            recording_phase,
            Some(
                capture_protocol::wire::RecordingPhase::Starting
                    | capture_protocol::wire::RecordingPhase::Recording
                    | capture_protocol::wire::RecordingPhase::Flushing
            )
        );
        let recording_elapsed_label = capture
            .recording_clock
            .elapsed(std::time::Instant::now(), sensor_clock_us)
            .map(recording_presentation::format_elapsed)
            .unwrap_or_else(|| "00:00".to_owned());
        let recording_color = match recording_phase {
            Some(capture_protocol::wire::RecordingPhase::Starting)
            | Some(capture_protocol::wire::RecordingPhase::Flushing) => palette.warning,
            Some(capture_protocol::wire::RecordingPhase::Recording) => palette.danger,
            _ => palette.secondary,
        };
        let recording_status_text = format!(
            "{} {}",
            recording_presentation::recording_symbol(recording_phase),
            recording_presentation::recording_summary(recording_phase)
        );
        let active = matches!(
            snapshot.phase,
            Phase::Starting | Phase::Running | Phase::Stopping
        );
        let preferences = capture_preferences(&capture.preferences);
        let developer_mode = preferences.developer_mode();
        let fit_to_window = preferences.fit_to_window();
        let output_folder_name = preferences
            .output_dir()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| preferences.output_dir().display().to_string());
        Self {
            palette,
            layout,
            snapshot,
            preferences,
            developer_mode,
            recording_phase,
            recording_live,
            recording_elapsed_label,
            recording_color,
            recording_status_text,
            active,
            fit_to_window,
            output_folder_name,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use std::sync::{Arc, Mutex};

    #[test]
    fn preferences_cache_reuses_shared_settings_until_revision_changes() {
        let preferences = Arc::new(Mutex::new(settings::Settings::default()));
        let first = capture_preferences(&preferences);
        let second = capture_preferences(&preferences);
        assert!(Arc::ptr_eq(&first, &second));
        let changed = preferences
            .lock()
            .unwrap()
            .changed(settings::SettingsChanges {
                developer_mode: Some(!first.developer_mode()),
                ..Default::default()
            })
            .unwrap();
        *preferences.lock().unwrap() = changed;
        let third = capture_preferences(&preferences);
        assert!(!Arc::ptr_eq(&second, &third));
        assert_eq!(third.developer_mode(), !second.developer_mode());
        let fourth = capture_preferences(&preferences);
        assert!(Arc::ptr_eq(&third, &fourth));
    }

    #[test]
    fn capture_snapshot_cache_reuses_arc_and_prunes_dropped_supervisors() {
        let supervisor = Supervisor::new();
        let snapshot = Arc::new(Snapshot {
            message: "fixture".into(),
            ..Snapshot::default()
        });
        store_capture_snapshot(&supervisor, Arc::clone(&snapshot));
        let cached = cached_capture_snapshot(&supervisor).expect("cached snapshot");
        assert!(Arc::ptr_eq(&cached, &snapshot));
        let replacement = Arc::new(Snapshot {
            message: "replacement".into(),
            ..Snapshot::default()
        });
        store_capture_snapshot(&supervisor, Arc::clone(&replacement));
        assert!(Arc::ptr_eq(
            &cached_capture_snapshot(&supervisor).unwrap(),
            &replacement
        ));
        let other = Supervisor::new();
        assert!(cached_capture_snapshot(&other).is_none());
        drop(supervisor);
        forget_capture_snapshot(&other);
        assert!(cached_capture_snapshot(&other).is_none());
    }

    #[test]
    fn capture_snapshot_cache_does_not_pin_replaced_snapshot_allocations() {
        let supervisor = Supervisor::new();
        let snapshot = Arc::new(Snapshot {
            message: "ephemeral".into(),
            ..Snapshot::default()
        });
        store_capture_snapshot(&supervisor, Arc::clone(&snapshot));
        assert!(cached_capture_snapshot(&supervisor).is_some());
        drop(snapshot);
        assert!(
            cached_capture_snapshot(&supervisor).is_none(),
            "the UI snapshot cache must not keep a replaced snapshot alive"
        );
    }

    #[test]
    fn capture_snapshot_prefers_the_applied_view_snapshot_and_falls_back_when_forgotten() {
        let supervisor = Supervisor::new();
        let applied = Arc::new(Snapshot {
            message: "applied".into(),
            ..Snapshot::default()
        });
        store_capture_snapshot(&supervisor, Arc::clone(&applied));
        let pending = Snapshot {
            message: "pending".into(),
            ..Snapshot::default()
        };
        let _control = supervisor.install_test_control_channel(pending.clone());
        assert_eq!(supervisor.snapshot().message, "pending");
        assert!(Arc::ptr_eq(&capture_snapshot(&supervisor), &applied));
        forget_capture_snapshot(&supervisor);
        let fresh = capture_snapshot(&supervisor);
        assert_eq!(fresh.message, pending.message);
        assert!(!Arc::ptr_eq(&fresh, &applied));
        assert!(Arc::ptr_eq(&fresh, &supervisor.snapshot_shared()));
    }

    #[test]
    fn capture_snapshot_fallback_reads_shared_snapshot_without_flushing_bench_setup() {
        let supervisor = Supervisor::new();
        supervisor.suppress_bench_spawn_for_test();
        let _control = supervisor.install_test_control_channel(Snapshot {
            recording_context_locked: true,
            ..Snapshot::default()
        });
        supervisor.sync_bench_requirements(crate::hardware_requirements::BenchRequirements::new(
            native_instruments::BenchInstrumentTargets::WavegenOnly,
            native_instruments::BenchPreset::default(),
            false,
        ));
        assert!(supervisor.pending_bench_setup_present_for_test());
        let snapshot = capture_snapshot(&supervisor);
        assert!(Arc::ptr_eq(&snapshot, &supervisor.snapshot_shared()));
        assert!(supervisor.pending_bench_setup_present_for_test());
    }
}
