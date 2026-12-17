pub mod bridge;
pub mod command;
pub mod hardware;
pub mod notification;
pub mod recording;
pub mod service;
pub mod settings;

pub use bridge::{
    BoundedCommandQueue, BridgeIntent, BridgeIntentError, BridgeQueuePolicy, VoiceIntent,
    bounded_display_transcript, normalize_transcript,
};
pub use command::{
    CommandRejection, CommandRequest, CommandSequence, CommandSource, ServiceCommand,
    ServiceSource, SessionGeneration, SessionLifecycle,
};
pub use hardware::{
    DomainDisposition, DomainStatus, HardwareBlockReason, HardwareDomain, HardwareObservation,
    HardwarePresence, HardwareReconcileCommand, HardwareRequirements, ReconcilePlan, reconcile,
};
pub use notification::{
    MAX_ACTIVE_NOTICES, Notice, NoticeActionOutcome, NoticeAdmission, NoticeCode, NoticeKey,
    NoticePlacement, NoticePublishError, NoticeRecord, NoticeSeverity, NoticeSurface, NoticeTopic,
    NotificationCenter,
};
pub use recording::{
    ContextChange, ContextInvalidation, FrozenRecordingContext, InvalidationCause,
    PreparationError, PreparationFailure, PreparationProgress, PreparationRequirements,
    PreparationStep, PreparationTracker, RecordingDestination, RecordingError, RecordingFailure,
    RecordingPhase, RecordingPolicy,
};
pub use service::{
    AppService, AppServiceConfig, ServiceEffect, ServiceInput, ServiceRejection, ServiceResult,
    ServiceStateView,
};
pub use settings::{
    DEFAULT_ACCUMULATION_MS, DefaultSource, KeyModifiers, MAX_ACCUMULATION_MS, MIN_ACCUMULATION_MS,
    PLAYBACK_ACTIONS, PlaybackAction, PlaybackShortcuts, Settings, SettingsCommand, SettingsError,
    SettingsIssue, SettingsLoadOutcome, SettingsPolicy, SettingsSaveError, SettingsStorage,
    SettingsStorageError, ShortcutError, ShortcutKey, ThemeMode, WindowSize, binding_label,
    escape_setting_value, is_modifier_key, load_settings, normalize_binding, parse_settings,
    render_settings, save_settings, unescape_setting_value,
};
