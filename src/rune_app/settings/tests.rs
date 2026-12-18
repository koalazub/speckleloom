use std::{fs, path::PathBuf};

use anyhow::{Context, Result, anyhow};
use app_service_core::{
    PLAYBACK_ACTIONS, PlaybackAction, PlaybackShortcuts, Settings as CoreSettings, SettingsStorage,
    SettingsStorageError, binding_label, normalize_binding,
};
use native_instruments::{
    BenchPreset, DEFAULT_WAVEGEN_AMPLITUDE_VPP, DEFAULT_WAVEGEN_FREQUENCY_HZ, ScopeChannel,
    ScopePreset, WaveformFunction, WavegenPreset, format_scpi_number,
};
use rune::{ElementInfo, Env, Key, KeyEvent, Mods, Runtime};

use crate::rune_app::state::AppState;

use super::*;

fn expect_err<T, E>(result: Result<T, E>) -> Result<E> {
    match result {
        Ok(_) => Err(anyhow!("expected an error")),
        Err(error) => Ok(error),
    }
}

fn temp_state() -> Result<(tempfile::TempDir, PathBuf, SettingsState)> {
    let directory = tempfile::tempdir().context("create settings test directory")?;
    let path = directory.path().join("settings.conf");
    let state = SettingsState::with_file_path(path.clone());
    Ok((directory, path, state))
}

fn render_settings(state: SettingsState) -> Runtime<AppState> {
    let mut app = AppState::default();
    app.settings = state;
    let mut runtime = Runtime::new(app, view, (1200.0, 6000.0), Env::new(true, 1.0));
    runtime.frame(0.0);
    runtime
}

fn find_key<'a>(elements: &'a [ElementInfo], key: &str) -> Option<&'a ElementInfo> {
    elements
        .iter()
        .find(|element| !element.exiting && element.key.as_deref() == Some(key))
}

fn config_keys(body: &str) -> Vec<&str> {
    body.lines()
        .filter_map(|line| line.split_once('=').map(|(key, _)| key))
        .collect()
}

#[test]
fn preferences_commands_apply_transactionally_and_validate() -> Result<()> {
    let original = Preferences::default();
    assert_eq!(
        original.accumulation_ms(),
        app_service_core::DEFAULT_ACCUMULATION_MS
    );
    assert_eq!(original.theme(), ThemeMode::Dark);
    assert_eq!(original.default_source(), DefaultSource::Camera);
    assert_eq!(original.window_size(), WindowSize::MatchDisplay);
    assert!(!original.developer_mode());
    assert!(original.voice_commands());
    assert!(original.fit_to_window());
    assert_eq!(original.default_centre_view(), CentreView::Events);
    assert!(original.validate().is_ok());

    let updated = original.apply_commands(&[
        SettingsCommand::SetTheme(ThemeMode::Light),
        SettingsCommand::SetDefaultSource(DefaultSource::Replay),
        SettingsCommand::SetWindowSize(WindowSize::Compact),
        SettingsCommand::SetVoiceCommands(false),
        SettingsCommand::SetAccumulationMs(250),
        SettingsCommand::SetOutputDir(PathBuf::from("clips\\dir")),
        SettingsCommand::SetDefaultCentreView(CentreView::Needle),
        SettingsCommand::SetFitToWindow(false),
        SettingsCommand::SetDeveloperMode(true),
        SettingsCommand::SetAutoSetupBench(true),
        SettingsCommand::SetAutoSetupHotPixelCalibration(true),
        SettingsCommand::SetDarkenBenchDisplays(true),
    ])?;
    assert_eq!(updated.theme(), ThemeMode::Light);
    assert_eq!(updated.default_source(), DefaultSource::Replay);
    assert_eq!(updated.window_size(), WindowSize::Compact);
    assert!(!updated.voice_commands());
    assert_eq!(updated.accumulation_ms(), 250);
    assert_eq!(updated.output_dir(), "clips\\dir");
    assert_eq!(updated.default_centre_view(), CentreView::Needle);
    assert!(!updated.fit_to_window());
    assert!(updated.developer_mode());
    assert!(updated.auto_setup_bench());
    assert!(updated.auto_setup_hot_pixel_calibration());
    assert!(updated.darken_bench_displays());
    assert_eq!(original.theme(), ThemeMode::Dark);
    assert_eq!(
        original.accumulation_ms(),
        app_service_core::DEFAULT_ACCUMULATION_MS
    );

    let invalid = expect_err(original.apply_commands(&[
        SettingsCommand::SetTheme(ThemeMode::Light),
        SettingsCommand::SetAccumulationMs(0),
    ]))?;
    assert!(matches!(
        invalid,
        SettingsValidationError::AccumulationMs(0)
    ));
    let empty = expect_err(
        original.apply_commands(&[SettingsCommand::SetOutputDir(PathBuf::from("   "))]),
    )?;
    assert!(matches!(
        empty,
        SettingsValidationError::EmptyOutputDirectory
    ));

    let mut conflicting = PlaybackShortcuts::default();
    conflicting.set_bindings_for_load(PlaybackAction::JumpStart, vec!["j".to_owned()])?;
    let conflict =
        expect_err(original.apply_commands(&[SettingsCommand::SetPlaybackShortcuts(conflicting)]))?;
    match conflict {
        SettingsValidationError::PlaybackShortcuts { source } => {
            assert!(source.to_string().contains("assigned more than once"));
            assert!(std::error::Error::source(&source).is_none());
        }
        other => return Err(anyhow!("unexpected validation error: {other:?}")),
    }

    let requirements = updated.hardware_requirements();
    assert_eq!(
        requirements,
        app_service_core::HardwareRequirements::new(true, true, true, true, true, true)
    );
    assert!(updated.recording_preparation_enabled());
    assert!(updated.should_auto_calibrate_hot_pixels());

    let changed = original.changed(SettingsChanges {
        accumulation_ms: Some(120),
        fit_to_window: Some(false),
        default_centre_view: Some(CentreView::Split),
        ..SettingsChanges::default()
    })?;
    assert_eq!(changed.accumulation_ms(), 120);
    assert!(!changed.fit_to_window());
    assert_eq!(changed.default_centre_view(), CentreView::Split);
    let changes = SettingsChanges {
        accumulation_ms: Some(120),
        ..SettingsChanges::default()
    };
    assert_eq!(
        changes.into_commands(),
        vec![SettingsCommand::SetAccumulationMs(120)]
    );
    Ok(())
}

#[test]
fn settings_groups_and_choice_catalogues_are_stable() -> Result<()> {
    let ids: Vec<(&str, &str)> = SettingsGroup::ALL
        .into_iter()
        .map(|group| (group.id(), group.title()))
        .collect();
    assert_eq!(
        ids,
        [
            ("settings-group-startup", "Startup"),
            ("settings-group-recordings", "Recordings"),
            ("settings-group-preview", "Preview"),
            ("settings-group-playback", "Playback shortcuts"),
            ("settings-group-bench", "Bench instruments"),
            ("settings-group-developer", "Developer"),
        ]
    );
    let indices: Vec<usize> = SettingsGroup::ALL
        .into_iter()
        .map(SettingsGroup::index)
        .collect();
    assert_eq!(indices, [0, 1, 2, 3, 4, 5]);
    assert_eq!(WindowSize::parse("compact"), Some(WindowSize::Compact));
    assert_eq!(DefaultSource::parse("replay"), Some(DefaultSource::Replay));
    assert_eq!(DefaultSource::parse("synthetic"), None);
    assert_eq!(ThemeMode::parse("system"), Some(ThemeMode::System));
    assert_eq!(CentreView::parse("needle"), Some(CentreView::Needle));
    assert_eq!(CentreView::Piezo.toggled(), CentreView::Needle);
    assert_eq!(CentreView::Needle.toggled(), CentreView::Events);
    for (size, id) in WINDOW_SIZE_CHOICES {
        assert_eq!(WindowSize::parse(size.config_value()), Some(size));
        assert!(id.starts_with("window-size-"));
    }
    for (theme, id) in THEME_CHOICES {
        assert_eq!(ThemeMode::parse(theme.config_value()), Some(theme));
        assert!(id.starts_with("theme-"));
    }
    for (source, id) in DEFAULT_SOURCE_CHOICES {
        assert_eq!(DefaultSource::parse(source.config_value()), Some(source));
        assert!(id.starts_with("default-source-"));
    }
    for (view, id) in CENTRE_VIEW_CHOICES {
        assert_eq!(CentreView::parse(view.config_value()), Some(view));
        assert!(id.starts_with("default-centre-view-"));
    }
    let accumulation_ids: Vec<&str> = ACCUMULATION_CHOICES.iter().map(|(_, id)| *id).collect();
    assert_eq!(
        accumulation_ids,
        [
            "accum-1",
            "accum-2",
            "accum-5",
            "accum-10",
            "accum-20",
            "accum-50",
            "accum-100"
        ]
    );
    assert_eq!(accumulation_label(50), "50 ms");
    assert!(accumulation_description(50).contains("default"));
    assert!(accumulation_notice(50).is_none());
    assert!(
        accumulation_notice(120)
            .context("non-preset accumulation needs a notice")?
            .contains("120 ms is not a preset")
    );
    assert_eq!(
        window_size_description(WindowSize::Large),
        "Opens at 1440 × 900 points."
    );
    assert_eq!(
        window_size_description(WindowSize::MatchDisplay),
        "Fills the visible screen."
    );
    assert_eq!(
        theme_description(ThemeMode::Dark),
        "Lowest screen light for capture."
    );
    assert_eq!(
        default_source_description(DefaultSource::Replay),
        "Starts in Replay."
    );
    assert_eq!(
        output_path_accessibility_label("/tmp/events"),
        "Recording folder: /tmp/events"
    );
    let mut config_keys: Vec<&str> = PLAYBACK_ACTIONS
        .iter()
        .map(|action| action.config_key())
        .collect();
    config_keys.sort_unstable();
    config_keys.dedup();
    assert_eq!(config_keys.len(), 15);
    Ok(())
}

#[test]
fn settings_round_trip_preserves_format_and_every_key() -> Result<()> {
    let directory = tempfile::tempdir().context("create settings roundtrip directory")?;
    let path = directory.path().join("all-keys.conf");
    let mut shortcuts = PlaybackShortcuts::default();
    shortcuts.replace(PlaybackAction::TogglePlayback, "shift-space")?;
    let calibration = NeedleCalibration {
        zero_voltage_v: 0.125,
        volts_per_mm: 0.85,
        calibrated_unix_ms: 1_765_000_000_000,
        provenance: "Two-point % fixture\nline".to_owned(),
    };
    let mut custom = Preferences::default();
    custom.core = CoreSettings {
        output_dir: "/tmp/events%\nfixture".to_owned(),
        accumulation_ms: 120,
        theme: app_service_core::ThemeMode::Light,
        default_source: app_service_core::DefaultSource::Replay,
        window_size: app_service_core::WindowSize::Compact,
        voice_commands: false,
        developer_mode: true,
        darken_bench_displays: true,
        auto_setup_bench: true,
        auto_setup_camera_connect: false,
        auto_setup_hot_pixel_calibration: true,
        auto_setup_wavegen: false,
        auto_setup_scope: false,
        playback_shortcuts: shortcuts,
    };
    custom.fit_to_window = false;
    custom.default_centre_view = CentreView::Needle;
    custom.bench_preset = BenchPreset {
        wavegen: WavegenPreset {
            waveform: WaveformFunction::Square,
            frequency_hz: 1.25,
            amplitude_vpp: 1.5,
            offset_v: 0.4,
            phase_deg: 30.0,
            sync: false,
        },
        scope: ScopePreset {
            ch4_scale_v_per_div: 0.5,
            timebase_scale_s_per_div: 0.2,
        },
    };
    custom.needle_scope_channel = ScopeChannel::Two;
    custom.needle_calibration = Some(calibration);
    custom.needle_soft_limits = NeedleSoftLimits {
        min_mm: -1.5,
        max_mm: 1.5,
    };
    custom.save_to(&path)?;
    let body = fs::read_to_string(&path).context("read saved settings body")?;
    let keys = config_keys(&body);
    assert_eq!(keys.len(), 30 + 15);
    assert_eq!(keys.iter().filter(|key| **key == "output_dir").count(), 1);
    for (action, _) in custom.playback_shortcuts().config_pairs() {
        assert_eq!(
            keys.iter().filter(|key| **key == action.as_str()).count(),
            1,
            "shortcut key {action} must be written once"
        );
    }
    assert!(body.contains("output_dir=/tmp/events%25%0Afixture\n"));
    assert!(body.contains("fit_to_window=false\n"));
    assert!(body.contains("default_source=replay\n"));
    assert!(body.contains("window_size=compact\n"));
    assert!(body.contains("theme=light\n"));
    assert!(body.contains("default_centre_view=needle\n"));
    assert!(body.contains("bench_wavegen_waveform=square\n"));
    assert!(body.contains("bench_wavegen_frequency_hz=1.25\n"));
    assert!(body.contains("bench_scope_ch4_scale_v_per_div=0.5\n"));
    assert!(body.contains("needle_scope_channel=2\n"));
    assert!(body.contains("needle_lvdt_provenance=Two-point %25 fixture%0Aline\n"));
    assert!(body.contains("shortcut.toggle_playback=shift-space\n"));
    let loaded = Preferences::load_outcome_from(&path)?.context("saved preferences must exist")?;
    assert_eq!(loaded, custom);
    let mut reversed: Vec<&str> = body.lines().collect();
    reversed.reverse();
    fs::write(&path, reversed.join("\n")).context("write reordered preferences")?;
    let loaded =
        Preferences::load_outcome_from(&path)?.context("reordered preferences must exist")?;
    assert_eq!(loaded, custom);
    Ok(())
}

#[test]
fn older_preferences_default_missing_and_legacy_keys() -> Result<()> {
    let directory = tempfile::tempdir().context("create older preferences directory")?;
    let path = directory.path().join("older.conf");
    fs::write(
        &path,
        "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\ndefault_source=camera\ndarken_bench_displays=true\n",
    )
    .context("write older preferences fixture")?;
    let loaded = Preferences::load_outcome_from(&path)?.context("older preferences must load")?;
    assert_eq!(loaded.window_size(), WindowSize::MatchDisplay);
    assert_eq!(loaded.theme(), ThemeMode::Dark);
    assert!(!loaded.auto_setup_bench());
    assert!(loaded.auto_setup_camera_connect());
    assert!(!loaded.auto_setup_hot_pixel_calibration());
    assert!(loaded.auto_setup_wavegen());
    assert!(loaded.auto_setup_scope());
    assert!(loaded.darken_bench_displays());
    assert_eq!(loaded.bench_preset(), BenchPreset::default());
    assert_eq!(loaded.default_centre_view(), CentreView::Events);
    assert_eq!(loaded.needle_scope_channel(), ScopeChannel::Four);
    assert_eq!(loaded.needle_soft_limits(), NeedleSoftLimits::default());
    assert_eq!(loaded.needle_calibration(), None);
    assert_eq!(loaded.playback_shortcuts(), &PlaybackShortcuts::default());
    assert_eq!(loaded.output_dir(), "/tmp/events");
    assert!(loaded.validate().is_ok());
    assert!(Preferences::load_outcome_from(&directory.path().join("missing.conf"))?.is_none());
    Ok(())
}

#[test]
fn malformed_and_invalid_preferences_are_typed_and_never_overwritten() -> Result<()> {
    let directory = tempfile::tempdir().context("create malformed preferences directory")?;
    let unknown = directory.path().join("unknown.conf");
    let original =
        b"output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nunknown_key=value\n";
    fs::write(&unknown, original).context("write unknown key fixture")?;
    let outcome = expect_err(Preferences::load_outcome_from(&unknown))?;
    match &outcome {
        SettingsLoadError::Malformed { line, reason, .. } => {
            assert_eq!(*line, 4);
            assert!(reason.contains("unknown settings key unknown_key"));
        }
        other => return Err(anyhow!("unexpected load error: {other:?}")),
    }
    let save_error = expect_err(Preferences::default().save_to(&unknown))?;
    assert!(matches!(
        save_error,
        SettingsSaveError::ExistingFileNeedsRecovery { .. }
    ));
    assert_eq!(
        fs::read(&unknown).context("read unchanged unknown fixture")?,
        original
    );

    let unknown_shortcut = directory.path().join("unknown-shortcut.conf");
    let original = b"output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nshortcut.unknown_action=space\n";
    fs::write(&unknown_shortcut, original).context("write unknown shortcut fixture")?;
    let outcome = expect_err(Preferences::load_outcome_from(&unknown_shortcut))?;
    match &outcome {
        SettingsLoadError::Malformed { line, reason, .. } => {
            assert_eq!(*line, 4);
            assert!(reason.contains("unknown playback shortcut shortcut.unknown_action"));
        }
        other => return Err(anyhow!("unexpected load error: {other:?}")),
    }

    let malformed_escape = directory.path().join("escape.conf");
    fs::write(
        &malformed_escape,
        b"output_dir=%Q\naccumulation_ms=50\nfit_to_window=true\n",
    )
    .context("write malformed escape fixture")?;
    let outcome = expect_err(Preferences::load_outcome_from(&malformed_escape))?;
    assert!(matches!(
        outcome,
        SettingsLoadError::Malformed { line: 1, .. }
    ));

    let empty_path = directory.path().join("empty-path.conf");
    let original = b"output_dir=\naccumulation_ms=50\nfit_to_window=true\n";
    fs::write(&empty_path, original).context("write empty output fixture")?;
    let outcome = expect_err(Preferences::load_outcome_from(&empty_path))?;
    match &outcome {
        SettingsLoadError::Invalid { reason, .. } => {
            assert_eq!(reason, "Output destination cannot be empty.");
        }
        other => return Err(anyhow!("unexpected load error: {other:?}")),
    }
    assert!(expect_err(Preferences::default().save_to(&empty_path)).is_ok());
    assert_eq!(
        fs::read(&empty_path).context("read unchanged empty fixture")?,
        original
    );
    let backup = Preferences::default().recover_to(&empty_path)?;
    assert_eq!(fs::read(&backup).context("read empty backup")?, original);
    assert_eq!(
        Preferences::load_outcome_from(&empty_path)?,
        Some(Preferences::default())
    );
    let second = expect_err(Preferences::default().recover_to(&empty_path))?;
    assert!(matches!(second, SettingsRecoveryError::NotInvalid { .. }));

    let incomplete = directory.path().join("incomplete.conf");
    fs::write(
        &incomplete,
        "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nneedle_lvdt_zero_voltage_v=0\n",
    )
    .context("write incomplete needle calibration fixture")?;
    let outcome = expect_err(Preferences::load_outcome_from(&incomplete))?;
    match &outcome {
        SettingsLoadError::Invalid { reason, .. } => {
            assert!(reason.contains("slope is missing"));
        }
        other => return Err(anyhow!("unexpected load error: {other:?}")),
    }

    let zero_slope = directory.path().join("zero-slope.conf");
    fs::write(
        &zero_slope,
        "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nneedle_lvdt_zero_voltage_v=0\nneedle_lvdt_volts_per_mm=0\nneedle_lvdt_calibrated_unix_ms=1000\nneedle_lvdt_provenance=fixture\n",
    )
    .context("write zero slope fixture")?;
    let outcome = expect_err(Preferences::load_outcome_from(&zero_slope))?;
    match &outcome {
        SettingsLoadError::Invalid { reason, .. } => {
            assert!(reason.contains("Calibration slope must be finite and nonzero."));
        }
        other => return Err(anyhow!("unexpected load error: {other:?}")),
    }

    let invalid_theme = directory.path().join("theme.conf");
    fs::write(
        &invalid_theme,
        b"output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\ntheme=sepia\n",
    )
    .context("write invalid theme fixture")?;
    let outcome = expect_err(Preferences::load_outcome_from(&invalid_theme))?;
    assert!(matches!(
        outcome,
        SettingsLoadError::Malformed { line: 4, .. }
    ));

    let invalid_window = directory.path().join("window.conf");
    let original =
        b"output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nwindow_size=huge\n";
    fs::write(&invalid_window, original).context("write invalid window fixture")?;
    let outcome = expect_err(Preferences::load_outcome_from(&invalid_window))?;
    assert!(matches!(
        outcome,
        SettingsLoadError::Malformed { line: 4, .. }
    ));
    assert!(expect_err(Preferences::default().save_to(&invalid_window)).is_ok());
    assert_eq!(
        fs::read(&invalid_window).context("read unchanged window fixture")?,
        original
    );

    let duplicate_shortcut = directory.path().join("duplicate-shortcut.conf");
    fs::write(
        &duplicate_shortcut,
        "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nshortcut.jump_start=left\n",
    )
    .context("write duplicate shortcut fixture")?;
    let outcome = expect_err(Preferences::load_outcome_from(&duplicate_shortcut))?;
    match &outcome {
        SettingsLoadError::Invalid { reason, .. } => {
            assert!(reason.contains("assigned more than once"));
        }
        other => return Err(anyhow!("unexpected load error: {other:?}")),
    }
    assert!(expect_err(Preferences::default().save_to(&duplicate_shortcut)).is_ok());
    Ok(())
}

#[test]
fn corrupt_bytes_require_explicit_backup_recovery_without_silent_loss() -> Result<()> {
    let directory = tempfile::tempdir().context("create corrupt preferences directory")?;
    let path = directory.path().join("corrupt.conf");
    let original = b"output_dir=/captures\naccumulation_ms=50\nfit_to_window=true\n\xff\xfe\n";
    fs::write(&path, original).context("write corrupt preferences fixture")?;
    let outcome = expect_err(Preferences::load_outcome_from(&path))?;
    assert!(matches!(outcome, SettingsLoadError::Read { .. }));
    assert!(expect_err(Preferences::default().save_to(&path)).is_ok());
    assert_eq!(
        fs::read(&path).context("read unchanged corrupt fixture")?,
        original
    );
    let backup = Preferences::default().recover_to(&path)?;
    assert_eq!(
        backup.extension().and_then(|ext| ext.to_str()),
        Some("corrupt")
    );
    assert_eq!(
        fs::read(&backup).context("read corrupt backup bytes")?,
        original
    );
    assert_eq!(
        Preferences::load_outcome_from(&path)?.context("recovered preferences must exist")?,
        Preferences::default()
    );
    assert!(expect_err(Preferences::default().recover_to(&path)).is_ok());
    let leftovers: Vec<PathBuf> = fs::read_dir(directory.path())
        .context("read corrupt test directory")?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    Ok(())
}

#[test]
fn atomic_save_preserves_prior_file_and_rejects_unsafe_destinations() -> Result<()> {
    let directory = tempfile::tempdir().context("create atomic save directory")?;
    let path = directory.path().join("preferences.conf");
    Preferences::default().save_to(&path)?;
    let updated = Preferences::default().changed(SettingsChanges {
        accumulation_ms: Some(80),
        ..SettingsChanges::default()
    })?;
    updated.save_to(&path)?;
    let loaded = Preferences::load_outcome_from(&path)?.context("saved preferences must exist")?;
    assert_eq!(loaded.accumulation_ms(), 80);
    let names: Vec<String> = fs::read_dir(directory.path())
        .context("read atomic save directory")?
        .filter_map(|entry| {
            entry
                .ok()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
        })
        .collect();
    assert_eq!(names, vec!["preferences.conf".to_owned()]);

    let target = directory.path().join("target.conf");
    Preferences::default().save_to(&target)?;
    let known_good = fs::read(&target).context("read target preferences")?;
    let link = directory.path().join("link.conf");
    std::os::unix::fs::symlink(&target, &link).context("create symlink destination")?;
    let link_error = expect_err(Preferences::default().save_to(&link))?;
    assert!(matches!(
        link_error,
        SettingsSaveError::SymbolicLinkDestination { .. }
    ));
    assert!(
        fs::symlink_metadata(&link)
            .context("inspect symlink destination")?
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&target).context("target unchanged")?, known_good);

    let destination = directory.path().join("destination.conf");
    fs::create_dir(&destination).context("create directory destination")?;
    let directory_error = expect_err(Preferences::default().save_to(&destination))?;
    assert!(matches!(
        directory_error,
        SettingsSaveError::DirectoryDestination { .. }
            | SettingsSaveError::ExistingFileNeedsRecovery { .. }
    ));
    assert!(destination.is_dir());

    let blocker = directory.path().join("not-a-directory");
    fs::write(&blocker, b"preserve me").context("write blocker file")?;
    let blocked_path = blocker.join("settings.conf");
    let create_error = expect_err(Preferences::default().save_to(&blocked_path))?;
    assert!(matches!(
        create_error,
        SettingsSaveError::CreateDirectory { .. }
            | SettingsSaveError::ExistingFileNeedsRecovery { .. }
    ));
    assert_eq!(
        fs::read(&blocker).context("read blocker unchanged")?,
        b"preserve me"
    );
    Ok(())
}

#[test]
fn settings_status_machine_rejects_busy_and_stale_transitions() -> Result<()> {
    let saving = SettingsStatus::Info("Changes save automatically.".to_owned())
        .begin_save(4)
        .map_err(|error| anyhow!("begin save failed: {error}"))?;
    assert_eq!(saving.begin_recovery(5), Err(SettingsTransitionError::Busy));
    let newer = saving
        .begin_save(5)
        .map_err(|error| anyhow!("supersede save failed: {error}"))?;
    assert_eq!(
        newer.finish_save(4, Ok(())),
        Err(SettingsTransitionError::Stale)
    );
    assert_eq!(
        SettingsStatus::Saved.finish_save(5, Ok(())),
        Err(SettingsTransitionError::NotSaving)
    );
    assert_eq!(
        newer.finish_save(5, Err("disk is full".to_owned())),
        Ok(SettingsStatus::SaveFailed {
            message: "disk is full".to_owned()
        })
    );
    let recovering = SettingsStatus::Info("Changes save automatically.".to_owned())
        .begin_recovery(6)
        .map_err(|error| anyhow!("begin recovery failed: {error}"))?;
    assert_eq!(recovering.begin_save(7), Err(SettingsTransitionError::Busy));
    assert_eq!(
        recovering.begin_recovery(7),
        Err(SettingsTransitionError::Busy)
    );
    assert_eq!(
        recovering.finish_recovery(5, Ok(PathBuf::from("/backup"))),
        Err(SettingsTransitionError::Stale)
    );
    let recovered = recovering
        .finish_recovery(6, Ok(PathBuf::from("/backup")))
        .map_err(|error| anyhow!("finish recovery failed: {error}"))?;
    assert!(!recovered.is_error());
    assert!(recovered.text().contains("/backup"));
    assert_eq!(
        SettingsStatus::Saved.finish_recovery(8, Err("missing".to_owned())),
        Err(SettingsTransitionError::NotRecovering)
    );
    let save_failed = SettingsStatus::SaveFailed {
        message: "permission denied".to_owned(),
    };
    assert!(save_failed.is_error());
    assert!(save_failed.text().contains("permission denied"));
    assert!(!SettingsStatus::Saved.is_busy());
    assert!(SettingsStatus::Saving { generation: 3 }.is_busy());
    assert!(SettingsStatus::Recovering { generation: 4 }.is_busy());
    Ok(())
}

#[test]
fn state_load_save_dirty_generation_and_effects() -> Result<()> {
    let (_directory, path, mut state) = temp_state()?;
    state.load_from_path(path.clone())?;
    assert_eq!(state.preferences(), &Preferences::default());
    assert_eq!(
        state.status(),
        &SettingsStatus::Info("Changes save automatically.".to_owned())
    );
    let initial_revision = state.snapshot_revision();
    let generation = state.apply_command(SettingsCommand::SetAccumulationMs(120))?;
    assert_eq!(generation, 1);
    assert_eq!(state.preferences().accumulation_ms(), 120);
    assert_eq!(state.status(), &SettingsStatus::Saved);
    assert!(!state.is_dirty());
    assert!(state.snapshot_revision() > initial_revision);
    let saved =
        Preferences::load_outcome_from(&path)?.context("saved state preferences must exist")?;
    assert_eq!(saved.accumulation_ms(), 120);
    let effects = state.take_effects().context("apply must queue effects")?;
    assert!(effects.changed);
    assert_eq!(effects.revision, state.snapshot_revision());
    assert!(state.take_effects().is_none());

    state.apply_command(SettingsCommand::SetTheme(ThemeMode::Light))?;
    let effects = state.take_effects().context("theme effect must queue")?;
    assert_eq!(effects.theme, Some(ThemeMode::Light));
    assert_eq!(effects.revision, state.snapshot_revision());

    state.apply_command(SettingsCommand::SetDefaultSource(DefaultSource::Replay))?;
    state.apply_command(SettingsCommand::SetWindowSize(WindowSize::Compact))?;
    let effects = state.take_effects().context("launch effect must queue")?;
    assert_eq!(
        effects.launch_preferences,
        Some(LaunchPreferences {
            default_source: DefaultSource::Replay,
            window_size: WindowSize::Compact,
        })
    );

    state.apply_command(SettingsCommand::SetDefaultCentreView(CentreView::Needle))?;
    let effects = state
        .take_effects()
        .context("centre view effect must queue")?;
    assert_eq!(effects.centre_view, Some(CentreView::Needle));
    state.apply_command(SettingsCommand::SetVoiceCommands(false))?;
    let effects = state.take_effects().context("voice effect must queue")?;
    assert_eq!(effects.voice_commands, Some(false));
    state.apply_command(SettingsCommand::SetDeveloperMode(true))?;
    let effects = state
        .take_effects()
        .context("developer effect must queue")?;
    assert_eq!(effects.developer_mode, Some(true));
    state.apply_command(SettingsCommand::SetBenchToggle(
        BenchToggle::AutoSetupBench,
        true,
    ))?;
    let effects = state.take_effects().context("bench effect must queue")?;
    assert!(effects.bench_changed);

    state.apply_commands_in_memory(&[SettingsCommand::SetTheme(ThemeMode::System)])?;
    let pending_generation = state.operation_generation();
    assert!(pending_generation >= 7);
    assert!(state.is_dirty());
    let stale = expect_err(state.save_generation(pending_generation + 1))?;
    assert!(matches!(
        stale,
        SettingsPersistError::Transition(SettingsTransitionError::Stale)
    ));
    assert_eq!(
        state.complete_save(pending_generation + 1, Ok(())),
        Err(SettingsTransitionError::Stale)
    );
    state.save_generation(pending_generation)?;
    assert_eq!(state.status(), &SettingsStatus::Saved);
    assert!(!state.is_dirty());
    assert_eq!(
        state.complete_save(pending_generation, Ok(())),
        Err(SettingsTransitionError::NotSaving)
    );
    Ok(())
}

#[test]
fn state_save_failure_latches_status_and_preserves_in_memory_change() -> Result<()> {
    let (_directory, path, mut state) = temp_state()?;
    state.load_from_path(path.clone())?;
    let malformed = b"output_dir=/capture\nbroken\n";
    fs::write(&path, malformed).context("write externally malformed settings")?;
    let error = expect_err(state.apply_command(SettingsCommand::SetTheme(ThemeMode::Light)))?;
    match error {
        SettingsCommandError::Save(SettingsSaveError::ExistingFileNeedsRecovery {
            source: SettingsLoadError::Malformed { line, .. },
            ..
        }) => assert_eq!(line, 2),
        other => return Err(anyhow!("unexpected save error: {other:?}")),
    }
    assert_eq!(state.preferences().theme(), ThemeMode::Light);
    assert!(state.status().is_error());
    assert!(state.is_dirty());
    assert_eq!(
        fs::read(&path).context("read preserved malformed settings")?,
        malformed
    );
    Ok(())
}

#[test]
fn state_recovery_generation_fencing_rejects_stale_and_busy_changes() -> Result<()> {
    let (_directory, path, mut state) = temp_state()?;
    let malformed = b"output_dir=/capture\nbroken\n";
    fs::write(&path, malformed).context("write malformed recovery state fixture")?;
    assert!(expect_err(state.load_from_path(path.clone())).is_ok());
    assert!(state.recovery().is_present());
    let generation = state
        .begin_recovery()
        .map_err(|error| anyhow!("begin recovery failed: {error}"))?;
    assert!(matches!(state.status(), SettingsStatus::Recovering { .. }));
    let busy = expect_err(state.apply_command(SettingsCommand::SetTheme(ThemeMode::Light)))?;
    assert!(matches!(
        busy,
        SettingsCommandError::Transition(SettingsTransitionError::Busy)
    ));
    assert!(matches!(state.status(), SettingsStatus::Recovering { .. }));
    let stale = expect_err(state.complete_recovery(generation + 1, Ok(PathBuf::from("/backup"))))?;
    assert_eq!(stale, SettingsTransitionError::Stale);
    assert!(matches!(state.status(), SettingsStatus::Recovering { .. }));
    let backup = recover_preferences_to(state.preferences(), &path)?;
    let status = state
        .complete_recovery(generation, Ok(backup.clone()))
        .map_err(|error| anyhow!("complete recovery failed: {error}"))?;
    assert_eq!(status, SettingsStatus::Recovered { backup });
    assert!(!state.recovery().is_present());
    assert!(
        fs::read(&path)
            .context("read recovered state file")?
            .starts_with(b"output_dir=")
    );

    let (_second_directory, second_path, mut second_state) = temp_state()?;
    fs::write(&second_path, malformed).context("write second malformed fixture")?;
    assert!(expect_err(second_state.load_from_path(second_path.clone())).is_ok());
    let second_generation = second_state
        .begin_recovery()
        .map_err(|error| anyhow!("begin second recovery failed: {error}"))?;
    let failed = second_state
        .complete_recovery(
            second_generation,
            Err(SettingsRecoveryError::NotInvalid {
                path: second_path.clone(),
            }),
        )
        .map_err(|error| anyhow!("finish failed recovery: {error}"))?;
    assert!(matches!(failed, SettingsStatus::RecoveryFailed { .. }));
    assert!(second_state.recovery().is_present());
    Ok(())
}

#[test]
fn shortcut_capture_normalizes_rejects_conflicts_and_resets() -> Result<()> {
    let (_directory, path, mut state) = temp_state()?;
    state.load_from_path(path.clone())?;
    state.begin_shortcut_capture(PlaybackAction::TogglePlayback);
    assert!(state.capture_shortcut_event(&KeyEvent {
        key: Key::Modifier {
            modifier: rune::Modifier::ShiftLeft,
            pressed: true,
        },
        mods: Mods::SHIFT,
    }));
    assert_eq!(
        state.shortcut_capture().listening_action(),
        Some(PlaybackAction::TogglePlayback)
    );
    assert!(state.capture_shortcut_event(&KeyEvent {
        key: Key::Text(" ".to_owned()),
        mods: Mods::SHIFT,
    }));
    assert_eq!(
        state
            .preferences()
            .playback_shortcuts()
            .bindings(PlaybackAction::TogglePlayback),
        ["shift-space"]
    );
    match state.shortcut_capture() {
        ShortcutCapture::Notice(message) => {
            assert!(message.contains("Play / pause is now ⇧Space."));
        }
        other => return Err(anyhow!("unexpected shortcut capture state: {other:?}")),
    }
    let file = fs::read_to_string(&path).context("read shortcut settings")?;
    assert!(file.contains("shortcut.toggle_playback=shift-space\n"));

    state.begin_shortcut_capture(PlaybackAction::TogglePlayback);
    assert!(state.capture_shortcut_event(&KeyEvent {
        key: Key::Left,
        mods: Mods::NONE,
    }));
    match state.shortcut_capture() {
        ShortcutCapture::Notice(message) => {
            assert!(message.contains("assigned more than once"));
        }
        other => return Err(anyhow!("unexpected shortcut capture state: {other:?}")),
    }
    assert_eq!(
        state
            .preferences()
            .playback_shortcuts()
            .bindings(PlaybackAction::TogglePlayback),
        ["shift-space"]
    );

    state.begin_shortcut_capture(PlaybackAction::TogglePlayback);
    assert!(state.capture_shortcut_event(&KeyEvent {
        key: Key::Text("not a shortcut".to_owned()),
        mods: Mods::NONE,
    }));
    match state.shortcut_capture() {
        ShortcutCapture::Notice(message) => {
            assert!(message.contains("not a supported shortcut key"));
        }
        other => return Err(anyhow!("unexpected shortcut capture state: {other:?}")),
    }

    state.begin_shortcut_capture(PlaybackAction::TogglePlayback);
    assert!(state.capture_shortcut_event(&KeyEvent {
        key: Key::Escape,
        mods: Mods::NONE,
    }));
    assert_eq!(
        state.shortcut_capture(),
        &ShortcutCapture::Notice("Shortcut change cancelled.".to_owned())
    );
    assert_eq!(
        state
            .preferences()
            .playback_shortcuts()
            .bindings(PlaybackAction::TogglePlayback),
        ["shift-space"]
    );

    state.reset_shortcuts();
    assert_eq!(
        state.preferences().playback_shortcuts(),
        &PlaybackShortcuts::default()
    );
    assert_eq!(
        state.shortcut_capture(),
        &ShortcutCapture::Notice("Shortcuts reset.".to_owned())
    );
    assert_eq!(normalize_binding(" CMD-Shift-A ")?, "shift-cmd-a");
    assert_eq!(binding_label("shift-space"), "⇧Space");
    Ok(())
}

#[test]
fn bench_inputs_validate_read_only_and_apply_reset_cancel() -> Result<()> {
    assert!(BenchNumericField::FrequencyHz.is_read_only(WaveformFunction::Dc));
    assert!(BenchNumericField::AmplitudeVpp.is_read_only(WaveformFunction::Dc));
    assert!(!BenchNumericField::OffsetV.is_read_only(WaveformFunction::Dc));
    assert!(BenchNumericField::PhaseDeg.is_read_only(WaveformFunction::Noise));
    assert!(!BenchNumericField::PhaseDeg.is_read_only(WaveformFunction::Sine));
    let parse_error = expect_err(parse_bench_input_f64(
        BenchNumericField::FrequencyHz,
        "not-a-number",
    ))?;
    assert!(parse_error.contains("Wavegen frequency Hz must be a finite number"));
    let nan_error = expect_err(parse_bench_input_f64(
        BenchNumericField::AmplitudeVpp,
        "NaN",
    ))?;
    assert!(nan_error.contains("must be a finite number."));
    let invalid = BenchPreset {
        wavegen: WavegenPreset {
            waveform: WaveformFunction::Dc,
            frequency_hz: 0.5,
            amplitude_vpp: 0.36,
            offset_v: 5.5,
            phase_deg: 0.0,
            sync: true,
        },
        scope: ScopePreset::default(),
    };
    assert!(invalid_bench_fields(&invalid).contains(&BenchNumericField::OffsetV));
    assert!(invalid.validate().is_err());

    let (_directory, path, mut state) = temp_state()?;
    state.load_from_path(path.clone())?;
    state.bench_input_mut(BenchNumericField::FrequencyHz).text = "not-a-number".to_owned();
    state.apply_bench_preset_inputs();
    assert!(matches!(
        state.bench_preset_notice(),
        BenchPresetNotice::Error(_)
    ));
    assert!(
        state
            .bench_input_error(BenchNumericField::FrequencyHz)
            .is_some()
    );
    assert_eq!(state.preferences().bench_preset(), BenchPreset::default());

    state.bench_input_mut(BenchNumericField::FrequencyHz).text = "2.5".to_owned();
    state.bench_input_mut(BenchNumericField::AmplitudeVpp).text = "1.2".to_owned();
    state.bench_input_mut(BenchNumericField::OffsetV).text = "0.3".to_owned();
    state.bench_input_mut(BenchNumericField::PhaseDeg).text = "45".to_owned();
    state
        .bench_input_mut(BenchNumericField::Ch4ScaleVPerDiv)
        .text = "0.5".to_owned();
    state
        .bench_input_mut(BenchNumericField::TimebaseScaleSPerDiv)
        .text = "0.2".to_owned();
    state.apply_bench_preset_inputs();
    match state.bench_preset_notice() {
        BenchPresetNotice::Info(message) => {
            assert!(message.contains("Bench preset applied."));
            assert!(message.contains("Wavegen Sine 2.5 Hz, 1.2 Vpp, 0.3 V"));
            assert!(message.contains("Scope CH4 0.5 V/div, 0.2 s/div"));
        }
        other => return Err(anyhow!("unexpected bench notice: {other:?}")),
    }
    let applied = state.preferences().bench_preset();
    assert_eq!(applied.wavegen.frequency_hz, 2.5);
    assert_eq!(applied.wavegen.amplitude_vpp, 1.2);
    assert_eq!(applied.wavegen.offset_v, 0.3);
    assert_eq!(applied.wavegen.phase_deg, 45.0);
    assert_eq!(applied.scope.ch4_scale_v_per_div, 0.5);
    assert_eq!(applied.scope.timebase_scale_s_per_div, 0.2);
    assert!(
        state
            .bench_input_error(BenchNumericField::FrequencyHz)
            .is_none()
    );
    let file = fs::read_to_string(&path).context("read bench settings")?;
    assert!(file.contains("bench_wavegen_frequency_hz=2.5\n"));

    state.bench_input_mut(BenchNumericField::OffsetV).text = "4.9".to_owned();
    state.bench_input_mut(BenchNumericField::AmplitudeVpp).text = "1.0".to_owned();
    state.apply_bench_preset_inputs();
    assert!(state.bench_preset_notice().is_error());
    assert!(
        state
            .bench_input_error(BenchNumericField::AmplitudeVpp)
            .is_some()
    );
    assert!(
        state
            .bench_input_error(BenchNumericField::OffsetV)
            .is_some()
    );
    assert_eq!(state.preferences().bench_preset(), applied);

    state.update_bench_waveform(WaveformFunction::Dc);
    assert_eq!(
        state.preferences().bench_preset().wavegen.waveform,
        WaveformFunction::Dc
    );
    assert_eq!(state.bench_preset_notice(), &BenchPresetNotice::None);

    let dc_preset = BenchPreset {
        wavegen: WavegenPreset {
            waveform: WaveformFunction::Dc,
            frequency_hz: 0.0,
            amplitude_vpp: 0.0,
            offset_v: 0.5,
            phase_deg: 0.0,
            sync: true,
        },
        scope: ScopePreset::default(),
    };
    state.apply_command(SettingsCommand::SetBenchPreset(dc_preset))?;
    state.update_bench_waveform(WaveformFunction::Sine);
    let adjusted = state.preferences().bench_preset();
    assert_eq!(adjusted.wavegen.waveform, WaveformFunction::Sine);
    assert_eq!(adjusted.wavegen.frequency_hz, DEFAULT_WAVEGEN_FREQUENCY_HZ);
    assert_eq!(
        adjusted.wavegen.amplitude_vpp,
        DEFAULT_WAVEGEN_AMPLITUDE_VPP
    );
    assert_eq!(
        state.bench_input(BenchNumericField::FrequencyHz).text,
        format_scpi_number(DEFAULT_WAVEGEN_FREQUENCY_HZ)
    );

    state.reset_bench_preset();
    assert_eq!(state.preferences().bench_preset(), BenchPreset::default());
    assert_eq!(
        state.bench_preset_notice(),
        &BenchPresetNotice::Info("Bench preset reset to defaults.".to_owned())
    );
    state.bench_input_mut(BenchNumericField::FrequencyHz).text = "99".to_owned();
    state.revert_bench_preset_inputs();
    assert_eq!(
        state.bench_input(BenchNumericField::FrequencyHz).text,
        format_scpi_number(DEFAULT_WAVEGEN_FREQUENCY_HZ)
    );
    assert_eq!(
        state.bench_preset_notice(),
        &BenchPresetNotice::Info("Bench preset edits cancelled.".to_owned())
    );
    Ok(())
}

#[test]
fn needle_soft_limits_and_calibration_round_trip() -> Result<()> {
    let defaults = NeedleSoftLimits::default();
    assert_eq!(
        defaults,
        NeedleSoftLimits {
            min_mm: -2.0,
            max_mm: 2.0
        }
    );
    assert!(defaults.validate().is_ok());
    assert_eq!(
        expect_err(
            NeedleSoftLimits {
                min_mm: 0.0,
                max_mm: 2.0
            }
            .validate()
        )?,
        NeedleCalibrationError::SoftLimitsMustBracketZero
    );
    assert_eq!(
        expect_err(
            NeedleSoftLimits {
                min_mm: 2.0,
                max_mm: 1.0
            }
            .validate()
        )?,
        NeedleCalibrationError::SoftLimitsMinimumNotLessThanMaximum
    );
    let calibration = fit_calibration_from_points(
        CalibrationPoint {
            position_mm: -0.5,
            voltage_v: 0.1,
            captured_unix_ms: 1_000,
        },
        CalibrationPoint {
            position_mm: 0.5,
            voltage_v: 0.9,
            captured_unix_ms: 1_000,
        },
        2_000,
        "fixture".to_owned(),
    )?;
    assert!((calibration.zero_voltage_v - 0.5).abs() < 1e-9);
    assert!((calibration.volts_per_mm - 0.8).abs() < 1e-9);
    assert_eq!(format_unix_ms_utc(0), "1970-01-01 00:00:00 UTC");

    let (_directory, path, mut state) = temp_state()?;
    state.load_from_path(path.clone())?;
    state.needle_min_input_mut().text = "-3".to_owned();
    state.needle_max_input_mut().text = "3".to_owned();
    state.apply_needle_soft_limit_inputs();
    assert_eq!(
        state.preferences().needle_soft_limits(),
        NeedleSoftLimits {
            min_mm: -3.0,
            max_mm: 3.0
        }
    );
    assert_eq!(
        state.needle_notice(),
        &BenchPresetNotice::Info("Needle soft limits saved.".to_owned())
    );
    state.needle_min_input_mut().text = "0".to_owned();
    state.needle_max_input_mut().text = "-1".to_owned();
    state.apply_needle_soft_limit_inputs();
    assert!(state.needle_notice().is_error());
    assert!(state.needle_min_error().is_some());
    state.needle_min_input_mut().text = "abc".to_owned();
    state.needle_max_input_mut().text = "2".to_owned();
    state.apply_needle_soft_limit_inputs();
    assert!(state.needle_min_error().is_some());
    assert_eq!(
        state.preferences().needle_soft_limits(),
        NeedleSoftLimits {
            min_mm: -3.0,
            max_mm: 3.0
        }
    );
    state.revert_needle_soft_limit_inputs();
    assert_eq!(state.needle_min_input().text, "-3");
    assert_eq!(state.needle_max_input().text, "3");

    state.apply_command(SettingsCommand::SetNeedleScopeChannel(ScopeChannel::Two))?;
    state.apply_command(SettingsCommand::SetNeedleCalibration(
        CalibrationChange::Set(calibration.clone()),
    ))?;
    let saved = Preferences::load_outcome_from(&path)?.context("needle settings must save")?;
    assert_eq!(saved.needle_scope_channel(), ScopeChannel::Two);
    assert_eq!(saved.needle_calibration(), Some(&calibration));
    assert_eq!(
        saved.needle_soft_limits(),
        NeedleSoftLimits {
            min_mm: -3.0,
            max_mm: 3.0
        }
    );
    state.clear_needle_calibration();
    let saved =
        Preferences::load_outcome_from(&path)?.context("cleared needle settings must save")?;
    assert_eq!(saved.needle_calibration(), None);
    Ok(())
}

#[test]
fn window_size_presets_clamp_to_display() -> Result<()> {
    let large_display = DisplaySize {
        visible_width: 3_456,
        visible_height: 2_234,
    };
    assert_eq!(
        WindowSize::MatchDisplay.dimensions(large_display),
        (3_456.0, 2_234.0)
    );
    assert_eq!(
        WindowSize::Large.dimensions(large_display),
        (1_440.0, 900.0)
    );
    assert_eq!(
        WindowSize::Medium.dimensions(large_display),
        (1_280.0, 800.0)
    );
    assert_eq!(
        WindowSize::Compact.dimensions(large_display),
        (1_100.0, 800.0)
    );
    let small_display = DisplaySize {
        visible_width: 1_024,
        visible_height: 700,
    };
    assert_eq!(
        WindowSize::Large.dimensions(small_display),
        (1_024.0, 700.0)
    );
    assert_eq!(
        WindowSize::Compact.dimensions(small_display),
        (1_024.0, 700.0)
    );
    let tiny_display = DisplaySize {
        visible_width: 500,
        visible_height: 300,
    };
    assert_eq!(
        WindowSize::MatchDisplay.dimensions(tiny_display),
        (640.0, 480.0)
    );
    Ok(())
}

#[test]
fn file_dialog_errors_and_unsupported_storage_errors_are_visible() -> Result<()> {
    let (_directory, _path, mut state) = temp_state()?;
    state.complete_folder_picker(Err(rune::FileDialogError("dialog unavailable".to_owned())));
    assert_eq!(
        state.status(),
        &SettingsStatus::Info("Couldn't open the folder picker. Try again.".to_owned())
    );
    struct BrokenStorage;
    impl SettingsStorage for BrokenStorage {
        fn read(&self) -> Result<Option<String>, SettingsStorageError> {
            Err(SettingsStorageError::read(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "unreadable",
            )))
        }

        fn write_atomic(&self, _content: &str) -> Result<(), SettingsStorageError> {
            Err(SettingsStorageError::write(std::io::Error::new(
                std::io::ErrorKind::Other,
                "disk full",
            )))
        }
    }
    let load_error = expect_err(load_preferences_with_storage(
        &BrokenStorage,
        std::path::Path::new("/virtual/settings.conf"),
    ))?;
    assert!(matches!(load_error, SettingsLoadError::Read { .. }));
    assert!(std::error::Error::source(&load_error).is_some());
    let save_error = expect_err(save_preferences_with_storage(
        &BrokenStorage,
        &Preferences::default(),
    ))?;
    match save_error {
        SettingsSaveError::Storage { source, .. } => {
            assert!(source.is_retryable());
            assert!(std::error::Error::source(&source).is_some());
        }
        other => return Err(anyhow!("unexpected save error: {other:?}")),
    }
    Ok(())
}

#[test]
fn view_renders_groups_controls_and_operates_headlessly() -> Result<()> {
    let (_directory, path, state) = temp_state()?;
    let mut runtime = render_settings(state);
    runtime.frame(0.0);
    let elements = runtime.elements();
    let root = find_key(&elements, "settings-root").context("settings root must render")?;
    assert_eq!(root.role, "group");
    assert_eq!(root.label.as_deref(), Some("Settings"));
    for group in SettingsGroup::ALL {
        let card = find_key(&elements, group.id())
            .with_context(|| format!("missing settings group {}", group.id()))?;
        assert_eq!(card.role, "group");
        assert_eq!(card.label.as_deref(), Some(group.title()));
    }
    let camera = find_key(&elements, "default-source-camera").context("missing default source")?;
    assert_eq!(camera.role, "radio");
    assert_eq!(camera.label.as_deref(), Some("Camera"));
    let theme = find_key(&elements, "theme-light").context("missing theme light")?;
    assert_eq!(theme.role, "radio");
    assert_eq!(theme.label.as_deref(), Some("Light"));
    let centre =
        find_key(&elements, "default-centre-view-needle").context("missing default centre view")?;
    assert_eq!(centre.role, "radio");
    assert_eq!(centre.label.as_deref(), Some("Needle"));
    let window_button = find_key(&elements, "window-size-menu").context("missing window menu")?;
    assert_eq!(window_button.role, "button");
    assert_eq!(window_button.expanded, Some(false));
    let accumulation_button =
        find_key(&elements, "accumulation-menu").context("missing accumulation menu")?;
    assert_eq!(accumulation_button.role, "button");
    assert_eq!(accumulation_button.expanded, Some(false));
    for key in [
        "fit-toggle",
        "developer-mode-toggle",
        "auto-setup-bench-toggle",
        "auto-setup-camera-toggle",
        "auto-setup-calibration-toggle",
        "auto-setup-wavegen-toggle",
        "auto-setup-scope-toggle",
        "darken-bench-displays-toggle",
        "bench-wavegen-sync-toggle",
        "settings-voice-commands-toggle",
    ] {
        let control = find_key(&elements, key).with_context(|| format!("missing control {key}"))?;
        assert_eq!(control.role, "switch", "control {key} must be a switch");
    }
    for field in BenchNumericField::ALL {
        let input = find_key(&elements, field.id())
            .with_context(|| format!("missing bench input {}", field.id()))?;
        assert_eq!(input.role, "textbox");
        assert_eq!(input.label.as_deref(), Some(field.input_label()));
    }
    assert!(find_key(&elements, "needle-soft-limit-min-input").is_some());
    assert!(find_key(&elements, "needle-soft-limit-max-input").is_some());
    assert!(find_key(&elements, "settings-apply-needle-soft-limits").is_some());
    assert!(find_key(&elements, "settings-clear-needle-calibration").is_some());
    assert!(find_key(&elements, "needle-scope-channel-2").is_some());
    for action in PLAYBACK_ACTIONS {
        let key = format!("settings-shortcut-{}", action.config_key());
        let button =
            find_key(&elements, &key).with_context(|| format!("missing shortcut button {key}"))?;
        assert_eq!(button.role, "button");
        let expected_label = format!("Change the {} shortcut", action.label());
        assert_eq!(button.label.as_deref(), Some(expected_label.as_str()));
    }
    let status = find_key(&elements, "settings-status").context("missing settings status")?;
    assert_eq!(status.role, "status");
    assert_eq!(status.text.as_deref(), Some("Changes save automatically."));

    runtime.click("theme-light");
    assert_eq!(
        runtime.state.settings.preferences().theme(),
        ThemeMode::Light
    );
    assert_eq!(runtime.state.settings.status(), &SettingsStatus::Saved);
    assert!(
        fs::read_to_string(&path)
            .context("read themed settings")?
            .contains("theme=light")
    );
    let effects = runtime
        .state
        .settings
        .take_effects()
        .context("theme effect missing")?;
    assert_eq!(effects.theme, Some(ThemeMode::Light));

    runtime.click("default-source-replay");
    assert_eq!(
        runtime.state.settings.preferences().default_source(),
        DefaultSource::Replay
    );
    let effects = runtime
        .state
        .settings
        .take_effects()
        .context("launch effect missing")?;
    assert_eq!(
        effects.launch_preferences,
        Some(LaunchPreferences {
            default_source: DefaultSource::Replay,
            window_size: WindowSize::MatchDisplay,
        })
    );

    runtime.click("window-size-menu");
    let elements = runtime.elements();
    assert_eq!(
        find_key(&elements, "window-size-menu")
            .context("window menu missing while open")?
            .expanded,
        Some(true)
    );
    assert!(find_key(&elements, "settings-window-size-menu").is_some());
    runtime.click("window-size-compact");
    assert_eq!(
        runtime.state.settings.preferences().window_size(),
        WindowSize::Compact
    );
    assert!(find_key(&runtime.elements(), "settings-window-size-menu").is_none());
    assert!(
        fs::read_to_string(&path)
            .context("read window size settings")?
            .contains("window_size=compact")
    );
    let effects = runtime
        .state
        .settings
        .take_effects()
        .context("window effect missing")?;
    assert_eq!(
        effects.launch_preferences,
        Some(LaunchPreferences {
            default_source: DefaultSource::Replay,
            window_size: WindowSize::Compact,
        })
    );

    runtime.click("accumulation-menu");
    assert!(find_key(&runtime.elements(), "settings-accumulation-menu").is_some());
    runtime.click("accum-10");
    assert_eq!(runtime.state.settings.preferences().accumulation_ms(), 10);
    runtime.update(|app, _tx| {
        app.settings
            .apply_or_note(SettingsCommand::SetAccumulationMs(120));
    });
    runtime.frame(0.0);
    let elements = runtime.elements();
    let notice = find_key(&elements, "settings-accumulation-notice")
        .context("non-preset accumulation notice missing")?;
    assert!(
        notice
            .text
            .as_deref()
            .is_some_and(|text| text.contains("120 ms is not a preset"))
    );
    runtime.click("accumulation-menu");
    runtime.click("accum-50");
    assert_eq!(runtime.state.settings.preferences().accumulation_ms(), 50);

    runtime.click("fit-toggle");
    assert!(!runtime.state.settings.preferences().fit_to_window());
    runtime.click("developer-mode-toggle");
    assert!(runtime.state.settings.preferences().developer_mode());
    let effects = runtime
        .state
        .settings
        .take_effects()
        .context("developer effect missing")?;
    assert_eq!(effects.developer_mode, Some(true));
    runtime.click("auto-setup-bench-toggle");
    assert!(runtime.state.settings.preferences().auto_setup_bench());
    let effects = runtime
        .state
        .settings
        .take_effects()
        .context("bench effect missing")?;
    assert!(effects.bench_changed);
    runtime.click("settings-voice-commands-toggle");
    assert!(!runtime.state.settings.preferences().voice_commands());
    let effects = runtime
        .state
        .settings
        .take_effects()
        .context("voice effect missing")?;
    assert_eq!(effects.voice_commands, Some(false));
    runtime.click("default-centre-view-needle");
    assert_eq!(
        runtime.state.settings.preferences().default_centre_view(),
        CentreView::Needle
    );
    let effects = runtime
        .state
        .settings
        .take_effects()
        .context("centre view effect missing")?;
    assert_eq!(effects.centre_view, Some(CentreView::Needle));
    runtime.click("needle-scope-channel-2");
    assert_eq!(
        runtime.state.settings.preferences().needle_scope_channel(),
        ScopeChannel::Two
    );

    runtime.update(|app, _tx| {
        app.settings.needle_min_input_mut().text = "-3".to_owned();
        app.settings.needle_max_input_mut().text = "3".to_owned();
    });
    runtime.frame(0.0);
    runtime.click("settings-apply-needle-soft-limits");
    assert_eq!(
        runtime.state.settings.preferences().needle_soft_limits(),
        NeedleSoftLimits {
            min_mm: -3.0,
            max_mm: 3.0
        }
    );
    let elements = runtime.elements();
    let needle_notice =
        find_key(&elements, "settings-needle-notice").context("needle notice missing")?;
    assert!(
        needle_notice
            .text
            .as_deref()
            .is_some_and(|text| text.contains("Needle soft limits saved."))
    );

    runtime.update(|app, _tx| {
        app.settings
            .bench_input_mut(BenchNumericField::FrequencyHz)
            .text = "1.75".to_owned();
    });
    runtime.frame(0.0);
    runtime.click("settings-apply-bench-preset");
    assert_eq!(
        runtime
            .state
            .settings
            .preferences()
            .bench_preset()
            .wavegen
            .frequency_hz,
        1.75
    );
    let elements = runtime.elements();
    let bench_notice =
        find_key(&elements, "settings-bench-preset-notice").context("bench notice missing")?;
    assert!(
        bench_notice
            .text
            .as_deref()
            .is_some_and(|text| text.contains("Bench preset applied."))
    );
    runtime.update(|app, _tx| {
        app.settings
            .bench_input_mut(BenchNumericField::FrequencyHz)
            .text = "oops".to_owned();
    });
    runtime.frame(0.0);
    runtime.click("settings-apply-bench-preset");
    assert_eq!(
        runtime
            .state
            .settings
            .preferences()
            .bench_preset()
            .wavegen
            .frequency_hz,
        1.75
    );
    assert!(find_key(&runtime.elements(), "bench-wavegen-frequency-input-error").is_some());

    runtime.click("settings-folder");
    runtime.frame(0.0);
    assert!(matches!(
        runtime.file_dialog(),
        Some((rune::FileDialogKind::Folder, _))
    ));
    runtime
        .resolve_file_dialog(None)
        .context("cancel folder dialog")?;
    runtime.frame(1.0 / 60.0);
    assert_eq!(runtime.state.settings.status_text(), "No folder chosen.");
    runtime.click("settings-folder");
    runtime.frame(0.0);
    let chosen = _directory.path().join("recordings");
    runtime
        .resolve_file_dialog(Some(chosen.clone()))
        .context("choose output folder")?;
    runtime.frame(1.0 / 60.0);
    assert_eq!(
        runtime.state.settings.preferences().output_dir(),
        chosen.to_string_lossy().as_ref()
    );
    assert!(
        fs::read_to_string(&path)
            .context("read folder settings")?
            .contains("output_dir=")
    );

    runtime.click("settings-shortcut-toggle_playback");
    assert_eq!(
        runtime.state.settings.shortcut_capture().listening_action(),
        Some(PlaybackAction::TogglePlayback)
    );
    runtime.key(KeyEvent {
        key: Key::Text(" ".to_owned()),
        mods: Mods::SHIFT,
    });
    runtime.frame(0.0);
    assert_eq!(
        runtime
            .state
            .settings
            .preferences()
            .playback_shortcuts()
            .bindings(PlaybackAction::TogglePlayback),
        ["shift-space"]
    );
    runtime.click("settings-shortcut-toggle_playback");
    runtime.key(KeyEvent {
        key: Key::Left,
        mods: Mods::NONE,
    });
    runtime.frame(0.0);
    match runtime.state.settings.shortcut_capture() {
        ShortcutCapture::Notice(message) => {
            assert!(message.contains("assigned more than once"));
        }
        other => return Err(anyhow!("unexpected shortcut capture state: {other:?}")),
    }
    assert_eq!(
        runtime
            .state
            .settings
            .preferences()
            .playback_shortcuts()
            .bindings(PlaybackAction::TogglePlayback),
        ["shift-space"]
    );
    runtime.click("settings-reset-shortcuts");
    assert_eq!(
        runtime.state.settings.preferences().playback_shortcuts(),
        &PlaybackShortcuts::default()
    );
    let elements = runtime.elements();
    let shortcut_status =
        find_key(&elements, "settings-shortcut-status").context("shortcut status missing")?;
    assert_eq!(shortcut_status.text.as_deref(), Some("Shortcuts reset."));
    Ok(())
}

#[test]
fn view_shows_recovery_banner_and_recovers_explicitly() -> Result<()> {
    let directory = tempfile::tempdir().context("create recovery view directory")?;
    let path = directory.path().join("settings.conf");
    let original = b"output_dir=/capture\nbroken line\n";
    fs::write(&path, original).context("write malformed view fixture")?;
    let mut state = SettingsState::with_file_path(path.clone());
    let load_error = expect_err(state.load_from_path(path.clone()))?;
    assert!(matches!(
        load_error,
        SettingsLoadError::Malformed { line: 2, .. }
    ));
    let mut runtime = render_settings(state);
    runtime.frame(0.0);
    let elements = runtime.elements();
    let banner =
        find_key(&elements, "settings-recovery-banner").context("recovery banner missing")?;
    assert_eq!(banner.role, "alert");
    assert_eq!(banner.label.as_deref(), Some("Settings need attention"));
    assert!(find_key(&elements, "settings-recovery-details").is_none());
    runtime.click("settings-recovery-details-toggle");
    let elements = runtime.elements();
    let details = find_key(&elements, "settings-recovery-details")
        .context("recovery details missing after expansion")?;
    assert!(
        details
            .text
            .as_deref()
            .is_some_and(|text| text.contains("expected key=value"))
    );
    runtime.click("settings-recover-preferences");
    assert!(find_key(&runtime.elements(), "settings-recovery-banner").is_none());
    assert!(
        runtime
            .state
            .settings
            .status()
            .text()
            .contains("Settings recovered.")
    );
    assert!(runtime.state.settings.recovery().backup_path().is_none());
    let backup = fs::read_dir(directory.path())
        .context("read recovery directory")?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("corrupt"))
        .context("recovery backup file missing")?;
    assert_eq!(fs::read(&backup).context("read recovery backup")?, original);
    let loaded =
        Preferences::load_outcome_from(&path)?.context("recovered settings file missing")?;
    assert_eq!(loaded, Preferences::default());
    Ok(())
}
