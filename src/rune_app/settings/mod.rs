mod bench;
mod config;
mod model;
mod needle;
mod state;
mod status;
mod view;

pub use bench::{
    BenchNumericField, BenchPresetNotice, BenchToggle, WAVEFORM_FUNCTION_CHOICES,
    invalid_bench_fields, parse_bench_input_f64, waveform_function_description,
};
pub use config::{
    FileSettingsStorage, SettingsLoadError, SettingsRecoveryError, SettingsSaveError,
    SettingsStorageFailure, escape_config_value, format_config_f64, load_preferences_outcome_from,
    load_preferences_with_storage, parse_preferences, recover_preferences_to, render_preferences,
    save_preferences_to, save_preferences_with_storage, unescape_config_value,
};
pub use model::{
    ACCUMULATION_CHOICES, CENTRE_VIEW_CHOICES, CentreView, DEFAULT_SOURCE_CHOICES, DefaultSource,
    DisplaySize, Preferences, SettingsChanges, SettingsCommand, SettingsGroup,
    SettingsValidationError, THEME_CHOICES, ThemeMode, WINDOW_SIZE_CHOICES, WindowSize,
    accumulation_description, accumulation_label, accumulation_notice, accumulation_preset_list,
    default_output_directory, default_source_description, home_directory,
    output_path_accessibility_label, output_path_description, playback_action_description,
    preferences_file_path, theme_description, window_size_description,
};
pub use needle::{
    CalibrationChange, CalibrationDirection, CalibrationPoint, CalibrationPointLabel,
    CapturedVoltage, DEFAULT_CALIBRATION_SEPARATION_MM, DEFAULT_NEEDLE_SOFT_LIMIT_MAX_MM,
    DEFAULT_NEEDLE_SOFT_LIMIT_MIN_MM, MIN_CALIBRATION_SEPARATION_MM, NeedleCalibration,
    NeedleCalibrationError, NeedleSoftLimits, SCOPE_VERTICAL_DIVISIONS, TARGET_NUDGE_STEP_MM,
    build_calibration, build_calibration_from_points, calibration_direction_for_positions,
    calibration_provenance, fit_calibration_from_points, format_unix_ms_utc,
    parse_calibration_separation_mm, validate_separation_mm,
};
pub use state::{
    LaunchPreferences, RecoveryNotice, SettingsCommandError, SettingsEffects,
    SettingsPersistError, SettingsPopup, SettingsRecoveryOperationError, SettingsState,
    ShortcutCapture,
};
pub use status::{SettingsStatus, SettingsTransitionError};
pub use view::view;

#[cfg(test)]
mod tests;
