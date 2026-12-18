use std::path::{Path, PathBuf};

use app_service_core::{
    KeyModifiers, PlaybackAction, PlaybackShortcuts, SettingsPolicy, ShortcutKey, binding_label,
};
use native_instruments::{
    BenchPreset, DEFAULT_WAVEGEN_AMPLITUDE_VPP, DEFAULT_WAVEGEN_FREQUENCY_HZ,
    MAX_WAVEGEN_FREQUENCY_HZ, MIN_WAVEGEN_FREQUENCY_HZ, MIN_WAVEGEN_VPP_INTO_50OHM, ScopePreset,
    WaveformFunction, WavegenPreset, format_scpi_number,
};
use rune::{FileDialogError, Key, KeyEvent, TextEdit, Tx};

use super::bench::{
    BenchNumericField, BenchNumericValues, BenchPresetNotice, BenchToggle, invalid_bench_fields,
    parse_bench_input_f64,
};
use super::config::{
    format_config_f64, load_preferences_outcome_from, recover_preferences_to, save_preferences_to,
};
use super::model::{
    CentreView, DefaultSource, Preferences, SettingsCommand, SettingsGroup, ThemeMode, WindowSize,
    preferences_file_path,
};
use super::needle::{CalibrationChange, NeedleCalibrationError, NeedleSoftLimits};
use super::status::{SettingsStatus, SettingsTransitionError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPopup {
    None,
    WindowSize,
    Accumulation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutCapture {
    Idle,
    Listening(PlaybackAction),
    Notice(String),
}

impl ShortcutCapture {
    pub fn listening_action(&self) -> Option<PlaybackAction> {
        match self {
            Self::Listening(action) => Some(*action),
            Self::Idle | Self::Notice(_) => None,
        }
    }

    pub fn is_listening_for(&self, action: PlaybackAction) -> bool {
        matches!(self, Self::Listening(current) if *current == action)
    }

    pub fn message(&self) -> Option<String> {
        match self {
            Self::Idle => None,
            Self::Listening(action) => {
                Some(format!("Press keys for {}. Esc cancels.", action.label()))
            }
            Self::Notice(message) => Some(message.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryNotice {
    None,
    Present {
        backup_path: PathBuf,
        warning: String,
        details_expanded: bool,
    },
}

impl RecoveryNotice {
    pub fn has_warning(&self) -> bool {
        matches!(self, Self::Present { .. })
    }

    pub fn is_present(&self) -> bool {
        self.has_warning()
    }

    pub fn backup_path(&self) -> Option<&Path> {
        match self {
            Self::Present { backup_path, .. } => Some(backup_path.as_path()),
            Self::None => None,
        }
    }

    pub fn warning(&self) -> Option<&str> {
        match self {
            Self::Present { warning, .. } => Some(warning.as_str()),
            Self::None => None,
        }
    }

    pub fn details_expanded(&self) -> bool {
        matches!(
            self,
            Self::Present {
                details_expanded: true,
                ..
            }
        )
    }

    pub fn toggle_details(&mut self) {
        if let Self::Present {
            details_expanded, ..
        } = self
        {
            *details_expanded = !*details_expanded;
        }
    }

    pub fn clear(&mut self) {
        *self = Self::None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchPreferences {
    pub default_source: DefaultSource,
    pub window_size: WindowSize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsEffects {
    pub changed: bool,
    pub revision: u64,
    pub bench_changed: bool,
    pub theme: Option<ThemeMode>,
    pub centre_view: Option<CentreView>,
    pub voice_commands: Option<bool>,
    pub developer_mode: Option<bool>,
    pub launch_preferences: Option<LaunchPreferences>,
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsCommandError {
    #[error("{0}")]
    Transition(#[source] SettingsTransitionError),
    #[error("{0}")]
    Invalid(#[source] super::model::SettingsValidationError),
    #[error("{0}")]
    Save(#[source] super::config::SettingsSaveError),
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsPersistError {
    #[error("{0}")]
    Transition(#[source] SettingsTransitionError),
    #[error("{0}")]
    Save(#[source] super::config::SettingsSaveError),
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsRecoveryOperationError {
    #[error("{0}")]
    Transition(#[source] SettingsTransitionError),
    #[error("{0}")]
    Recovery(#[source] super::config::SettingsRecoveryError),
}

struct BenchInputState {
    edit: TextEdit,
    error: Option<String>,
}

impl BenchInputState {
    fn new(value: f64) -> Self {
        Self {
            edit: TextEdit::new(format_scpi_number(value)),
            error: None,
        }
    }
}

struct BenchInputs {
    frequency_hz: BenchInputState,
    amplitude_vpp: BenchInputState,
    offset_v: BenchInputState,
    phase_deg: BenchInputState,
    ch4_scale_v_per_div: BenchInputState,
    timebase_scale_s_per_div: BenchInputState,
}

impl BenchInputs {
    fn from_preset(preset: &BenchPreset) -> Self {
        Self {
            frequency_hz: BenchInputState::new(preset.wavegen.frequency_hz),
            amplitude_vpp: BenchInputState::new(preset.wavegen.amplitude_vpp),
            offset_v: BenchInputState::new(preset.wavegen.offset_v),
            phase_deg: BenchInputState::new(preset.wavegen.phase_deg),
            ch4_scale_v_per_div: BenchInputState::new(preset.scope.ch4_scale_v_per_div),
            timebase_scale_s_per_div: BenchInputState::new(preset.scope.timebase_scale_s_per_div),
        }
    }

    fn state(&self, field: BenchNumericField) -> &BenchInputState {
        match field {
            BenchNumericField::FrequencyHz => &self.frequency_hz,
            BenchNumericField::AmplitudeVpp => &self.amplitude_vpp,
            BenchNumericField::OffsetV => &self.offset_v,
            BenchNumericField::PhaseDeg => &self.phase_deg,
            BenchNumericField::Ch4ScaleVPerDiv => &self.ch4_scale_v_per_div,
            BenchNumericField::TimebaseScaleSPerDiv => &self.timebase_scale_s_per_div,
        }
    }

    fn state_mut(&mut self, field: BenchNumericField) -> &mut BenchInputState {
        match field {
            BenchNumericField::FrequencyHz => &mut self.frequency_hz,
            BenchNumericField::AmplitudeVpp => &mut self.amplitude_vpp,
            BenchNumericField::OffsetV => &mut self.offset_v,
            BenchNumericField::PhaseDeg => &mut self.phase_deg,
            BenchNumericField::Ch4ScaleVPerDiv => &mut self.ch4_scale_v_per_div,
            BenchNumericField::TimebaseScaleSPerDiv => &mut self.timebase_scale_s_per_div,
        }
    }

    fn edit(&self, field: BenchNumericField) -> &TextEdit {
        &self.state(field).edit
    }

    fn edit_mut(&mut self, field: BenchNumericField) -> &mut TextEdit {
        &mut self.state_mut(field).edit
    }

    fn sync_from_preset(&mut self, preset: &BenchPreset) {
        for field in BenchNumericField::ALL {
            let text = format_scpi_number(field.value_from(preset));
            let state = self.state_mut(field);
            if state.edit.text != text {
                state.edit = TextEdit::new(text);
            }
            state.error = None;
        }
    }
}

struct NeedleSoftLimitInputs {
    min: TextEdit,
    max: TextEdit,
    min_error: Option<String>,
    max_error: Option<String>,
}

impl NeedleSoftLimitInputs {
    fn from_limits(limits: NeedleSoftLimits) -> Self {
        Self {
            min: TextEdit::new(format_config_f64(limits.min_mm)),
            max: TextEdit::new(format_config_f64(limits.max_mm)),
            min_error: None,
            max_error: None,
        }
    }

    fn sync_from_limits(&mut self, limits: NeedleSoftLimits) {
        let min_text = format_config_f64(limits.min_mm);
        let max_text = format_config_f64(limits.max_mm);
        if self.min.text != min_text {
            self.min = TextEdit::new(min_text);
        }
        if self.max.text != max_text {
            self.max = TextEdit::new(max_text);
        }
        self.min_error = None;
        self.max_error = None;
    }
}

pub struct SettingsState {
    pub open: bool,
    preferences: Preferences,
    policy: SettingsPolicy,
    file_path: PathBuf,
    persistence_armed: bool,
    recovery: RecoveryNotice,
    status: SettingsStatus,
    operation_generation: u64,
    snapshot_revision: u64,
    dirty: bool,
    highlighted_group: Option<SettingsGroup>,
    shortcut_capture: ShortcutCapture,
    open_popup: SettingsPopup,
    bench_inputs: BenchInputs,
    bench_preset_notice: BenchPresetNotice,
    needle_inputs: NeedleSoftLimitInputs,
    needle_notice: BenchPresetNotice,
    effects: SettingsEffects,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsState {
    pub fn new() -> Self {
        let preferences = Preferences::default();
        let policy = SettingsPolicy::new(preferences.core.clone());
        let snapshot_revision = policy.revision();
        let bench_inputs = BenchInputs::from_preset(&preferences.bench_preset);
        let needle_inputs = NeedleSoftLimitInputs::from_limits(preferences.needle_soft_limits);
        Self {
            open: false,
            preferences,
            policy,
            file_path: preferences_file_path(),
            persistence_armed: false,
            recovery: RecoveryNotice::None,
            status: SettingsStatus::Info("Changes save automatically.".to_owned()),
            operation_generation: 0,
            snapshot_revision,
            dirty: false,
            highlighted_group: None,
            shortcut_capture: ShortcutCapture::Idle,
            open_popup: SettingsPopup::None,
            bench_inputs,
            bench_preset_notice: BenchPresetNotice::None,
            needle_inputs,
            needle_notice: BenchPresetNotice::None,
            effects: SettingsEffects::default(),
        }
    }

    pub fn with_file_path(path: PathBuf) -> Self {
        let mut state = Self::new();
        state.file_path = path;
        state.persistence_armed = true;
        state
    }

    pub fn bind_file_path(&mut self, path: PathBuf) {
        self.file_path = path;
        self.persistence_armed = true;
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    pub fn preferences(&self) -> &Preferences {
        &self.preferences
    }

    pub fn policy_revision(&self) -> u64 {
        self.policy.revision()
    }

    pub fn snapshot_revision(&self) -> u64 {
        self.snapshot_revision
    }

    pub fn operation_generation(&self) -> u64 {
        self.operation_generation
    }

    pub fn status(&self) -> &SettingsStatus {
        &self.status
    }

    pub fn status_text(&self) -> String {
        self.status.text()
    }

    pub fn recovery(&self) -> &RecoveryNotice {
        &self.recovery
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn highlighted_group(&self) -> Option<SettingsGroup> {
        self.highlighted_group
    }

    pub fn shortcut_capture(&self) -> &ShortcutCapture {
        &self.shortcut_capture
    }

    pub fn open_popup(&self) -> SettingsPopup {
        self.open_popup
    }

    pub fn bench_preset_notice(&self) -> &BenchPresetNotice {
        &self.bench_preset_notice
    }

    pub fn needle_notice(&self) -> &BenchPresetNotice {
        &self.needle_notice
    }

    pub fn take_effects(&mut self) -> Option<SettingsEffects> {
        if self.effects == SettingsEffects::default() {
            None
        } else {
            Some(std::mem::take(&mut self.effects))
        }
    }

    fn install_preferences(&mut self, preferences: Preferences) {
        self.preferences = preferences;
        let revision = self.policy.replace(self.preferences.core.clone());
        self.snapshot_revision = revision;
        self.dirty = false;
        self.status = SettingsStatus::Info("Changes save automatically.".to_owned());
        self.recovery = RecoveryNotice::None;
        self.highlighted_group = None;
        self.shortcut_capture = ShortcutCapture::Idle;
        self.open_popup = SettingsPopup::None;
        self.bench_preset_notice = BenchPresetNotice::None;
        self.needle_notice = BenchPresetNotice::None;
        self.bench_inputs
            .sync_from_preset(&self.preferences.bench_preset);
        self.needle_inputs
            .sync_from_limits(self.preferences.needle_soft_limits);
        self.effects = SettingsEffects::default();
    }

    pub fn load(&mut self) -> Result<(), super::config::SettingsLoadError> {
        let path = self.file_path.clone();
        self.load_from_path(path)
    }

    pub fn load_from_path(
        &mut self,
        path: PathBuf,
    ) -> Result<(), super::config::SettingsLoadError> {
        self.file_path = path;
        self.persistence_armed = true;
        match load_preferences_outcome_from(&self.file_path) {
            Ok(Some(preferences)) => {
                self.install_preferences(preferences);
                Ok(())
            }
            Ok(None) => {
                self.install_preferences(Preferences::default());
                Ok(())
            }
            Err(error) => {
                let warning = error.to_string();
                let backup_path = self.file_path.clone();
                self.install_preferences(Preferences::default());
                self.recovery = RecoveryNotice::Present {
                    backup_path,
                    warning,
                    details_expanded: false,
                };
                Err(error)
            }
        }
    }

    pub fn sync_inputs_from_preferences(&mut self) {
        self.bench_inputs
            .sync_from_preset(&self.preferences.bench_preset);
        self.needle_inputs
            .sync_from_limits(self.preferences.needle_soft_limits);
    }

    fn commands_change_bench(commands: &[SettingsCommand]) -> bool {
        commands.iter().any(|command| {
            matches!(
                command,
                SettingsCommand::SetBenchPreset(_)
                    | SettingsCommand::SetDarkenBenchDisplays(_)
                    | SettingsCommand::SetAutoSetupBench(_)
                    | SettingsCommand::SetAutoSetupWavegen(_)
                    | SettingsCommand::SetAutoSetupScope(_)
                    | SettingsCommand::SetBenchToggle(
                        BenchToggle::DarkenBenchDisplays
                            | BenchToggle::AutoSetupBench
                            | BenchToggle::AutoSetupWavegen
                            | BenchToggle::AutoSetupScope,
                        _
                    )
            )
        })
    }

    fn record_effects(&mut self, commands: &[SettingsCommand]) {
        self.effects.changed = true;
        self.effects.revision = self.snapshot_revision;
        if Self::commands_change_bench(commands) {
            self.effects.bench_changed = true;
        }
        for command in commands {
            match command {
                SettingsCommand::SetTheme(theme) => self.effects.theme = Some(*theme),
                SettingsCommand::SetDefaultCentreView(view) => {
                    self.effects.centre_view = Some(*view)
                }
                SettingsCommand::SetVoiceCommands(enabled) => {
                    self.effects.voice_commands = Some(*enabled);
                }
                SettingsCommand::SetDeveloperMode(enabled) => {
                    self.effects.developer_mode = Some(*enabled);
                }
                SettingsCommand::SetDefaultSource(_) | SettingsCommand::SetWindowSize(_) => {
                    self.effects.launch_preferences = Some(LaunchPreferences {
                        default_source: self.preferences.default_source(),
                        window_size: self.preferences.window_size(),
                    });
                }
                _ => {}
            }
        }
    }

    fn record_full_effects(&mut self) {
        self.effects = SettingsEffects {
            changed: true,
            revision: self.snapshot_revision,
            bench_changed: true,
            theme: Some(self.preferences.theme()),
            centre_view: Some(self.preferences.default_centre_view()),
            voice_commands: Some(self.preferences.voice_commands()),
            developer_mode: Some(self.preferences.developer_mode()),
            launch_preferences: Some(LaunchPreferences {
                default_source: self.preferences.default_source(),
                window_size: self.preferences.window_size(),
            }),
        };
    }

    pub fn apply_commands_in_memory(
        &mut self,
        commands: &[SettingsCommand],
    ) -> Result<u64, SettingsCommandError> {
        let generation = self.operation_generation.wrapping_add(1);
        let saving = match self.status.begin_save(generation) {
            Ok(status) => status,
            Err(error) => return Err(SettingsCommandError::Transition(error)),
        };
        let candidate = match self.preferences.apply_commands(commands) {
            Ok(candidate) => candidate,
            Err(error) => {
                if !self.status.is_busy() {
                    self.status = SettingsStatus::Info(error.to_string());
                }
                return Err(SettingsCommandError::Invalid(error));
            }
        };
        self.operation_generation = generation;
        self.preferences = candidate;
        let revision = self.policy.replace(self.preferences.core.clone());
        self.snapshot_revision = revision;
        self.status = saving;
        self.dirty = true;
        self.record_effects(commands);
        if commands
            .iter()
            .any(|command| matches!(command, SettingsCommand::SetNeedleSoftLimits(_)))
        {
            self.needle_inputs
                .sync_from_limits(self.preferences.needle_soft_limits);
        }
        Ok(generation)
    }

    pub fn apply_command_in_memory(
        &mut self,
        command: SettingsCommand,
    ) -> Result<u64, SettingsCommandError> {
        self.apply_commands_in_memory(std::slice::from_ref(&command))
    }

    pub fn save_generation(&mut self, generation: u64) -> Result<(), SettingsPersistError> {
        match &self.status {
            SettingsStatus::Saving {
                generation: current,
            } if *current == generation => {}
            SettingsStatus::Saving { .. } => {
                return Err(SettingsPersistError::Transition(
                    SettingsTransitionError::Stale,
                ));
            }
            _ => {
                return Err(SettingsPersistError::Transition(
                    SettingsTransitionError::NotSaving,
                ));
            }
        }
        if self.persistence_armed {
            match save_preferences_to(&self.preferences, &self.file_path) {
                Ok(()) => {
                    let status = self
                        .status
                        .finish_save(generation, Ok(()))
                        .map_err(SettingsPersistError::Transition)?;
                    self.status = status;
                    self.dirty = false;
                    Ok(())
                }
                Err(error) => {
                    let message = error.to_string();
                    let status = self
                        .status
                        .finish_save(generation, Err(message))
                        .map_err(SettingsPersistError::Transition)?;
                    self.status = status;
                    self.dirty = true;
                    Err(SettingsPersistError::Save(error))
                }
            }
        } else {
            let status = self
                .status
                .finish_save(generation, Ok(()))
                .map_err(SettingsPersistError::Transition)?;
            self.status = status;
            self.dirty = false;
            Ok(())
        }
    }

    pub fn apply_commands(
        &mut self,
        commands: &[SettingsCommand],
    ) -> Result<u64, SettingsCommandError> {
        let generation = self.apply_commands_in_memory(commands)?;
        match self.save_generation(generation) {
            Ok(()) => Ok(generation),
            Err(SettingsPersistError::Transition(error)) => {
                Err(SettingsCommandError::Transition(error))
            }
            Err(SettingsPersistError::Save(error)) => Err(SettingsCommandError::Save(error)),
        }
    }

    pub fn apply_command(&mut self, command: SettingsCommand) -> Result<u64, SettingsCommandError> {
        self.apply_commands(std::slice::from_ref(&command))
    }

    pub fn apply_or_note(&mut self, command: SettingsCommand) -> bool {
        match self.apply_command(command) {
            Ok(_) => true,
            Err(SettingsCommandError::Save(_)) => true,
            Err(error) => {
                self.note(error.to_string());
                false
            }
        }
    }

    pub fn complete_save(
        &mut self,
        generation: u64,
        result: Result<(), String>,
    ) -> Result<SettingsStatus, SettingsTransitionError> {
        let status = self.status.finish_save(generation, result)?;
        match &status {
            SettingsStatus::SaveFailed { .. } => self.dirty = true,
            _ => self.dirty = false,
        }
        self.status = status.clone();
        Ok(status)
    }

    pub fn begin_recovery(&mut self) -> Result<u64, SettingsTransitionError> {
        let generation = self.operation_generation.wrapping_add(1);
        let status = self.status.begin_recovery(generation)?;
        self.operation_generation = generation;
        self.status = status;
        Ok(generation)
    }

    pub fn complete_recovery(
        &mut self,
        generation: u64,
        result: Result<PathBuf, super::config::SettingsRecoveryError>,
    ) -> Result<SettingsStatus, SettingsTransitionError> {
        let finished = match result {
            Ok(backup) => self.status.finish_recovery(generation, Ok(backup))?,
            Err(error) => self
                .status
                .finish_recovery(generation, Err(error.to_string()))?,
        };
        if matches!(finished, SettingsStatus::Recovered { .. }) {
            self.recovery = RecoveryNotice::None;
            self.dirty = false;
        }
        self.status = finished.clone();
        if matches!(finished, SettingsStatus::Recovered { .. }) {
            self.record_full_effects();
        }
        Ok(finished)
    }

    pub fn recover_preferences(&mut self) -> Result<PathBuf, SettingsRecoveryOperationError> {
        let generation = self
            .begin_recovery()
            .map_err(SettingsRecoveryOperationError::Transition)?;
        match recover_preferences_to(&self.preferences, &self.file_path) {
            Ok(backup) => {
                let finished = match self.status.finish_recovery(generation, Ok(backup.clone())) {
                    Ok(status) => status,
                    Err(error) => {
                        return Err(SettingsRecoveryOperationError::Transition(error));
                    }
                };
                if matches!(finished, SettingsStatus::Recovered { .. }) {
                    self.recovery = RecoveryNotice::None;
                    self.dirty = false;
                }
                self.status = finished;
                self.record_full_effects();
                Ok(backup)
            }
            Err(error) => {
                let message = error.to_string();
                let finished = match self.status.finish_recovery(generation, Err(message)) {
                    Ok(status) => status,
                    Err(transition) => {
                        return Err(SettingsRecoveryOperationError::Transition(transition));
                    }
                };
                if matches!(finished, SettingsStatus::Recovered { .. }) {
                    self.recovery = RecoveryNotice::None;
                }
                self.status = finished;
                Err(SettingsRecoveryOperationError::Recovery(error))
            }
        }
    }

    pub fn recover_preferences_for_ui(&mut self) -> String {
        match self.recover_preferences() {
            Ok(_) | Err(_) => self.status.text(),
        }
    }

    pub fn note(&mut self, message: impl Into<String>) {
        if !self.status.is_busy() {
            self.status = SettingsStatus::Info(message.into());
        }
    }

    pub fn highlight_group(&mut self, group: SettingsGroup) {
        self.highlighted_group = Some(group);
        self.note(format!("Showing {} settings.", group.title()));
    }

    pub fn toggle_popup(&mut self, popup: SettingsPopup) {
        self.open_popup = if self.open_popup == popup {
            SettingsPopup::None
        } else {
            popup
        };
    }

    pub fn close_popup(&mut self) {
        self.open_popup = SettingsPopup::None;
    }

    pub fn toggle_recovery_details(&mut self) {
        self.recovery.toggle_details();
    }

    pub fn begin_shortcut_capture(&mut self, action: PlaybackAction) {
        self.shortcut_capture = ShortcutCapture::Listening(action);
    }

    pub fn cancel_shortcut_capture(&mut self) {
        self.shortcut_capture = ShortcutCapture::Notice("Shortcut change cancelled.".to_owned());
    }

    fn apply_shortcut_capture(&mut self, action: PlaybackAction, binding: &str) {
        let mut candidate = self.preferences.playback_shortcuts().clone();
        match candidate.replace(action, binding) {
            Ok(()) => {
                self.shortcut_capture = ShortcutCapture::Idle;
                let notice = format!("{} is now {}.", action.label(), binding_label(binding));
                match self.apply_command(SettingsCommand::SetPlaybackShortcuts(candidate)) {
                    Ok(_) | Err(SettingsCommandError::Save(_)) => {
                        self.shortcut_capture = ShortcutCapture::Notice(notice);
                    }
                    Err(error) => {
                        self.shortcut_capture = ShortcutCapture::Notice(error.to_string());
                    }
                }
            }
            Err(error) => {
                self.shortcut_capture = ShortcutCapture::Notice(error.to_string());
            }
        }
    }

    pub fn capture_shortcut_event(&mut self, event: &KeyEvent) -> bool {
        let Some(action) = self.shortcut_capture.listening_action() else {
            return false;
        };
        if matches!(&event.key, Key::Modifier { .. }) {
            return true;
        }
        if matches!(&event.key, Key::Escape) {
            self.cancel_shortcut_capture();
            return true;
        }
        let Some(binding) = rune_shortcut_binding(event) else {
            return true;
        };
        self.apply_shortcut_capture(action, &binding);
        true
    }

    pub fn reset_shortcuts(&mut self) {
        self.shortcut_capture = ShortcutCapture::Idle;
        match self.apply_command(SettingsCommand::SetPlaybackShortcuts(
            PlaybackShortcuts::default(),
        )) {
            Ok(_) | Err(SettingsCommandError::Save(_)) => {
                self.shortcut_capture = ShortcutCapture::Notice("Shortcuts reset.".to_owned());
            }
            Err(error) => {
                self.shortcut_capture = ShortcutCapture::Notice(error.to_string());
            }
        }
    }

    pub fn handle_key(&mut self, event: &KeyEvent, _tx: &mut Tx) -> bool {
        if self.shortcut_capture.listening_action().is_some() {
            return self.capture_shortcut_event(event);
        }
        if matches!(&event.key, Key::Escape) && self.open_popup != SettingsPopup::None {
            self.open_popup = SettingsPopup::None;
            return true;
        }
        false
    }

    pub fn note_folder_picker_requested(&mut self) {
        self.note("Choose a folder for new recordings…".to_owned());
    }

    fn choose_folder_path(&mut self, path: PathBuf) {
        match self.apply_command(SettingsCommand::SetOutputDir(path)) {
            Ok(_) => {}
            Err(SettingsCommandError::Save(error)) => {
                self.status = SettingsStatus::Info(format!(
                    "Folder changed, but settings couldn't be saved: {error}. Check the settings folder, then try again."
                ));
            }
            Err(error) => self.note(error.to_string()),
        }
    }

    pub fn complete_folder_picker(&mut self, result: Result<Option<PathBuf>, FileDialogError>) {
        match result {
            Ok(Some(path)) => self.choose_folder_path(path),
            Ok(None) => self.note("No folder chosen.".to_owned()),
            Err(_) => self.note("Couldn't open the folder picker. Try again.".to_owned()),
        }
    }

    pub fn choose_output_folder(&mut self, path: PathBuf) {
        self.choose_folder_path(path);
    }

    pub fn apply_theme(&mut self, theme: ThemeMode) -> bool {
        self.apply_or_note(SettingsCommand::SetTheme(theme))
    }

    pub fn update_default_source(&mut self, source: DefaultSource) {
        self.apply_or_note(SettingsCommand::SetDefaultSource(source));
    }

    pub fn update_window_size(&mut self, size: WindowSize) {
        self.apply_or_note(SettingsCommand::SetWindowSize(size));
    }

    pub fn update_default_centre_view(&mut self, view: CentreView) {
        self.apply_or_note(SettingsCommand::SetDefaultCentreView(view));
    }

    pub fn toggle_fit(&mut self) {
        let next = !self.preferences.fit_to_window();
        self.apply_or_note(SettingsCommand::SetFitToWindow(next));
    }

    pub fn update_developer_mode(&mut self, enabled: bool) {
        self.apply_or_note(SettingsCommand::SetDeveloperMode(enabled));
    }

    pub fn update_voice_commands(&mut self, enabled: bool) {
        self.apply_or_note(SettingsCommand::SetVoiceCommands(enabled));
    }

    pub fn bench_input(&self, field: BenchNumericField) -> &TextEdit {
        self.bench_inputs.edit(field)
    }

    pub fn bench_input_mut(&mut self, field: BenchNumericField) -> &mut TextEdit {
        self.bench_inputs.edit_mut(field)
    }

    pub fn bench_input_error(&self, field: BenchNumericField) -> Option<&str> {
        self.bench_inputs.state(field).error.as_deref()
    }

    fn bench_input_text(&self, field: BenchNumericField) -> &str {
        self.bench_inputs.edit(field).text.as_str()
    }

    fn set_bench_error(&mut self, field: BenchNumericField, error: Option<String>) {
        self.bench_inputs.state_mut(field).error = error;
    }

    pub fn sync_bench_inputs_from_preset(&mut self, preset: BenchPreset) {
        self.bench_inputs.sync_from_preset(&preset);
    }

    fn clear_bench_read_only_errors(&mut self, waveform: WaveformFunction) {
        for field in BenchNumericField::ALL {
            if field.is_read_only(waveform) {
                self.set_bench_error(field, None);
            }
        }
    }

    pub fn update_bench_waveform(&mut self, waveform: WaveformFunction) {
        let mut candidate = self.preferences.bench_preset;
        let mut adjusted_values = false;
        candidate.wavegen.waveform = waveform;
        if waveform.uses_frequency_and_amplitude() {
            if !candidate.wavegen.frequency_hz.is_finite()
                || candidate.wavegen.frequency_hz < MIN_WAVEGEN_FREQUENCY_HZ
                || candidate.wavegen.frequency_hz > MAX_WAVEGEN_FREQUENCY_HZ
            {
                candidate.wavegen.frequency_hz = DEFAULT_WAVEGEN_FREQUENCY_HZ;
                adjusted_values = true;
            }
            if !candidate.wavegen.amplitude_vpp.is_finite()
                || candidate.wavegen.amplitude_vpp < MIN_WAVEGEN_VPP_INTO_50OHM
            {
                candidate.wavegen.amplitude_vpp = DEFAULT_WAVEGEN_AMPLITUDE_VPP;
                adjusted_values = true;
            }
        }
        if let Err(error) = candidate.validate() {
            self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
            self.note(error);
            return;
        }
        match self.apply_command(SettingsCommand::SetBenchPreset(candidate)) {
            Ok(_) | Err(SettingsCommandError::Save(_)) => {
                if adjusted_values {
                    self.sync_bench_inputs_from_preset(candidate);
                } else {
                    self.clear_bench_read_only_errors(waveform);
                }
                self.bench_preset_notice = BenchPresetNotice::None;
            }
            Err(error) => {
                let message = error.to_string();
                self.bench_preset_notice = BenchPresetNotice::Error(message.clone());
                self.note(message);
            }
        }
    }

    pub fn set_bench_wavegen_sync(&mut self, enabled: bool) {
        let mut candidate = self.preferences.bench_preset;
        candidate.wavegen.sync = enabled;
        match self.apply_command(SettingsCommand::SetBenchPreset(candidate)) {
            Ok(_) | Err(SettingsCommandError::Save(_)) => {
                self.bench_preset_notice = BenchPresetNotice::None;
            }
            Err(error) => {
                let message = error.to_string();
                self.bench_preset_notice = BenchPresetNotice::Error(message.clone());
                self.note(message);
            }
        }
    }

    pub fn apply_bench_preset_inputs(&mut self) {
        let saved = self.preferences.bench_preset;
        let waveform = saved.wavegen.waveform;
        for field in BenchNumericField::ALL {
            self.set_bench_error(field, None);
        }
        let mut values = BenchNumericValues::from_preset(&saved);
        let mut first_error: Option<String> = None;
        for field in BenchNumericField::ALL {
            if field.is_read_only(waveform) {
                values.set(field, field.value_from(&saved));
                continue;
            }
            let text = self.bench_input_text(field).to_owned();
            match parse_bench_input_f64(field, &text) {
                Ok(value) => values.set(field, value),
                Err(error) => {
                    self.set_bench_error(field, Some(error.clone()));
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        if let Some(error) = first_error {
            self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
            self.note(error);
            return;
        }
        let candidate = BenchPreset {
            wavegen: WavegenPreset {
                waveform,
                frequency_hz: values.frequency_hz,
                amplitude_vpp: values.amplitude_vpp,
                offset_v: values.offset_v,
                phase_deg: values.phase_deg,
                sync: saved.wavegen.sync,
            },
            scope: ScopePreset {
                ch4_scale_v_per_div: values.ch4_scale_v_per_div,
                timebase_scale_s_per_div: values.timebase_scale_s_per_div,
            },
        };
        if let Err(error) = candidate.validate() {
            for field in invalid_bench_fields(&candidate) {
                if !field.is_read_only(waveform) {
                    self.set_bench_error(field, Some(error.clone()));
                }
            }
            self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
            self.note(error);
            return;
        }
        match self.apply_command(SettingsCommand::SetBenchPreset(candidate)) {
            Ok(_) | Err(SettingsCommandError::Save(_)) => {
                self.sync_bench_inputs_from_preset(candidate);
                self.bench_preset_notice = BenchPresetNotice::Info(format!(
                    "Bench preset applied. Wavegen {}. Scope {}.",
                    candidate.wavegen.summary(),
                    candidate.scope.summary()
                ));
            }
            Err(error) => {
                let message = error.to_string();
                self.bench_preset_notice = BenchPresetNotice::Error(message.clone());
                self.note(message);
            }
        }
    }

    pub fn revert_bench_preset_inputs(&mut self) {
        let saved = self.preferences.bench_preset;
        self.sync_bench_inputs_from_preset(saved);
        self.bench_preset_notice =
            BenchPresetNotice::Info("Bench preset edits cancelled.".to_owned());
    }

    pub fn reset_bench_preset(&mut self) {
        let default_preset = BenchPreset::default();
        match self.apply_command(SettingsCommand::SetBenchPreset(default_preset)) {
            Ok(_) | Err(SettingsCommandError::Save(_)) => {
                self.sync_bench_inputs_from_preset(default_preset);
                self.bench_preset_notice =
                    BenchPresetNotice::Info("Bench preset reset to defaults.".to_owned());
            }
            Err(error) => {
                let message = error.to_string();
                self.bench_preset_notice = BenchPresetNotice::Error(message.clone());
                self.note(message);
            }
        }
    }

    pub fn needle_min_input(&self) -> &TextEdit {
        &self.needle_inputs.min
    }

    pub fn needle_max_input(&self) -> &TextEdit {
        &self.needle_inputs.max
    }

    pub fn needle_min_input_mut(&mut self) -> &mut TextEdit {
        &mut self.needle_inputs.min
    }

    pub fn needle_max_input_mut(&mut self) -> &mut TextEdit {
        &mut self.needle_inputs.max
    }

    pub fn needle_min_error(&self) -> Option<&str> {
        self.needle_inputs.min_error.as_deref()
    }

    pub fn needle_max_error(&self) -> Option<&str> {
        self.needle_inputs.max_error.as_deref()
    }

    pub fn apply_needle_soft_limit_inputs(&mut self) {
        self.needle_inputs.min_error = None;
        self.needle_inputs.max_error = None;
        let min_text = self.needle_inputs.min.text.clone();
        let max_text = self.needle_inputs.max.text.clone();
        let mut first_error: Option<String> = None;
        let min_value = match parse_needle_soft_limit("Needle soft limit minimum", &min_text) {
            Ok(value) => Some(value),
            Err(error) => {
                self.needle_inputs.min_error = Some(error.clone());
                first_error = Some(error);
                None
            }
        };
        let max_value = match parse_needle_soft_limit("Needle soft limit maximum", &max_text) {
            Ok(value) => Some(value),
            Err(error) => {
                self.needle_inputs.max_error = Some(error.clone());
                if first_error.is_none() {
                    first_error = Some(error);
                }
                None
            }
        };
        if let Some(message) = first_error {
            self.needle_notice = BenchPresetNotice::Error(message.clone());
            self.note(message);
            return;
        }
        let (Some(min_mm), Some(max_mm)) = (min_value, max_value) else {
            return;
        };
        let limits = NeedleSoftLimits { min_mm, max_mm };
        if let Err(error) = limits.validate() {
            let message = error.to_string();
            match error {
                NeedleCalibrationError::SoftLimitsMustBracketZero => {
                    if min_mm >= 0.0 {
                        self.needle_inputs.min_error = Some(message.clone());
                    } else {
                        self.needle_inputs.max_error = Some(message.clone());
                    }
                }
                NeedleCalibrationError::SoftLimitsMinimumNotLessThanMaximum => {
                    if min_mm >= 0.0 || max_mm <= 0.0 {
                        self.needle_inputs.min_error = Some(message.clone());
                    } else {
                        self.needle_inputs.max_error = Some(message.clone());
                    }
                }
                _ => {
                    self.needle_inputs.min_error = Some(message.clone());
                    self.needle_inputs.max_error = Some(message.clone());
                }
            }
            self.needle_notice = BenchPresetNotice::Error(message.clone());
            self.note(message);
            return;
        }
        match self.apply_command(SettingsCommand::SetNeedleSoftLimits(limits)) {
            Ok(_) | Err(SettingsCommandError::Save(_)) => {
                self.needle_inputs.sync_from_limits(limits);
                self.needle_notice =
                    BenchPresetNotice::Info("Needle soft limits saved.".to_owned());
            }
            Err(error) => {
                let message = error.to_string();
                self.needle_notice = BenchPresetNotice::Error(message.clone());
                self.note(message);
            }
        }
    }

    pub fn revert_needle_soft_limit_inputs(&mut self) {
        self.needle_inputs
            .sync_from_limits(self.preferences.needle_soft_limits);
        self.needle_notice =
            BenchPresetNotice::Info("Needle soft limit edits cancelled.".to_owned());
    }

    pub fn clear_needle_calibration(&mut self) {
        self.apply_or_note(SettingsCommand::SetNeedleCalibration(
            CalibrationChange::Clear,
        ));
    }
}

fn parse_needle_soft_limit(label: &str, raw: &str) -> Result<f64, String> {
    let trimmed = raw.trim();
    let parsed: f64 = match trimmed.parse() {
        Ok(parsed) => parsed,
        Err(error) => return Err(format!("{label} must be a finite number: {error}")),
    };
    if !parsed.is_finite() {
        return Err(format!("{label} must be a finite number."));
    }
    Ok(parsed)
}

fn rune_shortcut_binding(event: &KeyEvent) -> Option<String> {
    let key = match &event.key {
        Key::Modifier { .. } => return None,
        Key::Text(text) => {
            if text == " " {
                "space".to_owned()
            } else {
                let mut chars = text.chars();
                match (chars.next(), chars.next()) {
                    (Some(character), None) => character.to_ascii_lowercase().to_string(),
                    _ => text.to_ascii_lowercase(),
                }
            }
        }
        Key::Enter => "enter".to_owned(),
        Key::Backspace => "backspace".to_owned(),
        Key::Delete => "delete".to_owned(),
        Key::Left => "left".to_owned(),
        Key::Right => "right".to_owned(),
        Key::Up => "up".to_owned(),
        Key::Down => "down".to_owned(),
        Key::Home => "home".to_owned(),
        Key::End => "end".to_owned(),
        Key::PageUp => "pageup".to_owned(),
        Key::PageDown => "pagedown".to_owned(),
        Key::Insert => "insert".to_owned(),
        Key::Escape => "escape".to_owned(),
        Key::Tab => "tab".to_owned(),
        Key::Command(character) => character.to_ascii_lowercase().to_string(),
        Key::Function(number) => format!("f{number}"),
        _ => "unsupported".to_owned(),
    };
    let modifiers = KeyModifiers {
        control: event.mods.ctrl,
        alt: event.mods.alt,
        shift: event.mods.shift,
        platform: event.mods.cmd || event.mods.logo,
        function: false,
    };
    Some(ShortcutKey::new(&key, modifiers).config_binding())
}
