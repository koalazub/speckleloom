mod bench;
mod model;
mod status;
mod store;

#[cfg(test)]
use std::{fs, io, sync::atomic::Ordering};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use gpui::{Entity, PathPromptOptions, WindowAppearance};
#[cfg(test)]
use native_instruments::BenchInstrumentTargets;
use native_instruments::{
    BenchPreset, DEFAULT_WAVEGEN_AMPLITUDE_VPP, DEFAULT_WAVEGEN_FREQUENCY_HZ,
    MAX_WAVEGEN_FREQUENCY_HZ, MIN_WAVEGEN_FREQUENCY_HZ, MIN_WAVEGEN_VPP_INTO_50OHM, ScopePreset,
    WaveformFunction, WavegenPreset, format_scpi_number,
};

use crate::context_text_input::{ContextTextInput, ContextTextInputEvent};
use crate::playback_shortcuts::{
    PLAYBACK_ACTIONS, PlaybackAction, PlaybackShortcuts, binding_label, is_modifier_key,
    keystroke_binding,
};

pub(crate) use bench::{
    BenchNumericField, BenchPresetNotice, BenchToggle, invalid_bench_fields, parse_bench_input_f64,
};
pub(crate) use model::{
    CentreView, DEFAULT_ACCUMULATION_MS, DefaultSource, Settings, SettingsChanges, SettingsCommand,
    SettingsGroup, SettingsValidationError, ThemeMode, WindowSize, preferences_revision,
};
#[cfg(test)]
pub(crate) use model::{MAX_ACCUMULATION_MS, SettingsLoadError};
pub(crate) use status::SettingsStatus;
#[cfg(test)]
pub(crate) use status::SettingsTransitionError;
use store::SettingsStore;

impl ThemeMode {
    pub(crate) fn appearance(self) -> Option<WindowAppearance> {
        match self {
            Self::Dark => Some(WindowAppearance::Dark),
            Self::Light => Some(WindowAppearance::Light),
            Self::System => None,
        }
    }
}

impl BenchNumericField {
    fn tint(self, p: crate::ui_design::Palette) -> u32 {
        match self {
            Self::FrequencyHz => p.accent,
            Self::AmplitudeVpp | Self::OffsetV => p.warning,
            Self::PhaseDeg => p.secondary,
            Self::Ch4ScaleVPerDiv | Self::TimebaseScaleSPerDiv => p.success,
        }
    }
}

use gpui::{
    Context, Div, FontWeight, IntoElement, Render, Role, ScrollHandle, Stateful, Window, div,
    prelude::*, rems, rgb,
};

use crate::design_controls::{
    ActionButtonSpec, ActionEmphasis, AlertState, PopupMenuItemSpec, action_button, alert,
    group_card, helper_text, keycap, labelled_row, popup_menu, popup_menu_button, popup_menu_item,
    row_divider, segmented_choice, segmented_control, toggle_switch,
};

enum ShortcutCapture {
    Idle,
    Listening(PlaybackAction),
    Notice(String),
}

impl ShortcutCapture {
    fn listening_action(&self) -> Option<PlaybackAction> {
        match self {
            Self::Listening(action) => Some(*action),
            Self::Idle | Self::Notice(_) => None,
        }
    }

    fn is_listening_for(&self, action: PlaybackAction) -> bool {
        matches!(self, Self::Listening(current) if *current == action)
    }

    fn message(&self) -> Option<String> {
        match self {
            Self::Idle => None,
            Self::Listening(action) => {
                Some(format!("Press keys for {}. Esc cancels.", action.label()))
            }
            Self::Notice(message) => Some(message.clone()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsPopup {
    None,
    WindowSize,
    Accumulation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsKey {
    Escape,
    Tab { shift: bool },
    Other,
}

impl SettingsKey {
    fn from_keystroke(keystroke: &gpui::Keystroke) -> Self {
        match keystroke.key.as_str() {
            "escape" => Self::Escape,
            "tab" => Self::Tab {
                shift: keystroke.modifiers.shift,
            },
            _ => Self::Other,
        }
    }
}

enum RecoveryNotice {
    None,
    Present {
        backup_path: PathBuf,
        warning: String,
        details_expanded: bool,
    },
}

impl RecoveryNotice {
    fn from_recovery(recovery: Option<(PathBuf, String)>) -> Self {
        match recovery {
            Some((backup_path, warning)) => Self::Present {
                backup_path,
                warning,
                details_expanded: false,
            },
            None => Self::None,
        }
    }

    fn has_warning(&self) -> bool {
        matches!(self, Self::Present { .. })
    }

    fn backup_path(&self) -> Option<&PathBuf> {
        match self {
            Self::Present { backup_path, .. } => Some(backup_path),
            Self::None => None,
        }
    }

    fn warning(&self) -> Option<&str> {
        match self {
            Self::Present { warning, .. } => Some(warning),
            Self::None => None,
        }
    }

    fn details_expanded(&self) -> bool {
        matches!(
            self,
            Self::Present {
                details_expanded: true,
                ..
            }
        )
    }

    fn toggle_details(&mut self) {
        if let Self::Present {
            details_expanded, ..
        } = self
        {
            *details_expanded = !*details_expanded;
        }
    }

    fn clear(&mut self) {
        *self = Self::None;
    }
}

struct BenchInputs {
    frequency_hz: (Entity<ContextTextInput>, gpui::Subscription),
    amplitude_vpp: (Entity<ContextTextInput>, gpui::Subscription),
    offset_v: (Entity<ContextTextInput>, gpui::Subscription),
    phase_deg: (Entity<ContextTextInput>, gpui::Subscription),
    ch4_scale_v_per_div: (Entity<ContextTextInput>, gpui::Subscription),
    timebase_scale_s_per_div: (Entity<ContextTextInput>, gpui::Subscription),
}

impl BenchInputs {
    fn input(&self, field: BenchNumericField) -> &Entity<ContextTextInput> {
        match field {
            BenchNumericField::FrequencyHz => &self.frequency_hz.0,
            BenchNumericField::AmplitudeVpp => &self.amplitude_vpp.0,
            BenchNumericField::OffsetV => &self.offset_v.0,
            BenchNumericField::PhaseDeg => &self.phase_deg.0,
            BenchNumericField::Ch4ScaleVPerDiv => &self.ch4_scale_v_per_div.0,
            BenchNumericField::TimebaseScaleSPerDiv => &self.timebase_scale_s_per_div.0,
        }
    }

    fn replace(
        &mut self,
        field: BenchNumericField,
        input: Entity<ContextTextInput>,
        subscription: gpui::Subscription,
    ) {
        match field {
            BenchNumericField::FrequencyHz => self.frequency_hz = (input, subscription),
            BenchNumericField::AmplitudeVpp => self.amplitude_vpp = (input, subscription),
            BenchNumericField::OffsetV => self.offset_v = (input, subscription),
            BenchNumericField::PhaseDeg => self.phase_deg = (input, subscription),
            BenchNumericField::Ch4ScaleVPerDiv => self.ch4_scale_v_per_div = (input, subscription),
            BenchNumericField::TimebaseScaleSPerDiv => {
                self.timebase_scale_s_per_div = (input, subscription)
            }
        }
    }
}

pub(crate) struct SettingsWindow {
    store: SettingsStore,
    snapshot: Settings,
    snapshot_revision: u64,
    recovery: RecoveryNotice,
    status: SettingsStatus,
    operation_generation: u64,
    focus_handle: gpui::FocusHandle,
    highlighted_group: Option<SettingsGroup>,
    scroll_handle: ScrollHandle,
    shortcut_capture: ShortcutCapture,
    open_popup: SettingsPopup,
    bench_inputs: BenchInputs,
    bench_preset_notice: BenchPresetNotice,
    _subscriptions: Vec<gpui::Subscription>,
}

pub(crate) struct SettingsChanged {
    pub(crate) bench_changed: bool,
}

impl gpui::EventEmitter<SettingsChanged> for SettingsWindow {}

impl SettingsWindow {
    pub(crate) fn new(
        shared: Arc<Mutex<Settings>>,
        recovery: Option<(PathBuf, String)>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        Self::new_with_path(shared, recovery, Settings::file_path(), window, cx)
    }

    pub(crate) fn new_with_path(
        shared: Arc<Mutex<Settings>>,
        recovery: Option<(PathBuf, String)>,
        file_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        window.set_rem_size(crate::ui_design::rem_size_for_width(f32::from(
            window.viewport_size().width,
        )));
        let appearance = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        let bounds = cx.observe_window_bounds(window, |_, window, cx| {
            window.set_rem_size(crate::ui_design::rem_size_for_width(f32::from(
                window.viewport_size().width,
            )));
            cx.notify();
        });
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let store = SettingsStore::new(shared, file_path);
        let (snapshot, snapshot_revision) = match store.snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                eprintln!("Settings snapshot is unavailable while opening the window: {error}");
                (Settings::default(), preferences_revision())
            }
        };
        let initial_preset = snapshot.bench_preset();
        let waveform = initial_preset.wavegen.waveform;
        let entries = BenchNumericField::ALL.map(|field| {
            Self::build_bench_input(field, field.value_from(&initial_preset), waveform, cx)
        });
        let [
            frequency_hz,
            amplitude_vpp,
            offset_v,
            phase_deg,
            ch4_scale_v_per_div,
            timebase_scale_s_per_div,
        ] = entries;
        Self {
            store,
            snapshot,
            snapshot_revision,
            recovery: RecoveryNotice::from_recovery(recovery),
            status: SettingsStatus::Info("Changes save automatically.".into()),
            operation_generation: 0,
            focus_handle,
            highlighted_group: None,
            scroll_handle: ScrollHandle::new(),
            shortcut_capture: ShortcutCapture::Idle,
            open_popup: SettingsPopup::None,
            bench_inputs: BenchInputs {
                frequency_hz,
                amplitude_vpp,
                offset_v,
                phase_deg,
                ch4_scale_v_per_div,
                timebase_scale_s_per_div,
            },
            bench_preset_notice: BenchPresetNotice::None,
            _subscriptions: vec![appearance, bounds],
        }
    }

    fn refresh_snapshot(&mut self) {
        if preferences_revision() == self.snapshot_revision {
            return;
        }
        match self.store.snapshot() {
            Ok((snapshot, revision)) => {
                self.snapshot = snapshot;
                self.snapshot_revision = revision;
            }
            Err(error) => {
                eprintln!("Settings snapshot refresh failed: {error}");
            }
        }
    }

    fn build_bench_input(
        field: BenchNumericField,
        value: f64,
        waveform: WaveformFunction,
        cx: &mut Context<'_, Self>,
    ) -> (Entity<ContextTextInput>, gpui::Subscription) {
        let read_only = field.is_read_only(waveform);
        let input = cx.new(|cx| {
            let mut field_input =
                ContextTextInput::new(field.input_label(), format_scpi_number(value), cx);
            field_input.set_read_only(read_only, cx);
            field_input
        });
        let subscription =
            cx.subscribe(
                &input,
                |this, _, event: &ContextTextInputEvent, cx| match event {
                    ContextTextInputEvent::Submit(_) => this.apply_bench_preset_inputs(cx),
                    ContextTextInputEvent::Cancel => this.revert_bench_preset_inputs(cx),
                },
            );
        (input, subscription)
    }

    fn current_bench_preset(&mut self) -> BenchPreset {
        self.refresh_snapshot();
        self.snapshot.bench_preset()
    }

    fn bench_input(&self, field: BenchNumericField) -> &Entity<ContextTextInput> {
        self.bench_inputs.input(field)
    }

    fn set_bench_input(
        &mut self,
        field: BenchNumericField,
        input: Entity<ContextTextInput>,
        subscription: gpui::Subscription,
    ) {
        self.bench_inputs.replace(field, input, subscription);
    }

    fn update_bench_input_read_only(&self, waveform: WaveformFunction, cx: &mut Context<'_, Self>) {
        for field in BenchNumericField::ALL {
            let read_only = field.is_read_only(waveform);
            self.bench_input(field).update(cx, |input, cx| {
                input.set_read_only(read_only, cx);
                if read_only {
                    input.set_error(None, cx);
                }
            });
        }
    }

    fn sync_bench_inputs_from_preset(&mut self, preset: BenchPreset, cx: &mut Context<'_, Self>) {
        let waveform = preset.wavegen.waveform;
        let mut changed = false;
        for field in BenchNumericField::ALL {
            let value = field.value_from(&preset);
            let expected = format_scpi_number(value);
            let read_only = field.is_read_only(waveform);
            let needs_rebuild = self.bench_input(field).read(cx).text() != expected;
            if needs_rebuild {
                changed = true;
                let (replacement, subscription) =
                    Self::build_bench_input(field, value, waveform, cx);
                self.set_bench_input(field, replacement, subscription);
            } else {
                self.bench_input(field).update(cx, |input, cx| {
                    input.set_read_only(read_only, cx);
                    input.set_error(None, cx);
                });
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn complete_save(&mut self, generation: u64, result: Result<(), String>) {
        if let Ok(status) = self.status.finish_save(generation, result) {
            self.status = status;
        }
    }

    fn complete_recovery(&mut self, generation: u64, result: Result<PathBuf, String>) {
        let Ok(status) = self.status.finish_recovery(generation, result) else {
            return;
        };
        if matches!(status, SettingsStatus::Recovered { .. }) {
            self.recovery.clear();
        }
        self.status = status;
    }

    fn note(&mut self, message: String) {
        if !self.status.is_busy() {
            self.status = SettingsStatus::Info(message);
        }
    }

    pub(crate) fn highlight_group(&mut self, group: SettingsGroup, cx: &mut Context<'_, Self>) {
        self.highlighted_group = Some(group);
        self.note(format!("Showing {} settings.", group.title()));
        let mut index = group.index() + 1;
        if self.recovery.has_warning() {
            index += 1;
        }
        self.scroll_handle.scroll_to_item(index);
        cx.notify();
    }

    fn recover_preferences(&mut self, cx: &mut Context<'_, Self>) {
        let Some(path) = self.recovery.backup_path().map(|path| path.to_path_buf()) else {
            return;
        };
        let generation = self.operation_generation.wrapping_add(1);
        match self.status.begin_recovery(generation) {
            Ok(status) => {
                self.operation_generation = generation;
                self.status = status;
            }
            Err(error) => {
                self.note(error.to_string());
                cx.notify();
                return;
            }
        }
        let store = self.store.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { store.recover(&path) })
                .await;
            if let Err(error) = this.update(cx, |this, cx| {
                this.complete_recovery(generation, result);
                cx.notify();
            }) {
                eprintln!("Settings window could not finish recovery: {error}");
            }
        })
        .detach();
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
                        _,
                    )
            )
        })
    }

    fn finish_apply(
        &mut self,
        generation: u64,
        status: SettingsStatus,
        applied: Result<(Settings, u64), String>,
        bench_changed: bool,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), String> {
        let (candidate, revision) = applied?;
        self.operation_generation = generation;
        self.status = status;
        self.snapshot = candidate.clone();
        self.snapshot_revision = revision;
        cx.set_window_appearance(candidate.theme.appearance());
        cx.emit(SettingsChanged { bench_changed });
        let store = self.store.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { store.save() })
                .await;
            if let Err(error) = this.update(cx, |this, cx| {
                this.complete_save(generation, result);
                cx.notify();
            }) {
                eprintln!("Settings window could not finish saving: {error}");
            }
        })
        .detach();
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    fn apply_commands(
        &mut self,
        commands: &[SettingsCommand],
        cx: &mut Context<'_, Self>,
    ) -> Result<(), String> {
        let generation = self.operation_generation.wrapping_add(1);
        let status = self
            .status
            .begin_save(generation)
            .map_err(|error| error.to_string())?;
        let applied = self.store.apply_commands(commands);
        self.finish_apply(
            generation,
            status,
            applied,
            Self::commands_change_bench(commands),
            cx,
        )
    }

    fn apply_command(
        &mut self,
        command: SettingsCommand,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), String> {
        let generation = self.operation_generation.wrapping_add(1);
        let status = self
            .status
            .begin_save(generation)
            .map_err(|error| error.to_string())?;
        let bench_changed = Self::commands_change_bench(std::slice::from_ref(&command));
        let applied = self.store.apply(command);
        self.finish_apply(generation, status, applied, bench_changed, cx)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn apply(
        &mut self,
        changes: SettingsChanges,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), String> {
        self.apply_commands(&changes.into_commands(), cx)
    }

    fn apply_or_note(&mut self, command: SettingsCommand, cx: &mut Context<'_, Self>) {
        if let Err(error) = self.apply_command(command, cx) {
            self.note(error);
            cx.notify();
        }
    }

    fn validation_message(error: impl ToString) -> String {
        error.to_string()
    }

    fn toggle_popup(&mut self, popup: SettingsPopup, cx: &mut Context<'_, Self>) {
        self.open_popup = if self.open_popup == popup {
            SettingsPopup::None
        } else {
            popup
        };
        cx.notify();
    }

    fn update_default_centre_view(&mut self, view: CentreView, cx: &mut Context<'_, Self>) {
        self.apply_or_note(SettingsCommand::SetDefaultCentreView(view), cx);
    }

    fn toggle_fit(&mut self, cx: &mut Context<'_, Self>) {
        self.refresh_snapshot();
        self.apply_or_note(
            SettingsCommand::SetFitToWindow(!self.snapshot.fit_to_window),
            cx,
        );
    }

    fn update_default_source(&mut self, source: DefaultSource, cx: &mut Context<'_, Self>) {
        self.apply_or_note(SettingsCommand::SetDefaultSource(source), cx);
    }

    fn update_window_size(&mut self, size: WindowSize, cx: &mut Context<'_, Self>) {
        self.apply_or_note(SettingsCommand::SetWindowSize(size), cx);
    }

    fn update_theme(&mut self, theme: ThemeMode, cx: &mut Context<'_, Self>) {
        self.apply_or_note(SettingsCommand::SetTheme(theme), cx);
    }

    fn update_bench_toggle(
        &mut self,
        toggle: BenchToggle,
        enabled: bool,
        cx: &mut Context<'_, Self>,
    ) {
        self.apply_or_note(toggle.command(enabled), cx);
    }

    fn update_bench_waveform(&mut self, waveform: WaveformFunction, cx: &mut Context<'_, Self>) {
        let mut candidate = self.current_bench_preset();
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
            let error = Self::validation_message(error);
            self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
            self.note(error);
            cx.notify();
            return;
        }
        match self.apply_command(SettingsCommand::SetBenchPreset(candidate), cx) {
            Ok(()) => {
                if adjusted_values {
                    self.sync_bench_inputs_from_preset(candidate, cx);
                } else {
                    self.update_bench_input_read_only(waveform, cx);
                }
                self.bench_preset_notice = BenchPresetNotice::None;
                cx.notify();
            }
            Err(error) => {
                self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
                self.note(error);
                cx.notify();
            }
        }
    }

    fn update_bench_wavegen_sync(&mut self, enabled: bool, cx: &mut Context<'_, Self>) {
        let mut candidate = self.current_bench_preset();
        candidate.wavegen.sync = enabled;
        match self.apply_command(SettingsCommand::SetBenchPreset(candidate), cx) {
            Ok(()) => {
                self.bench_preset_notice = BenchPresetNotice::None;
                cx.notify();
            }
            Err(error) => {
                self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
                self.note(error);
                cx.notify();
            }
        }
    }

    fn apply_bench_preset_inputs(&mut self, cx: &mut Context<'_, Self>) {
        let saved = self.current_bench_preset();
        let waveform = saved.wavegen.waveform;
        for field in BenchNumericField::ALL {
            self.bench_input(field).update(cx, |input, cx| {
                input.set_error(None, cx);
            });
        }
        let mut parsed = [0.0; 6];
        let mut first_error: Option<String> = None;
        for field in BenchNumericField::ALL {
            let value = if field.is_read_only(waveform) {
                Ok(field.value_from(&saved))
            } else {
                let text = self.bench_input(field).read(cx).text().to_owned();
                match parse_bench_input_f64(field, &text) {
                    Ok(value) => Ok(value),
                    Err(error) => {
                        self.bench_input(field).update(cx, |input, cx| {
                            input.set_error(Some(error.clone()), cx);
                        });
                        if first_error.is_none() {
                            first_error = Some(error.clone());
                        }
                        Err(error)
                    }
                }
            };
            if let Ok(value) = value {
                if let Some(slot) = parsed.get_mut(field.index()) {
                    *slot = value;
                } else if first_error.is_none() {
                    first_error = Some(format!("Invalid bench field index for {field:?}."));
                }
            }
        }
        if let Some(error) = first_error {
            self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
            self.note(error);
            cx.notify();
            return;
        }
        let [
            frequency_hz,
            amplitude_vpp,
            offset_v,
            phase_deg,
            ch4_scale_v_per_div,
            timebase_scale_s_per_div,
        ] = parsed;
        let candidate = BenchPreset {
            wavegen: WavegenPreset {
                waveform,
                frequency_hz,
                amplitude_vpp,
                offset_v,
                phase_deg,
                sync: saved.wavegen.sync,
            },
            scope: ScopePreset {
                ch4_scale_v_per_div,
                timebase_scale_s_per_div,
            },
        };
        if let Err(error) = candidate.validate() {
            let error = Self::validation_message(error);
            for field in invalid_bench_fields(&candidate) {
                if !field.is_read_only(waveform) {
                    self.bench_input(field).update(cx, |input, cx| {
                        input.set_error(Some(error.clone()), cx);
                    });
                }
            }
            self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
            self.note(error);
            cx.notify();
            return;
        }
        match self.apply_command(SettingsCommand::SetBenchPreset(candidate), cx) {
            Ok(()) => {
                self.sync_bench_inputs_from_preset(candidate, cx);
                self.bench_preset_notice = BenchPresetNotice::Info(format!(
                    "Bench preset applied. Wavegen {}. Scope {}.",
                    candidate.wavegen.summary(),
                    candidate.scope.summary()
                ));
                cx.notify();
            }
            Err(error) => {
                self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
                self.note(error);
                cx.notify();
            }
        }
    }

    fn revert_bench_preset_inputs(&mut self, cx: &mut Context<'_, Self>) {
        let saved = self.current_bench_preset();
        self.sync_bench_inputs_from_preset(saved, cx);
        self.bench_preset_notice = BenchPresetNotice::Info("Bench preset edits cancelled.".into());
        cx.notify();
    }

    fn reset_bench_preset(&mut self, cx: &mut Context<'_, Self>) {
        let default_preset = BenchPreset::default();
        match self.apply_command(SettingsCommand::SetBenchPreset(default_preset), cx) {
            Ok(()) => {
                self.sync_bench_inputs_from_preset(default_preset, cx);
                self.bench_preset_notice =
                    BenchPresetNotice::Info("Bench preset reset to defaults.".into());
                cx.notify();
            }
            Err(error) => {
                self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
                self.note(error);
                cx.notify();
            }
        }
    }

    fn update_developer_mode(&mut self, enabled: bool, cx: &mut Context<'_, Self>) {
        self.apply_or_note(SettingsCommand::SetDeveloperMode(enabled), cx);
    }

    fn update_playback_shortcuts(
        &mut self,
        shortcuts: PlaybackShortcuts,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        match self.apply_command(SettingsCommand::SetPlaybackShortcuts(shortcuts), cx) {
            Ok(()) => true,
            Err(error) => {
                self.shortcut_capture = ShortcutCapture::Notice(error);
                cx.notify();
                false
            }
        }
    }

    fn begin_shortcut_capture(
        &mut self,
        action: PlaybackAction,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.shortcut_capture = ShortcutCapture::Listening(action);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn capture_shortcut(&mut self, event: &gpui::KeyDownEvent, cx: &mut Context<'_, Self>) -> bool {
        let Some(action) = self.shortcut_capture.listening_action() else {
            return false;
        };
        if event.is_held {
            return true;
        }
        if event.keystroke.key == "escape" {
            self.shortcut_capture = ShortcutCapture::Notice("Shortcut change cancelled.".into());
            cx.notify();
            return true;
        }
        if is_modifier_key(&event.keystroke.key) {
            return true;
        }
        self.refresh_snapshot();
        let mut candidate = self.snapshot.playback_shortcuts.clone();
        let binding = keystroke_binding(&event.keystroke);
        match candidate.replace(action, &binding) {
            Ok(()) => {
                self.shortcut_capture = ShortcutCapture::Idle;
                if self.update_playback_shortcuts(candidate, cx) {
                    self.shortcut_capture = ShortcutCapture::Notice(format!(
                        "{} is now {}.",
                        action.label(),
                        binding_label(&binding)
                    ));
                }
            }
            Err(error) => {
                self.shortcut_capture = ShortcutCapture::Notice(error.to_string());
            }
        }
        cx.notify();
        true
    }

    fn choose_folder(&mut self, cx: &mut Context<'_, Self>) {
        self.note("Choose a folder for new recordings…".into());
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose recording destination".into()),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let selection = selected.await;
            if let Err(error) = this.update(cx, |this, cx| match selection {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    if let Some(path) = paths.first() {
                        if let Err(error) =
                            this.apply_command(SettingsCommand::SetOutputDir(path.clone()), cx)
                        {
                            this.note(format!(
                                "Folder changed, but settings couldn't be saved: {error}. Check the settings folder, then try again."
                            ));
                        }
                    } else {
                        this.note("Choose one folder.".into());
                    }
                }
                Ok(Ok(None)) => this.note("No folder chosen.".into()),
                Ok(Err(_)) => this.note("Couldn't open the folder picker. Try again.".into()),
                Err(_) => this.note("The folder picker closed. Try again.".into()),
                _ => this.note("Choose one folder.".into()),
            }) {
                eprintln!("Settings window could not record the folder selection: {error}");
            }
        })
        .detach();
    }
}

fn recovery_details_label(expanded: bool) -> &'static str {
    if expanded {
        "Hide Error Details"
    } else {
        "Show Error Details"
    }
}

const FOLDER_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-folder",
    label: "Change…",
    description: "Choose the folder for new recordings.",
    emphasis: ActionEmphasis::Secondary,
};
const COPY_PATH_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-copy-destination",
    label: "Copy Path",
    description: "Copy the recording folder path.",
    emphasis: ActionEmphasis::Secondary,
};
const RECOVER_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-recover-preferences",
    label: "Back Up and Reset",
    description: "Back up the damaged file and reset.",
    emphasis: ActionEmphasis::Primary,
};
const RECOVERY_DETAILS_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-recovery-details-toggle",
    label: "Show Error Details",
    description: "Show the settings file error.",
    emphasis: ActionEmphasis::Secondary,
};
const RESET_SHORTCUTS_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-reset-shortcuts",
    label: "Reset Shortcuts",
    description: "Restore the default playback shortcuts.",
    emphasis: ActionEmphasis::Secondary,
};
const APPLY_BENCH_PRESET_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-apply-bench-preset",
    label: "Apply Bench Preset",
    description: "Save the bench preset.",
    emphasis: ActionEmphasis::Primary,
};
const RESET_BENCH_PRESET_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-reset-bench-preset",
    label: "Reset to Bench Default",
    description: "Restore the bench default preset.",
    emphasis: ActionEmphasis::Secondary,
};

const WAVEFORM_FUNCTION_CHOICES: [(WaveformFunction, &str); 6] = [
    (WaveformFunction::Sine, "bench-wavegen-fn-sine"),
    (WaveformFunction::Square, "bench-wavegen-fn-square"),
    (WaveformFunction::Ramp, "bench-wavegen-fn-ramp"),
    (WaveformFunction::Pulse, "bench-wavegen-fn-pulse"),
    (WaveformFunction::Noise, "bench-wavegen-fn-noise"),
    (WaveformFunction::Dc, "bench-wavegen-fn-dc"),
];

fn waveform_function_description(waveform: WaveformFunction) -> &'static str {
    match waveform {
        WaveformFunction::Sine => "Smooth periodic waveform.",
        WaveformFunction::Square => "Two-level rectangular waveform.",
        WaveformFunction::Ramp => "Linearly rising waveform.",
        WaveformFunction::Pulse => "Narrow pulse waveform.",
        WaveformFunction::Noise => "Gaussian random noise.",
        WaveformFunction::Dc => "Constant DC offset.",
    }
}

const ACCUMULATION_CHOICES: [(u32, &str); 7] = [
    (1, "accum-1"),
    (2, "accum-2"),
    (5, "accum-5"),
    (10, "accum-10"),
    (20, "accum-20"),
    (50, "accum-50"),
    (100, "accum-100"),
];
const DEFAULT_SOURCE_CHOICES: [(DefaultSource, &str); 2] = [
    (DefaultSource::Camera, "default-source-camera"),
    (DefaultSource::Replay, "default-source-replay"),
];
const WINDOW_SIZE_CHOICES: [(WindowSize, &str); 4] = [
    (WindowSize::MatchDisplay, "window-size-match-display"),
    (WindowSize::Large, "window-size-large"),
    (WindowSize::Medium, "window-size-medium"),
    (WindowSize::Compact, "window-size-compact"),
];
const THEME_CHOICES: [(ThemeMode, &str); 3] = [
    (ThemeMode::Dark, "theme-dark"),
    (ThemeMode::Light, "theme-light"),
    (ThemeMode::System, "theme-system"),
];
const CENTRE_VIEW_CHOICES: [(CentreView, &str); 4] = [
    (CentreView::Events, "default-centre-view-events"),
    (CentreView::Split, "default-centre-view-split"),
    (CentreView::Piezo, "default-centre-view-piezo"),
    (CentreView::Needle, "default-centre-view-needle"),
];

fn accumulation_label(ms: u32) -> String {
    format!("{ms} ms")
}

fn accumulation_description(ms: u32) -> String {
    if ms == DEFAULT_ACCUMULATION_MS {
        format!("{ms} ms of events stay visible (default).")
    } else {
        format!("{ms} ms of events stay visible.")
    }
}

fn accumulation_preset_list() -> String {
    ACCUMULATION_CHOICES
        .iter()
        .map(|(ms, _)| format!("{ms} ms"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn accumulation_notice(accumulation_ms: u32) -> Option<String> {
    if ACCUMULATION_CHOICES
        .iter()
        .any(|(preset, _)| *preset == accumulation_ms)
    {
        return None;
    }
    Some(format!(
        "{accumulation_ms} ms is not a preset. Choose {}.",
        accumulation_preset_list()
    ))
}

fn default_source_description(source: DefaultSource) -> &'static str {
    match source {
        DefaultSource::Camera => "Starts in Camera.",
        DefaultSource::Replay => "Starts in Replay.",
    }
}

fn window_size_description(size: WindowSize) -> String {
    match size.preset_dimensions() {
        Some((width, height)) => format!("Opens at {width:.0} × {height:.0} points."),
        None => "Fills the visible screen.".to_owned(),
    }
}

fn theme_description(theme: ThemeMode) -> &'static str {
    match theme {
        ThemeMode::Dark => "Lowest screen light for capture.",
        ThemeMode::Light => "Bright interface.",
        ThemeMode::System => "Follows the macOS appearance.",
    }
}

fn output_path_accessibility_label(path: &std::path::Path) -> String {
    format!("Recording folder: {}", path.display())
}

fn output_path_description() -> &'static str {
    "Folder for new recordings"
}

fn shortcut_keycaps(
    action: PlaybackAction,
    capturing: bool,
    bindings: &[String],
    p: crate::ui_design::Palette,
    cx: &Context<'_, SettingsWindow>,
) -> Stateful<Div> {
    let id = format!("settings-shortcut-{}", action.config_key());
    let debug_id = id.clone();
    let accessible = format!("Change the {} shortcut", action.label());
    let description = action.description().to_owned();
    div()
        .id(gpui::ElementId::Name(id.into()))
        .debug_selector(move || debug_id.clone())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(accessible)
        .aria_description(description)
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .flex_none()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_1()
        .cursor_pointer()
        .when(capturing, |zone| zone.child(keycap("Press keys…", true, p)))
        .when(!capturing, |zone| {
            zone.children(
                bindings
                    .iter()
                    .map(|binding| keycap(binding_label(binding), false, p)),
            )
        })
        .on_click(
            cx.listener(move |this, _, window, cx| this.begin_shortcut_capture(action, window, cx)),
        )
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.refresh_snapshot();
        let p = crate::ui_design::Palette::for_appearance(window.appearance());
        let value = &self.snapshot;
        let recovery_warning = self.recovery.warning().map(str::to_owned);
        let recovery_details_expanded = self.recovery.details_expanded();
        let accumulation_validation = accumulation_notice(value.accumulation_ms);
        let [
            (startup_id, startup_title),
            (recordings_id, recordings_title),
            (preview_id, preview_title),
            (playback_id, playback_title),
            (bench_id, bench_title),
            (developer_id, developer_title),
        ] = SettingsGroup::ALL.map(|group| (group.id(), group.title()));
        let message_is_error = self.status.is_error();
        let fit_selected = value.fit_to_window;
        let developer_selected = value.developer_mode;
        let auto_setup_bench_selected = value.auto_setup_bench;
        let auto_setup_camera_selected = value.auto_setup_camera_connect;
        let auto_setup_calibration_selected = value.auto_setup_hot_pixel_calibration;
        let auto_setup_wavegen_selected = value.auto_setup_wavegen;
        let auto_setup_scope_selected = value.auto_setup_scope;
        let bench_displays_selected = value.darken_bench_displays;
        let bench_preset = value.bench_preset;
        let bench_wavegen_sync_selected = bench_preset.wavegen.sync;
        let bench_notice = self.bench_preset_notice.text().map(str::to_owned);
        let bench_notice_is_error = self.bench_preset_notice.is_error();
        let output_path = value.output_dir.display().to_string();
        let copy_path = output_path.clone();
        let output_path_label = output_path_accessibility_label(&value.output_dir);
        let window_size_helper = window_size_description(value.window_size);
        div()
            .id("settings-root")
            .debug_selector(|| "settings-root".to_owned())
            .role(Role::Application)
            .aria_label("Settings")
            .track_focus(&self.focus_handle.clone())
            .tab_group()
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if this.capture_shortcut(event, cx) {
                    cx.stop_propagation();
                    return;
                }
                match SettingsKey::from_keystroke(&event.keystroke) {
                    SettingsKey::Escape if this.open_popup != SettingsPopup::None => {
                        this.open_popup = SettingsPopup::None;
                        cx.notify();
                        cx.stop_propagation();
                    }
                    SettingsKey::Tab { shift } => {
                        if shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                        cx.stop_propagation();
                    }
                    SettingsKey::Escape | SettingsKey::Other => {}
                }
            }))
            .size_full()
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .bg(rgb(p.background))
            .text_color(rgb(p.text))
            .font_family(crate::ui_design::SYSTEM_FONT_FAMILY)
            .text_size(rems(crate::ui_design::BODY_TEXT_REM))
            .line_height(rems(crate::ui_design::BODY_LINE_HEIGHT_REM))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .child(
                div().flex().flex_col().gap_1().child(
                    div()
                        .id("settings-title")
                        .role(Role::Heading)
                        .aria_level(1)
                        .aria_label("Settings")
                        .text_size(rems(crate::ui_design::TITLE_TEXT_REM))
                        .line_height(rems(crate::ui_design::TITLE_LINE_HEIGHT_REM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Settings"),
                ),
            )
            .when_some(recovery_warning, |root, warning| {
                let mut body = Vec::new();
                if recovery_details_expanded {
                    body.push(
                        crate::design_controls::nested_y_scroll(
                            div()
                                .id("settings-recovery-details")
                                .debug_selector(|| "settings-recovery-details".to_owned())
                                .role(Role::Label)
                                .w_full()
                                .min_w_0()
                                .max_h(rems(crate::ui_design::RECOVERY_DETAILS_MAX_HEIGHT_REM))
                                .font_family(crate::ui_design::METRIC_FONT_FAMILY)
                                .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary))
                                .child(warning),
                        )
                        .into_any_element(),
                    );
                }
                let actions = vec![
                    action_button(
                        RECOVER_ACTION,
                        p,
                        |this, cx| this.recover_preferences(cx),
                        cx,
                    )
                    .into_any_element(),
                    action_button(
                        ActionButtonSpec {
                            label: recovery_details_label(recovery_details_expanded),
                            description: if recovery_details_expanded {
                                "Hide the settings file error."
                            } else {
                                "Show the settings file error."
                            },
                            ..RECOVERY_DETAILS_ACTION
                        },
                        p,
                        |this, cx| {
                            this.recovery.toggle_details();
                            cx.notify();
                        },
                        cx,
                    )
                    .aria_expanded(recovery_details_expanded)
                    .into_any_element(),
                ];
                root.child(alert(
                    "settings-recovery-banner",
                    AlertState::warning(
                        "Settings need attention",
                        "Back up and reset to replace the damaged file.",
                    ),
                    p,
                    body,
                    actions,
                ))
            })
            .child(
                group_card(startup_id, startup_title, "◎", p.accent, p)
                    .when(
                        self.highlighted_group == Some(SettingsGroup::Startup),
                        |card| card.border_color(rgb(p.accent)),
                    )
                    .child(labelled_row(
                        "▶",
                        p.accent,
                        "Startup source",
                        Some(default_source_description(value.default_source).to_owned()),
                        p,
                        segmented_control(
                            "settings-default-source-group",
                            "Startup source",
                            p,
                            DEFAULT_SOURCE_CHOICES
                                .into_iter()
                                .map(|(source, id)| {
                                    segmented_choice(
                                        id,
                                        source.label().to_owned(),
                                        default_source_description(source).to_owned(),
                                        p,
                                        value.default_source == source,
                                        move |this, cx| this.update_default_source(source, cx),
                                        &*cx,
                                    )
                                })
                                .collect(),
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "▢",
                        p.warning,
                        "Window size on launch",
                        Some(window_size_description(value.window_size)),
                        p,
                        popup_menu_button(
                            "window-size-menu",
                            value.window_size.label().to_owned(),
                            window_size_helper,
                            self.open_popup == SettingsPopup::WindowSize,
                            p,
                            |this, cx| this.toggle_popup(SettingsPopup::WindowSize, cx),
                            &*cx,
                        ),
                    ))
                    .when(self.open_popup == SettingsPopup::WindowSize, |card| {
                        card.child(popup_menu(
                            "settings-window-size-menu",
                            "Window size on launch",
                            p,
                            WINDOW_SIZE_CHOICES
                                .into_iter()
                                .map(|(size, id)| {
                                    popup_menu_item(
                                        PopupMenuItemSpec {
                                            id,
                                            label: size.label().to_owned(),
                                            detail: match size.preset_dimensions() {
                                                Some((width, height)) => {
                                                    format!("{width:.0} × {height:.0}")
                                                }
                                                None => "Full display".to_owned(),
                                            },
                                            aria_description: window_size_description(size),
                                            selected: value.window_size == size,
                                        },
                                        p,
                                        move |this, cx| {
                                            this.open_popup = SettingsPopup::None;
                                            this.update_window_size(size, cx);
                                        },
                                        &*cx,
                                    )
                                })
                                .collect(),
                        ))
                    }),
            )
            .child(
                group_card(recordings_id, recordings_title, "▭", p.success, p)
                    .when(
                        self.highlighted_group == Some(SettingsGroup::Recordings),
                        |card| card.border_color(rgb(p.accent)),
                    )
                    .child(labelled_row(
                        "▭",
                        p.success,
                        "Save recordings to",
                        None,
                        p,
                        div()
                            .flex_none()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(action_button(
                                FOLDER_ACTION,
                                p,
                                |this, cx| this.choose_folder(cx),
                                &*cx,
                            ))
                            .child(action_button(
                                COPY_PATH_ACTION,
                                p,
                                move |this, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        copy_path.clone(),
                                    ));
                                    this.note("Path copied.".into());
                                    cx.notify();
                                },
                                &*cx,
                            )),
                    ))
                    .child(
                        div().px_4().pb_4().child(
                            div()
                                .id("settings-output-path")
                                .debug_selector(|| "settings-output-path".to_owned())
                                .role(Role::Label)
                                .aria_label(output_path_label)
                                .aria_description(output_path_description())
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .font_family(crate::ui_design::METRIC_FONT_FAMILY)
                                .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary))
                                .child(output_path),
                        ),
                    ),
            )
            .child(
                group_card(preview_id, preview_title, "◐", p.warning, p)
                    .when(
                        self.highlighted_group == Some(SettingsGroup::Preview),
                        |card| card.border_color(rgb(p.accent)),
                    )
                    .child(labelled_row(
                        "◐",
                        p.warning,
                        "Appearance",
                        Some(theme_description(value.theme).to_owned()),
                        p,
                        segmented_control(
                            "settings-theme-group",
                            "Appearance",
                            p,
                            THEME_CHOICES
                                .into_iter()
                                .map(|(theme, id)| {
                                    segmented_choice(
                                        id,
                                        theme.label().to_owned(),
                                        theme_description(theme).to_owned(),
                                        p,
                                        value.theme == theme,
                                        move |this, cx| this.update_theme(theme, cx),
                                        &*cx,
                                    )
                                })
                                .collect(),
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "◷",
                        p.accent,
                        "Event accumulation",
                        Some(accumulation_description(value.accumulation_ms)),
                        p,
                        popup_menu_button(
                            "accumulation-menu",
                            accumulation_label(value.accumulation_ms),
                            "Show events over a longer window.".to_owned(),
                            self.open_popup == SettingsPopup::Accumulation,
                            p,
                            |this, cx| this.toggle_popup(SettingsPopup::Accumulation, cx),
                            &*cx,
                        ),
                    ))
                    .when(self.open_popup == SettingsPopup::Accumulation, |card| {
                        card.child(popup_menu(
                            "settings-accumulation-menu",
                            "Event accumulation",
                            p,
                            ACCUMULATION_CHOICES
                                .into_iter()
                                .map(|(ms, id)| {
                                    popup_menu_item(
                                        PopupMenuItemSpec {
                                            id,
                                            label: accumulation_label(ms),
                                            detail: if ms == DEFAULT_ACCUMULATION_MS {
                                                "Default".to_owned()
                                            } else {
                                                String::new()
                                            },
                                            aria_description: accumulation_description(ms),
                                            selected: value.accumulation_ms == ms,
                                        },
                                        p,
                                        move |this, cx| {
                                            this.open_popup = SettingsPopup::None;
                                            this.apply_or_note(
                                                SettingsCommand::SetAccumulationMs(ms),
                                                cx,
                                            );
                                        },
                                        &*cx,
                                    )
                                })
                                .collect(),
                        ))
                    })
                    .when_some(accumulation_validation, |card, notice| {
                        card.child(
                            div()
                                .id("settings-accumulation-notice")
                                .debug_selector(|| "settings-accumulation-notice".to_owned())
                                .role(Role::Status)
                                .w_full()
                                .min_w_0()
                                .px_4()
                                .pb_3()
                                .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.warning))
                                .child(notice),
                        )
                    })
                    .child(row_divider(p))
                    .child(labelled_row(
                        "▣",
                        p.success,
                        "Fit preview to window",
                        Some("Keep the whole preview visible".to_owned()),
                        p,
                        toggle_switch(
                            "fit-toggle",
                            "Fit preview to window",
                            "Keep the whole preview visible",
                            p,
                            fit_selected,
                            |this, cx| this.toggle_fit(cx),
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "▦",
                        p.accent,
                        "Default centre view",
                        Some(value.default_centre_view.description().to_owned()),
                        p,
                        segmented_control(
                            "settings-centre-view-group",
                            "Default centre view",
                            p,
                            CENTRE_VIEW_CHOICES
                                .into_iter()
                                .map(|(view, id)| {
                                    segmented_choice(
                                        id,
                                        view.label().to_owned(),
                                        view.description().to_owned(),
                                        p,
                                        value.default_centre_view == view,
                                        move |this, cx| this.update_default_centre_view(view, cx),
                                        &*cx,
                                    )
                                })
                                .collect(),
                        ),
                    )),
            )
            .child(
                group_card(playback_id, playback_title, "⌘", p.accent, p)
                    .when(
                        self.highlighted_group == Some(SettingsGroup::PlaybackShortcuts),
                        |card| card.border_color(rgb(p.accent)),
                    )
                    .child(div().px_4().pb_2().child(helper_text(
                        "Click a shortcut, then press keys. Esc cancels.",
                        p,
                    )))
                    .child(
                        div()
                            .id("settings-shortcuts-grid")
                            .debug_selector(|| "settings-shortcuts-grid".to_owned())
                            .role(Role::Group)
                            .aria_label(playback_title)
                            .min_w_0()
                            .mx_4()
                            .mb_3()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .children(PLAYBACK_ACTIONS.map(|action| {
                                let capturing = self.shortcut_capture.is_listening_for(action);
                                let bindings = value.playback_shortcuts.bindings(action).to_vec();
                                div()
                                    .id(gpui::ElementId::Name(
                                        format!("settings-shortcut-row-{}", action.config_key())
                                            .into(),
                                    ))
                                    .debug_selector(move || {
                                        format!("settings-shortcut-row-{}", action.config_key())
                                    })
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .flex_basis(rems(crate::ui_design::SHORTCUT_ROW_BASIS_REM))
                                    .flex_grow(1.0)
                                    .min_w_0()
                                    .px_3()
                                    .py_2()
                                    .child(
                                        crate::ui_design::single_line(action.label())
                                            .flex_1()
                                            .min_w_0()
                                            .font_weight(FontWeight::MEDIUM),
                                    )
                                    .child(shortcut_keycaps(action, capturing, &bindings, p, &*cx))
                            })),
                    )
                    .child(div().flex().px_4().pb_3().child(action_button(
                        RESET_SHORTCUTS_ACTION,
                        p,
                        |this, cx| {
                            this.shortcut_capture = ShortcutCapture::Idle;
                            if this.update_playback_shortcuts(Default::default(), cx) {
                                this.shortcut_capture =
                                    ShortcutCapture::Notice("Shortcuts reset.".into());
                                cx.notify();
                            }
                        },
                        &*cx,
                    )))
                    .when_some(self.shortcut_capture.message(), |card, message| {
                        card.child(
                            div().px_4().pb_4().child(
                                div()
                                    .id("settings-shortcut-status")
                                    .debug_selector(|| "settings-shortcut-status".to_owned())
                                    .role(Role::Status)
                                    .w_full()
                                    .min_w_0()
                                    .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                    .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                                    .text_color(rgb(p.secondary))
                                    .child(message),
                            ),
                        )
                    }),
            )
            .child({
                let mut bench_card = group_card(bench_id, bench_title, "◐", p.secondary, p)
                    .when(
                        self.highlighted_group == Some(SettingsGroup::BenchInstruments),
                        |card| card.border_color(rgb(p.accent)),
                    )
                    .child(labelled_row(
                        "◈",
                        p.accent,
                        "Auto-setup bench",
                        Some("Stage on launch, arm on record".to_owned()),
                        p,
                        toggle_switch(
                            "auto-setup-bench-toggle",
                            "Auto-setup bench",
                            "Stage bench on launch and arm on record",
                            p,
                            auto_setup_bench_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::AutoSetupBench,
                                    !auto_setup_bench_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "◎",
                        p.accent,
                        "Auto-connect EVK4 on launch",
                        Some("Start preview when EVK4 is detected on USB".to_owned()),
                        p,
                        toggle_switch(
                            "auto-setup-camera-toggle",
                            "Auto-connect EVK4 on launch",
                            "Start preview at launch",
                            p,
                            auto_setup_camera_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::AutoConnectCamera,
                                    !auto_setup_camera_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "✦",
                        p.warning,
                        "Pre-calibrate hot pixels",
                        Some(
                            "Off by default. Runs when enabled for connect and recording"
                                .to_owned(),
                        ),
                        p,
                        toggle_switch(
                            "auto-setup-calibration-toggle",
                            "Pre-calibrate hot pixels",
                            "Calibrate hot pixels on connect and before recording",
                            p,
                            auto_setup_calibration_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::AutoCalibrateHotPixels,
                                    !auto_setup_calibration_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "∿",
                        p.accent,
                        "Configure 33521A wavegen",
                        Some("Stage output off, arm on record".to_owned()),
                        p,
                        toggle_switch(
                            "auto-setup-wavegen-toggle",
                            "Configure 33521A wavegen",
                            "Stage output off and arm on record",
                            p,
                            auto_setup_wavegen_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::AutoSetupWavegen,
                                    !auto_setup_wavegen_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "▥",
                        p.success,
                        "Configure DSO-X 2024A scope",
                        Some("Apply CH4 scale and timebase".to_owned()),
                        p,
                        toggle_switch(
                            "auto-setup-scope-toggle",
                            "Configure DSO-X 2024A scope",
                            "Apply CH4 scale and timebase",
                            p,
                            auto_setup_scope_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::AutoSetupScope,
                                    !auto_setup_scope_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "◐",
                        p.secondary,
                        "Darken bench displays",
                        Some("Blank bench screens while recording".to_owned()),
                        p,
                        toggle_switch(
                            "darken-bench-displays-toggle",
                            "Darken bench displays",
                            "Blank bench screens while recording",
                            p,
                            bench_displays_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::DarkenBenchDisplays,
                                    !bench_displays_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "∿",
                        p.accent,
                        "Waveform function",
                        Some(
                            waveform_function_description(bench_preset.wavegen.waveform).to_owned(),
                        ),
                        p,
                        segmented_control(
                            "bench-wavegen-function-group",
                            "Waveform function",
                            p,
                            WAVEFORM_FUNCTION_CHOICES
                                .into_iter()
                                .map(|(waveform, id)| {
                                    segmented_choice(
                                        id,
                                        waveform.label().to_owned(),
                                        waveform_function_description(waveform).to_owned(),
                                        p,
                                        bench_preset.wavegen.waveform == waveform,
                                        move |this, cx| this.update_bench_waveform(waveform, cx),
                                        &*cx,
                                    )
                                    .px_2()
                                })
                                .collect(),
                        )
                        .flex_wrap(),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "⇄",
                        p.success,
                        "Wavegen sync output",
                        Some("Enable sync when output arms".to_owned()),
                        p,
                        toggle_switch(
                            "bench-wavegen-sync-toggle",
                            "Wavegen sync output",
                            "Enable sync when output arms",
                            p,
                            bench_wavegen_sync_selected,
                            move |this, cx| {
                                this.update_bench_wavegen_sync(!bench_wavegen_sync_selected, cx)
                            },
                            &*cx,
                        ),
                    ));
                for field in BenchNumericField::ALL {
                    let input = self.bench_input(field).clone();
                    let field_id = field.id();
                    bench_card = bench_card.child(row_divider(p)).child(labelled_row(
                        field.icon(),
                        field.tint(p),
                        field.row_label(),
                        Some(field.detail(bench_preset.wavegen.waveform)),
                        p,
                        div()
                            .id(field_id)
                            .debug_selector(move || field_id.to_owned())
                            .w(rems(crate::ui_design::BENCH_INPUT_WIDTH_REM))
                            .flex_none()
                            .child(input),
                    ));
                }
                bench_card
                    .when_some(bench_notice, |card, notice| {
                        card.child(
                            div()
                                .id("settings-bench-preset-notice")
                                .debug_selector(|| "settings-bench-preset-notice".to_owned())
                                .role(Role::Status)
                                .w_full()
                                .min_w_0()
                                .px_4()
                                .pb_2()
                                .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(if bench_notice_is_error {
                                    p.danger
                                } else {
                                    p.secondary
                                }))
                                .child(notice),
                        )
                    })
                    .child(
                        div()
                            .px_4()
                            .pb_4()
                            .pt_2()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(action_button(
                                APPLY_BENCH_PRESET_ACTION,
                                p,
                                |this, cx| this.apply_bench_preset_inputs(cx),
                                &*cx,
                            ))
                            .child(action_button(
                                RESET_BENCH_PRESET_ACTION,
                                p,
                                |this, cx| this.reset_bench_preset(cx),
                                &*cx,
                            )),
                    )
            })
            .child(
                group_card(developer_id, developer_title, "⌥", p.danger, p)
                    .when(
                        self.highlighted_group == Some(SettingsGroup::Developer),
                        |card| card.border_color(rgb(p.accent)),
                    )
                    .child(labelled_row(
                        "⌥",
                        p.danger,
                        "Development metrics",
                        Some("Show telemetry and raw counters".to_owned()),
                        p,
                        toggle_switch(
                            "developer-mode-toggle",
                            "Development metrics",
                            "Show telemetry and raw counters",
                            p,
                            developer_selected,
                            move |this, cx| this.update_developer_mode(!developer_selected, cx),
                            &*cx,
                        ),
                    )),
            )
            .child(
                div()
                    .id("settings-status")
                    .debug_selector(|| "settings-status".to_owned())
                    .role(Role::Status)
                    .w_full()
                    .min_w_0()
                    .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(if message_is_error {
                        p.danger
                    } else {
                        p.secondary
                    }))
                    .child(self.status.text()),
            )
    }
}

#[cfg(test)]
#[path = "settings_source_tests.rs"]
mod source_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::sync::atomic::AtomicU64;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("gpui-settings-{}-{sequence}", std::process::id()));
            fs::create_dir(&path).expect("create isolated settings test directory");
            Self(path)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.0) {
                eprintln!("could not remove settings test directory: {error}");
            }
        }
    }

    #[gpui::test]
    fn mounted_recovery_banner_has_one_error_details_disclosure(cx: &mut TestAppContext) {
        let directory = TestDirectory::new();
        let file_path = directory.path("preferences.conf");
        let shared = Arc::new(Mutex::new(Settings::default()));
        let warning_path = file_path.clone();
        let details = (0..24)
            .map(|line| format!("line {line}: invalid accumulation_ms"))
            .collect::<Vec<_>>()
            .join("\n");
        let (_, window_cx) = cx.add_window_view(move |window, cx| {
            SettingsWindow::new_with_path(
                shared,
                Some((warning_path, details)),
                file_path,
                window,
                cx,
            )
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        assert_eq!(recovery_details_label(false), "Show Error Details");
        assert_eq!(recovery_details_label(true), "Hide Error Details");
        assert!(
            window_cx
                .debug_bounds("settings-recovery-details-toggle")
                .is_some()
        );
        assert!(
            window_cx
                .debug_bounds("settings-recovery-details")
                .is_none()
        );
        let toggle = window_cx
            .debug_bounds("settings-recovery-details-toggle")
            .expect("settings test operation");
        window_cx.simulate_click(toggle.center(), gpui::Modifiers::default());
        window_cx.update(|window, app| window.draw(app).clear(app));
        assert!(
            window_cx
                .debug_bounds("settings-recovery-details")
                .is_some()
        );
    }

    #[test]
    fn validates_accumulation_and_destination() {
        let mut value = Settings::default();
        assert!(value.validate().is_ok());
        value.accumulation_ms = 0;
        assert!(value.validate().is_err());
        value.accumulation_ms = MAX_ACCUMULATION_MS + 1;
        assert!(value.validate().is_err());
        value.accumulation_ms = DEFAULT_ACCUMULATION_MS;
        value.output_dir = PathBuf::new();
        assert!(value.validate().is_err());
    }

    #[test]
    fn changed_returns_a_validated_candidate_without_mutating_the_original() {
        let original = Settings::default();
        let changed = original
            .changed(SettingsChanges {
                accumulation_ms: Some(120),
                ..Default::default()
            })
            .expect("settings test operation");
        assert_eq!(changed.accumulation_ms, 120);
        assert_eq!(original.accumulation_ms, DEFAULT_ACCUMULATION_MS);
        assert!(
            original
                .changed(SettingsChanges {
                    accumulation_ms: Some(0),
                    ..Default::default()
                })
                .is_err()
        );
        assert_eq!(original.accumulation_ms, DEFAULT_ACCUMULATION_MS);
    }

    #[test]
    fn missing_preferences_are_normal_defaults() {
        let directory = TestDirectory::new();
        let path = directory.path("missing.conf");
        assert!(matches!(Settings::load_outcome_from(&path), Ok(None)));
        assert_eq!(Settings::load_from(&path), None);
    }

    #[test]
    fn malformed_preferences_are_reported_and_never_overwritten_implicitly() {
        let directory = TestDirectory::new();
        let path = directory.path("malformed.conf");
        let original = b"output_dir=%Q\naccumulation_ms=50\nfit_to_window=true\n";
        fs::write(&path, original).expect("write malformed fixture");
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Malformed { .. })
        ));
        assert!(Settings::default().save_to(&path).is_err());
        assert_eq!(
            fs::read(&path).expect("read unchanged preferences"),
            original
        );
    }

    #[test]
    fn invalid_output_path_is_reported_and_preserved_until_explicit_recovery() {
        let directory = TestDirectory::new();
        let path = directory.path("invalid-path.conf");
        let original = b"output_dir=\naccumulation_ms=50\nfit_to_window=true\n";
        fs::write(&path, original).expect("write invalid-path fixture");
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Invalid { .. })
        ));
        assert!(Settings::default().save_to(&path).is_err());
        assert_eq!(
            fs::read(&path).expect("read preserved preferences"),
            original
        );
        let backup = Settings::default()
            .recover_to(&path)
            .expect("explicitly recover preferences");
        assert_eq!(
            fs::read(&backup).expect("read preserved original bytes"),
            original
        );
        assert_eq!(
            Settings::load_outcome_from(&path).expect("load recovered settings"),
            Some(Settings::default())
        );
    }

    #[test]
    fn read_and_write_failures_are_returned_without_touching_unrelated_files() {
        let directory = TestDirectory::new();
        let directory_read = directory.path("settings-directory");
        fs::create_dir(&directory_read).expect("create directory read-error fixture");
        assert!(matches!(
            Settings::load_outcome_from(&directory_read),
            Err(SettingsLoadError::Read { .. })
        ));
        let blocker = directory.path("not-a-directory");
        fs::write(&blocker, b"preserve me").expect("create write-error fixture");
        let target = blocker.join("settings.conf");
        assert!(Settings::default().save_to(&target).is_err());
        assert_eq!(
            fs::read(&blocker).expect("read unchanged blocker"),
            b"preserve me"
        );
    }

    #[cfg(unix)]
    #[test]
    fn permission_denied_preferences_are_reported_and_preserved() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TestDirectory::new();
        let path = directory.path("unreadable.conf");
        let original = b"output_dir=/original/location\naccumulation_ms=50\nfit_to_window=true\n";
        fs::write(&path, original).expect("write unreadable-file fixture");
        let mut permissions = fs::metadata(&path)
            .expect("read fixture metadata")
            .permissions();
        permissions.set_mode(0o0);
        fs::set_permissions(&path, permissions).expect("remove fixture read permissions");
        let outcome = Settings::load_outcome_from(&path);
        let save_result = Settings::default().save_to(&path);
        let mut restored = fs::metadata(&path)
            .expect("read unreadable fixture metadata")
            .permissions();
        restored.set_mode(0o600);
        fs::set_permissions(&path, restored).expect("restore fixture permissions");
        assert!(
            matches!(
                &outcome,
                Err(SettingsLoadError::Read { source, .. })
                    if source.kind() == io::ErrorKind::PermissionDenied
            ),
            "filesystem did not enforce unreadable settings permissions: {outcome:?}"
        );
        let save_error = save_result.expect_err("unreadable preferences must not be overwritten");
        assert!(
            save_error.contains("existing file needs explicit recovery"),
            "{save_error}"
        );
        assert_eq!(
            fs::read(&path).expect("read preserved preferences"),
            original
        );
    }

    #[test]
    fn persists_and_reloads_preferences() {
        let path = std::env::temp_dir().join(format!("gpui-settings-{}.conf", std::process::id()));
        let expected = Settings {
            output_dir: PathBuf::from("/tmp/events%\nfixture"),
            accumulation_ms: 120,
            fit_to_window: false,
            window_size: WindowSize::Compact,
            developer_mode: true,
            darken_bench_displays: true,
            ..Default::default()
        };
        expected.save_to(&path).expect("settings test operation");
        assert_eq!(Settings::load_from(&path), Some(expected));
        if let Err(error) = fs::remove_file(path) {
            eprintln!("could not remove settings fixture: {error}");
        }
    }

    #[test]
    fn older_preferences_default_to_matching_the_display() {
        let path = std::env::temp_dir().join(format!(
            "gpui-settings-window-size-{}.conf",
            std::process::id()
        ));
        fs::write(
            &path,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\ndefault_source=camera\n",
        )
        .expect("settings test operation");
        let loaded = Settings::load_from(&path).expect("settings test operation");
        assert_eq!(loaded.window_size, WindowSize::MatchDisplay);
        assert_eq!(loaded.theme, ThemeMode::Dark);
        if let Err(error) = fs::remove_file(path) {
            eprintln!("could not remove settings fixture: {error}");
        }
    }

    #[test]
    fn playback_shortcuts_round_trip_and_duplicate_configuration_is_rejected() {
        let path = std::env::temp_dir().join(format!(
            "gpui-settings-shortcuts-{}.conf",
            std::process::id()
        ));
        let mut shortcuts = PlaybackShortcuts::default();
        shortcuts
            .replace(PlaybackAction::TogglePlayback, "shift-space")
            .expect("settings test operation");
        let stored = Settings {
            playback_shortcuts: shortcuts,
            ..Default::default()
        };
        stored.save_to(&path).expect("settings test operation");
        assert_eq!(Settings::load_from(&path), Some(stored));
        let mut reordered = PlaybackShortcuts::default();
        reordered
            .replace(PlaybackAction::JumpStart, "shift-home")
            .expect("settings test operation");
        reordered
            .replace(PlaybackAction::TogglePlayback, "home")
            .expect("settings test operation");
        let stored = Settings {
            playback_shortcuts: reordered,
            ..Default::default()
        };
        stored.save_to(&path).expect("settings test operation");
        assert_eq!(Settings::load_from(&path), Some(stored));
        fs::write(
            &path,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nshortcut.jump_start=left\n",
        )
        .expect("settings test operation");
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Invalid { .. })
        ));
        if let Err(error) = fs::remove_file(path) {
            eprintln!("could not remove settings fixture: {error}");
        }
    }

    #[test]
    fn theme_round_trips_and_invalid_values_are_rejected() {
        let path =
            std::env::temp_dir().join(format!("gpui-settings-theme-{}.conf", std::process::id()));
        for theme in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System] {
            let stored = Settings {
                theme,
                ..Default::default()
            };
            stored.save_to(&path).expect("settings test operation");
            assert_eq!(Settings::load_from(&path), Some(stored));
        }
        fs::write(
            &path,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\ntheme=sepia\n",
        )
        .expect("settings test operation");
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Malformed { line: 4, .. })
        ));
        if let Err(error) = fs::remove_file(path) {
            eprintln!("could not remove settings fixture: {error}");
        }
    }

    #[test]
    fn invalid_window_size_is_rejected_without_rewriting_the_file() {
        let path = std::env::temp_dir().join(format!(
            "gpui-settings-invalid-window-size-{}.conf",
            std::process::id()
        ));
        let original =
            b"output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nwindow_size=huge\n";
        fs::write(&path, original).expect("settings test operation");
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Malformed { line: 4, .. })
        ));
        assert!(Settings::default().save_to(&path).is_err());
        assert_eq!(fs::read(&path).expect("settings test operation"), original);
        if let Err(error) = fs::remove_file(path) {
            eprintln!("could not remove settings fixture: {error}");
        }
    }

    #[test]
    fn settings_operation_state_rejects_stale_and_busy_transitions() {
        let saving = SettingsStatus::Info("Changes save automatically.".into())
            .begin_save(4)
            .expect("start the first save");
        assert_eq!(saving.begin_recovery(5), Err(SettingsTransitionError::Busy));
        let newer = saving.begin_save(5).expect("supersede the save");
        assert_eq!(
            newer.finish_save(4, Ok(())),
            Err(SettingsTransitionError::Stale)
        );
        assert_eq!(
            SettingsStatus::Saved.finish_save(5, Ok(())),
            Err(SettingsTransitionError::NotSaving)
        );
        assert_eq!(
            newer.finish_save(5, Err("disk is full".into())),
            Ok(SettingsStatus::SaveFailed {
                message: "disk is full".into()
            })
        );

        let recovering = SettingsStatus::Info("Changes save automatically.".into())
            .begin_recovery(6)
            .expect("start recovery");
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
            .expect("complete recovery");
        assert!(!recovered.is_error());
        assert!(recovered.text().contains("/backup"));
        assert_eq!(
            SettingsStatus::Saved.finish_recovery(8, Err("missing".into())),
            Err(SettingsTransitionError::NotRecovering)
        );
    }

    #[test]
    fn settings_failures_are_typed_errors_with_their_cause() {
        let save = SettingsStatus::SaveFailed {
            message: "permission denied".into(),
        };
        assert!(save.is_error());
        assert!(save.text().contains("permission denied"));
        let recovery = SettingsStatus::RecoveryFailed {
            message: "invalid preferences".into(),
        };
        assert!(recovery.is_error());
        assert!(recovery.text().contains("invalid preferences"));
        assert!(!SettingsStatus::Saved.is_error());
        assert!(!SettingsStatus::Info("Path copied.".into()).is_error());
        assert!(SettingsStatus::Saving { generation: 3 }.is_busy());
        assert!(SettingsStatus::Recovering { generation: 4 }.is_busy());
        assert!(!SettingsStatus::Saved.is_busy());
    }

    fn display_capabilities(
        width: u32,
        height: u32,
    ) -> crate::display_capabilities::DisplayCapabilities {
        crate::display_capabilities::DisplayCapabilities {
            max_fps: 60,
            native_width: width,
            native_height: height,
            visible_width: width,
            visible_height: height,
        }
    }

    #[test]
    fn window_size_presets_clamp_to_the_visible_display() {
        let large_display = display_capabilities(3_456, 2_234);
        assert_eq!(
            WindowSize::MatchDisplay.dimensions(large_display),
            (3_456.0, 2_234.0)
        );
        assert_eq!(
            WindowSize::Large.dimensions(large_display),
            (1_440.0, 900.0)
        );
        let small_display = display_capabilities(1_024, 700);
        assert_eq!(
            WindowSize::Large.dimensions(small_display),
            (1_024.0, 700.0)
        );
        assert_eq!(
            WindowSize::Compact.dimensions(small_display),
            (1_024.0, 700.0)
        );
    }

    #[test]
    fn older_preferences_default_to_auto_setup_off_and_verified_bench_preset() {
        let directory = TestDirectory::new();
        let path = directory.path("older-bench.conf");
        fs::write(
            &path,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\ndarken_bench_displays=true\n",
        )
        .expect("settings test operation");
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings test operation")
            .expect("settings test operation");
        assert!(!loaded.auto_setup_bench());
        assert!(loaded.auto_setup_camera_connect());
        assert!(!loaded.auto_setup_hot_pixel_calibration());
        assert!(loaded.auto_setup_wavegen());
        assert!(loaded.auto_setup_scope());
        assert_eq!(loaded.bench_preset(), BenchPreset::default());
        assert!(loaded.darken_bench_displays());
        assert_eq!(loaded.active_bench_targets(), BenchInstrumentTargets::None);
        assert!(loaded.should_auto_connect_camera());
        assert!(!loaded.should_auto_calibrate_hot_pixels());
        assert!(loaded.recording_preparation_enabled());
    }

    #[test]
    fn bench_preset_and_auto_setup_round_trip_through_settings_file() {
        let directory = TestDirectory::new();
        let path = directory.path("bench-roundtrip.conf");
        let custom = Settings {
            auto_setup_bench: true,
            auto_setup_camera_connect: false,
            auto_setup_hot_pixel_calibration: false,
            auto_setup_wavegen: true,
            auto_setup_scope: false,
            bench_preset: BenchPreset {
                wavegen: WavegenPreset {
                    waveform: WaveformFunction::Square,
                    frequency_hz: 1.25,
                    amplitude_vpp: 1.5,
                    offset_v: -0.25,
                    phase_deg: 45.0,
                    sync: false,
                },
                scope: ScopePreset {
                    ch4_scale_v_per_div: 0.5,
                    timebase_scale_s_per_div: 0.1,
                },
            },
            ..Default::default()
        };
        custom.save_to(&path).expect("settings test operation");
        let reloaded = Settings::load_outcome_from(&path)
            .expect("settings test operation")
            .expect("settings test operation");
        assert_eq!(reloaded, custom);
        assert!(reloaded.auto_setup_bench());
        assert!(!reloaded.auto_setup_camera_connect());
        assert!(!reloaded.auto_setup_hot_pixel_calibration());
        assert!(reloaded.auto_setup_wavegen());
        assert!(!reloaded.auto_setup_scope());
        assert_eq!(reloaded.bench_preset(), custom.bench_preset());
        assert_eq!(
            reloaded.active_bench_targets(),
            BenchInstrumentTargets::WavegenOnly
        );

        let dc_settings = custom
            .changed(SettingsChanges {
                bench_preset: Some(BenchPreset {
                    wavegen: WavegenPreset {
                        waveform: WaveformFunction::Dc,
                        offset_v: 4.5,
                        ..custom.bench_preset().wavegen
                    },
                    scope: custom.bench_preset().scope,
                }),
                ..Default::default()
            })
            .expect("settings test operation");
        dc_settings.save_to(&path).expect("settings test operation");
        assert_eq!(
            Settings::load_outcome_from(&path).expect("settings test operation"),
            Some(dc_settings)
        );
        assert!(
            custom
                .changed(SettingsChanges {
                    bench_preset: Some(BenchPreset {
                        wavegen: WavegenPreset {
                            waveform: WaveformFunction::Dc,
                            offset_v: 5.5,
                            ..custom.bench_preset().wavegen
                        },
                        scope: custom.bench_preset().scope,
                    }),
                    ..Default::default()
                })
                .is_err()
        );
    }

    #[test]
    fn active_bench_targets_and_preparation_helpers_respect_master_and_sections() {
        let defaults = Settings::default();
        assert_eq!(
            defaults.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(defaults.should_auto_connect_camera());
        assert!(!defaults.should_auto_calibrate_hot_pixels());
        assert!(!defaults.recording_preparation_enabled());

        let master_off_camera_on = defaults
            .changed(SettingsChanges {
                auto_setup_bench: Some(false),
                auto_setup_camera_connect: Some(true),
                auto_setup_wavegen: Some(false),
                auto_setup_scope: Some(false),
                auto_setup_hot_pixel_calibration: Some(false),
                ..Default::default()
            })
            .expect("settings test operation");
        assert!(master_off_camera_on.should_auto_connect_camera());
        assert!(!master_off_camera_on.should_auto_calibrate_hot_pixels());
        assert_eq!(
            master_off_camera_on.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(!master_off_camera_on.recording_preparation_enabled());

        let master_on_calibration_off = defaults
            .changed(SettingsChanges {
                auto_setup_bench: Some(true),
                ..Default::default()
            })
            .expect("settings test operation");
        assert!(!master_on_calibration_off.should_auto_calibrate_hot_pixels());
        assert!(master_on_calibration_off.recording_preparation_enabled());

        let master_on_all = defaults
            .changed(SettingsChanges {
                auto_setup_bench: Some(true),
                auto_setup_hot_pixel_calibration: Some(true),
                ..Default::default()
            })
            .expect("settings test operation");
        assert_eq!(
            master_on_all.active_bench_targets(),
            BenchInstrumentTargets::Both
        );
        assert!(master_on_all.should_auto_connect_camera());
        assert!(master_on_all.should_auto_calibrate_hot_pixels());
        assert!(master_on_all.recording_preparation_enabled());

        let wavegen_only = master_on_all
            .changed(SettingsChanges {
                auto_setup_scope: Some(false),
                auto_setup_hot_pixel_calibration: Some(false),
                ..Default::default()
            })
            .expect("settings test operation");
        assert_eq!(
            wavegen_only.active_bench_targets(),
            BenchInstrumentTargets::WavegenOnly
        );
        assert!(!wavegen_only.should_auto_calibrate_hot_pixels());
        assert!(wavegen_only.recording_preparation_enabled());

        let scope_only = master_on_all
            .changed(SettingsChanges {
                auto_setup_wavegen: Some(false),
                auto_setup_scope: Some(true),
                auto_setup_hot_pixel_calibration: Some(false),
                ..Default::default()
            })
            .expect("settings test operation");
        assert_eq!(
            scope_only.active_bench_targets(),
            BenchInstrumentTargets::ScopeOnly
        );
        assert!(scope_only.recording_preparation_enabled());

        let neither_instrument = master_on_all
            .changed(SettingsChanges {
                auto_setup_wavegen: Some(false),
                auto_setup_scope: Some(false),
                auto_setup_hot_pixel_calibration: Some(false),
                ..Default::default()
            })
            .expect("settings test operation");
        assert_eq!(
            neither_instrument.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(!neither_instrument.recording_preparation_enabled());

        let calibration_only = neither_instrument
            .changed(SettingsChanges {
                auto_setup_hot_pixel_calibration: Some(true),
                ..Default::default()
            })
            .expect("settings test operation");
        assert_eq!(
            calibration_only.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(calibration_only.should_auto_calibrate_hot_pixels());
        assert!(calibration_only.recording_preparation_enabled());

        let master_off_with_sections_on = defaults
            .changed(SettingsChanges {
                auto_setup_bench: Some(false),
                auto_setup_wavegen: Some(true),
                auto_setup_scope: Some(true),
                auto_setup_hot_pixel_calibration: Some(true),
                auto_setup_camera_connect: Some(false),
                ..Default::default()
            })
            .expect("settings test operation");
        assert_eq!(
            master_off_with_sections_on.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(!master_off_with_sections_on.should_auto_connect_camera());
        assert!(!master_off_with_sections_on.should_auto_calibrate_hot_pixels());
        assert!(!master_off_with_sections_on.recording_preparation_enabled());

        let darken_only = defaults
            .changed(SettingsChanges {
                darken_bench_displays: Some(true),
                ..Default::default()
            })
            .expect("settings test operation");
        assert_eq!(
            darken_only.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(darken_only.recording_preparation_enabled());
    }

    #[test]
    fn malformed_bench_keys_return_malformed_without_overwriting() {
        let directory = TestDirectory::new();
        let cases = [
            "auto_setup_bench=maybe",
            "auto_setup_camera_connect=yes",
            "auto_setup_hot_pixel_calibration=on",
            "auto_setup_wavegen=2",
            "auto_setup_scope=off",
            "bench_wavegen_waveform=triangle",
            "bench_wavegen_frequency_hz=abc",
            "bench_wavegen_amplitude_vpp=NaN",
            "bench_wavegen_offset_v=inf",
            "bench_wavegen_phase_deg=none",
            "bench_wavegen_sync=1",
            "bench_scope_ch4_scale_v_per_div=fast",
            "bench_scope_timebase_scale_s_per_div=",
        ];
        for (index, bad_line) in cases.into_iter().enumerate() {
            let path = directory.path(&format!("malformed-bench-{index}.conf"));
            let original = format!(
                "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\n{bad_line}\n"
            );
            fs::write(&path, &original).expect("settings test operation");
            assert!(
                matches!(
                    Settings::load_outcome_from(&path),
                    Err(SettingsLoadError::Malformed { line: 4, .. })
                ),
                "expected Malformed for {bad_line}"
            );
            assert!(Settings::default().save_to(&path).is_err());
            assert_eq!(
                fs::read_to_string(&path).expect("settings test operation"),
                original
            );
        }
    }

    #[test]
    fn invalid_bench_preset_combinations_return_invalid() {
        let directory = TestDirectory::new();
        let cases = [
            "bench_wavegen_waveform=sine\nbench_wavegen_amplitude_vpp=6.5\nbench_wavegen_offset_v=2.0\n",
            "bench_wavegen_waveform=dc\nbench_wavegen_offset_v=5.5\n",
            "bench_wavegen_frequency_hz=0\n",
            "bench_wavegen_frequency_hz=1e-9\n",
            "bench_wavegen_frequency_hz=35000000\n",
            "bench_wavegen_phase_deg=400\n",
            "bench_scope_ch4_scale_v_per_div=0\n",
            "bench_scope_ch4_scale_v_per_div=0.0005\n",
            "bench_scope_ch4_scale_v_per_div=15\n",
            "bench_scope_timebase_scale_s_per_div=-0.5\n",
            "bench_scope_timebase_scale_s_per_div=1e-10\n",
            "bench_scope_timebase_scale_s_per_div=100\n",
        ];
        for (index, invalid_lines) in cases.into_iter().enumerate() {
            let path = directory.path(&format!("invalid-bench-{index}.conf"));
            let original = format!(
                "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\n{invalid_lines}"
            );
            fs::write(&path, &original).expect("settings test operation");
            assert!(
                matches!(
                    Settings::load_outcome_from(&path),
                    Err(SettingsLoadError::Invalid { .. })
                ),
                "expected Invalid for {invalid_lines:?}"
            );
            assert!(Settings::default().save_to(&path).is_err());
            assert_eq!(
                fs::read_to_string(&path).expect("settings test operation"),
                original
            );
        }
        let baseline = Settings::default();
        let overflow = BenchPreset {
            wavegen: WavegenPreset {
                amplitude_vpp: 7.0,
                offset_v: 2.0,
                ..WavegenPreset::default()
            },
            scope: ScopePreset::default(),
        };
        assert!(
            baseline
                .changed(SettingsChanges {
                    bench_preset: Some(overflow),
                    ..Default::default()
                })
                .is_err()
        );
        assert_eq!(
            invalid_bench_fields(&BenchPreset {
                wavegen: WavegenPreset {
                    waveform: WaveformFunction::Dc,
                    offset_v: 5.5,
                    ..WavegenPreset::default()
                },
                scope: ScopePreset::default(),
            }),
            vec![BenchNumericField::OffsetV]
        );
        assert_eq!(
            invalid_bench_fields(&BenchPreset {
                wavegen: WavegenPreset {
                    frequency_hz: 35_000_000.0,
                    ..WavegenPreset::default()
                },
                scope: ScopePreset {
                    ch4_scale_v_per_div: 15.0,
                    timebase_scale_s_per_div: 100.0,
                },
            }),
            vec![
                BenchNumericField::FrequencyHz,
                BenchNumericField::Ch4ScaleVPerDiv,
                BenchNumericField::TimebaseScaleSPerDiv,
            ]
        );
    }

    #[test]
    fn needle_calibration_and_soft_limits_round_trip_through_settings_file() {
        let directory = TestDirectory::new();
        let path = directory.path("needle-calibration.conf");
        let calibration = crate::needle_model::NeedleCalibration {
            zero_voltage_v: 0.125,
            volts_per_mm: 0.85,
            calibrated_unix_ms: 1_765_000_000_000,
            provenance: "Two-point CH3 VAVerage calibration. Point A -0.300 V at -0.500 mm. Point B 0.550 V at +0.500 mm.".into(),
        };
        let limits = crate::needle_model::NeedleSoftLimits {
            min_mm: -1.5,
            max_mm: 1.5,
        };
        let custom = Settings::default()
            .changed(SettingsChanges {
                needle_scope_channel: Some(native_instruments::ScopeChannel::Two),
                needle_calibration: Some(crate::needle_model::CalibrationChange::Set(
                    calibration.clone(),
                )),
                needle_soft_limits: Some(limits),
                ..Default::default()
            })
            .expect("settings test operation");
        custom.save_to(&path).expect("settings test operation");
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings test operation")
            .expect("settings test operation");
        assert_eq!(
            loaded.needle_scope_channel(),
            native_instruments::ScopeChannel::Two
        );
        assert_eq!(loaded.needle_calibration(), Some(&calibration));
        assert_eq!(loaded.needle_soft_limits(), limits);
        assert_eq!(loaded, custom);

        let cleared = custom
            .changed(SettingsChanges {
                needle_calibration: Some(crate::needle_model::CalibrationChange::Clear),
                ..Default::default()
            })
            .expect("settings test operation");
        cleared.save_to(&path).expect("settings test operation");
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings test operation")
            .expect("settings test operation");
        assert!(loaded.needle_calibration().is_none());
        assert_eq!(loaded.needle_soft_limits(), limits);
    }

    #[test]
    fn needle_calibration_defaults_to_uncalibrated_with_two_mm_limits() {
        let defaults = Settings::default();
        assert_eq!(
            defaults.needle_scope_channel(),
            native_instruments::ScopeChannel::Four
        );
        assert!(defaults.needle_calibration().is_none());
        assert_eq!(defaults.needle_soft_limits().min_mm, -2.0);
        assert_eq!(defaults.needle_soft_limits().max_mm, 2.0);
        let directory = TestDirectory::new();
        let path = directory.path("older-no-needle.conf");
        fs::write(
            &path,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\n",
        )
        .expect("settings test operation");
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings test operation")
            .expect("settings test operation");
        assert!(loaded.needle_calibration().is_none());
        assert_eq!(
            loaded.needle_soft_limits(),
            crate::needle_model::NeedleSoftLimits::default()
        );
    }

    #[test]
    fn incomplete_or_invalid_needle_calibration_is_rejected() {
        let directory = TestDirectory::new();
        let incomplete = directory.path("incomplete-needle.conf");
        fs::write(
            &incomplete,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nneedle_lvdt_zero_voltage_v=0\nneedle_lvdt_volts_per_mm=1\n",
        )
        .expect("settings test operation");
        assert!(matches!(
            Settings::load_outcome_from(&incomplete),
            Err(SettingsLoadError::Invalid { .. })
        ));
        assert!(Settings::default().save_to(&incomplete).is_err());
        let zero_slope = directory.path("zero-slope-needle.conf");
        fs::write(
            &zero_slope,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nneedle_lvdt_zero_voltage_v=0\nneedle_lvdt_volts_per_mm=0\nneedle_lvdt_calibrated_unix_ms=1000\nneedle_lvdt_provenance=fixture\n",
        )
        .expect("settings test operation");
        assert!(matches!(
            Settings::load_outcome_from(&zero_slope),
            Err(SettingsLoadError::Invalid { .. })
        ));
        assert!(
            Settings::default()
                .changed(SettingsChanges {
                    needle_calibration: Some(crate::needle_model::CalibrationChange::Set(
                        crate::needle_model::NeedleCalibration {
                            zero_voltage_v: 0.0,
                            volts_per_mm: f64::NAN,
                            calibrated_unix_ms: 1_000,
                            provenance: "fixture".into(),
                        },
                    )),
                    ..Default::default()
                })
                .is_err()
        );
        assert!(
            Settings::default()
                .changed(SettingsChanges {
                    needle_soft_limits: Some(crate::needle_model::NeedleSoftLimits {
                        min_mm: 0.5,
                        max_mm: 2.0,
                    }),
                    ..Default::default()
                })
                .is_err()
        );
    }

    #[test]
    fn bench_requirement_commands_include_display_darkening_changes() {
        for command in [
            SettingsCommand::SetDarkenBenchDisplays(true),
            SettingsCommand::SetBenchToggle(BenchToggle::DarkenBenchDisplays, true),
            SettingsCommand::SetAutoSetupBench(true),
            SettingsCommand::SetAutoSetupWavegen(true),
            SettingsCommand::SetAutoSetupScope(true),
            SettingsCommand::SetBenchPreset(BenchPreset::default()),
        ] {
            assert!(
                SettingsWindow::commands_change_bench(std::slice::from_ref(&command)),
                "command {command:?} must reconcile bench requirements"
            );
        }
        assert!(!SettingsWindow::commands_change_bench(&[
            SettingsCommand::SetWindowSize(WindowSize::Large)
        ]));
    }

    #[test]
    fn needle_centre_view_round_trips_and_cycles() {
        assert_eq!(CentreView::parse("needle"), Some(CentreView::Needle));
        assert_eq!(CentreView::Needle.label(), "Needle");
        assert_eq!(CentreView::Piezo.toggled(), CentreView::Needle);
        assert_eq!(CentreView::Needle.toggled(), CentreView::Events);
        let directory = TestDirectory::new();
        let path = directory.path("needle-centre.conf");
        let settings = Settings::default()
            .changed(SettingsChanges {
                default_centre_view: Some(CentreView::Needle),
                ..Default::default()
            })
            .expect("settings test operation");
        settings.save_to(&path).expect("settings test operation");
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings test operation")
            .expect("settings test operation");
        assert_eq!(loaded.default_centre_view(), CentreView::Needle);
    }
}
