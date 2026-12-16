use super::device_profile::{
    DRIVER_NAME, DRIVER_VERSION, MAX_BIAS_REGISTER, MIN_BIAS_REGISTER, PIXEL_MASK_WORDS,
    X_MASK_WORDS, Y_MASK_WORDS,
};
use super::sensor_presets::{PresetDriver, SensorPreset};
use crate::capture_protocol::{
    configuration::{
        self, AttributeCapabilityDescriptor, CapabilityValue, DeviceSensorConfiguration,
        Evk4DeviceCapabilities,
    },
    wire,
};
use crate::process_supervisor::{HotPixelMaskApplication, Phase, Snapshot};

#[derive(Clone, Debug)]
pub(super) struct PresetDraftCheckpoint {
    pub(super) session_generation: u64,
    pub(super) request_id: u64,
    pub(super) draft: DeviceSensorConfiguration,
}

pub(super) const BIAS_FIELDS: [(wire::AttributeId, &str); 12] = [
    (wire::AttributeId::BiasFo, "fo"),
    (wire::AttributeId::BiasHpf, "hpf"),
    (wire::AttributeId::BiasDiffOn, "ON threshold bias (diff_on)"),
    (wire::AttributeId::BiasDiff, "diff"),
    (
        wire::AttributeId::BiasDiffOff,
        "OFF threshold bias (diff_off)",
    ),
    (wire::AttributeId::BiasInv, "inv"),
    (wire::AttributeId::BiasRefr, "refr"),
    (wire::AttributeId::BiasReqpuy, "reqpuy"),
    (wire::AttributeId::BiasReqpux, "reqpux"),
    (wire::AttributeId::BiasSendreqpdy, "sendreqpdy"),
    (wire::AttributeId::BiasUnknown1, "unknown_1"),
    (wire::AttributeId::BiasUnknown2, "unknown_2"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MaskKind {
    X,
    Y,
    Pixel,
}

impl MaskKind {
    pub(super) const ALL: [Self; 3] = [Self::X, Self::Y, Self::Pixel];

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::X => "X mask",
            Self::Y => "Y mask",
            Self::Pixel => "Pixel mask",
        }
    }

    pub(super) const fn attribute_id(self) -> wire::AttributeId {
        match self {
            Self::X => wire::AttributeId::XMask,
            Self::Y => wire::AttributeId::YMask,
            Self::Pixel => wire::AttributeId::PixelMask,
        }
    }

    pub(super) const fn from_attribute_id(id: wire::AttributeId) -> Option<Self> {
        match id {
            wire::AttributeId::XMask => Some(Self::X),
            wire::AttributeId::YMask => Some(Self::Y),
            wire::AttributeId::PixelMask => Some(Self::Pixel),
            _ => None,
        }
    }

    pub(super) const fn edit_target(self) -> EditTarget {
        match self {
            Self::X => EditTarget::XMask,
            Self::Y => EditTarget::YMask,
            Self::Pixel => EditTarget::PixelMask,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AttributeKind {
    Bias(configuration::BiasField),
    Mask(MaskKind),
    MaskIntersectionOnly,
    EnableExternalTrigger,
    Clock,
    RateLimiter,
    EnableOutput,
    RingBufferLength,
    RingLength,
    ParallelSubmissions,
    IteratorTimeout,
    RawPackets,
    SerialSelector,
    AddressSelector,
    IteratorMaximumRawPackets,
    DeviceSerial,
    SensorWidth,
    SensorHeight,
    DeviceName,
    Connection,
    TemperatureCelsius,
    Illuminance,
    Backlog,
    Overflow,
    SystemTime,
    RawPacketsReceived,
    DroppedPackets,
    CurrentSensorTime,
    ClearBacklog,
}

impl AttributeKind {
    pub(super) const fn from_id(id: wire::AttributeId) -> Option<Self> {
        Some(match id {
            wire::AttributeId::Unknown => return None,
            wire::AttributeId::BiasPr => Self::Bias(configuration::BiasField::Pr),
            wire::AttributeId::BiasFo => Self::Bias(configuration::BiasField::Fo),
            wire::AttributeId::BiasHpf => Self::Bias(configuration::BiasField::Hpf),
            wire::AttributeId::BiasDiffOn => Self::Bias(configuration::BiasField::DiffOn),
            wire::AttributeId::BiasDiff => Self::Bias(configuration::BiasField::Diff),
            wire::AttributeId::BiasDiffOff => Self::Bias(configuration::BiasField::DiffOff),
            wire::AttributeId::BiasInv => Self::Bias(configuration::BiasField::Inv),
            wire::AttributeId::BiasRefr => Self::Bias(configuration::BiasField::Refr),
            wire::AttributeId::BiasReqpuy => Self::Bias(configuration::BiasField::Reqpuy),
            wire::AttributeId::BiasReqpux => Self::Bias(configuration::BiasField::Reqpux),
            wire::AttributeId::BiasSendreqpdy => Self::Bias(configuration::BiasField::Sendreqpdy),
            wire::AttributeId::BiasUnknown1 => Self::Bias(configuration::BiasField::Unknown1),
            wire::AttributeId::BiasUnknown2 => Self::Bias(configuration::BiasField::Unknown2),
            wire::AttributeId::XMask => Self::Mask(MaskKind::X),
            wire::AttributeId::YMask => Self::Mask(MaskKind::Y),
            wire::AttributeId::PixelMask => Self::Mask(MaskKind::Pixel),
            wire::AttributeId::MaskIntersectionOnly => Self::MaskIntersectionOnly,
            wire::AttributeId::EnableExternalTrigger => Self::EnableExternalTrigger,
            wire::AttributeId::Clock => Self::Clock,
            wire::AttributeId::RateLimiter => Self::RateLimiter,
            wire::AttributeId::EnableOutput => Self::EnableOutput,
            wire::AttributeId::RingBufferLength => Self::RingBufferLength,
            wire::AttributeId::RingLength => Self::RingLength,
            wire::AttributeId::ParallelSubmissions => Self::ParallelSubmissions,
            wire::AttributeId::IteratorTimeout => Self::IteratorTimeout,
            wire::AttributeId::RawPackets => Self::RawPackets,
            wire::AttributeId::SerialSelector => Self::SerialSelector,
            wire::AttributeId::AddressSelector => Self::AddressSelector,
            wire::AttributeId::IteratorMaximumRawPackets => Self::IteratorMaximumRawPackets,
            wire::AttributeId::DeviceSerial => Self::DeviceSerial,
            wire::AttributeId::SensorWidth => Self::SensorWidth,
            wire::AttributeId::SensorHeight => Self::SensorHeight,
            wire::AttributeId::DeviceName => Self::DeviceName,
            wire::AttributeId::Connection => Self::Connection,
            wire::AttributeId::TemperatureCelsius => Self::TemperatureCelsius,
            wire::AttributeId::Illuminance => Self::Illuminance,
            wire::AttributeId::Backlog => Self::Backlog,
            wire::AttributeId::Overflow => Self::Overflow,
            wire::AttributeId::SystemTime => Self::SystemTime,
            wire::AttributeId::RawPacketsReceived => Self::RawPacketsReceived,
            wire::AttributeId::DroppedPackets => Self::DroppedPackets,
            wire::AttributeId::CurrentSensorTime => Self::CurrentSensorTime,
            wire::AttributeId::ClearBacklog => Self::ClearBacklog,
        })
    }

    pub(super) const fn attribute_id(self) -> wire::AttributeId {
        match self {
            Self::Bias(field) => match field {
                configuration::BiasField::Pr => wire::AttributeId::BiasPr,
                configuration::BiasField::Fo => wire::AttributeId::BiasFo,
                configuration::BiasField::Hpf => wire::AttributeId::BiasHpf,
                configuration::BiasField::DiffOn => wire::AttributeId::BiasDiffOn,
                configuration::BiasField::Diff => wire::AttributeId::BiasDiff,
                configuration::BiasField::DiffOff => wire::AttributeId::BiasDiffOff,
                configuration::BiasField::Inv => wire::AttributeId::BiasInv,
                configuration::BiasField::Refr => wire::AttributeId::BiasRefr,
                configuration::BiasField::Reqpuy => wire::AttributeId::BiasReqpuy,
                configuration::BiasField::Reqpux => wire::AttributeId::BiasReqpux,
                configuration::BiasField::Sendreqpdy => wire::AttributeId::BiasSendreqpdy,
                configuration::BiasField::Unknown1 => wire::AttributeId::BiasUnknown1,
                configuration::BiasField::Unknown2 => wire::AttributeId::BiasUnknown2,
            },
            Self::Mask(mask) => mask.attribute_id(),
            Self::MaskIntersectionOnly => wire::AttributeId::MaskIntersectionOnly,
            Self::EnableExternalTrigger => wire::AttributeId::EnableExternalTrigger,
            Self::Clock => wire::AttributeId::Clock,
            Self::RateLimiter => wire::AttributeId::RateLimiter,
            Self::EnableOutput => wire::AttributeId::EnableOutput,
            Self::RingBufferLength => wire::AttributeId::RingBufferLength,
            Self::RingLength => wire::AttributeId::RingLength,
            Self::ParallelSubmissions => wire::AttributeId::ParallelSubmissions,
            Self::IteratorTimeout => wire::AttributeId::IteratorTimeout,
            Self::RawPackets => wire::AttributeId::RawPackets,
            Self::SerialSelector => wire::AttributeId::SerialSelector,
            Self::AddressSelector => wire::AttributeId::AddressSelector,
            Self::IteratorMaximumRawPackets => wire::AttributeId::IteratorMaximumRawPackets,
            Self::DeviceSerial => wire::AttributeId::DeviceSerial,
            Self::SensorWidth => wire::AttributeId::SensorWidth,
            Self::SensorHeight => wire::AttributeId::SensorHeight,
            Self::DeviceName => wire::AttributeId::DeviceName,
            Self::Connection => wire::AttributeId::Connection,
            Self::TemperatureCelsius => wire::AttributeId::TemperatureCelsius,
            Self::Illuminance => wire::AttributeId::Illuminance,
            Self::Backlog => wire::AttributeId::Backlog,
            Self::Overflow => wire::AttributeId::Overflow,
            Self::SystemTime => wire::AttributeId::SystemTime,
            Self::RawPacketsReceived => wire::AttributeId::RawPacketsReceived,
            Self::DroppedPackets => wire::AttributeId::DroppedPackets,
            Self::CurrentSensorTime => wire::AttributeId::CurrentSensorTime,
            Self::ClearBacklog => wire::AttributeId::ClearBacklog,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Bias(field) => bias_field_label(field),
            Self::Mask(mask) => mask.label(),
            Self::MaskIntersectionOnly => "mask intersection only",
            Self::EnableExternalTrigger => "external trigger",
            Self::Clock => "clock",
            Self::RateLimiter => "rate limiter",
            Self::EnableOutput => "event output",
            Self::RingBufferLength => "ring buffer length",
            Self::RingLength => "ring length",
            Self::ParallelSubmissions => "parallel submissions",
            Self::IteratorTimeout => "iterator timeout",
            Self::RawPackets => "raw packets",
            Self::SerialSelector => "serial selector",
            Self::AddressSelector => "address selector",
            Self::IteratorMaximumRawPackets => "iterator maximum raw packets",
            Self::DeviceSerial => "device serial",
            Self::SensorWidth => "sensor width",
            Self::SensorHeight => "sensor height",
            Self::DeviceName => "device name",
            Self::Connection => "connection",
            Self::TemperatureCelsius => "temperature",
            Self::Illuminance => "illuminance",
            Self::Backlog => "backlog",
            Self::Overflow => "overflow",
            Self::SystemTime => "system time",
            Self::RawPacketsReceived => "raw packets received",
            Self::DroppedPackets => "dropped packets",
            Self::CurrentSensorTime => "current sensor time",
            Self::ClearBacklog => "clear backlog",
        }
    }
}

pub(super) const fn bias_field_label(field: configuration::BiasField) -> &'static str {
    match field {
        configuration::BiasField::Pr => "pr",
        configuration::BiasField::Fo => "fo",
        configuration::BiasField::Hpf => "hpf",
        configuration::BiasField::DiffOn => "ON threshold bias (diff_on)",
        configuration::BiasField::Diff => "diff",
        configuration::BiasField::DiffOff => "OFF threshold bias (diff_off)",
        configuration::BiasField::Inv => "inv",
        configuration::BiasField::Refr => "refr",
        configuration::BiasField::Reqpuy => "reqpuy",
        configuration::BiasField::Reqpux => "reqpux",
        configuration::BiasField::Sendreqpdy => "sendreqpdy",
        configuration::BiasField::Unknown1 => "unknown_1",
        configuration::BiasField::Unknown2 => "unknown_2",
    }
}

pub(super) fn attribute_label(id: wire::AttributeId) -> Result<&'static str, String> {
    if let Some(mask) = MaskKind::from_attribute_id(id) {
        return Ok(mask.label());
    }
    AttributeKind::from_id(id)
        .map(AttributeKind::label)
        .ok_or_else(|| {
            format!(
                "Attribute {} is not a recognized camera field.",
                id.raw_value()
            )
        })
}

pub(super) fn device_model_label(model: wire::DeviceModel) -> &'static str {
    match model {
        wire::DeviceModel::PropheseeEvk4 => "Prophesee EVK4",
        wire::DeviceModel::PropheseeEvk3Hd => "Prophesee EVK3 HD",
        wire::DeviceModel::Unknown => "Unknown",
    }
}

pub(super) fn readback_mode_label(mode: wire::ReadbackMode) -> &'static str {
    match mode {
        wire::ReadbackMode::Unknown => "Unknown",
        wire::ReadbackMode::DeviceReadback => "Device readback",
        wire::ReadbackMode::ApplicationShadow => "Application shadow",
        wire::ReadbackMode::Unavailable => "Unavailable",
    }
}

pub(super) const TRANSPORT_FIELDS: [wire::AttributeId; 8] = [
    wire::AttributeId::RingBufferLength,
    wire::AttributeId::RingLength,
    wire::AttributeId::ParallelSubmissions,
    wire::AttributeId::IteratorMaximumRawPackets,
    wire::AttributeId::IteratorTimeout,
    wire::AttributeId::RawPackets,
    wire::AttributeId::SerialSelector,
    wire::AttributeId::AddressSelector,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditTarget {
    Bias(wire::AttributeId),
    XMask,
    YMask,
    PixelMask,
    RatePeriod,
    RateMaximum,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ConfigurationRequest {
    pub(super) session_generation: u64,
    pub(super) request_id: u64,
}

impl ConfigurationRequest {
    pub(super) fn new(session_generation: u64, request_id: u64) -> Self {
        Self {
            session_generation,
            request_id,
        }
    }

    fn from_snapshot(pending: (u64, u64)) -> Self {
        Self::new(pending.0, pending.1)
    }
}

#[derive(Clone, Debug)]
pub(super) enum AppliedConfiguration<C> {
    Unconfirmed(C),
    Confirmed(C),
}

impl<C> AppliedConfiguration<C> {
    fn configuration(&self) -> &C {
        match self {
            Self::Unconfirmed(configuration) | Self::Confirmed(configuration) => configuration,
        }
    }

    fn confirmed(&self) -> Option<&C> {
        match self {
            Self::Confirmed(configuration) => Some(configuration),
            Self::Unconfirmed(_) => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) enum ConfigurationRequestPhase<C> {
    #[default]
    Idle,
    Pending {
        request: ConfigurationRequest,
        expected: C,
    },
    Submitted {
        request: ConfigurationRequest,
        expected: C,
    },
    Failed {
        request: ConfigurationRequest,
        error: String,
    },
}

impl<C: Clone> ConfigurationRequestPhase<C> {
    fn active(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Pending { request, .. } | Self::Submitted { request, .. } => Some(*request),
            Self::Idle | Self::Failed { .. } => None,
        }
    }

    fn pending(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Pending { request, .. } => Some(*request),
            Self::Idle | Self::Submitted { .. } | Self::Failed { .. } => None,
        }
    }

    fn submitted(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Submitted { request, .. } => Some(*request),
            Self::Idle | Self::Pending { .. } | Self::Failed { .. } => None,
        }
    }

    fn failed(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Failed { request, .. } => Some(*request),
            Self::Idle | Self::Pending { .. } | Self::Submitted { .. } => None,
        }
    }

    fn expected(&self) -> Option<&C> {
        match self {
            Self::Pending { expected, .. } | Self::Submitted { expected, .. } => Some(expected),
            Self::Idle | Self::Failed { .. } => None,
        }
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Failed { error, .. } => Some(error),
            Self::Idle | Self::Pending { .. } | Self::Submitted { .. } => None,
        }
    }

    fn begin(&mut self, request: ConfigurationRequest, expected: C) -> Option<C> {
        let previous = self.expected().cloned();
        *self = Self::Pending { request, expected };
        previous
    }

    fn submit(&mut self, request: ConfigurationRequest, expected: C) {
        if self.active().is_some_and(|active| active != request) {
            return;
        }
        *self = Self::Submitted { request, expected };
    }

    fn acknowledge(&mut self) -> Option<C> {
        let expected = self.expected().cloned();
        *self = Self::Idle;
        expected
    }

    fn fail(&mut self, request: ConfigurationRequest, error: String) {
        if self.active().is_some_and(|active| active != request) {
            return;
        }
        *self = Self::Failed { request, error };
    }

    fn interrupt(&mut self, pending_error: String, submitted_error: String) -> bool {
        match self {
            Self::Pending { request, .. } => {
                let request = *request;
                *self = Self::Failed {
                    request,
                    error: pending_error,
                };
                true
            }
            Self::Submitted { request, .. } => {
                let request = *request;
                *self = Self::Failed {
                    request,
                    error: submitted_error,
                };
                true
            }
            Self::Idle | Self::Failed { .. } => false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) enum ConfigurationSession<C> {
    #[default]
    Unavailable,
    Ready {
        generation: u64,
        applied: AppliedConfiguration<C>,
        draft: C,
        request: ConfigurationRequestPhase<C>,
        notice: Option<String>,
    },
}

impl<C: Clone + PartialEq> ConfigurationSession<C> {
    fn generation(&self) -> Option<u64> {
        match self {
            Self::Unavailable => None,
            Self::Ready { generation, .. } => Some(*generation),
        }
    }

    fn draft(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready { draft, .. } => Some(draft),
        }
    }

    fn applied(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready { applied, .. } => applied.confirmed(),
        }
    }

    fn baseline(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                applied, request, ..
            } => Some(
                request
                    .expected()
                    .unwrap_or_else(|| applied.configuration()),
            ),
        }
    }

    pub(super) fn request(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.active(),
        }
    }

    fn pending(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.pending(),
        }
    }

    fn submitted(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.submitted(),
        }
    }

    fn failed(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.failed(),
        }
    }

    pub(super) fn expected(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.expected(),
        }
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                request, notice, ..
            } => request.error().or(notice.as_deref()),
        }
    }

    fn dirty(&self) -> bool {
        match self {
            Self::Unavailable => false,
            Self::Ready { draft, .. } => self.baseline().is_some_and(|baseline| draft != baseline),
        }
    }

    pub(super) fn set_draft(&mut self, draft: C) {
        if let Self::Ready { draft: current, .. } = self {
            *current = draft;
        }
    }

    pub(super) fn set_notice(&mut self, notice: Option<String>) {
        if let Self::Ready {
            notice: current, ..
        } = self
        {
            *current = notice;
        }
    }

    fn set_error(&mut self, error: String) {
        if let Self::Ready {
            request, notice, ..
        } = self
        {
            match request {
                ConfigurationRequestPhase::Failed { error: current, .. } => *current = error,
                _ => *notice = Some(error),
            }
        }
    }

    fn confirm_applied(&mut self, configuration: C) {
        if let Self::Ready { applied, .. } = self {
            *applied = AppliedConfiguration::Confirmed(configuration);
        }
    }

    fn begin(&mut self, request: ConfigurationRequest, expected: C) -> Option<C> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                request: current, ..
            } => current.begin(request, expected),
        }
    }

    fn submit(&mut self, request: ConfigurationRequest, expected: C) {
        if let Self::Ready {
            request: current, ..
        } = self
        {
            current.submit(request, expected);
        }
    }

    fn acknowledge(&mut self, acknowledged: C) -> Option<C> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                applied,
                request,
                notice,
                ..
            } => {
                let expected = request.acknowledge();
                *applied = AppliedConfiguration::Confirmed(acknowledged);
                *notice = None;
                expected
            }
        }
    }

    fn fail(&mut self, request: ConfigurationRequest, error: String) {
        if let Self::Ready {
            request: current,
            notice,
            ..
        } = self
        {
            current.fail(request, error);
            *notice = None;
        }
    }

    fn interrupt(&mut self, pending_error: String, submitted_error: String) -> bool {
        match self {
            Self::Unavailable => false,
            Self::Ready {
                request, notice, ..
            } => {
                let interrupted = request.interrupt(pending_error, submitted_error);
                if interrupted {
                    *notice = None;
                }
                interrupted
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CorrelationKind {
    Sensor,
    Display,
}

struct CorrelationSnapshot<'a, C> {
    kind: CorrelationKind,
    identity: ConfigurationRequest,
    requested: &'a C,
    pending_from_snapshot: Option<ConfigurationRequest>,
    acknowledged: Option<&'a C>,
    apply_status: wire::ApplyStatus,
    request_id: u64,
    acknowledged_request_id: u64,
    state_error: Option<&'a str>,
    configuration_error: Option<&'a str>,
    submission_returned: bool,
    accepted_terminal: bool,
    session_active: bool,
    superseded_message: &'static str,
    rejected_message: &'static str,
    pending_ended_message: &'static str,
}

fn correlate_configuration_snapshot<C: Clone + PartialEq>(
    session: &mut ConfigurationSession<C>,
    observation: CorrelationSnapshot<'_, C>,
) {
    let active_request = session.request();
    let incoming_request = observation.pending_from_snapshot.or_else(|| {
        active_request
            .filter(|previous| {
                previous.session_generation == observation.identity.session_generation
                    && previous.request_id < observation.request_id
            })
            .map(|_| observation.identity)
    });
    if let Some(request) = incoming_request
        && request == observation.identity
        && active_request != Some(request)
    {
        if active_request.is_some_and(|previous| previous != request) {
            let previous_configuration = session.expected().cloned();
            session.set_error(observation.superseded_message.to_owned());
            if session.draft() == previous_configuration.as_ref() {
                session.set_draft(observation.requested.clone());
            }
        }
        session.begin(request, observation.requested.clone());
    }
    let newer_local_request = session
        .request()
        .is_some_and(|request| request != observation.identity);
    let newer_snapshot_request = observation
        .pending_from_snapshot
        .is_some_and(|request| request != observation.identity);
    if !newer_local_request && !newer_snapshot_request {
        let submission_eligible = observation.submission_returned
            && observation.request_id != 0
            && observation.acknowledged_request_id <= observation.request_id
            && match observation.kind {
                CorrelationKind::Sensor => {
                    session.request() == Some(observation.identity) || session.request().is_none()
                }
                CorrelationKind::Display => session.pending() == Some(observation.identity),
            };
        if submission_eligible {
            let submitted = session
                .expected()
                .cloned()
                .unwrap_or_else(|| observation.requested.clone());
            session.submit(observation.identity, submitted);
            session.set_notice(None);
        } else if observation.accepted_terminal
            && observation.request_id != 0
            && observation.acknowledged_request_id == observation.request_id
            && observation.acknowledged.is_some()
        {
            let was_dirty = session.dirty();
            if let Some(acknowledged) = observation.acknowledged.cloned() {
                let requested = session
                    .acknowledge(acknowledged.clone())
                    .or_else(|| Some(observation.requested.clone()));
                if requested
                    .as_ref()
                    .is_some_and(|requested| session.draft() == Some(requested))
                    || !was_dirty
                {
                    session.set_draft(acknowledged);
                }
            }
        } else if matches!(
            observation.apply_status,
            wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
        ) && observation.acknowledged_request_id <= observation.request_id
            && (session.request() == Some(observation.identity) || session.request().is_none())
        {
            let error = observation
                .state_error
                .or(observation.configuration_error)
                .unwrap_or(observation.rejected_message)
                .to_owned();
            session.fail(observation.identity, error);
        } else if observation.apply_status == wire::ApplyStatus::Pending
            && session.pending() == Some(observation.identity)
            && observation.pending_from_snapshot != Some(observation.identity)
            && observation.configuration_error.is_some()
        {
            session.fail(
                observation.identity,
                observation
                    .configuration_error
                    .unwrap_or_default()
                    .to_owned(),
            );
        }
    }
    if session.pending().is_some()
        && !observation.session_active
        && let Some(pending) = session.pending()
    {
        session.fail(
            pending,
            observation
                .configuration_error
                .unwrap_or(observation.pending_ended_message)
                .to_owned(),
        );
    }
    if let Some(error) = observation.configuration_error {
        session.set_error(error.to_owned());
    }
    if !session.dirty()
        && session.request().is_none()
        && let Some(acknowledged) = observation.acknowledged
    {
        session.confirm_applied(acknowledged.clone());
        session.set_draft(acknowledged.clone());
    }
}

#[derive(Clone, Debug)]
pub(super) struct ConfigurationControls<C> {
    pub(super) session: ConfigurationSession<C>,
}

impl<C> Default for ConfigurationControls<C> {
    fn default() -> Self {
        Self {
            session: ConfigurationSession::Unavailable,
        }
    }
}

impl<C: Clone + PartialEq> ConfigurationControls<C> {
    pub(super) fn dirty(&self) -> bool {
        self.session.dirty()
    }

    pub(super) fn generation(&self) -> Option<u64> {
        self.session.generation()
    }

    pub(super) fn applied(&self) -> Option<&C> {
        self.session.applied()
    }

    pub(super) fn configuration(&self) -> Option<&C> {
        self.session.draft()
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.session.error()
    }

    pub(super) fn set_error(&mut self, error: String) {
        self.session.set_error(error);
    }

    #[cfg(test)]
    pub(super) fn pending_request(&self) -> Option<ConfigurationRequest> {
        self.session.pending()
    }

    pub(super) fn failed_request(&self) -> Option<ConfigurationRequest> {
        self.session.failed()
    }

    pub(super) fn submitted_request(&self) -> Option<ConfigurationRequest> {
        self.session.submitted()
    }

    pub(super) fn pending_for_ui(&self, snapshot: &Snapshot) -> Option<ConfigurationRequest> {
        self.session.pending().or_else(|| {
            snapshot
                .pending_configuration_request
                .map(ConfigurationRequest::from_snapshot)
        })
    }

    pub(super) fn clear(&mut self) {
        self.session = ConfigurationSession::Unavailable;
    }

    pub(super) fn rebase(&mut self, generation: u64, configuration: C, acknowledged: Option<C>) {
        self.session = ConfigurationSession::Ready {
            generation,
            applied: acknowledged.map_or_else(
                || AppliedConfiguration::Unconfirmed(configuration.clone()),
                AppliedConfiguration::Confirmed,
            ),
            draft: configuration,
            request: ConfigurationRequestPhase::Idle,
            notice: None,
        };
    }

    pub(super) fn begin_request(&mut self, request: ConfigurationRequest, configuration: C) {
        self.session.begin(request, configuration);
        self.session.set_notice(None);
    }

    fn submitted_result_matches(
        &self,
        snapshot: &Snapshot,
        result_returned: impl Fn(&configuration::ConfigurationState) -> bool,
    ) -> bool {
        let Some(request) = self.session.submitted() else {
            return true;
        };
        snapshot.configuration_state.as_ref().is_some_and(|state| {
            state.session_generation == request.session_generation
                && state.request_id == request.request_id
                && state.request_id != 0
                && state.acknowledged_request_id <= state.request_id
                && result_returned(state)
        })
    }
}

pub(super) type DeviceControlsController = ConfigurationControls<DeviceSensorConfiguration>;
pub(super) type DisplayControlsController =
    ConfigurationControls<configuration::VisualizationSettings>;

#[cfg(test)]
impl<C: Clone + PartialEq> ConfigurationControls<C> {
    pub(super) fn set_draft_for_test(&mut self, draft: C) {
        self.session.set_draft(draft);
    }

    pub(super) fn stage_pending_for_test(
        &mut self,
        request: ConfigurationRequest,
        configuration: C,
    ) {
        self.session.begin(request, configuration);
    }

    pub(super) fn stage_submitted_for_test(
        &mut self,
        request: ConfigurationRequest,
        configuration: C,
    ) {
        self.session.submit(request, configuration);
    }
}

pub(super) struct PreparedConfigurationRequest {
    pub(super) state: configuration::ConfigurationState,
    pub(super) expected: ConfigurationRequest,
    pub(super) requested: DeviceSensorConfiguration,
}

#[allow(clippy::large_enum_variant)]
pub(super) enum PreparedConfigurationAction {
    Sensor(PreparedConfigurationRequest),
    HotPixelMask {
        request: PreparedConfigurationRequest,
        application: HotPixelMaskApplication,
    },
    Reopen(PreparedConfigurationRequest),
}

pub(super) struct PreparedDisplayRequest {
    pub(super) state: configuration::ConfigurationState,
    pub(super) expected: ConfigurationRequest,
    pub(super) requested: configuration::VisualizationSettings,
}

impl DeviceControlsController {
    pub(super) fn sync(&mut self, snapshot: &Snapshot) {
        let Some(state) = snapshot
            .configuration_state
            .as_ref()
            .filter(|_| snapshot.source == Some(crate::capture_protocol::Source::Camera))
        else {
            self.sync_without_camera_configuration(snapshot);
            return;
        };
        let generation = state.session_generation;
        if self.generation() != Some(generation) {
            self.rebase(
                generation,
                state.requested.clone(),
                snapshot.acknowledged_configuration.clone(),
            );
        }
        let observation = CorrelationSnapshot {
            kind: CorrelationKind::Sensor,
            identity: ConfigurationRequest::new(generation, state.request_id),
            requested: &state.requested,
            pending_from_snapshot: snapshot
                .pending_configuration_request
                .map(ConfigurationRequest::from_snapshot),
            acknowledged: snapshot.acknowledged_configuration.as_ref(),
            apply_status: state.apply_status,
            request_id: state.request_id,
            acknowledged_request_id: state.acknowledged_request_id,
            state_error: state.error.as_deref(),
            configuration_error: snapshot.configuration_error.as_deref(),
            submission_returned: sensor_submission_returned(state),
            accepted_terminal: matches!(
                state.apply_status,
                wire::ApplyStatus::AppliedUnverified | wire::ApplyStatus::VerifiedReadback
            ),
            session_active: snapshot.phase == Phase::Running && snapshot.camera_ready,
            superseded_message: "A newer configuration request replaced this one. Waiting for it to finish.",
            rejected_message: "The camera rejected the configuration request.",
            pending_ended_message: "Camera session ended before the configuration submission was confirmed. The last acknowledged configuration is retained.",
        };
        correlate_configuration_snapshot(&mut self.session, observation);
    }

    pub(super) fn sync_without_camera_configuration(&mut self, snapshot: &Snapshot) {
        if self.session.generation().is_none() {
            self.clear();
            return;
        }
        let interrupted = self.session.interrupt(
            snapshot.configuration_error.clone().unwrap_or_else(|| {
                "Camera disconnected before the configuration submission was confirmed. The last acknowledged configuration is retained.".into()
            }),
            "Camera session ended while a submitted configuration remained unverified. The last acknowledged configuration is retained.".into(),
        );
        if !interrupted && let Some(error) = snapshot.configuration_error.as_ref() {
            self.session.set_error(error.clone());
        }
    }

    pub(super) fn may_submit_after_result(&self, snapshot: &Snapshot) -> bool {
        self.submitted_result_matches(snapshot, sensor_submission_returned)
    }

    pub(super) fn requested_live_configuration(
        &self,
        snapshot: &Snapshot,
    ) -> Option<DeviceSensorConfiguration> {
        let current = &snapshot.configuration_state.as_ref()?.requested;
        let mut requested = self.session.draft().cloned()?;
        set_open_time_fields(&mut requested, current);
        Some(requested)
    }

    pub(super) fn requested_reopen_configuration(
        &self,
        snapshot: &Snapshot,
    ) -> Option<DeviceSensorConfiguration> {
        let current = &snapshot.configuration_state.as_ref()?.requested;
        let mut requested = current.clone();
        set_open_time_fields(&mut requested, self.session.draft()?);
        Some(requested)
    }

    pub(super) fn may_apply_live(&self, snapshot: &Snapshot) -> bool {
        if !writes_allowed(snapshot)
            || snapshot.pending_camera_reopen
            || self.pending_for_ui(snapshot).is_some()
            || !self.may_submit_after_result(snapshot)
        {
            return false;
        }
        let Some(state) = snapshot.configuration_state.as_ref() else {
            return false;
        };
        self.generation() == Some(state.session_generation)
            && self.dirty()
            && self
                .requested_live_configuration(snapshot)
                .is_some_and(|requested| requested != state.requested)
    }

    pub(super) fn may_apply_reopen(&self, snapshot: &Snapshot) -> bool {
        if !writes_allowed(snapshot)
            || snapshot.pending_camera_reopen
            || self.pending_for_ui(snapshot).is_some()
            || !self.may_submit_after_result(snapshot)
        {
            return false;
        }
        let (Some(state), Some(capabilities)) = (
            snapshot.configuration_state.as_ref(),
            snapshot.device_capabilities.as_ref(),
        ) else {
            return false;
        };
        if self.generation() != Some(state.session_generation)
            || !native_reopen_profile_available(capabilities)
        {
            return false;
        }
        let Some(live_requested) = self.requested_live_configuration(snapshot) else {
            return false;
        };
        if live_requested != state.requested {
            return false;
        }
        let Some(requested) = self.requested_reopen_configuration(snapshot) else {
            return false;
        };
        configuration::validate_reopen_sensor_configuration(
            &state.requested,
            &requested,
            capabilities,
        )
        .is_ok()
    }

    pub(super) fn preset_checkpoint_available(&self, snapshot: &Snapshot) -> Result<(), String> {
        if !writes_allowed(snapshot) {
            return Err(
                "Preset save/load requires a ready camera with recording confirmed idle.".into(),
            );
        }
        if snapshot.pending_camera_reopen
            || self.pending_for_ui(snapshot).is_some()
            || !self.may_submit_after_result(snapshot)
        {
            return Err(
                "Wait for the pending camera operation before saving or loading a preset.".into(),
            );
        }
        snapshot
            .configuration_state
            .as_ref()
            .filter(|state| self.generation() == Some(state.session_generation))
            .ok_or_else(|| "Wait for the current camera configuration.".to_string())?;
        self.session
            .draft()
            .ok_or_else(|| "Camera draft is unavailable.".to_string())?;
        Ok(())
    }

    pub(super) fn preset_checkpoint(
        &self,
        snapshot: &Snapshot,
    ) -> Result<PresetDraftCheckpoint, String> {
        self.preset_checkpoint_available(snapshot)?;
        let state = snapshot
            .configuration_state
            .as_ref()
            .filter(|state| self.generation() == Some(state.session_generation))
            .ok_or_else(|| "Wait for the current camera configuration.".to_string())?;
        Ok(PresetDraftCheckpoint {
            session_generation: state.session_generation,
            request_id: state.request_id,
            draft: self
                .session
                .draft()
                .cloned()
                .ok_or_else(|| "Camera draft is unavailable.".to_string())?,
        })
    }

    pub(super) fn stage_preset(
        &mut self,
        preset: &SensorPreset,
        checkpoint: &PresetDraftCheckpoint,
        snapshot: &Snapshot,
        expert_raw_thresholds: bool,
    ) -> Result<(), String> {
        let current = self.preset_checkpoint(snapshot)?;
        if current.session_generation != checkpoint.session_generation
            || current.request_id != checkpoint.request_id
            || current.draft != checkpoint.draft
        {
            return Err("The camera session or draft changed while loading. Load the preset again to review it against the current draft.".into());
        }
        let capabilities = snapshot
            .device_capabilities
            .as_ref()
            .ok_or_else(|| "Camera descriptors are unavailable.".to_string())?;
        if preset.driver() != &PresetDriver::from_capabilities(capabilities)? {
            return Err("Preset driver identity does not match the current camera.".into());
        }
        let candidate = preset.configuration();
        let baseline = &snapshot
            .configuration_state
            .as_ref()
            .ok_or_else(|| "Camera configuration is unavailable.".to_string())?
            .requested;
        for id in
            std::iter::once(wire::AttributeId::BiasPr).chain(BIAS_FIELDS.iter().map(|(id, _)| *id))
        {
            if bias_value(candidate, id) == bias_value(baseline, id) {
                continue;
            }
            let field = configuration::BiasField::from_attribute_number(id.raw_value())
                .ok_or_else(|| format!("Attribute {} is not a bias field.", id.raw_value()))?;
            if matches!(id, wire::AttributeId::BiasPr | wire::AttributeId::BiasDiff) {
                return Err(format!(
                    "Preset changes read-only bias {}.",
                    bias_field_label(field)
                ));
            }
            let Some(value) = bias_value(candidate, id) else {
                return Err(format!(
                    "Preset bias {} is not a camera bias field.",
                    bias_field_label(field)
                ));
            };
            if let Some((minimum, maximum)) = bias_bounds(capabilities, id) {
                if !(minimum..=maximum).contains(&value) {
                    return Err(format!(
                        "Preset {} is outside the documented range {minimum}–{maximum}.",
                        bias_field_label(field)
                    ));
                }
            } else if !(expert_raw_thresholds
                && raw_threshold_descriptor(capabilities, id).is_some())
            {
                return Err(format!(
                    "Preset changes {} without documented safe bounds. ON/OFF raw codes require explicit expert entry opt-in before loading.",
                    bias_field_label(field)
                ));
            }
        }
        for mask in MaskKind::ALL {
            let id = AttributeKind::Mask(mask).attribute_id();
            let changed = match mask {
                MaskKind::X => candidate.x_mask != baseline.x_mask,
                MaskKind::Y => candidate.y_mask != baseline.y_mask,
                MaskKind::Pixel => candidate.pixel_mask != baseline.pixel_mask,
            };
            if changed
                && !capabilities
                    .attributes
                    .iter()
                    .any(|attribute| attribute.id == id && descriptor_live_writable(attribute))
            {
                return Err(format!(
                    "Preset changes unavailable or read-only field {}.",
                    attribute_label(id)?
                ));
            }
        }
        for (id, changed) in [
            (
                AttributeKind::MaskIntersectionOnly.attribute_id(),
                candidate.mask_intersection_only != baseline.mask_intersection_only,
            ),
            (
                AttributeKind::EnableOutput.attribute_id(),
                candidate.enable_output != baseline.enable_output,
            ),
        ] {
            if changed
                && !capabilities
                    .attributes
                    .iter()
                    .any(|attribute| attribute.id == id && descriptor_live_writable(attribute))
            {
                return Err(format!(
                    "Preset changes unavailable or read-only field {}.",
                    attribute_label(id)?
                ));
            }
        }
        let mut reopen = baseline.clone();
        set_open_time_fields(&mut reopen, candidate);
        configuration::validate_reopen_sensor_configuration(baseline, &reopen, capabilities)
            .map_err(|error| error.to_string())?;
        SensorPreset::from_draft(
            preset.name().to_owned(),
            preset.driver().clone(),
            candidate.clone(),
        )?;
        self.session.set_draft(candidate.clone());
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn set_bias(
        &mut self,
        id: wire::AttributeId,
        value: i16,
        capabilities: &Evk4DeviceCapabilities,
    ) -> Result<(), String> {
        if id == wire::AttributeId::BiasPr {
            return Err(
                "BiasPr is omitted until its applicability to the detected sensor is verified."
                    .into(),
            );
        }
        if id == wire::AttributeId::BiasDiff {
            return Err("BiasDiff is a shared threshold reference and stays read-only in this control surface.".into());
        }
        if !(MIN_BIAS_REGISTER..=MAX_BIAS_REGISTER).contains(&value) {
            return Err("Raw driver bias registers are unsigned 8-bit values. Enter 0–255.".into());
        }
        let (minimum, maximum) = bias_bounds(capabilities, id).ok_or_else(|| {
            "This bias is read-only until matching native-driver documentation supplies safe bounds.".to_string()
        })?;
        if value < minimum || value > maximum {
            return Err(format!(
                "Value must be within the reported range {minimum}–{maximum}."
            ));
        }
        let mut candidate = self
            .session
            .draft()
            .cloned()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        set_bias_value(&mut candidate, id, value)?;
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|error| error.to_string())?;
        self.session.set_draft(candidate);
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn set_expert_raw_threshold(
        &mut self,
        snapshot: &Snapshot,
        id: wire::AttributeId,
        value: i16,
    ) -> Result<(), String> {
        if !matches!(
            id,
            wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff
        ) {
            return Err(
                "Expert raw entry is limited to the ON and OFF threshold registers.".into(),
            );
        }
        if !(MIN_BIAS_REGISTER..=MAX_BIAS_REGISTER).contains(&value) {
            return Err("Enter an unsigned 8-bit raw register code from 0 to 255.".into());
        }
        if !snapshot
            .configuration_state
            .as_ref()
            .is_some_and(|state| self.generation() == Some(state.session_generation))
        {
            return Err(
                "Camera configuration generation is stale. Wait for the fresh session state."
                    .into(),
            );
        }
        if snapshot.pending_camera_reopen || self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding camera configuration operation before editing.".into(),
            );
        }
        if !self.may_submit_after_result(snapshot) {
            return Err(
                "A matching camera driver-call return is required before editing another request."
                    .into(),
            );
        }
        let descriptor_available = snapshot
            .device_capabilities
            .as_ref()
            .is_some_and(|capabilities| raw_threshold_descriptor(capabilities, id).is_some());
        if !descriptor_available {
            return Err("The native driver has not published a separate raw-register representation bound for this threshold.".into());
        }
        self.update_when_writable(snapshot, |configuration| match id {
            wire::AttributeId::BiasDiffOn => configuration.biases.diff_on = value,
            wire::AttributeId::BiasDiffOff => configuration.biases.diff_off = value,
            _ => {}
        })
    }

    pub(super) fn set_mask(&mut self, target: EditTarget, text: &str) -> Result<(), String> {
        let mask = target.mask_kind().ok_or("Not a mask field.")?;
        let mut candidate = self
            .session
            .draft()
            .cloned()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        let words = parse_mask_words(text, mask_length(mask.edit_target()))?;
        match mask {
            MaskKind::X => candidate.x_mask = words,
            MaskKind::Y => candidate.y_mask = words,
            MaskKind::Pixel => candidate.pixel_mask = words,
        }
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|error| error.to_string())?;
        self.session.set_draft(candidate);
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn update(
        &mut self,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) -> Result<(), String> {
        let mut candidate = self
            .session
            .draft()
            .cloned()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        update(&mut candidate);
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|error| error.to_string())?;
        self.session.set_draft(candidate);
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn update_when_writable(
        &mut self,
        snapshot: &Snapshot,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) -> Result<(), String> {
        if !writes_allowed(snapshot) {
            return Err(
                "Sensor writes are locked by the active source or live recording state.".into(),
            );
        }
        self.update(update)
    }

    pub(super) fn revert(&mut self) -> Result<(), String> {
        let acknowledged = self
            .applied()
            .cloned()
            .ok_or_else(|| "No confirmed configuration is available to revert to.".to_string())?;
        self.session.set_draft(acknowledged);
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn stage_driver_defaults(&mut self, snapshot: &Snapshot) -> Result<(), String> {
        if !writes_allowed(snapshot) {
            return Err("Driver defaults can only be staged for a ready camera while recording is confirmed idle.".into());
        }
        if self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding submission status before staging defaults.".into(),
            );
        }
        let capabilities = snapshot
            .device_capabilities
            .as_ref()
            .ok_or_else(|| "Camera attribute descriptors are unavailable.".to_string())?;
        let mut candidate = self
            .session
            .draft()
            .cloned()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        let previous = candidate.clone();
        let defaults = default_configuration_from_descriptors(capabilities);
        for (id, _) in BIAS_FIELDS {
            if !has_driver_default(capabilities, id) {
                continue;
            }
            let Some((minimum, maximum)) = bias_bounds(capabilities, id) else {
                continue;
            };
            if let Some(value) = bias_value(&defaults, id)
                && (minimum..=maximum).contains(&value)
            {
                set_bias_value(&mut candidate, id, value)?;
            }
        }
        for id in [
            wire::AttributeId::XMask,
            wire::AttributeId::YMask,
            wire::AttributeId::PixelMask,
        ] {
            if !has_driver_default(capabilities, id) {
                continue;
            }
            match id {
                wire::AttributeId::XMask => candidate.x_mask.clone_from(&defaults.x_mask),
                wire::AttributeId::YMask => candidate.y_mask.clone_from(&defaults.y_mask),
                wire::AttributeId::PixelMask => {
                    candidate.pixel_mask.clone_from(&defaults.pixel_mask)
                }
                _ => continue,
            }
        }
        for id in [
            wire::AttributeId::MaskIntersectionOnly,
            wire::AttributeId::EnableExternalTrigger,
            wire::AttributeId::EnableOutput,
        ] {
            if !has_driver_default(capabilities, id) {
                continue;
            }
            match id {
                wire::AttributeId::MaskIntersectionOnly => {
                    candidate.mask_intersection_only = defaults.mask_intersection_only
                }
                wire::AttributeId::EnableExternalTrigger => {
                    candidate.enable_external_trigger = defaults.enable_external_trigger
                }
                wire::AttributeId::EnableOutput => candidate.enable_output = defaults.enable_output,
                _ => continue,
            }
        }
        if has_driver_default(capabilities, wire::AttributeId::Clock) {
            candidate.clock = defaults.clock;
        }
        if let Some(rate_descriptor) = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::RateLimiter)
            .filter(|attribute| {
                !requires_reopen(attribute.id)
                    && descriptor_live_writable(attribute)
                    && matches!(
                        attribute.default_provenance,
                        wire::DefaultProvenance::DriverFactory
                            | wire::DefaultProvenance::DriverCompiledConfiguration
                    )
            })
        {
            if rate_descriptor.default_is_absent {
                candidate.rate_limiter = None;
            } else if rate_descriptor.default_value.is_some() {
                candidate.rate_limiter = defaults.rate_limiter;
            }
        }
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|error| error.to_string())?;
        if candidate == previous {
            return Err(
                "No supported descriptor defaults are available. Unqualified biases and open-time settings are excluded.".into(),
            );
        }
        self.session.set_draft(candidate);
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn prepare_live_apply(
        &self,
        snapshot: &Snapshot,
    ) -> Result<PreparedConfigurationAction, String> {
        self.prepare_apply(snapshot, None)
    }

    pub(super) fn prepare_hot_pixel_mask_apply(
        &self,
        snapshot: &Snapshot,
        application: HotPixelMaskApplication,
    ) -> Result<PreparedConfigurationAction, String> {
        self.prepare_apply(snapshot, Some(application))
    }

    fn prepare_apply(
        &self,
        snapshot: &Snapshot,
        calibration: Option<HotPixelMaskApplication>,
    ) -> Result<PreparedConfigurationAction, String> {
        if !writes_allowed(snapshot) {
            return Err("Camera sensor writes are unavailable for this source or while capture/recording is locked.".into());
        }
        if self.submitted_request().is_some() && !self.may_submit_after_result(snapshot) {
            return Err("A matching camera driver-call return is required before submitting another request.".into());
        }
        if self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Waiting for the outstanding configuration submission before another apply.".into(),
            );
        }
        if snapshot.pending_camera_reopen {
            return Err(
                "Wait for the outstanding camera configuration operation before another apply."
                    .into(),
            );
        }
        if !self.dirty() {
            return Err("There are no camera-control changes to apply.".into());
        }
        let mut state = snapshot
            .configuration_state
            .clone()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        if self.generation() != Some(state.session_generation) {
            return Err(
                "Camera configuration generation changed. Wait for the fresh session state.".into(),
            );
        }
        let requested = self
            .requested_live_configuration(snapshot)
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        let mut retry_baseline = if state.request_id > state.acknowledged_request_id
            && matches!(
                state.apply_status,
                wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
            ) {
            snapshot.acknowledged_configuration.clone()
        } else {
            None
        };
        if let Some(baseline) = retry_baseline.as_mut() {
            set_open_time_fields(baseline, &state.requested);
        }
        let comparison = retry_baseline.as_ref().unwrap_or(&state.requested);
        if requested == *comparison {
            return Err("Open-time changes require Reconnect Camera. There are no live sensor changes to apply.".into());
        }
        state.requested = requested;
        configuration::validate_configuration_state(
            &state,
            Some(state.session_generation),
            None,
            None,
        )
        .map_err(|error| error.to_string())?;
        let expected = ConfigurationRequest::new(
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        let request = PreparedConfigurationRequest {
            requested: state.requested.clone(),
            state,
            expected,
        };
        Ok(match calibration {
            Some(application) => PreparedConfigurationAction::HotPixelMask {
                request,
                application,
            },
            None => PreparedConfigurationAction::Sensor(request),
        })
    }

    pub(super) fn prepare_reopen(
        &self,
        snapshot: &Snapshot,
    ) -> Result<PreparedConfigurationAction, String> {
        if !writes_allowed(snapshot) {
            return Err(
                "Camera reopen requires a live camera with reopen support and recording confirmed idle.".into(),
            );
        }
        if snapshot.pending_camera_reopen || self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding camera configuration operation before reconnecting."
                    .into(),
            );
        }
        if self.submitted_request().is_some() && !self.may_submit_after_result(snapshot) {
            return Err(
                "A matching camera driver-call return is required before another request.".into(),
            );
        }
        let mut state = snapshot
            .configuration_state
            .clone()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        if self.generation() != Some(state.session_generation) {
            return Err(
                "Camera configuration generation is stale. Wait for the fresh session state."
                    .into(),
            );
        }
        let live_requested = self
            .requested_live_configuration(snapshot)
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        if live_requested != state.requested {
            return Err("Apply live sensor changes first. The open-time draft remains staged for reconnect.".into());
        }
        let capabilities = snapshot
            .device_capabilities
            .as_ref()
            .filter(|capabilities| native_reopen_profile_available(capabilities))
            .ok_or_else(|| {
                format!(
                    "Open-time controls require native EVK4 driver {DRIVER_VERSION} descriptors."
                )
            })?;
        let requested = self
            .requested_reopen_configuration(snapshot)
            .ok_or_else(|| "Camera configuration is not available for reconnect.".to_string())?;
        configuration::validate_reopen_sensor_configuration(
            &state.requested,
            &requested,
            capabilities,
        )
        .map_err(|error| error.to_string())?;
        state.requested = requested;
        configuration::validate_configuration_state(
            &state,
            Some(state.session_generation),
            None,
            None,
        )
        .map_err(|error| error.to_string())?;
        let expected = ConfigurationRequest::new(
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        let request = PreparedConfigurationRequest {
            requested: state.requested.clone(),
            state,
            expected,
        };
        Ok(PreparedConfigurationAction::Reopen(request))
    }
}

pub(super) fn sensor_submission_returned(state: &configuration::ConfigurationState) -> bool {
    state.apply_status == wire::ApplyStatus::DriverCallReturned
        || (state.apply_status == wire::ApplyStatus::AppliedUnverified
            && state.acknowledged_request_id == state.request_id
            && state.applied.as_ref() != Some(&state.requested))
}

impl DisplayControlsController {
    pub(super) fn sync(&mut self, snapshot: &Snapshot) {
        let Some(state) = snapshot.configuration_state.as_ref() else {
            let interrupted = self.session.interrupt(
                snapshot.configuration_error.clone().unwrap_or_else(|| {
                    "Capture session ended before the display request status was confirmed.".into()
                }),
                "Capture session ended while a submitted display request remained unverified. The last acknowledged settings are retained.".into(),
            );
            if !interrupted && let Some(error) = snapshot.configuration_error.as_ref() {
                self.session.set_error(error.clone());
            }
            return;
        };
        let generation = state.session_generation;
        if self.generation() != Some(generation) {
            self.rebase(
                generation,
                state.visualization.clone(),
                Some(state.visualization.clone()),
            );
        }
        let observation = CorrelationSnapshot {
            kind: CorrelationKind::Display,
            identity: ConfigurationRequest::new(generation, state.request_id),
            requested: &state.visualization,
            pending_from_snapshot: snapshot
                .pending_configuration_request
                .map(ConfigurationRequest::from_snapshot),
            acknowledged: Some(&state.visualization),
            apply_status: state.apply_status,
            request_id: state.request_id,
            acknowledged_request_id: state.acknowledged_request_id,
            state_error: state.error.as_deref(),
            configuration_error: snapshot.configuration_error.as_deref(),
            submission_returned: state.apply_status == wire::ApplyStatus::DriverCallReturned,
            accepted_terminal: matches!(
                state.apply_status,
                wire::ApplyStatus::AppliedUnverified
                    | wire::ApplyStatus::VerifiedReadback
                    | wire::ApplyStatus::NotRequested
            ),
            session_active: snapshot.phase == Phase::Running && snapshot.source.is_some(),
            superseded_message: "A newer display request replaced this one. Waiting for it to finish.",
            rejected_message: "The camera rejected the display request.",
            pending_ended_message: "Capture session ended before the display request status was confirmed. The last acknowledged settings are retained.",
        };
        correlate_configuration_snapshot(&mut self.session, observation);
    }

    pub(super) fn may_submit_after_result(&self, snapshot: &Snapshot) -> bool {
        self.submitted_result_matches(snapshot, |state| {
            state.apply_status == wire::ApplyStatus::DriverCallReturned
        })
    }

    pub(super) fn stage(&mut self, update: impl FnOnce(&mut configuration::VisualizationSettings)) {
        if let Some(mut draft) = self.session.draft().cloned() {
            update(&mut draft);
            self.session.set_draft(draft);
            self.session.set_notice(None);
        }
    }

    pub(super) fn prepare_apply(
        &self,
        snapshot: &Snapshot,
    ) -> Result<PreparedDisplayRequest, String> {
        if snapshot.phase != Phase::Running || snapshot.source.is_none() {
            return Err("Display settings require an active capture source.".into());
        }
        if self.submitted_request().is_some() && !self.may_submit_after_result(snapshot) {
            return Err("A matching display driver-call return is required before submitting another request.".into());
        }
        if self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding display submission status before another apply.".into(),
            );
        }
        if !self.dirty() {
            return Err("There are no display changes to apply.".into());
        }
        let mut state = snapshot.configuration_state.clone().ok_or_else(|| {
            "Display settings are not available until the worker publishes its configuration."
                .to_string()
        })?;
        state.visualization = self
            .session
            .draft()
            .cloned()
            .ok_or_else(|| "Display settings are unavailable.".to_string())?;
        let expected = ConfigurationRequest::new(
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        Ok(PreparedDisplayRequest {
            requested: state.visualization.clone(),
            state,
            expected,
        })
    }

    pub(super) fn revert(&mut self) -> Result<(), String> {
        let acknowledged = self.applied().cloned().ok_or_else(|| {
            "No confirmed display settings are available to revert to.".to_string()
        })?;
        self.session.set_draft(acknowledged);
        self.session.set_notice(None);
        Ok(())
    }
}

pub(super) fn writes_allowed(snapshot: &Snapshot) -> bool {
    if snapshot.hot_pixel.is_running() {
        return false;
    }
    source_write_policy(
        snapshot.source,
        &snapshot.phase,
        snapshot.camera_ready,
        recording_phase_for_writes(snapshot),
    )
}

pub(super) fn recording_phase_for_writes(snapshot: &Snapshot) -> Option<wire::RecordingPhase> {
    snapshot
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.recording.phase)
}

pub(super) fn source_write_policy(
    source: Option<crate::capture_protocol::Source>,
    phase: &Phase,
    camera_ready: bool,
    recording: Option<wire::RecordingPhase>,
) -> bool {
    source == Some(crate::capture_protocol::Source::Camera)
        && camera_ready
        && *phase == Phase::Running
        && recording == Some(wire::RecordingPhase::Idle)
}

pub(super) fn bias_bounds(
    capabilities: &Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> Option<(i16, i16)> {
    let descriptor = capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == id)?;
    if !descriptor_live_writable(descriptor)
        || descriptor.bounds.knowledge != wire::ConstraintKnowledge::Known
        || descriptor.bounds.provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.minimum_provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.maximum_provenance != wire::ConstraintProvenance::DriverDocumentation
    {
        return None;
    }
    match (&descriptor.bounds.minimum, &descriptor.bounds.maximum) {
        (Some(CapabilityValue::Int16(minimum)), Some(CapabilityValue::Int16(maximum)))
            if *minimum >= MIN_BIAS_REGISTER
                && *maximum <= MAX_BIAS_REGISTER
                && minimum <= maximum =>
        {
            Some((*minimum, *maximum))
        }
        _ => None,
    }
}

pub(super) fn raw_threshold_descriptor(
    capabilities: &Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> Option<&AttributeCapabilityDescriptor> {
    let expected_path = match id {
        wire::AttributeId::BiasDiffOn => "biases.diff_on",
        wire::AttributeId::BiasDiffOff => "biases.diff_off",
        _ => return None,
    };
    if capabilities.model != wire::DeviceModel::PropheseeEvk4
        || capabilities.driver_name != DRIVER_NAME
        || capabilities.driver_version != DRIVER_VERSION
    {
        return None;
    }
    let descriptor = capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == id)?;
    let bounds = &descriptor.bounds;
    if descriptor.field_path != expected_path
        || descriptor.value_type() != wire::AttributeValueType::Int16
        || descriptor.unit != wire::AttributeUnit::Unspecified
        || descriptor.readback_mode != wire::ReadbackMode::ApplicationShadow
        || !descriptor_live_writable(descriptor)
        || bounds.knowledge != wire::ConstraintKnowledge::Known
        || bounds.provenance != wire::ConstraintProvenance::WireType
        || bounds.minimum_provenance != wire::ConstraintProvenance::WireType
        || bounds.maximum_provenance != wire::ConstraintProvenance::WireType
        || bounds.tuple_length != 0
    {
        return None;
    }
    match (&bounds.minimum, &bounds.maximum) {
        (Some(CapabilityValue::Int16(minimum)), Some(CapabilityValue::Int16(maximum)))
            if *minimum == MIN_BIAS_REGISTER && *maximum == MAX_BIAS_REGISTER =>
        {
            Some(descriptor)
        }
        _ => None,
    }
}

pub(super) fn parse_raw_threshold_code(text: &str) -> Result<i16, String> {
    let value = text
        .trim()
        .parse::<i16>()
        .map_err(|_| "Enter an unsigned 8-bit raw register code from 0 to 255.".to_string())?;
    if !(MIN_BIAS_REGISTER..=MAX_BIAS_REGISTER).contains(&value) {
        return Err("Enter an unsigned 8-bit raw register code from 0 to 255.".into());
    }
    Ok(value)
}

pub(super) fn descriptor_live_writable(descriptor: &AttributeCapabilityDescriptor) -> bool {
    descriptor.writable && descriptor.change_mode == wire::ChangeMode::LiveUpdate
}

pub(super) fn descriptor_control_status(
    descriptor: Option<&AttributeCapabilityDescriptor>,
    sensor_writes_allowed: bool,
) -> String {
    let Some(descriptor) = descriptor else {
        return "Unsupported: the device did not publish this attribute".into();
    };
    if descriptor.change_mode == wire::ChangeMode::ReopenRequired {
        return "Requires reopening the camera. Read-only in this session.".into();
    }
    if !descriptor.writable || descriptor.change_mode == wire::ChangeMode::ReadOnly {
        return "Read-only per device capability descriptor".into();
    }
    if descriptor.change_mode == wire::ChangeMode::Unknown {
        return "Change mode unknown. Editing disabled.".into();
    }
    if !sensor_writes_allowed {
        return "Locked until a live camera is active and recording is confirmed idle".into();
    }
    "Live update advertised. Edits remain a draft until submitted.".into()
}

pub(super) fn bias_control_status(
    id: wire::AttributeId,
    descriptor: Option<&AttributeCapabilityDescriptor>,
    bounds: Option<(i16, i16)>,
    sensor_writes_allowed: bool,
) -> String {
    if id == wire::AttributeId::BiasDiff {
        return "Shared threshold reference. Not editable in this control surface.".into();
    }
    let Some(descriptor) = descriptor else {
        return descriptor_control_status(None, sensor_writes_allowed);
    };
    let access = descriptor_control_status(Some(descriptor), sensor_writes_allowed);
    if access != "Live update advertised. Edits remain a draft until submitted." {
        return access;
    }
    if descriptor.bounds.knowledge != wire::ConstraintKnowledge::Known {
        return "Device-reported safe bounds unknown. Read-only.".into();
    }
    if descriptor.bounds.provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.minimum_provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.maximum_provenance != wire::ConstraintProvenance::DriverDocumentation
    {
        return "No verified native-driver safe bounds. Read-only.".into();
    }
    let Some((minimum, maximum)) = bounds else {
        return "Reported bounds do not fit the raw unsigned 8-bit register. Read-only.".into();
    };
    format!(
        "Verified native-driver range {minimum}–{maximum} raw register codes. Not calibrated contrast."
    )
}

pub(super) fn is_bias_attribute(id: wire::AttributeId) -> bool {
    matches!(
        id,
        wire::AttributeId::BiasPr
            | wire::AttributeId::BiasFo
            | wire::AttributeId::BiasHpf
            | wire::AttributeId::BiasDiffOn
            | wire::AttributeId::BiasDiff
            | wire::AttributeId::BiasDiffOff
            | wire::AttributeId::BiasInv
            | wire::AttributeId::BiasRefr
            | wire::AttributeId::BiasReqpuy
            | wire::AttributeId::BiasReqpux
            | wire::AttributeId::BiasSendreqpdy
            | wire::AttributeId::BiasUnknown1
            | wire::AttributeId::BiasUnknown2
    )
}

pub(super) fn requires_reopen(id: wire::AttributeId) -> bool {
    matches!(
        id,
        wire::AttributeId::RateLimiter
            | wire::AttributeId::EnableExternalTrigger
            | wire::AttributeId::Clock
    )
}

pub(super) fn set_open_time_fields(
    target: &mut DeviceSensorConfiguration,
    source: &DeviceSensorConfiguration,
) {
    target.enable_external_trigger = source.enable_external_trigger;
    target.clock = source.clock;
    target.rate_limiter = source.rate_limiter.clone();
}

pub(super) fn native_reopen_descriptor(
    capabilities: &Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> Option<&AttributeCapabilityDescriptor> {
    if capabilities.model != wire::DeviceModel::PropheseeEvk4
        || capabilities.driver_name != DRIVER_NAME
        || capabilities.driver_version != DRIVER_VERSION
    {
        return None;
    }
    let (field_path, value_kind) = match id {
        wire::AttributeId::EnableExternalTrigger => (
            "enable_external_trigger",
            configuration::CapabilityValueKind::Boolean,
        ),
        wire::AttributeId::Clock => ("clock", configuration::CapabilityValueKind::Clock),
        wire::AttributeId::RateLimiter => (
            "rate_limiter",
            configuration::CapabilityValueKind::RateLimiter,
        ),
        _ => return None,
    };
    capabilities.attributes.iter().find(|attribute| {
        attribute.id == id
            && attribute.field_path == field_path
            && attribute.value_kind() == value_kind
            && attribute.writable
            && attribute.change_mode == wire::ChangeMode::ReopenRequired
            && attribute.readback_mode == wire::ReadbackMode::ApplicationShadow
    })
}

pub(super) fn native_reopen_profile_available(capabilities: &Evk4DeviceCapabilities) -> bool {
    [
        wire::AttributeId::EnableExternalTrigger,
        wire::AttributeId::Clock,
        wire::AttributeId::RateLimiter,
    ]
    .into_iter()
    .all(|id| native_reopen_descriptor(capabilities, id).is_some())
}

pub(super) fn has_driver_default(
    capabilities: &Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> bool {
    if is_bias_attribute(id) || requires_reopen(id) {
        return false;
    }
    capabilities.attributes.iter().any(|attribute| {
        attribute.id == id
            && descriptor_live_writable(attribute)
            && matches!(
                attribute.default_provenance,
                wire::DefaultProvenance::DriverFactory
                    | wire::DefaultProvenance::DriverCompiledConfiguration
            )
            && if attribute.default_is_absent {
                id == wire::AttributeId::RateLimiter
            } else {
                attribute.default_value.is_some()
            }
    })
}

pub(super) fn set_bias_value(
    configuration: &mut DeviceSensorConfiguration,
    id: wire::AttributeId,
    value: i16,
) -> Result<(), String> {
    match id {
        wire::AttributeId::BiasPr => configuration.biases.pr = value,
        wire::AttributeId::BiasFo => configuration.biases.fo = value,
        wire::AttributeId::BiasHpf => configuration.biases.hpf = value,
        wire::AttributeId::BiasDiffOn => configuration.biases.diff_on = value,
        wire::AttributeId::BiasDiff => configuration.biases.diff = value,
        wire::AttributeId::BiasDiffOff => configuration.biases.diff_off = value,
        wire::AttributeId::BiasInv => configuration.biases.inv = value,
        wire::AttributeId::BiasRefr => configuration.biases.refr = value,
        wire::AttributeId::BiasReqpuy => configuration.biases.reqpuy = value,
        wire::AttributeId::BiasReqpux => configuration.biases.reqpux = value,
        wire::AttributeId::BiasSendreqpdy => configuration.biases.sendreqpdy = value,
        wire::AttributeId::BiasUnknown1 => configuration.biases.unknown_1 = value,
        wire::AttributeId::BiasUnknown2 => configuration.biases.unknown_2 = value,
        _ => return Err("Unsupported bias attribute.".into()),
    }
    Ok(())
}

pub(super) fn bias_value(
    configuration: &DeviceSensorConfiguration,
    id: wire::AttributeId,
) -> Option<i16> {
    Some(match id {
        wire::AttributeId::BiasPr => configuration.biases.pr,
        wire::AttributeId::BiasFo => configuration.biases.fo,
        wire::AttributeId::BiasHpf => configuration.biases.hpf,
        wire::AttributeId::BiasDiffOn => configuration.biases.diff_on,
        wire::AttributeId::BiasDiff => configuration.biases.diff,
        wire::AttributeId::BiasDiffOff => configuration.biases.diff_off,
        wire::AttributeId::BiasInv => configuration.biases.inv,
        wire::AttributeId::BiasRefr => configuration.biases.refr,
        wire::AttributeId::BiasReqpuy => configuration.biases.reqpuy,
        wire::AttributeId::BiasReqpux => configuration.biases.reqpux,
        wire::AttributeId::BiasSendreqpdy => configuration.biases.sendreqpdy,
        wire::AttributeId::BiasUnknown1 => configuration.biases.unknown_1,
        wire::AttributeId::BiasUnknown2 => configuration.biases.unknown_2,
        _ => return None,
    })
}

pub(super) fn format_bias_draft(value: Option<i16>) -> String {
    match value {
        Some(value) if (MIN_BIAS_REGISTER..=MAX_BIAS_REGISTER).contains(&value) => {
            format!("{value} (raw 0x{value:02X})")
        }
        Some(value) => format!("{value} (not representable by the unsigned 8-bit driver field)"),
        None => "Unavailable".into(),
    }
}

pub(super) fn bias_semantics(id: wire::AttributeId) -> &'static str {
    match id {
        wire::AttributeId::BiasDiffOn => {
            "ON contrast-threshold bias. Raw code is not a contrast percentage."
        }
        wire::AttributeId::BiasDiffOff => {
            "OFF contrast-threshold bias. Raw code is not a contrast percentage."
        }
        wire::AttributeId::BiasFo => "Low-pass bandwidth bias. Direction depends on sensor model.",
        wire::AttributeId::BiasHpf => {
            "High-pass response bias. Units and tuning direction are model-specific."
        }
        wire::AttributeId::BiasRefr => {
            "Refractory/dead-time register. The raw code is not microseconds."
        }
        wire::AttributeId::BiasDiff => {
            "Shared threshold reference. SDK guidance recommends leaving it unchanged."
        }
        _ if is_bias_attribute(id) => {
            "Raw driver register name. A user-facing meaning is not verified."
        }
        _ => "Unsupported bias attribute.",
    }
}

pub(super) fn parse_mask_words(text: &str, expected_length: usize) -> Result<Vec<u64>, String> {
    if text.len() > 512 {
        return Err("Mask editor is limited to 512 bytes.".into());
    }
    let words = text
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<u64>()
                .map_err(|_| "Enter comma-separated unsigned 64-bit mask words.".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if words.len() != expected_length {
        return Err(format!(
            "Mask requires exactly {expected_length} words. Received {}.",
            words.len()
        ));
    }
    Ok(words)
}

pub(super) fn default_configuration_from_descriptors(
    capabilities: &Evk4DeviceCapabilities,
) -> DeviceSensorConfiguration {
    let mut configuration = DeviceSensorConfiguration::default();
    for descriptor in &capabilities.attributes {
        if descriptor.id == wire::AttributeId::RateLimiter && descriptor.default_is_absent {
            configuration.rate_limiter = None;
            continue;
        }
        if descriptor.default_is_absent {
            continue;
        }
        let Some(value) = descriptor.default_value.as_ref() else {
            continue;
        };
        match (descriptor.id, value) {
            (wire::AttributeId::BiasPr, CapabilityValue::Int16(value)) => {
                configuration.biases.pr = *value
            }
            (wire::AttributeId::BiasFo, CapabilityValue::Int16(value)) => {
                configuration.biases.fo = *value
            }
            (wire::AttributeId::BiasHpf, CapabilityValue::Int16(value)) => {
                configuration.biases.hpf = *value
            }
            (wire::AttributeId::BiasDiffOn, CapabilityValue::Int16(value)) => {
                configuration.biases.diff_on = *value
            }
            (wire::AttributeId::BiasDiff, CapabilityValue::Int16(value)) => {
                configuration.biases.diff = *value
            }
            (wire::AttributeId::BiasDiffOff, CapabilityValue::Int16(value)) => {
                configuration.biases.diff_off = *value
            }
            (wire::AttributeId::BiasInv, CapabilityValue::Int16(value)) => {
                configuration.biases.inv = *value
            }
            (wire::AttributeId::BiasRefr, CapabilityValue::Int16(value)) => {
                configuration.biases.refr = *value
            }
            (wire::AttributeId::BiasReqpuy, CapabilityValue::Int16(value)) => {
                configuration.biases.reqpuy = *value
            }
            (wire::AttributeId::BiasReqpux, CapabilityValue::Int16(value)) => {
                configuration.biases.reqpux = *value
            }
            (wire::AttributeId::BiasSendreqpdy, CapabilityValue::Int16(value)) => {
                configuration.biases.sendreqpdy = *value
            }
            (wire::AttributeId::BiasUnknown1, CapabilityValue::Int16(value)) => {
                configuration.biases.unknown_1 = *value
            }
            (wire::AttributeId::BiasUnknown2, CapabilityValue::Int16(value)) => {
                configuration.biases.unknown_2 = *value
            }
            (wire::AttributeId::XMask, CapabilityValue::UInt64Vector(value)) => {
                configuration.x_mask = value.clone()
            }
            (wire::AttributeId::YMask, CapabilityValue::UInt64Vector(value)) => {
                configuration.y_mask = value.clone()
            }
            (wire::AttributeId::PixelMask, CapabilityValue::UInt64Vector(value)) => {
                configuration.pixel_mask = value.clone()
            }
            (wire::AttributeId::MaskIntersectionOnly, CapabilityValue::Boolean(value)) => {
                configuration.mask_intersection_only = *value
            }
            (wire::AttributeId::EnableExternalTrigger, CapabilityValue::Boolean(value)) => {
                configuration.enable_external_trigger = *value
            }
            (wire::AttributeId::EnableOutput, CapabilityValue::Boolean(value)) => {
                configuration.enable_output = *value
            }
            (wire::AttributeId::Clock, CapabilityValue::Clock(value)) => {
                configuration.clock = *value
            }
            (wire::AttributeId::RateLimiter, CapabilityValue::RateLimiter(value)) => {
                configuration.rate_limiter = Some(value.clone())
            }
            _ => {}
        }
    }
    configuration
}

pub(super) fn default_provenance_label(provenance: wire::DefaultProvenance) -> &'static str {
    match provenance {
        wire::DefaultProvenance::DriverCompiledConfiguration => "driver compiled default",
        wire::DefaultProvenance::DriverFactory => "driver factory default",
        wire::DefaultProvenance::HostTransport => "host transport default",
        wire::DefaultProvenance::NoDefault => "no default",
        wire::DefaultProvenance::Unknown => "unknown",
    }
}

pub(super) fn format_descriptor_default(descriptor: &AttributeCapabilityDescriptor) -> String {
    if descriptor.default_is_absent {
        "None (descriptor says default is absent)".into()
    } else if let Some(value) = descriptor.default_value.as_ref() {
        format!(
            "{value:?}, {}",
            default_provenance_label(descriptor.default_provenance)
        )
    } else {
        format!(
            "No value supplied, {}",
            default_provenance_label(descriptor.default_provenance)
        )
    }
}

pub(super) fn transport_value(
    transport: &configuration::TransportOptions,
    id: wire::AttributeId,
) -> Option<String> {
    Some(match id {
        wire::AttributeId::RingBufferLength => transport.ring.buffer_length.to_string(),
        wire::AttributeId::RingLength => transport.ring.ring_length.to_string(),
        wire::AttributeId::ParallelSubmissions => transport.ring.parallel_submissions.to_string(),
        wire::AttributeId::IteratorMaximumRawPackets => {
            transport.iterator_maximum_raw_packets.to_string()
        }
        wire::AttributeId::IteratorTimeout => transport
            .iterator_timeout_seconds
            .map(|seconds| format!("{seconds} s"))
            .unwrap_or_else(|| "None".into()),
        wire::AttributeId::RawPackets => transport.raw.to_string(),
        wire::AttributeId::SerialSelector => transport
            .serial_selector
            .clone()
            .unwrap_or_else(|| "None".into()),
        wire::AttributeId::AddressSelector => transport
            .address_selector
            .clone()
            .unwrap_or_else(|| "None".into()),
        _ => return None,
    })
}

impl EditTarget {
    pub(super) const fn mask_kind(self) -> Option<MaskKind> {
        match self {
            Self::XMask => Some(MaskKind::X),
            Self::YMask => Some(MaskKind::Y),
            Self::PixelMask => Some(MaskKind::Pixel),
            Self::Bias(_) | Self::RatePeriod | Self::RateMaximum => None,
        }
    }
}

pub(super) fn mask_length(target: EditTarget) -> usize {
    match target.mask_kind() {
        Some(MaskKind::X) => X_MASK_WORDS,
        Some(MaskKind::Y) => Y_MASK_WORDS,
        Some(MaskKind::Pixel) => PIXEL_MASK_WORDS,
        None => 0,
    }
}

pub(super) fn mask_label(target: EditTarget) -> &'static str {
    match target.mask_kind() {
        Some(mask) => mask.label(),
        None => "Mask",
    }
}

pub(super) fn mask_words(
    configuration: &DeviceSensorConfiguration,
    target: EditTarget,
) -> Option<&Vec<u64>> {
    match target.mask_kind()? {
        MaskKind::X => Some(&configuration.x_mask),
        MaskKind::Y => Some(&configuration.y_mask),
        MaskKind::Pixel => Some(&configuration.pixel_mask),
    }
}

pub(super) fn join_mask_words(words: &[u64]) -> String {
    words
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn hot_pixel_idle(snapshot: &Snapshot) -> bool {
    source_write_policy(
        snapshot.source,
        &snapshot.phase,
        snapshot.camera_ready,
        recording_phase_for_writes(snapshot),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ControlAvailability {
    Ready,
    Blocked(String),
}

impl ControlAvailability {
    pub(super) fn ready() -> Self {
        Self::Ready
    }

    pub(super) fn blocked(reason: impl Into<String>) -> Self {
        Self::Blocked(reason.into())
    }

    pub(super) fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    pub(super) fn reason(&self) -> Option<&str> {
        match self {
            Self::Ready => None,
            Self::Blocked(reason) => Some(reason),
        }
    }
}

pub(super) fn sensor_write_lock_reason(snapshot: &Snapshot) -> Option<String> {
    if writes_allowed(snapshot) {
        return None;
    }
    if snapshot.hot_pixel.is_running() {
        return Some(
            "A hot-pixel baseline is measuring. Wait for its report before changing sensor settings."
                .into(),
        );
    }
    if snapshot.pending_camera_reopen {
        return Some("The camera is reconnecting. Wait for the new session.".into());
    }
    match snapshot.source {
        Some(crate::capture_protocol::Source::Replay) => {
            return Some("Sensor settings need a live camera, not a replay.".into());
        }
        Some(crate::capture_protocol::Source::Synthetic) => {
            return Some("Sensor settings need a live camera, not a synthetic preview.".into());
        }
        Some(crate::capture_protocol::Source::Camera) => {}
        None => return Some("Start a camera preview to change sensor settings.".into()),
    }
    if snapshot.phase == Phase::Error {
        return Some("The camera session failed. Start a new preview.".into());
    }
    if !snapshot.camera_ready || snapshot.phase == Phase::Starting {
        return Some("Waiting for the camera to finish connecting.".into());
    }
    if snapshot.phase != Phase::Running {
        return Some("Start a camera preview to change sensor settings.".into());
    }
    match recording_phase_for_writes(snapshot) {
        Some(wire::RecordingPhase::Starting) => Some("Wait for recording to stop.".into()),
        Some(wire::RecordingPhase::Recording) => {
            Some("Stop recording to change sensor settings.".into())
        }
        Some(wire::RecordingPhase::Flushing) => {
            Some("Wait for the recording to finish saving.".into())
        }
        Some(wire::RecordingPhase::Completed) => {
            Some("Start a new preview to change settings.".into())
        }
        Some(wire::RecordingPhase::Failed) => {
            Some("Start a new preview after the recording error.".into())
        }
        _ => Some("Wait for recording to be confirmed idle.".into()),
    }
}

pub(super) fn sensor_action_availability(
    snapshot: &Snapshot,
    controller: &DeviceControlsController,
) -> (ControlAvailability, ControlAvailability) {
    let lock_reason = sensor_write_lock_reason(snapshot);
    let pending = controller.pending_for_ui(snapshot).is_some();
    let awaiting_result =
        controller.submitted_request().is_some() && !controller.may_submit_after_result(snapshot);
    let apply = if controller.may_apply_live(snapshot) {
        ControlAvailability::ready()
    } else {
        let reason = if let Some(reason) = lock_reason.as_ref() {
            reason.clone()
        } else if snapshot.pending_camera_reopen {
            "The camera is reconnecting. Wait for the new session.".into()
        } else if pending {
            "Waiting for the camera to confirm the last change.".into()
        } else if awaiting_result {
            "A matching driver-call return is required before another submission.".into()
        } else if !controller.dirty() {
            "No draft changes to apply.".into()
        } else if controller.configuration().is_none() || snapshot.configuration_state.is_none() {
            "Camera configuration is unavailable.".into()
        } else if controller.generation()
            != snapshot
                .configuration_state
                .as_ref()
                .map(|state| state.session_generation)
        {
            "Wait for the current camera session.".into()
        } else if controller
            .requested_live_configuration(snapshot)
            .zip(snapshot.configuration_state.as_ref())
            .is_some_and(|(requested, state)| requested == state.requested)
        {
            "Only open-time settings changed. Use Reconnect Camera.".into()
        } else {
            "Live apply is unavailable for this draft.".into()
        };
        ControlAvailability::blocked(reason)
    };
    let revert_enabled = writes_allowed(snapshot)
        && controller.dirty()
        && controller.applied().is_some()
        && !pending;
    let revert = if revert_enabled {
        ControlAvailability::ready()
    } else {
        let reason = if let Some(reason) = lock_reason.as_ref() {
            reason.clone()
        } else if pending {
            "Waiting for the camera to confirm the last change.".into()
        } else if snapshot.pending_camera_reopen {
            "The camera is reconnecting. Wait for the new session.".into()
        } else if controller.applied().is_none() {
            "No confirmed settings to restore.".into()
        } else if !controller.dirty() {
            "The draft already matches the last confirmed settings.".into()
        } else {
            "Revert is unavailable for this draft.".into()
        };
        ControlAvailability::blocked(reason)
    };
    (apply, revert)
}

pub(super) fn reconnect_availability(
    snapshot: &Snapshot,
    controller: &DeviceControlsController,
) -> ControlAvailability {
    if controller.may_apply_reopen(snapshot) {
        return ControlAvailability::ready();
    }
    let pending = controller.pending_for_ui(snapshot).is_some();
    let reason = if let Some(reason) = sensor_write_lock_reason(snapshot) {
        reason
    } else if snapshot.pending_camera_reopen {
        "The camera is already reconnecting.".into()
    } else if pending {
        "Waiting for the camera to confirm the last change.".into()
    } else if controller.submitted_request().is_some()
        && !controller.may_submit_after_result(snapshot)
    {
        "A matching driver-call return is required before another request.".into()
    } else if !snapshot
        .device_capabilities
        .as_ref()
        .is_some_and(native_reopen_profile_available)
    {
        format!("Reconnect requires the native EVK4 driver {DRIVER_VERSION} descriptor set.")
    } else if controller.generation()
        != snapshot
            .configuration_state
            .as_ref()
            .map(|state| state.session_generation)
    {
        "Wait for the current camera session.".into()
    } else if controller
        .requested_live_configuration(snapshot)
        .zip(snapshot.configuration_state.as_ref())
        .is_some_and(|(requested, state)| requested != state.requested)
    {
        "Apply live sensor changes before reconnecting.".into()
    } else if controller
        .requested_reopen_configuration(snapshot)
        .zip(snapshot.configuration_state.as_ref())
        .is_some_and(|(requested, state)| requested == state.requested)
    {
        "Open-time settings already match the camera request.".into()
    } else {
        "Reconnect is unavailable for this configuration.".into()
    };
    ControlAvailability::blocked(reason)
}

pub(super) fn controls_scope_copy() -> &'static str {
    "Sensor, display and hot-pixel controls."
}

pub(super) fn sensor_footer_state(
    snapshot: &Snapshot,
    controller: &DeviceControlsController,
) -> &'static str {
    if controller.pending_for_ui(snapshot).is_some() {
        "Waiting for camera confirmation."
    } else if controller.submitted_request().is_some() {
        "Submitted. Unverified."
    } else if controller.failed_request().is_some() {
        "Request failed. Draft retained."
    } else if controller.dirty() {
        "Draft changes. Not applied."
    } else if snapshot.configuration_state.is_some() {
        "Acknowledged. Readback unverified."
    } else {
        "No camera configuration."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_and_mask_field_identities_cover_every_wire_attribute() {
        for id in wire::AttributeId::ENUM_VALUES {
            match AttributeKind::from_id(*id) {
                Some(kind) => {
                    assert_eq!(kind.attribute_id(), *id);
                    assert!(!kind.label().is_empty());
                    assert_ne!(kind.label(), "unknown bias");
                }
                None => assert_eq!(*id, wire::AttributeId::Unknown),
            }
        }
        assert_eq!(AttributeKind::from_id(wire::AttributeId::Unknown), None);
        for mask in MaskKind::ALL {
            assert_eq!(MaskKind::from_attribute_id(mask.attribute_id()), Some(mask));
            assert_eq!(mask.edit_target().mask_kind(), Some(mask));
            assert!(!mask.label().is_empty());
        }
        assert_eq!(attribute_label(wire::AttributeId::XMask), Ok("X mask"));
        assert_eq!(attribute_label(wire::AttributeId::BiasPr), Ok("pr"));
        assert_eq!(
            attribute_label(wire::AttributeId::Unknown),
            Err("Attribute 0 is not a recognized camera field.".into())
        );
        for field in configuration::BiasField::ALL {
            assert!(!bias_field_label(field).is_empty());
            assert_eq!(
                AttributeKind::from_id(AttributeKind::Bias(field).attribute_id()),
                Some(AttributeKind::Bias(field))
            );
        }
    }

    #[test]
    fn preset_stage_reports_non_bias_fields_by_their_own_label() {
        let capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        for (id, expected) in [
            (wire::AttributeId::XMask, "X mask"),
            (wire::AttributeId::YMask, "Y mask"),
            (wire::AttributeId::PixelMask, "Pixel mask"),
            (
                wire::AttributeId::MaskIntersectionOnly,
                "mask intersection only",
            ),
            (wire::AttributeId::EnableOutput, "event output"),
        ] {
            assert_eq!(attribute_label(id), Ok(expected));
        }
        let mask = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::MaskIntersectionOnly)
            .unwrap();
        assert!(descriptor_live_writable(mask));
    }
}
