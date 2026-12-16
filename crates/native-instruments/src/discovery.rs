use crate::bench::failure::{BenchFailure, failed_display_state};
use crate::bench::status::BenchInstrumentTargets;
use crate::bench::worker::WorkerInstrument;
use crate::instrument::{InstrumentDisplayState, InstrumentKind, KEYSIGHT_USB_VID};
use crate::scpi::attributes::{format_attribute_value, parse_attribute_value, registry_for};
use crate::scpi::error::DiscoveryFailure;
use crate::scpi::identity::{bounded_snippet, expected_bench_identities, verify_identity_response};
use crate::scpi::link::InstrumentLink;
use crate::transport::usb::{
    DiscoveredDeviceKey, DiscoveredLink, UsbtmcEndpoints, device_key, find_usbtmc_endpoints,
    open_claimed_usbtmc_link,
};

pub(crate) fn identify_instrument_link(
    link: &mut dyn InstrumentLink,
    key: DiscoveredDeviceKey,
) -> Result<InstrumentKind, DiscoveryFailure> {
    let raw = link
        .query("*IDN?")
        .map_err(|error| DiscoveryFailure::IdentifyQueryFailed {
            bus: key.bus_number,
            address: key.address,
            error: error.into(),
        })?;
    if verify_identity_response(InstrumentKind::WaveformGenerator, &raw).is_ok() {
        return Ok(InstrumentKind::WaveformGenerator);
    }
    if verify_identity_response(InstrumentKind::Oscilloscope, &raw).is_ok() {
        return Ok(InstrumentKind::Oscilloscope);
    }
    Err(DiscoveryFailure::IdentityMismatch {
        bus: key.bus_number,
        address: key.address,
        expected: expected_bench_identities(),
        got: bounded_snippet(&raw),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UsbDeviceDescriptor {
    pub(crate) key: DiscoveredDeviceKey,
    pub(crate) vendor_id: u16,
    pub(crate) product_id: u16,
}

pub(crate) enum UsbDiscoveryEntry {
    Device(UsbDeviceDescriptor),
    DescriptorFailed {
        key: DiscoveredDeviceKey,
        error: String,
    },
}

pub(crate) trait BenchUsbBackend: Send {
    fn enumerate(&mut self) -> Result<Vec<UsbDiscoveryEntry>, DiscoveryFailure>;

    fn open_link(
        &mut self,
        device: &UsbDeviceDescriptor,
    ) -> Result<Box<dyn InstrumentLink>, DiscoveryFailure>;

    fn selected_endpoints(
        &mut self,
        _device: &UsbDeviceDescriptor,
    ) -> Result<Option<UsbtmcEndpoints>, DiscoveryFailure> {
        Ok(None)
    }
}

pub(crate) struct RusbBenchUsbBackend {
    devices: Vec<rusb::Device<rusb::GlobalContext>>,
}

impl RusbBenchUsbBackend {
    pub(crate) fn new() -> Self {
        Self {
            devices: Vec::new(),
        }
    }
}

impl BenchUsbBackend for RusbBenchUsbBackend {
    fn enumerate(&mut self) -> Result<Vec<UsbDiscoveryEntry>, DiscoveryFailure> {
        let devices = rusb::devices().map_err(|error| DiscoveryFailure::EnumerateFailed {
            error: error.into(),
        })?;
        self.devices = devices.iter().collect();
        Ok(self
            .devices
            .iter()
            .map(|device| {
                let key = device_key(device);
                match device.device_descriptor() {
                    Ok(descriptor) => UsbDiscoveryEntry::Device(UsbDeviceDescriptor {
                        key,
                        vendor_id: descriptor.vendor_id(),
                        product_id: descriptor.product_id(),
                    }),
                    Err(error) => UsbDiscoveryEntry::DescriptorFailed {
                        key,
                        error: error.to_string(),
                    },
                }
            })
            .collect())
    }

    fn open_link(
        &mut self,
        device: &UsbDeviceDescriptor,
    ) -> Result<Box<dyn InstrumentLink>, DiscoveryFailure> {
        let Some(rusb_device) = self
            .devices
            .iter()
            .find(|candidate| device_key(candidate) == device.key)
        else {
            return Err(DiscoveryFailure::OpenFailed {
                bus: device.key.bus_number,
                address: device.key.address,
                error: "device disappeared before it could be opened".into(),
            });
        };
        open_claimed_usbtmc_link(rusb_device).map(|link| Box::new(link) as Box<dyn InstrumentLink>)
    }

    fn selected_endpoints(
        &mut self,
        device: &UsbDeviceDescriptor,
    ) -> Result<Option<UsbtmcEndpoints>, DiscoveryFailure> {
        let Some(rusb_device) = self
            .devices
            .iter()
            .find(|candidate| device_key(candidate) == device.key)
        else {
            return Ok(None);
        };
        find_usbtmc_endpoints(rusb_device, device.key)
    }
}

#[derive(Default)]
pub(crate) struct DiscoveryDisplays {
    pub(crate) wavegen: InstrumentDisplayState,
    pub(crate) scope: InstrumentDisplayState,
}

pub(crate) fn discovery_display_for_missing(
    kind: InstrumentKind,
    allow_discovery: bool,
    attributed_devices: usize,
    enumeration_failure: Option<&DiscoveryFailure>,
    failures: &[DiscoveryFailure],
) -> InstrumentDisplayState {
    if !allow_discovery {
        return InstrumentDisplayState::Unreachable;
    }
    if let Some(enumeration_failure) = enumeration_failure {
        let failure = BenchFailure::for_instrument(
            kind,
            "discover",
            format!("The {} could not be detected on USB.", kind.name()),
            "Check that the USB hub is connected and powered, then choose Recheck USB.",
            enumeration_failure.to_string(),
        );
        return failed_display_state(failure);
    }
    if attributed_devices == 0 && failures.is_empty() {
        return InstrumentDisplayState::Unreachable;
    }
    if failures.is_empty() {
        let failure = BenchFailure::for_instrument(
            kind,
            "discover",
            format!("The {} on USB was not recognised.", kind.name()),
            format!(
                "Check that the connected Keysight {} has serial number {} and is powered, then choose Recheck USB.",
                kind.model(),
                kind.serial()
            ),
            "A Keysight USB device was present but no expected *IDN? identity matched.".to_owned(),
        );
        return failed_display_state(failure);
    }
    let technical_detail = failures
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" | ");
    let has_identity_mismatch = failures
        .iter()
        .any(|failure| matches!(failure, DiscoveryFailure::IdentityMismatch { .. }));
    let has_open_failure = failures
        .iter()
        .any(|failure| matches!(failure, DiscoveryFailure::OpenFailed { .. }));
    let has_claim_failure = failures
        .iter()
        .any(|failure| matches!(failure, DiscoveryFailure::ClaimFailed { .. }));
    let has_endpoint_failure = failures
        .iter()
        .any(|failure| matches!(failure, DiscoveryFailure::NoUsbtmcEndpoints { .. }));
    let has_usb488_failure = failures
        .iter()
        .any(|failure| matches!(failure, DiscoveryFailure::Usb488ControlFailed { .. }));
    let has_identify_failure = failures
        .iter()
        .any(|failure| matches!(failure, DiscoveryFailure::IdentifyQueryFailed { .. }));
    let (summary, guidance) = if has_identity_mismatch {
        (
            format!(
                "The USB instrument found does not match the expected {} (serial {}).",
                kind.model(),
                kind.serial()
            ),
            "Check that the correct Keysight instrument is connected, then choose Recheck USB."
                .to_owned(),
        )
    } else if has_claim_failure {
        (
            format!("The {} USB interface is busy.", kind.name()),
            format!(
                "Close other software using the {}, reconnect its USB cable, then choose Recheck USB.",
                kind.name()
            ),
        )
    } else if has_open_failure {
        (
            format!("The {} could not be opened on USB.", kind.name()),
            format!(
                "Close other software using the {}, reconnect its USB cable, then choose Recheck USB.",
                kind.name()
            ),
        )
    } else if has_endpoint_failure {
        (
            format!(
                "The {} USB interface is not a USBTMC instrument.",
                kind.name()
            ),
            format!(
                "Check that the bench {} is connected, reconnect its USB cable, then choose Recheck USB.",
                kind.name()
            ),
        )
    } else if has_usb488_failure {
        (
            format!("The {} did not complete USB instrument setup.", kind.name()),
            format!(
                "Reconnect the {} USB cable, then choose Recheck USB.",
                kind.name()
            ),
        )
    } else if has_identify_failure {
        (
            format!(
                "The {} did not respond to identification over USB.",
                kind.name()
            ),
            format!(
                "Check the {} power and USB connection, then choose Recheck USB.",
                kind.name()
            ),
        )
    } else {
        (
            format!("The {} could not be opened on USB.", kind.name()),
            format!(
                "Reconnect the {} USB cable, then choose Recheck USB.",
                kind.name()
            ),
        )
    };
    let failure =
        BenchFailure::for_instrument(kind, "discover", summary, guidance, technical_detail);
    failed_display_state(failure)
}

pub(crate) fn resolve_discovery_attribution(
    wavegen_missing: bool,
    scope_missing: bool,
    mut wavegen_failures: Vec<DiscoveryFailure>,
    mut scope_failures: Vec<DiscoveryFailure>,
    unattributed: Vec<DiscoveryFailure>,
) -> (Vec<DiscoveryFailure>, Vec<DiscoveryFailure>) {
    match (wavegen_missing, scope_missing) {
        (true, true) => {
            if !unattributed.is_empty() {
                wavegen_failures.extend(unattributed.iter().cloned());
                scope_failures.extend(unattributed);
            }
        }
        (true, false) => wavegen_failures.extend(unattributed),
        (false, true) => scope_failures.extend(unattributed),
        (false, false) => {}
    }
    (wavegen_failures, scope_failures)
}

pub(crate) fn assign_discovered_link(
    kind: InstrumentKind,
    link: Box<dyn InstrumentLink>,
    key: DiscoveredDeviceKey,
    wavegen: &mut Option<DiscoveredLink>,
    scope: &mut Option<DiscoveredLink>,
) -> Result<(), DiscoveryFailure> {
    let slot = match kind {
        InstrumentKind::WaveformGenerator => wavegen,
        InstrumentKind::Oscilloscope => scope,
    };
    if slot.is_some() {
        return Err(DiscoveryFailure::IdentityMismatch {
            bus: key.bus_number,
            address: key.address,
            expected: format!("{} {}", kind.model(), kind.serial()),
            got: "a second device verified as the same instrument".to_owned(),
        });
    }
    *slot = Some(DiscoveredLink {
        link,
        device_key: Some(key),
    });
    Ok(())
}

pub(crate) fn ensure_both_links(
    usb: &mut dyn BenchUsbBackend,
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    allow_discovery: bool,
) -> DiscoveryDisplays {
    ensure_links_for(
        usb,
        wavegen,
        scope,
        allow_discovery,
        BenchInstrumentTargets::Both,
    )
}

pub(crate) fn retained_device_key_excludes(
    key: DiscoveredDeviceKey,
    wavegen_key: Option<DiscoveredDeviceKey>,
    scope_key: Option<DiscoveredDeviceKey>,
) -> bool {
    wavegen_key == Some(key) || scope_key == Some(key)
}

pub(crate) fn discover_bench_links(
    backend: &mut dyn BenchUsbBackend,
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    targets: BenchInstrumentTargets,
) -> DiscoveryDisplays {
    let mut displays = DiscoveryDisplays::default();
    let need_wavegen = targets.includes_wavegen() && !wavegen.present();
    let need_scope = targets.includes_scope() && !scope.present();
    if !need_wavegen && !need_scope {
        return displays;
    }
    let entries = match backend.enumerate() {
        Ok(entries) => entries,
        Err(failure) => {
            displays.wavegen = discovery_display_for_missing(
                InstrumentKind::WaveformGenerator,
                true,
                0,
                Some(&failure),
                &[],
            );
            displays.scope = discovery_display_for_missing(
                InstrumentKind::Oscilloscope,
                true,
                0,
                Some(&failure),
                &[],
            );
            return displays;
        }
    };
    let mut identified_wavegen_devices = 0usize;
    let mut identified_scope_devices = 0usize;
    let mut wavegen_failures: Vec<DiscoveryFailure> = Vec::new();
    let mut scope_failures: Vec<DiscoveryFailure> = Vec::new();
    let mut unattributed_failures: Vec<DiscoveryFailure> = Vec::new();
    let mut discovered_wavegen: Option<DiscoveredLink> = None;
    let mut discovered_scope: Option<DiscoveredLink> = None;
    for entry in entries {
        let descriptor = match entry {
            UsbDiscoveryEntry::Device(descriptor) => descriptor,
            UsbDiscoveryEntry::DescriptorFailed { key, error } => {
                unattributed_failures.push(DiscoveryFailure::DescriptorFailed {
                    bus: key.bus_number,
                    address: key.address,
                    error: error.into(),
                });
                continue;
            }
        };
        let key = descriptor.key;
        if retained_device_key_excludes(key, wavegen.device_key(), scope.device_key()) {
            continue;
        }
        if descriptor.vendor_id != KEYSIGHT_USB_VID {
            continue;
        }
        let mut link = match backend.open_link(&descriptor) {
            Ok(link) => link,
            Err(failure) => {
                unattributed_failures.push(failure);
                continue;
            }
        };
        let kind = match identify_instrument_link(link.as_mut(), key) {
            Ok(kind) => kind,
            Err(failure) => {
                unattributed_failures.push(failure);
                continue;
            }
        };
        match kind {
            InstrumentKind::WaveformGenerator => {
                identified_wavegen_devices += 1;
                if !need_wavegen {
                    continue;
                }
            }
            InstrumentKind::Oscilloscope => {
                identified_scope_devices += 1;
                if !need_scope {
                    continue;
                }
            }
        }
        if let Err(failure) = assign_discovered_link(
            kind,
            link,
            key,
            &mut discovered_wavegen,
            &mut discovered_scope,
        ) {
            match kind {
                InstrumentKind::WaveformGenerator => wavegen_failures.push(failure),
                InstrumentKind::Oscilloscope => scope_failures.push(failure),
            }
        }
    }
    if need_wavegen && let Some(discovered) = discovered_wavegen {
        wavegen.connect(discovered);
    }
    if need_scope && let Some(discovered) = discovered_scope {
        scope.connect(discovered);
    }
    let still_missing_wavegen = targets.includes_wavegen() && !wavegen.present();
    let still_missing_scope = targets.includes_scope() && !scope.present();
    let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
        still_missing_wavegen,
        still_missing_scope,
        wavegen_failures,
        scope_failures,
        unattributed_failures,
    );
    if still_missing_wavegen {
        displays.wavegen = discovery_display_for_missing(
            InstrumentKind::WaveformGenerator,
            true,
            identified_wavegen_devices,
            None,
            &wavegen_failures,
        );
    }
    if still_missing_scope {
        displays.scope = discovery_display_for_missing(
            InstrumentKind::Oscilloscope,
            true,
            identified_scope_devices,
            None,
            &scope_failures,
        );
    }
    displays
}

pub(crate) fn ensure_links_for(
    usb: &mut dyn BenchUsbBackend,
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    allow_discovery: bool,
    targets: BenchInstrumentTargets,
) -> DiscoveryDisplays {
    let mut displays = DiscoveryDisplays::default();
    let need_wavegen = targets.includes_wavegen() && !wavegen.present();
    let need_scope = targets.includes_scope() && !scope.present();
    if !allow_discovery {
        if need_wavegen {
            displays.wavegen = InstrumentDisplayState::Unreachable;
        }
        if need_scope {
            displays.scope = InstrumentDisplayState::Unreachable;
        }
        return displays;
    }
    if !need_wavegen && !need_scope {
        return displays;
    }
    discover_bench_links(usb, wavegen, scope, targets)
}

pub(crate) fn probe_report() -> Vec<String> {
    let mut backend = RusbBenchUsbBackend::new();
    probe_report_with_backend(&mut backend)
}

pub(crate) fn probe_report_with_backend(backend: &mut dyn BenchUsbBackend) -> Vec<String> {
    let mut lines = Vec::new();
    let entries = match backend.enumerate() {
        Ok(entries) => entries,
        Err(error) => return vec![format!("USB enumeration failed: {error}")],
    };
    for entry in entries {
        let descriptor = match entry {
            UsbDiscoveryEntry::Device(descriptor) => descriptor,
            UsbDiscoveryEntry::DescriptorFailed { .. } => continue,
        };
        if descriptor.vendor_id != KEYSIGHT_USB_VID {
            continue;
        }
        lines.push(format!(
            "keysight bus={} address={} product_id=0x{:04x}",
            descriptor.key.bus_number, descriptor.key.address, descriptor.product_id
        ));
        match backend.selected_endpoints(&descriptor) {
            Ok(Some(endpoints)) => lines.push(format!(
                "  selected usbtmc config={} interface={} setting={} bulk_in=0x{:02x} bulk_out=0x{:02x}",
                endpoints.configuration,
                endpoints.interface,
                endpoints.setting,
                endpoints.bulk_in,
                endpoints.bulk_out
            )),
            Ok(None) => lines.push("  selected usbtmc: none".to_owned()),
            Err(error) => lines.push(format!("  selected usbtmc error: {error}")),
        }
        let mut link = match backend.open_link(&descriptor) {
            Ok(link) => link,
            Err(failure) => {
                lines.push(format!("  open/claim failed: {failure}"));
                continue;
            }
        };
        lines.push("  open/claim ok".to_owned());
        let raw = match link.query("*IDN?") {
            Ok(raw) => {
                lines.push(format!("  *IDN? -> {raw:?}"));
                raw
            }
            Err(error) => {
                lines.push(format!("  *IDN? failed: {error}"));
                continue;
            }
        };
        let kind = if verify_identity_response(InstrumentKind::WaveformGenerator, &raw).is_ok() {
            InstrumentKind::WaveformGenerator
        } else if verify_identity_response(InstrumentKind::Oscilloscope, &raw).is_ok() {
            InstrumentKind::Oscilloscope
        } else {
            lines.push("  identity did not match either bench instrument".to_owned());
            continue;
        };
        lines.push(format!("  identified={}", kind.name()));
        for definition in registry_for(kind) {
            match link.query(definition.query) {
                Ok(raw) => match parse_attribute_value(definition, &raw) {
                    Ok(value) => lines.push(format!(
                        "  query {} -> {raw:?} => {}",
                        definition.label,
                        format_attribute_value(&value)
                    )),
                    Err(error) => lines.push(format!(
                        "  query {} -> {raw:?} => PARSE ERROR: {error}",
                        definition.label
                    )),
                },
                Err(error) => lines.push(format!(
                    "  query {} -> TRANSFER ERROR: {error}",
                    definition.label
                )),
            }
        }
        if kind == InstrumentKind::Oscilloscope {
            for channel in 1..=4 {
                for query in [
                    format!(":CHANnel{channel}:DISPlay?"),
                    format!(":CHANnel{channel}:COUPling?"),
                ] {
                    match link.query(&query) {
                        Ok(raw) => lines.push(format!("  probe {query} -> {raw:?}")),
                        Err(error) => lines.push(format!("  probe {query} -> ERROR: {error}")),
                    }
                }
            }
        } else {
            for query in [
                "OUTPut:LOAD?",
                "VOLTage:UNIT?",
                "VOLTage:LIMit:STATe?",
                "VOLTage:LIMit:LOW?",
                "VOLTage:LIMit:HIGH?",
                "VOLTage:OFFSet?",
                "VOLTage?",
                "FUNCtion?",
            ] {
                match link.query(query) {
                    Ok(raw) => lines.push(format!("  probe {query} -> {raw:?}")),
                    Err(error) => lines.push(format!("  probe {query} -> ERROR: {error}")),
                }
            }
        }
    }
    if lines.is_empty() {
        lines.push("No Keysight USB devices enumerated.".to_owned());
    }
    lines
}
