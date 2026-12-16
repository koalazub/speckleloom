use crate::{ProtocolError, configuration, diagnostics::Diagnostics, wire};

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
        match self {
            Self::Camera => wire::Source::Camera,
            Self::Synthetic => wire::Source::Synthetic,
            Self::Replay => wire::Source::Replay,
        }
    }
}

pub fn source_from_wire(source: wire::Source) -> Result<Source, ProtocolError> {
    match source {
        wire::Source::Camera => Ok(Source::Camera),
        wire::Source::Synthetic => Ok(Source::Synthetic),
        wire::Source::Replay => Ok(Source::Replay),
        _ => Err(ProtocolError::UnknownUnion),
    }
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
}

pub fn decode_device_identity(device: wire::Device<'_>) -> DeviceIdentity {
    DeviceIdentity {
        model: device.name().unwrap_or_default().to_owned(),
        serial: device.serial().unwrap_or_default().to_owned(),
    }
}

pub fn decode_device_descriptor(device: wire::Device<'_>) -> crate::DeviceDescriptor {
    crate::DeviceDescriptor {
        name: device.name().unwrap_or_default().to_owned(),
        serial: device.serial().unwrap_or_default().to_owned(),
        width: device.width(),
        height: device.height(),
        error: device
            .error()
            .filter(|error| !error.is_empty())
            .map(str::to_owned),
    }
}

pub fn decode_device_list(list: wire::DeviceList<'_>) -> Vec<DeviceStatus> {
    list.devices()
        .map(|items| {
            items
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
                .collect()
        })
        .unwrap_or_default()
}

pub fn decode_frame(
    frame: wire::Frame<'_>,
    last_sequence: &mut u64,
) -> Result<FrameData, ProtocolError> {
    let pixels = frame.pixels().ok_or(ProtocolError::InvalidFramePixels)?;
    let count = (frame.width() as usize)
        .checked_mul(frame.height() as usize)
        .ok_or(ProtocolError::InvalidFrameDimensions)?;
    validate_frame_geometry(
        frame.width(),
        frame.height(),
        frame.sensor_width(),
        frame.sensor_height(),
        count,
    )?;
    if count != pixels.len() {
        return Err(ProtocolError::InvalidFrameDimensions);
    }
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
        width: frame.width(),
        height: frame.height(),
        sensor_width: frame.sensor_width(),
        sensor_height: frame.sensor_height(),
        sensor_clock_us: frame.sensor_clock_us(),
        pixels: pixels.bytes().to_vec(),
    })
}

pub fn validate_frame_geometry(
    width: u32,
    height: u32,
    sensor_width: u32,
    sensor_height: u32,
    pixel_count: usize,
) -> Result<(), ProtocolError> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .ok_or(ProtocolError::InvalidFrameDimensions)?;
    if width == 0
        || height == 0
        || width > native_stream_types::MAX_NATIVE_PREVIEW_EDGE
        || height > native_stream_types::MAX_NATIVE_PREVIEW_EDGE
        || sensor_width == 0
        || sensor_height == 0
        || width > sensor_width
        || height > sensor_height
        || expected != pixel_count
    {
        return Err(ProtocolError::InvalidFrameDimensions);
    }
    Ok(())
}

pub fn validate_frame_pixels(pixels: &[u8]) -> Result<(), ProtocolError> {
    if pixels.iter().any(|pixel| *pixel > 2) {
        return Err(ProtocolError::InvalidFramePixels);
    }
    Ok(())
}
