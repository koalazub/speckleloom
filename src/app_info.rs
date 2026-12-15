use gpui::{
    App, Context, FocusHandle, FontWeight, IntoElement, Render, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rems, rgb, size,
};

const APPLICATION_NAME: &str = "Prophesee Capture";

const OPEN_SOURCE_CREDITS: [(&str, &str); 5] = [
    (
        "Neuromorphic Drivers",
        "International Centre for Neuromorphic Systems · MIT",
    ),
    ("GPUI", "Zed Industries · Apache-2.0"),
    ("Rerun", "Rerun · MIT OR Apache-2.0"),
    ("MCAP", "Foxglove · MIT"),
    ("FlatBuffers", "Google · Apache-2.0"),
];

const NEUROMORPHIC_DRIVERS_REPOSITORY: &str = "github.com/neuromorphicsystems/neuromorphic-rs";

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
    _bounds_subscription: gpui::Subscription,
}

impl AboutWindow {
    fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        window.set_rem_size(crate::ui_design::rem_size_for_width(f32::from(
            window.viewport_size().width,
        )));
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let appearance_subscription = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        let bounds_subscription = cx.observe_window_bounds(window, |_, window, cx| {
            window.set_rem_size(crate::ui_design::rem_size_for_width(f32::from(
                window.viewport_size().width,
            )));
            cx.notify();
        });
        Self {
            focus_handle,
            _appearance_subscription: appearance_subscription,
            _bounds_subscription: bounds_subscription,
        }
    }

    fn close_on_escape(&mut self, event: &gpui::KeyDownEvent, window: &mut Window) {
        if event.keystroke.key == "escape" {
            window.remove_window();
        }
    }
}

impl Render for AboutWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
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
            .on_action(
                cx.listener(|_, _: &crate::app_menu::CloseWindow, window, _| {
                    window.remove_window();
                }),
            )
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
                    .border(rems(0.0625))
                    .border_color(rgb(palette.border))
                    .rounded_lg()
                    .child(metadata_row("Platform", info.platform_label(), palette))
                    .child(metadata_row("License", info.license, palette)),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(palette.secondary))
                            .child("Open source"),
                    )
                    .children(OPEN_SOURCE_CREDITS.iter().map(|(project, credit)| {
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(div().child(*project))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(palette.secondary))
                                    .child(*credit),
                            )
                    }))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(palette.secondary))
                            .child(NEUROMORPHIC_DRIVERS_REPOSITORY),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(palette.secondary))
                            .child("Third-party notices are bundled with the application."),
                    ),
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

pub fn open_about_task(cx: &mut App) -> gpui::Task<gpui::Result<gpui::WindowHandle<AboutWindow>>> {
    crate::gpui_task::open_window_task(
        cx,
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(
                None,
                size(px(480.), px(520.)),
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
}

pub fn open_about(cx: &mut App) {
    let open_task = open_about_task(cx);
    cx.spawn(async move |_| {
        if let Err(error) = open_task.await {
            eprintln!("Could not open About window: {error}");
        }
    })
    .detach();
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

    #[test]
    fn open_source_credits_attribute_neuromorphic_drivers_and_frameworks() {
        assert_eq!(OPEN_SOURCE_CREDITS[0].0, "Neuromorphic Drivers");
        assert!(OPEN_SOURCE_CREDITS[0].1.contains("Neuromorphic Systems"));
        assert!(OPEN_SOURCE_CREDITS[0].1.contains("MIT"));
        assert!(
            NEUROMORPHIC_DRIVERS_REPOSITORY
                .contains("github.com/neuromorphicsystems/neuromorphic-rs")
        );
        for framework in ["GPUI", "Rerun", "MCAP", "FlatBuffers"] {
            assert!(
                OPEN_SOURCE_CREDITS
                    .iter()
                    .any(|(project, credit)| *project == framework && !credit.is_empty())
            );
        }
    }
}
