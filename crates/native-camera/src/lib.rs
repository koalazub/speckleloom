pub use native_stream_types::{
    EVK4_HOT_PIXEL_DETECTION_PROFILE, EVK4_HOT_PIXEL_PROFILE, EVK4_PIXEL_MASK_PROFILE,
    EVK4_PIXEL_MASK_WORDS, EVK4_X_MASK_WORDS, EVK4_Y_MASK_WORDS, HotPixelDetectionProfile,
    HotPixelDetectionProfileError, HotPixelProfile, PixelMaskEncoding, PixelMaskProfile,
    PixelMaskProfileError, PixelMaskSupport,
};
mod catalog;
mod configuration;
use capture_protocol_core::{
    configuration::{
        BiasField, Biases, DeviceSensorConfiguration, RateLimiter,
        SensorConfigurationValidationError, SensorMaskField,
        validate_sensor_configuration_detailed,
    },
    wire,
};
pub use catalog::*;
use configuration::{
    ConfigurationSession, ValidatedConfigurationTicket, ValidatedSensorConfiguration,
};
use native_stream_types::{
    NativeBatch, NativeDeviceInfo, NativeDriverHealth, PREVIEW_SENSOR_BOUNDS, PreviewEdge,
    SensorGeometry, SensorGeometryError,
};
use neuromorphic_drivers::{devices::prophesee_evk4, flag::Flag, usb::Overflow};
use std::{
    cmp::{Ordering, Reverse},
    collections::{BinaryHeap, VecDeque},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HotPixelGeometryError {
    #[error("hot-pixel baseline geometry {width}x{height} is outside the supported sensor bounds")]
    OutsideSensorBounds { width: u32, height: u32 },
    #[error("hot-pixel baseline geometry overflows")]
    Overflow,
    #[error("{0}")]
    MaskProfile(#[from] PixelMaskProfileError),
    #[error("{0}")]
    DetectionProfile(#[from] HotPixelDetectionProfileError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeTransportBudget {
    pub buffer_bytes: usize,
    pub ring_slots: usize,
    pub transfer_queue_depth: usize,
}

impl NativeTransportBudget {
    pub const RELEASE: Self = Self {
        buffer_bytes: 32 * 1024,
        ring_slots: 4096,
        transfer_queue_depth: 32,
    };

    pub const fn transport_bytes(self) -> usize {
        self.buffer_bytes * self.ring_slots
    }

    pub const fn allocated_bytes(self) -> usize {
        self.buffer_bytes * (self.ring_slots + self.transfer_queue_depth)
    }
}

pub const NATIVE_TRANSPORT_BUDGET: NativeTransportBudget = NativeTransportBudget::RELEASE;

const DRIVER_BUFFER_BYTES: usize = NATIVE_TRANSPORT_BUDGET.buffer_bytes;
const DRIVER_RING_BUFFER_COUNT: usize = NATIVE_TRANSPORT_BUDGET.ring_slots;
const DRIVER_TRANSPORT_BUDGET_BYTES: usize = NATIVE_TRANSPORT_BUDGET.transport_bytes();
const DRIVER_TRANSFER_QUEUE_LENGTH: usize = NATIVE_TRANSPORT_BUDGET.transfer_queue_depth;
#[cfg(test)]
const DRIVER_USB_CONFIGURATION: neuromorphic_drivers::usb::Configuration =
    neuromorphic_drivers::usb::Configuration {
        buffer_length: DRIVER_BUFFER_BYTES,
        ring_length: DRIVER_RING_BUFFER_COUNT,
        transfer_queue_length: DRIVER_TRANSFER_QUEUE_LENGTH,
        allow_dma: false,
    };
const _: () =
    assert!(DRIVER_BUFFER_BYTES * DRIVER_RING_BUFFER_COUNT == DRIVER_TRANSPORT_BUDGET_BYTES);
const _: () = assert!(DRIVER_RING_BUFFER_COUNT > 8 * DRIVER_TRANSFER_QUEUE_LENGTH);
const _: () = assert!(
    DRIVER_TRANSPORT_BUDGET_BYTES >= 4 * DRIVER_BUFFER_BYTES * DRIVER_TRANSFER_QUEUE_LENGTH
);
const DRIVER_READ_TIMEOUT: Duration = Duration::from_millis(100);
const MAX_QUEUED_BATCHES: usize = 1;
const MAX_QUEUED_RECORDING_BATCHES: usize = 32;
pub const CONFIGURATION_COMPLETION_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelBaselineStatus {
    Idle,
    Running,
    Completed,
    Cancelled,
    RejectedStaleGeneration,
    RejectedAlreadyRunning,
    RejectedUnknownGeneration,
    RejectedNotIdle,
    RejectedGeometry,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HotPixelCandidate {
    pub x: u16,
    pub y: u16,
    pub event_count: u64,
    pub rate_hz: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotPixelBaselineReport {
    pub status: HotPixelBaselineStatus,
    pub generation: u64,
    pub mask_profile: PixelMaskProfile,
    pub detection_profile: HotPixelDetectionProfile,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub start_sensor_time_us: u64,
    pub end_sensor_time_us: u64,
    pub window_duration_us: u64,
    pub sampled_event_count: u64,
    pub median_rate_hz: f64,
    pub threshold_rate_hz: f64,
    pub candidate_count: u32,
    pub overflow_count: u32,
    pub candidates: Vec<HotPixelCandidate>,
    pub pixel_mask: Vec<u64>,
}

#[derive(Debug)]
struct ActiveHotPixelBaseline {
    generation: u64,
    start_sensor_time_us: u64,
    end_sensor_time_us: u64,
    anchored: bool,
    sampled_event_count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RankedPixel {
    event_count: u64,
    index: u32,
}

impl Ord for RankedPixel {
    fn cmp(&self, other: &Self) -> Ordering {
        self.event_count
            .cmp(&other.event_count)
            .then_with(|| other.index.cmp(&self.index))
    }
}

impl PartialOrd for RankedPixel {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug)]
pub struct HotPixelDetector {
    profile: HotPixelProfile,
    width: u32,
    height: u32,
    counts: Vec<u64>,
    active: Option<ActiveHotPixelBaseline>,
    last_generation: u64,
}

impl HotPixelDetector {
    pub fn new(profile: HotPixelProfile) -> Result<Self, HotPixelGeometryError> {
        let width = profile.mask.sensor_width;
        let height = profile.mask.sensor_height;
        let geometry =
            SensorGeometry::new_bounded(width, height, PREVIEW_SENSOR_BOUNDS).map_err(|error| {
                match error {
                    SensorGeometryError::ZeroDimension { .. }
                    | SensorGeometryError::EdgeExceeded { .. }
                    | SensorGeometryError::PixelCountExceeded { .. } => {
                        HotPixelGeometryError::OutsideSensorBounds { width, height }
                    }
                    SensorGeometryError::PixelCountOverflow { .. } => {
                        HotPixelGeometryError::Overflow
                    }
                }
            })?;
        let Ok(pixels) = geometry.pixel_count_usize() else {
            return Err(HotPixelGeometryError::Overflow);
        };
        profile.mask.validate()?;
        profile.detection.validate()?;
        Ok(Self {
            profile,
            width: geometry.width(),
            height: geometry.height(),
            counts: vec![0; pixels],
            active: None,
            last_generation: 0,
        })
    }

    pub fn profile(&self) -> HotPixelProfile {
        self.profile
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn rejected_geometry_report(
        profile: HotPixelProfile,
        generation: u64,
        sensor_width: u32,
        sensor_height: u32,
    ) -> HotPixelBaselineReport {
        let width = report_edge(sensor_width, profile.mask.sensor_width);
        let height = report_edge(sensor_height, profile.mask.sensor_height);
        let word_count = profile.mask.word_count.max(1);
        HotPixelBaselineReport {
            status: HotPixelBaselineStatus::RejectedGeometry,
            generation,
            mask_profile: PixelMaskProfile {
                sensor_width: width,
                sensor_height: height,
                word_count,
                ..profile.mask
            },
            detection_profile: profile.detection,
            sensor_width: width,
            sensor_height: height,
            start_sensor_time_us: 0,
            end_sensor_time_us: 0,
            window_duration_us: 0,
            sampled_event_count: 0,
            median_rate_hz: 0.0,
            threshold_rate_hz: 0.0,
            candidate_count: 0,
            overflow_count: 0,
            candidates: Vec::new(),
            pixel_mask: vec![0; word_count],
        }
    }

    pub fn start(&mut self, generation: u64, sensor_clock_us: u64) -> HotPixelBaselineReport {
        self.start_internal(generation, Some(sensor_clock_us))
    }

    pub fn start_unanchored(&mut self, generation: u64) -> HotPixelBaselineReport {
        self.start_internal(generation, None)
    }

    fn start_internal(
        &mut self,
        generation: u64,
        sensor_clock_us: Option<u64>,
    ) -> HotPixelBaselineReport {
        if generation == 0 || generation <= self.last_generation {
            return self
                .rejection_report(HotPixelBaselineStatus::RejectedStaleGeneration, generation);
        }
        if self.active.is_some() {
            return self
                .rejection_report(HotPixelBaselineStatus::RejectedAlreadyRunning, generation);
        }
        self.counts.fill(0);
        let start = sensor_clock_us.unwrap_or(0);
        self.active = Some(ActiveHotPixelBaseline {
            generation,
            start_sensor_time_us: start,
            end_sensor_time_us: start,
            anchored: sensor_clock_us.is_some(),
            sampled_event_count: 0,
        });
        self.last_generation = generation;
        self.empty_report(HotPixelBaselineStatus::Running, generation, start, start)
    }

    pub fn observe(&mut self, batch: &NativeBatch) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if !active.anchored {
            active.anchored = true;
            active.start_sensor_time_us = batch
                .events
                .first()
                .map_or(batch.sensor_clock_us, |event| event.t_us);
            active.end_sensor_time_us = batch
                .events
                .last()
                .map_or(batch.sensor_clock_us, |event| event.t_us)
                .max(batch.sensor_clock_us);
        } else {
            active.end_sensor_time_us = active.end_sensor_time_us.max(batch.sensor_clock_us);
        }
        let width = self.width;
        let height = self.height;
        for event in &batch.events {
            active.sampled_event_count = active.sampled_event_count.saturating_add(1);
            if u32::from(event.x) < width && u32::from(event.y) < height {
                let index = event.y as usize * width as usize + event.x as usize;
                if let Some(count) = self.counts.get_mut(index) {
                    *count = count.saturating_add(1);
                }
            }
        }
    }

    pub fn finish(&mut self, generation: u64) -> HotPixelBaselineReport {
        let Some(active) = self.active.take() else {
            let status = if generation == 0 || generation <= self.last_generation {
                HotPixelBaselineStatus::RejectedStaleGeneration
            } else {
                HotPixelBaselineStatus::RejectedUnknownGeneration
            };
            return self.rejection_report(status, generation);
        };
        if active.generation != generation {
            let status = if generation == 0 || generation <= self.last_generation {
                HotPixelBaselineStatus::RejectedStaleGeneration
            } else {
                HotPixelBaselineStatus::RejectedUnknownGeneration
            };
            self.active = Some(active);
            return self.rejection_report(status, generation);
        }
        let report = self.completed_report(active);
        self.counts.fill(0);
        report
    }

    pub fn cancel(&mut self) -> Option<HotPixelBaselineReport> {
        let active = self.active.take()?;
        let mut report = self.empty_report(
            HotPixelBaselineStatus::Cancelled,
            active.generation,
            active.start_sensor_time_us,
            active.end_sensor_time_us,
        );
        report.sampled_event_count = active.sampled_event_count;
        self.counts.fill(0);
        Some(report)
    }

    fn completed_report(&mut self, active: ActiveHotPixelBaseline) -> HotPixelBaselineReport {
        let window_duration_us = active
            .end_sensor_time_us
            .saturating_sub(active.start_sensor_time_us);
        let minimum_events = self.profile.detection.minimum_events;
        if active.sampled_event_count < minimum_events || window_duration_us == 0 {
            return HotPixelBaselineReport {
                sampled_event_count: active.sampled_event_count,
                start_sensor_time_us: active.start_sensor_time_us,
                end_sensor_time_us: active.end_sensor_time_us,
                window_duration_us,
                ..self.empty_report(
                    HotPixelBaselineStatus::Completed,
                    active.generation,
                    active.start_sensor_time_us,
                    active.end_sensor_time_us,
                )
            };
        }
        let seconds = window_duration_us as f64 / 1_000_000.0;
        let mut sorted_counts = self.counts.clone();
        let median_count = median_event_count(&mut sorted_counts);
        let median_rate_hz = median_count / seconds;
        let median_multiplier = f64::from(self.profile.detection.median_multiplier);
        let threshold_rate_hz = median_rate_hz * median_multiplier;
        let threshold_count = median_count * median_multiplier;
        let candidate_limit = self.profile.detection.candidate_limit;
        let mut selected = BinaryHeap::with_capacity(candidate_limit + 1);
        let mut qualifying_count = 0_u64;
        for (index, count) in self.counts.iter().copied().enumerate() {
            if count >= minimum_events && count as f64 > threshold_count {
                qualifying_count = qualifying_count.saturating_add(1);
                selected.push(Reverse(RankedPixel {
                    event_count: count,
                    index: index as u32,
                }));
                if selected.len() > candidate_limit {
                    selected.pop();
                }
            }
        }
        let mut ranked = selected
            .into_iter()
            .map(|Reverse(pixel)| pixel)
            .collect::<Vec<_>>();
        ranked.sort_by(|left, right| right.cmp(left));
        let candidates = ranked
            .iter()
            .map(|pixel| {
                let index = pixel.index as usize;
                HotPixelCandidate {
                    x: (index % self.width as usize) as u16,
                    y: (index / self.width as usize) as u16,
                    event_count: pixel.event_count,
                    rate_hz: pixel.event_count as f64 / seconds,
                }
            })
            .collect::<Vec<_>>();
        HotPixelBaselineReport {
            status: HotPixelBaselineStatus::Completed,
            generation: active.generation,
            mask_profile: self.profile.mask,
            detection_profile: self.profile.detection,
            sensor_width: self.width,
            sensor_height: self.height,
            start_sensor_time_us: active.start_sensor_time_us,
            end_sensor_time_us: active.end_sensor_time_us,
            window_duration_us,
            sampled_event_count: active.sampled_event_count,
            median_rate_hz,
            threshold_rate_hz,
            candidate_count: candidates.len() as u32,
            overflow_count: qualifying_count
                .saturating_sub(candidates.len() as u64)
                .min(u64::from(u32::MAX)) as u32,
            pixel_mask: hot_pixel_mask(&self.profile.mask, &candidates),
            candidates,
        }
    }

    fn rejection_report(
        &self,
        status: HotPixelBaselineStatus,
        generation: u64,
    ) -> HotPixelBaselineReport {
        self.empty_report(status, generation, 0, 0)
    }

    fn empty_report(
        &self,
        status: HotPixelBaselineStatus,
        generation: u64,
        start_sensor_time_us: u64,
        end_sensor_time_us: u64,
    ) -> HotPixelBaselineReport {
        HotPixelBaselineReport {
            status,
            generation,
            mask_profile: self.profile.mask,
            detection_profile: self.profile.detection,
            sensor_width: self.width,
            sensor_height: self.height,
            start_sensor_time_us,
            end_sensor_time_us,
            window_duration_us: end_sensor_time_us.saturating_sub(start_sensor_time_us),
            sampled_event_count: 0,
            median_rate_hz: 0.0,
            threshold_rate_hz: 0.0,
            candidate_count: 0,
            overflow_count: 0,
            candidates: Vec::new(),
            pixel_mask: vec![0_u64; self.profile.mask.word_count],
        }
    }
}

fn report_edge(primary: u32, fallback: u32) -> u32 {
    if PreviewEdge::new(primary).is_ok() {
        primary
    } else if PreviewEdge::new(fallback).is_ok() {
        fallback
    } else {
        1
    }
}

fn median_event_count(counts: &mut [u64]) -> f64 {
    let length = counts.len();
    if length == 0 {
        return 0.0;
    }
    let middle = length / 2;
    let upper = {
        let (_, upper, _) = counts.select_nth_unstable(middle);
        *upper
    };
    if length % 2 == 1 {
        upper as f64
    } else {
        let lower = counts[..middle].iter().copied().max().unwrap_or(0);
        (lower as f64 + upper as f64) / 2.0
    }
}

fn hot_pixel_mask(profile: &PixelMaskProfile, candidates: &[HotPixelCandidate]) -> Vec<u64> {
    let mut mask = vec![0_u64; profile.word_count];
    for (ordinal, candidate) in candidates.iter().enumerate() {
        if profile
            .place_pixel(&mut mask, ordinal, candidate.x, candidate.y)
            .is_err()
        {
            break;
        }
    }
    mask
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraOpenErrorKind {
    Unavailable,
    Busy,
    PermissionDenied,
    Communication,
    Unsupported,
    OpenFailure,
}

impl CameraOpenErrorKind {
    pub fn category(self) -> &'static str {
        match self {
            Self::Unavailable => "camera_unavailable",
            Self::Busy => "camera_busy",
            Self::PermissionDenied => "camera_permission",
            Self::Communication => "camera_read",
            Self::Unsupported => "camera_unsupported",
            Self::OpenFailure => "camera_open",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CameraOpenError {
    #[error("could not open {context} for {model} from {provider}: {source}")]
    Provider {
        kind: CameraOpenErrorKind,
        provider: CameraProviderId,
        model: CameraModelId,
        context: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("no supported camera was found")]
    NoDevice { identity: Option<CameraIdentity> },
    #[error("multiple cameras matched the requested identity: {count}")]
    MultipleDevices { count: usize },
    #[error("camera {identity} has no provider adapter: {reason:?}")]
    UnsupportedDevice {
        identity: CameraIdentity,
        reason: CameraUnsupportedReason,
    },
    #[error("configuration is unavailable for {provider} {model}")]
    ConfigurationUnsupported {
        provider: CameraProviderId,
        model: CameraModelId,
    },
    #[error("camera discovery failed: {source}")]
    Discovery {
        #[source]
        source: CameraDiscoveryError,
    },
    #[error("could not initialize the USB event loop: {source}")]
    EventLoop {
        #[source]
        source: neuromorphic_drivers::usb::Error,
    },
    #[error("could not start the native camera reader: {source}")]
    ReaderSpawn {
        #[source]
        source: std::io::Error,
    },
    #[error("unsupported camera width {width}")]
    UnsupportedWidth { width: u32 },
    #[error("unsupported camera height {height}")]
    UnsupportedHeight { height: u32 },
    #[error("{0}")]
    Configuration(#[from] NativeConfigurationValidationError),
}

impl CameraOpenError {
    pub fn kind(&self) -> CameraOpenErrorKind {
        match self {
            Self::Provider { kind, .. } => *kind,
            Self::EventLoop { .. } | Self::ReaderSpawn { .. } | Self::Configuration(_) => {
                CameraOpenErrorKind::OpenFailure
            }
            Self::NoDevice { .. } => CameraOpenErrorKind::Unavailable,
            Self::MultipleDevices { .. } => CameraOpenErrorKind::OpenFailure,
            Self::UnsupportedDevice { .. }
            | Self::ConfigurationUnsupported { .. }
            | Self::UnsupportedWidth { .. }
            | Self::UnsupportedHeight { .. } => CameraOpenErrorKind::Unsupported,
            Self::Discovery { .. } => CameraOpenErrorKind::OpenFailure,
        }
    }

    pub fn category(&self) -> &'static str {
        self.kind().category()
    }
}

#[cfg(test)]
fn classify_libusb_error(error: neuromorphic_drivers::rusb::Error) -> CameraOpenErrorKind {
    camera_open_error_kind(neuromorphic_drivers::usb::classify_rusb_error(error))
}

fn camera_open_error_kind(class: neuromorphic_drivers::usb::ErrorClass) -> CameraOpenErrorKind {
    use neuromorphic_drivers::usb::ErrorClass;
    match class {
        ErrorClass::Unavailable => CameraOpenErrorKind::Unavailable,
        ErrorClass::Busy => CameraOpenErrorKind::Busy,
        ErrorClass::PermissionDenied => CameraOpenErrorKind::PermissionDenied,
        ErrorClass::Unsupported => CameraOpenErrorKind::Unsupported,
        ErrorClass::Communication => CameraOpenErrorKind::Communication,
    }
}

pub use neuromorphic_drivers::devices::prophesee_evk4::{
    Biases as NativeSensorBiases, Clock as NativeSensorClock, RateLimiter as NativeRateLimiter,
};

fn native_bias_value(biases: &NativeSensorBiases, field: BiasField) -> i16 {
    i16::from(match field {
        BiasField::Pr => biases.pr,
        BiasField::Fo => biases.fo,
        BiasField::Hpf => biases.hpf,
        BiasField::DiffOn => biases.diff_on,
        BiasField::Diff => biases.diff,
        BiasField::DiffOff => biases.diff_off,
        BiasField::Inv => biases.inv,
        BiasField::Refr => biases.refr,
        BiasField::Reqpuy => biases.reqpuy,
        BiasField::Reqpux => biases.reqpux,
        BiasField::Sendreqpdy => biases.sendreqpdy,
        BiasField::Unknown1 => biases.unknown_1,
        BiasField::Unknown2 => biases.unknown_2,
    })
}

fn set_native_bias(biases: &mut NativeSensorBiases, field: BiasField, value: u8) {
    match field {
        BiasField::Pr => biases.pr = value,
        BiasField::Fo => biases.fo = value,
        BiasField::Hpf => biases.hpf = value,
        BiasField::DiffOn => biases.diff_on = value,
        BiasField::Diff => biases.diff = value,
        BiasField::DiffOff => biases.diff_off = value,
        BiasField::Inv => biases.inv = value,
        BiasField::Refr => biases.refr = value,
        BiasField::Reqpuy => biases.reqpuy = value,
        BiasField::Reqpux => biases.reqpux = value,
        BiasField::Sendreqpdy => biases.sendreqpdy = value,
        BiasField::Unknown1 => biases.unknown_1 = value,
        BiasField::Unknown2 => biases.unknown_2 = value,
    }
}

fn mask_words<const N: usize>(
    mask: SensorMaskField,
    words: &[u64],
) -> Result<[u64; N], NativeConfigurationValidationError> {
    match <[u64; N]>::try_from(words) {
        Ok(words) => Ok(words),
        Err(_) => Err(NativeConfigurationValidationError::MaskWordCount {
            mask,
            expected: N,
            actual: words.len(),
        }),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NativeConfigurationValidationError {
    #[error("EVK4 y_mask selects rows beyond its 720-pixel geometry")]
    YMaskBeyondGeometry,
    #[error("{mask} selects bits beyond the EVK4 sensor geometry")]
    MaskTrailingBits { mask: SensorMaskField },
    #[error(
        "pixel mask entry {offset} encodes one-based sensor index {code}, above the EVK4 geometry"
    )]
    PixelMaskBeyondGeometry { offset: usize, code: u32 },
    #[error("pixel mask entry {offset} could not be read for the EVK4 pixel-mask profile")]
    PixelMaskEntryUnreadable { offset: usize },
    #[error("pixel mask entry {offset} is invalid for the EVK4 pixel-mask geometry")]
    PixelMaskEntryInvalid { offset: usize },
    #[error("EVK4 pixel-mask profile is invalid")]
    PixelMaskProfileInvalid,
    #[error("application rate-limiter period must be 1..=200 microseconds")]
    RateLimiterPeriod,
    #[error("rate-limiter event count exceeds the 22-bit EVK4 register")]
    RateLimiterEventCount,
    #[error("EVK4 clock mode {clock:?} is not supported")]
    UnsupportedClock { clock: wire::ClockValue },
    #[error("EVK4 {field} bias register value {value} must fit unsigned 8 bits")]
    BiasRegisterOutOfRange { field: BiasField, value: i16 },
    #[error("EVK4 {field} bias is outside the supported bounds")]
    BiasOutOfBounds { field: BiasField },
    #[error("{mask} requires exactly {expected} 64-bit words, received {actual}")]
    MaskWordCount {
        mask: SensorMaskField,
        expected: usize,
        actual: usize,
    },
    #[error("EVK4 external trigger, clock and event-rate control require reopen")]
    RequiresReopen,
    #[error("EVK4 {field:?} bias is not user-writable")]
    BiasNotWritable { field: BiasField },
}

impl NativeConfigurationValidationError {
    fn from_sensor_configuration(error: SensorConfigurationValidationError) -> Self {
        match error {
            SensorConfigurationValidationError::BiasOutOfBounds { field, .. } => {
                Self::BiasOutOfBounds { field }
            }
            SensorConfigurationValidationError::InvalidMaskLength {
                mask,
                expected,
                actual,
            } => Self::MaskWordCount {
                mask,
                expected,
                actual,
            },
            SensorConfigurationValidationError::MaskTrailingBits { mask, .. } => match mask {
                SensorMaskField::Y => Self::YMaskBeyondGeometry,
                other => Self::MaskTrailingBits { mask: other },
            },
            SensorConfigurationValidationError::PixelMaskProfileInvalid => {
                Self::PixelMaskProfileInvalid
            }
            SensorConfigurationValidationError::PixelMaskEntryUnreadable { offset } => {
                Self::PixelMaskEntryUnreadable { offset }
            }
            SensorConfigurationValidationError::PixelMaskEntryBeyondGeometry { offset, code } => {
                Self::PixelMaskBeyondGeometry {
                    offset,
                    code: code.min(u64::from(u32::MAX)) as u32,
                }
            }
            SensorConfigurationValidationError::PixelMaskEntryInvalid { offset } => {
                Self::PixelMaskEntryInvalid { offset }
            }
            SensorConfigurationValidationError::RateLimiterPeriodOutOfBounds { .. } => {
                Self::RateLimiterPeriod
            }
            SensorConfigurationValidationError::RateLimiterEventCountOutOfBounds { .. } => {
                Self::RateLimiterEventCount
            }
            SensorConfigurationValidationError::UnsupportedClock { clock } => {
                Self::UnsupportedClock { clock }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeSensorConfiguration {
    pub biases: NativeSensorBiases,
    pub x_mask: [u64; EVK4_X_MASK_WORDS],
    pub y_mask: [u64; EVK4_Y_MASK_WORDS],
    pub pixel_mask: [u64; EVK4_PIXEL_MASK_WORDS],
    pub mask_intersection_only: bool,
    pub enable_external_trigger: bool,
    pub clock: NativeSensorClock,
    pub rate_limiter: Option<NativeRateLimiter>,
    pub enable_output: bool,
}

impl NativeSensorConfiguration {
    pub fn evk4_default() -> Self {
        Self::from_driver_configuration(&prophesee_evk4::DEFAULT_CONFIGURATION)
    }

    pub fn from_driver_configuration(configuration: &prophesee_evk4::Configuration) -> Self {
        Self {
            biases: configuration.biases.clone(),
            x_mask: configuration.x_mask,
            y_mask: configuration.y_mask,
            pixel_mask: configuration.pixel_mask,
            mask_intersection_only: configuration.mask_intersection_only,
            enable_external_trigger: configuration.enable_external_trigger,
            clock: configuration.clock.clone(),
            rate_limiter: configuration.rate_limiter.clone(),
            enable_output: configuration.enable_output,
        }
    }

    pub fn from_application_configuration(
        configuration: &DeviceSensorConfiguration,
    ) -> Result<Self, NativeConfigurationValidationError> {
        validate_sensor_configuration_detailed(configuration, None)
            .map_err(NativeConfigurationValidationError::from_sensor_configuration)?;
        let mut biases = Self::evk4_default().biases;
        for field in BiasField::ALL {
            let value = field.value(&configuration.biases);
            let code = field.register_code(value).map_err(|error| {
                NativeConfigurationValidationError::BiasRegisterOutOfRange {
                    field: error.field,
                    value: error.value,
                }
            })?;
            set_native_bias(&mut biases, field, code);
        }
        let x_mask = mask_words(SensorMaskField::X, &configuration.x_mask)?;
        let y_mask = mask_words(SensorMaskField::Y, &configuration.y_mask)?;
        let pixel_mask = mask_words(SensorMaskField::Pixel, &configuration.pixel_mask)?;
        let clock = match configuration.clock {
            wire::ClockValue::Internal => NativeSensorClock::Internal,
            wire::ClockValue::InternalWithOutputEnabled => {
                NativeSensorClock::InternalWithOutputEnabled
            }
            wire::ClockValue::External => NativeSensorClock::External,
        };
        let rate_limiter =
            configuration
                .rate_limiter
                .as_ref()
                .map(|rate_limiter| NativeRateLimiter {
                    reference_period_us: rate_limiter.reference_period_us,
                    maximum_events_per_period: rate_limiter.maximum_events_per_period,
                });
        Ok(Self {
            biases,
            x_mask,
            y_mask,
            pixel_mask,
            mask_intersection_only: configuration.mask_intersection_only,
            enable_external_trigger: configuration.enable_external_trigger,
            clock,
            rate_limiter,
            enable_output: configuration.enable_output,
        })
    }

    pub fn to_application_configuration(&self) -> DeviceSensorConfiguration {
        let mut biases = Biases::default();
        for field in BiasField::ALL {
            field.set(&mut biases, native_bias_value(&self.biases, field));
        }
        DeviceSensorConfiguration {
            biases,
            x_mask: self.x_mask.to_vec(),
            y_mask: self.y_mask.to_vec(),
            pixel_mask: self.pixel_mask.to_vec(),
            mask_intersection_only: self.mask_intersection_only,
            enable_external_trigger: self.enable_external_trigger,
            clock: match self.clock {
                NativeSensorClock::Internal => wire::ClockValue::Internal,
                NativeSensorClock::InternalWithOutputEnabled => {
                    wire::ClockValue::InternalWithOutputEnabled
                }
                NativeSensorClock::External => wire::ClockValue::External,
            },
            rate_limiter: self.rate_limiter.as_ref().map(|rate_limiter| RateLimiter {
                reference_period_us: rate_limiter.reference_period_us,
                maximum_events_per_period: rate_limiter.maximum_events_per_period,
            }),
            enable_output: self.enable_output,
        }
    }

    fn validate(&self) -> Result<(), NativeConfigurationValidationError> {
        let configuration = self.to_application_configuration();
        validate_sensor_configuration_detailed(&configuration, None)
            .map_err(NativeConfigurationValidationError::from_sensor_configuration)
    }

    pub fn validate_live_update_from(
        &self,
        previous: &Self,
    ) -> Result<(), NativeConfigurationValidationError> {
        if self.enable_external_trigger != previous.enable_external_trigger
            || self.clock != previous.clock
            || self.rate_limiter != previous.rate_limiter
        {
            return Err(NativeConfigurationValidationError::RequiresReopen);
        }
        for field in BiasField::ALL {
            if !field.writability().is_writable()
                && native_bias_value(&self.biases, field)
                    != native_bias_value(&previous.biases, field)
            {
                return Err(NativeConfigurationValidationError::BiasNotWritable { field });
            }
        }
        self.validate()
    }

    pub(crate) fn driver_configuration(&self) -> prophesee_evk4::Configuration {
        prophesee_evk4::Configuration {
            biases: self.biases.clone(),
            x_mask: self.x_mask,
            y_mask: self.y_mask,
            pixel_mask: self.pixel_mask,
            mask_intersection_only: self.mask_intersection_only,
            enable_external_trigger: self.enable_external_trigger,
            clock: self.clock.clone(),
            rate_limiter: self.rate_limiter.clone(),
            enable_output: self.enable_output,
        }
    }

    pub(crate) fn to_driver_configuration(
        &self,
    ) -> Result<prophesee_evk4::Configuration, NativeConfigurationValidationError> {
        self.validate()?;
        Ok(self.driver_configuration())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeConfigurationTicket {
    pub session_generation: u64,
    pub request_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeConfigurationCallStatus {
    DriverCallReturned,
    NotificationLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeConfigurationCall {
    Idle,
    Awaiting {
        ticket: NativeConfigurationTicket,
        deadline: Instant,
    },
    Returned {
        ticket: NativeConfigurationTicket,
    },
    Failed {
        ticket: NativeConfigurationTicket,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeConfigurationSubmission {
    pub ticket: NativeConfigurationTicket,
    pub status: NativeConfigurationCallStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NativeConfigurationError {
    #[error("live sensor configuration is unavailable for EVK3 HD")]
    UnsupportedModel,
    #[error("camera configuration ticket identifiers must be nonzero")]
    ZeroTicketIdentifier,
    #[error("camera acquisition is closed")]
    AcquisitionClosed,
    #[error("camera configuration session generation is stale")]
    StaleSessionGeneration,
    #[error("camera configuration request ID is stale or duplicated")]
    StaleRequestId,
    #[error("the previous camera configuration call has not returned")]
    CallOutstanding,
    #[error("EVK4 initial sensor configuration is unavailable")]
    InitialConfigurationUnavailable,
    #[error("camera configuration queue is full")]
    QueueFull,
    #[error("camera configuration requester is closed")]
    RequesterClosed,
    #[error("camera configuration submission notifications are closed")]
    SubmissionNotificationsClosed,
    #[error("{0}")]
    InvalidConfiguration(#[from] NativeConfigurationValidationError),
}

struct NativeConfigurationCommand {
    ticket: NativeConfigurationTicket,
    configuration: ValidatedSensorConfiguration,
}

struct NativeConfigurationQueueSender {
    sender: SyncSender<NativeConfigurationCommand>,
}

struct NativeConfigurationQueueReceiver {
    receiver: Receiver<NativeConfigurationCommand>,
}

fn native_configuration_queue() -> (
    NativeConfigurationQueueSender,
    NativeConfigurationQueueReceiver,
) {
    let (sender, receiver) = mpsc::sync_channel(1);
    (
        NativeConfigurationQueueSender { sender },
        NativeConfigurationQueueReceiver { receiver },
    )
}

impl NativeConfigurationQueueSender {
    #[cfg(test)]
    fn submit(
        &self,
        ticket: NativeConfigurationTicket,
        configuration: &NativeSensorConfiguration,
    ) -> Result<(), NativeConfigurationError> {
        let ticket = ValidatedConfigurationTicket::try_from_ticket(ticket)?;
        let configuration = ValidatedSensorConfiguration::try_new(configuration.clone())?;
        self.submit_validated(ticket, configuration)
    }

    fn submit_validated(
        &self,
        ticket: ValidatedConfigurationTicket,
        configuration: ValidatedSensorConfiguration,
    ) -> Result<(), NativeConfigurationError> {
        match self.sender.try_send(NativeConfigurationCommand {
            ticket: ticket.ticket(),
            configuration,
        }) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(NativeConfigurationError::QueueFull),
            Err(TrySendError::Disconnected(_)) => Err(NativeConfigurationError::AcquisitionClosed),
        }
    }
}

type CameraFlag = Flag<neuromorphic_drivers::Error, Overflow>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NativeTransportTelemetry {
    pub raw_bytes_received: u64,
    pub raw_bytes_admitted: u64,
    pub raw_bytes_written: u64,
    pub raw_blocks_received: u64,
    pub raw_blocks_admitted: u64,
    pub raw_blocks_written: u64,
    pub transport_overflow_count: u64,
    pub backlog_high_water_blocks: u64,
    pub oldest_queued_block_age_high_water_us: u64,
    pub decoded_batch_wait_total_us: u64,
    pub decoded_batch_wait_high_water_us: u64,
    pub decoded_batches_dropped: u64,
    pub decoded_events_dropped: u64,
    pub decoded_triggers_dropped: u64,
    pub decoded_batch_high_water_batches: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeRawRecordingEpoch(u64);

impl NativeRawRecordingEpoch {
    pub const fn from_sequence(sequence: u64) -> Self {
        Self(sequence)
    }

    pub fn sequence(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeRawMembership {
    Unrecorded,
    RawRecording { epoch: NativeRawRecordingEpoch },
}

impl NativeRawMembership {
    pub fn is_raw(self) -> bool {
        matches!(self, Self::RawRecording { .. })
    }

    pub fn epoch(self) -> Option<NativeRawRecordingEpoch> {
        match self {
            Self::Unrecorded => None,
            Self::RawRecording { epoch } => Some(epoch),
        }
    }
}

#[derive(Debug)]
pub struct NativeCameraRecordedBatch {
    pub batch: Arc<NativeBatch>,
    pub raw_membership: NativeRawMembership,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeRawBlockReceipt {
    pub unix_ns: u64,
    pub monotonic_ns: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeRawAdmissionFailureKind {
    Overflow,
    Failure,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NativeRawAdmissionFailure {
    #[error("{message}")]
    Overflow { message: String },
    #[error("{message}")]
    Failure { message: String },
}

impl NativeRawAdmissionFailure {
    pub fn overflow(message: impl Into<String>) -> Self {
        Self::Overflow {
            message: message.into(),
        }
    }

    pub fn failure(message: impl Into<String>) -> Self {
        Self::Failure {
            message: message.into(),
        }
    }

    pub fn kind(&self) -> NativeRawAdmissionFailureKind {
        match self {
            Self::Overflow { .. } => NativeRawAdmissionFailureKind::Overflow,
            Self::Failure { .. } => NativeRawAdmissionFailureKind::Failure,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Overflow { message } | Self::Failure { message } => message,
        }
    }
}

pub trait NativeRawBlockSink: Send + Sync {
    fn try_admit_block(
        &self,
        receipt: NativeRawBlockReceipt,
        bytes: &[u8],
    ) -> Result<(), NativeRawAdmissionFailure>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NativeRawSinkError {
    #[error("camera acquisition is closed")]
    AcquisitionClosed,
    #[error("a raw block sink is already installed")]
    AlreadyInstalled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NativeRawSinkTelemetry {
    pub raw_blocks_admitted: u64,
    pub raw_bytes_admitted: u64,
    pub raw_admission_failures: u64,
}

#[derive(Debug, Default)]
struct TransportTelemetryRecorder {
    telemetry: Mutex<NativeTransportTelemetry>,
}

fn microseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

fn nanoseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn unix_time_ns() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(nanoseconds)
}

fn byte_count(bytes: usize) -> u64 {
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

fn element_count(elements: usize) -> u64 {
    u64::try_from(elements).unwrap_or(u64::MAX)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BlockBacklog {
    blocks: u64,
    oldest_age: Duration,
}

impl TransportTelemetryRecorder {
    fn lock(&self) -> MutexGuard<'_, NativeTransportTelemetry> {
        self.telemetry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn snapshot(&self) -> NativeTransportTelemetry {
        *self.lock()
    }

    fn observe_received(&self, bytes: usize, backlog: BlockBacklog) {
        let mut telemetry = self.lock();
        telemetry.raw_bytes_received = telemetry
            .raw_bytes_received
            .saturating_add(byte_count(bytes));
        telemetry.raw_blocks_received = telemetry.raw_blocks_received.saturating_add(1);
        telemetry.backlog_high_water_blocks =
            telemetry.backlog_high_water_blocks.max(backlog.blocks);
        telemetry.oldest_queued_block_age_high_water_us = telemetry
            .oldest_queued_block_age_high_water_us
            .max(microseconds(backlog.oldest_age));
    }

    fn observe_admitted(&self, bytes: usize) {
        let mut telemetry = self.lock();
        telemetry.raw_bytes_admitted = telemetry
            .raw_bytes_admitted
            .saturating_add(byte_count(bytes));
        telemetry.raw_blocks_admitted = telemetry.raw_blocks_admitted.saturating_add(1);
    }

    fn observe_written(&self, bytes: usize) {
        let mut telemetry = self.lock();
        telemetry.raw_bytes_written = telemetry
            .raw_bytes_written
            .saturating_add(byte_count(bytes));
        telemetry.raw_blocks_written = telemetry.raw_blocks_written.saturating_add(1);
    }

    fn observe_overflow(&self) {
        let mut telemetry = self.lock();
        telemetry.transport_overflow_count = telemetry.transport_overflow_count.saturating_add(1);
    }

    fn observe_decoded_batch_wait(&self, elapsed: Duration) {
        let measured = microseconds(elapsed);
        let mut telemetry = self.lock();
        telemetry.decoded_batch_wait_total_us = telemetry
            .decoded_batch_wait_total_us
            .saturating_add(measured);
        telemetry.decoded_batch_wait_high_water_us =
            telemetry.decoded_batch_wait_high_water_us.max(measured);
    }

    fn observe_decoded_batch_depth(&self, depth: usize) {
        let mut telemetry = self.lock();
        telemetry.decoded_batch_high_water_batches = telemetry
            .decoded_batch_high_water_batches
            .max(element_count(depth));
    }

    fn observe_dropped_batches(&self, batches: usize, events: usize, triggers: usize) {
        let mut telemetry = self.lock();
        telemetry.decoded_batches_dropped = telemetry
            .decoded_batches_dropped
            .saturating_add(element_count(batches));
        telemetry.decoded_events_dropped = telemetry
            .decoded_events_dropped
            .saturating_add(element_count(events));
        telemetry.decoded_triggers_dropped = telemetry
            .decoded_triggers_dropped
            .saturating_add(element_count(triggers));
    }
}

struct RawSinkReceiptIssuer {
    monotonic_origin: Instant,
    unix_ns_at_origin: Option<u64>,
    last_monotonic_ns: AtomicU64,
}

impl RawSinkReceiptIssuer {
    fn capture() -> Self {
        Self::capture_at(Instant::now(), unix_time_ns())
    }

    fn capture_at(monotonic_origin: Instant, unix_ns_at_origin: Option<u64>) -> Self {
        Self {
            monotonic_origin,
            unix_ns_at_origin: unix_ns_at_origin.filter(|nanoseconds| *nanoseconds != 0),
            last_monotonic_ns: AtomicU64::new(0),
        }
    }

    fn receipt_at(&self, received_at: Instant) -> Option<NativeRawBlockReceipt> {
        let unix_ns_at_origin = self.unix_ns_at_origin?;
        let derived_ns = nanoseconds(received_at.saturating_duration_since(self.monotonic_origin));
        let previous_ns = self
            .last_monotonic_ns
            .fetch_max(derived_ns, AtomicOrdering::Relaxed);
        let monotonic_ns = derived_ns.max(previous_ns);
        Some(NativeRawBlockReceipt {
            unix_ns: unix_ns_at_origin.saturating_add(monotonic_ns),
            monotonic_ns,
        })
    }
}

struct InstalledRawSink {
    sink: Arc<dyn NativeRawBlockSink>,
    epoch: NativeRawRecordingEpoch,
}

struct RawSinkBoundary {
    installed: RwLock<Option<InstalledRawSink>>,
    failure: Mutex<Option<NativeRawAdmissionFailure>>,
    telemetry: Mutex<NativeRawSinkTelemetry>,
    receipts: RawSinkReceiptIssuer,
    recording_active: Arc<AtomicBool>,
    next_epoch: AtomicU64,
}

impl RawSinkBoundary {
    #[cfg(test)]
    fn new(receipts: RawSinkReceiptIssuer) -> Self {
        Self::with_recording_flag(receipts, Arc::new(AtomicBool::new(false)))
    }

    fn with_recording_flag(
        receipts: RawSinkReceiptIssuer,
        recording_active: Arc<AtomicBool>,
    ) -> Self {
        Self {
            installed: RwLock::new(None),
            failure: Mutex::new(None),
            telemetry: Mutex::new(NativeRawSinkTelemetry::default()),
            receipts,
            recording_active,
            next_epoch: AtomicU64::new(0),
        }
    }

    fn install(
        &self,
        sink: Arc<dyn NativeRawBlockSink>,
    ) -> Result<NativeRawRecordingEpoch, NativeRawSinkError> {
        let mut installed = self
            .installed
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if installed.is_some() {
            return Err(NativeRawSinkError::AlreadyInstalled);
        }
        let epoch = NativeRawRecordingEpoch(
            self.next_epoch
                .fetch_add(1, AtomicOrdering::Relaxed)
                .saturating_add(1),
        );
        *installed = Some(InstalledRawSink { sink, epoch });
        *self
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .telemetry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = NativeRawSinkTelemetry::default();
        self.recording_active.store(true, AtomicOrdering::Release);
        Ok(epoch)
    }

    fn remove(&self) -> Option<Arc<dyn NativeRawBlockSink>> {
        let removed = self
            .installed
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if removed.is_some() {
            self.recording_active.store(false, AtomicOrdering::Release);
        }
        removed.map(|installed| installed.sink)
    }

    fn failure(&self) -> Option<NativeRawAdmissionFailure> {
        self.failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn telemetry(&self) -> NativeRawSinkTelemetry {
        *self
            .telemetry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn admit(&self, received_at: Instant, bytes: &[u8]) -> NativeRawMembership {
        let (epoch, result) = {
            let installed = self
                .installed
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(active) = installed.as_ref() else {
                return NativeRawMembership::Unrecorded;
            };
            let Some(receipt) = self.receipts.receipt_at(received_at) else {
                drop(installed);
                self.record_failure(NativeRawAdmissionFailure::failure(
                    "host receipt UNIX anchor is unavailable: system clock precedes the UNIX epoch",
                ));
                return NativeRawMembership::Unrecorded;
            };
            (active.epoch, active.sink.try_admit_block(receipt, bytes))
        };
        match result {
            Ok(()) => {
                let mut telemetry = self
                    .telemetry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                telemetry.raw_blocks_admitted = telemetry.raw_blocks_admitted.saturating_add(1);
                telemetry.raw_bytes_admitted = telemetry
                    .raw_bytes_admitted
                    .saturating_add(byte_count(bytes.len()));
                NativeRawMembership::RawRecording { epoch }
            }
            Err(failure) => {
                self.record_failure(failure);
                NativeRawMembership::Unrecorded
            }
        }
    }

    fn record_failure(&self, failure: NativeRawAdmissionFailure) {
        let mut telemetry = self
            .telemetry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        telemetry.raw_admission_failures = telemetry.raw_admission_failures.saturating_add(1);
        drop(telemetry);
        let mut latched = self
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if latched.is_none() {
            *latched = Some(failure);
        }
    }
}

enum BatchWaitClock {
    System,
    #[cfg(test)]
    Manual(Arc<Mutex<Instant>>),
}

impl BatchWaitClock {
    fn now(&self) -> Instant {
        match self {
            Self::System => Instant::now(),
            #[cfg(test)]
            Self::Manual(now) => *now
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        }
    }
}

struct DecodedBatchWait<'a> {
    recorder: &'a TransportTelemetryRecorder,
    clock: &'a BatchWaitClock,
    parked_at: Option<Instant>,
}

impl<'a> DecodedBatchWait<'a> {
    fn new(recorder: &'a TransportTelemetryRecorder, clock: &'a BatchWaitClock) -> Self {
        Self {
            recorder,
            clock,
            parked_at: None,
        }
    }

    fn park(&mut self) {
        self.parked_at.get_or_insert_with(|| self.clock.now());
    }
}

impl Drop for DecodedBatchWait<'_> {
    fn drop(&mut self) {
        if let Some(parked_at) = self.parked_at {
            self.recorder.observe_decoded_batch_wait(
                self.clock.now().saturating_duration_since(parked_at),
            );
        }
    }
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum NativeAcquisitionError {
    #[error("neuromorphic driver failed: {source}")]
    Driver {
        #[source]
        source: neuromorphic_drivers::Error,
    },
    #[error("USB ring overflow detected; this capture is incomplete")]
    TransportOverflow,
    #[error("event packet length {length} exceeds the configured {limit}-byte driver buffer")]
    PacketExceedsDriverBuffer { length: usize, limit: usize },
    #[error("event packet length {length} is not aligned to 16-bit words")]
    PacketUnaligned { length: usize },
    #[error("event conversion exceeded the native batch element limit")]
    ConversionExceededBatchLimit,
    #[error(
        "decoded camera batch queue overflowed while recording with {capacity} batches retained"
    )]
    DecodedQueueOverflow { capacity: usize },
    #[error("{0}")]
    Configuration(#[from] NativeConfigurationError),
}

impl NativeAcquisitionError {
    pub fn category(&self) -> &'static str {
        match self {
            Self::Driver { .. } | Self::TransportOverflow => "camera_read",
            Self::PacketExceedsDriverBuffer { .. }
            | Self::PacketUnaligned { .. }
            | Self::ConversionExceededBatchLimit
            | Self::DecodedQueueOverflow { .. } => "camera_decode",
            Self::Configuration(_) => "camera_configuration",
        }
    }
}

#[derive(Debug)]
pub enum NativeCameraRead {
    Wake,
    Batch(Arc<NativeBatch>),
    Recorded(NativeCameraRecordedBatch),
    Finished,
}

struct QueuedDecodedBatch {
    batch: Arc<NativeBatch>,
    raw_membership: NativeRawMembership,
}

struct BatchQueueState {
    batches: VecDeque<QueuedDecodedBatch>,
    wake_pending: bool,
    cancelled: bool,
    finished: bool,
    error: Option<NativeAcquisitionError>,
    waiting_consumers: usize,
}

struct BatchQueue {
    state: Mutex<BatchQueueState>,
    batch_available: Condvar,
    consumer_waiters_changed: Condvar,
    telemetry: Arc<TransportTelemetryRecorder>,
    recording_active: Arc<AtomicBool>,
    wait_clock: BatchWaitClock,
}

impl BatchQueue {
    #[cfg(test)]
    fn new() -> Self {
        Self::with_recording_flag(
            Arc::new(TransportTelemetryRecorder::default()),
            Arc::new(AtomicBool::new(false)),
        )
    }

    #[cfg(test)]
    fn with_manual_wait_clock(now: Arc<Mutex<Instant>>) -> Self {
        Self::with_wait_clock_and_recording_flag(
            Arc::new(TransportTelemetryRecorder::default()),
            Arc::new(AtomicBool::new(false)),
            BatchWaitClock::Manual(now),
        )
    }

    fn with_recording_flag(
        telemetry: Arc<TransportTelemetryRecorder>,
        recording_active: Arc<AtomicBool>,
    ) -> Self {
        Self::with_wait_clock_and_recording_flag(
            telemetry,
            recording_active,
            BatchWaitClock::System,
        )
    }

    fn with_wait_clock_and_recording_flag(
        telemetry: Arc<TransportTelemetryRecorder>,
        recording_active: Arc<AtomicBool>,
        wait_clock: BatchWaitClock,
    ) -> Self {
        Self {
            state: Mutex::new(BatchQueueState {
                batches: VecDeque::with_capacity(MAX_QUEUED_BATCHES),
                wake_pending: false,
                cancelled: false,
                finished: false,
                error: None,
                waiting_consumers: 0,
            }),
            batch_available: Condvar::new(),
            consumer_waiters_changed: Condvar::new(),
            telemetry,
            recording_active,
            wait_clock,
        }
    }

    fn telemetry(&self) -> Arc<TransportTelemetryRecorder> {
        Arc::clone(&self.telemetry)
    }

    fn lock_state(&self) -> MutexGuard<'_, BatchQueueState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn interrupt(&self) {
        let mut state = self.lock_state();
        state.cancelled = true;
        self.batch_available.notify_all();
        self.consumer_waiters_changed.notify_all();
    }

    fn wake(&self) {
        let mut state = self.lock_state();
        state.wake_pending = true;
        self.batch_available.notify_all();
    }

    fn is_closed(&self) -> bool {
        let state = self.lock_state();
        state.cancelled || state.finished
    }

    fn is_cancelled(&self) -> bool {
        self.lock_state().cancelled
    }

    #[cfg(test)]
    fn push(&self, batch: Arc<NativeBatch>) -> bool {
        self.push_recorded(batch, NativeRawMembership::Unrecorded)
    }

    fn push_recorded(&self, batch: Arc<NativeBatch>, raw_membership: NativeRawMembership) -> bool {
        let mut state = self.lock_state();
        if state.cancelled || state.finished {
            return false;
        }
        let preserve_recorded = self.recording_active.load(AtomicOrdering::Acquire)
            || raw_membership.is_raw()
            || state
                .batches
                .iter()
                .any(|entry| entry.raw_membership.is_raw());
        if preserve_recorded && state.batches.len() >= MAX_QUEUED_RECORDING_BATCHES {
            state.error = Some(NativeAcquisitionError::DecodedQueueOverflow {
                capacity: MAX_QUEUED_RECORDING_BATCHES,
            });
            drop(state);
            self.telemetry
                .observe_decoded_batch_depth(MAX_QUEUED_RECORDING_BATCHES);
            self.batch_available.notify_all();
            self.consumer_waiters_changed.notify_all();
            return false;
        }
        let mut dropped_batches = 0;
        let mut dropped_events = 0;
        let mut dropped_triggers = 0;
        let mut dropped = Vec::new();
        if !preserve_recorded {
            while state.batches.len() >= MAX_QUEUED_BATCHES {
                let Some(oldest) = state.batches.pop_front() else {
                    break;
                };
                dropped_batches += 1;
                dropped_events += oldest.batch.events.len();
                dropped_triggers += oldest.batch.triggers.len();
                dropped.push(oldest.batch);
            }
        }
        state.batches.push_back(QueuedDecodedBatch {
            batch,
            raw_membership,
        });
        let depth = state.batches.len();
        drop(state);
        drop(dropped);
        self.telemetry
            .observe_dropped_batches(dropped_batches, dropped_events, dropped_triggers);
        self.telemetry.observe_decoded_batch_depth(depth);
        self.batch_available.notify_one();
        true
    }

    fn drain_pending(&self) -> Vec<NativeCameraRecordedBatch> {
        let mut state = self.lock_state();
        let mut drained = Vec::with_capacity(state.batches.len());
        while let Some(entry) = state.batches.pop_front() {
            drained.push(NativeCameraRecordedBatch {
                batch: entry.batch,
                raw_membership: entry.raw_membership,
            });
        }
        drained
    }

    fn finish(&self, error: Option<NativeAcquisitionError>) {
        let mut state = self.lock_state();
        state.finished = true;
        if state.error.is_none() {
            state.error = error;
        }
        self.batch_available.notify_all();
        self.consumer_waiters_changed.notify_all();
    }

    fn next_batch(&self) -> Result<NativeCameraRead, NativeAcquisitionError> {
        self.next_batch_with_timeout(None)
    }

    fn next_batch_with_timeout(
        &self,
        timeout: Option<Duration>,
    ) -> Result<NativeCameraRead, NativeAcquisitionError> {
        let deadline = timeout.map(|duration| Instant::now() + duration);
        let mut wait = DecodedBatchWait::new(self.telemetry.as_ref(), &self.wait_clock);
        let mut state = self.lock_state();
        loop {
            if state.wake_pending {
                state.wake_pending = false;
                return Ok(NativeCameraRead::Wake);
            }
            if let Some(entry) = state.batches.pop_front() {
                return Ok(NativeCameraRead::Recorded(NativeCameraRecordedBatch {
                    batch: entry.batch,
                    raw_membership: entry.raw_membership,
                }));
            }
            if let Some(error) = &state.error {
                return Err(error.clone());
            }
            if state.cancelled || state.finished {
                return Ok(NativeCameraRead::Finished);
            }
            state.waiting_consumers += 1;
            self.consumer_waiters_changed.notify_all();
            if let Some(deadline) = deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    state.waiting_consumers -= 1;
                    return Ok(NativeCameraRead::Wake);
                }
                wait.park();
                let (next, _) = self
                    .batch_available
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
            } else {
                wait.park();
                state = self
                    .batch_available
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            state.waiting_consumers -= 1;
        }
    }

    #[cfg(test)]
    fn wait_for_consumer(&self) {
        let mut state = self.lock_state();
        while state.waiting_consumers == 0 {
            state = self
                .consumer_waiters_changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

#[derive(Clone)]
pub struct CameraCancelHandle {
    queue: Arc<BatchQueue>,
}

impl CameraCancelHandle {
    pub fn wake(&self) {
        self.queue.wake();
    }

    pub fn interrupt(&self) {
        self.queue.interrupt();
    }
}

pub struct NativeCamera {
    info: NativeDeviceInfo,
    provider: CameraProviderId,
    model: CameraModelId,
    identity: CameraIdentity,
    capabilities: CameraCapabilityDescriptor,
    queue: Arc<BatchQueue>,
    cancel: CameraCancelHandle,
    telemetry: Arc<TransportTelemetryRecorder>,
    raw_sink: Arc<RawSinkBoundary>,
    acquisition_anchor: Arc<Mutex<Option<NativeEvt3State>>>,
    configuration: ConfigurationSession,
    reader: Option<JoinHandle<()>>,
}

impl NativeCamera {
    pub fn info(&self) -> &NativeDeviceInfo {
        &self.info
    }

    pub fn model(&self) -> &CameraModelId {
        &self.model
    }

    pub fn provider(&self) -> &CameraProviderId {
        &self.provider
    }

    pub fn identity(&self) -> &CameraIdentity {
        &self.identity
    }

    pub fn capabilities(&self) -> &CameraCapabilityDescriptor {
        &self.capabilities
    }

    pub fn initial_sensor_configuration(&self) -> Option<NativeSensorConfiguration> {
        self.configuration.initial_configuration()
    }

    pub fn recording_requires_reopen(&self) -> bool {
        self.configuration.recording_requires_reopen()
    }

    pub fn configuration_quarantined(&self) -> bool {
        self.configuration.is_quarantined()
    }

    pub fn reopen_configuration(
        &mut self,
        configuration: Option<NativeSensorConfiguration>,
    ) -> Result<(), NativeConfigurationError> {
        self.configuration.reopen_with_configuration(configuration)
    }

    pub fn configuration_call(&self) -> NativeConfigurationCall {
        self.configuration.call()
    }

    pub fn configuration_call_deadline(&self) -> Option<Instant> {
        self.configuration.call_deadline()
    }

    pub fn submit_sensor_configuration(
        &mut self,
        ticket: NativeConfigurationTicket,
        configuration: &NativeSensorConfiguration,
    ) -> Result<(), NativeConfigurationError> {
        self.submit_sensor_configuration_at(ticket, configuration, Instant::now())
    }

    fn submit_sensor_configuration_at(
        &mut self,
        ticket: NativeConfigurationTicket,
        configuration: &NativeSensorConfiguration,
        now: Instant,
    ) -> Result<(), NativeConfigurationError> {
        self.configuration.submit_at(
            ticket,
            configuration,
            self.capabilities.configuration.live_update,
            self.queue.is_closed(),
            now,
        )?;
        self.cancel.wake();
        Ok(())
    }

    pub fn expire_configuration_call(
        &mut self,
        now: Instant,
    ) -> Option<NativeConfigurationSubmission> {
        self.configuration.expire(now)
    }

    pub fn try_next_configuration_submission(
        &mut self,
    ) -> Result<Option<NativeConfigurationSubmission>, NativeConfigurationError> {
        self.configuration.try_next_submission()
    }

    pub fn next_batch(&mut self) -> Result<NativeCameraRead, NativeAcquisitionError> {
        self.queue.next_batch()
    }

    pub fn next_batch_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<NativeCameraRead, NativeAcquisitionError> {
        self.queue.next_batch_with_timeout(Some(timeout))
    }

    pub fn cancel_handle(&self) -> CameraCancelHandle {
        self.cancel.clone()
    }

    pub fn is_closed(&self) -> bool {
        self.queue.is_closed()
    }

    pub fn transport_telemetry(&self) -> NativeTransportTelemetry {
        self.telemetry.snapshot()
    }

    pub fn transport_telemetry_handle(&self) -> NativeTransportTelemetryHandle {
        NativeTransportTelemetryHandle {
            recorder: Arc::clone(&self.telemetry),
        }
    }

    pub fn install_raw_block_sink(
        &self,
        sink: Arc<dyn NativeRawBlockSink>,
    ) -> Result<(), NativeRawSinkError> {
        if self.queue.is_closed() {
            return Err(NativeRawSinkError::AcquisitionClosed);
        }
        let _anchor = self
            .acquisition_anchor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.raw_sink.install(sink).map(|_| ())
    }

    pub fn drain_pending_batches(&self) -> Vec<NativeCameraRecordedBatch> {
        self.queue.drain_pending()
    }

    pub fn reserve_raw_recording(
        &self,
    ) -> Result<NativeRawRecordingReservation<'_>, NativeRawSinkError> {
        if self.queue.is_closed() {
            return Err(NativeRawSinkError::AcquisitionClosed);
        }
        if self
            .raw_sink
            .installed
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
        {
            return Err(NativeRawSinkError::AlreadyInstalled);
        }
        let guard = self
            .acquisition_anchor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let evt3_state = *guard;
        Ok(NativeRawRecordingReservation {
            boundary: &self.raw_sink,
            guard,
            evt3_state,
        })
    }

    pub fn remove_raw_block_sink(&self) -> Option<Arc<dyn NativeRawBlockSink>> {
        let _anchor = self
            .acquisition_anchor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.raw_sink.remove()
    }

    pub fn raw_admission_failure(&self) -> Option<NativeRawAdmissionFailure> {
        self.raw_sink.failure()
    }

    pub fn raw_sink_telemetry(&self) -> NativeRawSinkTelemetry {
        self.raw_sink.telemetry()
    }
}

pub struct NativeRawRecordingReservation<'a> {
    boundary: &'a RawSinkBoundary,
    guard: MutexGuard<'a, Option<NativeEvt3State>>,
    evt3_state: Option<NativeEvt3State>,
}

impl NativeRawRecordingReservation<'_> {
    pub fn evt3_state(&self) -> Option<NativeEvt3State> {
        self.evt3_state
    }

    pub fn install(
        self,
        sink: Arc<dyn NativeRawBlockSink>,
    ) -> Result<NativeRawRecordingEpoch, NativeRawSinkError> {
        let epoch = self.boundary.install(sink)?;
        drop(self.guard);
        Ok(epoch)
    }
}

#[derive(Clone)]
pub struct NativeTransportTelemetryHandle {
    recorder: Arc<TransportTelemetryRecorder>,
}

impl NativeTransportTelemetryHandle {
    pub fn snapshot(&self) -> NativeTransportTelemetry {
        self.recorder.snapshot()
    }
}

impl Drop for NativeCamera {
    fn drop(&mut self) {
        self.cancel.interrupt();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl NativeCamera {
    fn from_opened(
        discovered: DiscoveredCamera,
        opened: OpenedCamera,
    ) -> Result<Self, CameraOpenError> {
        let capabilities = match discovered.capabilities {
            CameraCapabilities::Declared(capabilities) => capabilities,
            CameraCapabilities::Unknown => {
                return Err(CameraOpenError::UnsupportedDevice {
                    identity: discovered.identity(),
                    reason: CameraUnsupportedReason::ProviderAdapterMissing,
                });
            }
        };
        let identity = discovered.identity();
        let OpenedCamera {
            info,
            flag,
            runtime,
            decoder,
            initial_configuration,
        } = opened;
        u16::try_from(info.width)
            .map_err(|_| CameraOpenError::UnsupportedWidth { width: info.width })?;
        u16::try_from(info.height).map_err(|_| CameraOpenError::UnsupportedHeight {
            height: info.height,
        })?;
        let telemetry = Arc::new(TransportTelemetryRecorder::default());
        let recording_active = Arc::new(AtomicBool::new(false));
        let acquisition_anchor = Arc::new(Mutex::new(None));
        let queue = Arc::new(BatchQueue::with_recording_flag(
            Arc::clone(&telemetry),
            Arc::clone(&recording_active),
        ));
        let raw_sink = Arc::new(RawSinkBoundary::with_recording_flag(
            RawSinkReceiptIssuer::capture(),
            recording_active,
        ));
        let cancel = CameraCancelHandle {
            queue: queue.clone(),
        };
        let (configuration_sender, configuration_receiver) = native_configuration_queue();
        let (submission_sender, configuration_submissions) = mpsc::channel();
        let configuration = ConfigurationSession::new(
            configuration_sender,
            configuration_submissions,
            CONFIGURATION_COMPLETION_TIMEOUT,
            initial_configuration,
        )
        .map_err(CameraOpenError::Configuration)?;
        let reader_queue = queue.clone();
        let reader_raw_sink = Arc::clone(&raw_sink);
        let reader_anchor = Arc::clone(&acquisition_anchor);
        let reader = thread::Builder::new()
            .name("native-camera-acquisition".to_owned())
            .spawn(move || {
                run_acquisition(
                    runtime,
                    decoder,
                    flag,
                    reader_queue,
                    configuration_receiver,
                    submission_sender,
                    reader_raw_sink,
                    reader_anchor,
                )
            })
            .map_err(|source| CameraOpenError::ReaderSpawn { source })?;
        Ok(Self {
            info,
            provider: discovered.provider,
            model: discovered.model,
            identity,
            capabilities,
            queue,
            cancel,
            telemetry,
            raw_sink,
            acquisition_anchor,
            configuration,
            reader: Some(reader),
        })
    }
}

pub fn open_camera(serial: Option<&str>) -> Result<NativeCamera, CameraOpenError> {
    open_camera_with_configuration(serial, None)
}

pub fn open_camera_with_configuration(
    serial: Option<&str>,
    configuration: Option<&NativeSensorConfiguration>,
) -> Result<NativeCamera, CameraOpenError> {
    if let Some(configuration) = configuration {
        configuration
            .validate()
            .map_err(CameraOpenError::Configuration)?;
    }
    let catalog = CameraCatalog::builtin();
    let (discovered, opened) = match serial {
        Some(serial) => catalog.open_serial(serial, configuration)?,
        None => catalog.open_unique(configuration)?,
    };
    NativeCamera::from_opened(discovered, opened)
}

pub fn open_camera_by_identity(
    identity: &CameraIdentity,
    configuration: Option<&NativeSensorConfiguration>,
) -> Result<(NativeCamera, DiscoveredCamera), CameraOpenError> {
    let catalog = CameraCatalog::builtin();
    let (discovered, opened) = catalog.open(identity, configuration)?;
    let camera = NativeCamera::from_opened(discovered.clone(), opened)?;
    Ok((camera, discovered))
}

#[allow(clippy::too_many_arguments)]
fn run_acquisition(
    runtime: Box<dyn CameraRuntime>,
    decoder: Box<dyn CameraDecoder>,
    flag: CameraFlag,
    queue: Arc<BatchQueue>,
    configuration_receiver: NativeConfigurationQueueReceiver,
    submission_sender: mpsc::Sender<NativeConfigurationTicket>,
    raw_sink: Arc<RawSinkBoundary>,
    acquisition_anchor: Arc<Mutex<Option<NativeEvt3State>>>,
) {
    let mut decoder = decoder;
    let result = acquisition_loop(
        runtime.as_ref(),
        decoder.as_mut(),
        &flag,
        &queue,
        &configuration_receiver,
        &submission_sender,
        &raw_sink,
        &acquisition_anchor,
    );
    drop(submission_sender);
    queue.finish(result.err());
}

fn publish_configuration_submission(
    submission_sender: &mpsc::Sender<NativeConfigurationTicket>,
    ticket: NativeConfigurationTicket,
    queue: &BatchQueue,
) -> Result<(), NativeConfigurationError> {
    submission_sender
        .send(ticket)
        .map_err(|_| NativeConfigurationError::RequesterClosed)?;
    queue.wake();
    Ok(())
}

fn service_configuration_commands(
    runtime: &dyn CameraRuntime,
    receiver: &NativeConfigurationQueueReceiver,
    submission_sender: &mpsc::Sender<NativeConfigurationTicket>,
    queue: &BatchQueue,
    flag: &CameraFlag,
) -> Result<(), NativeAcquisitionError> {
    loop {
        let command = match receiver.receiver.try_recv() {
            Ok(command) => command,
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return Ok(()),
        };
        runtime.update_configuration(command.configuration.into_inner())?;
        flag.load_error()
            .map_err(|source| NativeAcquisitionError::Driver { source })?;
        publish_configuration_submission(submission_sender, command.ticket, queue)?;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockIngest {
    Delivered,
    Empty,
    Interrupted,
}

struct AdmittedBlock {
    decoded: Option<NativeBatch>,
    raw_membership: NativeRawMembership,
}

fn admit_driver_block(
    decoder: &mut dyn CameraDecoder,
    bytes: &[u8],
    received_at: Instant,
    health: Option<NativeDriverHealth>,
    backlog: BlockBacklog,
    telemetry: &TransportTelemetryRecorder,
    raw_sink: &RawSinkBoundary,
) -> Result<AdmittedBlock, NativeAcquisitionError> {
    telemetry.observe_received(bytes.len(), backlog);
    telemetry.observe_admitted(bytes.len());
    let raw_membership = raw_sink.admit(received_at, bytes);
    let decoded = decoder.decode(bytes, received_at, health)?;
    Ok(AdmittedBlock {
        decoded,
        raw_membership,
    })
}

fn deliver_decoded_block(
    queue: &BatchQueue,
    raw_bytes: usize,
    admitted: AdmittedBlock,
) -> BlockIngest {
    match admitted.decoded {
        Some(batch) => {
            if !queue.push_recorded(Arc::new(batch), admitted.raw_membership) {
                return BlockIngest::Interrupted;
            }
            queue.telemetry().observe_written(raw_bytes);
            BlockIngest::Delivered
        }
        None => {
            queue.telemetry().observe_written(raw_bytes);
            BlockIngest::Empty
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn acquisition_loop(
    runtime: &dyn CameraRuntime,
    decoder: &mut dyn CameraDecoder,
    flag: &CameraFlag,
    queue: &BatchQueue,
    configuration_receiver: &NativeConfigurationQueueReceiver,
    submission_sender: &mpsc::Sender<NativeConfigurationTicket>,
    raw_sink: &RawSinkBoundary,
    acquisition_anchor: &Mutex<Option<NativeEvt3State>>,
) -> Result<(), NativeAcquisitionError> {
    let telemetry = queue.telemetry();
    let mut overflow_observed = false;
    loop {
        if queue.is_cancelled() {
            return Ok(());
        }
        if let Err(source) = flag.load_error() {
            return Err(NativeAcquisitionError::Driver { source });
        }
        overflow_observed |= flag.load_warning().is_some();
        service_configuration_commands(
            runtime,
            configuration_receiver,
            submission_sender,
            queue,
            flag,
        )?;
        let Some(buffer) = runtime.next_with_timeout(&DRIVER_READ_TIMEOUT) else {
            continue;
        };
        overflow_observed |= buffer.first_after_overflow;
        overflow_observed |= flag.load_warning().is_some();
        if overflow_observed {
            telemetry.observe_overflow();
            return Err(NativeAcquisitionError::TransportOverflow);
        }
        let raw_bytes = buffer.slice.len();
        let received_at = buffer.instant;
        let oldest_block_age = buffer.delay();
        let backlog_blocks = u64::try_from(runtime.backlog()).unwrap_or(u64::MAX);
        let health = Some(NativeDriverHealth {
            backlog_packets: backlog_blocks,
            dropped_packets: None,
            delivery_latency_ms: oldest_block_age.as_secs_f64() * 1000.0,
        });
        let outcome = {
            let mut anchor = acquisition_anchor
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let admitted = admit_driver_block(
                decoder,
                buffer.slice,
                received_at,
                health,
                BlockBacklog {
                    blocks: backlog_blocks,
                    oldest_age: oldest_block_age,
                },
                telemetry.as_ref(),
                raw_sink,
            );
            if let Some(state) = decoder.evt3_state() {
                *anchor = Some(state);
            }
            admitted.map(|admitted| deliver_decoded_block(queue, raw_bytes, admitted))
        };
        drop(buffer);
        if outcome? == BlockIngest::Interrupted {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_stream_types::{NativeEvent, NativeTrigger};

    #[test]
    fn camera_open_errors_preserve_usb_category_and_source_chain() {
        use neuromorphic_drivers::usb::Error as UsbError;

        let configured = CameraOpenError::Provider {
            kind: CameraOpenErrorKind::Busy,
            provider: CameraProviderId::new("prophesee"),
            model: CameraModelId::new("prophesee_evk4"),
            context: "configured open failed".into(),
            source: Box::new(prophesee_evk4::Error::Usb(UsbError::Busy)),
        };
        assert_eq!(configured.kind(), CameraOpenErrorKind::Busy);
        assert_eq!(configured.category(), "camera_busy");
        assert_eq!(
            configured.to_string(),
            "could not open configured open failed for prophesee_evk4 from prophesee: the device is already used by another program"
        );
        let source = std::error::Error::source(&configured).expect("provider source");
        assert_eq!(
            source.to_string(),
            "the device is already used by another program"
        );

        assert_eq!(
            CameraOpenError::NoDevice { identity: None }.category(),
            "camera_unavailable"
        );
        assert_eq!(
            CameraOpenError::UnsupportedDevice {
                identity: CameraIdentity {
                    provider: CameraProviderId::new("upstream"),
                    model: CameraModelId::new("inivation_davis346"),
                    selector: CameraSelector::UsbLocation {
                        bus_number: 1,
                        address: 2,
                    },
                },
                reason: CameraUnsupportedReason::ProviderAdapterMissing,
            }
            .kind(),
            CameraOpenErrorKind::Unsupported
        );
        assert_eq!(
            CameraOpenError::ConfigurationUnsupported {
                provider: CameraProviderId::new("prophesee"),
                model: CameraModelId::new("prophesee_evk3_hd"),
            }
            .category(),
            "camera_unsupported"
        );
        assert_eq!(
            classify_libusb_error(neuromorphic_drivers::rusb::Error::Access),
            CameraOpenErrorKind::PermissionDenied
        );
        assert_eq!(
            classify_libusb_error(neuromorphic_drivers::rusb::Error::NoDevice),
            CameraOpenErrorKind::Unavailable
        );
        assert_eq!(
            classify_libusb_error(neuromorphic_drivers::rusb::Error::Io),
            CameraOpenErrorKind::Communication
        );
        assert_eq!(
            classify_libusb_error(neuromorphic_drivers::rusb::Error::Busy),
            CameraOpenErrorKind::Busy
        );
        assert_eq!(
            classify_libusb_error(neuromorphic_drivers::rusb::Error::NotFound),
            CameraOpenErrorKind::Unavailable
        );
        assert_eq!(
            camera_open_error_kind(
                neuromorphic_drivers::usb::Error::BusNumberAndAddressAccessError {
                    bus_number: 1,
                    address: 2,
                    error: neuromorphic_drivers::rusb::Error::Access,
                }
                .class()
            ),
            CameraOpenErrorKind::PermissionDenied
        );

        assert_eq!(
            CameraOpenError::UnsupportedWidth { width: 70_000 }.to_string(),
            "unsupported camera width 70000"
        );
        let invalid =
            CameraOpenError::Configuration(NativeConfigurationValidationError::RateLimiterPeriod);
        assert_eq!(invalid.kind(), CameraOpenErrorKind::OpenFailure);
        assert_eq!(
            invalid.to_string(),
            "application rate-limiter period must be 1..=200 microseconds"
        );
        assert!(std::error::Error::source(&invalid).is_some_and(|source| {
            source
                .to_string()
                .contains("application rate-limiter period")
        }));
    }

    fn encode_words(words: &[u16]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn empty_batch() -> Arc<NativeBatch> {
        Arc::new(NativeBatch {
            events: Vec::new(),
            triggers: Vec::new(),
            sensor_clock_us: 0,
            received_at: Instant::now(),
            health: None,
        })
    }

    fn test_telemetry() -> TransportTelemetryRecorder {
        TransportTelemetryRecorder::default()
    }

    fn recorded_batch(read: NativeCameraRead) -> Arc<NativeBatch> {
        let NativeCameraRead::Recorded(recorded) = read else {
            panic!("expected a recorded decoded batch, got {read:?}");
        };
        recorded.batch
    }

    fn no_raw_sink() -> RawSinkBoundary {
        RawSinkBoundary::new(RawSinkReceiptIssuer::capture())
    }

    #[derive(Default)]
    struct CapturingRawSink {
        blocks: Mutex<Vec<(NativeRawBlockReceipt, Vec<u8>)>>,
    }

    impl CapturingRawSink {
        fn captured(&self) -> Vec<(NativeRawBlockReceipt, Vec<u8>)> {
            self.blocks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    impl NativeRawBlockSink for CapturingRawSink {
        fn try_admit_block(
            &self,
            receipt: NativeRawBlockReceipt,
            bytes: &[u8],
        ) -> Result<(), NativeRawAdmissionFailure> {
            self.blocks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((receipt, bytes.to_vec()));
            Ok(())
        }
    }

    struct FailingRawSink {
        first: NativeRawAdmissionFailure,
        attempts: AtomicU64,
    }

    impl NativeRawBlockSink for FailingRawSink {
        fn try_admit_block(
            &self,
            _receipt: NativeRawBlockReceipt,
            _bytes: &[u8],
        ) -> Result<(), NativeRawAdmissionFailure> {
            let attempt = self.attempts.fetch_add(1, AtomicOrdering::Relaxed);
            if attempt == 0 {
                Err(self.first.clone())
            } else {
                Err(NativeRawAdmissionFailure::failure(format!(
                    "subsequent raw admission failure {attempt}"
                )))
            }
        }
    }

    #[test]
    fn evt3_conversion_preserves_events_triggers_and_sensor_time() {
        let mut decoder = Evt3Decoder::new(1280, 720, DRIVER_BUFFER_BYTES);
        let bytes = encode_words(&[0x6005, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]);
        let batch = decoder
            .decode(&bytes, Instant::now(), None)
            .unwrap()
            .unwrap();
        assert_eq!(batch.sensor_clock_us, 5);
        assert_eq!(batch.events.len(), 2);
        assert_eq!(
            batch.events[0],
            NativeEvent {
                t_us: 5,
                x: 17,
                y: 9,
                on: true
            }
        );
        assert_eq!(
            batch.events[1],
            NativeEvent {
                t_us: 5,
                x: 18,
                y: 9,
                on: false
            }
        );
        assert_eq!(batch.triggers.len(), 2);
        assert_eq!(
            batch.triggers[0],
            NativeTrigger {
                t_us: 5,
                id: 3,
                rising: true
            }
        );
        assert_eq!(
            batch.triggers[1],
            NativeTrigger {
                t_us: 5,
                id: 5,
                rising: false
            }
        );
    }

    #[test]
    fn evt3_conversion_rejects_out_of_bounds_coordinates() {
        let mut decoder = Evt3Decoder::new(1280, 720, DRIVER_BUFFER_BYTES);
        let bytes = encode_words(&[0x02D0, 0x2801]);
        assert!(
            decoder
                .decode(&bytes, Instant::now(), None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn driver_transport_budget_is_explicit_loss_minimizing_and_matches_the_pinned_driver() {
        let budget = NATIVE_TRANSPORT_BUDGET;
        assert_eq!(budget.buffer_bytes, 32 * 1024);
        assert_eq!(budget.ring_slots, 4096);
        assert_eq!(budget.transfer_queue_depth, 32);
        assert_eq!(budget.transport_bytes(), 128 * 1024 * 1024);
        assert_eq!(budget.allocated_bytes(), 129 * 1024 * 1024);
        assert_eq!(
            budget.transfer_queue_depth,
            prophesee_evk4::DEFAULT_USB_CONFIGURATION.transfer_queue_length
        );
        assert_eq!(DRIVER_USB_CONFIGURATION.buffer_length, budget.buffer_bytes);
        assert_eq!(DRIVER_USB_CONFIGURATION.ring_length, budget.ring_slots);
        assert_eq!(
            DRIVER_USB_CONFIGURATION.transfer_queue_length,
            budget.transfer_queue_depth
        );
        assert_eq!(
            DRIVER_BUFFER_BYTES * DRIVER_RING_BUFFER_COUNT,
            DRIVER_TRANSPORT_BUDGET_BYTES
        );
        assert_eq!(DRIVER_TRANSPORT_BUDGET_BYTES, budget.transport_bytes());
    }

    #[test]
    fn evt3_conversion_rejects_oversized_or_unaligned_packets() {
        let mut decoder = Evt3Decoder::new(1280, 720, DRIVER_BUFFER_BYTES);
        let oversized = vec![0; DRIVER_BUFFER_BYTES + 2];
        assert!(decoder.decode(&oversized, Instant::now(), None).is_err());
        assert!(decoder.decode(&[0], Instant::now(), None).is_err());
    }

    #[test]
    fn cancellation_before_a_reader_wait_is_sticky() {
        let queue = BatchQueue::new();
        queue.interrupt();
        assert!(matches!(
            queue.next_batch().unwrap(),
            NativeCameraRead::Finished
        ));
        assert!(matches!(
            queue.next_batch().unwrap(),
            NativeCameraRead::Finished
        ));
    }

    #[test]
    fn command_wake_before_wait_preserves_acquisition_and_batch_ownership() {
        let queue = BatchQueue::new();
        queue.wake();
        assert!(matches!(
            queue.next_batch().unwrap(),
            NativeCameraRead::Wake
        ));
        assert!(!queue.is_closed());
        let batch = empty_batch();
        assert!(queue.push(Arc::clone(&batch)));
        let received = recorded_batch(queue.next_batch().unwrap());
        assert!(Arc::ptr_eq(&batch, &received));
    }

    #[test]
    fn command_wake_releases_a_parked_reader_without_cancelling_future_reads() {
        let queue = Arc::new(BatchQueue::new());
        let waiting_queue = Arc::clone(&queue);
        let reader = thread::spawn(move || waiting_queue.next_batch());
        queue.wait_for_consumer();
        queue.wake();
        assert!(matches!(
            reader.join().unwrap().unwrap(),
            NativeCameraRead::Wake
        ));
        assert!(!queue.is_closed());
        assert!(queue.push(empty_batch()));
        assert!(matches!(
            queue.next_batch().unwrap(),
            NativeCameraRead::Recorded(_)
        ));
    }

    #[test]
    fn cancellation_wakes_a_reader_waiting_for_a_batch() {
        let queue = Arc::new(BatchQueue::new());
        let reader_queue = queue.clone();
        let reader = thread::spawn(move || reader_queue.next_batch());
        queue.wait_for_consumer();
        queue.interrupt();
        assert!(matches!(
            reader.join().unwrap().unwrap(),
            NativeCameraRead::Finished
        ));
    }

    #[test]
    fn terminal_reader_errors_remain_sticky_after_the_wake() {
        let queue = BatchQueue::new();
        queue.finish(Some(NativeAcquisitionError::TransportOverflow));
        for _ in 0..2 {
            let error = queue.next_batch().unwrap_err();
            assert!(matches!(error, NativeAcquisitionError::TransportOverflow));
            assert_eq!(
                error.to_string(),
                "USB ring overflow detected; this capture is incomplete"
            );
        }
    }

    #[test]
    fn wake_and_terminal_orderings_drain_the_exact_accepted_batch_before_failure() {
        for wake_before_finish in [true, false] {
            for error in [None, Some(NativeAcquisitionError::TransportOverflow)] {
                let queue = BatchQueue::new();
                let expected = Arc::new(NativeBatch {
                    events: vec![NativeEvent {
                        t_us: u64::MAX - 1,
                        x: 1279,
                        y: 719,
                        on: true,
                    }],
                    triggers: vec![NativeTrigger {
                        t_us: u64::MAX,
                        id: 3,
                        rising: false,
                    }],
                    sensor_clock_us: u64::MAX,
                    received_at: Instant::now(),
                    health: None,
                });
                assert!(queue.push(Arc::clone(&expected)));
                if wake_before_finish {
                    queue.wake();
                }
                queue.finish(error.clone());
                if !wake_before_finish {
                    queue.wake();
                }
                assert!(matches!(
                    queue.next_batch().unwrap(),
                    NativeCameraRead::Wake
                ));
                let received = recorded_batch(queue.next_batch().unwrap());
                assert!(Arc::ptr_eq(&received, &expected));
                assert_eq!(received.events, expected.events);
                assert_eq!(received.triggers, expected.triggers);
                for _ in 0..2 {
                    match &error {
                        Some(error) => {
                            let observed = queue.next_batch().unwrap_err();
                            assert_eq!(observed.to_string(), error.to_string());
                            assert!(matches!(
                                observed,
                                NativeAcquisitionError::TransportOverflow
                            ));
                        }
                        None => assert!(matches!(
                            queue.next_batch().unwrap(),
                            NativeCameraRead::Finished
                        )),
                    }
                }
            }
        }
    }

    #[test]
    fn terminal_failure_after_wake_return_cannot_be_confused_with_clean_completion() {
        let queue = BatchQueue::new();
        queue.wake();
        assert!(matches!(
            queue.next_batch().unwrap(),
            NativeCameraRead::Wake
        ));
        assert!(queue.push(empty_batch()));
        queue.finish(Some(NativeAcquisitionError::PacketUnaligned { length: 3 }));
        assert!(matches!(
            queue.next_batch().unwrap(),
            NativeCameraRead::Recorded(_)
        ));
        let error = queue.next_batch().unwrap_err();
        assert!(matches!(
            error,
            NativeAcquisitionError::PacketUnaligned { length: 3 }
        ));
        assert_eq!(
            error.to_string(),
            "event packet length 3 is not aligned to 16-bit words"
        );
    }

    #[test]
    fn batch_handoff_preserves_arc_ownership_without_cloning_payloads() {
        let queue = BatchQueue::new();
        let batch = empty_batch();
        let expected = Arc::clone(&batch);
        assert!(queue.push(batch));
        let received = recorded_batch(queue.next_batch().unwrap());
        assert!(Arc::ptr_eq(&expected, &received));
    }

    fn configuration_test_camera() -> (
        NativeCamera,
        NativeConfigurationQueueReceiver,
        mpsc::Sender<NativeConfigurationTicket>,
    ) {
        let queue = Arc::new(BatchQueue::new());
        let cancel = CameraCancelHandle {
            queue: Arc::clone(&queue),
        };
        let telemetry = queue.telemetry();
        let (configuration_sender, configuration_receiver) = native_configuration_queue();
        let (submission_sender, configuration_submissions) = mpsc::channel();
        let camera = NativeCamera {
            info: NativeDeviceInfo {
                name: "EVK4 test descriptor".into(),
                serial: "test-serial".into(),
                width: 1280,
                height: 720,
            },
            provider: CameraProviderId::new("prophesee"),
            model: CameraModelId::new("prophesee_evk4"),
            identity: CameraIdentity {
                provider: CameraProviderId::new("prophesee"),
                model: CameraModelId::new("prophesee_evk4"),
                selector: CameraSelector::Serial("test-serial".into()),
            },
            capabilities: PropheseeEvk4Provider.capabilities(),
            queue,
            cancel,
            telemetry,
            raw_sink: Arc::new(RawSinkBoundary::new(RawSinkReceiptIssuer::capture())),
            acquisition_anchor: Arc::new(Mutex::new(None)),
            configuration: ConfigurationSession::new(
                configuration_sender,
                configuration_submissions,
                CONFIGURATION_COMPLETION_TIMEOUT,
                Some(NativeSensorConfiguration::evk4_default()),
            )
            .unwrap(),
            reader: None,
        };
        (camera, configuration_receiver, submission_sender)
    }

    #[test]
    fn native_configuration_submission_validates_then_registers_ticket_before_waking() {
        let (mut camera, configuration_receiver, _) = configuration_test_camera();
        let ticket = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        };
        let mut invalid = camera.initial_sensor_configuration().unwrap();
        invalid.pixel_mask[0] = 1280 * 720 + 1;
        assert!(
            camera
                .submit_sensor_configuration(ticket, &invalid)
                .is_err()
        );
        assert_eq!(camera.configuration_call(), NativeConfigurationCall::Idle);
        assert!(matches!(
            configuration_receiver.receiver.try_recv(),
            Err(TryRecvError::Empty)
        ));

        let mut valid = camera.initial_sensor_configuration().unwrap();
        valid.biases.fo = valid.biases.fo.saturating_add(1);
        camera.submit_sensor_configuration(ticket, &valid).unwrap();
        assert!(matches!(
            camera.configuration_call(),
            NativeConfigurationCall::Awaiting { ticket: pending, .. } if pending == ticket
        ));
        assert!(camera.queue.lock_state().wake_pending);
        let queued = configuration_receiver.receiver.try_recv().unwrap();
        assert_eq!(queued.ticket, ticket);
        assert_eq!(queued.configuration, valid);
    }

    #[test]
    fn stale_and_duplicate_completion_tickets_do_not_release_a_different_owner() {
        let (mut camera, _, completion_sender) = configuration_test_camera();
        let pending = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        };
        camera
            .configuration
            .set_call_for_test(NativeConfigurationCall::Awaiting {
                ticket: pending,
                deadline: Instant::now() + CONFIGURATION_COMPLETION_TIMEOUT,
            });
        let stale = NativeConfigurationTicket {
            session_generation: 72,
            request_id: 2,
        };

        completion_sender.send(stale).unwrap();
        assert_eq!(
            camera.try_next_configuration_submission(),
            Err(NativeConfigurationError::StaleSessionGeneration)
        );
        assert!(matches!(
            camera.configuration_call(),
            NativeConfigurationCall::Awaiting { ticket, .. } if ticket == pending
        ));

        completion_sender.send(pending).unwrap();
        let completed = camera.try_next_configuration_submission().unwrap().unwrap();
        assert_eq!(completed.ticket, pending);
        assert_eq!(
            camera.configuration_call(),
            NativeConfigurationCall::Returned { ticket: pending }
        );

        completion_sender.send(pending).unwrap();
        assert_eq!(
            camera.try_next_configuration_submission(),
            Err(NativeConfigurationError::StaleRequestId)
        );
        assert_eq!(
            camera.configuration_call(),
            NativeConfigurationCall::Returned { ticket: pending }
        );
    }

    #[test]
    fn configuration_submission_errors_keep_variant_identity() {
        let (mut camera, _configuration_receiver, _submission_sender) = configuration_test_camera();
        let ticket = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        };
        let valid = camera.initial_sensor_configuration().unwrap();

        assert_eq!(
            camera.submit_sensor_configuration(
                NativeConfigurationTicket {
                    session_generation: 0,
                    request_id: 2,
                },
                &valid,
            ),
            Err(NativeConfigurationError::ZeroTicketIdentifier)
        );
        assert_eq!(
            camera.submit_sensor_configuration(
                NativeConfigurationTicket {
                    session_generation: 73,
                    request_id: 1,
                },
                &valid,
            ),
            Err(NativeConfigurationError::StaleRequestId)
        );

        let mut invalid = valid.clone();
        invalid.pixel_mask[0] = 1280 * 720 + 1;
        let error = camera
            .submit_sensor_configuration(ticket, &invalid)
            .unwrap_err();
        assert_eq!(
            error,
            NativeConfigurationError::InvalidConfiguration(
                NativeConfigurationValidationError::PixelMaskBeyondGeometry {
                    offset: 0,
                    code: 921_601,
                }
            )
        );
        assert_eq!(
            error.to_string(),
            "pixel mask entry 0 encodes one-based sensor index 921601, above the EVK4 geometry"
        );
        assert!(
            std::error::Error::source(&error)
                .is_some_and(|source| source.to_string().contains("above the EVK4 geometry"))
        );

        camera.submit_sensor_configuration(ticket, &valid).unwrap();
        assert_eq!(
            camera.submit_sensor_configuration(
                NativeConfigurationTicket {
                    session_generation: 74,
                    request_id: 3,
                },
                &valid,
            ),
            Err(NativeConfigurationError::StaleSessionGeneration)
        );
        assert_eq!(
            camera.submit_sensor_configuration(
                NativeConfigurationTicket {
                    session_generation: 73,
                    request_id: 3,
                },
                &valid,
            ),
            Err(NativeConfigurationError::CallOutstanding)
        );
    }

    #[test]
    fn configuration_submission_termination_keeps_variant_identity() {
        let (mut camera, _configuration_receiver, submission_sender) = configuration_test_camera();
        drop(submission_sender);
        assert_eq!(
            camera.try_next_configuration_submission(),
            Err(NativeConfigurationError::SubmissionNotificationsClosed)
        );

        let queue = BatchQueue::new();
        let (submission_sender, submission_receiver) = mpsc::channel();
        drop(submission_receiver);
        assert_eq!(
            publish_configuration_submission(
                &submission_sender,
                NativeConfigurationTicket {
                    session_generation: 73,
                    request_id: 2,
                },
                &queue,
            ),
            Err(NativeConfigurationError::RequesterClosed)
        );
    }

    #[test]
    fn configuration_queue_rejections_keep_variant_identity() {
        let (sender, receiver) = native_configuration_queue();
        let ticket = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        };
        let configuration = NativeSensorConfiguration::evk4_default();
        sender.submit(ticket, &configuration).unwrap();
        let mut next = configuration.clone();
        next.biases.fo = next.biases.fo.saturating_add(1);
        assert_eq!(
            sender.submit(
                NativeConfigurationTicket {
                    session_generation: 73,
                    request_id: 3,
                },
                &next,
            ),
            Err(NativeConfigurationError::QueueFull)
        );
        drop(receiver);
        assert_eq!(
            sender.submit(
                NativeConfigurationTicket {
                    session_generation: 73,
                    request_id: 4,
                },
                &next,
            ),
            Err(NativeConfigurationError::AcquisitionClosed)
        );
    }

    #[test]
    fn evk3_live_configuration_rejects_with_the_unsupported_model_variant() {
        let (mut camera, _configuration_receiver, _submission_sender) = configuration_test_camera();
        camera.model = CameraModelId::new("prophesee_evk3_hd");
        camera.capabilities = PropheseeEvk3HdProvider.capabilities();
        assert_eq!(
            camera.submit_sensor_configuration(
                NativeConfigurationTicket {
                    session_generation: 73,
                    request_id: 2,
                },
                &NativeSensorConfiguration::evk4_default(),
            ),
            Err(NativeConfigurationError::UnsupportedModel)
        );
    }

    #[test]
    fn live_configuration_validation_identifies_reopen_and_bias_rejections() {
        let previous = NativeSensorConfiguration::evk4_default();
        let mut clock_change = previous.clone();
        clock_change.clock = NativeSensorClock::External;
        assert_eq!(
            clock_change.validate_live_update_from(&previous),
            Err(NativeConfigurationValidationError::RequiresReopen)
        );
        let mut bias_change = previous.clone();
        bias_change.biases.pr = bias_change.biases.pr.wrapping_add(1);
        assert_eq!(
            bias_change.validate_live_update_from(&previous),
            Err(NativeConfigurationValidationError::BiasNotWritable {
                field: BiasField::Pr
            })
        );
        let mut diff_change = previous.clone();
        diff_change.biases.diff = diff_change.biases.diff.wrapping_add(1);
        assert_eq!(
            diff_change.validate_live_update_from(&previous),
            Err(NativeConfigurationValidationError::BiasNotWritable {
                field: BiasField::Diff
            })
        );
    }

    #[test]
    fn acquisition_errors_preserve_variant_identity_and_source_chain() {
        let driver = NativeAcquisitionError::Driver {
            source: neuromorphic_drivers::Error::Usb(neuromorphic_drivers::usb::Error::Busy),
        };
        assert!(matches!(driver, NativeAcquisitionError::Driver { .. }));
        assert_eq!(
            driver.to_string(),
            "neuromorphic driver failed: the device is already used by another program"
        );
        let source = std::error::Error::source(&driver).expect("driver source");
        assert!(
            source
                .to_string()
                .contains("already used by another program")
        );

        let configuration =
            NativeAcquisitionError::Configuration(NativeConfigurationError::QueueFull);
        assert_eq!(
            configuration.to_string(),
            "camera configuration queue is full"
        );
        assert!(matches!(
            std::error::Error::source(&configuration),
            Some(source) if source.to_string() == "camera configuration queue is full"
        ));

        assert_eq!(driver.category(), "camera_read");
        assert_eq!(
            NativeAcquisitionError::TransportOverflow.category(),
            "camera_read"
        );
        assert_eq!(configuration.category(), "camera_configuration");
        assert_eq!(
            NativeAcquisitionError::PacketExceedsDriverBuffer {
                length: DRIVER_BUFFER_BYTES + 2,
                limit: DRIVER_BUFFER_BYTES,
            }
            .category(),
            "camera_decode"
        );
        assert_eq!(
            NativeAcquisitionError::PacketUnaligned { length: 3 }.category(),
            "camera_decode"
        );
        assert_eq!(
            NativeAcquisitionError::ConversionExceededBatchLimit.category(),
            "camera_decode"
        );
    }

    #[test]
    fn raw_sink_installation_errors_keep_variant_identity() {
        let (camera, _configuration_receiver, _submission_sender) = configuration_test_camera();
        camera
            .install_raw_block_sink(Arc::new(CapturingRawSink::default()))
            .unwrap();
        assert_eq!(
            camera.install_raw_block_sink(Arc::new(CapturingRawSink::default())),
            Err(NativeRawSinkError::AlreadyInstalled)
        );
        assert_eq!(
            NativeRawSinkError::AlreadyInstalled.to_string(),
            "a raw block sink is already installed"
        );

        let (closed, _configuration_receiver, _submission_sender) = configuration_test_camera();
        closed.queue.interrupt();
        assert_eq!(
            closed.install_raw_block_sink(Arc::new(CapturingRawSink::default())),
            Err(NativeRawSinkError::AcquisitionClosed)
        );
    }

    #[test]
    fn invalid_profile_geometry_produces_a_rejected_geometry_report() {
        for profile in [hot_pixel_profile(0, 720), hot_pixel_profile(1281, 720)] {
            assert!(HotPixelDetector::new(profile).is_err());
            let report = HotPixelDetector::rejected_geometry_report(profile, 17, 1280, 720);
            assert_eq!(report.status, HotPixelBaselineStatus::RejectedGeometry);
            assert_eq!(report.generation, 17);
            assert_eq!(report.sensor_width, 1280);
            assert_eq!(report.sensor_height, 720);
            assert_eq!(report.mask_profile.sensor_width, 1280);
            assert_eq!(report.mask_profile.sensor_height, 720);
            assert_eq!(report.mask_profile.validate(), Ok(()));
            assert_eq!(report.detection_profile, profile.detection);
            assert_eq!(report.start_sensor_time_us, 0);
            assert_eq!(report.end_sensor_time_us, 0);
            assert_eq!(report.window_duration_us, 0);
            assert_eq!(report.sampled_event_count, 0);
            assert_eq!(report.candidate_count, 0);
            assert_eq!(report.overflow_count, 0);
            assert!(report.candidates.is_empty());
            assert_eq!(report.pixel_mask.len(), report.mask_profile.word_count);
            assert!(report.pixel_mask.iter().all(|word| *word == 0));
        }
        let unsupported =
            HotPixelDetector::rejected_geometry_report(hot_pixel_profile(0, 0), 18, 0, 0);
        assert_eq!(unsupported.status, HotPixelBaselineStatus::RejectedGeometry);
        assert_eq!(unsupported.sensor_width, 1);
        assert_eq!(unsupported.sensor_height, 1);
        assert_eq!(unsupported.mask_profile.sensor_width, 1);
        assert_eq!(unsupported.mask_profile.sensor_height, 1);
        assert_eq!(unsupported.mask_profile.validate(), Ok(()));
        assert_eq!(unsupported.pixel_mask, vec![0_u64; 21]);

        let alternate = HotPixelDetector::rejected_geometry_report(
            HotPixelProfile {
                mask: PixelMaskProfile {
                    sensor_width: 0,
                    ..ALTERNATE_PIXEL_MASK_PROFILE
                },
                ..ALTERNATE_HOT_PIXEL_PROFILE
            },
            19,
            320,
            240,
        );
        assert_eq!(alternate.status, HotPixelBaselineStatus::RejectedGeometry);
        assert_eq!(alternate.generation, 19);
        assert_eq!(alternate.mask_profile.sensor_width, 320);
        assert_eq!(alternate.mask_profile.sensor_height, 240);
        assert_eq!(alternate.mask_profile.validate(), Ok(()));
        assert_eq!(alternate.pixel_mask.len(), 9);
        assert!(alternate.pixel_mask.iter().all(|word| *word == 0));
    }

    #[test]
    fn hot_pixel_detector_ignores_events_outside_the_configured_geometry() {
        let mut detector = HotPixelDetector::new(hot_pixel_profile(4, 4)).unwrap();
        let mask_profile = detector.profile().mask;
        detector.start(1, 100);
        let mut events = (0..101)
            .map(|_| hot_pixel_event(3, 3, 0))
            .collect::<Vec<_>>();
        events.extend((0..1_000).map(|_| hot_pixel_event(4, 4, 0)));
        events.extend([
            hot_pixel_event(4, 0, 0),
            hot_pixel_event(0, 4, 0),
            hot_pixel_event(u16::MAX, 0, 0),
            hot_pixel_event(0, u16::MAX, 0),
        ]);
        detector.observe(&hot_pixel_batch(1_000_100, events));
        let report = detector.finish(1);
        assert_eq!(report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(report.window_duration_us, 1_000_000);
        assert_eq!(report.sampled_event_count, 1_105);
        assert_eq!(report.median_rate_hz, 0.0);
        assert_eq!(report.threshold_rate_hz, 0.0);
        assert_eq!(report.candidate_count, 1);
        assert_eq!(report.overflow_count, 0);
        assert_eq!(
            report.candidates[0],
            HotPixelCandidate {
                x: 3,
                y: 3,
                event_count: 101,
                rate_hz: 101.0,
            }
        );
        assert_eq!(
            decode_hot_pixel_mask(&mask_profile, &report.pixel_mask, 1),
            vec![16]
        );
        assert!(report.pixel_mask[1..].iter().all(|word| *word == 0));
    }

    #[test]
    fn batch_wait_deadline_returns_wake_without_a_batch() {
        let queue = BatchQueue::new();
        assert!(matches!(
            queue.next_batch_with_timeout(Some(Duration::ZERO)).unwrap(),
            NativeCameraRead::Wake
        ));
    }

    #[test]
    fn lost_configuration_completion_quarantines_without_commit_until_reopen_reset() {
        let (mut camera, receiver, _sender) = configuration_test_camera();
        let start = Instant::now();
        let initial = camera.initial_sensor_configuration().unwrap();
        let ticket = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        };
        let mut configuration = initial.clone();
        configuration.biases.fo = configuration.biases.fo.saturating_add(1);
        camera
            .submit_sensor_configuration_at(ticket, &configuration, start)
            .unwrap();
        receiver.receiver.try_recv().expect("queued configuration");
        assert_eq!(
            camera.configuration_call_deadline(),
            Some(start + CONFIGURATION_COMPLETION_TIMEOUT)
        );
        assert!(
            camera
                .expire_configuration_call(
                    start + CONFIGURATION_COMPLETION_TIMEOUT - Duration::from_millis(1)
                )
                .is_none()
        );
        let lost = camera
            .expire_configuration_call(start + CONFIGURATION_COMPLETION_TIMEOUT)
            .expect("lost notification is terminal");
        assert_eq!(lost.ticket, ticket);
        assert_eq!(lost.status, NativeConfigurationCallStatus::NotificationLost);
        assert_eq!(
            camera.configuration_call(),
            NativeConfigurationCall::Failed { ticket }
        );
        assert!(!camera.recording_requires_reopen());
        assert!(camera.configuration_quarantined());
        assert_eq!(camera.initial_sensor_configuration(), Some(initial.clone()));

        let retry = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 3,
        };
        let mut retry_configuration = configuration;
        retry_configuration.biases.fo = retry_configuration.biases.fo.saturating_add(1);
        assert_eq!(
            camera.submit_sensor_configuration_at(retry, &retry_configuration, start),
            Err(NativeConfigurationError::CallOutstanding)
        );
        assert!(receiver.receiver.try_recv().is_err());
        assert!(camera.configuration_quarantined());
        assert!(!camera.recording_requires_reopen());

        camera
            .reopen_configuration(Some(initial.clone()))
            .expect("explicit reopen resets quarantine");
        assert!(!camera.configuration_quarantined());
        assert_eq!(camera.configuration_call(), NativeConfigurationCall::Idle);
        assert_eq!(camera.initial_sensor_configuration(), Some(initial));
        assert!(!camera.recording_requires_reopen());

        camera
            .submit_sensor_configuration_at(retry, &retry_configuration, start)
            .unwrap();
        receiver
            .receiver
            .try_recv()
            .expect("queued retry configuration");
        assert!(matches!(
            camera.configuration_call(),
            NativeConfigurationCall::Awaiting { ticket: pending, .. } if pending == retry
        ));
    }

    #[test]
    fn staged_clock_trigger_and_rate_limiter_reach_the_evk4_open_configuration() {
        let mut staged = NativeSensorConfiguration::evk4_default();
        staged.clock = NativeSensorClock::External;
        staged.enable_external_trigger = false;
        staged.rate_limiter = Some(NativeRateLimiter {
            reference_period_us: 31,
            maximum_events_per_period: 4_000_000,
        });

        let constructor_configuration = staged.to_driver_configuration().unwrap();

        assert_eq!(
            NativeSensorConfiguration::from_driver_configuration(&constructor_configuration),
            staged
        );
    }

    #[test]
    fn application_configuration_conversion_delegates_shared_validation() {
        let application = DeviceSensorConfiguration::default();
        let native = NativeSensorConfiguration::from_application_configuration(&application)
            .expect("valid default configuration");
        assert_eq!(native.to_application_configuration(), application);

        let mut invalid_period = application.clone();
        invalid_period.rate_limiter = Some(RateLimiter {
            reference_period_us: 0,
            maximum_events_per_period: 1,
        });
        assert_eq!(
            NativeSensorConfiguration::from_application_configuration(&invalid_period),
            Err(NativeConfigurationValidationError::RateLimiterPeriod)
        );

        let mut invalid_count = application.clone();
        invalid_count.rate_limiter = Some(RateLimiter {
            reference_period_us: 200,
            maximum_events_per_period: capture_protocol_core::configuration::MAX_RATE_LIMITER_EVENTS
                + 1,
        });
        assert_eq!(
            NativeSensorConfiguration::from_application_configuration(&invalid_count),
            Err(NativeConfigurationValidationError::RateLimiterEventCount)
        );

        let mut trailing_y_bits = application.clone();
        trailing_y_bits.y_mask[11] = 1 << 16;
        assert_eq!(
            NativeSensorConfiguration::from_application_configuration(&trailing_y_bits),
            Err(NativeConfigurationValidationError::YMaskBeyondGeometry)
        );

        let mut short_x_mask = application.clone();
        short_x_mask.x_mask.pop();
        assert_eq!(
            NativeSensorConfiguration::from_application_configuration(&short_x_mask),
            Err(NativeConfigurationValidationError::MaskWordCount {
                mask: SensorMaskField::X,
                expected: EVK4_X_MASK_WORDS,
                actual: EVK4_X_MASK_WORDS - 1,
            })
        );

        let mut beyond_geometry = application.clone();
        beyond_geometry.pixel_mask[0] = 1280 * 720 + 1;
        assert_eq!(
            NativeSensorConfiguration::from_application_configuration(&beyond_geometry),
            Err(
                NativeConfigurationValidationError::PixelMaskBeyondGeometry {
                    offset: 0,
                    code: 921_601,
                }
            )
        );

        let mut invalid_bias = application.clone();
        invalid_bias.biases.fo = -1;
        assert_eq!(
            NativeSensorConfiguration::from_application_configuration(&invalid_bias),
            Err(NativeConfigurationValidationError::BiasRegisterOutOfRange {
                field: BiasField::Fo,
                value: -1,
            })
        );

        assert_eq!(
            NativeConfigurationValidationError::from_sensor_configuration(
                SensorConfigurationValidationError::PixelMaskEntryUnreadable { offset: 9 }
            ),
            NativeConfigurationValidationError::PixelMaskEntryUnreadable { offset: 9 }
        );
        assert_eq!(
            NativeConfigurationValidationError::PixelMaskEntryUnreadable { offset: 9 }.to_string(),
            "pixel mask entry 9 could not be read for the EVK4 pixel-mask profile"
        );
    }

    #[test]
    fn configuration_ticket_is_published_before_idle_reader_wakes() {
        let queue = Arc::new(BatchQueue::new());
        let (submission_sender, submission_receiver) = mpsc::channel();
        let waiting_queue = Arc::clone(&queue);
        let reader = thread::spawn(move || {
            let batch = waiting_queue.next_batch().unwrap();
            let ticket = submission_receiver
                .try_recv()
                .expect("completion is published before the queue wake");
            (batch, ticket)
        });
        queue.wait_for_consumer();
        let ticket = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        };
        publish_configuration_submission(&submission_sender, ticket, &queue).unwrap();
        let (batch, received_ticket) = reader.join().unwrap();
        assert!(matches!(batch, NativeCameraRead::Wake));
        assert_eq!(received_ticket, ticket);
    }

    #[test]
    fn returned_live_setter_does_not_establish_a_recording_boundary() {
        let (mut camera, receiver, sender) = configuration_test_camera();
        assert!(!camera.recording_requires_reopen());
        let initial = camera.initial_sensor_configuration().unwrap();
        let mut configuration = initial.clone();
        configuration.biases.fo = configuration.biases.fo.saturating_add(1);
        let ticket = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        };
        camera
            .submit_sensor_configuration(ticket, &configuration)
            .unwrap();
        assert!(!camera.recording_requires_reopen());
        assert_eq!(camera.initial_sensor_configuration(), Some(initial.clone()));
        let command = receiver.receiver.try_recv().unwrap();
        publish_configuration_submission(&sender, command.ticket, &camera.queue).unwrap();
        assert_eq!(
            camera
                .try_next_configuration_submission()
                .unwrap()
                .unwrap()
                .status,
            NativeConfigurationCallStatus::DriverCallReturned
        );
        assert_eq!(
            camera.configuration_call(),
            NativeConfigurationCall::Returned { ticket }
        );
        assert!(camera.recording_requires_reopen());
        assert_eq!(
            camera.initial_sensor_configuration(),
            Some(configuration.clone())
        );
    }

    fn hot_pixel_batch(sensor_clock_us: u64, events: Vec<NativeEvent>) -> NativeBatch {
        NativeBatch {
            events,
            triggers: Vec::new(),
            sensor_clock_us,
            received_at: Instant::now(),
            health: None,
        }
    }

    fn hot_pixel_event(x: u16, y: u16, t_us: u64) -> NativeEvent {
        NativeEvent {
            t_us,
            x,
            y,
            on: true,
        }
    }

    const ALTERNATE_PIXEL_MASK_PROFILE: PixelMaskProfile = PixelMaskProfile {
        sensor_width: 320,
        sensor_height: 240,
        maximum_entries: 32,
        code_bits: 17,
        word_count: 9,
        word_bits: 64,
        encoding: PixelMaskEncoding::RowMajorCode { index_offset: 1 },
    };
    const ALTERNATE_HOT_PIXEL_DETECTION_PROFILE: HotPixelDetectionProfile =
        HotPixelDetectionProfile {
            median_multiplier: 25,
            minimum_events: 2,
            candidate_limit: 5,
            baseline_window: Duration::from_secs(2),
        };
    const ALTERNATE_HOT_PIXEL_PROFILE: HotPixelProfile = HotPixelProfile {
        mask: ALTERNATE_PIXEL_MASK_PROFILE,
        detection: ALTERNATE_HOT_PIXEL_DETECTION_PROFILE,
    };

    fn hot_pixel_profile(width: u32, height: u32) -> HotPixelProfile {
        HotPixelProfile {
            mask: PixelMaskProfile {
                sensor_width: width,
                sensor_height: height,
                ..EVK4_PIXEL_MASK_PROFILE
            },
            detection: EVK4_HOT_PIXEL_DETECTION_PROFILE,
        }
    }

    fn decode_hot_pixel_mask(profile: &PixelMaskProfile, mask: &[u64], count: usize) -> Vec<u64> {
        (0..count)
            .filter_map(|slot| profile.read_entry(mask, slot))
            .collect()
    }

    #[test]
    fn hot_pixel_detector_reports_no_candidates_for_uniform_idle_activity() {
        let mut detector = HotPixelDetector::new(hot_pixel_profile(16, 16)).unwrap();
        assert_eq!(detector.start(1, 0).status, HotPixelBaselineStatus::Running);
        let events = (0..256)
            .map(|index| hot_pixel_event((index % 16) as u16, (index / 16) as u16, 0))
            .collect();
        detector.observe(&hot_pixel_batch(1_000_000, events));
        let report = detector.finish(1);
        assert_eq!(report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(report.generation, 1);
        assert_eq!(report.sensor_width, 16);
        assert_eq!(report.sensor_height, 16);
        assert_eq!(report.sampled_event_count, 256);
        assert_eq!(report.window_duration_us, 1_000_000);
        assert_eq!(report.median_rate_hz, 1.0);
        assert_eq!(report.threshold_rate_hz, 100.0);
        assert_eq!(report.candidate_count, 0);
        assert_eq!(report.overflow_count, 0);
        assert!(report.candidates.is_empty());
        assert_eq!(
            report.pixel_mask,
            vec![0_u64; EVK4_PIXEL_MASK_PROFILE.word_count]
        );
    }

    #[test]
    fn hot_pixel_detector_uses_a_strict_hundredfold_median_threshold() {
        let mut detector = HotPixelDetector::new(hot_pixel_profile(4, 4)).unwrap();
        detector.start(1, 0);
        let mut events = (0..16)
            .filter(|index| *index != 15)
            .map(|index| hot_pixel_event((index % 4) as u16, (index / 4) as u16, 0))
            .collect::<Vec<_>>();
        events.extend((0..100).map(|_| hot_pixel_event(3, 3, 0)));
        detector.observe(&hot_pixel_batch(1_000_000, events));
        let report = detector.finish(1);
        assert_eq!(report.median_rate_hz, 1.0);
        assert_eq!(report.threshold_rate_hz, 100.0);
        assert_eq!(report.candidate_count, 0);

        let mut detector = HotPixelDetector::new(hot_pixel_profile(4, 4)).unwrap();
        detector.start(2, 0);
        let mut events = (0..16)
            .filter(|index| *index != 15)
            .map(|index| hot_pixel_event((index % 4) as u16, (index / 4) as u16, 0))
            .collect::<Vec<_>>();
        events.extend((0..101).map(|_| hot_pixel_event(3, 3, 0)));
        detector.observe(&hot_pixel_batch(1_000_000, events));
        let report = detector.finish(2);
        assert_eq!(report.candidate_count, 1);
        assert_eq!(
            report.candidates[0],
            HotPixelCandidate {
                x: 3,
                y: 3,
                event_count: 101,
                rate_hz: 101.0,
            }
        );
        assert_eq!(
            decode_hot_pixel_mask(&EVK4_PIXEL_MASK_PROFILE, &report.pixel_mask, 1),
            vec![16]
        );
    }

    #[test]
    fn hot_pixel_detector_isolates_a_single_hot_pixel_and_encodes_the_mask() {
        let mut detector = HotPixelDetector::new(hot_pixel_profile(16, 16)).unwrap();
        detector.start(9, 500);
        let events = (0..1_000)
            .map(|index| hot_pixel_event(3, 2, index as u64))
            .collect();
        detector.observe(&hot_pixel_batch(1_000_500, events));
        let report = detector.finish(9);
        assert_eq!(report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(report.sampled_event_count, 1_000);
        assert_eq!(report.window_duration_us, 1_000_000);
        assert_eq!(report.median_rate_hz, 0.0);
        assert_eq!(report.threshold_rate_hz, 0.0);
        assert_eq!(report.candidate_count, 1);
        assert_eq!(report.overflow_count, 0);
        assert_eq!(
            report.candidates[0],
            HotPixelCandidate {
                x: 3,
                y: 2,
                event_count: 1_000,
                rate_hz: 1_000.0,
            }
        );
        assert_eq!(
            decode_hot_pixel_mask(&EVK4_PIXEL_MASK_PROFILE, &report.pixel_mask, 1),
            vec![36]
        );
        assert!(report.pixel_mask[1..].iter().all(|word| *word == 0));
    }

    #[test]
    fn hot_pixel_detector_bounds_clustered_candidates_and_reports_overflow() {
        let mut detector = HotPixelDetector::new(hot_pixel_profile(20, 20)).unwrap();
        detector.start(3, 0);
        let mut events = (0..400)
            .map(|index| hot_pixel_event((index % 20) as u16, (index / 20) as u16, 0))
            .collect::<Vec<_>>();
        events.extend((0..100).flat_map(|index| {
            let x = (index % 20) as u16;
            let y = (index / 20) as u16;
            (0..999).map(move |_| hot_pixel_event(x, y, 1))
        }));
        detector.observe(&hot_pixel_batch(1_000_000, events));
        let report = detector.finish(3);
        assert_eq!(report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(report.median_rate_hz, 1.0);
        assert_eq!(report.threshold_rate_hz, 100.0);
        assert_eq!(report.candidate_count, 64);
        assert_eq!(report.overflow_count, 36);
        assert_eq!(report.candidates.len(), 64);
        assert_eq!((report.candidates[0].x, report.candidates[0].y), (0, 0));
        assert_eq!((report.candidates[63].x, report.candidates[63].y), (3, 3));
        assert!(
            report.candidates.iter().all(|candidate| {
                candidate.event_count == 1_000 && candidate.rate_hz == 1_000.0
            })
        );
        let codes = decode_hot_pixel_mask(
            &EVK4_PIXEL_MASK_PROFILE,
            &report.pixel_mask,
            report.candidate_count as usize,
        );
        assert_eq!(codes.len(), 64);
        for (code, candidate) in codes.iter().zip(&report.candidates) {
            assert_eq!(
                *code,
                u64::from(candidate.y) * 20 + u64::from(candidate.x) + 1
            );
        }
    }

    #[test]
    fn hot_pixel_detector_completes_an_empty_baseline_without_candidates() {
        let mut detector = HotPixelDetector::new(hot_pixel_profile(8, 8)).unwrap();
        let started = detector.start(4, 100);
        assert_eq!(started.status, HotPixelBaselineStatus::Running);
        assert!(detector.is_active());
        detector.observe(&hot_pixel_batch(2_000, Vec::new()));
        let report = detector.finish(4);
        assert_eq!(report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(report.start_sensor_time_us, 100);
        assert_eq!(report.end_sensor_time_us, 2_000);
        assert_eq!(report.window_duration_us, 1_900);
        assert_eq!(report.sampled_event_count, 0);
        assert_eq!(report.median_rate_hz, 0.0);
        assert_eq!(report.threshold_rate_hz, 0.0);
        assert_eq!(report.candidate_count, 0);
        assert_eq!(report.overflow_count, 0);
        assert!(report.candidates.is_empty());
        assert_eq!(
            report.pixel_mask,
            vec![0_u64; EVK4_PIXEL_MASK_PROFILE.word_count]
        );
        assert!(!detector.is_active());
    }

    #[test]
    fn hot_pixel_detector_preserves_uint64_sensor_time_arithmetic() {
        let mut detector = HotPixelDetector::new(hot_pixel_profile(4, 4)).unwrap();
        let start = u64::MAX - 5;
        detector.start(7, start);
        let events = (0..5).map(|_| hot_pixel_event(1, 1, u64::MAX)).collect();
        detector.observe(&hot_pixel_batch(u64::MAX, events));
        let report = detector.finish(7);
        assert_eq!(report.start_sensor_time_us, start);
        assert_eq!(report.end_sensor_time_us, u64::MAX);
        assert_eq!(report.window_duration_us, 5);
        assert_eq!(report.sampled_event_count, 5);
        assert_eq!(report.candidate_count, 1);
        assert_eq!(report.candidates[0].event_count, 5);
        assert!((report.candidates[0].rate_hz - 1_000_000.0).abs() < 1e-3);
        assert_eq!(
            decode_hot_pixel_mask(&EVK4_PIXEL_MASK_PROFILE, &report.pixel_mask, 1),
            vec![6]
        );
    }

    #[test]
    fn hot_pixel_detector_rejects_duplicate_and_stale_generations() {
        let mut detector = HotPixelDetector::new(hot_pixel_profile(8, 8)).unwrap();
        assert_eq!(
            detector.start(10, 0).status,
            HotPixelBaselineStatus::Running
        );
        assert_eq!(
            detector.start(10, 0).status,
            HotPixelBaselineStatus::RejectedStaleGeneration
        );
        assert_eq!(
            detector.start(11, 0).status,
            HotPixelBaselineStatus::RejectedAlreadyRunning
        );
        assert_eq!(
            detector.finish(9).status,
            HotPixelBaselineStatus::RejectedStaleGeneration
        );
        assert!(detector.is_active());
        assert_eq!(
            detector.finish(13).status,
            HotPixelBaselineStatus::RejectedUnknownGeneration
        );
        assert!(detector.is_active());
        let completed = detector.finish(10);
        assert_eq!(completed.status, HotPixelBaselineStatus::Completed);
        assert_eq!(completed.generation, 10);
        assert_eq!(
            detector.finish(10).status,
            HotPixelBaselineStatus::RejectedStaleGeneration
        );
        assert_eq!(
            detector.start(10, 0).status,
            HotPixelBaselineStatus::RejectedStaleGeneration
        );
        assert_eq!(
            detector.start(12, 0).status,
            HotPixelBaselineStatus::Running
        );
    }

    #[test]
    fn hot_pixel_detector_cancellation_discards_the_active_window() {
        let mut detector = HotPixelDetector::new(hot_pixel_profile(8, 8)).unwrap();
        detector.start(5, 0);
        detector.observe(&hot_pixel_batch(
            1_000,
            vec![hot_pixel_event(1, 1, 0), hot_pixel_event(2, 2, 0)],
        ));
        let cancelled = detector.cancel().expect("active baseline is cancellable");
        assert_eq!(cancelled.status, HotPixelBaselineStatus::Cancelled);
        assert_eq!(cancelled.generation, 5);
        assert_eq!(cancelled.sampled_event_count, 2);
        assert_eq!(cancelled.window_duration_us, 1_000);
        assert!(cancelled.candidates.is_empty());
        assert!(!detector.is_active());
        detector.observe(&hot_pixel_batch(2_000, vec![hot_pixel_event(1, 1, 0)]));
        assert_eq!(
            detector.finish(5).status,
            HotPixelBaselineStatus::RejectedStaleGeneration
        );
        assert!(detector.cancel().is_none());
        assert_eq!(detector.start(6, 0).status, HotPixelBaselineStatus::Running);
        let report = detector.finish(6);
        assert_eq!(report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(report.sampled_event_count, 0);
        assert_eq!(report.candidate_count, 0);
    }

    #[test]
    fn evk4_profile_preserves_the_live_anchor_code_and_slot_zero() {
        let profile = EVK4_HOT_PIXEL_PROFILE;
        assert_eq!(profile.mask.sensor_width, 1280);
        assert_eq!(profile.mask.sensor_height, 720);
        assert_eq!(profile.mask.maximum_entries, 64);
        assert_eq!(profile.mask.code_bits, 21);
        assert_eq!(profile.mask.word_count, 21);
        assert_eq!(profile.mask.word_bits, 64);
        assert_eq!(
            profile.mask.encoding,
            PixelMaskEncoding::RowMajorCode { index_offset: 1 }
        );
        assert_eq!(profile.mask.encoding.name(), "row_major_code");
        assert_eq!(profile.mask.support(), PixelMaskSupport::Supported);
        assert_eq!(profile.mask.capacity_entries(), 64);
        assert_eq!(profile.mask.pixel_code(1167, 601), Some(770_448));
        assert_eq!(profile.mask.pixel_from_code(770_448), Some((1167, 601)));
        assert_eq!(profile.detection.median_multiplier, 100);
        assert_eq!(profile.detection.minimum_events, 1);
        assert_eq!(profile.detection.candidate_limit, 64);
        assert_eq!(profile.detection.baseline_window, Duration::from_secs(10));

        let mut detector = HotPixelDetector::new(profile).unwrap();
        detector.start(1, 0);
        let mut events = (0..1_000)
            .map(|index| hot_pixel_event(1167, 601, index))
            .collect::<Vec<_>>();
        events.push(hot_pixel_event(0, 0, 0));
        detector.observe(&hot_pixel_batch(1_000_000, events));
        let report = detector.finish(1);
        assert_eq!(report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(report.mask_profile, profile.mask);
        assert_eq!(report.detection_profile, profile.detection);
        assert_eq!(report.pixel_mask.len(), 21);
        assert_eq!(report.candidate_count, 2);
        assert_eq!(
            report.candidates[0],
            HotPixelCandidate {
                x: 1167,
                y: 601,
                event_count: 1_000,
                rate_hz: 1_000.0,
            }
        );
        assert_eq!(report.pixel_mask[0] & 0x1f_ffff, 770_448);
        assert_eq!(
            profile.mask.read_entry(&report.pixel_mask, 0),
            Some(770_448)
        );
    }

    #[test]
    fn alternate_profile_geometry_and_mask_round_trip_do_not_depend_on_evk4_numbers() {
        let profile = ALTERNATE_PIXEL_MASK_PROFILE;
        profile.validate().unwrap();
        assert_eq!(profile.mask_words(), 9);
        assert_eq!(profile.capacity_entries(), 33);
        assert_eq!(profile.entries_per_word(), 3);
        assert_eq!(profile.tail_bits_per_word(), 13);
        assert_ne!(profile.word_count, EVK4_PIXEL_MASK_PROFILE.word_count);
        assert_ne!(profile.code_bits, EVK4_PIXEL_MASK_PROFILE.code_bits);
        assert_ne!(
            profile.maximum_entries,
            EVK4_PIXEL_MASK_PROFILE.maximum_entries
        );
        assert_eq!(profile.pixel_code(319, 239), Some(76_800));
        assert_eq!(profile.pixel_from_code(76_800), Some((319, 239)));

        let mut mask = vec![0_u64; profile.mask_words()];
        let mut entries = Vec::new();
        for slot in 0..profile.maximum_entries {
            let x = (slot * 9) as u16;
            let y = (slot * 7) as u16;
            profile.place_pixel(&mut mask, slot, x, y).unwrap();
            entries.push((slot, profile.pixel_code(x, y).unwrap(), x, y));
        }
        assert_eq!(mask.len(), 9);
        for (slot, code, x, y) in entries {
            assert_eq!(profile.read_entry(&mask, slot), Some(code));
            assert_eq!(profile.pixel_from_code(code), Some((x, y)));
        }

        let mut detector = HotPixelDetector::new(ALTERNATE_HOT_PIXEL_PROFILE).unwrap();
        detector.start(2, 0);
        let mut events = (0..320 * 240)
            .map(|index| hot_pixel_event((index % 320) as u16, (index / 320) as u16, 0))
            .collect::<Vec<_>>();
        events.extend((0..30).map(|_| hot_pixel_event(319, 239, 0)));
        detector.observe(&hot_pixel_batch(2_000_000, events));
        let report = detector.finish(2);
        assert_eq!(report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(report.mask_profile, profile);
        assert_eq!(
            report.detection_profile,
            ALTERNATE_HOT_PIXEL_DETECTION_PROFILE
        );
        assert_eq!(report.pixel_mask.len(), 9);
        assert_eq!(report.candidate_count, 1);
        assert_eq!(report.median_rate_hz, 0.5);
        assert_eq!(report.threshold_rate_hz, 12.5);
        assert_eq!((report.candidates[0].x, report.candidates[0].y), (319, 239));
        assert_eq!(report.candidates[0].event_count, 31);
        assert_eq!(report.pixel_mask[0] & 0x1_ffff, 76_800);
        assert_eq!(profile.read_entry(&report.pixel_mask, 0), Some(76_800));
    }

    #[test]
    fn profile_driven_threshold_candidate_limit_and_minimum_events() {
        let small_alternate = HotPixelProfile {
            mask: PixelMaskProfile {
                sensor_width: 4,
                sensor_height: 4,
                ..ALTERNATE_PIXEL_MASK_PROFILE
            },
            detection: ALTERNATE_HOT_PIXEL_DETECTION_PROFILE,
        };
        let mut events = (0..15)
            .map(|index| hot_pixel_event((index % 4) as u16, (index / 4) as u16, 0))
            .collect::<Vec<_>>();
        events.extend((0..26).map(|_| hot_pixel_event(3, 3, 0)));
        let mut alternate = HotPixelDetector::new(small_alternate).unwrap();
        alternate.start(1, 0);
        alternate.observe(&hot_pixel_batch(1_000_000, events.clone()));
        let alternate_report = alternate.finish(1);
        assert_eq!(alternate_report.threshold_rate_hz, 25.0);
        assert_eq!(alternate_report.candidate_count, 1);

        let mut evk4 = HotPixelDetector::new(hot_pixel_profile(4, 4)).unwrap();
        evk4.start(1, 0);
        evk4.observe(&hot_pixel_batch(1_000_000, events));
        let evk4_report = evk4.finish(1);
        assert_eq!(evk4_report.threshold_rate_hz, 100.0);
        assert_eq!(evk4_report.candidate_count, 0);

        let capped_alternate = HotPixelProfile {
            mask: PixelMaskProfile {
                sensor_width: 20,
                sensor_height: 20,
                ..ALTERNATE_PIXEL_MASK_PROFILE
            },
            detection: ALTERNATE_HOT_PIXEL_DETECTION_PROFILE,
        };
        let mut events = (0..400)
            .map(|index| hot_pixel_event((index % 20) as u16, (index / 20) as u16, 0))
            .collect::<Vec<_>>();
        events.extend((0..20).flat_map(|index| {
            let x = (index % 20) as u16;
            let y = (index / 20) as u16;
            (0..999).map(move |_| hot_pixel_event(x, y, 1))
        }));
        let mut capped = HotPixelDetector::new(capped_alternate).unwrap();
        capped.start(3, 0);
        capped.observe(&hot_pixel_batch(1_000_000, events));
        let capped_report = capped.finish(3);
        assert_eq!(capped_report.candidate_count, 5);
        assert_eq!(capped_report.candidates.len(), 5);
        assert_eq!(capped_report.overflow_count, 15);

        let mut minimum = HotPixelDetector::new(ALTERNATE_HOT_PIXEL_PROFILE).unwrap();
        minimum.start(4, 0);
        let mut events = vec![hot_pixel_event(1, 1, 0)];
        events.extend((0..10).map(|_| hot_pixel_event(2, 2, 0)));
        minimum.observe(&hot_pixel_batch(1_000_000, events));
        let minimum_report = minimum.finish(4);
        assert_eq!(minimum_report.sampled_event_count, 11);
        assert_eq!(minimum_report.candidate_count, 1);
        assert_eq!(
            (
                minimum_report.candidates[0].x,
                minimum_report.candidates[0].y
            ),
            (2, 2)
        );
        assert_eq!(minimum_report.candidates[0].event_count, 10);

        let mut below_minimum = HotPixelDetector::new(ALTERNATE_HOT_PIXEL_PROFILE).unwrap();
        below_minimum.start(5, 0);
        below_minimum.observe(&hot_pixel_batch(1_000_000, vec![hot_pixel_event(1, 1, 0)]));
        let below_report = below_minimum.finish(5);
        assert_eq!(below_report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(below_report.sampled_event_count, 1);
        assert_eq!(below_report.candidate_count, 0);
    }

    #[test]
    fn invalid_pixel_mask_profiles_and_codes_are_rejected() {
        let unsupported = PixelMaskProfile {
            encoding: PixelMaskEncoding::Unsupported,
            ..EVK4_PIXEL_MASK_PROFILE
        };
        assert_eq!(unsupported.support(), PixelMaskSupport::Unsupported);
        assert_eq!(unsupported.encoding.name(), "unsupported");
        assert_eq!(
            unsupported.validate(),
            Err(PixelMaskProfileError::UnsupportedEncoding)
        );
        assert_eq!(
            HotPixelDetector::new(HotPixelProfile {
                mask: unsupported,
                ..EVK4_HOT_PIXEL_PROFILE
            })
            .unwrap_err(),
            HotPixelGeometryError::MaskProfile(PixelMaskProfileError::UnsupportedEncoding)
        );

        let zero_geometry = hot_pixel_profile(0, 720);
        assert_eq!(
            zero_geometry.mask.validate(),
            Err(PixelMaskProfileError::ZeroGeometry)
        );
        assert_eq!(
            HotPixelDetector::new(zero_geometry).unwrap_err(),
            HotPixelGeometryError::OutsideSensorBounds {
                width: 0,
                height: 720,
            }
        );

        let beyond_bounds = hot_pixel_profile(1281, 720);
        assert_eq!(
            beyond_bounds.mask.validate(),
            Err(PixelMaskProfileError::GeometryBeyondSensorBounds {
                width: 1281,
                height: 720,
            })
        );

        let wide_codes = PixelMaskProfile {
            code_bits: 19,
            ..EVK4_PIXEL_MASK_PROFILE
        };
        assert_eq!(
            wide_codes.validate(),
            Err(PixelMaskProfileError::CodeExceedsWidth {
                code: 921_600,
                code_bits: 19,
            })
        );

        let short_words = PixelMaskProfile {
            maximum_entries: 65,
            ..EVK4_PIXEL_MASK_PROFILE
        };
        assert_eq!(
            short_words.validate(),
            Err(PixelMaskProfileError::InsufficientCapacity {
                capacity_entries: 64,
                maximum_entries: 65,
            })
        );

        let zero_words = PixelMaskProfile {
            word_count: 0,
            ..EVK4_PIXEL_MASK_PROFILE
        };
        assert_eq!(
            zero_words.validate(),
            Err(PixelMaskProfileError::ZeroWordCount)
        );

        let narrow_coordinates = PixelMaskProfile {
            encoding: PixelMaskEncoding::PackedCoordinateList,
            code_bits: 18,
            ..EVK4_PIXEL_MASK_PROFILE
        };
        assert_eq!(
            narrow_coordinates.validate(),
            Err(PixelMaskProfileError::CoordinateFieldsExceedCodeBits {
                x_bits: 11,
                y_bits: 10,
                code_bits: 18,
            })
        );

        let packed_coordinates = PixelMaskProfile {
            encoding: PixelMaskEncoding::PackedCoordinateList,
            ..EVK4_PIXEL_MASK_PROFILE
        };
        packed_coordinates.validate().unwrap();
        assert_eq!(packed_coordinates.encoding.name(), "packed_coordinate_list");
        assert_eq!(packed_coordinates.pixel_code(1167, 601), Some(1_232_015));
        assert_eq!(
            packed_coordinates.pixel_from_code(1_232_015),
            Some((1167, 601))
        );

        let bitmap = PixelMaskProfile {
            sensor_width: 16,
            sensor_height: 16,
            maximum_entries: 256,
            code_bits: 1,
            word_count: 4,
            word_bits: 64,
            encoding: PixelMaskEncoding::Bitmap,
        };
        bitmap.validate().unwrap();
        assert_eq!(bitmap.encoding.name(), "bitmap");
        let mut mask = vec![0_u64; bitmap.word_count];
        bitmap.place_pixel(&mut mask, 0, 3, 2).unwrap();
        assert_eq!(mask[0], 1_u64 << 35);

        let mut short_mask = vec![0_u64; 8];
        assert_eq!(
            EVK4_PIXEL_MASK_PROFILE.place_pixel(&mut short_mask, 0, 0, 0),
            Err(PixelMaskProfileError::MaskWordCount {
                expected: 21,
                actual: 8,
            })
        );
        assert_eq!(EVK4_PIXEL_MASK_PROFILE.pixel_code(1280, 0), None);
        assert_eq!(EVK4_PIXEL_MASK_PROFILE.pixel_from_code(921_601), None);

        let invalid_detection = HotPixelDetectionProfile {
            median_multiplier: 0,
            ..EVK4_HOT_PIXEL_DETECTION_PROFILE
        };
        assert_eq!(
            invalid_detection.validate(),
            Err(HotPixelDetectionProfileError::MedianMultiplier)
        );
        assert_eq!(
            HotPixelDetector::new(HotPixelProfile {
                mask: EVK4_PIXEL_MASK_PROFILE,
                detection: invalid_detection,
            })
            .unwrap_err(),
            HotPixelGeometryError::DetectionProfile(
                HotPixelDetectionProfileError::MedianMultiplier
            )
        );
        for detection in [
            HotPixelDetectionProfile {
                minimum_events: 0,
                ..EVK4_HOT_PIXEL_DETECTION_PROFILE
            },
            HotPixelDetectionProfile {
                candidate_limit: 0,
                ..EVK4_HOT_PIXEL_DETECTION_PROFILE
            },
            HotPixelDetectionProfile {
                baseline_window: Duration::ZERO,
                ..EVK4_HOT_PIXEL_DETECTION_PROFILE
            },
        ] {
            assert!(detection.validate().is_err());
        }
    }

    const STORM_WIDTH: u16 = 1280;
    const STORM_HEIGHT: u16 = 720;
    const EVT3_BLOCK_WORDS: usize = DRIVER_BUFFER_BYTES / 2;

    struct Evt3StormEncoder {
        words: Vec<u16>,
        t_us: u64,
        emitted_lsb: u16,
        emitted_msb: u16,
    }

    impl Evt3StormEncoder {
        fn new() -> Self {
            Self {
                words: Vec::with_capacity(EVT3_BLOCK_WORDS),
                t_us: 0,
                emitted_lsb: 0,
                emitted_msb: 0,
            }
        }

        fn push(&mut self, word: u16) -> bool {
            if self.words.len() == EVT3_BLOCK_WORDS {
                return false;
            }
            self.words.push(word);
            true
        }

        fn advance_time(&mut self, delta_us: u64) -> bool {
            self.t_us = self.t_us.saturating_add(delta_us);
            let lsb = (self.t_us & 0x0FFF) as u16;
            let msb = ((self.t_us >> 12) & 0x0FFF) as u16;
            if msb != self.emitted_msb {
                if !self.push(0x8000 | msb) {
                    return false;
                }
                self.emitted_msb = msb;
                self.emitted_lsb = 0;
            }
            if lsb != self.emitted_lsb {
                if !self.push(0x6000 | lsb) {
                    return false;
                }
                self.emitted_lsb = lsb;
            }
            true
        }
    }

    fn dense_evt3_storm_block() -> Vec<u8> {
        let mut encoder = Evt3StormEncoder::new();
        let mut row = 0_u16;
        'fill: loop {
            if !encoder.push(row % STORM_HEIGHT) {
                break;
            }
            if !encoder.push(0x3800) {
                break;
            }
            let mut x = 0_u16;
            while x < STORM_WIDTH {
                if !encoder.push(0x4FFF) {
                    break 'fill;
                }
                x += 12;
            }
            if !encoder.advance_time(120) {
                break;
            }
            row = row.wrapping_add(1);
        }
        encode_words(&encoder.words)
    }

    #[test]
    fn transport_telemetry_accounts_received_admitted_and_written_raw_bytes() {
        let queue = BatchQueue::new();
        let telemetry = queue.telemetry();
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let block = dense_evt3_storm_block();
        let backlog_blocks = 7;
        let oldest_block_age = Duration::from_millis(3);
        let admitted = admit_driver_block(
            &mut decoder,
            &block,
            Instant::now(),
            None,
            BlockBacklog {
                blocks: backlog_blocks,
                oldest_age: oldest_block_age,
            },
            telemetry.as_ref(),
            &no_raw_sink(),
        )
        .expect("dense synthetic block is valid EVT3");
        let decoded_events = admitted
            .decoded
            .as_ref()
            .expect("dense synthetic block contains events")
            .events
            .len() as u64;
        assert_eq!(
            deliver_decoded_block(&queue, block.len(), admitted),
            BlockIngest::Delivered
        );
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.raw_blocks_received, 1);
        assert_eq!(snapshot.raw_blocks_admitted, 1);
        assert_eq!(snapshot.raw_blocks_written, 1);
        assert_eq!(snapshot.raw_bytes_received, block.len() as u64);
        assert_eq!(snapshot.raw_bytes_admitted, block.len() as u64);
        assert_eq!(snapshot.raw_bytes_written, block.len() as u64);
        assert_eq!(snapshot.backlog_high_water_blocks, backlog_blocks);
        assert!(snapshot.oldest_queued_block_age_high_water_us >= 3_000);
        assert_eq!(snapshot.transport_overflow_count, 0);
        assert!(decoded_events > 0);
        let batch = recorded_batch(queue.next_batch().unwrap());
        assert_eq!(batch.events.len() as u64, decoded_events);
    }

    #[test]
    fn transport_telemetry_counts_rejected_blocks_as_admitted_but_not_written() {
        let queue = BatchQueue::new();
        let telemetry = queue.telemetry();
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let unaligned = [0_u8; 3];
        assert!(
            admit_driver_block(
                &mut decoder,
                &unaligned,
                Instant::now(),
                None,
                BlockBacklog {
                    blocks: 0,
                    oldest_age: Duration::ZERO
                },
                telemetry.as_ref(),
                &no_raw_sink(),
            )
            .is_err()
        );
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.raw_blocks_received, 1);
        assert_eq!(snapshot.raw_blocks_admitted, 1);
        assert_eq!(snapshot.raw_blocks_written, 0);
        assert_eq!(snapshot.raw_bytes_received, 3);
        assert_eq!(snapshot.raw_bytes_admitted, 3);
        assert_eq!(snapshot.raw_bytes_written, 0);
    }

    fn raw_sink_test_block(time: u16, y: u16, x_on: u16, x_off: u16) -> Vec<u8> {
        encode_words(&[0x6000 | time, y, 0x2800 | x_on, 0x2000 | x_off])
    }

    #[test]
    fn raw_sink_receives_exact_driver_blocks_in_acquisition_order() {
        let queue = BatchQueue::new();
        let telemetry = queue.telemetry();
        let origin = Instant::now();
        let boundary = RawSinkBoundary::new(RawSinkReceiptIssuer::capture_at(
            origin,
            Some(1_700_000_000_000_000_000),
        ));
        let sink = Arc::new(CapturingRawSink::default());
        boundary.install(sink.clone()).unwrap();
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let first_block = encode_words(&[0x6005, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]);
        let second_block = encode_words(&[0x6006, 0x000A, 0x2813, 0x2014, 0xA500]);

        let first = admit_driver_block(
            &mut decoder,
            &first_block,
            origin + Duration::from_millis(2),
            None,
            BlockBacklog {
                blocks: 0,
                oldest_age: Duration::ZERO,
            },
            telemetry.as_ref(),
            &boundary,
        )
        .unwrap()
        .decoded
        .expect("the first block decodes events and triggers");
        let second = admit_driver_block(
            &mut decoder,
            &second_block,
            origin + Duration::from_millis(4),
            None,
            BlockBacklog {
                blocks: 0,
                oldest_age: Duration::ZERO,
            },
            telemetry.as_ref(),
            &boundary,
        )
        .unwrap()
        .decoded
        .expect("the second block decodes events and triggers");

        assert_eq!(first.events.len(), 2);
        assert_eq!(first.triggers.len(), 2);
        assert_eq!(second.events.len(), 2);
        assert_eq!(second.triggers.len(), 1);
        let captured = sink.captured();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].1, first_block);
        assert_eq!(captured[1].1, second_block);
        assert_eq!(captured[0].0.monotonic_ns, 2_000_000);
        assert_eq!(captured[1].0.monotonic_ns, 4_000_000);
        assert_eq!(
            boundary.telemetry(),
            NativeRawSinkTelemetry {
                raw_blocks_admitted: 2,
                raw_bytes_admitted: (first_block.len() + second_block.len()) as u64,
                raw_admission_failures: 0,
            }
        );
        assert!(boundary.failure().is_none());
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.raw_blocks_received, 2);
        assert_eq!(snapshot.raw_blocks_admitted, 2);
        assert_eq!(
            snapshot.raw_bytes_received,
            (first_block.len() + second_block.len()) as u64
        );
    }

    #[test]
    fn raw_sink_receipts_never_regress_from_the_single_monotonic_anchor() {
        let origin = Instant::now();
        let unix_ns_at_origin = 1_700_000_000_000_000_000_u64;
        let boundary = RawSinkBoundary::new(RawSinkReceiptIssuer::capture_at(
            origin,
            Some(unix_ns_at_origin),
        ));
        let sink = Arc::new(CapturingRawSink::default());
        boundary.install(sink.clone()).unwrap();
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let block = raw_sink_test_block(5, 9, 17, 18);
        for offset_ms in [7, 3, 12, 12] {
            admit_driver_block(
                &mut decoder,
                &block,
                origin + Duration::from_millis(offset_ms),
                None,
                BlockBacklog {
                    blocks: 0,
                    oldest_age: Duration::ZERO,
                },
                &test_telemetry(),
                &boundary,
            )
            .unwrap();
        }

        let receipts = sink
            .captured()
            .into_iter()
            .map(|(receipt, _)| receipt)
            .collect::<Vec<_>>();
        assert_eq!(receipts.len(), 4);
        assert_eq!(receipts[0].monotonic_ns, 7_000_000);
        assert_eq!(receipts[1].monotonic_ns, 7_000_000);
        assert_eq!(receipts[2].monotonic_ns, 12_000_000);
        assert_eq!(receipts[3].monotonic_ns, 12_000_000);
        for receipt in &receipts {
            assert_eq!(
                receipt.unix_ns,
                unix_ns_at_origin.saturating_add(receipt.monotonic_ns)
            );
        }
        assert!(
            receipts
                .windows(2)
                .all(|pair| pair[0].monotonic_ns <= pair[1].monotonic_ns)
        );
    }

    #[test]
    fn raw_sink_invalid_unix_clock_latches_without_receipt_or_decode_stall() {
        let (mut camera, _configuration_receiver, _submission_sender) = configuration_test_camera();
        camera.raw_sink = Arc::new(RawSinkBoundary::new(RawSinkReceiptIssuer::capture_at(
            Instant::now(),
            None,
        )));
        let telemetry = Arc::clone(&camera.telemetry);
        let boundary = Arc::clone(&camera.raw_sink);
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let first_block = raw_sink_test_block(5, 9, 17, 18);
        let second_block = raw_sink_test_block(6, 10, 19, 20);
        let third_block = raw_sink_test_block(7, 11, 21, 22);

        admit_driver_block(
            &mut decoder,
            &first_block,
            Instant::now(),
            None,
            BlockBacklog {
                blocks: 0,
                oldest_age: Duration::ZERO,
            },
            telemetry.as_ref(),
            &boundary,
        )
        .unwrap();
        assert!(camera.raw_admission_failure().is_none());
        assert_eq!(
            camera.raw_sink_telemetry(),
            NativeRawSinkTelemetry::default()
        );

        let sink = Arc::new(CapturingRawSink::default());
        camera.install_raw_block_sink(sink.clone()).unwrap();
        for (index, block) in [second_block, third_block].iter().enumerate() {
            let admitted = admit_driver_block(
                &mut decoder,
                block,
                Instant::now(),
                None,
                BlockBacklog {
                    blocks: 0,
                    oldest_age: Duration::ZERO,
                },
                telemetry.as_ref(),
                &boundary,
            )
            .unwrap();
            assert!(admitted.decoded.is_some());
            assert!(sink.captured().is_empty());
            let failure = camera
                .raw_admission_failure()
                .expect("the missing UNIX anchor is latched");
            assert_eq!(failure.kind(), NativeRawAdmissionFailureKind::Failure);
            assert!(
                failure
                    .message()
                    .contains("system clock precedes the UNIX epoch")
            );
            assert_eq!(
                camera.raw_sink_telemetry(),
                NativeRawSinkTelemetry {
                    raw_blocks_admitted: 0,
                    raw_bytes_admitted: 0,
                    raw_admission_failures: (index + 1) as u64,
                }
            );
            assert_eq!(
                deliver_decoded_block(&camera.queue, block.len(), admitted),
                BlockIngest::Delivered
            );
            let batch = recorded_batch(camera.queue.next_batch().unwrap());
            assert_eq!(batch.events.len(), 2);
            assert_eq!(batch.triggers.len(), 0);
        }

        let snapshot = camera.transport_telemetry();
        assert_eq!(snapshot.raw_blocks_received, 3);
        assert_eq!(snapshot.raw_blocks_admitted, 3);
        assert_eq!(snapshot.raw_blocks_written, 2);
    }

    #[test]
    fn raw_sink_install_and_removal_take_effect_mid_stream() {
        let (camera, _configuration_receiver, _submission_sender) = configuration_test_camera();
        let telemetry = Arc::clone(&camera.telemetry);
        let boundary = Arc::clone(&camera.raw_sink);
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let first_block = raw_sink_test_block(5, 9, 17, 18);
        let second_block = raw_sink_test_block(6, 10, 19, 20);
        let third_block = raw_sink_test_block(7, 11, 21, 22);
        let fourth_block = raw_sink_test_block(8, 12, 23, 24);

        admit_driver_block(
            &mut decoder,
            &first_block,
            Instant::now(),
            None,
            BlockBacklog {
                blocks: 0,
                oldest_age: Duration::ZERO,
            },
            telemetry.as_ref(),
            &boundary,
        )
        .unwrap();
        assert_eq!(
            camera.raw_sink_telemetry(),
            NativeRawSinkTelemetry::default()
        );

        let first_sink = Arc::new(CapturingRawSink::default());
        camera.install_raw_block_sink(first_sink.clone()).unwrap();
        assert!(
            camera
                .install_raw_block_sink(Arc::new(CapturingRawSink::default()))
                .is_err()
        );
        admit_driver_block(
            &mut decoder,
            &second_block,
            Instant::now(),
            None,
            BlockBacklog {
                blocks: 0,
                oldest_age: Duration::ZERO,
            },
            telemetry.as_ref(),
            &boundary,
        )
        .unwrap();
        assert_eq!(first_sink.captured().len(), 1);
        assert_eq!(first_sink.captured()[0].1, second_block);

        let removed = camera.remove_raw_block_sink().expect("installed sink");
        let expected: Arc<dyn NativeRawBlockSink> = first_sink.clone();
        assert!(Arc::ptr_eq(&removed, &expected));
        assert!(camera.remove_raw_block_sink().is_none());
        admit_driver_block(
            &mut decoder,
            &third_block,
            Instant::now(),
            None,
            BlockBacklog {
                blocks: 0,
                oldest_age: Duration::ZERO,
            },
            telemetry.as_ref(),
            &boundary,
        )
        .unwrap();
        assert_eq!(first_sink.captured().len(), 1);

        let second_sink = Arc::new(CapturingRawSink::default());
        camera.install_raw_block_sink(second_sink.clone()).unwrap();
        admit_driver_block(
            &mut decoder,
            &fourth_block,
            Instant::now(),
            None,
            BlockBacklog {
                blocks: 0,
                oldest_age: Duration::ZERO,
            },
            telemetry.as_ref(),
            &boundary,
        )
        .unwrap();
        assert_eq!(second_sink.captured().len(), 1);
        assert_eq!(second_sink.captured()[0].1, fourth_block);
        let first_receipt = first_sink.captured()[0].0;
        let second_receipt = second_sink.captured()[0].0;
        assert!(first_receipt.monotonic_ns <= second_receipt.monotonic_ns);
        assert_eq!(
            second_receipt.unix_ns - second_receipt.monotonic_ns,
            first_receipt.unix_ns - first_receipt.monotonic_ns
        );
        assert_eq!(
            camera.raw_sink_telemetry(),
            NativeRawSinkTelemetry {
                raw_blocks_admitted: 1,
                raw_bytes_admitted: fourth_block.len() as u64,
                raw_admission_failures: 0,
            }
        );
        assert!(camera.raw_admission_failure().is_none());
        let snapshot = camera.transport_telemetry();
        assert_eq!(snapshot.raw_blocks_received, 4);
        assert_eq!(snapshot.raw_blocks_admitted, 4);
        assert_eq!(snapshot.raw_blocks_written, 0);
    }

    #[test]
    fn raw_sink_failure_latches_the_first_cause_and_decode_continues() {
        let (camera, _configuration_receiver, _submission_sender) = configuration_test_camera();
        let telemetry = Arc::clone(&camera.telemetry);
        let boundary = Arc::clone(&camera.raw_sink);
        let first_failure =
            NativeRawAdmissionFailure::overflow("raw block pool with 2 slots was exhausted");
        let sink = Arc::new(FailingRawSink {
            first: first_failure.clone(),
            attempts: AtomicU64::new(0),
        });
        camera.install_raw_block_sink(sink.clone()).unwrap();
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let blocks = [
            raw_sink_test_block(5, 9, 17, 18),
            raw_sink_test_block(6, 10, 19, 20),
            raw_sink_test_block(7, 11, 21, 22),
        ];

        for (index, block) in blocks.iter().enumerate() {
            let admitted = admit_driver_block(
                &mut decoder,
                block,
                Instant::now(),
                None,
                BlockBacklog {
                    blocks: 0,
                    oldest_age: Duration::ZERO,
                },
                telemetry.as_ref(),
                &boundary,
            )
            .unwrap();
            assert!(admitted.decoded.is_some());
            assert_eq!(camera.raw_admission_failure(), Some(first_failure.clone()));
            assert_eq!(
                deliver_decoded_block(&camera.queue, block.len(), admitted),
                BlockIngest::Delivered
            );
            let batch = recorded_batch(camera.queue.next_batch().unwrap());
            assert_eq!(batch.events.len(), 2);
            assert_eq!(batch.triggers.len(), 0);
            let snapshot = camera.raw_sink_telemetry();
            assert_eq!(snapshot.raw_blocks_admitted, 0);
            assert_eq!(snapshot.raw_bytes_admitted, 0);
            assert_eq!(snapshot.raw_admission_failures, (index + 1) as u64);
        }

        assert_eq!(sink.attempts.load(AtomicOrdering::Relaxed), 3);
        assert_eq!(
            camera.raw_admission_failure().map(|failure| failure.kind()),
            Some(NativeRawAdmissionFailureKind::Overflow)
        );
        let snapshot = camera.transport_telemetry();
        assert_eq!(snapshot.raw_blocks_received, 3);
        assert_eq!(snapshot.raw_blocks_admitted, 3);
        assert_eq!(snapshot.raw_blocks_written, 3);
        assert!(camera.remove_raw_block_sink().is_some());
        assert_eq!(camera.raw_admission_failure(), Some(first_failure));

        camera
            .install_raw_block_sink(Arc::new(CapturingRawSink::default()))
            .unwrap();
        assert!(camera.raw_admission_failure().is_none());
        assert_eq!(
            camera.raw_sink_telemetry(),
            NativeRawSinkTelemetry::default()
        );
    }

    #[test]
    fn no_raw_sink_preserves_decode_output_and_existing_telemetry() {
        let decode_blocks = |boundary: &RawSinkBoundary| {
            let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
            let telemetry = test_telemetry();
            [
                raw_sink_test_block(5, 9, 17, 18),
                raw_sink_test_block(6, 10, 19, 20),
                raw_sink_test_block(7, 11, 21, 22),
            ]
            .into_iter()
            .map(|block| {
                let batch = admit_driver_block(
                    &mut decoder,
                    &block,
                    Instant::now(),
                    None,
                    BlockBacklog {
                        blocks: 0,
                        oldest_age: Duration::ZERO,
                    },
                    &telemetry,
                    boundary,
                )
                .unwrap()
                .decoded
                .expect("valid EVT3 block decodes events");
                (batch.events, batch.triggers, batch.sensor_clock_us)
            })
            .collect::<Vec<_>>()
        };

        let decoded_without_sink = decode_blocks(&no_raw_sink());
        let boundary = RawSinkBoundary::new(RawSinkReceiptIssuer::capture());
        let sink = Arc::new(CapturingRawSink::default());
        boundary.install(sink.clone()).unwrap();
        let decoded_with_sink = decode_blocks(&boundary);

        assert_eq!(decoded_without_sink, decoded_with_sink);
        assert_eq!(sink.captured().len(), 3);
        assert_eq!(boundary.failure(), None);
        assert_eq!(
            boundary.telemetry(),
            NativeRawSinkTelemetry {
                raw_blocks_admitted: 3,
                raw_bytes_admitted: sink
                    .captured()
                    .iter()
                    .map(|(_, bytes)| bytes.len() as u64)
                    .sum(),
                raw_admission_failures: 0,
            }
        );
    }

    #[test]
    fn decoded_batch_wait_is_measured_for_a_parked_consumer() {
        let start = Instant::now();
        let now = Arc::new(Mutex::new(start));
        let queue = Arc::new(BatchQueue::with_manual_wait_clock(Arc::clone(&now)));
        let telemetry = queue.telemetry();
        let consumer_queue = Arc::clone(&queue);
        let consumer = thread::spawn(move || consumer_queue.next_batch());
        queue.wait_for_consumer();
        *now.lock().unwrap() = start + Duration::from_millis(25);
        assert!(queue.push(empty_batch()));
        let NativeCameraRead::Recorded(_) = consumer.join().unwrap().unwrap() else {
            panic!("the consumer must receive the queued batch");
        };
        let waited = telemetry.snapshot();
        assert_eq!(waited.decoded_batch_wait_high_water_us, 25_000);
        assert_eq!(waited.decoded_batch_wait_total_us, 25_000);
    }

    #[test]
    fn slow_consumer_never_blocks_acquisition_and_receives_the_newest_batch() {
        let queue = Arc::new(BatchQueue::new());
        let telemetry = queue.telemetry();
        let producer_queue = Arc::clone(&queue);
        let (admitted_sender, admitted_receiver) = mpsc::channel();
        let producer = thread::spawn(move || {
            let mut admitted = 0_u64;
            for sequence in 0..64_u64 {
                let batch = Arc::new(NativeBatch {
                    events: vec![NativeEvent {
                        t_us: sequence,
                        x: (sequence % 1280) as u16,
                        y: 719,
                        on: sequence % 2 == 0,
                    }],
                    triggers: Vec::new(),
                    sensor_clock_us: sequence,
                    received_at: Instant::now(),
                    health: None,
                });
                if !producer_queue.push(batch) {
                    break;
                }
                admitted += 1;
            }
            let _ = admitted_sender.send(admitted);
        });
        let admitted = admitted_receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer must never block on the decoded batch queue");
        producer.join().unwrap();
        assert_eq!(admitted, 64);
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.decoded_batches_dropped, 63);
        assert_eq!(snapshot.decoded_events_dropped, 63);
        assert_eq!(snapshot.decoded_batch_high_water_batches, 1);
        let batch = recorded_batch(queue.next_batch().unwrap());
        assert_eq!(batch.sensor_clock_us, 63);
        assert_eq!(batch.events.len(), 1);
        assert_eq!(batch.events[0].t_us, 63);
        assert_eq!(batch.events[0].x, 63);
        assert_eq!(batch.events[0].y, 719);
    }

    #[test]
    fn slow_consumer_preserves_raw_blocks_while_decoded_batches_overflow_visibly() {
        let queue = Arc::new(BatchQueue::new());
        let telemetry = queue.telemetry();
        let boundary = RawSinkBoundary::new(RawSinkReceiptIssuer::capture());
        let sink = Arc::new(CapturingRawSink::default());
        boundary.install(sink.clone()).unwrap();
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let block = raw_sink_test_block(5, 9, 17, 18);
        for index in 0..64 {
            let admitted = admit_driver_block(
                &mut decoder,
                &block,
                Instant::now(),
                None,
                BlockBacklog {
                    blocks: 0,
                    oldest_age: Duration::ZERO,
                },
                telemetry.as_ref(),
                &boundary,
            )
            .unwrap();
            let expected = if index < MAX_QUEUED_RECORDING_BATCHES {
                BlockIngest::Delivered
            } else {
                BlockIngest::Interrupted
            };
            assert_eq!(
                deliver_decoded_block(&queue, block.len(), admitted),
                expected
            );
        }
        assert_eq!(sink.captured().len(), 64);
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.raw_blocks_received, 64);
        assert_eq!(snapshot.raw_blocks_admitted, 64);
        assert_eq!(
            snapshot.raw_blocks_written,
            MAX_QUEUED_RECORDING_BATCHES as u64
        );
        assert_eq!(snapshot.decoded_batches_dropped, 0);
        assert_eq!(
            snapshot.decoded_batch_high_water_batches,
            MAX_QUEUED_RECORDING_BATCHES as u64
        );
        let drained = queue.drain_pending();
        assert_eq!(drained.len(), MAX_QUEUED_RECORDING_BATCHES);
        assert!(
            drained
                .iter()
                .all(|recorded| recorded.raw_membership.is_raw())
        );
        assert_eq!(drained[0].batch.events.len(), 2);
        assert_eq!(drained[0].batch.triggers.len(), 0);
        assert!(matches!(
            queue.next_batch(),
            Err(NativeAcquisitionError::DecodedQueueOverflow {
                capacity: MAX_QUEUED_RECORDING_BATCHES
            })
        ));
    }

    #[test]
    fn decoded_queue_replacement_accounts_for_dropped_triggers() {
        let queue = BatchQueue::new();
        let telemetry = queue.telemetry();
        let batch = |clock: u64| {
            Arc::new(NativeBatch {
                events: vec![NativeEvent {
                    t_us: clock,
                    x: 1,
                    y: 2,
                    on: true,
                }],
                triggers: vec![
                    NativeTrigger {
                        t_us: clock,
                        id: 1,
                        rising: true,
                    },
                    NativeTrigger {
                        t_us: clock,
                        id: 2,
                        rising: false,
                    },
                ],
                sensor_clock_us: clock,
                received_at: Instant::now(),
                health: None,
            })
        };
        assert!(queue.push(batch(1)));
        assert!(queue.push(batch(2)));
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.decoded_batches_dropped, 1);
        assert_eq!(snapshot.decoded_events_dropped, 1);
        assert_eq!(snapshot.decoded_triggers_dropped, 2);
        assert_eq!(snapshot.decoded_batch_high_water_batches, 1);
        let kept = recorded_batch(queue.next_batch().unwrap());
        assert_eq!(kept.sensor_clock_us, 2);
    }

    #[test]
    fn recording_batch_queue_overflow_fails_visibly_without_dropping_retained_batches() {
        let queue = BatchQueue::new();
        queue.recording_active.store(true, AtomicOrdering::Release);
        let telemetry = queue.telemetry();
        let batch = |clock: u64| {
            Arc::new(NativeBatch {
                events: vec![NativeEvent {
                    t_us: clock,
                    x: 0,
                    y: 0,
                    on: true,
                }],
                triggers: vec![NativeTrigger {
                    t_us: clock,
                    id: 3,
                    rising: true,
                }],
                sensor_clock_us: clock,
                received_at: Instant::now(),
                health: None,
            })
        };
        for clock in 0..MAX_QUEUED_RECORDING_BATCHES as u64 {
            assert!(queue.push(batch(clock)));
        }
        assert!(!queue.push(batch(999)));
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.decoded_batches_dropped, 0);
        assert_eq!(snapshot.decoded_events_dropped, 0);
        assert_eq!(snapshot.decoded_triggers_dropped, 0);
        assert_eq!(
            snapshot.decoded_batch_high_water_batches,
            MAX_QUEUED_RECORDING_BATCHES as u64
        );
        for clock in 0..MAX_QUEUED_RECORDING_BATCHES as u64 {
            let kept = recorded_batch(queue.next_batch().unwrap());
            assert_eq!(kept.sensor_clock_us, clock);
        }
        let error = queue
            .next_batch()
            .expect_err("recording queue overflow must be terminal");
        assert!(matches!(
            error,
            NativeAcquisitionError::DecodedQueueOverflow { capacity }
                if capacity == MAX_QUEUED_RECORDING_BATCHES
        ));
        assert_eq!(error.category(), "camera_decode");
    }

    #[test]
    fn raw_membership_epoch_tags_only_blocks_admitted_between_install_and_detach() {
        let queue = BatchQueue::new();
        let telemetry = queue.telemetry();
        let boundary = RawSinkBoundary::new(RawSinkReceiptIssuer::capture());
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let block = raw_sink_test_block(5, 9, 17, 18);
        let admit = |decoder: &mut Evt3Decoder, boundary: &RawSinkBoundary| {
            let admitted = admit_driver_block(
                decoder,
                &block,
                Instant::now(),
                None,
                BlockBacklog {
                    blocks: 0,
                    oldest_age: Duration::ZERO,
                },
                telemetry.as_ref(),
                boundary,
            )
            .unwrap();
            assert_eq!(
                deliver_decoded_block(&queue, block.len(), admitted),
                BlockIngest::Delivered
            );
        };

        admit(&mut decoder, &boundary);
        let sink = Arc::new(CapturingRawSink::default());
        let epoch = boundary.install(sink).unwrap();
        admit(&mut decoder, &boundary);
        admit(&mut decoder, &boundary);
        assert!(boundary.remove().is_some());
        admit(&mut decoder, &boundary);

        let drained = queue.drain_pending();
        assert_eq!(drained.len(), 4);
        assert_eq!(drained[0].raw_membership, NativeRawMembership::Unrecorded);
        assert_eq!(
            drained[1].raw_membership,
            NativeRawMembership::RawRecording { epoch }
        );
        assert_eq!(
            drained[2].raw_membership,
            NativeRawMembership::RawRecording { epoch }
        );
        assert_eq!(drained[3].raw_membership, NativeRawMembership::Unrecorded);
        assert!(queue.drain_pending().is_empty());

        let second_epoch = boundary
            .install(Arc::new(CapturingRawSink::default()))
            .unwrap();
        assert_ne!(second_epoch, epoch);
        assert_eq!(second_epoch.sequence(), epoch.sequence() + 1);
    }

    #[test]
    fn raw_detach_waits_for_the_acquisition_boundary_and_stops_late_membership() {
        let (camera, _configuration_receiver, _submission_sender) = configuration_test_camera();
        camera
            .install_raw_block_sink(Arc::new(CapturingRawSink::default()))
            .unwrap();
        let boundary = Arc::clone(&camera.raw_sink);
        let telemetry = Arc::clone(&camera.telemetry);
        let anchor = Arc::clone(&camera.acquisition_anchor);
        let guard = anchor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (sender, receiver) = mpsc::channel();
        thread::scope(|scope| {
            let detached = scope.spawn(move || {
                let removed = camera.remove_raw_block_sink();
                sender.send(removed.is_some()).unwrap();
            });
            assert!(
                receiver.recv_timeout(Duration::from_millis(25)).is_err(),
                "detach must wait for the acquisition anchor"
            );
            drop(guard);
            assert!(receiver.recv_timeout(Duration::from_secs(5)).unwrap());
            detached.join().unwrap();
        });
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let admitted = admit_driver_block(
            &mut decoder,
            &raw_sink_test_block(6, 10, 19, 20),
            Instant::now(),
            None,
            BlockBacklog {
                blocks: 0,
                oldest_age: Duration::ZERO,
            },
            telemetry.as_ref(),
            &boundary,
        )
        .unwrap();
        assert_eq!(admitted.raw_membership, NativeRawMembership::Unrecorded);
    }

    #[test]
    fn hot_pixel_unanchored_start_binds_to_the_first_observed_batch() {
        let mut detector = HotPixelDetector::new(hot_pixel_profile(4, 4)).unwrap();
        let started = detector.start_unanchored(1);
        assert_eq!(started.status, HotPixelBaselineStatus::Running);
        assert_eq!(started.start_sensor_time_us, 0);
        assert_eq!(started.end_sensor_time_us, 0);
        let mut events = (0..101)
            .map(|index| hot_pixel_event(3, 3, 100 + index))
            .collect::<Vec<_>>();
        events.push(hot_pixel_event(0, 0, 150));
        detector.observe(&hot_pixel_batch(500, events));
        let report = detector.finish(1);
        assert_eq!(report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(report.start_sensor_time_us, 100);
        assert_eq!(report.end_sensor_time_us, 500);
        assert_eq!(report.window_duration_us, 400);
        assert_eq!(report.candidate_count, 2);
        assert_eq!(report.candidates[0].x, 3);
        assert_eq!(report.candidates[0].y, 3);
        assert_eq!(report.candidates[0].event_count, 101);
        assert!((report.candidates[0].rate_hz - 252_500.0).abs() < 1e-6);
    }

    #[test]
    fn raw_recording_reservation_snapshots_evt3_state_under_the_acquisition_anchor_lock() {
        let (camera, _configuration_receiver, _submission_sender) = configuration_test_camera();
        let state = NativeEvt3State {
            sensor_time_us: 43_444_008,
            overflows: 2,
            previous_msb_t: 0x96E,
            previous_lsb_t: 0x62,
            x: 17,
            y: 9,
            polarity_on: true,
        };
        *camera
            .acquisition_anchor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(state);
        let reservation = camera.reserve_raw_recording().unwrap();
        assert_eq!(reservation.evt3_state(), Some(state));
        assert!(
            camera.acquisition_anchor.try_lock().is_err(),
            "reservation must keep the acquisition anchor lock until the sink is installed"
        );
        reservation
            .install(Arc::new(CapturingRawSink::default()))
            .unwrap();
        assert!(camera.acquisition_anchor.try_lock().is_ok());
        assert_eq!(
            camera.reserve_raw_recording().err(),
            Some(NativeRawSinkError::AlreadyInstalled)
        );
        assert!(camera.remove_raw_block_sink().is_some());
        let next = camera.reserve_raw_recording().unwrap();
        assert_eq!(next.evt3_state(), Some(state));
    }

    #[test]
    fn evt3_decoder_state_matches_the_converted_stream_for_derivation_seeding() {
        let mut decoder = Evt3Decoder::new(1280, 720, DRIVER_BUFFER_BYTES);
        let bytes = encode_words(&[0x6005, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]);
        decoder.decode(&bytes, Instant::now(), None).unwrap();
        let state = decoder.evt3_state().unwrap();
        assert_eq!(state.sensor_time_us, 5);
        assert_eq!(state.overflows, 0);
        assert_eq!(state.previous_msb_t, 0);
        assert_eq!(state.previous_lsb_t, 5);
        assert_eq!(state.x, 18);
        assert_eq!(state.y, 9);
        assert!(!state.polarity_on);
    }

    #[test]
    fn driver_configuration_updater_waits_for_register_application_before_returning() {
        let (started_sender, started_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let applied = Arc::new(AtomicU64::new(0));
        let updater = neuromorphic_drivers::configuration::Updater::new(
            0_u64,
            (started_sender, release_receiver, Arc::clone(&applied)),
            |(started, release, applied), previous, next| {
                started.send((*previous, *next)).unwrap();
                release.recv_timeout(Duration::from_secs(2)).unwrap();
                applied.store(*next, AtomicOrdering::SeqCst);
                (started, release, applied)
            },
        );
        let (returned_sender, returned_receiver) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                let _ = updater.update(7);
                returned_sender.send(()).unwrap();
            });
            assert_eq!(
                started_receiver
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap(),
                (0, 7)
            );
            assert!(matches!(
                returned_receiver.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            release_sender.send(()).unwrap();
            returned_receiver
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            assert_eq!(applied.load(AtomicOrdering::SeqCst), 7);
            assert_eq!(updater.current_configuration(), 7);
            assert!(!updater.updater_failed());
        });
    }
}
