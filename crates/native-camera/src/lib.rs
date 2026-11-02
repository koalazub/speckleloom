use native_stream_types::{
    MAX_NATIVE_BATCH_EVENTS, NativeBatch, NativeDeviceInfo, NativeDriverHealth, NativeEvent,
    NativeTrigger,
};
use neuromorphic_drivers::{
    UsbDevice,
    adapters::evt3,
    device::SerialOrBusNumberAndAddress,
    devices::{prophesee_evk3_hd, prophesee_evk4},
    flag::Flag,
    flag_and_event_loop,
    types::{Polarity, TriggerPolarity},
    usb::{BufferView, EventLoop, Overflow},
};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const DRIVER_BUFFER_BYTES: usize = 32 * 1024;
const DRIVER_RING_BUFFER_COUNT: usize = 128;
const DRIVER_TRANSFER_QUEUE_LENGTH: usize = 16;
const DRIVER_USB_CONFIGURATION: neuromorphic_drivers::usb::Configuration =
    neuromorphic_drivers::usb::Configuration {
        buffer_length: DRIVER_BUFFER_BYTES,
        ring_length: DRIVER_RING_BUFFER_COUNT,
        transfer_queue_length: DRIVER_TRANSFER_QUEUE_LENGTH,
        allow_dma: false,
    };
const DRIVER_READ_TIMEOUT: Duration = Duration::from_millis(100);
const MAX_DRIVER_BUFFER_EVENTS: usize = DRIVER_BUFFER_BYTES / 2 * 12;
const MAX_DRIVER_BUFFER_TRIGGERS: usize = DRIVER_BUFFER_BYTES / 2;
const MAX_QUEUED_BATCHES: usize = 1;

const _: () = assert!(MAX_DRIVER_BUFFER_EVENTS <= MAX_NATIVE_BATCH_EVENTS);
const _: () = assert!(MAX_DRIVER_BUFFER_TRIGGERS <= MAX_NATIVE_BATCH_EVENTS);

fn pixel_mask_entry(mask: &[u64; 21], index: usize) -> u32 {
    let bit_offset = index * 21;
    let word_index = bit_offset / 64;
    let shift = bit_offset % 64;
    let mut value = mask[word_index] >> shift;
    if shift > 43 {
        value |= mask[word_index + 1] << (64 - shift);
    }
    (value & 0x1fffff) as u32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeCameraModel {
    Evk4,
    Evk3Hd,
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

#[derive(Debug)]
enum CameraOpenCause {
    Models {
        context: String,
        evk4: prophesee_evk4::Error,
        evk3_hd: prophesee_evk3_hd::Error,
    },
    ConfiguredEvk4(prophesee_evk4::Error),
    Other(String),
}

impl std::fmt::Display for CameraOpenCause {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Models {
                context,
                evk4,
                evk3_hd,
            } => {
                write!(formatter, "{context}; EVK4: {evk4}; EVK3 HD: {evk3_hd}")
            }
            Self::ConfiguredEvk4(error) => write!(formatter, "EVK4: {error}"),
            Self::Other(error) => formatter.write_str(error),
        }
    }
}

impl std::error::Error for CameraOpenCause {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Models { evk4, .. } => Some(evk4),
            Self::ConfiguredEvk4(error) => Some(error),
            Self::Other(_) => None,
        }
    }
}

#[derive(Debug)]
pub struct CameraOpenError {
    kind: CameraOpenErrorKind,
    cause: CameraOpenCause,
}

impl CameraOpenError {
    fn other(kind: CameraOpenErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            cause: CameraOpenCause::Other(message.into()),
        }
    }

    pub fn kind(&self) -> CameraOpenErrorKind {
        self.kind
    }

    pub fn category(&self) -> &'static str {
        self.kind.category()
    }
}

impl std::fmt::Display for CameraOpenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.cause {
            CameraOpenCause::Models {
                context,
                evk4,
                evk3_hd,
            } => write!(formatter, "{context}; EVK4: {evk4}; EVK3 HD: {evk3_hd}"),
            CameraOpenCause::ConfiguredEvk4(error) => {
                write!(
                    formatter,
                    "could not open the configured Prophesee EVK4 camera: {error}"
                )
            }
            CameraOpenCause::Other(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for CameraOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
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

fn classify_evk4_open_error(error: &prophesee_evk4::Error) -> CameraOpenErrorKind {
    match error {
        prophesee_evk4::Error::Usb(error) => classify_usb_error(error),
        _ => CameraOpenErrorKind::Communication,
    }
}

fn classify_evk3_open_error(error: &prophesee_evk3_hd::Error) -> CameraOpenErrorKind {
    match error {
        prophesee_evk3_hd::Error::Usb(error) => classify_usb_error(error),
        _ => CameraOpenErrorKind::Communication,
    }
}

fn classify_model_open_errors(
    evk4: &prophesee_evk4::Error,
    evk3_hd: &prophesee_evk3_hd::Error,
) -> CameraOpenErrorKind {
    let evk4_kind = classify_evk4_open_error(evk4);
    let evk3_kind = classify_evk3_open_error(evk3_hd);
    if evk4_kind == CameraOpenErrorKind::Unavailable
        && evk3_kind == CameraOpenErrorKind::Unavailable
    {
        CameraOpenErrorKind::Unavailable
    } else if evk4_kind == CameraOpenErrorKind::Busy || evk3_kind == CameraOpenErrorKind::Busy {
        CameraOpenErrorKind::Busy
    } else if evk4_kind == CameraOpenErrorKind::PermissionDenied
        || evk3_kind == CameraOpenErrorKind::PermissionDenied
    {
        CameraOpenErrorKind::PermissionDenied
    } else if evk4_kind == CameraOpenErrorKind::Unsupported
        || evk3_kind == CameraOpenErrorKind::Unsupported
    {
        CameraOpenErrorKind::Unsupported
    } else if evk4_kind == CameraOpenErrorKind::Communication
        || evk3_kind == CameraOpenErrorKind::Communication
    {
        CameraOpenErrorKind::Communication
    } else {
        CameraOpenErrorKind::OpenFailure
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeSensorClock {
    Internal,
    InternalWithOutputEnabled,
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeRateLimiter {
    pub reference_period_us: u16,
    pub maximum_events_per_period: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeSensorBiases {
    pub pr: u8,
    pub fo: u8,
    pub hpf: u8,
    pub diff_on: u8,
    pub diff: u8,
    pub diff_off: u8,
    pub inv: u8,
    pub refr: u8,
    pub reqpuy: u8,
    pub reqpux: u8,
    pub sendreqpdy: u8,
    pub unknown_1: u8,
    pub unknown_2: u8,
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
            biases: NativeSensorBiases {
                pr: configuration.biases.pr,
                fo: configuration.biases.fo,
                hpf: configuration.biases.hpf,
                diff_on: configuration.biases.diff_on,
                diff: configuration.biases.diff,
                diff_off: configuration.biases.diff_off,
                inv: configuration.biases.inv,
                refr: configuration.biases.refr,
                reqpuy: configuration.biases.reqpuy,
                reqpux: configuration.biases.reqpux,
                sendreqpdy: configuration.biases.sendreqpdy,
                unknown_1: configuration.biases.unknown_1,
                unknown_2: configuration.biases.unknown_2,
            },
            x_mask: configuration.x_mask,
            y_mask: configuration.y_mask,
            pixel_mask: configuration.pixel_mask,
            mask_intersection_only: configuration.mask_intersection_only,
            enable_external_trigger: configuration.enable_external_trigger,
            clock: match configuration.clock {
                prophesee_evk4::Clock::Internal => NativeSensorClock::Internal,
                prophesee_evk4::Clock::InternalWithOutputEnabled => {
                    NativeSensorClock::InternalWithOutputEnabled
                }
                prophesee_evk4::Clock::External => NativeSensorClock::External,
            },
            rate_limiter: configuration.rate_limiter.as_ref().map(|rate_limiter| {
                NativeRateLimiter {
                    reference_period_us: rate_limiter.reference_period_us,
                    maximum_events_per_period: rate_limiter.maximum_events_per_period,
                }
            }),
            enable_output: configuration.enable_output,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.y_mask[11] >> 16 != 0 {
            return Err("EVK4 y_mask selects rows beyond its 720-pixel geometry".into());
        }
        for (offset, code) in
            (0..64).map(|offset| (offset, pixel_mask_entry(&self.pixel_mask, offset)))
        {
            if code > 1280 * 720 {
                return Err(format!(
                    "pixel mask entry {offset} encodes one-based sensor index {code}, above the EVK4 geometry"
                ));
            }
        }
        if let Some(rate_limiter) = self.rate_limiter {
            if !(1..=200).contains(&rate_limiter.reference_period_us) {
                return Err("application rate-limiter period must be 1..=200 microseconds".into());
            }
            if rate_limiter.maximum_events_per_period > ((1 << 22) - 1) {
                return Err("rate-limiter event count exceeds the 22-bit EVK4 register".into());
            }
        }
        Ok(())
    }

    pub fn validate_live_update_from(&self, previous: &Self) -> Result<(), String> {
        if self.enable_external_trigger != previous.enable_external_trigger
            || self.clock != previous.clock
            || self.rate_limiter != previous.rate_limiter
        {
            return Err(
                "EVK4 external trigger, clock and event-rate control require reopen".into(),
            );
        }
        if self.biases.pr != previous.biases.pr {
            return Err(
                "EVK4 BiasPr is unqualified for this sensor and is not user-writable".into(),
            );
        }
        self.validate()
    }

    fn to_driver_configuration(&self) -> Result<prophesee_evk4::Configuration, String> {
        self.validate()?;
        Ok(prophesee_evk4::Configuration {
            biases: prophesee_evk4::Biases {
                pr: self.biases.pr,
                fo: self.biases.fo,
                hpf: self.biases.hpf,
                diff_on: self.biases.diff_on,
                diff: self.biases.diff,
                diff_off: self.biases.diff_off,
                inv: self.biases.inv,
                refr: self.biases.refr,
                reqpuy: self.biases.reqpuy,
                reqpux: self.biases.reqpux,
                sendreqpdy: self.biases.sendreqpdy,
                unknown_1: self.biases.unknown_1,
                unknown_2: self.biases.unknown_2,
            },
            x_mask: self.x_mask,
            y_mask: self.y_mask,
            pixel_mask: self.pixel_mask,
            mask_intersection_only: self.mask_intersection_only,
            enable_external_trigger: self.enable_external_trigger,
            clock: match self.clock {
                NativeSensorClock::Internal => prophesee_evk4::Clock::Internal,
                NativeSensorClock::InternalWithOutputEnabled => {
                    prophesee_evk4::Clock::InternalWithOutputEnabled
                }
                NativeSensorClock::External => prophesee_evk4::Clock::External,
            },
            rate_limiter: self
                .rate_limiter
                .map(|rate_limiter| prophesee_evk4::RateLimiter {
                    reference_period_us: rate_limiter.reference_period_us,
                    maximum_events_per_period: rate_limiter.maximum_events_per_period,
                }),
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeConfigurationSubmission {
    pub ticket: NativeConfigurationTicket,
    pub status: NativeConfigurationCallStatus,
}

struct NativeConfigurationCommand {
    ticket: NativeConfigurationTicket,
    configuration: prophesee_evk4::Configuration,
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
    ) -> Result<(), String> {
        if ticket.session_generation == 0 || ticket.request_id == 0 {
            return Err("camera configuration ticket identifiers must be nonzero".into());
        }
        let configuration = configuration.to_driver_configuration()?;
        match self.sender.try_send(NativeConfigurationCommand {
            ticket,
            configuration,
        }) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err("camera configuration queue is full".into()),
            Err(TrySendError::Disconnected(_)) => Err("camera acquisition is closed".into()),
        }
    }
}

type CameraFlag = Flag<neuromorphic_drivers::Error, Overflow>;

struct BatchQueueState {
    batches: VecDeque<Arc<NativeBatch>>,
    wake_pending: bool,
    cancelled: bool,
    finished: bool,
    error: Option<String>,
    waiting_consumers: usize,
    waiting_producers: usize,
}

struct BatchQueue {
    state: Mutex<BatchQueueState>,
    batch_available: Condvar,
    batch_space_available: Condvar,
    consumer_waiters_changed: Condvar,
    producer_waiters_changed: Condvar,
}

impl BatchQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(BatchQueueState {
                batches: VecDeque::with_capacity(MAX_QUEUED_BATCHES),
                wake_pending: false,
                cancelled: false,
                finished: false,
                error: None,
                waiting_consumers: 0,
                waiting_producers: 0,
            }),
            batch_available: Condvar::new(),
            batch_space_available: Condvar::new(),
            consumer_waiters_changed: Condvar::new(),
            producer_waiters_changed: Condvar::new(),
        }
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
        self.batch_space_available.notify_all();
        self.consumer_waiters_changed.notify_all();
        self.producer_waiters_changed.notify_all();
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
        while state.batches.len() >= MAX_QUEUED_BATCHES && !state.cancelled && !state.finished {
            state.waiting_producers += 1;
            self.producer_waiters_changed.notify_all();
            state = self
                .batch_space_available
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.waiting_producers -= 1;
        }
        if state.cancelled || state.finished {
            return false;
        }
        state.batches.push_back(batch);
        self.batch_available.notify_one();
        true
    }

    fn finish(&self, error: Option<String>) {
        let mut state = self.lock_state();
        state.finished = true;
        if state.error.is_none() {
            state.error = error;
        }
        self.batch_available.notify_all();
        self.batch_space_available.notify_all();
        self.consumer_waiters_changed.notify_all();
        self.producer_waiters_changed.notify_all();
    }

    fn next_batch(&self) -> Result<Option<Arc<NativeBatch>>, String> {
        let mut state = self.lock_state();
        loop {
            if state.wake_pending {
                state.wake_pending = false;
                return Ok(None);
            }
            if let Some(batch) = state.batches.pop_front() {
                self.batch_space_available.notify_one();
                return Ok(Some(batch));
            }
            if let Some(error) = &state.error {
                return Err(error.clone());
            }
            if state.cancelled || state.finished {
                return Ok(None);
            }
            state.waiting_consumers += 1;
            self.consumer_waiters_changed.notify_all();
            state = self
                .batch_available
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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

    #[cfg(test)]
    fn wait_for_producer(&self) {
        let mut state = self.lock_state();
        while state.waiting_producers == 0 {
            state = self
                .producer_waiters_changed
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
    model: NativeCameraModel,
    queue: Arc<BatchQueue>,
    cancel: CameraCancelHandle,
    configuration_sender: NativeConfigurationQueueSender,
    configuration_submissions: Receiver<NativeConfigurationTicket>,
    configuration_generation: Option<u64>,
    last_configuration_request_id: u64,
    pending_configuration_ticket: Option<NativeConfigurationTicket>,
    accepted_sensor_configuration: Option<NativeSensorConfiguration>,
    reader: Option<JoinHandle<()>>,
}

impl NativeCamera {
    pub fn info(&self) -> &NativeDeviceInfo {
        &self.info
    }

    pub fn model(&self) -> NativeCameraModel {
        self.model
    }

    pub fn initial_sensor_configuration(&self) -> Option<NativeSensorConfiguration> {
        if self.model == NativeCameraModel::Evk4 {
            self.accepted_sensor_configuration.clone()
        } else {
            None
        }
    }

    pub fn submit_sensor_configuration(
        &mut self,
        ticket: NativeConfigurationTicket,
        configuration: &NativeSensorConfiguration,
    ) -> Result<(), String> {
        if self.model != NativeCameraModel::Evk4 {
            return Err("live sensor configuration is unavailable for EVK3 HD".into());
        }
        if ticket.session_generation == 0 || ticket.request_id == 0 {
            return Err("camera configuration ticket identifiers must be nonzero".into());
        }
        if self.queue.is_closed() {
            return Err("camera acquisition is closed".into());
        }
        if let Some(generation) = self.configuration_generation
            && generation != ticket.session_generation
        {
            return Err("camera configuration session generation is stale".into());
        }
        if ticket.request_id <= self.last_configuration_request_id {
            return Err("camera configuration request ID is stale or duplicated".into());
        }
        if self.pending_configuration_ticket.is_some() {
            return Err("the previous camera configuration call has not returned".into());
        }
        let previous = self
            .accepted_sensor_configuration
            .as_ref()
            .ok_or_else(|| "EVK4 initial sensor configuration is unavailable".to_owned())?;
        configuration.validate_live_update_from(previous)?;
        self.configuration_sender.submit(ticket, configuration)?;
        self.configuration_generation = Some(ticket.session_generation);
        self.last_configuration_request_id = ticket.request_id;
        self.pending_configuration_ticket = Some(ticket);
        self.accepted_sensor_configuration = Some(configuration.clone());
        self.cancel.wake();
        Ok(())
    }

    pub fn try_next_configuration_submission(
        &mut self,
    ) -> Result<Option<NativeConfigurationSubmission>, String> {
        match self.configuration_submissions.try_recv() {
            Ok(ticket) if self.pending_configuration_ticket == Some(ticket) => {
                self.pending_configuration_ticket = None;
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
                Err("camera configuration submission notifications are closed".into())
            }
        }
    }

    pub fn next_batch(&mut self) -> Result<Option<Arc<NativeBatch>>, String> {
        self.queue.next_batch()
    }

    pub fn cancel_handle(&self) -> CameraCancelHandle {
        self.cancel.clone()
    }

    pub fn is_closed(&self) -> bool {
        self.queue.is_closed()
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

enum PropheseeDevice {
    Evk3Hd(prophesee_evk3_hd::Device),
    Evk4(prophesee_evk4::Device),
}

impl PropheseeDevice {
    fn model(&self) -> NativeCameraModel {
        match self {
            Self::Evk3Hd(_) => NativeCameraModel::Evk3Hd,
            Self::Evk4(_) => NativeCameraModel::Evk4,
        }
    }

    fn info(&self) -> NativeDeviceInfo {
        match self {
            Self::Evk3Hd(device) => NativeDeviceInfo {
                name: prophesee_evk3_hd::PROPERTIES.name.to_owned(),
                serial: device.serial(),
                width: prophesee_evk3_hd::PROPERTIES.width as u32,
                height: prophesee_evk3_hd::PROPERTIES.height as u32,
            },
            Self::Evk4(device) => NativeDeviceInfo {
                name: prophesee_evk4::PROPERTIES.name.to_owned(),
                serial: device.serial(),
                width: prophesee_evk4::PROPERTIES.width as u32,
                height: prophesee_evk4::PROPERTIES.height as u32,
            },
        }
    }

    fn next_with_timeout(&self, timeout: &Duration) -> Option<BufferView<'_>> {
        match self {
            Self::Evk3Hd(device) => device.next_with_timeout(timeout),
            Self::Evk4(device) => device.next_with_timeout(timeout),
        }
    }

    fn backlog(&self) -> usize {
        match self {
            Self::Evk3Hd(device) => device.backlog(),
            Self::Evk4(device) => device.backlog(),
        }
    }

    fn update_configuration(
        &self,
        configuration: prophesee_evk4::Configuration,
    ) -> Result<(), String> {
        match self {
            Self::Evk4(device) => {
                device.update_configuration(configuration);
                Ok(())
            }
            Self::Evk3Hd(_) => Err("live sensor configuration is unavailable for EVK3 HD".into()),
        }
    }
}

fn open_prophesee_device(
    serial: Option<&str>,
    event_loop: Arc<EventLoop>,
    flag: CameraFlag,
    configuration: Option<&NativeSensorConfiguration>,
) -> Result<PropheseeDevice, CameraOpenError> {
    let selector = match serial {
        Some(serial) => SerialOrBusNumberAndAddress::Serial(serial),
        None => SerialOrBusNumberAndAddress::None,
    };
    let evk4_configuration = evk4_open_configuration(configuration)
        .map_err(|error| CameraOpenError::other(CameraOpenErrorKind::OpenFailure, error))?;
    let evk4_error = match prophesee_evk4::open(
        selector,
        evk4_configuration,
        &DRIVER_USB_CONFIGURATION,
        event_loop.clone(),
        flag.clone(),
    ) {
        Ok(device) => return Ok(PropheseeDevice::Evk4(device)),
        Err(error) if configuration.is_some() => {
            let kind = classify_evk4_open_error(&error);
            return Err(CameraOpenError {
                kind,
                cause: CameraOpenCause::ConfiguredEvk4(error),
            });
        }
        Err(error) => error,
    };
    let evk3_error = match prophesee_evk3_hd::open(
        selector,
        prophesee_evk3_hd::DEFAULT_CONFIGURATION,
        &DRIVER_USB_CONFIGURATION,
        event_loop,
        flag,
    ) {
        Ok(device) => return Ok(PropheseeDevice::Evk3Hd(device)),
        Err(error) => error,
    };
    let kind = classify_model_open_errors(&evk4_error, &evk3_error);
    let reason = match serial {
        Some(serial) => format!("could not open Prophesee camera serial {serial:?}"),
        None => "could not open a Prophesee EVK4 or EVK3 HD camera".to_owned(),
    };
    Err(CameraOpenError {
        kind,
        cause: CameraOpenCause::Models {
            context: reason,
            evk4: evk4_error,
            evk3_hd: evk3_error,
        },
    })
}

fn evk4_open_configuration(
    configuration: Option<&NativeSensorConfiguration>,
) -> Result<prophesee_evk4::Configuration, String> {
    configuration.map_or_else(
        || Ok(prophesee_evk4::DEFAULT_CONFIGURATION),
        NativeSensorConfiguration::to_driver_configuration,
    )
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
            .map_err(|error| CameraOpenError::other(CameraOpenErrorKind::OpenFailure, error))?;
    }
    let (flag, event_loop) = flag_and_event_loop().map_err(|error| {
        CameraOpenError::other(
            CameraOpenErrorKind::OpenFailure,
            format!("could not initialize the USB event loop: {error}"),
        )
    })?;
    let device = open_prophesee_device(serial, event_loop, flag.clone(), configuration)?;
    let info = device.info();
    let width = u16::try_from(info.width).map_err(|_| {
        CameraOpenError::other(
            CameraOpenErrorKind::Unsupported,
            format!("unsupported camera width {}", info.width),
        )
    })?;
    let height = u16::try_from(info.height).map_err(|_| {
        CameraOpenError::other(
            CameraOpenErrorKind::Unsupported,
            format!("unsupported camera height {}", info.height),
        )
    })?;
    let adapter = evt3::Adapter::from_dimensions(width, height);
    let queue = Arc::new(BatchQueue::new());
    let cancel = CameraCancelHandle {
        queue: queue.clone(),
    };
    let model = device.model();
    let initial_configuration = if model == NativeCameraModel::Evk4 {
        Some(
            configuration
                .cloned()
                .unwrap_or_else(NativeSensorConfiguration::evk4_default),
        )
    } else if configuration.is_some() {
        return Err(CameraOpenError::other(
            CameraOpenErrorKind::Unsupported,
            "reopen configuration is unavailable for EVK3 HD",
        ));
    } else {
        None
    };
    let (configuration_sender, configuration_receiver) = native_configuration_queue();
    let (submission_sender, configuration_submissions) = mpsc::channel();
    let reader_queue = queue.clone();
    let reader = thread::Builder::new()
        .name("native-camera-acquisition".to_owned())
        .spawn(move || {
            run_acquisition(
                device,
                adapter,
                flag,
                reader_queue,
                configuration_receiver,
                submission_sender,
            )
        })
        .map_err(|error| {
            CameraOpenError::other(
                CameraOpenErrorKind::OpenFailure,
                format!("could not start the native camera reader: {error}"),
            )
        })?;
    Ok(NativeCamera {
        info,
        model,
        queue,
        cancel,
        configuration_sender,
        configuration_submissions,
        configuration_generation: None,
        last_configuration_request_id: 1,
        pending_configuration_ticket: None,
        accepted_sensor_configuration: initial_configuration,
        reader: Some(reader),
    })
}

fn run_acquisition(
    device: PropheseeDevice,
    mut adapter: evt3::Adapter,
    flag: CameraFlag,
    queue: Arc<BatchQueue>,
    configuration_receiver: NativeConfigurationQueueReceiver,
    submission_sender: mpsc::Sender<NativeConfigurationTicket>,
) {
    let result = acquisition_loop(
        device,
        &mut adapter,
        &flag,
        &queue,
        &configuration_receiver,
        &submission_sender,
    );
    drop(submission_sender);
    queue.finish(result.err());
}

fn publish_configuration_submission(
    submission_sender: &mpsc::Sender<NativeConfigurationTicket>,
    ticket: NativeConfigurationTicket,
    queue: &BatchQueue,
) -> Result<(), String> {
    submission_sender
        .send(ticket)
        .map_err(|_| "camera configuration requester is closed".to_owned())?;
    queue.wake();
    Ok(())
}

fn service_configuration_commands(
    device: &PropheseeDevice,
    receiver: &NativeConfigurationQueueReceiver,
    submission_sender: &mpsc::Sender<NativeConfigurationTicket>,
    queue: &BatchQueue,
) -> Result<(), String> {
    loop {
        let command = match receiver.receiver.try_recv() {
            Ok(command) => command,
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return Ok(()),
        };
        device.update_configuration(command.configuration)?;
        publish_configuration_submission(submission_sender, command.ticket, queue)?;
    }
}

fn acquisition_loop(
    device: PropheseeDevice,
    adapter: &mut evt3::Adapter,
    flag: &CameraFlag,
    queue: &BatchQueue,
    configuration_receiver: &NativeConfigurationQueueReceiver,
    submission_sender: &mpsc::Sender<NativeConfigurationTicket>,
) -> Result<(), String> {
    let mut overflow_observed = false;
    loop {
        if queue.is_cancelled() {
            return Ok(());
        }
        if let Err(error) = flag.load_error() {
            return Err(format!("neuromorphic driver failed: {error}"));
        }
        overflow_observed |= flag.load_warning().is_some();
        service_configuration_commands(&device, configuration_receiver, submission_sender, queue)?;
        let Some(buffer) = device.next_with_timeout(&DRIVER_READ_TIMEOUT) else {
            continue;
        };
        overflow_observed |= buffer.first_after_overflow;
        overflow_observed |= flag.load_warning().is_some();
        if overflow_observed {
            return Err("USB ring overflow detected; this capture is incomplete".to_owned());
        }
        if buffer.slice.len() > DRIVER_BUFFER_BYTES {
            return Err(format!(
                "driver returned {} raw bytes beyond the configured {}-byte buffer",
                buffer.slice.len(),
                DRIVER_BUFFER_BYTES
            ));
        }
        let received_at = buffer.instant;
        let delivery_latency_ms = buffer.delay().as_secs_f64() * 1000.0;
        let backlog_packets = u64::try_from(device.backlog()).unwrap_or(u64::MAX);
        let health = if overflow_observed {
            None
        } else {
            Some(NativeDriverHealth {
                backlog_packets,
                dropped_packets: None,
                delivery_latency_ms,
            })
        };
        let decoded = decode_evt3_packet(adapter, buffer.slice, received_at, health);
        drop(buffer);
        let batch = match decoded {
            Ok(Some(batch)) => Arc::new(batch),
            Ok(None) => continue,
            Err(error) => return Err(error),
        };
        if !queue.push(batch) {
            return Ok(());
        }
    }
}

fn decode_evt3_packet(
    adapter: &mut evt3::Adapter,
    bytes: &[u8],
    received_at: Instant,
    health: Option<NativeDriverHealth>,
) -> Result<Option<NativeBatch>, String> {
    if bytes.len() > DRIVER_BUFFER_BYTES {
        return Err(format!(
            "EVT3 packet length {} exceeds the configured {}-byte driver buffer",
            bytes.len(),
            DRIVER_BUFFER_BYTES
        ));
    }
    if bytes.len() % 2 != 0 {
        return Err(format!(
            "EVT3 packet length {} is not aligned to 16-bit words",
            bytes.len()
        ));
    }
    let lengths = adapter.events_lengths(bytes);
    let event_count = lengths
        .on
        .checked_add(lengths.off)
        .ok_or_else(|| "EVT3 event count overflowed".to_owned())?;
    let trigger_count = lengths
        .trigger_rising
        .checked_add(lengths.trigger_falling)
        .ok_or_else(|| "EVT3 trigger count overflowed".to_owned())?;
    if event_count > MAX_NATIVE_BATCH_EVENTS || event_count > MAX_DRIVER_BUFFER_EVENTS {
        return Err(format!(
            "EVT3 packet has {event_count} events, above the bounded batch limit"
        ));
    }
    if trigger_count > MAX_NATIVE_BATCH_EVENTS || trigger_count > MAX_DRIVER_BUFFER_TRIGGERS {
        return Err(format!(
            "EVT3 packet has {trigger_count} triggers, above the bounded batch limit"
        ));
    }
    let mut events = Vec::with_capacity(event_count);
    let mut triggers = Vec::with_capacity(trigger_count);
    let mut event_limit_exceeded = false;
    let mut trigger_limit_exceeded = false;
    adapter.convert(
        bytes,
        |event| {
            if events.len() >= MAX_NATIVE_BATCH_EVENTS {
                event_limit_exceeded = true;
            } else {
                events.push(NativeEvent {
                    t_us: event.t,
                    x: event.x,
                    y: event.y,
                    on: event.polarity == Polarity::On,
                });
            }
        },
        |trigger| {
            if triggers.len() >= MAX_NATIVE_BATCH_EVENTS {
                trigger_limit_exceeded = true;
            } else {
                triggers.push(NativeTrigger {
                    t_us: trigger.t,
                    id: trigger.id,
                    rising: trigger.polarity == TriggerPolarity::Rising,
                });
            }
        },
    );
    if event_limit_exceeded || trigger_limit_exceeded {
        return Err("EVT3 conversion exceeded the native batch element limit".to_owned());
    }
    if events.len() != event_count || triggers.len() != trigger_count {
        return Err(format!(
            "EVT3 pre-count mismatch: expected {event_count} events and {trigger_count} triggers, decoded {} events and {} triggers",
            events.len(),
            triggers.len()
        ));
    }
    if events.is_empty() && triggers.is_empty() {
        return Ok(None);
    }
    Ok(Some(NativeBatch {
        events,
        triggers,
        sensor_clock_us: adapter.current_t(),
        received_at,
        health,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_open_errors_preserve_usb_category_and_both_model_causes() {
        use neuromorphic_drivers::usb::Error as UsbError;

        let evk4_absent = prophesee_evk4::Error::Usb(UsbError::Device);
        let evk3_absent = prophesee_evk3_hd::Error::Usb(UsbError::Device);
        assert_eq!(
            classify_model_open_errors(&evk4_absent, &evk3_absent),
            CameraOpenErrorKind::Unavailable
        );

        let evk4_busy = prophesee_evk4::Error::Usb(UsbError::Busy);
        assert_eq!(
            classify_model_open_errors(&evk4_busy, &evk3_absent),
            CameraOpenErrorKind::Busy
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

        let diagnostic = CameraOpenError {
            kind: CameraOpenErrorKind::Unavailable,
            cause: CameraOpenCause::Models {
                context: "could not open a Prophesee EVK4 or EVK3 HD camera".into(),
                evk4: evk4_absent,
                evk3_hd: evk3_absent,
            },
        };
        assert_eq!(diagnostic.category(), "camera_unavailable");
        assert!(diagnostic.to_string().contains("EVK4:"));
        assert!(diagnostic.to_string().contains("EVK3 HD:"));
        assert!(std::error::Error::source(&diagnostic).is_some());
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

    #[test]
    fn evt3_conversion_preserves_events_triggers_and_sensor_time() {
        let mut adapter = evt3::Adapter::from_dimensions(1280, 720);
        let bytes = encode_words(&[0x6005, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]);
        let batch = decode_evt3_packet(&mut adapter, &bytes, Instant::now(), None)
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
        let mut adapter = evt3::Adapter::from_dimensions(1280, 720);
        let bytes = encode_words(&[0x02D0, 0x2801]);
        assert!(
            decode_evt3_packet(&mut adapter, &bytes, Instant::now(), None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn evt3_packet_limits_fit_the_shared_batch_contract() {
        assert_eq!(MAX_DRIVER_BUFFER_EVENTS, 196_608);
        assert_eq!(MAX_DRIVER_BUFFER_TRIGGERS, 16_384);
        assert!(MAX_DRIVER_BUFFER_EVENTS <= MAX_NATIVE_BATCH_EVENTS);
        assert!(MAX_DRIVER_BUFFER_TRIGGERS <= MAX_NATIVE_BATCH_EVENTS);
    }

    #[test]
    fn evt3_conversion_rejects_oversized_or_unaligned_packets() {
        let mut adapter = evt3::Adapter::from_dimensions(1280, 720);
        let oversized = vec![0; DRIVER_BUFFER_BYTES + 2];
        assert!(decode_evt3_packet(&mut adapter, &oversized, Instant::now(), None).is_err());
        assert!(decode_evt3_packet(&mut adapter, &[0], Instant::now(), None).is_err());
    }

    #[test]
    fn cancellation_before_a_reader_wait_is_sticky() {
        let queue = BatchQueue::new();
        queue.interrupt();
        assert!(queue.next_batch().unwrap().is_none());
        assert!(queue.next_batch().unwrap().is_none());
    }

    #[test]
    fn command_wake_before_wait_preserves_acquisition_and_batch_ownership() {
        let queue = BatchQueue::new();
        queue.wake();
        assert!(queue.next_batch().unwrap().is_none());
        assert!(!queue.is_closed());
        let batch = empty_batch();
        assert!(queue.push(Arc::clone(&batch)));
        assert!(Arc::ptr_eq(&batch, &queue.next_batch().unwrap().unwrap()));
    }

    #[test]
    fn command_wake_releases_a_parked_reader_without_cancelling_future_reads() {
        let queue = Arc::new(BatchQueue::new());
        let waiting_queue = Arc::clone(&queue);
        let reader = thread::spawn(move || waiting_queue.next_batch());
        queue.wait_for_consumer();
        queue.wake();
        assert!(reader.join().unwrap().unwrap().is_none());
        assert!(!queue.is_closed());
        assert!(queue.push(empty_batch()));
        assert!(queue.next_batch().unwrap().is_some());
    }

    #[test]
    fn cancellation_wakes_a_reader_waiting_for_a_batch() {
        let queue = Arc::new(BatchQueue::new());
        let reader_queue = queue.clone();
        let reader = thread::spawn(move || reader_queue.next_batch());
        queue.wait_for_consumer();
        queue.interrupt();
        assert!(reader.join().unwrap().unwrap().is_none());
    }

    #[test]
    fn cancellation_wakes_a_producer_blocked_by_the_bounded_queue() {
        let queue = Arc::new(BatchQueue::new());
        assert!(queue.push(empty_batch()));
        let producer_queue = queue.clone();
        let producer = thread::spawn(move || producer_queue.push(empty_batch()));
        queue.wait_for_producer();
        queue.interrupt();
        assert!(!producer.join().unwrap());
        assert!(queue.next_batch().unwrap().is_some());
        assert!(queue.next_batch().unwrap().is_none());
    }

    #[test]
    fn terminal_reader_errors_remain_sticky_after_the_wake() {
        let queue = BatchQueue::new();
        queue.finish(Some("driver read failed".to_owned()));
        assert_eq!(queue.next_batch().unwrap_err(), "driver read failed");
        assert_eq!(queue.next_batch().unwrap_err(), "driver read failed");
    }

    #[test]
    fn batch_handoff_preserves_arc_ownership_without_cloning_payloads() {
        let queue = BatchQueue::new();
        let batch = empty_batch();
        let expected = Arc::clone(&batch);
        assert!(queue.push(batch));
        let received = queue.next_batch().unwrap().unwrap();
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
        let (configuration_sender, configuration_receiver) = native_configuration_queue();
        let (submission_sender, configuration_submissions) = mpsc::channel();
        let camera = NativeCamera {
            info: NativeDeviceInfo {
                name: "EVK4 test descriptor".into(),
                serial: "test-serial".into(),
                width: 1280,
                height: 720,
            },
            model: NativeCameraModel::Evk4,
            queue,
            cancel,
            configuration_sender,
            configuration_submissions,
            configuration_generation: None,
            last_configuration_request_id: 1,
            pending_configuration_ticket: None,
            accepted_sensor_configuration: Some(NativeSensorConfiguration::evk4_default()),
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
        assert_eq!(camera.pending_configuration_ticket, None);
        assert!(matches!(
            configuration_receiver.receiver.try_recv(),
            Err(TryRecvError::Empty)
        ));

        let mut valid = camera.initial_sensor_configuration().unwrap();
        valid.biases.fo = valid.biases.fo.saturating_add(1);
        camera.submit_sensor_configuration(ticket, &valid).unwrap();
        assert_eq!(camera.pending_configuration_ticket, Some(ticket));
        assert!(camera.queue.lock_state().wake_pending);
        let queued = configuration_receiver.receiver.try_recv().unwrap();
        assert_eq!(queued.ticket, ticket);
        assert_eq!(
            NativeSensorConfiguration::from_driver_configuration(&queued.configuration),
            valid
        );
    }

    #[test]
    fn stale_and_duplicate_completion_tickets_do_not_release_a_different_owner() {
        let (mut camera, _, completion_sender) = configuration_test_camera();
        let pending = NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        };
        camera.pending_configuration_ticket = Some(pending);
        let stale = NativeConfigurationTicket {
            session_generation: 72,
            request_id: 2,
        };

        completion_sender.send(stale).unwrap();
        let stale_result = camera.try_next_configuration_submission().unwrap().unwrap();
        assert_eq!(stale_result.ticket, stale);
        assert_eq!(camera.pending_configuration_ticket, Some(pending));

        completion_sender.send(pending).unwrap();
        let completed = camera.try_next_configuration_submission().unwrap().unwrap();
        assert_eq!(completed.ticket, pending);
        assert_eq!(camera.pending_configuration_ticket, None);

        completion_sender.send(pending).unwrap();
        let duplicate = camera.try_next_configuration_submission().unwrap().unwrap();
        assert_eq!(duplicate.ticket, pending);
        assert_eq!(camera.pending_configuration_ticket, None);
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

        let constructor_configuration = evk4_open_configuration(Some(&staged)).unwrap();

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
        assert!(batch.is_none());
        assert_eq!(received_ticket, ticket);
    }
}
