use std::collections::BTreeMap;

pub const MAX_ACTIVE_NOTICES: usize = 32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NoticeSeverity {
    #[default]
    Progress,
    Warning,
    Failure,
}

impl NoticeSeverity {
    pub const fn is_problem(self) -> bool {
        matches!(self, Self::Warning | Self::Failure)
    }

    pub const fn placement(self) -> NoticePlacement {
        match self {
            Self::Progress => NoticePlacement::StatusLine,
            Self::Warning => NoticePlacement::Overlay,
            Self::Failure => NoticePlacement::SideTray,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NoticeTopic {
    Preview,
    Recording,
    Rerun,
    Session,
}

impl NoticeTopic {
    pub const ALL: [Self; 4] = [Self::Preview, Self::Recording, Self::Rerun, Self::Session];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Recording => "recording",
            Self::Rerun => "rerun",
            Self::Session => "session",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NoticePlacement {
    StatusLine,
    Overlay,
    SideTray,
}

impl NoticePlacement {
    pub const fn name(self) -> &'static str {
        match self {
            Self::StatusLine => "status_line",
            Self::Overlay => "overlay",
            Self::SideTray => "side_tray",
        }
    }

    pub const fn layout_shift(self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NoticeCode {
    CommandPending,
    CommandRejected,
    CommandSettled,
    RecordingStarted,
    RecordingStopped,
    RecordingFailed,
    ContextInvalidated,
    SessionEnded,
    HardwareBlocked,
    HardwareAmbiguous,
    PreparationFailed,
    SettingsRecovered,
    SettingsInvalid,
    BridgeClosed,
    BridgeRejected,
    VoiceUnmatched,
    VoiceDisabled,
    SessionRejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NoticeSurface {
    Toolbar,
    Diagnostics,
    Tray,
    Overlay,
}

impl NoticeSurface {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Toolbar => "toolbar",
            Self::Diagnostics => "diagnostics",
            Self::Tray => "tray",
            Self::Overlay => "overlay",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub severity: NoticeSeverity,
    pub topic: NoticeTopic,
    pub code: NoticeCode,
    pub message: String,
    pub detail: Option<String>,
}

impl Notice {
    pub fn new(
        severity: NoticeSeverity,
        topic: NoticeTopic,
        code: NoticeCode,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity,
            topic,
            code,
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct NoticeKey {
    pub topic: NoticeTopic,
    pub code: NoticeCode,
    pub message: String,
}

impl NoticeKey {
    fn from_notice(notice: &Notice) -> Self {
        Self {
            topic: notice.topic,
            code: notice.code,
            message: notice.message.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeRecord {
    pub id: u64,
    pub key: NoticeKey,
    pub severity: NoticeSeverity,
    pub detail: Option<String>,
    pub placement: NoticePlacement,
    pub layout_shift: bool,
    pub surfaces: Vec<NoticeSurface>,
    pub duplicate_count: u64,
    pub repeat_count: u64,
    pub dismissed: bool,
    pub ignored: bool,
    pub click_count: u64,
}

impl NoticeRecord {
    pub fn presentation(&self) -> NoticePlacement {
        self.severity.placement()
    }

    pub fn has_surface(&self, surface: NoticeSurface) -> bool {
        self.surfaces.iter().any(|existing| *existing == surface)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeAdmission {
    Published(u64),
    Deduplicated(u64),
}

impl NoticeAdmission {
    pub const fn id(self) -> u64 {
        match self {
            Self::Published(id) | Self::Deduplicated(id) => id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeActionOutcome {
    Applied(u64),
    Missing(u64),
    AlreadyDismissed(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticePublishError {
    EmptyMessage,
    Capacity { limit: usize },
}

impl NoticePublishError {
    pub const fn code(self) -> u32 {
        match self {
            Self::EmptyMessage => 1,
            Self::Capacity { .. } => 2,
        }
    }
}

impl std::fmt::Display for NoticePublishError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyMessage => formatter.write_str("notice message is empty"),
            Self::Capacity { limit } => {
                write!(formatter, "notice capacity {limit} is reached")
            }
        }
    }
}

impl std::error::Error for NoticePublishError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationCenter {
    active: BTreeMap<u64, NoticeRecord>,
    dedup: BTreeMap<NoticeKey, u64>,
    next_id: u64,
    limit: usize,
    total_published: u64,
    total_deduplicated: u64,
    total_dismissed: u64,
    total_ignored: u64,
    max_active_seen: usize,
}

impl Default for NotificationCenter {
    fn default() -> Self {
        Self::new(MAX_ACTIVE_NOTICES)
    }
}

impl NotificationCenter {
    pub fn new(limit: usize) -> Self {
        Self {
            active: BTreeMap::new(),
            dedup: BTreeMap::new(),
            next_id: 1,
            limit,
            total_published: 0,
            total_deduplicated: 0,
            total_dismissed: 0,
            total_ignored: 0,
            max_active_seen: 0,
        }
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    pub fn len(&self) -> usize {
        self.active.len()
    }

    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    pub fn active(&self) -> Vec<NoticeRecord> {
        self.active.values().cloned().collect()
    }

    pub fn record(&self, id: u64) -> Option<&NoticeRecord> {
        self.active.get(&id)
    }

    pub fn publish(
        &mut self,
        notice: Notice,
        surface: NoticeSurface,
    ) -> Result<NoticeAdmission, NoticePublishError> {
        let message = notice.message.trim();
        if message.is_empty() {
            return Err(NoticePublishError::EmptyMessage);
        }
        let mut normalized = notice;
        normalized.message = message.to_owned();
        let key = NoticeKey::from_notice(&normalized);
        if let Some(existing_id) = self.dedup.get(&key).copied()
            && let Some(record) = self.active.get_mut(&existing_id)
        {
            record.duplicate_count = record.duplicate_count.saturating_add(1);
            record.repeat_count = record.repeat_count.saturating_add(1);
            if escalation(record.severity, normalized.severity) {
                record.severity = normalized.severity;
                record.placement = normalized.severity.placement();
            }
            if normalized.detail.is_some() {
                record.detail = normalized.detail;
            }
            if !record.has_surface(surface) {
                record.surfaces.push(surface);
            }
            self.total_deduplicated = self.total_deduplicated.saturating_add(1);
            return Ok(NoticeAdmission::Deduplicated(existing_id));
        }
        if self.active.len() >= self.limit {
            return Err(NoticePublishError::Capacity { limit: self.limit });
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let placement = normalized.severity.placement();
        let record = NoticeRecord {
            id,
            key: key.clone(),
            severity: normalized.severity,
            detail: normalized.detail,
            placement,
            layout_shift: placement.layout_shift(),
            surfaces: vec![surface],
            duplicate_count: 0,
            repeat_count: 0,
            dismissed: false,
            ignored: false,
            click_count: 0,
        };
        self.active.insert(id, record);
        self.dedup.insert(key, id);
        self.total_published = self.total_published.saturating_add(1);
        self.max_active_seen = self.max_active_seen.max(self.active.len());
        Ok(NoticeAdmission::Published(id))
    }

    pub fn dismiss(&mut self, id: u64) -> NoticeActionOutcome {
        self.resolve(id, true)
    }

    pub fn ignore(&mut self, id: u64) -> NoticeActionOutcome {
        self.resolve(id, false)
    }

    fn resolve(&mut self, id: u64, dismiss: bool) -> NoticeActionOutcome {
        let Some(record) = self.active.get_mut(&id) else {
            return NoticeActionOutcome::Missing(id);
        };
        if record.dismissed || record.ignored {
            return NoticeActionOutcome::AlreadyDismissed(id);
        }
        record.dismissed = dismiss;
        record.ignored = !dismiss;
        if dismiss {
            self.total_dismissed = self.total_dismissed.saturating_add(1);
        } else {
            self.total_ignored = self.total_ignored.saturating_add(1);
        }
        let key = record.key.clone();
        self.active.remove(&id);
        self.dedup.remove(&key);
        NoticeActionOutcome::Applied(id)
    }

    pub fn total_published(&self) -> u64 {
        self.total_published
    }

    pub fn total_deduplicated(&self) -> u64 {
        self.total_deduplicated
    }

    pub fn total_dismissed(&self) -> u64 {
        self.total_dismissed
    }

    pub fn total_ignored(&self) -> u64 {
        self.total_ignored
    }

    pub fn max_active_seen(&self) -> usize {
        self.max_active_seen
    }

    pub fn all_layout_neutral(&self) -> bool {
        self.active
            .values()
            .all(|record| !record.layout_shift && !record.placement.layout_shift())
    }
}

fn escalation(current: NoticeSeverity, next: NoticeSeverity) -> bool {
    severity_rank(next) > severity_rank(current)
}

fn severity_rank(severity: NoticeSeverity) -> u8 {
    match severity {
        NoticeSeverity::Progress => 0,
        NoticeSeverity::Warning => 1,
        NoticeSeverity::Failure => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Notice, NoticeActionOutcome, NoticeAdmission, NoticeCode, NoticePlacement,
        NoticePublishError, NoticeSeverity, NoticeSurface, NoticeTopic, NotificationCenter,
    };

    fn notice(
        severity: NoticeSeverity,
        topic: NoticeTopic,
        code: NoticeCode,
        message: &str,
    ) -> Notice {
        Notice::new(severity, topic, code, message)
    }

    #[test]
    fn placement_is_never_layout_shifting() {
        for severity in [
            NoticeSeverity::Progress,
            NoticeSeverity::Warning,
            NoticeSeverity::Failure,
        ] {
            assert!(!severity.placement().layout_shift());
        }
        let mut center = NotificationCenter::default();
        let admission = center
            .publish(
                notice(
                    NoticeSeverity::Failure,
                    NoticeTopic::Recording,
                    NoticeCode::RecordingFailed,
                    "Could not start recording",
                ),
                NoticeSurface::Toolbar,
            )
            .unwrap();
        let NoticeAdmission::Published(id) = admission else {
            panic!("expected publication");
        };
        let record = center.record(id).unwrap();
        assert_eq!(record.placement, NoticePlacement::SideTray);
        assert!(!record.layout_shift);
        assert!(center.all_layout_neutral());
    }

    #[test]
    fn duplicate_alerts_deduplicate_across_surfaces_and_escalate_severity() {
        let mut center = NotificationCenter::default();
        let first = center
            .publish(
                notice(
                    NoticeSeverity::Warning,
                    NoticeTopic::Session,
                    NoticeCode::HardwareAmbiguous,
                    "Two cameras match",
                ),
                NoticeSurface::Toolbar,
            )
            .unwrap();
        let NoticeAdmission::Published(id) = first else {
            panic!("expected publication");
        };
        let second = center
            .publish(
                Notice::new(
                    NoticeSeverity::Failure,
                    NoticeTopic::Session,
                    NoticeCode::HardwareAmbiguous,
                    "Two cameras match",
                )
                .with_detail("device 1 and device 2"),
                NoticeSurface::Diagnostics,
            )
            .unwrap();
        assert_eq!(second, NoticeAdmission::Deduplicated(id));
        assert_eq!(center.len(), 1);
        assert_eq!(center.total_published(), 1);
        assert_eq!(center.total_deduplicated(), 1);
        let record = center.record(id).unwrap();
        assert_eq!(record.duplicate_count, 1);
        assert_eq!(record.severity, NoticeSeverity::Failure);
        assert_eq!(record.placement, NoticePlacement::SideTray);
        assert_eq!(
            record.surfaces,
            vec![NoticeSurface::Toolbar, NoticeSurface::Diagnostics]
        );
        assert_eq!(record.detail.as_deref(), Some("device 1 and device 2"));
        center
            .publish(
                notice(
                    NoticeSeverity::Failure,
                    NoticeTopic::Session,
                    NoticeCode::HardwareAmbiguous,
                    "Two cameras match",
                ),
                NoticeSurface::Toolbar,
            )
            .unwrap();
        assert_eq!(center.record(id).unwrap().duplicate_count, 2);
        assert_eq!(center.record(id).unwrap().surfaces.len(), 2);
    }

    #[test]
    fn empty_messages_capacity_and_resolution_are_typed() {
        let mut center = NotificationCenter::new(1);
        assert_eq!(
            center.publish(
                notice(
                    NoticeSeverity::Progress,
                    NoticeTopic::Session,
                    NoticeCode::CommandPending,
                    "   ",
                ),
                NoticeSurface::Toolbar,
            ),
            Err(NoticePublishError::EmptyMessage)
        );
        let first = center
            .publish(
                notice(
                    NoticeSeverity::Progress,
                    NoticeTopic::Preview,
                    NoticeCode::CommandPending,
                    "Pausing preview",
                ),
                NoticeSurface::Toolbar,
            )
            .unwrap();
        let id = first.id();
        assert_eq!(
            center.publish(
                notice(
                    NoticeSeverity::Warning,
                    NoticeTopic::Preview,
                    NoticeCode::CommandRejected,
                    "Another alert",
                ),
                NoticeSurface::Tray,
            ),
            Err(NoticePublishError::Capacity { limit: 1 })
        );
        assert_eq!(center.ignore(id), NoticeActionOutcome::Applied(id));
        assert_eq!(center.ignore(id), NoticeActionOutcome::Missing(id));
        assert_eq!(center.total_ignored(), 1);
        assert!(center.is_empty());
        let republished = center
            .publish(
                notice(
                    NoticeSeverity::Progress,
                    NoticeTopic::Preview,
                    NoticeCode::CommandPending,
                    "Pausing preview",
                ),
                NoticeSurface::Toolbar,
            )
            .unwrap();
        assert!(matches!(republished, NoticeAdmission::Published(next) if next != id));
        assert_eq!(center.dismiss(id), NoticeActionOutcome::Missing(id));
        let next_id = republished.id();
        assert_eq!(
            center.dismiss(next_id),
            NoticeActionOutcome::Applied(next_id)
        );
        assert_eq!(center.max_active_seen(), 1);
    }
}
