use crate::*;

pub(crate) struct SettingsShell {
    pub(crate) settings: Entity<settings::SettingsWindow>,
    pub(crate) _bounds_subscription: Option<Subscription>,
}

pub(crate) fn settings_window_size(visible_width: f32, visible_height: f32) -> (f32, f32) {
    let axis = |visible: f32, ratio: f32, minimum: f32, maximum: f32| {
        if visible.is_finite() && visible > 0.0 {
            (visible * ratio).clamp(minimum.min(visible), maximum.min(visible))
        } else {
            minimum
        }
    };
    (
        axis(
            visible_width,
            ui_design::SETTINGS_PREFERRED_WIDTH_RATIO,
            ui_design::SETTINGS_MIN_WIDTH,
            ui_design::SETTINGS_MAX_WIDTH,
        ),
        axis(
            visible_height,
            ui_design::SETTINGS_PREFERRED_HEIGHT_RATIO,
            ui_design::SETTINGS_MIN_HEIGHT,
            ui_design::SETTINGS_MAX_HEIGHT,
        ),
    )
}

impl SettingsShell {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn apply(
        &mut self,
        accumulation: Option<u32>,
        fit: Option<bool>,
        output: Option<PathBuf>,
        window_size: Option<settings::WindowSize>,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), String> {
        self.settings
            .update(cx, |settings, cx| {
                settings.apply(
                    settings::SettingsChanges {
                        accumulation_ms: accumulation,
                        fit_to_window: fit,
                        output_dir: output,
                        window_size,
                        ..Default::default()
                    },
                    cx,
                )
            })
            .map_err(|error| error.to_string())
    }
}

impl Render for SettingsShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if self._bounds_subscription.is_none() && runtime_probe::enabled() {
            self._bounds_subscription = Some(cx.observe_window_bounds(_window, |_, _, cx| {
                runtime_probe::notify();
                cx.notify();
            }));
        }
        let p = ui_design::Palette::for_appearance(_window.appearance());
        div()
            .id("settings-shell")
            .debug_selector(|| "settings-shell".to_owned())
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .bg(rgb(p.background))
            .text_color(rgb(p.text))
            .font_family(ui_design::SYSTEM_FONT_FAMILY)
            .child(self.settings.clone())
            .on_action(cx.listener(|_, _: &app_menu::CloseWindow, window, _| {
                window.remove_window();
            }))
    }
}
