use gpui::{
    App, Context, FocusHandle, FontWeight, IntoElement, Render, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};

const APPLICATION_NAME: &str = "Prophesee Capture";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplicationInfo {
    pub name: &'static str,
    pub version: &'static str,
    pub license: &'static str,
    pub platform: &'static str,
    pub architecture: &'static str,
}

impl ApplicationInfo {
    pub const fn current() -> Self {
        Self {
            name: APPLICATION_NAME,
            version: env!("CARGO_PKG_VERSION"),
            license: env!("CARGO_PKG_LICENSE"),
            platform: std::env::consts::OS,
            architecture: std::env::consts::ARCH,
        }
    }

    pub fn platform_label(&self) -> String {
        let platform = match self.platform {
            "macos" => "macOS",
            "windows" => "Windows",
            "linux" => "Linux",
            other => other,
        };
        format!("{platform} · {}", self.architecture)
    }
}

pub struct AboutWindow {
    focus_handle: FocusHandle,
    _appearance_subscription: gpui::Subscription,
}

impl AboutWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.set_rem_size(px(16.));
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let appearance_subscription = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        Self {
            focus_handle,
            _appearance_subscription: appearance_subscription,
        }
    }

    fn close_on_escape(&mut self, event: &gpui::KeyDownEvent, window: &mut Window) {
        if event.keystroke.key == "escape" {
            window.remove_window();
        }
    }
}

impl Render for AboutWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = crate::ui_design::Palette::for_appearance(window.appearance());
        let info = ApplicationInfo::current();
        div()
            .id("about-root")
            .track_focus(&self.focus_handle)
            .tab_group()
            .tab_index(0)
            .role(gpui::Role::Group)
            .aria_label("About Prophesee Capture")
            .on_key_down(cx.listener(|this, event, window, _| this.close_on_escape(event, window)))
            .size_full()
            .p_6()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_5()
            .bg(rgb(palette.background))
            .text_color(rgb(palette.text))
            .font_family("Helvetica")
            .text_size(px(14.))
            .line_height(px(21.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(24.))
                            .line_height(px(31.))
                            .font_weight(FontWeight::BOLD)
                            .child(info.name),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .text_color(rgb(palette.secondary))
                            .child(format!("Version {}", info.version)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .bg(rgb(palette.surface))
                    .border_1()
                    .border_color(rgb(palette.border))
                    .rounded_lg()
                    .child(metadata_row("Platform", info.platform_label(), palette))
                    .child(metadata_row("License", info.license, palette)),
            )
    }
}

fn metadata_row(
    label: &'static str,
    value: impl Into<gpui::SharedString>,
    palette: crate::ui_design::Palette,
) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(div().text_color(rgb(palette.secondary)).child(label))
        .child(div().font_weight(FontWeight::MEDIUM).child(value.into()))
}

pub fn open_about(cx: &mut App) -> Result<gpui::WindowHandle<AboutWindow>, String> {
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(
                None,
                size(px(440.), px(320.)),
                cx,
            ))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(format!("About {APPLICATION_NAME}").into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        |window, cx| cx.new(|cx| AboutWindow::new(window, cx)),
    )
    .map_err(|error| format!("Could not open About window: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_application_metadata_comes_from_the_cargo_package() {
        let info = ApplicationInfo::current();
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(info.license, env!("CARGO_PKG_LICENSE"));
        assert!(!info.version.is_empty());
        assert!(!info.license.is_empty());
    }

    #[test]
    fn platform_label_includes_the_compiled_architecture() {
        let info = ApplicationInfo::current();
        assert!(info.platform_label().contains(info.architecture));
        assert!(info.platform_label().starts_with("macOS · ") || info.platform != "macos");
    }
}
