use rune::tok::type_;
use rune::{Cx, El, col, row, text};

use crate::rune_app::state::AppState;
use crate::rune_ui::Palette;

pub const APPLICATION_NAME: &str = "Prophesee Capture";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Credit {
    pub project: &'static str,
    pub attribution: &'static str,
    pub license: &'static str,
}

impl Credit {
    pub fn summary(&self) -> String {
        format!("{} · {}", self.attribution, self.license)
    }
}

pub const CREDITS: &[Credit] = &[
    Credit {
        project: "Rune",
        attribution: "Anomaly",
        license: "MIT",
    },
    Credit {
        project: "Rune forks",
        attribution: "winit, wgpu, naga, accesskit",
        license: "MIT OR Apache-2.0",
    },
    Credit {
        project: "Neuromorphic Drivers",
        attribution: "International Centre for Neuromorphic Systems",
        license: "MIT",
    },
    Credit {
        project: "Rerun",
        attribution: "Rerun",
        license: "MIT OR Apache-2.0",
    },
    Credit {
        project: "MCAP",
        attribution: "Foxglove",
        license: "MIT",
    },
    Credit {
        project: "FlatBuffers",
        attribution: "Google",
        license: "Apache-2.0",
    },
];

pub fn platform_label() -> String {
    let platform = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    format!("{platform} · {}", std::env::consts::ARCH)
}

pub fn view(_app: &AppState, cx: &mut Cx<AppState>) -> El {
    let palette = Palette::for_dark(cx.system_dark());
    let background = Palette::color(palette.background);
    let surface = Palette::color(palette.surface);
    let border = Palette::color(palette.border);
    let text_color = Palette::color(palette.text);
    let secondary = Palette::color(palette.secondary);
    let mut credits = col().key("about-credits").gap(6.0).w_full();
    for credit in CREDITS {
        credits = credits.child(
            row()
                .w_full()
                .gap(12.0)
                .child(text(credit.project).font(type_::LABEL).color(text_color))
                .child(text(credit.summary()).font(type_::LABEL).color(secondary)),
        );
    }
    col()
        .key("about-root")
        .role("group")
        .label("About Prophesee Capture")
        .w_full()
        .h_full()
        .padding(24.0)
        .gap(16.0)
        .fill(background)
        .child(
            text(APPLICATION_NAME)
                .font(type_::TITLE)
                .color(text_color),
        )
        .child(
            text(format!("Version {}", env!("CARGO_PKG_VERSION")))
                .font(type_::BODY)
                .color(secondary),
        )
        .child(
            col()
                .key("about-metadata")
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .fill(surface)
                .border(1.0, border)
                .radius(8.0)
                .child(
                    row()
                        .w_full()
                        .gap(12.0)
                        .child(text("Platform").font(type_::LABEL).color(secondary))
                        .child(
                            text(platform_label())
                                .font(type_::LABEL)
                                .color(text_color),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .gap(12.0)
                        .child(text("License").font(type_::LABEL).color(secondary))
                        .child(
                            text(env!("CARGO_PKG_LICENSE"))
                                .font(type_::LABEL)
                                .color(text_color),
                        ),
                ),
        )
        .child(text("Open source").font(type_::LABEL).color(secondary))
        .child(credits)
        .child(
            text("Third-party notices are bundled with the application.")
                .font(type_::LABEL)
                .color(secondary),
        )
}

#[cfg(test)]
mod tests {
    use super::{CREDITS, Credit};

    #[test]
    fn credits_include_rune_and_forks_without_gpui() {
        let rune = CREDITS.iter().find(|credit| credit.project == "Rune");
        assert!(rune.is_some());
        let forks = CREDITS
            .iter()
            .find(|credit| credit.project == "Rune forks");
        assert!(forks.is_some());
        for credit in CREDITS {
            let fields = [credit.project, credit.attribution, credit.license];
            assert!(
                fields
                    .iter()
                    .all(|field| !field.to_ascii_lowercase().contains("gpui")),
                "unexpected GPUI credit in {}",
                credit.project
            );
        }
    }

    #[test]
    fn credit_summary_preserves_attribution_and_license() {
        let credit = Credit {
            project: "Rune",
            attribution: "Anomaly",
            license: "MIT",
        };
        assert_eq!(credit.summary(), "Anomaly · MIT");
    }
}
