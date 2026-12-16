use std::collections::BTreeMap;

use serialport::SerialPortType;

use crate::{PIEZO_USB_PID, PIEZO_USB_VID, RP2040_CDC_PID};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PiezoPortIdentity {
    Usb { vid: u16, pid: u16, serial: String },
    Node(String),
}

fn port_priority(info: &serialport::SerialPortInfo) -> Option<u8> {
    let SerialPortType::UsbPort(usb) = &info.port_type else {
        return None;
    };
    if usb.vid != PIEZO_USB_VID {
        return None;
    }
    if usb.pid == PIEZO_USB_PID {
        return Some(0);
    }
    let product = usb.product.as_deref().unwrap_or("").to_ascii_lowercase();
    if product.contains("piezo") {
        return Some(1);
    }
    if usb.pid == RP2040_CDC_PID {
        return Some(2);
    }
    if product.contains("fs mode") || product.contains("micropython") {
        return Some(3);
    }
    None
}

#[cfg(test)]
pub(crate) fn port_is_piezo(info: &serialport::SerialPortInfo) -> bool {
    port_priority(info).is_some()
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
) -> Result<Option<String>, String> {
    let mut grouped: BTreeMap<PiezoPortIdentity, (u8, String)> = BTreeMap::new();
    for info in ports {
        let Some(priority) = port_priority(&info) else {
            continue;
        };
        let Some(identity) = port_identity(&info) else {
            continue;
        };
        match grouped.get(&identity) {
            Some((existing_priority, existing_port))
                if (*existing_priority, port_path_preference(existing_port))
                    <= (priority, port_path_preference(&info.port_name)) => {}
            _ => {
                grouped.insert(identity, (priority, info.port_name));
            }
        }
    }
    let Some(best_priority) = grouped.values().map(|(priority, _)| *priority).min() else {
        return Ok(None);
    };
    let mut candidates: Vec<String> = grouped
        .into_values()
        .filter(|(priority, _)| *priority == best_priority)
        .map(|(_, port_name)| port_name)
        .collect();
    candidates.sort();
    match candidates.as_slice() {
        [] => Ok(None),
        [port] => Ok(Some(port.clone())),
        _ => Err(format!(
            "multiple piezo serial port candidates: {}",
            candidates.join(", ")
        )),
    }
}

pub fn try_discover_piezo_port() -> Result<Option<String>, String> {
    serialport::available_ports()
        .map_err(|error| format!("piezo serial port enumeration failed: {error}"))
        .and_then(select_piezo_port)
}

pub fn discover_piezo_port() -> Option<String> {
    try_discover_piezo_port().ok().flatten()
}
