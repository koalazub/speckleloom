use std::collections::BTreeMap;
use std::fmt::{Display, Formatter};

use serialport::SerialPortType;

use crate::{PIEZO_USB_PID, PIEZO_USB_VID, RP2040_CDC_PID};

#[derive(Clone, Debug)]
pub enum PiezoDiscoveryError {
    Enumerate {
        source: serialport::Error,
    },
    MultipleCandidates {
        candidates: Vec<String>,
    },
    UnconfirmedCandidates {
        candidates: Vec<String>,
    },
}

impl Display for PiezoDiscoveryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Enumerate { source } => {
                write!(formatter, "piezo serial port enumeration failed: {source}")
            }
            Self::MultipleCandidates { candidates } => write!(
                formatter,
                "multiple piezo serial port candidates: {}",
                candidates.join(", ")
            ),
            Self::UnconfirmedCandidates { candidates } => write!(
                formatter,
                "unconfirmed piezo serial port candidates (generic RP2040 CDC or MicroPython device requires explicit piezo product identification): {}",
                candidates.join(", ")
            ),
        }
    }
}

impl std::error::Error for PiezoDiscoveryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Enumerate { source } => Some(source),
            Self::MultipleCandidates { .. } | Self::UnconfirmedCandidates { .. } => None,
        }
    }
}

impl From<serialport::Error> for PiezoDiscoveryError {
    fn from(source: serialport::Error) -> Self {
        Self::Enumerate { source }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PiezoPortKind {
    KnownUsbId,
    ExplicitProduct,
    UnconfirmedGenericRp2040,
}

impl PiezoPortKind {
    fn is_confirmed(self) -> bool {
        !matches!(self, Self::UnconfirmedGenericRp2040)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PiezoPortIdentity {
    Usb { vid: u16, pid: u16, serial: String },
    Node(String),
}

fn classify_port(info: &serialport::SerialPortInfo) -> Option<PiezoPortKind> {
    let SerialPortType::UsbPort(usb) = &info.port_type else {
        return None;
    };
    if usb.vid != PIEZO_USB_VID {
        return None;
    }
    if usb.pid == PIEZO_USB_PID {
        return Some(PiezoPortKind::KnownUsbId);
    }
    let product = usb.product.as_deref().unwrap_or("").to_ascii_lowercase();
    let manufacturer = usb
        .manufacturer
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    if product.contains("piezo") {
        return Some(PiezoPortKind::ExplicitProduct);
    }
    if usb.pid == RP2040_CDC_PID
        || product.contains("fs mode")
        || product.contains("micropython")
        || manufacturer.contains("micropython")
    {
        return Some(PiezoPortKind::UnconfirmedGenericRp2040);
    }
    None
}

#[cfg(test)]
pub(crate) fn port_is_piezo(info: &serialport::SerialPortInfo) -> bool {
    classify_port(info).is_some()
}

fn port_base_name(port_name: &str) -> String {
    port_name
        .strip_prefix("/dev/cu.")
        .or_else(|| port_name.strip_prefix("/dev/tty."))
        .unwrap_or(port_name)
        .to_owned()
}

fn port_path_preference(port_name: &str) -> (u8, &str) {
    let preference = if port_name.starts_with("/dev/cu.") {
        0
    } else {
        1
    };
    (preference, port_name)
}

fn port_identity(info: &serialport::SerialPortInfo) -> Option<PiezoPortIdentity> {
    let SerialPortType::UsbPort(usb) = &info.port_type else {
        return None;
    };
    let serial = usb
        .serial_number
        .as_deref()
        .map(str::trim)
        .filter(|serial| !serial.is_empty());
    Some(match serial {
        Some(serial) => PiezoPortIdentity::Usb {
            vid: usb.vid,
            pid: usb.pid,
            serial: serial.to_owned(),
        },
        None => PiezoPortIdentity::Node(port_base_name(&info.port_name)),
    })
}

pub(crate) fn select_piezo_port(
    ports: Vec<serialport::SerialPortInfo>,
) -> Result<Option<String>, PiezoDiscoveryError> {
    let mut grouped: BTreeMap<PiezoPortIdentity, (PiezoPortKind, String)> = BTreeMap::new();
    for info in ports {
        let Some(kind) = classify_port(&info) else {
            continue;
        };
        let Some(identity) = port_identity(&info) else {
            continue;
        };
        match grouped.get(&identity) {
            Some((existing_kind, existing_port))
                if (*existing_kind, port_path_preference(existing_port))
                    <= (kind, port_path_preference(&info.port_name)) => {}
            _ => {
                grouped.insert(identity, (kind, info.port_name));
            }
        }
    }
    let mut confirmed: Vec<(PiezoPortKind, String)> = Vec::new();
    let mut unconfirmed: Vec<String> = Vec::new();
    for (kind, port_name) in grouped.into_values() {
        if kind.is_confirmed() {
            confirmed.push((kind, port_name));
        } else {
            unconfirmed.push(port_name);
        }
    }
    if let Some(best_kind) = confirmed.iter().map(|(kind, _)| *kind).min() {
        let mut candidates: Vec<String> = confirmed
            .into_iter()
            .filter(|(kind, _)| *kind == best_kind)
            .map(|(_, port_name)| port_name)
            .collect();
        candidates.sort();
        let only = match candidates.as_slice() {
            [port] => Some(port.clone()),
            _ => None,
        };
        if let Some(port) = only {
            return Ok(Some(port));
        }
        return Err(PiezoDiscoveryError::MultipleCandidates { candidates });
    }
    if unconfirmed.is_empty() {
        return Ok(None);
    }
    unconfirmed.sort();
    Err(PiezoDiscoveryError::UnconfirmedCandidates {
        candidates: unconfirmed,
    })
}

pub fn try_discover_piezo_port() -> Result<Option<String>, PiezoDiscoveryError> {
    let ports = serialport::available_ports()?;
    select_piezo_port(ports)
}
