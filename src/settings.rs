//! Persisted capture and preview preferences. The file lives outside the signed app bundle.
use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

static SAVE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub const MIN_ACCUMULATION_MS: u32 = 1;
pub const MAX_ACCUMULATION_MS: u32 = 2_000;
pub const DEFAULT_ACCUMULATION_MS: u32 = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DefaultSource {
    #[default]
    Camera,
    Replay,
}

impl DefaultSource {
    fn config_value(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Replay => "replay",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub output_dir: PathBuf,
    pub accumulation_ms: u32,
    pub fit_to_window: bool,
    pub default_source: DefaultSource,
}

#[derive(Debug)]
pub enum SettingsLoadError {
    Read {
        path: PathBuf,
        source: io::Error,
    },
    Malformed {
        path: PathBuf,
        line: usize,
        reason: String,
    },
    Invalid {
        path: PathBuf,
        reason: String,
    },
}

impl std::fmt::Display for SettingsLoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read { path, source } => {
                write!(formatter, "Could not read {}: {source}", path.display())
            }
            Self::Malformed { path, line, reason } => write!(
                formatter,
                "Invalid preferences in {} at line {line}: {reason}",
                path.display()
            ),
            Self::Invalid { path, reason } => write!(
                formatter,
                "Invalid preferences in {}: {reason}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for SettingsLoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Malformed { .. } | Self::Invalid { .. } => None,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            output_dir: home.join("Movies/Prophesee Capture"),
            accumulation_ms: DEFAULT_ACCUMULATION_MS,
            fit_to_window: true,
            default_source: DefaultSource::Camera,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if !(MIN_ACCUMULATION_MS..=MAX_ACCUMULATION_MS).contains(&self.accumulation_ms) {
            return Err(format!(
                "Preview accumulation must be {MIN_ACCUMULATION_MS}–{MAX_ACCUMULATION_MS} ms."
            ));
        }
        if self.output_dir.as_os_str().is_empty() {
            return Err("Output destination cannot be empty.".into());
        }
        Ok(())
    }

    pub fn file_path() -> PathBuf {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join("Library/Application Support/Prophesee Capture/settings.conf")
    }

    pub fn load() -> Self {
        match Self::load_outcome_from(&Self::file_path()) {
            Ok(Some(settings)) => settings,
            Ok(None) | Err(_) => Self::default(),
        }
    }

    pub fn load_from(path: &std::path::Path) -> Option<Self> {
        Self::load_outcome_from(path).ok().flatten()
    }

    pub fn load_outcome_from(path: &std::path::Path) -> Result<Option<Self>, SettingsLoadError> {
        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(SettingsLoadError::Read {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        let mut settings = Self::default();
        for (index, line) in contents.lines().enumerate() {
            let line_number = index + 1;
            let (key, value) =
                line.split_once('=')
                    .ok_or_else(|| SettingsLoadError::Malformed {
                        path: path.to_path_buf(),
                        line: line_number,
                        reason: "expected key=value".into(),
                    })?;
            match key {
                "output_dir" => {
                    settings.output_dir = PathBuf::from(unescape(value).map_err(|reason| {
                        SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason,
                        }
                    })?)
                }
                "accumulation_ms" => {
                    settings.accumulation_ms =
                        value
                            .parse()
                            .map_err(|error| SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason: format!("invalid accumulation_ms: {error}"),
                            })?
                }
                "fit_to_window" => {
                    settings.fit_to_window =
                        value
                            .parse()
                            .map_err(|error| SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason: format!("invalid fit_to_window: {error}"),
                            })?
                }
                "default_source" => {
                    settings.default_source = match value {
                        "camera" => DefaultSource::Camera,
                        "replay" => DefaultSource::Replay,
                        _ => {
                            return Err(SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason: "default_source must be camera or replay".into(),
                            });
                        }
                    };
                }
                _ => {}
            }
        }
        settings
            .validate()
            .map_err(|reason| SettingsLoadError::Invalid {
                path: path.to_path_buf(),
                reason,
            })?;
        Ok(Some(settings))
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::file_path())
    }

    pub fn save_shared(shared: &Arc<Mutex<Self>>) -> Result<(), String> {
        Self::save_shared_to(shared, &Self::file_path())
    }

    fn save_shared_to(shared: &Arc<Mutex<Self>>, path: &std::path::Path) -> Result<(), String> {
        let _guard = SAVE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "Settings save lock is poisoned.".to_string())?;
        let latest = shared
            .lock()
            .map_err(|_| "Settings are busy.".to_string())?
            .clone();
        latest.save_to_unlocked(path)
    }

    pub fn recover_shared(
        shared: &Arc<Mutex<Self>>,
        path: &std::path::Path,
    ) -> Result<PathBuf, String> {
        let _guard = SAVE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "Settings save lock is poisoned.".to_string())?;
        let latest = shared
            .lock()
            .map_err(|_| "Settings are busy.".to_string())?
            .clone();
        latest.recover_to_unlocked(path)
    }

    pub fn recover_to(&self, path: &std::path::Path) -> Result<PathBuf, String> {
        let _guard = SAVE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "Settings save lock is poisoned.".to_string())?;
        self.recover_to_unlocked(path)
    }

    pub fn save_to(&self, path: &std::path::Path) -> Result<(), String> {
        let _guard = SAVE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "Settings save lock is poisoned.".to_string())?;
        self.save_to_unlocked(path)
    }

    fn save_to_unlocked(&self, path: &std::path::Path) -> Result<(), String> {
        self.validate()?;
        if let Err(error) = Self::load_outcome_from(path) {
            return Err(format!(
                "Preferences were not saved because the existing file needs explicit recovery: {error}"
            ));
        }
        self.write_to_unlocked(path)
    }

    fn recover_to_unlocked(&self, path: &std::path::Path) -> Result<PathBuf, String> {
        self.validate()?;
        match Self::load_outcome_from(path) {
            Err(_) => {}
            Ok(_) => {
                return Err(
                    "Explicit recovery is only available when the existing preferences are invalid."
                        .into(),
                );
            }
        }
        let backup = path.with_extension(format!(
            "{}.{}.corrupt",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut original = fs::File::open(path)
            .map_err(|error| format!("Could not preserve damaged preferences: {error}"))?;
        let mut preserved = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
            .map_err(|error| format!("Could not create damaged-preferences backup: {error}"))?;
        io::copy(&mut original, &mut preserved)
            .map_err(|error| format!("Could not preserve damaged preferences: {error}"))?;
        preserved
            .flush()
            .map_err(|error| format!("Could not flush damaged-preferences backup: {error}"))?;
        self.write_to_unlocked(path)?;
        Ok(backup)
    }

    fn write_to_unlocked(&self, path: &std::path::Path) -> Result<(), String> {
        self.validate()?;
        let parent = path
            .parent()
            .ok_or_else(|| "Settings path has no parent directory.".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create settings directory: {e}"))?;
        let body = format!(
            "output_dir={}\naccumulation_ms={}\nfit_to_window={}\ndefault_source={}\n",
            escape(&self.output_dir.to_string_lossy()),
            self.accumulation_ms,
            self.fit_to_window,
            self.default_source.config_value()
        );
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("{}.{}.tmp", std::process::id(), sequence));
        fs::write(&temp, body).map_err(|e| format!("Could not write settings: {e}"))?;
        fs::rename(&temp, path).map_err(|e| format!("Could not replace settings: {e}"))
    }
}

fn escape(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('\n', "%0A")
        .replace('\r', "%0D")
}

fn unescape(value: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            let code = chars
                .next()
                .ok_or_else(|| "incomplete percent escape in output_dir".to_string())?
                .to_ascii_uppercase();
            match code {
                '2' if chars.next() == Some('5') => out.push('%'),
                '0' => match chars
                    .next()
                    .ok_or_else(|| "incomplete percent escape in output_dir".to_string())?
                {
                    'A' | 'a' => out.push('\n'),
                    'D' | 'd' => out.push('\r'),
                    _ => return Err("invalid percent escape in output_dir".into()),
                },
                _ => return Err("invalid percent escape in output_dir".into()),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

use gpui::{Context, FontWeight, IntoElement, Render, Window, div, prelude::*, px, rgb};

pub struct SettingsWindow {
    shared: Arc<Mutex<Settings>>,
    file_path: PathBuf,
    recovery_path: Option<PathBuf>,
    recovery_warning: Option<String>,
    message: String,
    _subscriptions: Vec<gpui::Subscription>,
}

impl SettingsWindow {
    pub fn new(
        shared: Arc<Mutex<Settings>>,
        recovery: Option<(PathBuf, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_path(shared, recovery, Settings::file_path(), window, cx)
    }

    fn new_with_path(
        shared: Arc<Mutex<Settings>>,
        recovery: Option<(PathBuf, String)>,
        file_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        window.set_rem_size(px(16.));
        let appearance = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        let (recovery_path, recovery_warning) = recovery
            .map(|(path, warning)| (Some(path), Some(warning)))
            .unwrap_or((None, None));
        Self {
            shared,
            file_path,
            recovery_path,
            recovery_warning,
            message: "The default input applies at launch only; it never connects a camera or opens a recording. Accumulation and destination apply to the next capture or replay. Fit changes apply when the capture window redraws.".into(),
            _subscriptions: vec![appearance],
        }
    }

    fn recover_preferences(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.recovery_path.clone() else {
            return;
        };
        let shared = self.shared.clone();
        self.message = "Preserving damaged preferences before recovery…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { Settings::recover_shared(&shared, &path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(backup) => {
                        this.recovery_path = None;
                        this.recovery_warning = None;
                        this.message = format!(
                            "Preferences recovered; original bytes were saved in {}.",
                            backup.display()
                        );
                    }
                    Err(error) => this.message = error,
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn apply(
        &mut self,
        accumulation: Option<u32>,
        fit: Option<bool>,
        output: Option<PathBuf>,
        default_source: Option<DefaultSource>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let mut value = self
            .shared
            .lock()
            .map_err(|_| "Settings are busy.".to_owned())?;
        let mut candidate = value.clone();
        if let Some(ms) = accumulation {
            candidate.accumulation_ms = ms;
        }
        if let Some(enabled) = fit {
            candidate.fit_to_window = enabled;
        }
        if let Some(path) = output {
            candidate.output_dir = path;
        }
        if let Some(source) = default_source {
            candidate.default_source = source;
        }
        candidate.validate()?;
        *value = candidate;
        drop(value);
        let shared = self.shared.clone();
        let file_path = self.file_path.clone();
        self.message = "Saving preferences…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { Settings::save_shared_to(&shared, &file_path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.message = match result {
                    Ok(()) => "Preferences saved.".into(),
                    Err(error) => error,
                };
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    fn update_setting(
        &mut self,
        accumulation: Option<u32>,
        fit: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self.apply(accumulation, fit, None, None, cx) {
            self.message = error;
            cx.notify();
        }
    }

    fn update_default_source(&mut self, source: DefaultSource, cx: &mut Context<Self>) {
        if let Err(error) = self.apply(None, None, None, Some(source), cx) {
            self.message = error;
            cx.notify();
        }
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        self.message = "Choose a recording destination…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move {
                std::process::Command::new("/usr/bin/osascript").args(["-e", r#"POSIX path of (choose folder with prompt "Choose recording destination")"#]).output()
            }).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(output) if output.status.success() => {
                    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
                    if let Ok(mut value) = this.shared.lock() { value.output_dir = path; } else { this.message = "Settings are busy.".into(); cx.notify(); return; }
                    let shared = this.shared.clone();
                    let file_path = this.file_path.clone();
                    this.message = "Saving destination…".into();
                    cx.spawn(async move |this, cx| { let result = cx.background_executor().spawn(async move { Settings::save_shared_to(&shared, &file_path) }).await; let _ = this.update(cx, |this, cx| { this.message = match result { Ok(()) => "Preferences saved.".into(), Err(error) => error }; cx.notify(); }); }).detach();
                }
                Ok(_) => this.message = "Folder selection cancelled or unavailable.".into(),
                Err(error) => this.message = format!("Folder chooser failed: {error}"),
            });
        }).detach();
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::ui_design::Palette::for_appearance(window.appearance());
        let value = self.shared.lock().map(|v| v.clone()).unwrap_or_default();
        let accumulation = |id: &'static str, label: &'static str, ms: u32| {
            let selected = value.accumulation_ms == ms;
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .min_h(px(40.))
                .px_3()
                .py_2()
                .border_1()
                .border_color(rgb(if selected { p.accent } else { p.border }))
                .bg(rgb(if selected { p.accent } else { p.inset }))
                .text_color(rgb(if selected { p.on_accent } else { p.text }))
                .cursor_pointer()
                .child(label)
                .on_click(
                    cx.listener(move |this, _, _, cx| this.update_setting(Some(ms), None, cx)),
                )
        };
        let default_source = |id: &'static str, label: &'static str, source: DefaultSource| {
            let selected = value.default_source == source;
            div()
                .id(id)
                .debug_selector(move || id.to_string())
                .flex_1()
                .min_w_0()
                .min_h(px(40.))
                .px_3()
                .py_2()
                .border_1()
                .border_color(rgb(if selected { p.accent } else { p.border }))
                .bg(rgb(if selected { p.accent } else { p.inset }))
                .text_color(rgb(if selected { p.on_accent } else { p.text }))
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.update_default_source(source, cx)))
        };
        div().id("settings-root").size_full().p_5().flex().flex_col().gap_4()
            .bg(rgb(p.background)).text_color(rgb(p.text)).font_family("Helvetica")
            .text_size(px(14.)).line_height(px(21.)).overflow_y_scroll()
            .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).child("Settings"))
            .when_some(self.recovery_warning.clone(), |root, warning| {
                root.child(div().w_full().p_3().bg(rgb(p.danger)).text_color(rgb(p.on_accent)).child(warning))
                    .child(div().id("settings-recover-preferences").min_h(px(40.)).px_3().py_2()
                        .border_1().border_color(rgb(p.danger)).rounded_md().cursor_pointer()
                        .child("Preserve damaged file and recover preferences…")
                        .on_click(cx.listener(|this, _, _, cx| this.recover_preferences(cx))))
            })
            .child(div().w_full().min_w_0().flex().flex_col().gap_3().p_4()
                .bg(rgb(p.surface)).border_1().border_color(rgb(p.border)).rounded_lg()
                .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Default input"))
                .child(div().w_full().flex().gap_0()
                    .child(default_source("default-source-camera", "Camera", DefaultSource::Camera))
                    .child(default_source("default-source-replay", "Recorded-file replay", DefaultSource::Replay)))
                .child(div().text_color(rgb(p.secondary)).child("This only selects the source at launch. Choose a camera or recording explicitly to start.")))
            .child(div().w_full().min_w_0().flex().flex_col().gap_3().p_4()
                .bg(rgb(p.surface)).border_1().border_color(rgb(p.border)).rounded_lg()
                .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Recording"))
                .child(div().text_color(rgb(p.secondary)).child("Destination"))
                .child(div().w_full().min_w_0().flex().items_center().gap_2()
                    .child(div().flex_1().min_w_0().overflow_hidden().child(value.output_dir.display().to_string()))
                    .child(div().id("settings-folder").min_h(px(38.)).px_3().py_2()
                        .border_1().border_color(rgb(p.border)).rounded_md().cursor_pointer()
                        .child("Change…")
                        .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx)))))
                .child(div().text_color(rgb(p.secondary)).child("New captures are saved in this folder.")))
            .child(div().w_full().min_w_0().flex().flex_col().gap_3().p_4()
                .bg(rgb(p.surface)).border_1().border_color(rgb(p.border)).rounded_lg()
                .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Preview"))
                .child(div().text_color(rgb(p.secondary)).child(format!("Event accumulation window · current: {} ms", value.accumulation_ms)))
                .child(div().w_full().flex().gap_0()
                    .child(accumulation("accum-20", "20 ms", 20))
                    .child(accumulation("accum-50", "50 ms", 50))
                    .child(accumulation("accum-100", "100 ms", 100)))
                .child(div().text_color(rgb(p.secondary)).child("Shorter windows show less event history. Longer windows retain more events."))
                .child(div().id("fit-toggle").min_h(px(40.)).px_3().py_2()
                    .border_1().border_color(rgb(if value.fit_to_window { p.accent } else { p.border }))
                    .bg(rgb(if value.fit_to_window { p.accent } else { p.inset }))
                    .text_color(rgb(if value.fit_to_window { p.on_accent } else { p.text }))
                    .rounded_md().cursor_pointer()
                    .child(if value.fit_to_window { "✓  Fit preview to window" } else { "Fit preview to window" })
                    .on_click(cx.listener(move |this, _, _, cx| this.update_setting(None, Some(!value.fit_to_window), cx)))))
            .child(div().w_full().min_w_0().text_color(rgb(p.secondary)).child(self.message.clone()))
    }
}

#[cfg(test)]
#[path = "settings_source_tests.rs"]
mod source_tests;

#[cfg(test)]
mod tests {
    use super::*;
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
            let _ = fs::remove_dir_all(&self.0);
        }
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
    fn permission_denied_preferences_are_preserved_when_platform_enforces_permissions() {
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
        let save_result = if matches!(&outcome, Err(SettingsLoadError::Read { source, .. }) if source.kind() == io::ErrorKind::PermissionDenied)
        {
            Some(Settings::default().save_to(&path))
        } else {
            None
        };
        let mut restored = fs::metadata(&path)
            .expect("read unreadable fixture metadata")
            .permissions();
        restored.set_mode(0o600);
        fs::set_permissions(&path, restored).expect("restore fixture permissions");
        if let Some(save_result) = save_result {
            eprintln!("Filesystem enforced unreadable settings permissions.");
            assert!(save_result.is_err());
            assert_eq!(
                fs::read(&path).expect("read preserved preferences"),
                original
            );
        } else {
            eprintln!(
                "Filesystem did not enforce unreadable settings permissions; permission-only assertions skipped."
            );
        }
    }

    #[test]
    fn persists_and_reloads_preferences() {
        let path = std::env::temp_dir().join(format!("gpui-settings-{}.conf", std::process::id()));
        let mut expected = Settings::default();
        expected.output_dir = PathBuf::from("/tmp/events%\nfixture");
        expected.accumulation_ms = 120;
        expected.fit_to_window = false;
        expected.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), Some(expected));
        let _ = fs::remove_file(path);
    }
}
