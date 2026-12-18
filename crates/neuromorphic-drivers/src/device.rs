use crate::flag;
use crate::usb;
use rusb::UsbContext;

#[derive(Debug, Clone)]
pub struct ListedDevice {
    pub bus_number: u8,
    pub address: u8,
    pub speed: usb::Speed,
    pub serial: Result<String, usb::Error>,
}

pub(crate) fn collect_listed_devices<Candidate>(
    candidates: impl IntoIterator<Item = Candidate>,
    vendor_and_product_ids: &[(u16, u16)],
    mut device_ids: impl FnMut(&Candidate) -> rusb::Result<(u16, u16)>,
    mut usb_location: impl FnMut(&Candidate) -> (u8, u8, usb::Speed),
    mut read_serial: impl FnMut(&Candidate) -> rusb::Result<Option<String>>,
) -> Vec<ListedDevice> {
    let mut result = Vec::new();
    for candidate in candidates {
        let ids = match device_ids(&candidate) {
            Ok(ids) => ids,
            Err(_) => continue,
        };
        if !vendor_and_product_ids.contains(&ids) {
            continue;
        }
        let (bus_number, address, speed) = usb_location(&candidate);
        let serial = match read_serial(&candidate) {
            Ok(Some(serial)) => Ok(serial),
            Ok(None) => continue,
            Err(error) => Err(error.into()),
        };
        result.push(ListedDevice {
            bus_number,
            address,
            speed,
            serial,
        });
    }
    result
}

#[derive(Debug, Clone, Copy)]
pub struct TemperatureCelsius(pub f32);

pub type HandleAndProperties = (rusb::DeviceHandle<rusb::Context>, (u16, u16), String);

#[derive(Debug, Clone, Copy)]
pub enum SerialOrBusNumberAndAddress<'a> {
    Serial(&'a str),
    BusNumberAndAddress((u8, u8)),
    None,
}

pub trait Usb: Sized {
    type Adapter;
    type Configuration;
    type Error;
    type Properties;

    const VENDOR_AND_PRODUCT_IDS: &'static [(u16, u16)];

    const PROPERTIES: Self::Properties;

    const DEFAULT_USB_CONFIGURATION: usb::Configuration;

    fn read_serial(handle: &mut rusb::DeviceHandle<rusb::Context>) -> rusb::Result<Option<String>>;

    fn default_configuration(&self) -> Self::Configuration;

    fn current_configuration(&self) -> Self::Configuration;

    fn update_configuration(&self, configuration: Self::Configuration) -> Result<(), Self::Error>;

    fn open<IntoError, IntoWarning>(
        serial_or_bus_number_and_address: SerialOrBusNumberAndAddress<'_>,
        configuration: Self::Configuration,
        usb_configuration: &usb::Configuration,
        event_loop: std::sync::Arc<usb::EventLoop>,
        flag: flag::Flag<IntoError, IntoWarning>,
    ) -> Result<Self, Self::Error>
    where
        IntoError: From<Self::Error> + Clone + Send + 'static,
        IntoWarning: From<crate::usb::Overflow> + Clone + Send + 'static;

    fn next_with_timeout(&self, timeout: &std::time::Duration) -> Option<usb::BufferView<'_>>;

    fn backlog(&self) -> usize;

    fn clutch(&self) -> usb::Clutch;

    fn vendor_and_product_id(&self) -> (u16, u16);

    fn serial(&self) -> String;

    fn chip_firmware_configuration(&self) -> Self::Configuration;

    fn bus_number(&self) -> u8;

    fn address(&self) -> u8;

    fn speed(&self) -> usb::Speed;

    fn create_adapter(&self) -> Self::Adapter;

    fn list_devices(devices: &rusb::DeviceList<rusb::Context>) -> rusb::Result<Vec<ListedDevice>> {
        Ok(collect_listed_devices(
            devices.iter(),
            Self::VENDOR_AND_PRODUCT_IDS,
            |device| {
                let descriptor = device.device_descriptor()?;
                Ok((descriptor.vendor_id(), descriptor.product_id()))
            },
            |device| (device.bus_number(), device.address(), device.speed().into()),
            |device| Self::read_serial(&mut device.open()?),
        ))
    }

    fn open_any(context: &rusb::Context) -> Result<HandleAndProperties, usb::Error> {
        match context.devices()?.iter().find_map(
            |device| -> Option<rusb::Result<HandleAndProperties>> {
                match device.device_descriptor() {
                    Ok(descriptor) => {
                        let device_vendor_and_product_id =
                            (descriptor.vendor_id(), descriptor.product_id());
                        if Self::VENDOR_AND_PRODUCT_IDS
                            .iter()
                            .any(|vendor_and_product_id| {
                                device_vendor_and_product_id == *vendor_and_product_id
                            })
                        {
                            let mut handle = match device.open() {
                                Ok(handle) => handle,
                                Err(error) => return Some(Err(error)),
                            };
                            let device_serial = match Self::read_serial(&mut handle) {
                                Ok(Some(serial)) => serial,
                                Ok(None) => return None,
                                Err(_) => return None,
                            };
                            if let Err(error) = handle.set_auto_detach_kernel_driver(true) {
                                return Some(Err(error));
                            }
                            Some(Ok((handle, device_vendor_and_product_id, device_serial)))
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                }
            },
        ) {
            Some(result) => Ok(result?),
            None => Err(usb::Error::Device),
        }
    }

    fn open_serial(
        context: &rusb::Context,
        serial: &str,
    ) -> Result<HandleAndProperties, usb::Error> {
        match context.devices()?.iter().find_map(
            |device| -> Option<rusb::Result<HandleAndProperties>> {
                match device.device_descriptor() {
                    Ok(descriptor) => {
                        let device_vendor_and_product_id =
                            (descriptor.vendor_id(), descriptor.product_id());
                        if Self::VENDOR_AND_PRODUCT_IDS
                            .iter()
                            .any(|vendor_and_product_id| {
                                device_vendor_and_product_id == *vendor_and_product_id
                            })
                        {
                            let mut handle = match device.open() {
                                Ok(handle) => handle,
                                Err(error) => return Some(Err(error)),
                            };
                            let device_serial = match Self::read_serial(&mut handle) {
                                Ok(Some(serial)) => serial,
                                Ok(None) => return None,
                                Err(_) => return None,
                            };
                            if *serial == device_serial {
                                if let Err(error) = handle.set_auto_detach_kernel_driver(true) {
                                    return Some(Err(error));
                                }
                                Some(Ok((handle, device_vendor_and_product_id, device_serial)))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                }
            },
        ) {
            Some(result) => Ok(result?),
            None => Err(usb::Error::Serial((*serial).to_owned())),
        }
    }

    fn open_bus_number_and_address(
        context: &rusb::Context,
        bus_number: u8,
        address: u8,
    ) -> Result<HandleAndProperties, usb::Error> {
        match context.devices()?.iter().find_map(
            |device| -> Option<Result<HandleAndProperties, usb::Error>> {
                if device.bus_number() == bus_number && device.address() == address {
                    Some(match device.device_descriptor() {
                        Ok(descriptor) => {
                            let device_vendor_and_product_id =
                                (descriptor.vendor_id(), descriptor.product_id());
                            if Self::VENDOR_AND_PRODUCT_IDS
                                .iter()
                                .any(|vendor_and_product_id| {
                                    device_vendor_and_product_id == *vendor_and_product_id
                                })
                            {
                                let mut handle = match device.open() {
                                    Ok(handle) => handle,
                                    Err(error) => return Some(Err(error.into())),
                                };
                                match Self::read_serial(&mut handle) {
                                    Ok(Some(serial)) => {
                                        if let Err(error) =
                                            handle.set_auto_detach_kernel_driver(true)
                                        {
                                            return Some(Err(error.into()));
                                        }
                                        Ok((handle, device_vendor_and_product_id, serial))
                                    }
                                    Ok(None) => {
                                        Err(usb::Error::BusNumberAndAddressUnsupportedDevice {
                                            bus_number,
                                            address,
                                        })
                                    }
                                    Err(error) => Err(usb::Error::BusNumberAndAddressAccessError {
                                        bus_number,
                                        address,
                                        error,
                                    }),
                                }
                            } else {
                                Err(usb::Error::BusNumberAndAddressUnexpectedIds {
                                    bus_number,
                                    address,
                                    vendor_id: device_vendor_and_product_id.0,
                                    product_id: device_vendor_and_product_id.1,
                                })
                            }
                        }
                        Err(error) => Err(usb::Error::BusNumberAndAddressAccessError {
                            bus_number,
                            address,
                            error,
                        }),
                    })
                } else {
                    None
                }
            },
        ) {
            Some(result) => Ok(result?),
            None => Err(usb::Error::BusNumberAndAddressNotFound {
                bus_number,
                address,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET_IDS: &[(u16, u16)] = &[(0x04B4, 0x00F5), (0x31F7, 0x0003)];

    #[derive(Clone, Copy)]
    struct Candidate {
        bus_number: u8,
        address: u8,
        speed: usb::Speed,
        descriptor: rusb::Result<(u16, u16)>,
        serial: rusb::Result<Option<&'static str>>,
    }

    fn collect(candidates: Vec<Candidate>) -> Vec<ListedDevice> {
        collect_listed_devices(
            candidates,
            TARGET_IDS,
            |candidate| candidate.descriptor,
            |candidate| (candidate.bus_number, candidate.address, candidate.speed),
            |candidate| candidate.serial.map(|serial| serial.map(str::to_owned)),
        )
    }

    fn candidate(
        bus_number: u8,
        address: u8,
        descriptor: rusb::Result<(u16, u16)>,
        serial: rusb::Result<Option<&'static str>>,
    ) -> Candidate {
        Candidate {
            bus_number,
            address,
            speed: usb::Speed::Super,
            descriptor,
            serial,
        }
    }

    #[test]
    fn descriptor_failures_never_abort_enumeration_of_other_devices() {
        let listed = collect(vec![
            candidate(1, 2, Err(rusb::Error::Access), Ok(Some("SKIPPED"))),
            candidate(1, 3, Ok((0x04B4, 0x00F5)), Ok(Some("EVK-1"))),
            candidate(1, 4, Ok((0x1234, 0x5678)), Ok(Some("NOT-TARGET"))),
            candidate(2, 7, Ok((0x31F7, 0x0003)), Ok(Some("EVK-2"))),
        ]);
        assert_eq!(listed.len(), 2);
        assert_eq!((listed[0].bus_number, listed[0].address), (1, 3));
        assert_eq!(
            listed[0].serial.as_ref().map(String::as_str).ok(),
            Some("EVK-1")
        );
        assert_eq!((listed[1].bus_number, listed[1].address), (2, 7));
        assert_eq!(
            listed[1].serial.as_ref().map(String::as_str).ok(),
            Some("EVK-2")
        );
    }

    #[test]
    fn unreadable_devices_remain_listed_with_error_serial_and_location() {
        let listed = collect(vec![
            candidate(1, 2, Ok((0x04B4, 0x00F5)), Err(rusb::Error::Access)),
            candidate(1, 3, Ok((0x04B4, 0x00F5)), Ok(Some("EVK-OK"))),
            candidate(2, 4, Ok((0x31F7, 0x0003)), Err(rusb::Error::Busy)),
            candidate(2, 5, Ok((0x04B4, 0x00F5)), Ok(None)),
        ]);
        assert_eq!(listed.len(), 3);
        assert_eq!((listed[0].bus_number, listed[0].address), (1, 2));
        assert!(matches!(
            listed[0].serial,
            Err(usb::Error::Rusb(rusb::Error::Access))
        ));
        assert_eq!(
            listed[1].serial.as_ref().map(String::as_str).ok(),
            Some("EVK-OK")
        );
        assert_eq!((listed[2].bus_number, listed[2].address), (2, 4));
        assert!(matches!(
            listed[2].serial,
            Err(usb::Error::Rusb(rusb::Error::Busy))
        ));
        assert!(matches!(listed[0].speed, usb::Speed::Super));
        assert!(matches!(listed[1].speed, usb::Speed::Super));
        assert!(matches!(listed[2].speed, usb::Speed::Super));
    }

    #[test]
    fn empty_candidate_list_returns_empty_result() {
        assert!(collect(Vec::new()).is_empty());
    }
}
