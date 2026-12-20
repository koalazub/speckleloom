use crate::{ProtocolError, configuration, diagnostics::Diagnostics, wire};
use native_stream_types::FrameGeometry;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Camera,
    Synthetic,
    Replay,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Synthetic => "Synthetic demo",
            Self::Replay => "Replay",
        }
    }

    pub fn wire_source(self) -> wire::Source {
        wire::Source::from(self)
    }
}

impl From<Source> for wire::Source {
    fn from(source: Source) -> Self {
        match source {
            Source::Camera => Self::Camera,
            Source::Synthetic => Self::Synthetic,
            Source::Replay => Self::Replay,
        }
    }
}

impl From<wire::Source> for Source {
    fn from(source: wire::Source) -> Self {
        match source {
            wire::Source::Camera => Self::Camera,
            wire::Source::Synthetic => Self::Synthetic,
            wire::Source::Replay => Self::Replay,
        }
    }
}

pub fn source_from_wire(source: impl Into<wire::raw::Source>) -> Result<Source, ProtocolError> {
    let source = wire::Source::try_from(source.into()).map_err(ProtocolError::UnknownEnum)?;
    Ok(Source::from(source))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceIdentity {
    pub model: String,
    pub serial: String,
}

impl DeviceIdentity {
    pub fn model_or_unknown(&self) -> Option<&str> {
        (!self.model.is_empty()).then_some(self.model.as_str())
    }

    pub fn serial_or_unknown(&self) -> Option<&str> {
        (!self.serial.is_empty()).then_some(self.serial.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceStatus {
    Connected(DeviceIdentity),
    Disconnected {
        identity: DeviceIdentity,
        error: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameData {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub sensor_clock_us: u64,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CommonMessage {
    Devices(Vec<DeviceStatus>),
    Ready {
        source: Source,
        device: Option<crate::DeviceDescriptor>,
        sensor_clock_us: u64,
    },
    Diagnostics(Box<Diagnostics>),
    Frame(FrameData),
    Error {
        category: String,
        message: String,
    },
    Finished {
        total_events: u64,
        elapsed_seconds: f64,
        error: Option<String>,
    },
    DeviceCapabilities(configuration::Evk4DeviceCapabilities),
    ConfigurationState(Box<configuration::ConfigurationState>),
    Command(crate::commands::Command),
    Piezo(Box<native_stream_types::PiezoBatch>),
    Lvdt(Box<native_stream_types::LvdtBatch>),
}

pub fn decode_device_identity(device: wire::Device<'_>) -> DeviceIdentity {
    DeviceIdentity {
        model: match device.name() {
            Some(name) => name.to_owned(),
            None => String::new(),
        },
        serial: match device.serial() {
            Some(serial) => serial.to_owned(),
            None => String::new(),
        },
    }
}

pub fn decode_device_descriptor(device: wire::Device<'_>) -> crate::DeviceDescriptor {
    crate::DeviceDescriptor {
        name: match device.name() {
            Some(name) => name.to_owned(),
            None => String::new(),
        },
        serial: match device.serial() {
            Some(serial) => serial.to_owned(),
            None => String::new(),
        },
        width: device.width(),
        height: device.height(),
        error: device
            .error()
            .filter(|error| !error.is_empty())
            .map(str::to_owned),
    }
}

pub fn decode_device_list(list: wire::DeviceList<'_>) -> Vec<DeviceStatus> {
    match list.devices() {
        Some(items) => items
            .iter()
            .map(|item| {
                let identity = decode_device_identity(item);
                match item.error().filter(|error| !error.is_empty()) {
                    Some(error) => DeviceStatus::Disconnected {
                        identity,
                        error: Some(error.to_owned()),
                    },
                    None => DeviceStatus::Connected(identity),
                }
            })
            .collect(),
        None => Vec::new(),
    }
}

pub fn decode_frame(
    frame: wire::Frame<'_>,
    last_sequence: &mut u64,
) -> Result<FrameData, ProtocolError> {
    let pixels = frame.pixels().ok_or(ProtocolError::InvalidFramePixels)?;
    let geometry = FrameGeometry::new(
        frame.width(),
        frame.height(),
        frame.sensor_width(),
        frame.sensor_height(),
    )
    .map_err(ProtocolError::InvalidFrameGeometry)?;
    geometry
        .validate_pixels(pixels.len())
        .map_err(ProtocolError::InvalidFrameGeometry)?;
    validate_frame_pixels(pixels.bytes())?;
    if frame.sequence() <= *last_sequence {
        return Err(ProtocolError::InvalidSequence {
            previous: *last_sequence,
            received: frame.sequence(),
        });
    }
    *last_sequence = frame.sequence();
    Ok(FrameData {
        sequence: frame.sequence(),
        width: geometry.width(),
        height: geometry.height(),
        sensor_width: geometry.sensor().width(),
        sensor_height: geometry.sensor().height(),
        sensor_clock_us: frame.sensor_clock_us(),
        pixels: pixels.bytes().to_vec(),
    })
}

pub fn validate_frame_pixels(pixels: &[u8]) -> Result<(), ProtocolError> {
    if pixels.iter().any(|pixel| *pixel > 2) {
        return Err(ProtocolError::InvalidFramePixels);
    }
    Ok(())
}
