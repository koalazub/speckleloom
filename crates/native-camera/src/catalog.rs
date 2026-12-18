use super::{
    CameraFlag, CameraOpenError, CameraOpenErrorKind, NativeAcquisitionError,
    NativeConfigurationError, NativeSensorConfiguration, NativeTransportBudget,
    camera_open_error_kind,
};
use native_stream_types::{
    HotPixelProfile, MAX_NATIVE_BATCH_EVENTS, NativeBatch, NativeDeviceInfo, NativeDriverHealth,
    NativeEvent, NativeTrigger, PixelMaskProfile,
};
use neuromorphic_drivers::{
    UsbDevice,
    adapters::evt3,
    devices::{self, prophesee_evk3_hd, prophesee_evk4},
    types::{Polarity, TriggerPolarity},
    usb::{BufferView, EventLoop},
};
use std::{
    error::Error,
    fmt::{Display, Formatter},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CameraProviderId(String);

impl CameraProviderId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for CameraProviderId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CameraModelId(String);

impl CameraModelId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for CameraModelId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraSerial {
    Known(String),
    Unavailable,
}

impl CameraSerial {
    pub fn known(&self) -> Option<&str> {
        match self {
            Self::Known(serial) => Some(serial),
            Self::Unavailable => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CameraUsbSpeed {
    Unknown,
    Low,
    Full,
    High,
    Super,
    SuperPlus,
}

impl From<neuromorphic_drivers::usb::Speed> for CameraUsbSpeed {
    fn from(speed: neuromorphic_drivers::usb::Speed) -> Self {
        use neuromorphic_drivers::usb::Speed;
        match speed {
            Speed::Unknown => Self::Unknown,
            Speed::Low => Self::Low,
            Speed::Full => Self::Full,
            Speed::High => Self::High,
            Speed::Super => Self::Super,
            Speed::SuperPlus => Self::SuperPlus,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CameraSelector {
    Serial(String),
    UsbLocation { bus_number: u8, address: u8 },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CameraIdentity {
    pub provider: CameraProviderId,
    pub model: CameraModelId,
    pub selector: CameraSelector,
}

impl Display for CameraIdentity {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match &self.selector {
            CameraSelector::Serial(serial) => {
                write!(
                    formatter,
                    "{} {} serial {serial:?}",
                    self.provider, self.model
                )
            }
            CameraSelector::UsbLocation {
                bus_number,
                address,
            } => write!(
                formatter,
                "{} {} bus {bus_number} address {address}",
                self.provider, self.model
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraUnsupportedReason {
    ProviderAdapterMissing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraSupport {
    Supported,
    Unsupported(CameraUnsupportedReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraEventFormat {
    Evt3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraConfigurationCapability {
    pub open_with_configuration: bool,
    pub live_update: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraCapabilityDescriptor {
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub event_format: CameraEventFormat,
    pub configuration: CameraConfigurationCapability,
    pub external_trigger: bool,
    pub pixel_mask_profile: Option<PixelMaskProfile>,
    pub hot_pixel_profile: Option<HotPixelProfile>,
    pub transport: NativeTransportBudget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraCapabilities {
    Declared(CameraCapabilityDescriptor),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnumeratedDevice {
    pub model: CameraModelId,
    pub display_name: String,
    pub serial: CameraSerial,
    pub bus_number: u8,
    pub address: u8,
    pub speed: CameraUsbSpeed,
}

impl EnumeratedDevice {
    pub fn identity(&self, provider: &CameraProviderId) -> CameraIdentity {
        CameraIdentity {
            provider: provider.clone(),
            model: self.model.clone(),
            selector: match &self.serial {
                CameraSerial::Known(serial) => CameraSelector::Serial(serial.clone()),
                CameraSerial::Unavailable => CameraSelector::UsbLocation {
                    bus_number: self.bus_number,
                    address: self.address,
                },
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredCamera {
    pub provider: CameraProviderId,
    pub model: CameraModelId,
    pub display_name: String,
    pub serial: CameraSerial,
    pub bus_number: u8,
    pub address: u8,
    pub speed: CameraUsbSpeed,
    pub support: CameraSupport,
    pub capabilities: CameraCapabilities,
}

impl DiscoveredCamera {
    pub fn identity(&self) -> CameraIdentity {
        CameraIdentity {
            provider: self.provider.clone(),
            model: self.model.clone(),
            selector: match &self.serial {
                CameraSerial::Known(serial) => CameraSelector::Serial(serial.clone()),
                CameraSerial::Unavailable => CameraSelector::UsbLocation {
                    bus_number: self.bus_number,
                    address: self.address,
                },
            },
        }
    }

    pub fn is_supported(&self) -> bool {
        self.support == CameraSupport::Supported
    }

    fn as_enumerated(&self) -> EnumeratedDevice {
        EnumeratedDevice {
            model: self.model.clone(),
            display_name: self.display_name.clone(),
            serial: self.serial.clone(),
            bus_number: self.bus_number,
            address: self.address,
            speed: self.speed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CameraDiscoveryError {
    #[error("USB device enumeration failed: {0}")]
    Usb(String),
    #[error("duplicate camera identity {0}")]
    DuplicateIdentity(CameraIdentity),
}

pub trait CameraDeviceEnumerator: Send + Sync {
    fn enumerate(&self) -> Result<Vec<EnumeratedDevice>, CameraDiscoveryError>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct UpstreamDeviceEnumerator;

fn enumerated_device(device: devices::ListedDevice) -> EnumeratedDevice {
    EnumeratedDevice {
        model: CameraModelId::new(device.device_type.to_string()),
        display_name: device.device_type.name().to_owned(),
        serial: match device.serial {
            Ok(serial) => CameraSerial::Known(serial),
            Err(_) => CameraSerial::Unavailable,
        },
        bus_number: device.bus_number,
        address: device.address,
        speed: device.speed.into(),
    }
}

impl CameraDeviceEnumerator for UpstreamDeviceEnumerator {
    fn enumerate(&self) -> Result<Vec<EnumeratedDevice>, CameraDiscoveryError> {
        devices::list_devices()
            .map(|devices| devices.into_iter().map(enumerated_device).collect())
            .map_err(|error| CameraDiscoveryError::Usb(error.to_string()))
    }
}

pub trait CameraRuntime: Send {
    fn next_with_timeout(&self, timeout: &Duration) -> Option<BufferView<'_>>;
    fn backlog(&self) -> usize;
    fn update_configuration(
        &self,
        configuration: NativeSensorConfiguration,
    ) -> Result<(), NativeAcquisitionError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeEvt3State {
    pub sensor_time_us: u64,
    pub overflows: u32,
    pub previous_msb_t: u16,
    pub previous_lsb_t: u16,
    pub x: u16,
    pub y: u16,
    pub polarity_on: bool,
}

pub trait CameraDecoder: Send {
    fn decode(
        &mut self,
        bytes: &[u8],
        received_at: Instant,
        health: Option<NativeDriverHealth>,
    ) -> Result<Option<NativeBatch>, NativeAcquisitionError>;

    fn evt3_state(&self) -> Option<NativeEvt3State> {
        None
    }
}

pub struct Evt3Decoder {
    adapter: evt3::Adapter,
    maximum_block_bytes: usize,
    scratch_events: Vec<NativeEvent>,
    scratch_triggers: Vec<NativeTrigger>,
}

pub const EVT3_MAXIMUM_EVENTS_PER_BLOCK: usize =
    crate::NATIVE_TRANSPORT_BUDGET.buffer_bytes / 2 * 12;
pub const EVT3_MAXIMUM_TRIGGERS_PER_BLOCK: usize = crate::NATIVE_TRANSPORT_BUDGET.buffer_bytes / 2;
const _: () = assert!(EVT3_MAXIMUM_EVENTS_PER_BLOCK <= MAX_NATIVE_BATCH_EVENTS);
const _: () = assert!(EVT3_MAXIMUM_TRIGGERS_PER_BLOCK <= MAX_NATIVE_BATCH_EVENTS);

fn push_bounded<T>(scratch: &mut Vec<T>, value: T, limit: usize) -> bool {
    if scratch.len() >= limit {
        return false;
    }
    if scratch.len() == scratch.capacity() {
        let next_capacity = if scratch.capacity() == 0 {
            64.min(limit)
        } else {
            scratch.capacity().saturating_mul(2).min(limit)
        };
        if next_capacity > scratch.capacity() {
            scratch.reserve_exact(next_capacity - scratch.len());
        }
    }
    scratch.push(value);
    true
}

impl Evt3Decoder {
    pub fn new(width: u16, height: u16, maximum_block_bytes: usize) -> Self {
        Self {
            adapter: evt3::Adapter::from_dimensions(width, height),
            maximum_block_bytes,
            scratch_events: Vec::new(),
            scratch_triggers: Vec::new(),
        }
    }
}

impl CameraDecoder for Evt3Decoder {
    fn decode(
        &mut self,
        bytes: &[u8],
        received_at: Instant,
        health: Option<NativeDriverHealth>,
    ) -> Result<Option<NativeBatch>, NativeAcquisitionError> {
        if bytes.len() > self.maximum_block_bytes {
            return Err(NativeAcquisitionError::PacketExceedsDriverBuffer {
                length: bytes.len(),
                limit: self.maximum_block_bytes,
            });
        }
        if bytes.len() % 2 != 0 {
            return Err(NativeAcquisitionError::PacketUnaligned {
                length: bytes.len(),
            });
        }
        let Self {
            adapter,
            scratch_events,
            scratch_triggers,
            ..
        } = self;
        scratch_events.clear();
        scratch_triggers.clear();
        let mut event_limit_exceeded = false;
        let mut trigger_limit_exceeded = false;
        adapter.convert(
            bytes,
            |event| {
                if !push_bounded(
                    scratch_events,
                    NativeEvent {
                        t_us: event.t,
                        x: event.x,
                        y: event.y,
                        on: event.polarity == Polarity::On,
                    },
                    MAX_NATIVE_BATCH_EVENTS,
                ) {
                    event_limit_exceeded = true;
                }
            },
            |trigger| {
                if !push_bounded(
                    scratch_triggers,
                    NativeTrigger {
                        t_us: trigger.t,
                        id: trigger.id,
                        rising: trigger.polarity == TriggerPolarity::Rising,
                    },
                    MAX_NATIVE_BATCH_EVENTS,
                ) {
                    trigger_limit_exceeded = true;
                }
            },
        );
        if event_limit_exceeded || trigger_limit_exceeded {
            scratch_events.clear();
            scratch_triggers.clear();
            return Err(NativeAcquisitionError::ConversionExceededBatchLimit);
        }
        if scratch_events.is_empty() && scratch_triggers.is_empty() {
            return Ok(None);
        }
        let mut events = Vec::with_capacity(scratch_events.len());
        events.extend_from_slice(scratch_events);
        let mut triggers = Vec::with_capacity(scratch_triggers.len());
        triggers.extend_from_slice(scratch_triggers);
        scratch_events.clear();
        scratch_triggers.clear();
        Ok(Some(NativeBatch {
            events,
            triggers,
            sensor_clock_us: adapter.current_t(),
            received_at,
            health,
        }))
    }

    fn evt3_state(&self) -> Option<NativeEvt3State> {
        let state = self.adapter.state();
        Some(NativeEvt3State {
            sensor_time_us: state.t,
            overflows: state.overflows,
            previous_msb_t: state.previous_msb_t,
            previous_lsb_t: state.previous_lsb_t,
            x: state.x,
            y: state.y,
            polarity_on: state.polarity == Polarity::On,
        })
    }
}

pub struct CameraOpenContext {
    pub event_loop: Arc<EventLoop>,
    pub flag: CameraFlag,
    pub usb_configuration: neuromorphic_drivers::usb::Configuration,
}

pub struct OpenedCamera {
    pub info: NativeDeviceInfo,
    pub flag: CameraFlag,
    pub runtime: Box<dyn CameraRuntime>,
    pub decoder: Box<dyn CameraDecoder>,
    pub initial_configuration: Option<NativeSensorConfiguration>,
}

pub trait CameraProvider: Send + Sync {
    fn provider_id(&self) -> CameraProviderId;
    fn model_id(&self) -> CameraModelId;
    fn capabilities(&self) -> CameraCapabilityDescriptor;
    fn open(
        &self,
        device: &EnumeratedDevice,
        context: &CameraOpenContext,
        configuration: Option<&NativeSensorConfiguration>,
    ) -> Result<OpenedCamera, CameraOpenError>;
}

fn driver_usb_configuration(
    budget: NativeTransportBudget,
) -> neuromorphic_drivers::usb::Configuration {
    neuromorphic_drivers::usb::Configuration {
        buffer_length: budget.buffer_bytes,
        ring_length: budget.ring_slots,
        transfer_queue_length: budget.transfer_queue_depth,
        allow_dma: false,
    }
}

fn provider_error(
    kind: CameraOpenErrorKind,
    provider: &CameraProviderId,
    model: &CameraModelId,
    context: String,
    source: impl Error + Send + Sync + 'static,
) -> CameraOpenError {
    CameraOpenError::Provider {
        kind,
        provider: provider.clone(),
        model: model.clone(),
        context,
        source: Box::new(source),
    }
}

#[derive(Debug, thiserror::Error)]
#[error("driver returned {actual} while opening {expected}")]
struct DriverDeviceMismatch {
    expected: &'static str,
    actual: String,
}

fn driver_speed(speed: CameraUsbSpeed) -> neuromorphic_drivers::usb::Speed {
    use neuromorphic_drivers::usb::Speed;
    match speed {
        CameraUsbSpeed::Unknown => Speed::Unknown,
        CameraUsbSpeed::Low => Speed::Low,
        CameraUsbSpeed::Full => Speed::Full,
        CameraUsbSpeed::High => Speed::High,
        CameraUsbSpeed::Super => Speed::Super,
        CameraUsbSpeed::SuperPlus => Speed::SuperPlus,
    }
}

fn listed_device(device: &EnumeratedDevice, device_type: devices::Type) -> devices::ListedDevice {
    devices::ListedDevice {
        device_type,
        bus_number: device.bus_number,
        address: device.address,
        speed: driver_speed(device.speed),
        serial: match &device.serial {
            CameraSerial::Known(serial) => Ok(serial.clone()),
            CameraSerial::Unavailable => Err(neuromorphic_drivers::usb::Error::Device),
        },
    }
}

fn device_error_kind(error: &devices::Error) -> CameraOpenErrorKind {
    match error {
        devices::Error::DeviceWithSerial { .. }
        | devices::Error::Device(_)
        | devices::Error::Serial(_)
        | devices::Error::BusNumberAndAddressNotFound { .. }
        | devices::Error::NoDevice => CameraOpenErrorKind::Unavailable,
        other => other
            .usb_class()
            .map_or(CameraOpenErrorKind::Communication, camera_open_error_kind),
    }
}

fn map_driver_update_result(
    result: Result<(), prophesee_evk4::Error>,
) -> Result<(), NativeAcquisitionError> {
    result
        .map_err(neuromorphic_drivers::Error::from)
        .map_err(|source| NativeAcquisitionError::Driver { source })
}

fn decoder_width<E>(_conversion: E, width: u32) -> CameraOpenError {
    CameraOpenError::UnsupportedWidth { width }
}

fn decoder_height<E>(_conversion: E, height: u32) -> CameraOpenError {
    CameraOpenError::UnsupportedHeight { height }
}

struct Evk4Runtime {
    device: Box<prophesee_evk4::Device>,
}

impl CameraRuntime for Evk4Runtime {
    fn next_with_timeout(&self, timeout: &Duration) -> Option<BufferView<'_>> {
        self.device.next_with_timeout(timeout)
    }

    fn backlog(&self) -> usize {
        self.device.backlog()
    }

    fn update_configuration(
        &self,
        configuration: NativeSensorConfiguration,
    ) -> Result<(), NativeAcquisitionError> {
        let driver_configuration = configuration
            .to_driver_configuration()
            .map_err(NativeConfigurationError::InvalidConfiguration)?;
        map_driver_update_result(self.device.update_configuration(driver_configuration))
    }
}

struct Evk3HdRuntime {
    device: prophesee_evk3_hd::Device,
}

impl CameraRuntime for Evk3HdRuntime {
    fn next_with_timeout(&self, timeout: &Duration) -> Option<BufferView<'_>> {
        self.device.next_with_timeout(timeout)
    }

    fn backlog(&self) -> usize {
        self.device.backlog()
    }

    fn update_configuration(
        &self,
        _configuration: NativeSensorConfiguration,
    ) -> Result<(), NativeAcquisitionError> {
        Err(NativeAcquisitionError::Configuration(
            NativeConfigurationError::UnsupportedModel,
        ))
    }
}

pub struct PropheseeEvk4Provider;

impl CameraProvider for PropheseeEvk4Provider {
    fn provider_id(&self) -> CameraProviderId {
        CameraProviderId::new("prophesee")
    }

    fn model_id(&self) -> CameraModelId {
        CameraModelId::new("prophesee_evk4")
    }

    fn capabilities(&self) -> CameraCapabilityDescriptor {
        CameraCapabilityDescriptor {
            sensor_width: u32::from(prophesee_evk4::PROPERTIES.width),
            sensor_height: u32::from(prophesee_evk4::PROPERTIES.height),
            event_format: CameraEventFormat::Evt3,
            configuration: CameraConfigurationCapability {
                open_with_configuration: true,
                live_update: true,
            },
            external_trigger: true,
            pixel_mask_profile: Some(crate::EVK4_PIXEL_MASK_PROFILE),
            hot_pixel_profile: Some(crate::EVK4_HOT_PIXEL_PROFILE),
            transport: crate::NATIVE_TRANSPORT_BUDGET,
        }
    }

    fn open(
        &self,
        device: &EnumeratedDevice,
        context: &CameraOpenContext,
        configuration: Option<&NativeSensorConfiguration>,
    ) -> Result<OpenedCamera, CameraOpenError> {
        let driver_configuration = match configuration {
            Some(configuration) => configuration
                .to_driver_configuration()
                .map_err(CameraOpenError::Configuration)?,
            None => prophesee_evk4::DEFAULT_CONFIGURATION,
        };
        let provider = self.provider_id();
        let model = self.model_id();
        let opened = listed_device(device, devices::Type::PropheseeEvk4)
            .open(
                Some(devices::Configuration::PropheseeEvk4(driver_configuration)),
                Some(context.usb_configuration.clone()),
                context.event_loop.clone(),
                context.flag.clone(),
            )
            .map_err(|error| {
                provider_error(
                    device_error_kind(&error),
                    &provider,
                    &model,
                    "Prophesee EVK4 open failed".into(),
                    error,
                )
            })?;
        let devices::Device::PropheseeEvk4(opened) = opened else {
            return Err(provider_error(
                CameraOpenErrorKind::Communication,
                &provider,
                &model,
                "Prophesee EVK4 open returned a different device family".into(),
                DriverDeviceMismatch {
                    expected: "Prophesee EVK4",
                    actual: opened.name().to_owned(),
                },
            ));
        };
        let capabilities = self.capabilities();
        Ok(OpenedCamera {
            info: NativeDeviceInfo {
                name: prophesee_evk4::PROPERTIES.name.to_owned(),
                serial: opened.serial(),
                width: capabilities.sensor_width,
                height: capabilities.sensor_height,
            },
            flag: context.flag.clone(),
            runtime: Box::new(Evk4Runtime {
                device: Box::new(opened),
            }),
            decoder: Box::new(Evt3Decoder::new(
                u16::try_from(capabilities.sensor_width).map_err(|conversion| {
                    decoder_width(conversion, capabilities.sensor_width)
                })?,
                u16::try_from(capabilities.sensor_height).map_err(|conversion| {
                    decoder_height(conversion, capabilities.sensor_height)
                })?,
                capabilities.transport.buffer_bytes,
            )),
            initial_configuration: Some(
                configuration
                    .cloned()
                    .unwrap_or_else(NativeSensorConfiguration::evk4_default),
            ),
        })
    }
}

pub struct PropheseeEvk3HdProvider;

impl CameraProvider for PropheseeEvk3HdProvider {
    fn provider_id(&self) -> CameraProviderId {
        CameraProviderId::new("prophesee")
    }

    fn model_id(&self) -> CameraModelId {
        CameraModelId::new("prophesee_evk3_hd")
    }

    fn capabilities(&self) -> CameraCapabilityDescriptor {
        CameraCapabilityDescriptor {
            sensor_width: u32::from(prophesee_evk3_hd::PROPERTIES.width),
            sensor_height: u32::from(prophesee_evk3_hd::PROPERTIES.height),
            event_format: CameraEventFormat::Evt3,
            configuration: CameraConfigurationCapability {
                open_with_configuration: false,
                live_update: false,
            },
            external_trigger: false,
            pixel_mask_profile: None,
            hot_pixel_profile: None,
            transport: crate::NATIVE_TRANSPORT_BUDGET,
        }
    }

    fn open(
        &self,
        device: &EnumeratedDevice,
        context: &CameraOpenContext,
        configuration: Option<&NativeSensorConfiguration>,
    ) -> Result<OpenedCamera, CameraOpenError> {
        if configuration.is_some() {
            return Err(CameraOpenError::ConfigurationUnsupported {
                provider: self.provider_id(),
                model: self.model_id(),
            });
        }
        let provider = self.provider_id();
        let model = self.model_id();
        let opened = listed_device(device, devices::Type::PropheseeEvk3Hd)
            .open(
                None,
                Some(context.usb_configuration.clone()),
                context.event_loop.clone(),
                context.flag.clone(),
            )
            .map_err(|error| {
                provider_error(
                    device_error_kind(&error),
                    &provider,
                    &model,
                    "Prophesee EVK3 HD open failed".into(),
                    error,
                )
            })?;
        let devices::Device::PropheseeEvk3Hd(opened) = opened else {
            return Err(provider_error(
                CameraOpenErrorKind::Communication,
                &provider,
                &model,
                "Prophesee EVK3 HD open returned a different device family".into(),
                DriverDeviceMismatch {
                    expected: "Prophesee EVK3 HD",
                    actual: opened.name().to_owned(),
                },
            ));
        };
        let capabilities = self.capabilities();
        Ok(OpenedCamera {
            info: NativeDeviceInfo {
                name: prophesee_evk3_hd::PROPERTIES.name.to_owned(),
                serial: opened.serial(),
                width: capabilities.sensor_width,
                height: capabilities.sensor_height,
            },
            flag: context.flag.clone(),
            runtime: Box::new(Evk3HdRuntime { device: opened }),
            decoder: Box::new(Evt3Decoder::new(
                u16::try_from(capabilities.sensor_width).map_err(|conversion| {
                    decoder_width(conversion, capabilities.sensor_width)
                })?,
                u16::try_from(capabilities.sensor_height).map_err(|conversion| {
                    decoder_height(conversion, capabilities.sensor_height)
                })?,
                capabilities.transport.buffer_bytes,
            )),
            initial_configuration: None,
        })
    }
}

pub struct CameraCatalog {
    providers: Vec<Box<dyn CameraProvider>>,
    enumerator: Box<dyn CameraDeviceEnumerator>,
}

impl CameraCatalog {
    pub fn new(
        providers: Vec<Box<dyn CameraProvider>>,
        enumerator: Box<dyn CameraDeviceEnumerator>,
    ) -> Self {
        Self {
            providers,
            enumerator,
        }
    }

    pub fn builtin() -> Self {
        Self::new(
            vec![
                Box::new(PropheseeEvk4Provider),
                Box::new(PropheseeEvk3HdProvider),
            ],
            Box::new(UpstreamDeviceEnumerator),
        )
    }

    fn provider_for(&self, model: &CameraModelId) -> Option<&dyn CameraProvider> {
        self.providers
            .iter()
            .find(|provider| provider.model_id() == *model)
            .map(Box::as_ref)
    }

    pub fn discover(&self) -> Result<Vec<DiscoveredCamera>, CameraDiscoveryError> {
        let enumerated = self.enumerator.enumerate()?;
        let mut discovered = Vec::with_capacity(enumerated.len());
        for device in enumerated {
            let provider = self.provider_for(&device.model);
            let camera = match provider {
                Some(provider) => DiscoveredCamera {
                    provider: provider.provider_id(),
                    model: device.model.clone(),
                    display_name: device.display_name.clone(),
                    serial: device.serial.clone(),
                    bus_number: device.bus_number,
                    address: device.address,
                    speed: device.speed,
                    support: CameraSupport::Supported,
                    capabilities: CameraCapabilities::Declared(provider.capabilities()),
                },
                None => DiscoveredCamera {
                    provider: CameraProviderId::new("upstream"),
                    model: device.model.clone(),
                    display_name: device.display_name.clone(),
                    serial: device.serial.clone(),
                    bus_number: device.bus_number,
                    address: device.address,
                    speed: device.speed,
                    support: CameraSupport::Unsupported(
                        CameraUnsupportedReason::ProviderAdapterMissing,
                    ),
                    capabilities: CameraCapabilities::Unknown,
                },
            };
            if discovered
                .iter()
                .any(|existing: &DiscoveredCamera| existing.identity() == camera.identity())
            {
                return Err(CameraDiscoveryError::DuplicateIdentity(camera.identity()));
            }
            discovered.push(camera);
        }
        Ok(discovered)
    }

    pub fn open(
        &self,
        identity: &CameraIdentity,
        configuration: Option<&NativeSensorConfiguration>,
    ) -> Result<(DiscoveredCamera, OpenedCamera), CameraOpenError> {
        let discovered = self
            .discover()
            .map_err(|source| CameraOpenError::Discovery { source })?;
        let camera = discovered
            .into_iter()
            .find(|camera| camera.identity() == *identity)
            .ok_or_else(|| CameraOpenError::NoDevice {
                identity: Some(identity.clone()),
            })?;
        if let CameraSupport::Unsupported(reason) = camera.support {
            return Err(CameraOpenError::UnsupportedDevice {
                identity: identity.clone(),
                reason,
            });
        }
        let provider =
            self.provider_for(&camera.model)
                .ok_or_else(|| CameraOpenError::UnsupportedDevice {
                    identity: identity.clone(),
                    reason: CameraUnsupportedReason::ProviderAdapterMissing,
                })?;
        let capabilities = match &camera.capabilities {
            CameraCapabilities::Declared(capabilities) => *capabilities,
            CameraCapabilities::Unknown => {
                return Err(CameraOpenError::UnsupportedDevice {
                    identity: identity.clone(),
                    reason: CameraUnsupportedReason::ProviderAdapterMissing,
                });
            }
        };
        let (flag, event_loop) = neuromorphic_drivers::flag_and_event_loop()
            .map_err(|source| CameraOpenError::EventLoop { source })?;
        let context = CameraOpenContext {
            event_loop,
            flag,
            usb_configuration: driver_usb_configuration(capabilities.transport),
        };
        let opened = provider.open(&camera.as_enumerated(), &context, configuration)?;
        Ok((camera, opened))
    }

    pub fn open_unique(
        &self,
        configuration: Option<&NativeSensorConfiguration>,
    ) -> Result<(DiscoveredCamera, OpenedCamera), CameraOpenError> {
        let discovered = self
            .discover()
            .map_err(|source| CameraOpenError::Discovery { source })?;
        let supported = discovered
            .iter()
            .filter(|camera| camera.is_supported())
            .cloned()
            .collect::<Vec<_>>();
        match supported.as_slice() {
            [] => match discovered.into_iter().next() {
                Some(camera) => Err(CameraOpenError::UnsupportedDevice {
                    identity: camera.identity(),
                    reason: match camera.support {
                        CameraSupport::Unsupported(reason) => reason,
                        CameraSupport::Supported => CameraUnsupportedReason::ProviderAdapterMissing,
                    },
                }),
                None => Err(CameraOpenError::NoDevice { identity: None }),
            },
            [camera] => self.open(&camera.identity(), configuration),
            _ => Err(CameraOpenError::MultipleDevices {
                count: supported.len(),
            }),
        }
    }

    pub fn open_serial(
        &self,
        serial: &str,
        configuration: Option<&NativeSensorConfiguration>,
    ) -> Result<(DiscoveredCamera, OpenedCamera), CameraOpenError> {
        let matches = self
            .discover()
            .map_err(|source| CameraOpenError::Discovery { source })?
            .into_iter()
            .filter(|camera| camera.is_supported())
            .filter(|camera| camera.serial.known() == Some(serial))
            .collect::<Vec<_>>();
        match matches.as_slice() {
            [] => Err(CameraOpenError::NoDevice { identity: None }),
            [camera] => self.open(&camera.identity(), configuration),
            _ => Err(CameraOpenError::MultipleDevices {
                count: matches.len(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_stream_types::PixelMaskEncoding;
    use std::sync::Mutex;

    struct SyntheticEnumerator {
        devices: Vec<EnumeratedDevice>,
    }

    impl CameraDeviceEnumerator for SyntheticEnumerator {
        fn enumerate(&self) -> Result<Vec<EnumeratedDevice>, CameraDiscoveryError> {
            Ok(self.devices.clone())
        }
    }

    struct SyntheticRuntime;

    impl CameraRuntime for SyntheticRuntime {
        fn next_with_timeout(&self, _timeout: &Duration) -> Option<BufferView<'_>> {
            None
        }

        fn backlog(&self) -> usize {
            0
        }

        fn update_configuration(
            &self,
            _configuration: NativeSensorConfiguration,
        ) -> Result<(), NativeAcquisitionError> {
            Ok(())
        }
    }

    struct SyntheticDecoder;

    impl CameraDecoder for SyntheticDecoder {
        fn decode(
            &mut self,
            _bytes: &[u8],
            _received_at: Instant,
            _health: Option<NativeDriverHealth>,
        ) -> Result<Option<NativeBatch>, NativeAcquisitionError> {
            Ok(None)
        }
    }

    #[derive(Default)]
    struct OpenLog {
        opened: Mutex<Vec<CameraIdentity>>,
    }

    impl OpenLog {
        fn opened(&self) -> Vec<CameraIdentity> {
            self.opened
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    struct SyntheticProvider {
        provider: CameraProviderId,
        model: CameraModelId,
        width: u32,
        height: u32,
        log: Arc<OpenLog>,
    }

    impl SyntheticProvider {
        fn new(model: &str, width: u32, height: u32, log: Arc<OpenLog>) -> Self {
            Self {
                provider: CameraProviderId::new("synthetic"),
                model: CameraModelId::new(model),
                width,
                height,
                log,
            }
        }
    }

    impl CameraProvider for SyntheticProvider {
        fn provider_id(&self) -> CameraProviderId {
            self.provider.clone()
        }

        fn model_id(&self) -> CameraModelId {
            self.model.clone()
        }

        fn capabilities(&self) -> CameraCapabilityDescriptor {
            CameraCapabilityDescriptor {
                sensor_width: self.width,
                sensor_height: self.height,
                event_format: CameraEventFormat::Evt3,
                configuration: CameraConfigurationCapability {
                    open_with_configuration: true,
                    live_update: true,
                },
                external_trigger: false,
                pixel_mask_profile: Some(PixelMaskProfile {
                    sensor_width: self.width,
                    sensor_height: self.height,
                    maximum_entries: 32,
                    code_bits: 17,
                    word_count: 9,
                    word_bits: 64,
                    encoding: PixelMaskEncoding::PackedCoordinateList,
                }),
                hot_pixel_profile: None,
                transport: NativeTransportBudget {
                    buffer_bytes: 4096,
                    ring_slots: 64,
                    transfer_queue_depth: 4,
                },
            }
        }

        fn open(
            &self,
            device: &EnumeratedDevice,
            _context: &CameraOpenContext,
            _configuration: Option<&NativeSensorConfiguration>,
        ) -> Result<OpenedCamera, CameraOpenError> {
            self.log
                .opened
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(device.identity(&self.provider));
            Ok(OpenedCamera {
                info: NativeDeviceInfo {
                    name: device.display_name.clone(),
                    serial: device.serial.known().unwrap_or("synthetic").to_owned(),
                    width: self.width,
                    height: self.height,
                },
                flag: CameraFlag::new(),
                runtime: Box::new(SyntheticRuntime),
                decoder: Box::new(SyntheticDecoder),
                initial_configuration: None,
            })
        }
    }

    fn synthetic_device(
        model: &str,
        serial: &str,
        bus_number: u8,
        address: u8,
    ) -> EnumeratedDevice {
        EnumeratedDevice {
            model: CameraModelId::new(model),
            display_name: format!("Synthetic {model}"),
            serial: CameraSerial::Known(serial.to_owned()),
            bus_number,
            address,
            speed: CameraUsbSpeed::Super,
        }
    }

    fn unsupported_device() -> EnumeratedDevice {
        EnumeratedDevice {
            model: CameraModelId::new("inivation_davis346"),
            display_name: "iniVation DAVIS 346".into(),
            serial: CameraSerial::Unavailable,
            bus_number: 2,
            address: 7,
            speed: CameraUsbSpeed::High,
        }
    }

    #[test]
    fn catalog_reports_supported_and_unsupported_families_explicitly() {
        let log = Arc::new(OpenLog::default());
        let catalog = CameraCatalog::new(
            vec![Box::new(SyntheticProvider::new(
                "synthetic_alt",
                320,
                240,
                Arc::clone(&log),
            ))],
            Box::new(SyntheticEnumerator {
                devices: vec![
                    synthetic_device("synthetic_alt", "ALT-1", 1, 2),
                    unsupported_device(),
                ],
            }),
        );
        let discovered = catalog.discover().unwrap();
        assert_eq!(discovered.len(), 2);
        let supported = discovered
            .iter()
            .find(|camera| camera.model.as_str() == "synthetic_alt")
            .unwrap();
        assert_eq!(supported.support, CameraSupport::Supported);
        assert_eq!(supported.provider.as_str(), "synthetic");
        assert_eq!(supported.speed, CameraUsbSpeed::Super);
        let CameraCapabilities::Declared(capabilities) = supported.capabilities else {
            panic!("provider capabilities must be declared");
        };
        assert_eq!(capabilities.sensor_width, 320);
        assert_eq!(capabilities.sensor_height, 240);
        assert_eq!(capabilities.transport.buffer_bytes, 4096);
        assert!(
            capabilities
                .pixel_mask_profile
                .is_some_and(|profile| profile.sensor_width == 320)
        );

        let unsupported = discovered
            .iter()
            .find(|camera| camera.model.as_str() == "inivation_davis346")
            .unwrap();
        assert_eq!(
            unsupported.support,
            CameraSupport::Unsupported(CameraUnsupportedReason::ProviderAdapterMissing)
        );
        assert_eq!(unsupported.capabilities, CameraCapabilities::Unknown);
        assert_eq!(unsupported.provider.as_str(), "upstream");
    }

    #[test]
    fn identity_prefers_serial_and_falls_back_to_usb_location() {
        let serial_device = synthetic_device("synthetic_alt", "ALT-1", 1, 2);
        let serial_identity = serial_device.identity(&CameraProviderId::new("synthetic"));
        assert_eq!(
            serial_identity.selector,
            CameraSelector::Serial("ALT-1".into())
        );
        assert_eq!(
            serial_identity,
            serial_device.identity(&CameraProviderId::new("synthetic"))
        );

        let location_device = unsupported_device();
        let location_identity = location_device.identity(&CameraProviderId::new("upstream"));
        assert_eq!(
            location_identity.selector,
            CameraSelector::UsbLocation {
                bus_number: 2,
                address: 7,
            }
        );
        assert_ne!(
            location_identity,
            location_device.identity(&CameraProviderId::new("synthetic"))
        );
    }

    #[test]
    fn duplicate_identities_are_rejected_by_discovery() {
        let log = Arc::new(OpenLog::default());
        let catalog = CameraCatalog::new(
            vec![Box::new(SyntheticProvider::new(
                "synthetic_alt",
                320,
                240,
                Arc::clone(&log),
            ))],
            Box::new(SyntheticEnumerator {
                devices: vec![
                    synthetic_device("synthetic_alt", "ALT-1", 1, 2),
                    synthetic_device("synthetic_alt", "ALT-1", 1, 3),
                ],
            }),
        );
        assert!(matches!(
            catalog.discover(),
            Err(CameraDiscoveryError::DuplicateIdentity(_))
        ));
    }

    #[test]
    fn upstream_listed_devices_keep_entries_with_unreadable_serials() {
        let listed = vec![
            devices::ListedDevice {
                device_type: devices::Type::PropheseeEvk4,
                bus_number: 1,
                address: 2,
                speed: neuromorphic_drivers::usb::Speed::Super,
                serial: Ok("EVK-OK".into()),
            },
            devices::ListedDevice {
                device_type: devices::Type::PropheseeEvk4,
                bus_number: 1,
                address: 3,
                speed: neuromorphic_drivers::usb::Speed::Unknown,
                serial: Err(neuromorphic_drivers::usb::Error::Device),
            },
            devices::ListedDevice {
                device_type: devices::Type::PropheseeEvk3Hd,
                bus_number: 2,
                address: 4,
                speed: neuromorphic_drivers::usb::Speed::High,
                serial: Err(neuromorphic_drivers::usb::Error::Rusb(
                    neuromorphic_drivers::rusb::Error::Access,
                )),
            },
        ];
        let enumerated = listed
            .into_iter()
            .map(enumerated_device)
            .collect::<Vec<_>>();
        assert_eq!(enumerated.len(), 3);
        assert_eq!(enumerated[0].serial, CameraSerial::Known("EVK-OK".into()));
        assert_eq!(enumerated[1].serial, CameraSerial::Unavailable);
        assert_eq!(enumerated[2].serial, CameraSerial::Unavailable);
        assert_eq!((enumerated[1].bus_number, enumerated[1].address), (1, 3));
        assert_eq!(enumerated[1].speed, CameraUsbSpeed::Unknown);
        assert_eq!(enumerated[2].model.as_str(), "prophesee_evk3_hd");
        assert_eq!(enumerated[2].speed, CameraUsbSpeed::High);
    }

    fn unreadable_device(model: &str, bus_number: u8, address: u8) -> EnumeratedDevice {
        EnumeratedDevice {
            model: CameraModelId::new(model),
            display_name: format!("Unreadable {model}"),
            serial: CameraSerial::Unavailable,
            bus_number,
            address,
            speed: CameraUsbSpeed::Super,
        }
    }

    #[test]
    fn unreadable_serial_entries_remain_discoverable_with_distinct_locations() {
        let log = Arc::new(OpenLog::default());
        let catalog = CameraCatalog::new(
            vec![Box::new(SyntheticProvider::new(
                "synthetic_alt",
                320,
                240,
                Arc::clone(&log),
            ))],
            Box::new(SyntheticEnumerator {
                devices: vec![
                    unreadable_device("synthetic_alt", 1, 2),
                    unreadable_device("synthetic_alt", 1, 3),
                    synthetic_device("synthetic_alt", "ALT-9", 1, 4),
                ],
            }),
        );
        let discovered = catalog.discover().unwrap();
        assert_eq!(discovered.len(), 3);
        let selectors = discovered
            .iter()
            .map(|camera| camera.identity().selector)
            .collect::<Vec<_>>();
        assert_eq!(
            selectors,
            vec![
                CameraSelector::UsbLocation {
                    bus_number: 1,
                    address: 2,
                },
                CameraSelector::UsbLocation {
                    bus_number: 1,
                    address: 3,
                },
                CameraSelector::Serial("ALT-9".into()),
            ]
        );
        let (opened_camera, opened) = catalog.open(&discovered[0].identity(), None).unwrap();
        assert_eq!(opened_camera.serial, CameraSerial::Unavailable);
        assert_eq!(opened.info.serial, "synthetic");
        assert_eq!(log.opened(), vec![discovered[0].identity()]);
    }

    #[test]
    fn unreadable_entries_with_same_model_and_location_are_duplicate_identities() {
        let log = Arc::new(OpenLog::default());
        let catalog = CameraCatalog::new(
            vec![Box::new(SyntheticProvider::new(
                "synthetic_alt",
                320,
                240,
                Arc::clone(&log),
            ))],
            Box::new(SyntheticEnumerator {
                devices: vec![
                    unreadable_device("synthetic_alt", 1, 2),
                    unreadable_device("synthetic_alt", 1, 2),
                ],
            }),
        );
        assert!(matches!(
            catalog.discover(),
            Err(CameraDiscoveryError::DuplicateIdentity(_))
        ));
    }

    #[test]
    fn open_dispatches_to_the_provider_that_owns_the_model() {
        let log = Arc::new(OpenLog::default());
        let catalog = CameraCatalog::new(
            vec![
                Box::new(SyntheticProvider::new(
                    "synthetic_alt",
                    320,
                    240,
                    Arc::clone(&log),
                )),
                Box::new(SyntheticProvider::new(
                    "synthetic_second",
                    64,
                    32,
                    Arc::clone(&log),
                )),
            ],
            Box::new(SyntheticEnumerator {
                devices: vec![
                    synthetic_device("synthetic_alt", "ALT-1", 1, 2),
                    synthetic_device("synthetic_second", "SECOND-1", 1, 3),
                ],
            }),
        );
        let discovered = catalog.discover().unwrap();
        let second = discovered
            .iter()
            .find(|camera| camera.model.as_str() == "synthetic_second")
            .unwrap();
        let (opened_camera, opened) = catalog.open(&second.identity(), None).unwrap();
        assert_eq!(opened_camera.model.as_str(), "synthetic_second");
        assert_eq!(opened.info.width, 64);
        assert_eq!(opened.info.height, 32);
        let opened = log.opened();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].model.as_str(), "synthetic_second");
        assert_eq!(
            opened[0].selector,
            CameraSelector::Serial("SECOND-1".into())
        );
    }

    #[test]
    fn open_rejects_unsupported_families_without_calling_a_provider() {
        let log = Arc::new(OpenLog::default());
        let catalog = CameraCatalog::new(
            vec![Box::new(SyntheticProvider::new(
                "synthetic_alt",
                320,
                240,
                Arc::clone(&log),
            ))],
            Box::new(SyntheticEnumerator {
                devices: vec![unsupported_device()],
            }),
        );
        let discovered = catalog.discover().unwrap();
        assert!(matches!(
            catalog.open(&discovered[0].identity(), None),
            Err(CameraOpenError::UnsupportedDevice { .. })
        ));
        assert!(log.opened().is_empty());
    }

    #[test]
    fn open_unique_requires_exactly_one_supported_camera() {
        let log = Arc::new(OpenLog::default());
        let empty = CameraCatalog::new(
            vec![Box::new(SyntheticProvider::new(
                "synthetic_alt",
                320,
                240,
                Arc::clone(&log),
            ))],
            Box::new(SyntheticEnumerator { devices: vec![] }),
        );
        assert!(matches!(
            empty.open_unique(None),
            Err(CameraOpenError::NoDevice { .. })
        ));

        let unsupported = CameraCatalog::new(
            vec![Box::new(SyntheticProvider::new(
                "synthetic_alt",
                320,
                240,
                Arc::clone(&log),
            ))],
            Box::new(SyntheticEnumerator {
                devices: vec![unsupported_device()],
            }),
        );
        assert!(matches!(
            unsupported.open_unique(None),
            Err(CameraOpenError::UnsupportedDevice { .. })
        ));

        let multiple = CameraCatalog::new(
            vec![Box::new(SyntheticProvider::new(
                "synthetic_alt",
                320,
                240,
                Arc::clone(&log),
            ))],
            Box::new(SyntheticEnumerator {
                devices: vec![
                    synthetic_device("synthetic_alt", "ALT-1", 1, 2),
                    synthetic_device("synthetic_alt", "ALT-2", 1, 3),
                ],
            }),
        );
        assert!(matches!(
            multiple.open_unique(None),
            Err(CameraOpenError::MultipleDevices { count: 2 })
        ));
    }

    #[test]
    fn device_errors_delegate_nested_usb_classification() {
        let access = devices::Error::PropheseeEvk4(prophesee_evk4::Error::Usb(
            neuromorphic_drivers::usb::Error::BusNumberAndAddressAccessError {
                bus_number: 1,
                address: 2,
                error: neuromorphic_drivers::rusb::Error::Access,
            },
        ));
        assert_eq!(
            device_error_kind(&access),
            CameraOpenErrorKind::PermissionDenied
        );
        let missing = devices::Error::BusNumberAndAddressNotFound {
            bus_number: 1,
            address: 2,
        };
        assert_eq!(
            device_error_kind(&missing),
            CameraOpenErrorKind::Unavailable
        );
        let busy = devices::Error::Usb(neuromorphic_drivers::usb::Error::Busy);
        assert_eq!(device_error_kind(&busy), CameraOpenErrorKind::Busy);
    }

    #[test]
    fn evk4_update_maps_driver_failure_to_native_driver_error() {
        let result = map_driver_update_result(Err(prophesee_evk4::Error::ConfigurationUpdater(
            neuromorphic_drivers::configuration::UpdateError::Failed,
        )));
        assert!(matches!(
            result,
            Err(NativeAcquisitionError::Driver {
                source: neuromorphic_drivers::Error::PropheseeEvk4(
                    prophesee_evk4::Error::ConfigurationUpdater(
                        neuromorphic_drivers::configuration::UpdateError::Failed
                    )
                )
            })
        ));
    }

    fn encode_words(words: &[u16]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    #[test]
    fn evt3_decoder_reuses_scratch_and_returns_exact_capacity_owned_batches() {
        let mut decoder = Evt3Decoder::new(1280, 720, crate::NATIVE_TRANSPORT_BUDGET.buffer_bytes);
        let bytes = encode_words(&[0x6005, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]);
        let first = decoder
            .decode(&bytes, Instant::now(), None)
            .unwrap()
            .unwrap();
        assert_eq!(first.events.len(), 2);
        assert_eq!(first.triggers.len(), 2);
        assert_eq!(first.events.capacity(), first.events.len());
        assert_eq!(first.triggers.capacity(), first.triggers.len());
        assert!(decoder.scratch_events.capacity() >= first.events.len());
        assert!(decoder.scratch_triggers.capacity() >= first.triggers.len());
        assert!(decoder.scratch_events.capacity() <= MAX_NATIVE_BATCH_EVENTS);
        assert!(decoder.scratch_triggers.capacity() <= MAX_NATIVE_BATCH_EVENTS);
        let event_capacity = decoder.scratch_events.capacity();
        let trigger_capacity = decoder.scratch_triggers.capacity();
        let event_pointer = decoder.scratch_events.as_ptr();
        let trigger_pointer = decoder.scratch_triggers.as_ptr();
        let second = decoder
            .decode(&bytes, Instant::now(), None)
            .unwrap()
            .unwrap();
        assert_eq!(decoder.scratch_events.capacity(), event_capacity);
        assert_eq!(decoder.scratch_triggers.capacity(), trigger_capacity);
        assert_eq!(decoder.scratch_events.as_ptr(), event_pointer);
        assert_eq!(decoder.scratch_triggers.as_ptr(), trigger_pointer);
        assert_eq!(second.events, first.events);
        assert_eq!(second.triggers, first.triggers);
        assert_eq!(second.events.capacity(), second.events.len());
        assert_eq!(second.triggers.capacity(), second.triggers.len());
        assert_ne!(second.events.as_ptr(), first.events.as_ptr());
        assert_ne!(second.triggers.as_ptr(), first.triggers.as_ptr());
        let many_triggers = encode_words(
            &[0x6005, 0x0009]
                .into_iter()
                .chain(std::iter::repeat_n(0xA301, 300))
                .collect::<Vec<_>>(),
        );
        let batch = decoder
            .decode(&many_triggers, Instant::now(), None)
            .unwrap()
            .unwrap();
        assert!(batch.triggers.len() >= 300);
        assert_eq!(batch.triggers.capacity(), batch.triggers.len());
        assert!(decoder.scratch_triggers.capacity() >= batch.triggers.len());
        assert!(decoder.scratch_triggers.capacity() <= MAX_NATIVE_BATCH_EVENTS);
    }
}
