pub use native_stream_types::{
    EVK4_HOT_PIXEL_DETECTION_PROFILE, EVK4_HOT_PIXEL_PROFILE, EVK4_PIXEL_MASK_PROFILE,
    HotPixelDetectionProfile, HotPixelDetectionProfileError, HotPixelProfile, PixelMaskEncoding,
    PixelMaskProfile, PixelMaskProfileError, PixelMaskSupport,
};
mod catalog;
pub use catalog::*;
use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeDriverHealth};
use neuromorphic_drivers::{devices::prophesee_evk4, flag::Flag, usb::Overflow};
use std::{
    cmp::{Ordering, Reverse},
    collections::{BinaryHeap, VecDeque},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, RwLock,
        atomic::{AtomicU64, Ordering as AtomicOrdering},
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
        if width == 0
            || height == 0
            || width > native_stream_types::MAX_NATIVE_PREVIEW_EDGE
            || height > native_stream_types::MAX_NATIVE_PREVIEW_EDGE
        {
            return Err(HotPixelGeometryError::OutsideSensorBounds { width, height });
        }
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .ok_or(HotPixelGeometryError::Overflow)?;
        profile.mask.validate()?;
        profile.detection.validate()?;
        Ok(Self {
            profile,
            width,
            height,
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
        if generation == 0 || generation <= self.last_generation {
            return self
                .rejection_report(HotPixelBaselineStatus::RejectedStaleGeneration, generation);
        }
        if self.active.is_some() {
            return self
                .rejection_report(HotPixelBaselineStatus::RejectedAlreadyRunning, generation);
        }
        self.counts.fill(0);
        self.active = Some(ActiveHotPixelBaseline {
            generation,
            start_sensor_time_us: sensor_clock_us,
            end_sensor_time_us: sensor_clock_us,
            sampled_event_count: 0,
        });
        self.last_generation = generation;
        self.empty_report(
            HotPixelBaselineStatus::Running,
            generation,
            sensor_clock_us,
            sensor_clock_us,
        )
    }

    pub fn observe(&mut self, batch: &NativeBatch) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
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
        active.end_sensor_time_us = active.end_sensor_time_us.max(batch.sensor_clock_us);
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
    let supported = 1..=native_stream_types::MAX_NATIVE_PREVIEW_EDGE;
    if supported.contains(&primary) {
        primary
    } else if supported.contains(&fallback) {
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
        match profile.place_pixel(&mut mask, ordinal, candidate.x, candidate.y) {
            Ok(()) => {}
            Err(PixelMaskProfileError::EntryBeyondMask { .. }) => break,
            Err(error) => {
                panic!("validated pixel-mask profile rejects a detected candidate: {error}")
            }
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

fn classify_libusb_error(debug_name: &str) -> CameraOpenErrorKind {
    match debug_name {
        "Access" => CameraOpenErrorKind::PermissionDenied,
        "Busy" => CameraOpenErrorKind::Busy,
        "NoDevice" | "NotFound" => CameraOpenErrorKind::Unavailable,
        _ => CameraOpenErrorKind::Communication,
    }
}

fn classify_usb_error(error: &neuromorphic_drivers::usb::Error) -> CameraOpenErrorKind {
    use neuromorphic_drivers::usb::Error as UsbError;
    match error {
        UsbError::Device | UsbError::Serial(_) | UsbError::BusNumberAndAddressNotFound { .. } => {
            CameraOpenErrorKind::Unavailable
        }
        UsbError::Busy => CameraOpenErrorKind::Busy,
        UsbError::BusNumberAndAddressUnsupportedDevice { .. }
        | UsbError::BusNumberAndAddressUnexpectedIds { .. } => CameraOpenErrorKind::Unsupported,
        UsbError::Rusb(error) | UsbError::BusNumberAndAddressAccessError { error, .. } => {
            classify_libusb_error(&format!("{error:?}"))
        }
        _ => CameraOpenErrorKind::Communication,
    }
}

pub use neuromorphic_drivers::devices::prophesee_evk4::{
    Biases as NativeSensorBiases, Clock as NativeSensorClock, RateLimiter as NativeRateLimiter,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NativeConfigurationValidationError {
    #[error("EVK4 y_mask selects rows beyond its 720-pixel geometry")]
    YMaskBeyondGeometry,
    #[error(
        "pixel mask entry {offset} encodes one-based sensor index {code}, above the EVK4 geometry"
    )]
    PixelMaskBeyondGeometry { offset: usize, code: u32 },
    #[error("application rate-limiter period must be 1..=200 microseconds")]
    RateLimiterPeriod,
    #[error("rate-limiter event count exceeds the 22-bit EVK4 register")]
    RateLimiterEventCount,
    #[error("EVK4 external trigger, clock and event-rate control require reopen")]
    RequiresReopen,
    #[error("EVK4 BiasPr is unqualified for this sensor and is not user-writable")]
    BiasPrNotWritable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeSensorConfiguration {
    pub biases: NativeSensorBiases,
    pub x_mask: [u64; 20],
    pub y_mask: [u64; 12],
    pub pixel_mask: [u64; 21],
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

    fn validate(&self) -> Result<(), NativeConfigurationValidationError> {
        if self.y_mask[11] >> 16 != 0 {
            return Err(NativeConfigurationValidationError::YMaskBeyondGeometry);
        }
        let mask_profile = EVK4_PIXEL_MASK_PROFILE;
        let pixels = u64::from(mask_profile.sensor_width) * u64::from(mask_profile.sensor_height);
        for offset in 0..mask_profile.maximum_entries {
            let code = mask_profile
                .read_entry(&self.pixel_mask, offset)
                .unwrap_or_default();
            if code > pixels {
                return Err(
                    NativeConfigurationValidationError::PixelMaskBeyondGeometry {
                        offset,
                        code: code.min(u64::from(u32::MAX)) as u32,
                    },
                );
            }
        }
        if let Some(rate_limiter) = &self.rate_limiter {
            if !(1..=200).contains(&rate_limiter.reference_period_us) {
                return Err(NativeConfigurationValidationError::RateLimiterPeriod);
            }
            if rate_limiter.maximum_events_per_period > ((1 << 22) - 1) {
                return Err(NativeConfigurationValidationError::RateLimiterEventCount);
            }
        }
        Ok(())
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
        if self.biases.pr != previous.biases.pr {
            return Err(NativeConfigurationValidationError::BiasPrNotWritable);
        }
        self.validate()
    }

    pub(crate) fn to_driver_configuration(
        &self,
    ) -> Result<prophesee_evk4::Configuration, NativeConfigurationValidationError> {
        self.validate()?;
        Ok(prophesee_evk4::Configuration {
            biases: self.biases.clone(),
            x_mask: self.x_mask,
            y_mask: self.y_mask,
            pixel_mask: self.pixel_mask,
            mask_intersection_only: self.mask_intersection_only,
            enable_external_trigger: self.enable_external_trigger,
            clock: self.clock.clone(),
            rate_limiter: self.rate_limiter.clone(),
            enable_output: self.enable_output,
        })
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
    configuration: NativeSensorConfiguration,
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
    fn submit(
        &self,
        ticket: NativeConfigurationTicket,
        configuration: &NativeSensorConfiguration,
    ) -> Result<(), NativeConfigurationError> {
        if ticket.session_generation == 0 || ticket.request_id == 0 {
            return Err(NativeConfigurationError::ZeroTicketIdentifier);
        }
        match self.sender.try_send(NativeConfigurationCommand {
            ticket,
            configuration: configuration.clone(),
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
    pub decoded_batch_high_water_batches: u64,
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

impl TransportTelemetryRecorder {
    fn lock(&self) -> MutexGuard<'_, NativeTransportTelemetry> {
        self.telemetry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn snapshot(&self) -> NativeTransportTelemetry {
        *self.lock()
    }

    fn observe_received(&self, bytes: usize, backlog_blocks: u64, oldest_block_age: Duration) {
        let mut telemetry = self.lock();
        telemetry.raw_bytes_received = telemetry
            .raw_bytes_received
            .saturating_add(byte_count(bytes));
        telemetry.raw_blocks_received = telemetry.raw_blocks_received.saturating_add(1);
        telemetry.backlog_high_water_blocks =
            telemetry.backlog_high_water_blocks.max(backlog_blocks);
        telemetry.oldest_queued_block_age_high_water_us = telemetry
            .oldest_queued_block_age_high_water_us
            .max(microseconds(oldest_block_age));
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

    fn observe_dropped_batches(&self, batches: usize, events: usize) {
        let mut telemetry = self.lock();
        telemetry.decoded_batches_dropped = telemetry
            .decoded_batches_dropped
            .saturating_add(element_count(batches));
        telemetry.decoded_events_dropped = telemetry
            .decoded_events_dropped
            .saturating_add(element_count(events));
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

struct RawSinkBoundary {
    installed: RwLock<Option<Arc<dyn NativeRawBlockSink>>>,
    failure: Mutex<Option<NativeRawAdmissionFailure>>,
    telemetry: Mutex<NativeRawSinkTelemetry>,
    receipts: RawSinkReceiptIssuer,
}

impl RawSinkBoundary {
    fn new(receipts: RawSinkReceiptIssuer) -> Self {
        Self {
            installed: RwLock::new(None),
            failure: Mutex::new(None),
            telemetry: Mutex::new(NativeRawSinkTelemetry::default()),
            receipts,
        }
    }

    fn install(&self, sink: Arc<dyn NativeRawBlockSink>) -> Result<(), NativeRawSinkError> {
        let mut installed = self
            .installed
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if installed.is_some() {
            return Err(NativeRawSinkError::AlreadyInstalled);
        }
        *installed = Some(sink);
        *self
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .telemetry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = NativeRawSinkTelemetry::default();
        Ok(())
    }

    fn remove(&self) -> Option<Arc<dyn NativeRawBlockSink>> {
        self.installed
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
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

    fn admit(&self, received_at: Instant, bytes: &[u8]) {
        let installed = self
            .installed
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(sink) = installed.as_ref() else {
            return;
        };
        let Some(receipt) = self.receipts.receipt_at(received_at) else {
            self.record_failure(NativeRawAdmissionFailure::failure(
                "host receipt UNIX anchor is unavailable: system clock precedes the UNIX epoch",
            ));
            return;
        };
        match sink.try_admit_block(receipt, bytes) {
            Ok(()) => {
                let mut telemetry = self
                    .telemetry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                telemetry.raw_blocks_admitted = telemetry.raw_blocks_admitted.saturating_add(1);
                telemetry.raw_bytes_admitted = telemetry
                    .raw_bytes_admitted
                    .saturating_add(byte_count(bytes.len()));
            }
            Err(failure) => self.record_failure(failure),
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

struct DecodedBatchWait<'a> {
    recorder: &'a TransportTelemetryRecorder,
    parked_at: Option<Instant>,
}

impl<'a> DecodedBatchWait<'a> {
    fn new(recorder: &'a TransportTelemetryRecorder) -> Self {
        Self {
            recorder,
            parked_at: None,
        }
    }

    fn park(&mut self) {
        self.parked_at.get_or_insert_with(Instant::now);
    }
}

impl Drop for DecodedBatchWait<'_> {
    fn drop(&mut self) {
        if let Some(parked_at) = self.parked_at {
            self.recorder
                .observe_decoded_batch_wait(parked_at.elapsed());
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
    #[error("{0}")]
    Configuration(#[from] NativeConfigurationError),
}

impl NativeAcquisitionError {
    pub fn category(&self) -> &'static str {
        match self {
            Self::Driver { .. } | Self::TransportOverflow => "camera_read",
            Self::PacketExceedsDriverBuffer { .. }
            | Self::PacketUnaligned { .. }
            | Self::ConversionExceededBatchLimit => "camera_decode",
            Self::Configuration(_) => "camera_configuration",
        }
    }
}

#[derive(Debug)]
pub enum NativeCameraRead {
    Wake,
    Batch(Arc<NativeBatch>),
    Finished,
}

struct BatchQueueState {
    batches: VecDeque<Arc<NativeBatch>>,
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
}

impl BatchQueue {
    #[cfg(test)]
    fn new() -> Self {
        Self::with_telemetry(Arc::new(TransportTelemetryRecorder::default()))
    }

    fn with_telemetry(telemetry: Arc<TransportTelemetryRecorder>) -> Self {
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

    fn push(&self, batch: Arc<NativeBatch>) -> bool {
        let mut state = self.lock_state();
        if state.cancelled || state.finished {
            return false;
        }
        let mut dropped_batches = 0;
        let mut dropped_events = 0;
        let mut dropped = Vec::new();
        while state.batches.len() >= MAX_QUEUED_BATCHES {
            let Some(oldest) = state.batches.pop_front() else {
                break;
            };
            dropped_batches += 1;
            dropped_events += oldest.events.len();
            dropped.push(oldest);
        }
        state.batches.push_back(batch);
        let depth = state.batches.len();
        drop(state);
        drop(dropped);
        self.telemetry
            .observe_dropped_batches(dropped_batches, dropped_events);
        self.telemetry.observe_decoded_batch_depth(depth);
        self.batch_available.notify_one();
        true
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
        let mut wait = DecodedBatchWait::new(self.telemetry.as_ref());
        let mut state = self.lock_state();
        loop {
            if state.wake_pending {
                state.wake_pending = false;
                return Ok(NativeCameraRead::Wake);
            }
            if let Some(batch) = state.batches.pop_front() {
                return Ok(NativeCameraRead::Batch(batch));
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
    configuration_sender: NativeConfigurationQueueSender,
    configuration_submissions: Receiver<NativeConfigurationTicket>,
    configuration_generation: Option<u64>,
    last_configuration_request_id: u64,
    configuration_call: NativeConfigurationCall,
    configuration_timeout: Duration,
    accepted_sensor_configuration: Option<NativeSensorConfiguration>,
    recording_requires_reopen: bool,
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
        self.accepted_sensor_configuration.clone()
    }

    pub fn recording_requires_reopen(&self) -> bool {
        self.recording_requires_reopen
    }

    pub fn configuration_call(&self) -> NativeConfigurationCall {
        self.configuration_call
    }

    pub fn configuration_call_deadline(&self) -> Option<Instant> {
        match self.configuration_call {
            NativeConfigurationCall::Awaiting { deadline, .. } => Some(deadline),
            _ => None,
        }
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
        if !self.capabilities.configuration.live_update {
            return Err(NativeConfigurationError::UnsupportedModel);
        }
        if ticket.session_generation == 0 || ticket.request_id == 0 {
            return Err(NativeConfigurationError::ZeroTicketIdentifier);
        }
        if self.queue.is_closed() {
            return Err(NativeConfigurationError::AcquisitionClosed);
        }
        if let Some(generation) = self.configuration_generation
            && generation != ticket.session_generation
        {
            return Err(NativeConfigurationError::StaleSessionGeneration);
        }
        if ticket.request_id <= self.last_configuration_request_id {
            return Err(NativeConfigurationError::StaleRequestId);
        }
        if matches!(
            self.configuration_call,
            NativeConfigurationCall::Awaiting { .. }
        ) {
            return Err(NativeConfigurationError::CallOutstanding);
        }
        let previous = self
            .accepted_sensor_configuration
            .as_ref()
            .ok_or(NativeConfigurationError::InitialConfigurationUnavailable)?;
        configuration.validate_live_update_from(previous)?;
        self.configuration_sender.submit(ticket, configuration)?;
        self.configuration_generation = Some(ticket.session_generation);
        self.last_configuration_request_id = ticket.request_id;
        self.configuration_call = NativeConfigurationCall::Awaiting {
            ticket,
            deadline: now + self.configuration_timeout,
        };
        self.accepted_sensor_configuration = Some(configuration.clone());
        self.recording_requires_reopen = true;
        self.cancel.wake();
        Ok(())
    }

    pub fn expire_configuration_call(
        &mut self,
        now: Instant,
    ) -> Option<NativeConfigurationSubmission> {
        let NativeConfigurationCall::Awaiting { ticket, deadline } = self.configuration_call else {
            return None;
        };
        if now < deadline {
            return None;
        }
        self.configuration_call = NativeConfigurationCall::Failed { ticket };
        Some(NativeConfigurationSubmission {
            ticket,
            status: NativeConfigurationCallStatus::NotificationLost,
        })
    }

    pub fn try_next_configuration_submission(
        &mut self,
    ) -> Result<Option<NativeConfigurationSubmission>, NativeConfigurationError> {
        match self.configuration_submissions.try_recv() {
            Ok(ticket)
                if matches!(
                    self.configuration_call,
                    NativeConfigurationCall::Awaiting {
                        ticket: pending,
                        ..
                    } if pending == ticket
                ) =>
            {
                self.configuration_call = NativeConfigurationCall::Returned { ticket };
                Ok(Some(NativeConfigurationSubmission {
                    ticket,
                    status: NativeConfigurationCallStatus::DriverCallReturned,
                }))
            }
            Ok(ticket) => Ok(Some(NativeConfigurationSubmission {
                ticket,
                status: NativeConfigurationCallStatus::DriverCallReturned,
            })),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                Err(NativeConfigurationError::SubmissionNotificationsClosed)
            }
        }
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
        self.raw_sink.install(sink)
    }

    pub fn remove_raw_block_sink(&self) -> Option<Arc<dyn NativeRawBlockSink>> {
        self.raw_sink.remove()
    }

    pub fn raw_admission_failure(&self) -> Option<NativeRawAdmissionFailure> {
        self.raw_sink.failure()
    }

    pub fn raw_sink_telemetry(&self) -> NativeRawSinkTelemetry {
        self.raw_sink.telemetry()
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
        let queue = Arc::new(BatchQueue::with_telemetry(Arc::clone(&telemetry)));
        let raw_sink = Arc::new(RawSinkBoundary::new(RawSinkReceiptIssuer::capture()));
        let cancel = CameraCancelHandle {
            queue: queue.clone(),
        };
        let (configuration_sender, configuration_receiver) = native_configuration_queue();
        let (submission_sender, configuration_submissions) = mpsc::channel();
        let reader_queue = queue.clone();
        let reader_raw_sink = Arc::clone(&raw_sink);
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
            configuration_sender,
            configuration_submissions,
            configuration_generation: None,
            last_configuration_request_id: 1,
            configuration_call: NativeConfigurationCall::Idle,
            configuration_timeout: CONFIGURATION_COMPLETION_TIMEOUT,
            accepted_sensor_configuration: initial_configuration,
            recording_requires_reopen: false,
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

fn run_acquisition(
    runtime: Box<dyn CameraRuntime>,
    decoder: Box<dyn CameraDecoder>,
    flag: CameraFlag,
    queue: Arc<BatchQueue>,
    configuration_receiver: NativeConfigurationQueueReceiver,
    submission_sender: mpsc::Sender<NativeConfigurationTicket>,
    raw_sink: Arc<RawSinkBoundary>,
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
) -> Result<(), NativeConfigurationError> {
    loop {
        let command = match receiver.receiver.try_recv() {
            Ok(command) => command,
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return Ok(()),
        };
        runtime.update_configuration(command.configuration)?;
        publish_configuration_submission(submission_sender, command.ticket, queue)?;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockIngest {
    Delivered,
    Empty,
    Interrupted,
}

fn admit_driver_block(
    decoder: &mut dyn CameraDecoder,
    bytes: &[u8],
    received_at: Instant,
    health: Option<NativeDriverHealth>,
    backlog_blocks: u64,
    oldest_block_age: Duration,
    telemetry: &TransportTelemetryRecorder,
    raw_sink: &RawSinkBoundary,
) -> Result<Option<NativeBatch>, NativeAcquisitionError> {
    telemetry.observe_received(bytes.len(), backlog_blocks, oldest_block_age);
    telemetry.observe_admitted(bytes.len());
    raw_sink.admit(received_at, bytes);
    decoder.decode(bytes, received_at, health)
}

fn deliver_decoded_block(
    queue: &BatchQueue,
    raw_bytes: usize,
    decoded: Option<NativeBatch>,
) -> BlockIngest {
    match decoded {
        Some(batch) => {
            if !queue.push(Arc::new(batch)) {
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

fn acquisition_loop(
    runtime: &dyn CameraRuntime,
    decoder: &mut dyn CameraDecoder,
    flag: &CameraFlag,
    queue: &BatchQueue,
    configuration_receiver: &NativeConfigurationQueueReceiver,
    submission_sender: &mpsc::Sender<NativeConfigurationTicket>,
    raw_sink: &RawSinkBoundary,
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
        service_configuration_commands(runtime, configuration_receiver, submission_sender, queue)?;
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
        let admitted = admit_driver_block(
            decoder,
            buffer.slice,
            received_at,
            health,
            backlog_blocks,
            oldest_block_age,
            telemetry.as_ref(),
            raw_sink,
        );
        drop(buffer);
        if deliver_decoded_block(queue, raw_bytes, admitted?) == BlockIngest::Interrupted {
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
            classify_libusb_error("Access"),
            CameraOpenErrorKind::PermissionDenied
        );
        assert_eq!(
            classify_libusb_error("NoDevice"),
            CameraOpenErrorKind::Unavailable
        );
        assert_eq!(
            classify_libusb_error("Io"),
            CameraOpenErrorKind::Communication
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
    fn evt3_packet_limits_fit_the_shared_batch_contract() {
        assert_eq!(EVT3_MAXIMUM_EVENTS_PER_BLOCK, 196_608);
        assert_eq!(EVT3_MAXIMUM_TRIGGERS_PER_BLOCK, 16_384);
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
        let NativeCameraRead::Batch(received) = queue.next_batch().unwrap() else {
            panic!("expected the queued batch");
        };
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
            NativeCameraRead::Batch(_)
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
                let NativeCameraRead::Batch(received) = queue.next_batch().unwrap() else {
                    panic!("terminal state discarded the accepted sensor batch");
                };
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
            NativeCameraRead::Batch(_)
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
        let NativeCameraRead::Batch(received) = queue.next_batch().unwrap() else {
            panic!("expected the queued batch");
        };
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
            configuration_sender,
            configuration_submissions,
            configuration_generation: None,
            last_configuration_request_id: 1,
            configuration_call: NativeConfigurationCall::Idle,
            configuration_timeout: CONFIGURATION_COMPLETION_TIMEOUT,
            accepted_sensor_configuration: Some(NativeSensorConfiguration::evk4_default()),
            recording_requires_reopen: false,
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
        assert_eq!(camera.configuration_call, NativeConfigurationCall::Idle);
        assert!(matches!(
            configuration_receiver.receiver.try_recv(),
            Err(TryRecvError::Empty)
        ));

        let mut valid = camera.initial_sensor_configuration().unwrap();
        valid.biases.fo = valid.biases.fo.saturating_add(1);
        camera.submit_sensor_configuration(ticket, &valid).unwrap();
        assert!(matches!(
            camera.configuration_call,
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
        camera.configuration_call = NativeConfigurationCall::Awaiting {
            ticket: pending,
            deadline: Instant::now() + CONFIGURATION_COMPLETION_TIMEOUT,
        };
        let stale = NativeConfigurationTicket {
            session_generation: 72,
            request_id: 2,
        };

        completion_sender.send(stale).unwrap();
        let stale_result = camera.try_next_configuration_submission().unwrap().unwrap();
        assert_eq!(stale_result.ticket, stale);
        assert!(matches!(
            camera.configuration_call,
            NativeConfigurationCall::Awaiting { ticket, .. } if ticket == pending
        ));

        completion_sender.send(pending).unwrap();
        let completed = camera.try_next_configuration_submission().unwrap().unwrap();
        assert_eq!(completed.ticket, pending);
        assert_eq!(
            camera.configuration_call,
            NativeConfigurationCall::Returned { ticket: pending }
        );

        completion_sender.send(pending).unwrap();
        let duplicate = camera.try_next_configuration_submission().unwrap().unwrap();
        assert_eq!(duplicate.ticket, pending);
        assert_eq!(
            camera.configuration_call,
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
            Err(NativeConfigurationValidationError::BiasPrNotWritable)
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
    fn raw_admission_failure_variants_keep_kind_and_message() {
        let overflow = NativeRawAdmissionFailure::overflow("raw block pool exhausted");
        assert!(matches!(
            overflow,
            NativeRawAdmissionFailure::Overflow { .. }
        ));
        assert_eq!(overflow.kind(), NativeRawAdmissionFailureKind::Overflow);
        assert_eq!(overflow.message(), "raw block pool exhausted");
        assert_eq!(overflow.to_string(), "raw block pool exhausted");

        let failure = NativeRawAdmissionFailure::failure("writer closed");
        assert!(matches!(failure, NativeRawAdmissionFailure::Failure { .. }));
        assert_eq!(failure.kind(), NativeRawAdmissionFailureKind::Failure);
        assert_eq!(failure.message(), "writer closed");
        assert_eq!(failure.to_string(), "writer closed");
    }

    #[test]
    fn hot_pixel_geometry_errors_keep_variant_identity() {
        let error = match HotPixelDetector::new(hot_pixel_profile(0, 720)) {
            Ok(_) => panic!("zero-width geometry is rejected"),
            Err(error) => error,
        };
        assert_eq!(
            error,
            HotPixelGeometryError::OutsideSensorBounds {
                width: 0,
                height: 720,
            }
        );
        assert_eq!(
            error.to_string(),
            "hot-pixel baseline geometry 0x720 is outside the supported sensor bounds"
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
    fn lost_configuration_completion_expires_to_failed_and_allows_a_new_call() {
        let (mut camera, receiver, _sender) = configuration_test_camera();
        let start = Instant::now();
        let ticket = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        };
        let mut configuration = camera.initial_sensor_configuration().unwrap();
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
            camera.configuration_call,
            NativeConfigurationCall::Failed { ticket }
        );
        assert!(camera.recording_requires_reopen());

        let retry = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 3,
        };
        let mut retry_configuration = configuration;
        retry_configuration.biases.fo = retry_configuration.biases.fo.saturating_add(1);
        camera
            .submit_sensor_configuration_at(retry, &retry_configuration, start)
            .unwrap();
        receiver
            .receiver
            .try_recv()
            .expect("queued retry configuration");
        assert!(matches!(
            camera.configuration_call,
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
        let mut configuration = camera.initial_sensor_configuration().unwrap();
        configuration.biases.fo = configuration.biases.fo.saturating_add(1);
        let ticket = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        };
        camera
            .submit_sensor_configuration(ticket, &configuration)
            .unwrap();
        assert!(camera.recording_requires_reopen());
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
            camera.configuration_call,
            NativeConfigurationCall::Returned { ticket }
        );
        assert!(camera.recording_requires_reopen());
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
    const STORM_EVENTS_PER_SECOND: f64 = 30_000_000.0;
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

    fn sparse_evt3_storm_block() -> Vec<u8> {
        let mut encoder = Evt3StormEncoder::new();
        let mut row = 0_u16;
        'fill: loop {
            if !encoder.push(row % STORM_HEIGHT) {
                break;
            }
            for x in 0..STORM_WIDTH {
                if !encoder.push(0x2800 | x) {
                    break 'fill;
                }
            }
            if !encoder.advance_time(90) {
                break;
            }
            row = row.wrapping_add(1);
        }
        encode_words(&encoder.words)
    }

    struct Evt3DecodeMeasurement {
        blocks: u64,
        raw_bytes: u64,
        events: u64,
        convert: Duration,
        elapsed: Duration,
    }

    impl Evt3DecodeMeasurement {
        fn decode_time(&self) -> Duration {
            self.convert
        }

        fn events_per_second(&self) -> f64 {
            self.events as f64 / self.decode_time().as_secs_f64()
        }

        fn raw_mib_per_second(&self) -> f64 {
            self.raw_bytes as f64 / self.decode_time().as_secs_f64() / (1024.0 * 1024.0)
        }

        fn bytes_per_event(&self) -> f64 {
            self.raw_bytes as f64 / self.events as f64
        }
    }

    fn measure_evt3_decode(
        block: &[u8],
        minimum_duration: Duration,
        maximum_blocks: u64,
    ) -> Evt3DecodeMeasurement {
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let mut events = 0_u64;
        let mut convert = Duration::ZERO;
        let mut blocks = 0_u64;
        let started = Instant::now();
        while blocks < maximum_blocks && (blocks < 8 || started.elapsed() < minimum_duration) {
            let convert_started = Instant::now();
            let decoded = decoder
                .decode(block, Instant::now(), None)
                .unwrap()
                .map_or(0, |batch| batch.events.len());
            convert += convert_started.elapsed();
            events += decoded as u64;
            blocks += 1;
        }
        Evt3DecodeMeasurement {
            blocks,
            raw_bytes: blocks * block.len() as u64,
            events,
            convert,
            elapsed: started.elapsed(),
        }
    }

    struct Evt3PipelineMeasurement {
        blocks: u64,
        raw_bytes: u64,
        consumed_events: u64,
        elapsed: Duration,
        telemetry: NativeTransportTelemetry,
    }

    impl Evt3PipelineMeasurement {
        fn events_per_second(&self) -> f64 {
            self.consumed_events as f64 / self.elapsed.as_secs_f64()
        }

        fn raw_mib_per_second(&self) -> f64 {
            self.raw_bytes as f64 / self.elapsed.as_secs_f64() / (1024.0 * 1024.0)
        }
    }

    fn measure_evt3_pipeline(
        block: &[u8],
        minimum_duration: Duration,
        maximum_blocks: u64,
    ) -> Evt3PipelineMeasurement {
        let queue = Arc::new(BatchQueue::new());
        let telemetry = queue.telemetry();
        let consumer_queue = Arc::clone(&queue);
        let consumer = thread::spawn(move || {
            let mut events = 0_u64;
            loop {
                match consumer_queue.next_batch() {
                    Ok(NativeCameraRead::Batch(batch)) => events += batch.events.len() as u64,
                    Ok(NativeCameraRead::Wake) => {}
                    Ok(NativeCameraRead::Finished) | Err(_) => break,
                }
            }
            events
        });
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let mut blocks = 0_u64;
        let started = Instant::now();
        while blocks < maximum_blocks && (blocks < 8 || started.elapsed() < minimum_duration) {
            let decoded = admit_driver_block(
                &mut decoder,
                block,
                Instant::now(),
                None,
                0,
                Duration::ZERO,
                telemetry.as_ref(),
                &no_raw_sink(),
            )
            .expect("synthetic storm block is valid EVT3");
            assert_eq!(
                deliver_decoded_block(&queue, block.len(), decoded),
                BlockIngest::Delivered
            );
            blocks += 1;
        }
        let elapsed = started.elapsed();
        queue.finish(None);
        let consumed_events = consumer.join().expect("pipeline consumer completes");
        Evt3PipelineMeasurement {
            blocks,
            raw_bytes: blocks * block.len() as u64,
            consumed_events,
            elapsed,
            telemetry: telemetry.snapshot(),
        }
    }

    fn evt3_storm_report(
        dense: &Evt3DecodeMeasurement,
        sparse: &Evt3DecodeMeasurement,
        pipeline: &Evt3PipelineMeasurement,
    ) -> String {
        let budget = NATIVE_TRANSPORT_BUDGET;
        let profile = if cfg!(debug_assertions) {
            "dev"
        } else {
            "release"
        };
        let dense_cpu_fraction =
            STORM_EVENTS_PER_SECOND * dense.decode_time().as_secs_f64() / dense.events as f64;
        let sparse_cpu_fraction =
            STORM_EVENTS_PER_SECOND * sparse.decode_time().as_secs_f64() / sparse.events as f64;
        let cpu_fraction = dense_cpu_fraction.max(sparse_cpu_fraction);
        let storm_raw_bytes_per_second =
            STORM_EVENTS_PER_SECOND * dense.bytes_per_event().max(sparse.bytes_per_event());
        let ring_headroom_seconds = budget.transport_bytes() as f64 / storm_raw_bytes_per_second;
        let limiting_stage = if cpu_fraction >= 1.0 {
            "decode"
        } else {
            "raw_ring"
        };
        format!(
            "EVT3_STORM_DECODE profile={profile} scenario=dense blocks={} raw_bytes={} events={} bytes_per_event={:.4} wall_ms={:.3} convert_ms={:.3} raw_mib_per_second={:.3} events_per_second={:.0}\n\
             EVT3_STORM_DECODE profile={profile} scenario=sparse blocks={} raw_bytes={} events={} bytes_per_event={:.4} wall_ms={:.3} convert_ms={:.3} raw_mib_per_second={:.3} events_per_second={:.0}\n\
             EVT3_STORM_PIPELINE profile={profile} blocks={} raw_bytes={} consumed_events={} elapsed_ms={:.3} raw_mib_per_second={:.3} events_per_second={:.0} raw_bytes_received={} raw_bytes_written={} decoded_batch_wait_total_us={} decoded_batch_wait_high_water_us={} decoded_batches_dropped={} decoded_events_dropped={} decoded_batch_high_water_batches={}\n\
             EVT3_STORM_VERDICT profile={profile} storm_events_per_second={:.0} dense_cpu_fraction={:.4} sparse_cpu_fraction={:.4} decode_headroom_factor={:.3} storm_raw_mib_per_second={:.3} ring_bytes={} ring_slots={} ring_headroom_seconds={:.3} limiting_stage={}",
            dense.blocks,
            dense.raw_bytes,
            dense.events,
            dense.bytes_per_event(),
            dense.elapsed.as_secs_f64() * 1000.0,
            dense.convert.as_secs_f64() * 1000.0,
            dense.raw_mib_per_second(),
            dense.events_per_second(),
            sparse.blocks,
            sparse.raw_bytes,
            sparse.events,
            sparse.bytes_per_event(),
            sparse.elapsed.as_secs_f64() * 1000.0,
            sparse.convert.as_secs_f64() * 1000.0,
            sparse.raw_mib_per_second(),
            sparse.events_per_second(),
            pipeline.blocks,
            pipeline.raw_bytes,
            pipeline.consumed_events,
            pipeline.elapsed.as_secs_f64() * 1000.0,
            pipeline.raw_mib_per_second(),
            pipeline.events_per_second(),
            pipeline.telemetry.raw_bytes_received,
            pipeline.telemetry.raw_bytes_written,
            pipeline.telemetry.decoded_batch_wait_total_us,
            pipeline.telemetry.decoded_batch_wait_high_water_us,
            pipeline.telemetry.decoded_batches_dropped,
            pipeline.telemetry.decoded_events_dropped,
            pipeline.telemetry.decoded_batch_high_water_batches,
            STORM_EVENTS_PER_SECOND,
            dense_cpu_fraction,
            sparse_cpu_fraction,
            1.0 / cpu_fraction,
            storm_raw_bytes_per_second / (1024.0 * 1024.0),
            budget.transport_bytes(),
            budget.ring_slots,
            ring_headroom_seconds,
            limiting_stage,
        )
    }

    fn publish_evt3_storm_report(report: &str) {
        for line in report.lines() {
            println!("{line}");
        }
        if let Some(path) = std::env::var_os("PROPHESEE_TRANSPORT_BENCH_REPORT") {
            let path = std::path::PathBuf::from(path);
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&path, report).expect("write the EVT3 storm benchmark report");
        }
    }

    #[test]
    fn transport_telemetry_accounts_received_admitted_and_written_raw_bytes() {
        let queue = BatchQueue::new();
        let telemetry = queue.telemetry();
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let block = dense_evt3_storm_block();
        let backlog_blocks = 7;
        let oldest_block_age = Duration::from_millis(3);
        let decoded = admit_driver_block(
            &mut decoder,
            &block,
            Instant::now(),
            None,
            backlog_blocks,
            oldest_block_age,
            telemetry.as_ref(),
            &no_raw_sink(),
        )
        .expect("dense synthetic block is valid EVT3")
        .expect("dense synthetic block contains events");
        let decoded_events = decoded.events.len() as u64;
        assert_eq!(
            deliver_decoded_block(&queue, block.len(), Some(decoded)),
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
        let NativeCameraRead::Batch(batch) = queue.next_batch().unwrap() else {
            panic!("the delivered block must reach the consumer");
        };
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
                0,
                Duration::ZERO,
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
            0,
            Duration::ZERO,
            telemetry.as_ref(),
            &boundary,
        )
        .unwrap()
        .expect("the first block decodes events and triggers");
        let second = admit_driver_block(
            &mut decoder,
            &second_block,
            origin + Duration::from_millis(4),
            None,
            0,
            Duration::ZERO,
            telemetry.as_ref(),
            &boundary,
        )
        .unwrap()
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
                0,
                Duration::ZERO,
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
            0,
            Duration::ZERO,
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
            let decoded = admit_driver_block(
                &mut decoder,
                block,
                Instant::now(),
                None,
                0,
                Duration::ZERO,
                telemetry.as_ref(),
                &boundary,
            )
            .unwrap()
            .expect("decode continues without a UNIX anchor");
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
                deliver_decoded_block(&camera.queue, block.len(), Some(decoded)),
                BlockIngest::Delivered
            );
            let NativeCameraRead::Batch(batch) = camera.queue.next_batch().unwrap() else {
                panic!("the decoded batch must reach the consumer without a UNIX anchor");
            };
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
            0,
            Duration::ZERO,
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
            0,
            Duration::ZERO,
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
            0,
            Duration::ZERO,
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
            0,
            Duration::ZERO,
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
            let decoded = admit_driver_block(
                &mut decoder,
                block,
                Instant::now(),
                None,
                0,
                Duration::ZERO,
                telemetry.as_ref(),
                &boundary,
            )
            .unwrap()
            .expect("decode continues after raw admission failure");
            assert_eq!(camera.raw_admission_failure(), Some(first_failure.clone()));
            assert_eq!(
                deliver_decoded_block(&camera.queue, block.len(), Some(decoded)),
                BlockIngest::Delivered
            );
            let NativeCameraRead::Batch(batch) = camera.queue.next_batch().unwrap() else {
                panic!("the decoded batch must reach the consumer");
            };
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
                    0,
                    Duration::ZERO,
                    &telemetry,
                    boundary,
                )
                .unwrap()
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
        let queue = Arc::new(BatchQueue::new());
        let telemetry = queue.telemetry();
        let consumer_queue = Arc::clone(&queue);
        let consumer = thread::spawn(move || consumer_queue.next_batch());
        queue.wait_for_consumer();
        thread::sleep(Duration::from_millis(25));
        assert!(queue.push(empty_batch()));
        let NativeCameraRead::Batch(_) = consumer.join().unwrap().unwrap() else {
            panic!("the consumer must receive the queued batch");
        };
        let waited = telemetry.snapshot();
        assert!(waited.decoded_batch_wait_high_water_us >= 5_000);
        assert!(waited.decoded_batch_wait_total_us >= waited.decoded_batch_wait_high_water_us);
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
        let NativeCameraRead::Batch(batch) = queue.next_batch().unwrap() else {
            panic!("the newest admitted batch must remain queued");
        };
        assert_eq!(batch.sensor_clock_us, 63);
        assert_eq!(batch.events.len(), 1);
        assert_eq!(batch.events[0].t_us, 63);
        assert_eq!(batch.events[0].x, 63);
        assert_eq!(batch.events[0].y, 719);
    }

    #[test]
    fn slow_consumer_preserves_raw_blocks_while_decoded_batches_coalesce() {
        let queue = Arc::new(BatchQueue::new());
        let telemetry = queue.telemetry();
        let boundary = RawSinkBoundary::new(RawSinkReceiptIssuer::capture());
        let sink = Arc::new(CapturingRawSink::default());
        boundary.install(sink.clone()).unwrap();
        let mut decoder = Evt3Decoder::new(STORM_WIDTH, STORM_HEIGHT, DRIVER_BUFFER_BYTES);
        let block = raw_sink_test_block(5, 9, 17, 18);
        for _ in 0..64 {
            let decoded = admit_driver_block(
                &mut decoder,
                &block,
                Instant::now(),
                None,
                0,
                Duration::ZERO,
                telemetry.as_ref(),
                &boundary,
            )
            .unwrap();
            assert_eq!(
                deliver_decoded_block(&queue, block.len(), decoded),
                BlockIngest::Delivered
            );
        }
        assert_eq!(sink.captured().len(), 64);
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.raw_blocks_received, 64);
        assert_eq!(snapshot.raw_blocks_admitted, 64);
        assert_eq!(snapshot.raw_blocks_written, 64);
        assert_eq!(snapshot.decoded_batches_dropped, 63);
        assert_eq!(snapshot.decoded_batch_high_water_batches, 1);
        let NativeCameraRead::Batch(batch) = queue.next_batch().unwrap() else {
            panic!("the newest decoded batch must remain queued");
        };
        assert_eq!(batch.events.len(), 2);
        assert_eq!(batch.triggers.len(), 0);
    }

    #[test]
    fn evt3_event_storm_benchmark_separates_decode_and_raw_ring_limits() {
        let dense_block = dense_evt3_storm_block();
        let sparse_block = sparse_evt3_storm_block();
        assert_eq!(dense_block.len(), DRIVER_BUFFER_BYTES);
        assert_eq!(sparse_block.len(), DRIVER_BUFFER_BYTES);
        let dense = measure_evt3_decode(&dense_block, Duration::from_millis(150), 64);
        let sparse = measure_evt3_decode(&sparse_block, Duration::from_millis(150), 512);
        let pipeline = measure_evt3_pipeline(&dense_block, Duration::from_millis(150), 32);
        assert!(dense.events > sparse.events);
        assert!(dense.blocks >= 8 && sparse.blocks >= 8 && pipeline.blocks >= 8);
        assert!(pipeline.consumed_events > 0);
        assert_eq!(pipeline.telemetry.raw_blocks_received, pipeline.blocks);
        assert_eq!(pipeline.telemetry.raw_blocks_written, pipeline.blocks);
        assert_eq!(pipeline.telemetry.raw_bytes_received, pipeline.raw_bytes);
        assert_eq!(pipeline.telemetry.raw_bytes_written, pipeline.raw_bytes);
        assert_eq!(pipeline.telemetry.transport_overflow_count, 0);
        let report = evt3_storm_report(&dense, &sparse, &pipeline);
        publish_evt3_storm_report(&report);
        assert!(
            dense.events_per_second() > 1_000_000.0,
            "decode throughput collapsed: {report}"
        );
        assert!(
            sparse.events_per_second() > 1_000_000.0,
            "sparse decode throughput collapsed: {report}"
        );
    }
}
