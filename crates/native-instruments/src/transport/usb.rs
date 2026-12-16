use std::{
    thread,
    time::{Duration, Instant},
};

use crate::bench::failure::append_bench_log;
use crate::instrument::now_unix_ms;
use crate::scpi::error::{DiscoveryFailure, InstrumentError};
use crate::scpi::link::InstrumentLink;

use super::usbtmc::{BulkTransport, UsbtmcLink};
use super::{QUERY_TIMEOUT, USBTMC_CLASS, USBTMC_PROTOCOLS, USBTMC_SUBCLASS};

struct RusbBulkTransport {
    handle: rusb::DeviceHandle<rusb::GlobalContext>,
}

impl BulkTransport for RusbBulkTransport {
    fn write_bulk(&mut self, endpoint: u8, data: &[u8]) -> Result<usize, InstrumentError> {
        self.handle
            .write_bulk(endpoint, data, QUERY_TIMEOUT)
            .map_err(|error| InstrumentError::UsbBulkOut {
                context: "USBTMC bulk-out transfer failed".to_owned(),
                source: error,
            })
    }

    fn read_bulk(&mut self, endpoint: u8, buffer: &mut [u8]) -> Result<usize, InstrumentError> {
        self.handle
            .read_bulk(endpoint, buffer, QUERY_TIMEOUT)
            .map_err(|error| InstrumentError::UsbBulkIn {
                context: "USBTMC bulk-in transfer failed".to_owned(),
                source: error,
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UsbtmcEndpoints {
    pub(crate) configuration: u8,
    pub(crate) interface: u8,
    pub(crate) setting: u8,
    pub(crate) bulk_in: u8,
    pub(crate) bulk_out: u8,
}

pub(crate) fn find_usbtmc_endpoints(
    device: &rusb::Device<rusb::GlobalContext>,
    key: DiscoveredDeviceKey,
) -> Result<Option<UsbtmcEndpoints>, DiscoveryFailure> {
    let descriptor =
        device
            .device_descriptor()
            .map_err(|error| DiscoveryFailure::DescriptorFailed {
                bus: key.bus_number,
                address: key.address,
                error: error.into(),
            })?;
    let mut fallback: Option<UsbtmcEndpoints> = None;
    for config_index in 0..descriptor.num_configurations() {
        let config = device.config_descriptor(config_index).map_err(|error| {
            DiscoveryFailure::DescriptorFailed {
                bus: key.bus_number,
                address: key.address,
                error: format!("configuration {config_index}: {error}").into(),
            }
        })?;
        for interface in config.interfaces() {
            for interface_descriptor in interface.descriptors() {
                let mut bulk_in: Option<u8> = None;
                let mut bulk_out: Option<u8> = None;
                for endpoint in interface_descriptor.endpoint_descriptors() {
                    if endpoint.transfer_type() != rusb::TransferType::Bulk {
                        continue;
                    }
                    match endpoint.direction() {
                        rusb::Direction::In => bulk_in = Some(endpoint.address()),
                        rusb::Direction::Out => bulk_out = Some(endpoint.address()),
                    }
                }
                let (Some(bulk_in), Some(bulk_out)) = (bulk_in, bulk_out) else {
                    continue;
                };
                let endpoints = UsbtmcEndpoints {
                    configuration: config.number(),
                    interface: interface_descriptor.interface_number(),
                    setting: interface_descriptor.setting_number(),
                    bulk_in,
                    bulk_out,
                };
                let is_usbtmc = interface_descriptor.class_code() == USBTMC_CLASS
                    && interface_descriptor.sub_class_code() == USBTMC_SUBCLASS
                    && USBTMC_PROTOCOLS.contains(&interface_descriptor.protocol_code());
                if is_usbtmc {
                    return Ok(Some(endpoints));
                }
                if fallback.is_none() {
                    fallback = Some(endpoints);
                }
            }
        }
    }
    Ok(fallback)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DiscoveredDeviceKey {
    pub(crate) bus_number: u8,
    pub(crate) address: u8,
}

pub(crate) struct DiscoveredLink {
    pub(crate) link: Box<dyn InstrumentLink>,
    pub(crate) device_key: Option<DiscoveredDeviceKey>,
}

pub(crate) fn device_key(device: &rusb::Device<rusb::GlobalContext>) -> DiscoveredDeviceKey {
    DiscoveredDeviceKey {
        bus_number: device.bus_number(),
        address: device.address(),
    }
}

pub(crate) fn open_claimed_usbtmc_link(
    device: &rusb::Device<rusb::GlobalContext>,
) -> Result<UsbtmcLink, DiscoveryFailure> {
    let key = device_key(device);
    let handle = device
        .open()
        .map_err(|error| DiscoveryFailure::OpenFailed {
            bus: key.bus_number,
            address: key.address,
            error: error.into(),
        })?;
    let endpoints =
        find_usbtmc_endpoints(device, key)?.ok_or(DiscoveryFailure::NoUsbtmcEndpoints {
            bus: key.bus_number,
            address: key.address,
        })?;
    let mut detach_failure: Option<String> = None;
    if let Ok(true) = handle.kernel_driver_active(endpoints.interface)
        && let Err(error) = handle.detach_kernel_driver(endpoints.interface)
    {
        detach_failure = Some(format!("Detach kernel driver failed: {error}"));
    }
    let needs_configuration = match handle.active_configuration() {
        Ok(active) => active != endpoints.configuration,
        Err(_) => true,
    };
    let mut configuration_failure: Option<String> = None;
    if needs_configuration
        && let Err(error) = handle.set_active_configuration(endpoints.configuration)
    {
        configuration_failure = Some(format!("Set active configuration failed: {error}"));
    }
    let claim_failure = |error: String| DiscoveryFailure::ClaimFailed {
        bus: key.bus_number,
        address: key.address,
        interface: endpoints.interface,
        error: error.into(),
    };
    let claim_error = match handle.claim_interface(endpoints.interface) {
        Ok(()) => None,
        Err(first_error) => {
            if let Ok(true) = handle.kernel_driver_active(endpoints.interface)
                && let Err(error) = handle.detach_kernel_driver(endpoints.interface)
            {
                detach_failure = Some(format!(
                    "Retry detach kernel driver after claim failure failed: {error}"
                ));
            }
            match handle.set_active_configuration(endpoints.configuration) {
                Ok(()) => match handle.claim_interface(endpoints.interface) {
                    Ok(()) => None,
                    Err(second_error) => Some(format!(
                        "Claim interface failed: {first_error}. Retry after setting the active configuration failed: {second_error}"
                    )),
                },
                Err(configuration_error) => Some(format!(
                    "Claim interface failed: {first_error}. Retry setting the active configuration failed: {configuration_error}"
                )),
            }
        }
    };
    if let Some(error) = claim_error {
        let mut details = Vec::new();
        if let Some(detach) = detach_failure {
            details.push(detach);
        }
        if let Some(configuration) = configuration_failure {
            details.push(configuration);
        }
        details.push(error);
        return Err(claim_failure(details.join(". ")));
    }
    if endpoints.setting != 0
        && let Err(error) = handle.set_alternate_setting(endpoints.interface, endpoints.setting)
    {
        return Err(claim_failure(format!(
            "Setting alternate setting {} failed: {error}",
            endpoints.setting
        )));
    }
    if let Err(error) = clear_usbtmc_state(&handle, endpoints.interface) {
        let line = format!(
            "bench warning | unix_ms={} | bus={} | address={} | interface={} | USBTMC clear was skipped: {error}",
            now_unix_ms(),
            key.bus_number,
            key.address,
            endpoints.interface
        );
        eprintln!("{line}");
        append_bench_log(&line);
    }
    if let Err(error) = enable_usbtmc_usb488_remote_control(&handle, endpoints.interface) {
        let line = format!(
            "bench warning | unix_ms={} | bus={} | address={} | interface={} | USB488 remote control setup was skipped: {error}",
            now_unix_ms(),
            key.bus_number,
            key.address,
            endpoints.interface
        );
        eprintln!("{line}");
        append_bench_log(&line);
    }
    Ok(UsbtmcLink::from_parts(
        Box::new(RusbBulkTransport { handle }),
        endpoints.bulk_in,
        endpoints.bulk_out,
    ))
}

fn clear_usbtmc_state(
    handle: &rusb::DeviceHandle<rusb::GlobalContext>,
    interface: u8,
) -> Result<(), String> {
    let mut status = [0u8; 1];
    let read = handle
        .read_control(0xA1, 5, 0, u16::from(interface), &mut status, QUERY_TIMEOUT)
        .map_err(|error| format!("INITIATE_CLEAR control transfer failed: {error}"))?;
    if read == 0 || status[0] == 0x80 {
        return Err(format!("INITIATE_CLEAR returned status {:#04x}", status[0]));
    }
    let deadline = Instant::now() + QUERY_TIMEOUT;
    loop {
        let mut check = [0u8; 2];
        let read = handle
            .read_control(0xA1, 6, 0, u16::from(interface), &mut check, QUERY_TIMEOUT)
            .map_err(|error| format!("CHECK_CLEAR_STATUS control transfer failed: {error}"))?;
        if read == 0 {
            return Err("CHECK_CLEAR_STATUS returned no data".to_owned());
        }
        match check[0] {
            1 => return Ok(()),
            2 if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            2 => return Err("CHECK_CLEAR_STATUS stayed pending".to_owned()),
            other => {
                return Err(format!("CHECK_CLEAR_STATUS returned status {other:#04x}"));
            }
        }
    }
}

fn enable_usbtmc_usb488_remote_control(
    handle: &rusb::DeviceHandle<rusb::GlobalContext>,
    interface: u8,
) -> Result<(), String> {
    let mut capabilities = [0u8; 0x18];
    let read = handle
        .read_control(
            0xA1,
            7,
            0,
            u16::from(interface),
            &mut capabilities,
            QUERY_TIMEOUT,
        )
        .map_err(|error| format!("GET_CAPABILITIES control transfer failed: {error}"))?;
    if read < 0x0F || capabilities[0x0E] & 0x02 == 0 {
        return Ok(());
    }
    let mut response = [0u8; 1];
    handle
        .read_control(
            0xA1,
            0xA0,
            1,
            u16::from(interface),
            &mut response,
            QUERY_TIMEOUT,
        )
        .map_err(|error| format!("REN_CONTROL control transfer failed: {error}"))?;
    Ok(())
}
