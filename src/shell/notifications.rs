use std::collections::BTreeSet;

use crate::design_controls::AlertTone;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NotificationKind {
    SessionError,
    PreviewFailure,
    CommandProblem,
    RecordingPreparation,
    Calibration,
    BenchInstruments,
    PiezoContact,
    Settings,
}

impl NotificationKind {
    pub(crate) fn dismiss_selector(self) -> &'static str {
        match self {
            Self::SessionError => "diagnostics-session-error-dismiss",
            Self::PreviewFailure => "diagnostics-preview-alert-dismiss",
            Self::CommandProblem => "diagnostics-command-alert-dismiss",
            Self::RecordingPreparation => "diagnostics-preparation-alert-dismiss",
            Self::Calibration => "diagnostics-calibration-alert-dismiss",
            Self::BenchInstruments => "diagnostics-bench-alert-dismiss",
            Self::PiezoContact => "diagnostics-piezo-alert-dismiss",
            Self::Settings => "settings-warning-dismiss",
        }
    }
}

pub(crate) fn notification_is_visible(kind: NotificationKind, tone: AlertTone) -> bool {
    !matches!(
        (kind, tone),
        (
            NotificationKind::BenchInstruments | NotificationKind::PiezoContact,
            AlertTone::Warning
        )
    )
}

#[derive(Default)]
pub(crate) struct NotificationDismissals {
    dismissed: BTreeSet<NotificationKind>,
}

impl NotificationDismissals {
    pub(crate) fn dismiss(&mut self, kind: NotificationKind) {
        self.dismissed.insert(kind);
    }

    pub(crate) fn is_dismissed(&self, kind: NotificationKind) -> bool {
        self.dismissed.contains(&kind)
    }

    pub(crate) fn clear(&mut self) {
        self.dismissed.clear();
    }

    pub(crate) fn clear_optional_hardware(&mut self) {
        self.dismissed.remove(&NotificationKind::BenchInstruments);
        self.dismissed.remove(&NotificationKind::PiezoContact);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_optional_hardware_warnings_are_not_visible_notifications() {
        assert!(!notification_is_visible(
            NotificationKind::BenchInstruments,
            AlertTone::Warning
        ));
        assert!(!notification_is_visible(
            NotificationKind::PiezoContact,
            AlertTone::Warning
        ));
        assert!(notification_is_visible(
            NotificationKind::BenchInstruments,
            AlertTone::Danger
        ));
        assert!(notification_is_visible(
            NotificationKind::PiezoContact,
            AlertTone::Danger
        ));
        assert!(notification_is_visible(
            NotificationKind::SessionError,
            AlertTone::Warning
        ));
    }

    #[test]
    fn dismissals_persist_and_optional_hardware_refresh_rearms_them() {
        let mut dismissals = NotificationDismissals::default();
        dismissals.dismiss(NotificationKind::BenchInstruments);
        dismissals.dismiss(NotificationKind::CommandProblem);
        assert!(dismissals.is_dismissed(NotificationKind::BenchInstruments));
        dismissals.clear_optional_hardware();
        assert!(!dismissals.is_dismissed(NotificationKind::BenchInstruments));
        assert!(dismissals.is_dismissed(NotificationKind::CommandProblem));
        dismissals.clear();
        assert!(!dismissals.is_dismissed(NotificationKind::CommandProblem));
    }
}
