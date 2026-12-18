use crate::*;
use gpui::{SharedString, Window};
use std::rc::Rc;

const MAX_CACHED_PREFERENCES: usize = 2;
const MAX_CACHED_CAPTURE_SNAPSHOTS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UiStateLockError {
    PreferencesPoisoned,
    VoiceListenerStatusPoisoned,
}

impl UiStateLockError {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::PreferencesPoisoned => {
                "Settings are unavailable because an earlier operation failed. Open Settings to review them."
            }
            Self::VoiceListenerStatusPoisoned => {
                "Voice listener status is unavailable because an earlier operation failed."
            }
        }
    }
}

impl std::fmt::Display for UiStateLockError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for UiStateLockError {}

#[derive(Debug)]
pub(crate) enum PreferencesUpdateError {
    Lock(UiStateLockError),
    Validation(settings::SettingsValidationError),
}

impl std::fmt::Display for PreferencesUpdateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lock(error) => error.fmt(formatter),
            Self::Validation(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for PreferencesUpdateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Lock(error) => Some(error),
            Self::Validation(error) => Some(error),
        }
    }
}

pub(crate) fn try_lock_preferences(
    preferences: &std::sync::Arc<std::sync::Mutex<settings::Settings>>,
) -> Result<std::sync::MutexGuard<'_, settings::Settings>, UiStateLockError> {
    match preferences.lock() {
        Ok(preferences) => Ok(preferences),
        Err(_) => Err(UiStateLockError::PreferencesPoisoned),
    }
}

pub(crate) fn try_lock_voice_listener_status(
    status: &std::sync::Arc<std::sync::Mutex<voice_commands::VoiceListenerStatus>>,
) -> Result<std::sync::MutexGuard<'_, voice_commands::VoiceListenerStatus>, UiStateLockError> {
    match status.lock() {
        Ok(status) => Ok(status),
        Err(_) => Err(UiStateLockError::VoiceListenerStatusPoisoned),
    }
}

pub(crate) fn report_detached_ui_update(context: &'static str, error: anyhow::Error) {
    eprintln!("{context}: {error:#}");
}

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
) -> Result<std::sync::Arc<settings::Settings>, UiStateLockError> {
    let revision = settings::preferences_revision();
    let pointer = std::sync::Arc::as_ptr(preferences);
    PREFERENCES_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|entry| entry.source.strong_count() > 0);
        if let Some(entry) = cache
            .iter_mut()
            .find(|entry| entry.source.as_ptr() == pointer)
        {
            if entry.revision == revision && !preferences.is_poisoned() {
                return Ok(std::sync::Arc::clone(&entry.settings));
            }
            let settings = std::sync::Arc::new(try_lock_preferences(preferences)?.clone());
            entry.revision = revision;
            entry.settings = std::sync::Arc::clone(&settings);
            return Ok(settings);
        }
        let settings = std::sync::Arc::new(try_lock_preferences(preferences)?.clone());
        if cache.len() >= MAX_CACHED_PREFERENCES {
            cache.remove(0);
        }
        cache.push(CachedPreferences {
            source: std::sync::Arc::downgrade(preferences),
            revision,
            settings: std::sync::Arc::clone(&settings),
        });
        Ok(settings)
    })
}

pub(crate) fn with_preferences<T>(
    preferences: &std::sync::Arc<std::sync::Mutex<settings::Settings>>,
    read: impl FnOnce(&settings::Settings) -> T,
) -> Result<T, UiStateLockError> {
    let preferences = try_lock_preferences(preferences)?;
    Ok(read(&preferences))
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

fn capture_snapshot_with_revision(supervisor: &Supervisor) -> (std::sync::Arc<Snapshot>, u64) {
    cached_capture_snapshot(supervisor)
        .map(|snapshot| (snapshot, supervisor.snapshot_revision()))
        .unwrap_or_else(|| supervisor.snapshot_shared_with_revision())
}

fn capture_snapshot(supervisor: &Supervisor) -> std::sync::Arc<Snapshot> {
    capture_snapshot_with_revision(supervisor).0
}

#[cfg(test)]
thread_local! {
    static CAPTURE_VIEW_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn capture_view_build_count_for_test() -> u64 {
    CAPTURE_VIEW_BUILDS.with(std::cell::Cell::get)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CaptureViewKey {
    snapshot_revision: u64,
    snapshot_pointer: usize,
    discovery_revision: u64,
    palette: ui_design::Palette,
    layout: ui_design::ShellLayout,
    preferences_pointer: usize,
    preferences_revision: u64,
    source_mode: CaptureSourceMode,
    recording_phase: Option<capture_protocol::wire::RecordingPhase>,
    recording_elapsed_seconds: Option<u64>,
}

#[derive(Default)]
pub(crate) struct CaptureViewCache {
    cached: Option<(CaptureViewKey, Rc<CaptureViewModel>)>,
}

impl CaptureViewCache {
    fn current(
        &mut self,
        key: CaptureViewKey,
        build: impl FnOnce() -> CaptureViewModel,
    ) -> Rc<CaptureViewModel> {
        if let Some((cached_key, view)) = &self.cached
            && *cached_key == key
        {
            return Rc::clone(view);
        }
        let view = Rc::new(build());
        #[cfg(test)]
        CAPTURE_VIEW_BUILDS.with(|count| count.set(count.get().saturating_add(1)));
        self.cached = Some((key, Rc::clone(&view)));
        view
    }
}

impl CaptureWindow {
    pub(crate) fn applied_snapshot(&self) -> std::sync::Arc<Snapshot> {
        capture_snapshot(&self.supervisor)
    }

    pub(crate) fn capture_view_model(&mut self, window: &Window) -> Rc<CaptureViewModel> {
        let (snapshot, snapshot_revision) = capture_snapshot_with_revision(&self.supervisor);
        let sensor_clock_us = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.acquisition.sensor_clock_us);
        let recording_phase = self.command_state.recording_phase();
        let elapsed = self
            .recording_clock
            .elapsed(std::time::Instant::now(), sensor_clock_us);
        let viewport = window.viewport_size();
        let key = CaptureViewKey {
            snapshot_revision,
            snapshot_pointer: std::sync::Arc::as_ptr(&snapshot) as usize,
            discovery_revision: self.camera_discovery.state_revision(),
            palette: ui_design::Palette::for_appearance(window.appearance()),
            layout: ui_design::shell_layout(viewport.width.into(), viewport.height.into()),
            preferences_pointer: std::sync::Arc::as_ptr(&self.preferences) as usize,
            preferences_revision: settings::preferences_revision(),
            source_mode: self.source_mode,
            recording_phase,
            recording_elapsed_seconds: elapsed.map(|duration| duration.as_secs()),
        };
        let preferences = &self.preferences;
        let source_mode = self.source_mode;
        let camera_discovery = &self.camera_discovery;
        self.capture_view_model.current(key, || {
            CaptureViewModel::capture(CaptureViewBuild {
                preferences,
                source_mode,
                camera_discovery,
                snapshot: snapshot.as_ref(),
                window,
                recording_phase,
                elapsed,
            })
        })
    }
}

struct CaptureViewBuild<'a> {
    preferences: &'a std::sync::Arc<std::sync::Mutex<settings::Settings>>,
    source_mode: CaptureSourceMode,
    camera_discovery: &'a camera_discovery::CameraDiscovery,
    snapshot: &'a Snapshot,
    window: &'a Window,
    recording_phase: Option<capture_protocol::wire::RecordingPhase>,
    elapsed: Option<std::time::Duration>,
}

pub(crate) struct CaptureViewModel {
    pub(crate) palette: ui_design::Palette,
    pub(crate) layout: ui_design::ShellLayout,
    pub(crate) preferences: std::sync::Arc<settings::Settings>,
    pub(crate) preferences_error: Option<UiStateLockError>,
    pub(crate) developer_mode: bool,
    pub(crate) recording_phase: Option<capture_protocol::wire::RecordingPhase>,
    pub(crate) recording_live: bool,
    pub(crate) recording_elapsed_label: SharedString,
    pub(crate) recording_color: u32,
    pub(crate) recording_status_text: SharedString,
    pub(crate) active: bool,
    pub(crate) fit_to_window: bool,
    pub(crate) output_folder_name: SharedString,
    pub(crate) phase_label: &'static str,
    pub(crate) hardware_state: ui_design::CameraHardwareState,
    pub(crate) hardware_label: SharedString,
    pub(crate) hardware_detail: SharedString,
}

impl CaptureViewModel {
    fn capture(input: CaptureViewBuild<'_>) -> Self {
        let CaptureViewBuild {
            preferences: preferences_reference,
            source_mode,
            camera_discovery,
            snapshot,
            window,
            recording_phase,
            elapsed,
        } = input;
        let palette = ui_design::Palette::for_appearance(window.appearance());
        let viewport = window.viewport_size();
        let layout = ui_design::shell_layout(viewport.width.into(), viewport.height.into());
        let recording_live = matches!(
            recording_phase,
            Some(
                capture_protocol::wire::RecordingPhase::Starting
                    | capture_protocol::wire::RecordingPhase::Recording
                    | capture_protocol::wire::RecordingPhase::Flushing
            )
        );
        let recording_elapsed_label = SharedString::from(
            elapsed
                .map(recording_presentation::format_elapsed)
                .unwrap_or_else(|| "00:00".to_owned()),
        );
        let recording_color = match recording_phase {
            Some(capture_protocol::wire::RecordingPhase::Starting)
            | Some(capture_protocol::wire::RecordingPhase::Flushing) => palette.warning,
            Some(capture_protocol::wire::RecordingPhase::Recording) => palette.danger,
            _ => palette.secondary,
        };
        let recording_status_text = SharedString::from(format!(
            "{} {}",
            recording_presentation::recording_symbol(recording_phase),
            recording_presentation::recording_summary(recording_phase)
        ));
        let active = matches!(
            snapshot.phase,
            Phase::Starting | Phase::Running | Phase::Stopping
        );
        let (preferences, preferences_error) = match capture_preferences(preferences_reference) {
            Ok(preferences) => (preferences, None),
            Err(error) => (
                std::sync::Arc::new(settings::Settings::default()),
                Some(error),
            ),
        };
        let developer_mode = preferences.developer_mode();
        let fit_to_window = preferences.fit_to_window();
        let output_folder_name = SharedString::from(
            preferences
                .output_dir()
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| preferences.output_dir().display().to_string()),
        );
        let phase_label = ui_design::phase_label(source_mode.session_source(), &snapshot.phase);
        let discovery = camera_discovery.state();
        let hardware_state = discovery.hardware_state();
        let hardware_label = SharedString::from(discovery.hardware_label());
        let hardware_detail = SharedString::from(discovery.hardware_detail());
        Self {
            palette,
            layout,
            preferences,
            preferences_error,
            developer_mode,
            recording_phase,
            recording_live,
            recording_elapsed_label,
            recording_color,
            recording_status_text,
            active,
            fit_to_window,
            output_folder_name,
            phase_label,
            hardware_state,
            hardware_label,
            hardware_detail,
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
        let first = capture_preferences(&preferences).expect("cached preferences");
        let second = capture_preferences(&preferences).expect("cached preferences");
        assert!(Arc::ptr_eq(&first, &second));
        let changed = preferences
            .lock()
            .expect("lock preferences")
            .changed(settings::SettingsChanges {
                developer_mode: Some(!first.developer_mode()),
                ..Default::default()
            })
            .expect("changed settings");
        *preferences.lock().expect("lock preferences") = changed;
        let third = capture_preferences(&preferences).expect("cached preferences");
        assert!(!Arc::ptr_eq(&second, &third));
        assert_eq!(third.developer_mode(), !second.developer_mode());
        let fourth = capture_preferences(&preferences).expect("cached preferences");
        assert!(Arc::ptr_eq(&third, &fourth));
    }

    #[test]
    fn poisoned_preferences_return_typed_lock_errors() {
        let preferences = Arc::new(Mutex::new(settings::Settings::default()));
        let poison = Arc::clone(&preferences);
        let poisoned = std::thread::spawn(move || {
            let _guard = poison.lock().expect("lock preferences");
            std::panic::resume_unwind(Box::new("poison preferences"));
        });
        assert!(matches!(
            poisoned.join(),
            Err(payload) if payload.downcast_ref::<&str>() == Some(&"poison preferences")
        ));
        assert!(preferences.is_poisoned());
        assert_eq!(
            try_lock_preferences(&preferences).map(|_| ()),
            Err(UiStateLockError::PreferencesPoisoned)
        );
        assert_eq!(
            capture_preferences(&preferences).map(|_| ()),
            Err(UiStateLockError::PreferencesPoisoned)
        );
        assert_eq!(
            with_preferences(&preferences, settings::Settings::developer_mode),
            Err(UiStateLockError::PreferencesPoisoned)
        );
        assert_eq!(
            UiStateLockError::PreferencesPoisoned.to_string(),
            "Settings are unavailable because an earlier operation failed. Open Settings to review them."
        );
    }

    #[test]
    fn poisoned_voice_listener_status_returns_typed_lock_error() {
        let status = Arc::new(Mutex::new(voice_commands::VoiceListenerStatus::Stopped));
        let poison = Arc::clone(&status);
        let poisoned = std::thread::spawn(move || {
            let _guard = poison.lock().expect("lock voice listener status");
            std::panic::resume_unwind(Box::new("poison voice listener status"));
        });
        assert!(matches!(
            poisoned.join(),
            Err(payload) if payload.downcast_ref::<&str>() == Some(&"poison voice listener status")
        ));
        assert!(status.is_poisoned());
        assert_eq!(
            try_lock_voice_listener_status(&status).map(|_| ()),
            Err(UiStateLockError::VoiceListenerStatusPoisoned)
        );
        assert_eq!(
            UiStateLockError::VoiceListenerStatusPoisoned.to_string(),
            "Voice listener status is unavailable because an earlier operation failed."
        );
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
            &cached_capture_snapshot(&supervisor).expect("cached snapshot"),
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
