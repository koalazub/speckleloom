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
        project: "Rune and its forks",
        attribution: "Anomaly",
        license: "MIT",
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
    fn credits_include_rune_and_its_forks() {
        assert!(OPEN_SOURCE_CREDITS.iter().any(|credit| {
            credit.project == "Rune and its forks"
                && credit.attribution == "Anomaly"
                && credit.license == "MIT"
        }));
        assert_eq!(OPEN_SOURCE_CREDITS.len(), 5);
    }

    #[test]
    fn platform_label_maps_known_platforms_and_preserves_unknown_names() {
        let info = |platform| ApplicationInfo {
            name: APPLICATION_NAME,
            version: "0.0.0",
            license: "test",
            platform,
            architecture: "aarch64",
        };
        assert_eq!(info("macos").platform_label(), "macOS · aarch64");
        assert_eq!(info("windows").platform_label(), "Windows · aarch64");
        assert_eq!(info("linux").platform_label(), "Linux · aarch64");
        assert_eq!(info("freebsd").platform_label(), "freebsd · aarch64");
    }
}
