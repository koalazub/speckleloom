use crate::flag;
use rusb::UsbContext;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Configuration {
    pub buffer_length: usize,
    pub ring_length: usize,
    pub transfer_queue_length: usize,
    pub allow_dma: bool,
}

impl Configuration {
    pub fn deserialize_bincode(data: &[u8]) -> bincode::Result<Configuration> {
        bincode::deserialize(data)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorClass {
    Unavailable,
    Busy,
    PermissionDenied,
    Unsupported,
    Communication,
}

pub fn classify_rusb_error(error: rusb::Error) -> ErrorClass {
    use rusb::Error as RusbError;
    match error {
        RusbError::Access => ErrorClass::PermissionDenied,
        RusbError::Busy => ErrorClass::Busy,
        RusbError::NoDevice | RusbError::NotFound => ErrorClass::Unavailable,
        RusbError::Io
        | RusbError::InvalidParam
        | RusbError::Timeout
        | RusbError::Overflow
        | RusbError::Pipe
        | RusbError::Interrupted
        | RusbError::NoMem
        | RusbError::NotSupported
        | RusbError::BadDescriptor
        | RusbError::Other => ErrorClass::Communication,
    }
}

impl Error {
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Rusb(error) => classify_rusb_error(*error),
            Self::BusNumberAndAddressAccessError { error, .. } => classify_rusb_error(*error),
            Self::Busy => ErrorClass::Busy,
            Self::Device | Self::Serial(_) | Self::BusNumberAndAddressNotFound { .. } => {
                ErrorClass::Unavailable
            }
            Self::BusNumberAndAddressUnsupportedDevice { .. }
            | Self::BusNumberAndAddressUnexpectedIds { .. } => ErrorClass::Unsupported,
            Self::ConfigurationSizes
            | Self::ConfigurationBounds
            | Self::ContextMismatch
            | Self::RingContextPoisoned
            | Self::RingStateOutOfBounds { .. }
            | Self::BufferLengthExceedsCapacity { .. }
            | Self::TransferIndexOutOfBounds { .. }
            | Self::UnexpectedTransferCallback { .. }
            | Self::UnknownTransferStatus { .. }
            | Self::InvalidTransferLength { .. }
            | Self::BufferViewAlreadyActive
            | Self::EventLoopPanicked
            | Self::EventLoopSpawn
            | Self::TransferCallbackPanicked
            | Self::Overflow
            | Self::Mismatch { .. }
            | Self::MismatchAny { .. } => ErrorClass::Communication,
        }
    }
}

#[derive(thiserror::Error, Debug, Clone)]
pub enum Error {
    #[error(transparent)]
    Rusb(#[from] rusb::Error),

    #[error("device with serial not found")]
    Serial(String),

    #[error("there is no device on bus {bus_number} at address {address}")]
    BusNumberAndAddressNotFound { bus_number: u8, address: u8 },

    #[error("unsupported device on bus {bus_number} at address {address}")]
    BusNumberAndAddressUnsupportedDevice { bus_number: u8, address: u8 },

    #[error("could not access device on bus {bus_number} at address {address} ({error:?})")]
    BusNumberAndAddressAccessError {
        bus_number: u8,
        address: u8,
        #[source]
        error: rusb::Error,
    },

    #[error("the device on bus {bus_number} at address {address} has an unsupported VID:PID ({vendor_id:04X}:{product_id:04X})")]
    BusNumberAndAddressUnexpectedIds {
        bus_number: u8,
        address: u8,
        vendor_id: u16,
        product_id: u16,
    },

    #[error("device not found")]
    Device,

    #[error("ring size is smaller than or equal to transfer queue size")]
    ConfigurationSizes,

    #[error(
        "buffer length and transfer queue length must be positive and fit in the transfer API"
    )]
    ConfigurationBounds,

    #[error("the device handle and event loop use different USB contexts")]
    ContextMismatch,

    #[error("the ring context mutex is poisoned")]
    RingContextPoisoned,

    #[error("ring state index {index} is out of bounds for length {length}")]
    RingStateOutOfBounds { index: usize, length: usize },

    #[error("buffer length {length} exceeds capacity {capacity}")]
    BufferLengthExceedsCapacity { length: usize, capacity: usize },

    #[error("transfer index {index} is out of bounds for length {length}")]
    TransferIndexOutOfBounds { index: usize, length: usize },

    #[error("transfer callback received for a {state:?} transfer")]
    UnexpectedTransferCallback { state: TransferStatus },

    #[error("unknown libusb transfer status {status}")]
    UnknownTransferStatus { status: i32 },

    #[error("invalid transfer length {actual_length} for buffer capacity {capacity}")]
    InvalidTransferLength { actual_length: i32, capacity: usize },

    #[error("a buffer view is already active")]
    BufferViewAlreadyActive,

    #[error("the USB event loop thread panicked")]
    EventLoopPanicked,

    #[error("could not spawn the USB event loop thread")]
    EventLoopSpawn,

    #[error("the USB transfer callback panicked")]
    TransferCallbackPanicked,

    #[error("ring overflow")]
    Overflow,

    #[error("control transfer error (expected {expected:?}, read {read:?})")]
    Mismatch { expected: Vec<u8>, read: Vec<u8> },

    #[error("control transfer error (expected one of {expected:?}, read {read:?})")]
    MismatchAny {
        expected: Vec<Vec<u8>>,
        read: Vec<u8>,
    },

    #[error("the device is already used by another program")]
    Busy,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum Speed {
    Unknown,
    Low,
    Full,
    High,
    Super,
    SuperPlus,
}

impl From<rusb::Speed> for Speed {
    fn from(speed: rusb::Speed) -> Self {
        match speed {
            rusb::Speed::Low => Self::Low,
            rusb::Speed::Full => Self::Full,
            rusb::Speed::High => Self::High,
            rusb::Speed::Super => Self::Super,
            rusb::Speed::SuperPlus => Self::SuperPlus,
            _ => Self::Unknown,
        }
    }
}

impl std::fmt::Display for Speed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => write!(formatter, "USB Unknown speed"),
            Self::Low => write!(formatter, "USB 1.0 Low Speed (1.5 Mb/s)"),
            Self::Full => write!(formatter, "USB 1.1 Full Speed (12 Mb/s)"),
            Self::High => write!(formatter, "USB 2.0 High Speed (480 Mb/s)"),
            Self::Super => write!(formatter, "USB 3.0 SuperSpeed (5.0 Gb/s)"),
            Self::SuperPlus => write!(formatter, "USB 3.1 SuperSpeed+ (10.0 Gb/s)"),
        }
    }
}

pub fn assert_control_transfer(
    handle: &rusb::DeviceHandle<rusb::Context>,
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    expected_buffer: &[u8],
    timeout: std::time::Duration,
) -> Result<(), Error> {
    let mut buffer = vec![0; expected_buffer.len()];
    let read = handle.read_control(request_type, request, value, index, &mut buffer, timeout)?;
    buffer.truncate(read);
    if expected_buffer == buffer.as_slice() {
        Ok(())
    } else {
        Err(Error::Mismatch {
            expected: Vec::from(expected_buffer),
            read: buffer,
        })
    }
}

pub fn assert_string_descriptor_any(
    handle: &rusb::DeviceHandle<rusb::Context>,
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    expected_buffers: &[&[u8]],
    timeout: std::time::Duration,
) -> Result<(), Error> {
    let mut buffer = vec![
        0;
        expected_buffers
            .iter()
            .fold(0, |maximum, expected_buffer| maximum
                .max(expected_buffer.len())
                + 2)
    ];
    let read = handle.read_control(request_type, request, value, index, &mut buffer, timeout)?;
    buffer.truncate(read);
    let mut matched = false;
    if let Some(descriptor) = buffer.get(2..) {
        for expected_buffer in expected_buffers {
            if *expected_buffer == descriptor {
                matched = true;
                break;
            }
        }
    }
    if matched {
        return Ok(());
    }
    let read = if buffer.len() >= 2 {
        buffer.split_off(2)
    } else {
        buffer
    };
    Err(Error::MismatchAny {
        expected: expected_buffers
            .iter()
            .map(|expected_buffer| Vec::from(*expected_buffer))
            .collect(),
        read,
    })
}

extern "system" {
    pub fn libusb_dev_mem_alloc(
        dev_handle: *mut libusb1_sys::libusb_device_handle,
        length: libc::ssize_t,
    ) -> *mut libc::c_uchar;

    pub fn libusb_dev_mem_free(
        dev_handle: *mut libusb1_sys::libusb_device_handle,
        buffer: *mut libc::c_uchar,
        length: libc::ssize_t,
    ) -> *mut libc::c_int;
}

struct BufferData(std::ptr::NonNull<u8>);

unsafe impl Send for BufferData {}
unsafe impl Sync for BufferData {}

impl BufferData {
    fn as_ptr(&self) -> *mut u8 {
        self.0.as_ptr()
    }
}

struct Buffer {
    system_time: std::time::SystemTime,
    instant: std::time::Instant,
    first_after_overflow: bool,
    data: BufferData,
    length: usize,
    capacity: usize,
    dma: bool,
}

pub struct EventLoop {
    context: rusb::Context,
    running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    thread_error_reporter: Box<dyn Fn(Error) + Send + Sync>,
}

#[derive(Debug, Clone, Copy)]
pub struct Overflow(());

impl EventLoop {
    pub fn new<IntoError, IntoWarning>(
        flag: flag::Flag<IntoError, IntoWarning>,
    ) -> Result<Self, Error>
    where
        IntoError: From<Error> + Clone + Send + 'static,
        IntoWarning: From<Overflow> + Clone + Send + 'static,
    {
        let context = rusb::Context::new()?;
        let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let thread_running = running.clone();
        let thread_context = context.clone();
        let thread_error_flag = flag.clone();
        let thread = match std::thread::Builder::new()
            .name("usb-event-loop".into())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    while thread_running.load(std::sync::atomic::Ordering::Acquire) {
                        if let Err(handle_events_error) = thread_context.handle_events(None) {
                            if !thread_running.load(std::sync::atomic::Ordering::Acquire) {
                                break;
                            }
                            flag.store_error_if_not_set(Error::from(handle_events_error));
                        }
                    }
                }));
                if outcome.is_err() {
                    flag.store_error_if_not_set(Error::EventLoopPanicked);
                }
            }) {
            Ok(thread) => thread,
            Err(_) => return Err(Error::EventLoopSpawn),
        };
        let thread_error_reporter: Box<dyn Fn(Error) + Send + Sync> =
            Box::new(move |error: Error| {
                thread_error_flag.store_error_if_not_set(error);
            });
        Ok(Self {
            context,
            running,
            thread: Some(thread),
            thread_error_reporter,
        })
    }

    pub fn context(&self) -> &rusb::Context {
        &self.context
    }
}

impl Drop for EventLoop {
    fn drop(&mut self) {
        self.running
            .store(false, std::sync::atomic::Ordering::Release);
        self.context.interrupt_handle_events();
        if let Some(thread) = self.thread.take() {
            let panicked = thread.join().is_err();
            if panicked {
                (self.thread_error_reporter)(Error::EventLoopPanicked);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferStatus {
    Active,
    Complete,
    Cancelling,
    Deallocated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransferTransitionError {
    Invalid,
}

impl TransferStatus {
    fn transition_to(&mut self, next: TransferStatus) -> Result<(), TransferTransitionError> {
        let allowed = matches!(
            (*self, next),
            (Self::Active, Self::Complete)
                | (Self::Active, Self::Cancelling)
                | (Self::Cancelling, Self::Complete)
                | (Self::Complete, Self::Deallocated)
        );
        if allowed {
            *self = next;
            Ok(())
        } else {
            Err(TransferTransitionError::Invalid)
        }
    }

    fn complete(&mut self) -> Result<(), TransferTransitionError> {
        self.transition_to(Self::Complete)
    }

    fn cancel(&mut self) -> Result<(), TransferTransitionError> {
        self.transition_to(Self::Cancelling)
    }

    fn deallocate(&mut self) -> Result<(), TransferTransitionError> {
        self.transition_to(Self::Deallocated)
    }
}

#[derive(Clone)]
pub struct WriteRange {
    pub start: usize,
    pub end: usize,
    pub ring_length: usize,
}

fn next_ring_index(index: usize, ring_length: usize) -> usize {
    if ring_length == 0 {
        return 0;
    }
    index.wrapping_add(1) % ring_length
}

fn previous_ring_index(index: usize, ring_length: usize) -> usize {
    if ring_length == 0 {
        return 0;
    }
    let normalized = index % ring_length;
    if normalized == 0 {
        ring_length - 1
    } else {
        normalized - 1
    }
}

fn ring_span(start: usize, end: usize, ring_length: usize) -> Option<usize> {
    if ring_length == 0 || start >= ring_length || end >= ring_length {
        return None;
    }
    let value = end
        .checked_add(ring_length)?
        .checked_sub(1)?
        .checked_sub(start)?;
    Some(value % ring_length)
}

impl WriteRange {
    fn increment_start(&mut self) {
        self.start = next_ring_index(self.start, self.ring_length);
    }

    fn increment_end(&mut self) {
        self.end = next_ring_index(self.end, self.ring_length);
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Clutch {
    Disengaged,
    Engaged,
}

struct RingContext {
    read: usize,
    write_range: WriteRange,
    transfer_statuses: Vec<TransferStatus>,
    buffers: Vec<Buffer>,
    freewheel_buffers: Vec<Buffer>,
    clutch: Clutch,
}

struct SharedRingContext {
    on_error: Box<dyn Fn(Error) + Send + Sync + 'static>,
    on_overflow: Box<dyn Fn(Overflow) + Send + Sync + 'static>,
    shared: std::sync::Mutex<RingContext>,
    shared_condvar: std::sync::Condvar,
}

fn lock_ring_context_recovering(
    mutex: &std::sync::Mutex<RingContext>,
) -> (std::sync::MutexGuard<'_, RingContext>, bool) {
    match mutex.lock() {
        Ok(guard) => (guard, false),
        Err(poisoned) => (poisoned.into_inner(), true),
    }
}

struct LibusbTransfer(std::ptr::NonNull<libusb1_sys::libusb_transfer>);

unsafe impl Send for LibusbTransfer {}

impl LibusbTransfer {
    unsafe fn as_mut(&mut self) -> &mut libusb1_sys::libusb_transfer {
        self.0.as_mut()
    }

    fn as_ptr(&self) -> *mut libusb1_sys::libusb_transfer {
        self.0.as_ptr()
    }
}

pub struct Ring {
    transfers: Vec<LibusbTransfer>,
    handle: std::sync::Arc<rusb::DeviceHandle<rusb::Context>>,
    active_buffer_view: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[allow(dead_code)]
    event_loop: std::sync::Arc<EventLoop>,
    context: std::sync::Arc<SharedRingContext>,
}

unsafe impl Send for Ring {}
unsafe impl Sync for Ring {}

pub enum TransferType {
    Control(std::time::Duration),
    Isochronous {
        endpoint: u8,
        packets: u32,
        timeout: std::time::Duration,
    },
    Bulk {
        endpoint: u8,
        timeout: std::time::Duration,
    },
    Interrupt {
        endpoint: u8,
        timeout: std::time::Duration,
    },
    BulkStream {
        endpoint: u8,
        stream_id: u32,
        timeout: std::time::Duration,
    },
}

pub struct TransferProperties {
    pub transfer_type: TransferType,
    pub timeout: std::time::Duration,
}

enum TransferClutch {
    Disengaged,
    DisengagedFirst,
    Engaged,
}

struct TransferContext {
    ring: std::sync::Arc<SharedRingContext>,
    transfer_index: usize,
    clutch: TransferClutch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibusbTransferStatus {
    Completed,
    Error,
    TimedOut,
    Cancelled,
    Stall,
    NoDevice,
    Overflow,
    Unknown(i32),
}

impl LibusbTransferStatus {
    fn from_raw(status: i32) -> Self {
        match status {
            libusb1_sys::constants::LIBUSB_TRANSFER_COMPLETED => Self::Completed,
            libusb1_sys::constants::LIBUSB_TRANSFER_ERROR => Self::Error,
            libusb1_sys::constants::LIBUSB_TRANSFER_TIMED_OUT => Self::TimedOut,
            libusb1_sys::constants::LIBUSB_TRANSFER_CANCELLED => Self::Cancelled,
            libusb1_sys::constants::LIBUSB_TRANSFER_STALL => Self::Stall,
            libusb1_sys::constants::LIBUSB_TRANSFER_NO_DEVICE => Self::NoDevice,
            libusb1_sys::constants::LIBUSB_TRANSFER_OVERFLOW => Self::Overflow,
            other => Self::Unknown(other),
        }
    }

    fn terminating_error(self) -> rusb::Error {
        match self {
            Self::Error | Self::Cancelled => rusb::Error::Io,
            Self::Stall => rusb::Error::Pipe,
            Self::NoDevice => rusb::Error::NoDevice,
            Self::Overflow => rusb::Error::Overflow,
            Self::Completed | Self::TimedOut | Self::Unknown(_) => rusb::Error::Other,
        }
    }
}

struct TransferCallbackOutcome {
    resubmit: bool,
    error: Option<Error>,
    overflow: bool,
}

impl TransferCallbackOutcome {
    fn completed(resubmit: bool, overflow: bool) -> Self {
        Self {
            resubmit,
            error: None,
            overflow,
        }
    }

    fn aborted(error: Error) -> Self {
        Self {
            resubmit: false,
            error: Some(error),
            overflow: false,
        }
    }
}

fn validate_transfer_length(actual_length: i32, capacity: usize) -> Result<usize, Error> {
    if actual_length < 0 {
        return Err(Error::InvalidTransferLength {
            actual_length,
            capacity,
        });
    }
    let length = actual_length as usize;
    if length > capacity {
        return Err(Error::InvalidTransferLength {
            actual_length,
            capacity,
        });
    }
    Ok(length)
}

fn settle_transition(result: Result<(), TransferTransitionError>) {
    match result {
        Ok(()) => (),
        Err(TransferTransitionError::Invalid) => (),
    }
}

fn mark_transfer_complete(shared: &mut RingContext, index: usize) {
    if let Some(status) = shared.transfer_statuses.get_mut(index) {
        settle_transition(status.complete());
    }
}

fn engage_clutch_and_complete(
    shared: &mut RingContext,
    transfer_index: usize,
    clutch: &mut TransferClutch,
) {
    shared.clutch = Clutch::Engaged;
    *clutch = TransferClutch::Disengaged;
    mark_transfer_complete(shared, transfer_index);
}

fn record_active_buffer(
    shared: &mut RingContext,
    transfer: &libusb1_sys::libusb_transfer,
    system_time: std::time::SystemTime,
    now: std::time::Instant,
    first_after_overflow: bool,
) -> Result<(), Error> {
    let active_buffer = shared.write_range.start;
    let Some(buffer) = shared.buffers.get_mut(active_buffer) else {
        return Err(Error::RingStateOutOfBounds {
            index: active_buffer,
            length: shared.buffers.len(),
        });
    };
    let length = validate_transfer_length(transfer.actual_length, buffer.capacity)?;
    buffer.system_time = system_time;
    buffer.instant = now;
    buffer.first_after_overflow = first_after_overflow;
    buffer.length = length;
    shared.write_range.increment_start();
    Ok(())
}

fn process_transfer_callback(
    transfer: &mut libusb1_sys::libusb_transfer,
    context: &mut TransferContext,
    system_time: std::time::SystemTime,
    now: std::time::Instant,
) -> TransferCallbackOutcome {
    let transfer_index = context.transfer_index;
    let (mut shared, poisoned) = lock_ring_context_recovering(&context.ring.shared);
    if poisoned {
        mark_transfer_complete(&mut shared, transfer_index);
        return TransferCallbackOutcome::aborted(Error::RingContextPoisoned);
    }
    let Some(current_status) = shared.transfer_statuses.get(transfer_index).copied() else {
        return TransferCallbackOutcome::aborted(Error::TransferIndexOutOfBounds {
            index: transfer_index,
            length: shared.transfer_statuses.len(),
        });
    };
    let transfer_status = LibusbTransferStatus::from_raw(transfer.status);
    match current_status {
        TransferStatus::Active => match transfer_status {
            LibusbTransferStatus::Completed | LibusbTransferStatus::TimedOut => {
                let mut record_error = None;
                if !matches!(context.clutch, TransferClutch::Engaged) {
                    let first_after_overflow =
                        matches!(context.clutch, TransferClutch::DisengagedFirst);
                    match record_active_buffer(
                        &mut shared,
                        transfer,
                        system_time,
                        now,
                        first_after_overflow,
                    ) {
                        Ok(()) => context.ring.shared_condvar.notify_one(),
                        Err(error) => record_error = Some(error),
                    }
                }
                if let Some(error) = record_error {
                    engage_clutch_and_complete(&mut shared, transfer_index, &mut context.clutch);
                    return TransferCallbackOutcome::aborted(error);
                }
                let mut overflow = false;
                if shared.write_range.end == shared.read {
                    if matches!(shared.clutch, Clutch::Disengaged) {
                        shared.clutch = Clutch::Engaged;
                        overflow = true;
                    }
                    context.clutch = TransferClutch::Engaged;
                    let Some(freewheel_buffer) = shared.freewheel_buffers.get(transfer_index)
                    else {
                        let length = shared.freewheel_buffers.len();
                        engage_clutch_and_complete(
                            &mut shared,
                            transfer_index,
                            &mut context.clutch,
                        );
                        return TransferCallbackOutcome::aborted(Error::RingStateOutOfBounds {
                            index: transfer_index,
                            length,
                        });
                    };
                    let Ok(length) = i32::try_from(freewheel_buffer.capacity) else {
                        engage_clutch_and_complete(
                            &mut shared,
                            transfer_index,
                            &mut context.clutch,
                        );
                        return TransferCallbackOutcome::aborted(Error::ConfigurationBounds);
                    };
                    transfer.buffer = freewheel_buffer.data.as_ptr();
                    transfer.length = length;
                } else {
                    match shared.clutch {
                        Clutch::Disengaged => {
                            context.clutch = TransferClutch::Disengaged;
                        }
                        Clutch::Engaged => {
                            shared.clutch = Clutch::Disengaged;
                            context.clutch = TransferClutch::DisengagedFirst;
                        }
                    }
                    let write_index = shared.write_range.end;
                    let Some(buffer) = shared.buffers.get(write_index) else {
                        let length = shared.buffers.len();
                        engage_clutch_and_complete(
                            &mut shared,
                            transfer_index,
                            &mut context.clutch,
                        );
                        return TransferCallbackOutcome::aborted(Error::RingStateOutOfBounds {
                            index: write_index,
                            length,
                        });
                    };
                    let Ok(length) = i32::try_from(buffer.capacity) else {
                        engage_clutch_and_complete(
                            &mut shared,
                            transfer_index,
                            &mut context.clutch,
                        );
                        return TransferCallbackOutcome::aborted(Error::ConfigurationBounds);
                    };
                    transfer.buffer = buffer.data.as_ptr();
                    transfer.length = length;
                    shared.write_range.increment_end();
                }
                TransferCallbackOutcome::completed(true, overflow)
            }
            LibusbTransferStatus::Error
            | LibusbTransferStatus::Cancelled
            | LibusbTransferStatus::Stall
            | LibusbTransferStatus::NoDevice
            | LibusbTransferStatus::Overflow => {
                let mut record_error = None;
                if !matches!(context.clutch, TransferClutch::Engaged) {
                    let first_after_overflow = shared
                        .buffers
                        .get(shared.write_range.start)
                        .map(|buffer| buffer.first_after_overflow)
                        .unwrap_or(false);
                    match record_active_buffer(
                        &mut shared,
                        transfer,
                        system_time,
                        now,
                        first_after_overflow,
                    ) {
                        Ok(()) => context.ring.shared_condvar.notify_one(),
                        Err(error) => record_error = Some(error),
                    }
                }
                engage_clutch_and_complete(&mut shared, transfer_index, &mut context.clutch);
                match record_error {
                    Some(error) => TransferCallbackOutcome::aborted(error),
                    None => TransferCallbackOutcome::aborted(Error::from(
                        transfer_status.terminating_error(),
                    )),
                }
            }
            LibusbTransferStatus::Unknown(status) => {
                engage_clutch_and_complete(&mut shared, transfer_index, &mut context.clutch);
                TransferCallbackOutcome::aborted(Error::UnknownTransferStatus { status })
            }
        },
        TransferStatus::Cancelling => match transfer_status {
            LibusbTransferStatus::Completed
            | LibusbTransferStatus::TimedOut
            | LibusbTransferStatus::Error
            | LibusbTransferStatus::Cancelled
            | LibusbTransferStatus::Stall
            | LibusbTransferStatus::NoDevice
            | LibusbTransferStatus::Overflow => {
                let mut record_error = None;
                if !matches!(context.clutch, TransferClutch::Engaged) {
                    let first_after_overflow = shared
                        .buffers
                        .get(shared.write_range.start)
                        .map(|buffer| buffer.first_after_overflow)
                        .unwrap_or(false);
                    match record_active_buffer(
                        &mut shared,
                        transfer,
                        system_time,
                        now,
                        first_after_overflow,
                    ) {
                        Ok(()) => context.ring.shared_condvar.notify_one(),
                        Err(error) => record_error = Some(error),
                    }
                }
                engage_clutch_and_complete(&mut shared, transfer_index, &mut context.clutch);
                match record_error {
                    Some(error) => TransferCallbackOutcome::aborted(error),
                    None => TransferCallbackOutcome::completed(false, false),
                }
            }
            LibusbTransferStatus::Unknown(status) => {
                engage_clutch_and_complete(&mut shared, transfer_index, &mut context.clutch);
                TransferCallbackOutcome::aborted(Error::UnknownTransferStatus { status })
            }
        },
        TransferStatus::Complete | TransferStatus::Deallocated => {
            TransferCallbackOutcome::aborted(Error::UnexpectedTransferCallback {
                state: current_status,
            })
        }
    }
}

fn mark_transfer_complete_after_submit_failure(context: &TransferContext) {
    let (mut shared, _) = lock_ring_context_recovering(&context.ring.shared);
    mark_transfer_complete(&mut shared, context.transfer_index);
}

fn rusb_error_from_libusb_status(status: i32) -> rusb::Error {
    match status {
        libusb1_sys::constants::LIBUSB_ERROR_IO => rusb::Error::Io,
        libusb1_sys::constants::LIBUSB_ERROR_INVALID_PARAM => rusb::Error::InvalidParam,
        libusb1_sys::constants::LIBUSB_ERROR_ACCESS => rusb::Error::Access,
        libusb1_sys::constants::LIBUSB_ERROR_NO_DEVICE => rusb::Error::NoDevice,
        libusb1_sys::constants::LIBUSB_ERROR_NOT_FOUND => rusb::Error::NotFound,
        libusb1_sys::constants::LIBUSB_ERROR_BUSY => rusb::Error::Busy,
        libusb1_sys::constants::LIBUSB_ERROR_TIMEOUT => rusb::Error::Timeout,
        libusb1_sys::constants::LIBUSB_ERROR_OVERFLOW => rusb::Error::Overflow,
        libusb1_sys::constants::LIBUSB_ERROR_PIPE => rusb::Error::Pipe,
        libusb1_sys::constants::LIBUSB_ERROR_INTERRUPTED => rusb::Error::Interrupted,
        libusb1_sys::constants::LIBUSB_ERROR_NO_MEM => rusb::Error::NoMem,
        libusb1_sys::constants::LIBUSB_ERROR_NOT_SUPPORTED => rusb::Error::NotSupported,
        _ => rusb::Error::Other,
    }
}

fn contain_panic<T>(outcome: std::thread::Result<T>) {
    if let Err(panic) = outcome {
        std::mem::drop(panic);
    }
}

fn handle_usb_transfer_callback(transfer_pointer: *mut libusb1_sys::libusb_transfer) {
    if transfer_pointer.is_null() {
        return;
    }
    let context_pointer = unsafe { (*transfer_pointer).user_data } as *mut TransferContext;
    if context_pointer.is_null() {
        return;
    }
    let context = unsafe { &mut *context_pointer };
    let system_time = std::time::SystemTime::now();
    let now = std::time::Instant::now();
    let outcome = {
        let transfer = unsafe { &mut *transfer_pointer };
        process_transfer_callback(transfer, context, system_time, now)
    };
    let TransferCallbackOutcome {
        resubmit,
        error,
        overflow,
    } = outcome;
    if overflow {
        contain_panic(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || {
                (context.ring.on_overflow)(Overflow(()));
            },
        )));
    }
    if let Some(error) = error {
        contain_panic(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || {
                (context.ring.on_error)(error);
            },
        )));
    }
    if resubmit {
        let submit_status = unsafe { libusb1_sys::libusb_submit_transfer(transfer_pointer) };
        if submit_status != 0 {
            unsafe {
                (*transfer_pointer).flags = 0;
            }
            mark_transfer_complete_after_submit_failure(context);
            let error = Error::from(rusb_error_from_libusb_status(submit_status));
            contain_panic(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || {
                    (context.ring.on_error)(error);
                },
            )));
        }
    }
}

fn handle_usb_transfer_callback_panic(transfer_pointer: *mut libusb1_sys::libusb_transfer) {
    if transfer_pointer.is_null() {
        return;
    }
    let transfer = unsafe { &*transfer_pointer };
    let context_pointer = transfer.user_data as *mut TransferContext;
    if context_pointer.is_null() {
        return;
    }
    let context = unsafe { &*context_pointer };
    mark_transfer_complete_after_submit_failure(context);
    contain_panic(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || {
            (context.ring.on_error)(Error::TransferCallbackPanicked);
        },
    )));
}

#[no_mangle]
extern "system" fn usb_transfer_callback(transfer_pointer: *mut libusb1_sys::libusb_transfer) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        handle_usb_transfer_callback(transfer_pointer);
    }));
    if outcome.is_err() {
        handle_usb_transfer_callback_panic(transfer_pointer);
    }
}

fn free_buffer_data(handle_raw: *mut libusb1_sys::libusb_device_handle, buffer: &Buffer) {
    if buffer.dma {
        unsafe {
            libusb_dev_mem_free(
                handle_raw,
                buffer.data.as_ptr() as *mut libc::c_uchar,
                buffer.capacity as libc::ssize_t,
            );
        }
    } else if let Ok(layout) = std::alloc::Layout::from_size_align(buffer.capacity, 1) {
        unsafe {
            std::alloc::dealloc(buffer.data.as_ptr(), layout);
        }
    }
}

fn free_buffers(
    handle_raw: *mut libusb1_sys::libusb_device_handle,
    buffers: &[Buffer],
    freewheel_buffers: &[Buffer],
) {
    for buffer in buffers {
        free_buffer_data(handle_raw, buffer);
    }
    for buffer in freewheel_buffers {
        free_buffer_data(handle_raw, buffer);
    }
}

fn free_libusb_transfer(transfer: &mut LibusbTransfer) {
    unsafe {
        let context = transfer.as_mut().user_data as *mut TransferContext;
        if !context.is_null() {
            drop(Box::from_raw(context));
        }
        libusb1_sys::libusb_free_transfer(transfer.as_ptr());
    }
}

impl Ring {
    pub fn new<OnError, OnOverflow>(
        handle: std::sync::Arc<rusb::DeviceHandle<rusb::Context>>,
        configuration: &Configuration,
        on_error: OnError,
        on_overflow: OnOverflow,
        event_loop: std::sync::Arc<EventLoop>,
        transfer_type: TransferType,
    ) -> Result<Self, Error>
    where
        OnError: Fn(Error) + Send + Sync + 'static,
        OnOverflow: Fn(Overflow) + Send + Sync + 'static,
    {
        if handle.context() != event_loop.context() {
            return Err(Error::ContextMismatch);
        }
        if configuration.ring_length <= configuration.transfer_queue_length {
            return Err(Error::ConfigurationSizes);
        }
        if configuration.transfer_queue_length == 0
            || configuration.buffer_length == 0
            || configuration.buffer_length > i32::MAX as usize
            || configuration
                .ring_length
                .checked_add(configuration.transfer_queue_length)
                .is_none()
        {
            return Err(Error::ConfigurationBounds);
        }
        let total_buffers = configuration.ring_length + configuration.transfer_queue_length;
        let layout = match std::alloc::Layout::from_size_align(configuration.buffer_length, 1) {
            Ok(layout) => layout,
            Err(_) => return Err(Error::ConfigurationBounds),
        };
        let mut buffers = Vec::new();
        buffers.reserve_exact(configuration.ring_length);
        let mut freewheel_buffers = Vec::new();
        freewheel_buffers.reserve_exact(configuration.transfer_queue_length);
        for index in 0..total_buffers {
            let dma_buffer = if configuration.allow_dma {
                unsafe {
                    libusb_dev_mem_alloc(
                        handle.as_raw(),
                        configuration.buffer_length as libc::ssize_t,
                    )
                }
            } else {
                std::ptr::null_mut()
            };
            let (data, dma) = if let Some(data) = std::ptr::NonNull::new(dma_buffer) {
                (data, true)
            } else {
                let allocation = unsafe { std::alloc::alloc(layout) };
                let Some(data) = std::ptr::NonNull::new(allocation) else {
                    free_buffers(handle.as_raw(), &buffers, &freewheel_buffers);
                    return Err(rusb::Error::NoMem.into());
                };
                (data, false)
            };
            let buffer = Buffer {
                system_time: std::time::SystemTime::now(),
                instant: std::time::Instant::now(),
                first_after_overflow: false,
                data: BufferData(data),
                length: 0,
                capacity: configuration.buffer_length,
                dma,
            };
            if index < configuration.ring_length {
                buffers.push(buffer);
            } else {
                freewheel_buffers.push(buffer);
            }
        }
        let mut transfer_statuses = Vec::new();
        transfer_statuses.reserve_exact(configuration.transfer_queue_length);
        for _ in 0..configuration.transfer_queue_length {
            transfer_statuses.push(TransferStatus::Active);
        }
        let context = std::sync::Arc::new(SharedRingContext {
            on_error: Box::new(on_error),
            on_overflow: Box::new(on_overflow),
            shared: std::sync::Mutex::new(RingContext {
                read: buffers.len() - 1,
                write_range: WriteRange {
                    start: 0,
                    end: configuration.transfer_queue_length,
                    ring_length: configuration.ring_length,
                },
                transfer_statuses,
                buffers,
                freewheel_buffers,
                clutch: Clutch::Disengaged,
            }),
            shared_condvar: std::sync::Condvar::new(),
        });
        let mut transfers: Vec<LibusbTransfer> = Vec::new();
        transfers.reserve_exact(configuration.transfer_queue_length);
        let (shared, _) = lock_ring_context_recovering(&context.shared);
        for index in 0..configuration.transfer_queue_length {
            let mut transfer =
                match std::ptr::NonNull::new(unsafe { libusb1_sys::libusb_alloc_transfer(0) }) {
                    Some(transfer) => LibusbTransfer(transfer),
                    None => {
                        for transfer in transfers.iter_mut() {
                            free_libusb_transfer(transfer);
                        }
                        free_buffers(handle.as_raw(), &shared.buffers, &shared.freewheel_buffers);
                        return Err(rusb::Error::NoMem.into());
                    }
                };
            let transfer_context = Box::new(TransferContext {
                ring: context.clone(),
                transfer_index: index,
                clutch: TransferClutch::Disengaged,
            });
            let transfer_context_pointer = Box::into_raw(transfer_context);
            let Some(buffer) = shared.buffers.get(index) else {
                unsafe {
                    drop(Box::from_raw(transfer_context_pointer));
                }
                free_libusb_transfer(&mut transfer);
                for transfer in transfers.iter_mut() {
                    free_libusb_transfer(transfer);
                }
                free_buffers(handle.as_raw(), &shared.buffers, &shared.freewheel_buffers);
                return Err(Error::RingStateOutOfBounds {
                    index,
                    length: shared.buffers.len(),
                });
            };
            match transfer_type {
                TransferType::Control(timeout) => unsafe {
                    libusb1_sys::libusb_fill_control_transfer(
                        transfer.as_ptr(),
                        handle.as_raw(),
                        buffer.data.as_ptr(),
                        usb_transfer_callback,
                        transfer_context_pointer as *mut libc::c_void,
                        timeout.as_millis() as libc::c_uint,
                    )
                },

                TransferType::Isochronous {
                    endpoint,
                    packets,
                    timeout,
                } => unsafe {
                    libusb1_sys::libusb_fill_iso_transfer(
                        transfer.as_ptr(),
                        handle.as_raw(),
                        endpoint,
                        buffer.data.as_ptr(),
                        buffer.capacity as libc::c_int,
                        packets as libc::c_int,
                        usb_transfer_callback,
                        transfer_context_pointer as *mut libc::c_void,
                        timeout.as_millis() as libc::c_uint,
                    )
                },

                TransferType::Bulk { endpoint, timeout } => unsafe {
                    libusb1_sys::libusb_fill_bulk_transfer(
                        transfer.as_ptr(),
                        handle.as_raw(),
                        endpoint,
                        buffer.data.as_ptr(),
                        buffer.capacity as libc::c_int,
                        usb_transfer_callback,
                        transfer_context_pointer as *mut libc::c_void,
                        timeout.as_millis() as libc::c_uint,
                    )
                },

                TransferType::Interrupt { endpoint, timeout } => unsafe {
                    libusb1_sys::libusb_fill_interrupt_transfer(
                        transfer.as_ptr(),
                        handle.as_raw(),
                        endpoint,
                        buffer.data.as_ptr(),
                        buffer.capacity as libc::c_int,
                        usb_transfer_callback,
                        transfer_context_pointer as *mut libc::c_void,
                        timeout.as_millis() as libc::c_uint,
                    )
                },

                TransferType::BulkStream {
                    endpoint,
                    stream_id,
                    timeout,
                } => unsafe {
                    libusb1_sys::libusb_fill_bulk_stream_transfer(
                        transfer.as_ptr(),
                        handle.as_raw(),
                        endpoint,
                        stream_id,
                        buffer.data.as_ptr(),
                        buffer.capacity as libc::c_int,
                        usb_transfer_callback,
                        transfer_context_pointer as *mut libc::c_void,
                        timeout.as_millis() as libc::c_uint,
                    )
                },
            }
            unsafe {
                transfer.as_mut().flags = 0;
            }
            transfers.push(transfer);
        }
        drop(shared);
        let result = Self {
            transfers,
            handle,
            active_buffer_view: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            event_loop,
            context,
        };
        for (index, transfer) in result.transfers.iter().enumerate() {
            match unsafe { libusb1_sys::libusb_submit_transfer(transfer.as_ptr()) } {
                0 => (),
                submit_transfer_status => {
                    {
                        let (mut shared, _) = lock_ring_context_recovering(&result.context.shared);
                        for rest_index in index..result.transfers.len() {
                            if let Some(status) = shared.transfer_statuses.get_mut(rest_index) {
                                settle_transition(status.complete());
                            }
                        }
                    }
                    return Err(rusb_error_from_libusb_status(submit_transfer_status).into());
                }
            }
        }
        Ok(result)
    }
}

pub struct BufferView<'a> {
    pub system_time: std::time::SystemTime,
    pub instant: std::time::Instant,
    pub first_after_overflow: bool,
    pub slice: &'a [u8],
    pub read: usize,
    pub write_range: WriteRange,
    pub clutch: Clutch,
    active: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl BufferView<'_> {
    pub fn backlog(&self) -> usize {
        let result = ring_span(
            self.read,
            self.write_range.start,
            self.write_range.ring_length,
        )
        .unwrap_or(0);
        if matches!(self.clutch, Clutch::Engaged) && result == 0 {
            self.write_range.ring_length
        } else {
            result
        }
    }

    pub fn delay(&self) -> std::time::Duration {
        self.instant.elapsed()
    }
}

impl Drop for BufferView<'_> {
    fn drop(&mut self) {
        self.active
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

struct NextBuffer {
    system_time: std::time::SystemTime,
    instant: std::time::Instant,
    first_after_overflow: bool,
    data: *mut u8,
    length: usize,
    read: usize,
    write_range: WriteRange,
    clutch: Clutch,
}

fn next_buffer(
    context: &SharedRingContext,
    start: std::time::Instant,
    duration: &std::time::Duration,
) -> Result<Option<NextBuffer>, Error> {
    let (mut shared, poisoned) = lock_ring_context_recovering(&context.shared);
    if poisoned {
        return Err(Error::RingContextPoisoned);
    }
    loop {
        let ring_length = shared.buffers.len();
        if ring_length == 0 || shared.transfer_statuses.is_empty() {
            return Err(Error::RingStateOutOfBounds {
                index: 0,
                length: ring_length,
            });
        }
        shared.read = next_ring_index(shared.read, ring_length);
        loop {
            let backlog = ring_span(shared.read, shared.write_range.end, ring_length).ok_or(
                Error::RingStateOutOfBounds {
                    index: shared.read,
                    length: ring_length,
                },
            )?;
            if backlog >= shared.transfer_statuses.len() {
                break;
            }
            let elapsed = start.elapsed();
            if &elapsed >= duration {
                shared.read = previous_ring_index(shared.read, ring_length);
                return Ok(None);
            }
            let remaining = duration.saturating_sub(elapsed);
            shared = match context.shared_condvar.wait_timeout(shared, remaining) {
                Ok((guard, _)) => guard,
                Err(poisoned) => {
                    let (guard, _) = poisoned.into_inner();
                    drop(guard);
                    return Err(Error::RingContextPoisoned);
                }
            };
        }
        let Some(buffer) = shared.buffers.get(shared.read) else {
            return Err(Error::RingStateOutOfBounds {
                index: shared.read,
                length: ring_length,
            });
        };
        if buffer.length > buffer.capacity {
            return Err(Error::BufferLengthExceedsCapacity {
                length: buffer.length,
                capacity: buffer.capacity,
            });
        }
        if buffer.length == 0 {
            continue;
        }
        return Ok(Some(NextBuffer {
            system_time: buffer.system_time,
            instant: buffer.instant,
            first_after_overflow: buffer.first_after_overflow,
            data: buffer.data.as_ptr(),
            length: buffer.length,
            read: shared.read,
            write_range: shared.write_range.clone(),
            clutch: shared.clutch,
        }));
    }
}

impl Ring {
    fn report_error(&self, error: Error) {
        contain_panic(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || {
                (self.context.on_error)(error);
            },
        )));
    }

    pub fn backlog(&self) -> usize {
        let (shared, poisoned) = lock_ring_context_recovering(&self.context.shared);
        let backlog =
            ring_span(shared.read, shared.write_range.start, shared.buffers.len()).unwrap_or(0);
        drop(shared);
        if poisoned {
            self.report_error(Error::RingContextPoisoned);
        }
        backlog
    }

    pub fn clutch(&self) -> Clutch {
        let (shared, poisoned) = lock_ring_context_recovering(&self.context.shared);
        let clutch = shared.clutch;
        drop(shared);
        if poisoned {
            self.report_error(Error::RingContextPoisoned);
        }
        clutch
    }

    pub fn next_with_timeout(&self, duration: &std::time::Duration) -> Option<BufferView<'_>> {
        if self
            .active_buffer_view
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            self.report_error(Error::BufferViewAlreadyActive);
            return None;
        }
        let start = std::time::Instant::now();
        match next_buffer(&self.context, start, duration) {
            Ok(Some(next)) => Some(BufferView {
                system_time: next.system_time,
                instant: next.instant,
                first_after_overflow: next.first_after_overflow,
                slice: unsafe { std::slice::from_raw_parts(next.data, next.length) },
                read: next.read,
                write_range: next.write_range,
                clutch: next.clutch,
                active: self.active_buffer_view.clone(),
            }),
            Ok(None) => {
                self.active_buffer_view
                    .store(false, std::sync::atomic::Ordering::Release);
                None
            }
            Err(error) => {
                self.active_buffer_view
                    .store(false, std::sync::atomic::Ordering::Release);
                self.report_error(error);
                None
            }
        }
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        let mut dealloc_buffers = true;
        let before_dealloc_transfers = std::time::Instant::now();
        #[cfg(target_os = "macos")]
        {
            let (mut shared, _) = lock_ring_context_recovering(&self.context.shared);
            if let Some(transfer) = self.transfers.first() {
                let _cancel_status =
                    unsafe { libusb1_sys::libusb_cancel_transfer(transfer.as_ptr()) };
            }
            for status in shared.transfer_statuses.iter_mut() {
                if matches!(status, TransferStatus::Active) {
                    settle_transition(status.cancel());
                }
            }
        }
        loop {
            let mut deallocated_transfers: usize = 0;
            {
                let (mut shared, _) = lock_ring_context_recovering(&self.context.shared);
                for index in 0..self.transfers.len() {
                    let status = shared.transfer_statuses.get(index).copied();
                    match status {
                        Some(TransferStatus::Active) => {
                            let cancel_status = match self.transfers.get(index) {
                                Some(transfer) => unsafe {
                                    libusb1_sys::libusb_cancel_transfer(transfer.as_ptr())
                                },
                                None => return,
                            };
                            if let Some(slot) = shared.transfer_statuses.get_mut(index) {
                                let next = if cancel_status == 0 {
                                    TransferStatus::Cancelling
                                } else {
                                    TransferStatus::Complete
                                };
                                settle_transition(slot.transition_to(next));
                            }
                        }
                        Some(TransferStatus::Complete) => {
                            let transitioned = shared
                                .transfer_statuses
                                .get_mut(index)
                                .map(|slot| slot.deallocate().is_ok())
                                .unwrap_or(false);
                            if transitioned {
                                let transfer = self.transfers.get_mut(index);
                                if let Some(transfer) = transfer {
                                    unsafe {
                                        let user_data =
                                            transfer.as_mut().user_data as *mut TransferContext;
                                        if !user_data.is_null() {
                                            drop(Box::from_raw(user_data));
                                        }
                                        libusb1_sys::libusb_free_transfer(transfer.as_ptr());
                                    }
                                    deallocated_transfers += 1;
                                }
                            }
                        }
                        Some(TransferStatus::Cancelling) => (),
                        Some(TransferStatus::Deallocated) => {
                            deallocated_transfers += 1;
                        }
                        None => continue,
                    }
                }
            }
            if deallocated_transfers == self.transfers.len() {
                break;
            }

            if before_dealloc_transfers.elapsed() > std::time::Duration::from_secs(1) {
                dealloc_buffers = false;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if dealloc_buffers {
            let (shared, _) = lock_ring_context_recovering(&self.context.shared);
            free_buffers(
                self.handle.as_raw(),
                &shared.buffers,
                &shared.freewheel_buffers,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime};

    fn test_transfer(status: i32, user_data: *mut libc::c_void) -> libusb1_sys::libusb_transfer {
        libusb1_sys::libusb_transfer {
            dev_handle: std::ptr::null_mut(),
            flags: 0,
            endpoint: 0,
            transfer_type: 0,
            timeout: 0,
            status,
            length: 0,
            actual_length: 0,
            callback: usb_transfer_callback,
            user_data,
            buffer: std::ptr::null_mut(),
            num_iso_packets: 0,
            iso_packet_desc: [],
        }
    }

    struct TestRing {
        _storage: Vec<Box<[u8]>>,
        context: Arc<SharedRingContext>,
        flag: flag::Flag<Error, Overflow>,
    }

    fn test_ring(
        ring_length: usize,
        transfer_queue_length: usize,
        buffer_length: usize,
    ) -> TestRing {
        let flag = flag::Flag::<Error, Overflow>::new();
        let error_flag = flag.clone();
        let warning_flag = flag.clone();
        let mut storage = Vec::new();
        let mut buffers = Vec::new();
        for _ in 0..ring_length + transfer_queue_length {
            let mut block = vec![0u8; buffer_length].into_boxed_slice();
            let pointer = block.as_mut_ptr();
            storage.push(block);
            buffers.push(Buffer {
                system_time: SystemTime::UNIX_EPOCH,
                instant: Instant::now(),
                first_after_overflow: false,
                data: BufferData(std::ptr::NonNull::new(pointer).unwrap()),
                length: 0,
                capacity: buffer_length,
                dma: false,
            });
        }
        let freewheel_buffers = buffers.split_off(ring_length);
        let context = Arc::new(SharedRingContext {
            on_error: Box::new(move |error| error_flag.store_error_if_not_set(error)),
            on_overflow: Box::new(move |overflow| warning_flag.store_warning_if_not_set(overflow)),
            shared: Mutex::new(RingContext {
                read: ring_length - 1,
                write_range: WriteRange {
                    start: 0,
                    end: transfer_queue_length,
                    ring_length,
                },
                transfer_statuses: vec![TransferStatus::Active; transfer_queue_length],
                buffers,
                freewheel_buffers,
                clutch: Clutch::Disengaged,
            }),
            shared_condvar: std::sync::Condvar::new(),
        });
        TestRing {
            _storage: storage,
            context,
            flag,
        }
    }

    #[test]
    fn callback_ignores_null_transfer_and_missing_context() {
        usb_transfer_callback(std::ptr::null_mut());
        let mut transfer = test_transfer(0, std::ptr::null_mut());
        usb_transfer_callback(&mut transfer as *mut libusb1_sys::libusb_transfer);
    }

    #[test]
    fn transfer_status_rejects_invalid_transitions() {
        let mut status = TransferStatus::Active;
        assert!(status.cancel().is_ok());
        assert_eq!(status, TransferStatus::Cancelling);
        assert!(status.deallocate().is_err());
        assert!(status.complete().is_ok());
        assert_eq!(status, TransferStatus::Complete);
        assert!(status.cancel().is_err());
        assert!(status.deallocate().is_ok());
        assert_eq!(status, TransferStatus::Deallocated);
        assert!(status.complete().is_err());
    }

    #[test]
    fn callback_aborts_on_unknown_transfer_status_without_resubmitting() {
        let ring = test_ring(4, 1, 8);
        let mut context = TransferContext {
            ring: ring.context.clone(),
            transfer_index: 0,
            clutch: TransferClutch::Disengaged,
        };
        let mut transfer = test_transfer(
            12345,
            &mut context as *mut TransferContext as *mut libc::c_void,
        );
        usb_transfer_callback(&mut transfer as *mut libusb1_sys::libusb_transfer);
        assert!(matches!(
            ring.flag.load_error(),
            Err(Error::UnknownTransferStatus { status: 12345 })
        ));
        let (shared, _) = lock_ring_context_recovering(&ring.context.shared);
        assert_eq!(shared.transfer_statuses[0], TransferStatus::Complete);
    }

    #[test]
    fn callback_rejects_callback_for_completed_transfer_state() {
        let ring = test_ring(4, 1, 8);
        {
            let (mut shared, _) = lock_ring_context_recovering(&ring.context.shared);
            shared.transfer_statuses[0] = TransferStatus::Complete;
        }
        let mut context = TransferContext {
            ring: ring.context.clone(),
            transfer_index: 0,
            clutch: TransferClutch::Disengaged,
        };
        let mut transfer = test_transfer(
            libusb1_sys::constants::LIBUSB_TRANSFER_COMPLETED,
            &mut context as *mut TransferContext as *mut libc::c_void,
        );
        usb_transfer_callback(&mut transfer as *mut libusb1_sys::libusb_transfer);
        assert!(matches!(
            ring.flag.load_error(),
            Err(Error::UnexpectedTransferCallback {
                state: TransferStatus::Complete
            })
        ));
    }

    #[test]
    fn callback_rejects_out_of_bounds_transfer_index() {
        let ring = test_ring(4, 1, 8);
        let mut context = TransferContext {
            ring: ring.context.clone(),
            transfer_index: 7,
            clutch: TransferClutch::Disengaged,
        };
        let mut transfer = test_transfer(
            libusb1_sys::constants::LIBUSB_TRANSFER_COMPLETED,
            &mut context as *mut TransferContext as *mut libc::c_void,
        );
        usb_transfer_callback(&mut transfer as *mut libusb1_sys::libusb_transfer);
        assert!(matches!(
            ring.flag.load_error(),
            Err(Error::TransferIndexOutOfBounds { index: 7, .. })
        ));
        let (shared, _) = lock_ring_context_recovering(&ring.context.shared);
        assert_eq!(shared.transfer_statuses[0], TransferStatus::Active);
    }

    #[test]
    fn callback_rejects_invalid_actual_length_and_marks_transfer_complete() {
        let ring = test_ring(4, 1, 8);
        let mut context = TransferContext {
            ring: ring.context.clone(),
            transfer_index: 0,
            clutch: TransferClutch::Disengaged,
        };
        let mut transfer = test_transfer(
            libusb1_sys::constants::LIBUSB_TRANSFER_COMPLETED,
            &mut context as *mut TransferContext as *mut libc::c_void,
        );
        transfer.actual_length = 9;
        usb_transfer_callback(&mut transfer as *mut libusb1_sys::libusb_transfer);
        assert!(matches!(
            ring.flag.load_error(),
            Err(Error::InvalidTransferLength {
                actual_length: 9,
                capacity: 8
            })
        ));
        let (shared, _) = lock_ring_context_recovering(&ring.context.shared);
        assert_eq!(shared.transfer_statuses[0], TransferStatus::Complete);
        assert!(matches!(shared.clutch, Clutch::Engaged));
    }

    #[test]
    fn callback_recovers_poisoned_ring_mutex_and_latches_error() {
        let ring = test_ring(4, 1, 8);
        let poison_context = ring.context.clone();
        let poisoned = std::thread::spawn(move || {
            let _guard = lock_ring_context_recovering(&poison_context.shared).0;
            panic!("poison ring context");
        })
        .join();
        assert!(poisoned.is_err());
        let mut context = TransferContext {
            ring: ring.context.clone(),
            transfer_index: 0,
            clutch: TransferClutch::Disengaged,
        };
        let mut transfer = test_transfer(
            libusb1_sys::constants::LIBUSB_TRANSFER_COMPLETED,
            &mut context as *mut TransferContext as *mut libc::c_void,
        );
        usb_transfer_callback(&mut transfer as *mut libusb1_sys::libusb_transfer);
        assert!(matches!(
            ring.flag.load_error(),
            Err(Error::RingContextPoisoned)
        ));
        let (shared, poisoned) = lock_ring_context_recovering(&ring.context.shared);
        assert!(poisoned);
        assert_eq!(shared.transfer_statuses[0], TransferStatus::Complete);
    }

    #[test]
    fn next_buffer_aborts_on_poisoned_ring_mutex() {
        let ring = test_ring(4, 1, 8);
        let poison_context = ring.context.clone();
        let poisoned = std::thread::spawn(move || {
            let _guard = lock_ring_context_recovering(&poison_context.shared).0;
            panic!("poison ring context");
        })
        .join();
        assert!(poisoned.is_err());
        let result = next_buffer(&ring.context, Instant::now(), &Duration::from_millis(1));
        assert!(matches!(result, Err(Error::RingContextPoisoned)));
    }

    #[test]
    fn usb_errors_classify_every_libusb_and_transport_variant() {
        use rusb::Error as RusbError;
        assert_eq!(
            classify_rusb_error(RusbError::Access),
            ErrorClass::PermissionDenied
        );
        assert_eq!(classify_rusb_error(RusbError::Busy), ErrorClass::Busy);
        assert_eq!(
            classify_rusb_error(RusbError::NoDevice),
            ErrorClass::Unavailable
        );
        assert_eq!(
            classify_rusb_error(RusbError::NotFound),
            ErrorClass::Unavailable
        );
        for error in [
            RusbError::Io,
            RusbError::InvalidParam,
            RusbError::Timeout,
            RusbError::Overflow,
            RusbError::Pipe,
            RusbError::Interrupted,
            RusbError::NoMem,
            RusbError::NotSupported,
            RusbError::BadDescriptor,
            RusbError::Other,
        ] {
            assert_eq!(classify_rusb_error(error), ErrorClass::Communication);
        }
        assert_eq!(Error::Busy.class(), ErrorClass::Busy);
        assert_eq!(Error::Device.class(), ErrorClass::Unavailable);
        assert_eq!(
            Error::Serial("serial".into()).class(),
            ErrorClass::Unavailable
        );
        assert_eq!(
            Error::BusNumberAndAddressNotFound {
                bus_number: 1,
                address: 2,
            }
            .class(),
            ErrorClass::Unavailable
        );
        assert_eq!(
            Error::BusNumberAndAddressUnsupportedDevice {
                bus_number: 1,
                address: 2,
            }
            .class(),
            ErrorClass::Unsupported
        );
        assert_eq!(
            Error::BusNumberAndAddressUnexpectedIds {
                bus_number: 1,
                address: 2,
                vendor_id: 3,
                product_id: 4,
            }
            .class(),
            ErrorClass::Unsupported
        );
        assert_eq!(
            Error::BusNumberAndAddressAccessError {
                bus_number: 1,
                address: 2,
                error: RusbError::Access,
            }
            .class(),
            ErrorClass::PermissionDenied
        );
        assert_eq!(Error::Overflow.class(), ErrorClass::Communication);
        assert_eq!(Error::Rusb(RusbError::Busy).class(), ErrorClass::Busy);
    }
}
