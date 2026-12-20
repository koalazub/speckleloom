use std::fmt::{Display, Formatter};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub const CLOCK_ANCHOR_MAGIC: [u8; 4] = *b"CLK1";
pub const CLOCK_ANCHOR_BYTES: usize = 32;
pub const CLOCK_ANCHOR_INTERVAL_NS: u64 = 1_000_000_000;
pub const MAX_CLOCK_ALIGNMENT_ANCHORS_PER_DOMAIN: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ClockDomain {
    CameraSensorUs = 1,
    PiezoDeviceUs = 2,
    HostMonotonicNs = 3,
    HostWallUnixNs = 4,
}

impl ClockDomain {
    pub const ALL: [Self; 4] = [
        Self::CameraSensorUs,
        Self::PiezoDeviceUs,
        Self::HostMonotonicNs,
        Self::HostWallUnixNs,
    ];

    pub const fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|domain| domain.code() == code)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::CameraSensorUs => "camera_sensor_us",
            Self::PiezoDeviceUs => "piezo_device_us",
            Self::HostMonotonicNs => "host_monotonic_ns",
            Self::HostWallUnixNs => "host_wall_unix_ns",
        }
    }

    pub const fn unit(self) -> &'static str {
        match self {
            Self::CameraSensorUs | Self::PiezoDeviceUs => "microseconds",
            Self::HostMonotonicNs | Self::HostWallUnixNs => "nanoseconds",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ClockAnchorMethod {
    CameraBatchReceipt = 1,
    PiezoSamplePair = 2,
    RawBlockReceipt = 3,
}

impl ClockAnchorMethod {
    pub const ALL: [Self; 3] = [
        Self::CameraBatchReceipt,
        Self::PiezoSamplePair,
        Self::RawBlockReceipt,
    ];

    pub const fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.code() == code)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::CameraBatchReceipt => "camera_batch_receipt",
            Self::PiezoSamplePair => "piezo_sample_pair",
            Self::RawBlockReceipt => "raw_block_receipt",
        }
    }

    pub const fn source_domain(self) -> ClockDomain {
        match self {
            Self::CameraBatchReceipt | Self::RawBlockReceipt => ClockDomain::CameraSensorUs,
            Self::PiezoSamplePair => ClockDomain::PiezoDeviceUs,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockAnchor {
    pub source_domain: ClockDomain,
    pub method: ClockAnchorMethod,
    pub source_us: u64,
    pub host_monotonic_ns: u64,
    pub host_wall_unix_ns: Option<u64>,
}

impl ClockAnchor {
    pub fn validate(self) -> Result<(), ClockAnchorError> {
        if self.source_domain != self.method.source_domain() {
            return Err(ClockAnchorError::MethodDomainMismatch {
                method: self.method,
                source_domain: self.source_domain,
            });
        }
        if self.host_wall_unix_ns == Some(0) {
            return Err(ClockAnchorError::ZeroHostWall);
        }
        Ok(())
    }

    pub fn encode(self) -> Result<[u8; CLOCK_ANCHOR_BYTES], ClockAnchorError> {
        self.validate()?;
        let mut bytes = [0_u8; CLOCK_ANCHOR_BYTES];
        bytes[..4].copy_from_slice(&CLOCK_ANCHOR_MAGIC);
        bytes[4] = self.source_domain.code();
        bytes[5] = self.method.code();
        bytes[6..8].copy_from_slice(&0_u16.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.source_us.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.host_monotonic_ns.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.host_wall_unix_ns.unwrap_or(0).to_le_bytes());
        Ok(bytes)
    }

    pub fn decode(data: &[u8]) -> Result<Self, ClockAnchorError> {
        if data.len() != CLOCK_ANCHOR_BYTES {
            return Err(ClockAnchorError::InvalidLength { length: data.len() });
        }
        let magic = read_fixed::<4>(
            data,
            0,
            ClockAnchorError::InvalidLength { length: data.len() },
        )?;
        if magic != CLOCK_ANCHOR_MAGIC {
            return Err(ClockAnchorError::InvalidMagic { found: magic });
        }
        let source_code = read_fixed::<1>(
            data,
            4,
            ClockAnchorError::InvalidLength { length: data.len() },
        )?[0];
        let source_domain = ClockDomain::from_code(source_code)
            .ok_or(ClockAnchorError::InvalidSourceDomain { code: source_code })?;
        let method_code = read_fixed::<1>(
            data,
            5,
            ClockAnchorError::InvalidLength { length: data.len() },
        )?[0];
        let method = ClockAnchorMethod::from_code(method_code)
            .ok_or(ClockAnchorError::InvalidMethod { code: method_code })?;
        let reserved = u16::from_le_bytes(read_fixed::<2>(
            data,
            6,
            ClockAnchorError::InvalidLength { length: data.len() },
        )?);
        if reserved != 0 {
            return Err(ClockAnchorError::NonZeroReserved { value: reserved });
        }
        let source_us = u64::from_le_bytes(read_fixed::<8>(
            data,
            8,
            ClockAnchorError::InvalidLength { length: data.len() },
        )?);
        let host_monotonic_ns = u64::from_le_bytes(read_fixed::<8>(
            data,
            16,
            ClockAnchorError::InvalidLength { length: data.len() },
        )?);
        let host_wall_raw = u64::from_le_bytes(read_fixed::<8>(
            data,
            24,
            ClockAnchorError::InvalidLength { length: data.len() },
        )?);
        let anchor = Self {
            source_domain,
            method,
            source_us,
            host_monotonic_ns,
            host_wall_unix_ns: (host_wall_raw != 0).then_some(host_wall_raw),
        };
        anchor.validate()?;
        Ok(anchor)
    }
}

fn read_fixed<const N: usize>(
    data: &[u8],
    offset: usize,
    error: ClockAnchorError,
) -> Result<[u8; N], ClockAnchorError> {
    let end = offset.checked_add(N).ok_or(error)?;
    let slice = data
        .get(offset..end)
        .ok_or(ClockAnchorError::InvalidLength { length: data.len() })?;
    match <[u8; N]>::try_from(slice) {
        Ok(fixed) => Ok(fixed),
        Err(_) => Err(ClockAnchorError::InvalidLength { length: data.len() }),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockAnchorError {
    InvalidLength {
        length: usize,
    },
    InvalidMagic {
        found: [u8; 4],
    },
    InvalidSourceDomain {
        code: u8,
    },
    InvalidMethod {
        code: u8,
    },
    MethodDomainMismatch {
        method: ClockAnchorMethod,
        source_domain: ClockDomain,
    },
    NonZeroReserved {
        value: u16,
    },
    ZeroHostWall,
}

impl Display for ClockAnchorError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidLength { length } => write!(
                formatter,
                "clock anchor payload is {length} bytes; expected {CLOCK_ANCHOR_BYTES}"
            ),
            Self::InvalidMagic { found } => write!(
                formatter,
                "clock anchor magic {:02x?} does not match CLK1",
                found
            ),
            Self::InvalidSourceDomain { code } => {
                write!(
                    formatter,
                    "clock anchor source domain code {code} is unknown"
                )
            }
            Self::InvalidMethod { code } => {
                write!(formatter, "clock anchor method code {code} is unknown")
            }
            Self::MethodDomainMismatch {
                method,
                source_domain,
            } => write!(
                formatter,
                "clock anchor method {} cannot anchor source domain {}",
                method.name(),
                source_domain.name()
            ),
            Self::NonZeroReserved { value } => write!(
                formatter,
                "clock anchor reserved field is {value}, expected zero"
            ),
            Self::ZeroHostWall => formatter.write_str("clock anchor host wall time cannot be zero"),
        }
    }
}

impl std::error::Error for ClockAnchorError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockAlignmentStatus {
    Unanchored,
    CameraOnly,
    PiezoOnly,
    CrossModal,
}

impl ClockAlignmentStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unanchored => "unanchored",
            Self::CameraOnly => "camera_only",
            Self::PiezoOnly => "piezo_only",
            Self::CrossModal => "cross_modal",
        }
    }

    pub const fn has_camera_clock(&self) -> bool {
        matches!(self, Self::CameraOnly | Self::CrossModal)
    }

    pub const fn has_piezo_clock(&self) -> bool {
        matches!(self, Self::PiezoOnly | Self::CrossModal)
    }
}

impl Display for ClockAlignmentStatus {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClockAnchorSummary {
    pub count: u64,
    pub camera_count: u64,
    pub piezo_count: u64,
    pub camera_batch_receipt_count: u64,
    pub piezo_sample_pair_count: u64,
    pub raw_block_receipt_count: u64,
    pub camera_source_first_us: Option<u64>,
    pub camera_source_last_us: Option<u64>,
    pub piezo_source_first_us: Option<u64>,
    pub piezo_source_last_us: Option<u64>,
    pub host_monotonic_first_ns: Option<u64>,
    pub host_monotonic_last_ns: Option<u64>,
    pub host_wall_first_ns: Option<u64>,
    pub host_wall_last_ns: Option<u64>,
}

impl ClockAnchorSummary {
    pub fn alignment_status(&self) -> ClockAlignmentStatus {
        match (self.camera_count > 0, self.piezo_count > 0) {
            (false, false) => ClockAlignmentStatus::Unanchored,
            (true, false) => ClockAlignmentStatus::CameraOnly,
            (false, true) => ClockAlignmentStatus::PiezoOnly,
            (true, true) => ClockAlignmentStatus::CrossModal,
        }
    }

    pub fn camera_anchor_span_us(&self) -> Option<u64> {
        let first = self.camera_source_first_us?;
        let last = self.camera_source_last_us?;
        Some(last.saturating_sub(first))
    }

    pub fn piezo_anchor_span_us(&self) -> Option<u64> {
        let first = self.piezo_source_first_us?;
        let last = self.piezo_source_last_us?;
        Some(last.saturating_sub(first))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClockAnchorTracker {
    summary: ClockAnchorSummary,
    last_camera_source_us: Option<u64>,
    last_camera_host_monotonic_ns: Option<u64>,
    last_piezo_source_us: Option<u64>,
    last_piezo_host_monotonic_ns: Option<u64>,
}

impl ClockAnchorTracker {
    pub fn observe(&mut self, anchor: ClockAnchor) -> Result<(), ClockAnchorSequenceError> {
        anchor
            .validate()
            .map_err(|source| ClockAnchorSequenceError::InvalidAnchor { source })?;
        match anchor.source_domain {
            ClockDomain::CameraSensorUs => {
                check_order(
                    anchor.source_domain,
                    self.last_camera_source_us,
                    anchor.source_us,
                    self.last_camera_host_monotonic_ns,
                    anchor.host_monotonic_ns,
                )?;
                self.last_camera_source_us = Some(anchor.source_us);
                self.last_camera_host_monotonic_ns = Some(anchor.host_monotonic_ns);
                self.summary.camera_count = self.summary.camera_count.saturating_add(1);
                self.summary
                    .camera_source_first_us
                    .get_or_insert(anchor.source_us);
                self.summary.camera_source_last_us = Some(anchor.source_us);
                match anchor.method {
                    ClockAnchorMethod::CameraBatchReceipt => {
                        self.summary.camera_batch_receipt_count =
                            self.summary.camera_batch_receipt_count.saturating_add(1);
                    }
                    ClockAnchorMethod::RawBlockReceipt => {
                        self.summary.raw_block_receipt_count =
                            self.summary.raw_block_receipt_count.saturating_add(1);
                    }
                    ClockAnchorMethod::PiezoSamplePair => {}
                }
            }
            ClockDomain::PiezoDeviceUs => {
                check_order(
                    anchor.source_domain,
                    self.last_piezo_source_us,
                    anchor.source_us,
                    self.last_piezo_host_monotonic_ns,
                    anchor.host_monotonic_ns,
                )?;
                self.last_piezo_source_us = Some(anchor.source_us);
                self.last_piezo_host_monotonic_ns = Some(anchor.host_monotonic_ns);
                self.summary.piezo_count = self.summary.piezo_count.saturating_add(1);
                self.summary
                    .piezo_source_first_us
                    .get_or_insert(anchor.source_us);
                self.summary.piezo_source_last_us = Some(anchor.source_us);
                if anchor.method == ClockAnchorMethod::PiezoSamplePair {
                    self.summary.piezo_sample_pair_count =
                        self.summary.piezo_sample_pair_count.saturating_add(1);
                }
            }
            ClockDomain::HostMonotonicNs | ClockDomain::HostWallUnixNs => {}
        }
        self.summary.count = self.summary.count.saturating_add(1);
        self.summary
            .host_monotonic_first_ns
            .get_or_insert(anchor.host_monotonic_ns);
        self.summary.host_monotonic_last_ns = Some(anchor.host_monotonic_ns);
        if let Some(wall) = anchor.host_wall_unix_ns {
            self.summary.host_wall_first_ns.get_or_insert(wall);
            self.summary.host_wall_last_ns = Some(wall);
        }
        Ok(())
    }

    pub fn summary(&self) -> &ClockAnchorSummary {
        &self.summary
    }

    pub fn into_summary(self) -> ClockAnchorSummary {
        self.summary
    }
}

fn check_order(
    domain: ClockDomain,
    previous_source: Option<u64>,
    current_source: u64,
    previous_host: Option<u64>,
    current_host: u64,
) -> Result<(), ClockAnchorSequenceError> {
    if let Some(previous) = previous_source
        && current_source < previous
    {
        return Err(ClockAnchorSequenceError::SourceRegression {
            domain,
            previous,
            current: current_source,
        });
    }
    if let Some(previous) = previous_host
        && current_host < previous
    {
        return Err(ClockAnchorSequenceError::HostMonotonicRegression {
            domain,
            previous,
            current: current_host,
        });
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClockAnchorSequenceError {
    InvalidAnchor {
        source: ClockAnchorError,
    },
    SourceRegression {
        domain: ClockDomain,
        previous: u64,
        current: u64,
    },
    HostMonotonicRegression {
        domain: ClockDomain,
        previous: u64,
        current: u64,
    },
}

impl Display for ClockAnchorSequenceError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidAnchor { source } => source.fmt(formatter),
            Self::SourceRegression {
                domain,
                previous,
                current,
            } => write!(
                formatter,
                "clock anchor source {} regressed from {previous} to {current}",
                domain.name()
            ),
            Self::HostMonotonicRegression {
                domain,
                previous,
                current,
            } => write!(
                formatter,
                "clock anchor for {} host monotonic time regressed from {previous} to {current}",
                domain.name()
            ),
        }
    }
}

impl std::error::Error for ClockAnchorSequenceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidAnchor { source } => Some(source),
            Self::SourceRegression { .. } | Self::HostMonotonicRegression { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClockAnchorSampler {
    last_observed: [Option<ClockAnchor>; 2],
    last_emitted: [Option<ClockAnchor>; 2],
    pending: [Option<ClockAnchor>; 2],
    emitted: u64,
}

impl ClockAnchorSampler {
    pub fn observe(
        &mut self,
        anchor: ClockAnchor,
    ) -> Result<Option<ClockAnchor>, ClockAnchorSequenceError> {
        anchor
            .validate()
            .map_err(|source| ClockAnchorSequenceError::InvalidAnchor { source })?;
        let Some(index) = sampler_domain_index(anchor.source_domain) else {
            return Ok(None);
        };
        if let Some(previous) = self.last_observed.get(index).copied().flatten() {
            check_order(
                anchor.source_domain,
                Some(previous.source_us),
                anchor.source_us,
                Some(previous.host_monotonic_ns),
                anchor.host_monotonic_ns,
            )?;
        }
        if let Some(slot) = self.last_observed.get_mut(index) {
            *slot = Some(anchor);
        }
        let last_emitted = self.last_emitted.get(index).copied().flatten();
        let Some(previous) = last_emitted else {
            if let Some(slot) = self.last_emitted.get_mut(index) {
                *slot = Some(anchor);
            }
            if let Some(slot) = self.pending.get_mut(index) {
                *slot = None;
            }
            self.emitted = self.emitted.saturating_add(1);
            return Ok(Some(anchor));
        };
        if anchor.source_us <= previous.source_us
            || anchor.host_monotonic_ns <= previous.host_monotonic_ns
        {
            return Ok(None);
        }
        if anchor
            .host_monotonic_ns
            .saturating_sub(previous.host_monotonic_ns)
            >= CLOCK_ANCHOR_INTERVAL_NS
        {
            if let Some(slot) = self.last_emitted.get_mut(index) {
                *slot = Some(anchor);
            }
            if let Some(slot) = self.pending.get_mut(index) {
                *slot = None;
            }
            self.emitted = self.emitted.saturating_add(1);
            return Ok(Some(anchor));
        }
        if let Some(slot) = self.pending.get_mut(index) {
            *slot = Some(anchor);
        }
        Ok(None)
    }

    pub fn emitted_count(&self) -> u64 {
        self.emitted
    }

    pub fn finish(&mut self) -> Vec<ClockAnchor> {
        let mut anchors = Vec::with_capacity(2);
        for index in 0..2 {
            let pending = self.pending.get_mut(index).and_then(Option::take);
            let Some(anchor) = pending else {
                continue;
            };
            let previous = self.last_emitted.get(index).copied().flatten();
            let should_emit = previous.is_none_or(|previous| {
                anchor.source_us > previous.source_us
                    && anchor.host_monotonic_ns > previous.host_monotonic_ns
            });
            if !should_emit {
                continue;
            }
            if let Some(slot) = self.last_emitted.get_mut(index) {
                *slot = Some(anchor);
            }
            self.emitted = self.emitted.saturating_add(1);
            anchors.push(anchor);
        }
        anchors.sort_by_key(|anchor| anchor.host_monotonic_ns);
        anchors
    }
}

fn sampler_domain_index(domain: ClockDomain) -> Option<usize> {
    match domain {
        ClockDomain::CameraSensorUs => Some(0),
        ClockDomain::PiezoDeviceUs => Some(1),
        ClockDomain::HostMonotonicNs | ClockDomain::HostWallUnixNs => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlignedPiezoSample {
    pub host_monotonic_ns: f64,
    pub camera_sensor_us: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClockAlignmentError {
    Sequence(ClockAnchorSequenceError),
    TooManyAnchors {
        domain: ClockDomain,
        count: usize,
        limit: usize,
    },
    NonIncreasingAnchor {
        domain: ClockDomain,
    },
}

impl Display for ClockAlignmentError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sequence(source) => source.fmt(formatter),
            Self::TooManyAnchors {
                domain,
                count,
                limit,
            } => write!(
                formatter,
                "clock alignment has {count} {} anchors; limit is {limit}",
                domain.name()
            ),
            Self::NonIncreasingAnchor { domain } => write!(
                formatter,
                "clock alignment requires strictly increasing {} anchors",
                domain.name()
            ),
        }
    }
}

impl std::error::Error for ClockAlignmentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sequence(source) => Some(source),
            Self::TooManyAnchors { .. } | Self::NonIncreasingAnchor { .. } => None,
        }
    }
}

impl From<ClockAnchorSequenceError> for ClockAlignmentError {
    fn from(source: ClockAnchorSequenceError) -> Self {
        Self::Sequence(source)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClockAlignment {
    camera: Vec<ClockAnchor>,
    piezo: Vec<ClockAnchor>,
    summary: ClockAnchorSummary,
}

impl ClockAlignment {
    pub fn from_anchors(
        anchors: impl IntoIterator<Item = ClockAnchor>,
    ) -> Result<Self, ClockAlignmentError> {
        let mut tracker = ClockAnchorTracker::default();
        let mut camera = Vec::new();
        let mut piezo = Vec::new();
        for anchor in anchors {
            tracker.observe(anchor)?;
            match anchor.source_domain {
                ClockDomain::CameraSensorUs => camera.push(anchor),
                ClockDomain::PiezoDeviceUs => piezo.push(anchor),
                ClockDomain::HostMonotonicNs | ClockDomain::HostWallUnixNs => {}
            }
        }
        check_alignment_anchors(ClockDomain::CameraSensorUs, &camera)?;
        check_alignment_anchors(ClockDomain::PiezoDeviceUs, &piezo)?;
        let summary = tracker.into_summary();
        Ok(Self {
            camera,
            piezo,
            summary,
        })
    }

    pub fn summary(&self) -> &ClockAnchorSummary {
        &self.summary
    }

    pub fn map_piezo_device_to_camera_sensor(&self, device_us: u64) -> Option<AlignedPiezoSample> {
        let host_monotonic_ns = interpolate_source_to_host(&self.piezo, device_us)?;
        let camera_sensor_us = interpolate_host_to_source(&self.camera, host_monotonic_ns)?;
        Some(AlignedPiezoSample {
            host_monotonic_ns,
            camera_sensor_us,
        })
    }

    pub fn map_piezo_device_to_host_monotonic_ns(&self, device_us: u64) -> Option<f64> {
        interpolate_source_to_host(&self.piezo, device_us)
    }

    pub fn map_host_monotonic_to_camera_sensor(&self, host_monotonic_ns: u64) -> Option<f64> {
        interpolate_host_to_source(&self.camera, host_monotonic_ns as f64)
    }

    pub fn has_anchor(&self, domain: ClockDomain) -> bool {
        match domain {
            ClockDomain::CameraSensorUs => !self.camera.is_empty(),
            ClockDomain::PiezoDeviceUs => !self.piezo.is_empty(),
            ClockDomain::HostMonotonicNs => !self.camera.is_empty() || !self.piezo.is_empty(),
            ClockDomain::HostWallUnixNs => self
                .camera
                .iter()
                .chain(self.piezo.iter())
                .any(|anchor| anchor.host_wall_unix_ns.is_some()),
        }
    }
}

fn check_alignment_anchors(
    domain: ClockDomain,
    anchors: &[ClockAnchor],
) -> Result<(), ClockAlignmentError> {
    if anchors.len() > MAX_CLOCK_ALIGNMENT_ANCHORS_PER_DOMAIN {
        return Err(ClockAlignmentError::TooManyAnchors {
            domain,
            count: anchors.len(),
            limit: MAX_CLOCK_ALIGNMENT_ANCHORS_PER_DOMAIN,
        });
    }
    for pair in anchors.windows(2) {
        let Some(first) = pair.first() else {
            continue;
        };
        let Some(second) = pair.get(1) else {
            continue;
        };
        if second.source_us <= first.source_us
            || second.host_monotonic_ns <= first.host_monotonic_ns
        {
            return Err(ClockAlignmentError::NonIncreasingAnchor { domain });
        }
    }
    Ok(())
}

fn interpolate_source_to_host(anchors: &[ClockAnchor], source_us: u64) -> Option<f64> {
    let first = anchors.first()?;
    let last = anchors.last()?;
    if source_us < first.source_us || source_us > last.source_us {
        return None;
    }
    if source_us == first.source_us {
        return Some(first.host_monotonic_ns as f64);
    }
    if source_us == last.source_us {
        return Some(last.host_monotonic_ns as f64);
    }
    let upper_index = anchors.partition_point(|anchor| anchor.source_us <= source_us);
    let lower = anchors.get(upper_index.checked_sub(1)?)?;
    let upper = anchors.get(upper_index)?;
    let source_span = upper.source_us.checked_sub(lower.source_us)? as f64;
    let host_span = upper
        .host_monotonic_ns
        .checked_sub(lower.host_monotonic_ns)? as f64;
    if source_span <= 0.0 || host_span <= 0.0 {
        return None;
    }
    let fraction = source_us.saturating_sub(lower.source_us) as f64 / source_span;
    Some(lower.host_monotonic_ns as f64 + fraction * host_span)
}

fn interpolate_host_to_source(anchors: &[ClockAnchor], host_monotonic_ns: f64) -> Option<f64> {
    let first = anchors.first()?;
    let last = anchors.last()?;
    if host_monotonic_ns < first.host_monotonic_ns as f64
        || host_monotonic_ns > last.host_monotonic_ns as f64
    {
        return None;
    }
    if host_monotonic_ns == first.host_monotonic_ns as f64 {
        return Some(first.source_us as f64);
    }
    if host_monotonic_ns == last.host_monotonic_ns as f64 {
        return Some(last.source_us as f64);
    }
    let upper_index =
        anchors.partition_point(|anchor| (anchor.host_monotonic_ns as f64) <= host_monotonic_ns);
    let lower = anchors.get(upper_index.checked_sub(1)?)?;
    let upper = anchors.get(upper_index)?;
    let host_span = upper
        .host_monotonic_ns
        .checked_sub(lower.host_monotonic_ns)? as f64;
    let source_span = upper.source_us.checked_sub(lower.source_us)? as f64;
    if host_span <= 0.0 || source_span <= 0.0 {
        return None;
    }
    let fraction = (host_monotonic_ns - lower.host_monotonic_ns as f64) / host_span;
    Some(lower.source_us as f64 + fraction * source_span)
}

#[derive(Clone, Copy, Debug)]
pub struct HostClock {
    origin: Instant,
    unix_ns_at_origin: Option<u64>,
}

impl HostClock {
    pub fn capture() -> Self {
        Self::capture_at(Instant::now(), unix_time_ns())
    }

    pub fn capture_at(origin: Instant, unix_ns_at_origin: Option<u64>) -> Self {
        Self {
            origin,
            unix_ns_at_origin: unix_ns_at_origin.filter(|value| *value != 0),
        }
    }

    pub fn monotonic_ns_at(&self, instant: Instant) -> u64 {
        let elapsed = instant.saturating_duration_since(self.origin);
        u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
    }

    pub fn host_monotonic_ns(&self) -> u64 {
        self.monotonic_ns_at(Instant::now())
    }

    pub fn unix_ns_at_origin(&self) -> Option<u64> {
        self.unix_ns_at_origin
    }

    pub fn wall_unix_ns_for_monotonic(&self, host_monotonic_ns: u64) -> Option<u64> {
        self.unix_ns_at_origin
            .map(|origin_unix_ns| origin_unix_ns.saturating_add(host_monotonic_ns))
    }

    pub fn wall_unix_ns_at(&self, instant: Instant) -> Option<u64> {
        self.wall_unix_ns_for_monotonic(self.monotonic_ns_at(instant))
    }
}

fn unix_time_ns() -> Option<u64> {
    let duration = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration,
        Err(_) => return None,
    };
    match u64::try_from(duration.as_nanos()) {
        Ok(value) if value != 0 => Some(value),
        Ok(_) | Err(_) => None,
    }
}

static PROCESS_HOST_CLOCK: OnceLock<HostClock> = OnceLock::new();

pub fn host_clock() -> &'static HostClock {
    PROCESS_HOST_CLOCK.get_or_init(HostClock::capture)
}

pub fn host_monotonic_ns() -> u64 {
    host_clock().host_monotonic_ns()
}

pub fn host_monotonic_ns_at(instant: Instant) -> u64 {
    host_clock().monotonic_ns_at(instant)
}

pub fn host_wall_unix_ns_at(instant: Instant) -> Option<u64> {
    host_clock().wall_unix_ns_at(instant)
}

pub fn host_wall_unix_ns_for_monotonic(host_monotonic_ns: u64) -> Option<u64> {
    host_clock().wall_unix_ns_for_monotonic(host_monotonic_ns)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn camera_anchor(source_us: u64, host_monotonic_ns: u64) -> ClockAnchor {
        ClockAnchor {
            source_domain: ClockDomain::CameraSensorUs,
            method: ClockAnchorMethod::CameraBatchReceipt,
            source_us,
            host_monotonic_ns,
            host_wall_unix_ns: Some(1_700_000_000_000_000_000 + host_monotonic_ns),
        }
    }

    fn piezo_anchor(device_us: u64, host_monotonic_ns: u64) -> ClockAnchor {
        ClockAnchor {
            source_domain: ClockDomain::PiezoDeviceUs,
            method: ClockAnchorMethod::PiezoSamplePair,
            source_us: device_us,
            host_monotonic_ns,
            host_wall_unix_ns: None,
        }
    }

    fn test_error(message: &'static str) -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::other(message))
    }

    #[test]
    fn anchor_round_trip_and_bounds_errors() -> Result<(), Box<dyn std::error::Error>> {
        let anchor = camera_anchor(12_345, 777_000);
        let encoded = anchor.encode()?;
        assert_eq!(ClockAnchor::decode(&encoded), Ok(anchor));
        let piezo = piezo_anchor(100, 500);
        let encoded = piezo.encode()?;
        assert_eq!(ClockAnchor::decode(&encoded), Ok(piezo));
        assert_eq!(
            ClockAnchor::decode(&encoded[..31]),
            Err(ClockAnchorError::InvalidLength { length: 31 })
        );
        let mut bad_magic = encoded;
        bad_magic[0] = b'X';
        assert!(matches!(
            ClockAnchor::decode(&bad_magic),
            Err(ClockAnchorError::InvalidMagic { .. })
        ));
        let mut bad_domain = encoded;
        bad_domain[4] = 9;
        assert_eq!(
            ClockAnchor::decode(&bad_domain),
            Err(ClockAnchorError::InvalidSourceDomain { code: 9 })
        );
        let mut bad_method = encoded;
        bad_method[5] = 9;
        assert_eq!(
            ClockAnchor::decode(&bad_method),
            Err(ClockAnchorError::InvalidMethod { code: 9 })
        );
        let mut reserved = encoded;
        reserved[6] = 1;
        assert_eq!(
            ClockAnchor::decode(&reserved),
            Err(ClockAnchorError::NonZeroReserved { value: 1 })
        );
        let mismatch = ClockAnchor {
            source_domain: ClockDomain::PiezoDeviceUs,
            method: ClockAnchorMethod::CameraBatchReceipt,
            source_us: 1,
            host_monotonic_ns: 1,
            host_wall_unix_ns: None,
        };
        assert_eq!(
            mismatch.validate(),
            Err(ClockAnchorError::MethodDomainMismatch {
                method: ClockAnchorMethod::CameraBatchReceipt,
                source_domain: ClockDomain::PiezoDeviceUs,
            })
        );
        let zero_wall = ClockAnchor {
            host_wall_unix_ns: Some(0),
            ..anchor
        };
        assert_eq!(zero_wall.validate(), Err(ClockAnchorError::ZeroHostWall));
        Ok(())
    }

    #[test]
    fn tracker_enforces_domain_order_and_summarizes_cross_modal_anchors() {
        let mut tracker = ClockAnchorTracker::default();
        assert_eq!(tracker.observe(camera_anchor(1_000, 10_000)), Ok(()));
        assert_eq!(tracker.observe(piezo_anchor(100, 5_000)), Ok(()));
        assert_eq!(tracker.observe(camera_anchor(2_000, 20_000)), Ok(()));
        assert_eq!(tracker.observe(piezo_anchor(300, 15_000)), Ok(()));
        let summary = tracker.summary();
        assert_eq!(summary.count, 4);
        assert_eq!(summary.camera_count, 2);
        assert_eq!(summary.piezo_count, 2);
        assert_eq!(summary.alignment_status(), ClockAlignmentStatus::CrossModal);
        assert_eq!(summary.camera_anchor_span_us(), Some(1_000));
        assert_eq!(summary.piezo_anchor_span_us(), Some(200));
        assert_eq!(
            tracker.observe(camera_anchor(1_500, 30_000)),
            Err(ClockAnchorSequenceError::SourceRegression {
                domain: ClockDomain::CameraSensorUs,
                previous: 2_000,
                current: 1_500,
            })
        );
        assert_eq!(
            tracker.observe(piezo_anchor(400, 14_000)),
            Err(ClockAnchorSequenceError::HostMonotonicRegression {
                domain: ClockDomain::PiezoDeviceUs,
                previous: 15_000,
                current: 14_000,
            })
        );
    }

    #[test]
    fn sampler_emits_first_periodic_and_final_anchors_without_duplicates()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut sampler = ClockAnchorSampler::default();
        let first = camera_anchor(1_000, 100_000_000);
        assert_eq!(sampler.observe(first)?, Some(first));
        assert_eq!(
            sampler.observe(camera_anchor(1_000, 150_000_000))?,
            None,
            "a repeated sensor timestamp must not emit an ambiguous anchor"
        );
        let pending = camera_anchor(1_500, 600_000_000);
        assert_eq!(sampler.observe(pending)?, None);
        let periodic = camera_anchor(2_000, 1_200_000_000);
        assert_eq!(sampler.observe(periodic)?, Some(periodic));
        let piezo_first = piezo_anchor(50, 1_250_000_000);
        assert_eq!(sampler.observe(piezo_first)?, Some(piezo_first));
        let piezo_final = piezo_anchor(75, 1_275_000_000);
        assert_eq!(sampler.observe(piezo_final)?, None);
        let final_anchors = sampler.finish();
        assert_eq!(final_anchors, vec![piezo_final]);
        assert!(sampler.finish().is_empty());
        assert_eq!(
            sampler.observe(camera_anchor(2_500, 1_000_000_000)),
            Err(ClockAnchorSequenceError::HostMonotonicRegression {
                domain: ClockDomain::CameraSensorUs,
                previous: 1_200_000_000,
                current: 1_000_000_000,
            })
        );
        Ok(())
    }

    #[test]
    fn alignment_interpolates_within_piezo_and_camera_anchor_brackets()
    -> Result<(), Box<dyn std::error::Error>> {
        let anchors = [
            camera_anchor(1_000_000, 100_000_000),
            camera_anchor(2_000_000, 200_000_000),
            piezo_anchor(0, 100_000_000),
            piezo_anchor(500_000, 200_000_000),
        ];
        let alignment = ClockAlignment::from_anchors(anchors)?;
        let mapped = alignment
            .map_piezo_device_to_camera_sensor(250_000)
            .ok_or_else(|| test_error("expected aligned sample"))?;
        assert!((mapped.host_monotonic_ns - 150_000_000.0).abs() < 1e-6);
        assert!((mapped.camera_sensor_us - 1_500_000.0).abs() < 1e-6);
        assert!(
            alignment
                .map_piezo_device_to_camera_sensor(500_001)
                .is_none()
        );
        assert!(alignment.map_piezo_device_to_camera_sensor(0).is_some());
        assert!(
            alignment
                .map_piezo_device_to_camera_sensor(500_000)
                .is_some()
        );
        let host_mapped = alignment
            .map_host_monotonic_to_camera_sensor(150_000_000)
            .ok_or_else(|| test_error("expected host monotonic mapping"))?;
        assert!((host_mapped - 1_500_000.0).abs() < 1e-6);
        assert!(
            alignment
                .map_host_monotonic_to_camera_sensor(99_999_999)
                .is_none()
        );
        assert!(
            alignment
                .map_host_monotonic_to_camera_sensor(200_000_001)
                .is_none()
        );
        let camera_only = ClockAlignment::from_anchors([camera_anchor(1_000, 10_000)])?;
        assert_eq!(camera_only.map_piezo_device_to_camera_sensor(1_000), None);
        assert_eq!(
            camera_only.map_host_monotonic_to_camera_sensor(10_000),
            Some(1_000.0)
        );
        Ok(())
    }

    #[test]
    fn host_clock_maps_instant_and_wall_from_one_origin() {
        let origin = Instant::now();
        let clock = HostClock::capture_at(origin, Some(1_700_000_000_000_000_000));
        let later = origin + Duration::from_millis(25);
        assert_eq!(clock.monotonic_ns_at(later), 25_000_000);
        assert_eq!(
            clock.wall_unix_ns_at(later),
            Some(1_700_000_000_025_000_000)
        );
        let before = origin.checked_sub(Duration::from_millis(5));
        if let Some(before) = before {
            assert_eq!(clock.monotonic_ns_at(before), 0);
        }
        let unknown = HostClock::capture_at(origin, None);
        assert_eq!(unknown.wall_unix_ns_at(later), None);
    }
}
