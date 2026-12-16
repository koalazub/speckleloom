pub const APPLICATION_NAME: &str = "Prophesee Capture";

pub const NEUROMORPHIC_DRIVERS_REPOSITORY: &str = "github.com/neuromorphicsystems/neuromorphic-rs";
pub const THIRD_PARTY_NOTICES_NOTE: &str = "Third-party notices are bundled with the application.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenSourceCredit {
    pub project: &'static str,
    pub attribution: &'static str,
    pub license: &'static str,
}

impl OpenSourceCredit {
    pub fn summary(&self) -> String {
        format!("{} · {}", self.attribution, self.license)
    }
}

pub const OPEN_SOURCE_CREDITS: [OpenSourceCredit; 5] = [
    OpenSourceCredit {
        project: "Neuromorphic Drivers",
        attribution: "International Centre for Neuromorphic Systems",
        license: "MIT",
    },
    OpenSourceCredit {
        project: "GPUI",
        attribution: "Zed Industries",
        license: "Apache-2.0",
    },
    OpenSourceCredit {
        project: "Rerun",
        attribution: "Rerun",
        license: "MIT OR Apache-2.0",
    },
    OpenSourceCredit {
        project: "MCAP",
        attribution: "Foxglove",
        license: "MIT",
    },
    OpenSourceCredit {
        project: "FlatBuffers",
        attribution: "Google",
        license: "Apache-2.0",
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AboutInfo {
    pub application: ApplicationInfo,
    pub platform_label: String,
    pub credits: &'static [OpenSourceCredit],
    pub repository: &'static str,
    pub notices: &'static str,
}

impl AboutInfo {
    pub fn current() -> Self {
        let application = ApplicationInfo::current();
        let platform_label = application.platform_label();
        Self {
            application,
            platform_label,
            credits: &OPEN_SOURCE_CREDITS,
            repository: NEUROMORPHIC_DRIVERS_REPOSITORY,
            notices: THIRD_PARTY_NOTICES_NOTE,
        }
    }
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
        assert_eq!(OPEN_SOURCE_CREDITS[0].project, "Neuromorphic Drivers");
        assert!(
            OPEN_SOURCE_CREDITS[0]
                .attribution
                .contains("Neuromorphic Systems")
        );
        assert!(OPEN_SOURCE_CREDITS[0].license.contains("MIT"));
        assert!(
            NEUROMORPHIC_DRIVERS_REPOSITORY
                .contains("github.com/neuromorphicsystems/neuromorphic-rs")
        );
        for framework in ["GPUI", "Rerun", "MCAP", "FlatBuffers"] {
            assert!(OPEN_SOURCE_CREDITS.iter().any(|credit| {
                credit.project == framework
                    && !credit.attribution.is_empty()
                    && !credit.license.is_empty()
            }));
        }
    }

    #[test]
    fn about_info_preserves_current_about_content() {
        let about = AboutInfo::current();
        assert_eq!(about.application.name, "Prophesee Capture");
        let summaries = about
            .credits
            .iter()
            .map(OpenSourceCredit::summary)
            .collect::<Vec<_>>();
        assert_eq!(
            summaries,
            [
                "International Centre for Neuromorphic Systems · MIT".to_owned(),
                "Zed Industries · Apache-2.0".to_owned(),
                "Rerun · MIT OR Apache-2.0".to_owned(),
                "Foxglove · MIT".to_owned(),
                "Google · Apache-2.0".to_owned(),
            ]
        );
        assert_eq!(
            about.repository,
            "github.com/neuromorphicsystems/neuromorphic-rs"
        );
        assert_eq!(
            about.notices,
            "Third-party notices are bundled with the application."
        );
        assert_eq!(about.platform_label, about.application.platform_label());
    }
}
