use std::sync::Arc;

use crate::bench::display::{query_instrument, reconcile_display_after_setup};
use crate::bench::failure::{BenchFailure, failed_setup_state};
use crate::bench::mailbox::BenchCommandMailbox;
use crate::bench::setup::{bench_arm_cancelled_state, execute_atomic_bench_setup};
use crate::bench::shared::{BenchControl, BenchStateOwner, UpdateDeliveryError};
use crate::bench::status::{
    BenchInstrumentCommand, BenchInstrumentTargets, BenchInstrumentsUpdate, LvdtReading,
};
use crate::discovery::{BenchUsbBackend, ensure_both_links, ensure_links_for};
use crate::instrument::{
    CapturedDisplaySettings, InstrumentDisplayState, InstrumentKind, InstrumentSetupState,
    now_unix_ms,
};
use crate::preset::BenchPreset;
use crate::scope::{ScopeChannel, apply_scope_displays, measure_scope_lvdt, missing_scope_message};
use crate::scpi::attributes::InstrumentSnapshot;
use crate::scpi::link::InstrumentLink;
use crate::transport::usb::{DiscoveredDeviceKey, DiscoveredLink};
use crate::wavegen::{WavegenOutputMode, apply_wavegen_displays};

pub(crate) enum InstrumentConnection {
    Disconnected,
    Connected {
        link: Box<dyn InstrumentLink>,
        device_key: Option<DiscoveredDeviceKey>,
    },
}

impl InstrumentConnection {
    fn is_connected(&self) -> bool {
        matches!(self, Self::Connected { .. })
    }

    fn device_key(&self) -> Option<DiscoveredDeviceKey> {
        match self {
            Self::Disconnected => None,
            Self::Connected { device_key, .. } => *device_key,
        }
    }

    fn link_mut(&mut self) -> Option<&mut dyn InstrumentLink> {
        match self {
            Self::Disconnected => None,
            Self::Connected { link, .. } => Some(link.as_mut()),
        }
    }

    fn connect(&mut self, link: Box<dyn InstrumentLink>, device_key: Option<DiscoveredDeviceKey>) {
        *self = Self::Connected { link, device_key };
    }

    fn disconnect(&mut self) -> bool {
        let was_connected = self.is_connected();
        *self = Self::Disconnected;
        was_connected
    }
}

pub(crate) struct WorkerInstrument {
    connection: InstrumentConnection,
    pub(crate) captured: CapturedDisplaySettings,
}

impl WorkerInstrument {
    pub(crate) fn disconnected() -> Self {
        Self {
            connection: InstrumentConnection::Disconnected,
            captured: CapturedDisplaySettings::default(),
        }
    }

    pub(crate) fn connected(
        link: Box<dyn InstrumentLink>,
        device_key: Option<DiscoveredDeviceKey>,
    ) -> Self {
        Self {
            connection: InstrumentConnection::Connected { link, device_key },
            captured: CapturedDisplaySettings::default(),
        }
    }

    pub(crate) fn from_discovered(link: Option<DiscoveredLink>) -> Self {
        match link {
            Some(discovered) => Self::connected(discovered.link, discovered.device_key),
            None => Self::disconnected(),
        }
    }

    pub(crate) fn present(&self) -> bool {
        self.connection.is_connected()
    }

    pub(crate) fn device_key(&self) -> Option<DiscoveredDeviceKey> {
        self.connection.device_key()
    }

    pub(crate) fn link_mut(&mut self) -> Option<&mut dyn InstrumentLink> {
        self.connection.link_mut()
    }

    pub(crate) fn disconnect(&mut self) {
        self.connection.disconnect();
    }

    pub(crate) fn connect(&mut self, discovered: DiscoveredLink) {
        self.connection
            .connect(discovered.link, discovered.device_key);
    }

    pub(crate) fn drop_link_after_failed_outcome(
        &mut self,
        display: &InstrumentDisplayState,
        snapshot: &Option<InstrumentSnapshot>,
    ) -> bool {
        if matches!(display, InstrumentDisplayState::Failed { .. }) && snapshot.is_none() {
            self.connection.disconnect();
            true
        } else {
            false
        }
    }

    pub(crate) fn drop_link_after_failed_setup(
        &mut self,
        setup: &InstrumentSetupState,
        snapshot: &Option<InstrumentSnapshot>,
    ) -> bool {
        if matches!(setup, InstrumentSetupState::Failed { .. }) && snapshot.is_none() {
            self.connection.disconnect();
            true
        } else {
            false
        }
    }
}

pub(crate) fn invalidate_setup_for_dropped_link(
    kind: InstrumentKind,
    dropped: bool,
    setup: &mut InstrumentSetupState,
) {
    if dropped {
        let failure = BenchFailure::for_instrument(
            kind,
            "apply preset",
            format!("The {} connection was lost.", kind.name()),
            format!(
                "Reconnect the {} USB cable and check its power, then apply the preset again.",
                kind.name()
            ),
            "USB link dropped during setup",
        );
        *setup = failed_setup_state(failure);
    }
}

pub(crate) struct WorkerContext {
    pub(crate) usb: Box<dyn BenchUsbBackend>,
    pub(crate) wavegen: WorkerInstrument,
    pub(crate) scope: WorkerInstrument,
    pub(crate) allow_discovery: bool,
    pub(crate) mailbox: Arc<BenchCommandMailbox>,
    pub(crate) state: Arc<BenchStateOwner>,
    pub(crate) control: Arc<BenchControl>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayOperation {
    Off,
    On,
    Query,
}

struct DisplayOperationContext<'a> {
    usb: &'a mut dyn BenchUsbBackend,
    wavegen: &'a mut WorkerInstrument,
    scope: &'a mut WorkerInstrument,
    allow_discovery: bool,
    wavegen_display: &'a mut InstrumentDisplayState,
    scope_display: &'a mut InstrumentDisplayState,
    wavegen_setup: &'a mut InstrumentSetupState,
    scope_setup: &'a mut InstrumentSetupState,
    wavegen_snapshot: &'a mut Option<InstrumentSnapshot>,
    scope_snapshot: &'a mut Option<InstrumentSnapshot>,
}

impl DisplayOperationContext<'_> {
    fn run(self, operation: DisplayOperation) {
        let DisplayOperationContext {
            usb,
            wavegen,
            scope,
            allow_discovery,
            wavegen_display,
            scope_display,
            wavegen_setup,
            scope_setup,
            wavegen_snapshot,
            scope_snapshot,
        } = self;
        for attempt in 0..2 {
            let discovery = ensure_both_links(usb, wavegen, scope, allow_discovery);
            let will_retry = attempt == 0 && allow_discovery;
            let mut dropped_wavegen = false;
            let mut dropped_scope = false;
            if wavegen.present() {
                let outcome = {
                    let WorkerInstrument {
                        connection,
                        captured,
                    } = &mut *wavegen;
                    match connection {
                        InstrumentConnection::Connected { link, .. } => Some(match operation {
                            DisplayOperation::Off => {
                                apply_wavegen_displays(link.as_mut(), false, captured)
                            }
                            DisplayOperation::On => {
                                apply_wavegen_displays(link.as_mut(), true, captured)
                            }
                            DisplayOperation::Query => query_instrument(
                                link.as_mut(),
                                InstrumentKind::WaveformGenerator,
                                wavegen_display,
                            ),
                        }),
                        InstrumentConnection::Disconnected => None,
                    }
                };
                if let Some(outcome) = outcome {
                    let dropped =
                        wavegen.drop_link_after_failed_outcome(&outcome.display, &outcome.snapshot);
                    if dropped {
                        invalidate_setup_for_dropped_link(
                            InstrumentKind::WaveformGenerator,
                            true,
                            wavegen_setup,
                        );
                        *wavegen_display = if will_retry {
                            InstrumentDisplayState::Unknown
                        } else {
                            InstrumentDisplayState::Unreachable
                        };
                        dropped_wavegen = true;
                    } else {
                        *wavegen_display = outcome.display;
                    }
                    *wavegen_snapshot = outcome.snapshot;
                } else {
                    *wavegen_display = InstrumentDisplayState::Unreachable;
                    *wavegen_snapshot = None;
                }
            } else {
                *wavegen_display = discovery.wavegen;
                *wavegen_snapshot = None;
            }
            if scope.present() {
                let outcome = {
                    let WorkerInstrument {
                        connection,
                        captured,
                    } = &mut *scope;
                    match connection {
                        InstrumentConnection::Connected { link, .. } => Some(match operation {
                            DisplayOperation::Off => {
                                apply_scope_displays(link.as_mut(), false, captured)
                            }
                            DisplayOperation::On => {
                                apply_scope_displays(link.as_mut(), true, captured)
                            }
                            DisplayOperation::Query => query_instrument(
                                link.as_mut(),
                                InstrumentKind::Oscilloscope,
                                scope_display,
                            ),
                        }),
                        InstrumentConnection::Disconnected => None,
                    }
                };
                if let Some(outcome) = outcome {
                    let dropped =
                        scope.drop_link_after_failed_outcome(&outcome.display, &outcome.snapshot);
                    if dropped {
                        invalidate_setup_for_dropped_link(
                            InstrumentKind::Oscilloscope,
                            true,
                            scope_setup,
                        );
                        *scope_display = if will_retry {
                            InstrumentDisplayState::Unknown
                        } else {
                            InstrumentDisplayState::Unreachable
                        };
                        dropped_scope = true;
                    } else {
                        *scope_display = outcome.display;
                    }
                    *scope_snapshot = outcome.snapshot;
                } else {
                    *scope_display = InstrumentDisplayState::Unreachable;
                    *scope_snapshot = None;
                }
            } else {
                *scope_display = discovery.scope;
                *scope_snapshot = None;
            }
            if attempt == 0 && allow_discovery && (dropped_wavegen || dropped_scope) {
                continue;
            }
            break;
        }
    }
}

struct WorkerStatus {
    wavegen_display: InstrumentDisplayState,
    scope_display: InstrumentDisplayState,
    display_generation: u64,
    wavegen_setup: InstrumentSetupState,
    scope_setup: InstrumentSetupState,
    setup_generation: u64,
    applied_targets: BenchInstrumentTargets,
    applied_preset: Option<BenchPreset>,
    wavegen_snapshot: Option<InstrumentSnapshot>,
    scope_snapshot: Option<InstrumentSnapshot>,
    lvdt: LvdtReading,
    lvdt_channel: ScopeChannel,
}

impl WorkerStatus {
    fn new(wavegen: &WorkerInstrument, scope: &WorkerInstrument) -> Self {
        Self {
            wavegen_display: if wavegen.present() {
                InstrumentDisplayState::Unknown
            } else {
                InstrumentDisplayState::Unreachable
            },
            scope_display: if scope.present() {
                InstrumentDisplayState::Unknown
            } else {
                InstrumentDisplayState::Unreachable
            },
            display_generation: 0,
            wavegen_setup: InstrumentSetupState::Idle,
            scope_setup: InstrumentSetupState::Idle,
            setup_generation: 0,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
            wavegen_snapshot: None,
            scope_snapshot: None,
            lvdt: LvdtReading::Unknown,
            lvdt_channel: ScopeChannel::default(),
        }
    }

    fn to_update(
        &self,
        wavegen: &WorkerInstrument,
        scope: &WorkerInstrument,
    ) -> BenchInstrumentsUpdate {
        BenchInstrumentsUpdate {
            wavegen_display: self.wavegen_display.clone(),
            scope_display: self.scope_display.clone(),
            display_generation: self.display_generation,
            wavegen_setup: self.wavegen_setup.clone(),
            scope_setup: self.scope_setup.clone(),
            setup_generation: self.setup_generation,
            applied_targets: self.applied_targets,
            applied_preset: self.applied_preset,
            wavegen_snapshot: self.wavegen_snapshot.clone(),
            scope_snapshot: self.scope_snapshot.clone(),
            lvdt: self.lvdt.clone(),
            lvdt_channel: self.lvdt_channel,
            updated_unix_ms: 0,
            captured: CapturedDisplaySettings::combined(wavegen.captured, scope.captured),
        }
    }

    fn run_display_operation(
        &mut self,
        usb: &mut dyn BenchUsbBackend,
        wavegen: &mut WorkerInstrument,
        scope: &mut WorkerInstrument,
        allow_discovery: bool,
        operation: DisplayOperation,
    ) {
        DisplayOperationContext {
            usb,
            wavegen,
            scope,
            allow_discovery,
            wavegen_display: &mut self.wavegen_display,
            scope_display: &mut self.scope_display,
            wavegen_setup: &mut self.wavegen_setup,
            scope_setup: &mut self.scope_setup,
            wavegen_snapshot: &mut self.wavegen_snapshot,
            scope_snapshot: &mut self.scope_snapshot,
        }
        .run(operation);
    }

    fn apply_setup_outcome(
        &mut self,
        targets: BenchInstrumentTargets,
        generation: u64,
        outcome: crate::bench::setup::AtomicSetupResult,
    ) {
        if targets.includes_wavegen() {
            self.wavegen_display = reconcile_display_after_setup(
                InstrumentKind::WaveformGenerator,
                &self.wavegen_display,
                &outcome.wavegen_setup,
                &outcome.wavegen_snapshot,
            );
        }
        if targets.includes_scope() {
            self.scope_display = reconcile_display_after_setup(
                InstrumentKind::Oscilloscope,
                &self.scope_display,
                &outcome.scope_setup,
                &outcome.scope_snapshot,
            );
        }
        if targets.includes_wavegen() {
            self.wavegen_setup = outcome.wavegen_setup;
            self.wavegen_snapshot = outcome.wavegen_snapshot;
        }
        if targets.includes_scope() {
            self.scope_setup = outcome.scope_setup;
            self.scope_snapshot = outcome.scope_snapshot;
        }
        self.setup_generation = generation;
        self.applied_targets = outcome.applied_targets;
        self.applied_preset = outcome.applied_preset;
    }
}

fn publish_status(
    state: &BenchStateOwner,
    status: &WorkerStatus,
    wavegen: &WorkerInstrument,
    scope: &WorkerInstrument,
) {
    match state.publish(status.to_update(wavegen, scope)) {
        Ok(_) => {}
        Err(UpdateDeliveryError::Dropped | UpdateDeliveryError::Closed) => {}
    }
}

pub(crate) fn run_worker(context: WorkerContext) {
    let WorkerContext {
        mut usb,
        mut wavegen,
        mut scope,
        allow_discovery,
        mailbox,
        state,
        control,
    } = context;
    control.wait_for_start();
    if control.is_stopped() {
        return;
    }
    let mut status = WorkerStatus::new(&wavegen, &scope);
    publish_status(&state, &status, &wavegen, &scope);
    while let Some(command) = mailbox.next_command() {
        if control.is_stopped() {
            break;
        }
        match command {
            BenchInstrumentCommand::SetDisplaysOff { generation } => {
                status.run_display_operation(
                    usb.as_mut(),
                    &mut wavegen,
                    &mut scope,
                    allow_discovery,
                    DisplayOperation::Off,
                );
                status.display_generation = status.display_generation.max(generation);
            }
            BenchInstrumentCommand::SetDisplaysOn { generation } => {
                status.run_display_operation(
                    usb.as_mut(),
                    &mut wavegen,
                    &mut scope,
                    allow_discovery,
                    DisplayOperation::On,
                );
                status.display_generation = status.display_generation.max(generation);
            }
            BenchInstrumentCommand::QueryState => {
                status.run_display_operation(
                    usb.as_mut(),
                    &mut wavegen,
                    &mut scope,
                    allow_discovery,
                    DisplayOperation::Query,
                );
            }
            BenchInstrumentCommand::MeasureLvdt { channel } => {
                let measured_unix_ms = now_unix_ms();
                status.lvdt_channel = channel;
                let discovery = ensure_links_for(
                    usb.as_mut(),
                    &mut wavegen,
                    &mut scope,
                    allow_discovery,
                    BenchInstrumentTargets::ScopeOnly,
                );
                status.lvdt = match scope.link_mut() {
                    Some(link) => match measure_scope_lvdt(link, channel) {
                        Ok((mean_voltage_v, peak_to_peak_voltage_v)) => LvdtReading::Measured {
                            mean_voltage_v,
                            peak_to_peak_voltage_v,
                            measured_unix_ms,
                        },
                        Err(error) => {
                            error.failure.log();
                            if error.link_failed {
                                scope.disconnect();
                                invalidate_setup_for_dropped_link(
                                    InstrumentKind::Oscilloscope,
                                    true,
                                    &mut status.scope_setup,
                                );
                                status.scope_display = InstrumentDisplayState::Unreachable;
                                status.scope_snapshot = None;
                            }
                            LvdtReading::Failed {
                                message: error.failure.user_message(),
                                measured_unix_ms,
                            }
                        }
                    },
                    None => {
                        if !matches!(discovery.scope, InstrumentDisplayState::Unknown) {
                            status.scope_display = discovery.scope.clone();
                            status.scope_snapshot = None;
                        }
                        LvdtReading::Failed {
                            message: missing_scope_message(&discovery.scope, channel),
                            measured_unix_ms,
                        }
                    }
                };
            }
            BenchInstrumentCommand::SeedCaptures(seeded) => {
                wavegen.captured.seed_missing(seeded);
                scope.captured.seed_missing(seeded);
            }
            BenchInstrumentCommand::StageSetup {
                generation,
                targets,
                preset,
            } => {
                let outcome = execute_atomic_bench_setup(
                    usb.as_mut(),
                    &mut wavegen,
                    &mut scope,
                    allow_discovery,
                    targets,
                    preset,
                    WavegenOutputMode::StagedOff,
                );
                status.apply_setup_outcome(targets, generation, outcome);
            }
            BenchInstrumentCommand::ArmForRecording {
                generation,
                targets,
                preset,
            } => {
                if control.arm_is_cancelled(generation) {
                    if targets.includes_wavegen() {
                        status.wavegen_setup =
                            bench_arm_cancelled_state(InstrumentKind::WaveformGenerator);
                        status.wavegen_snapshot = None;
                    }
                    if targets.includes_scope() {
                        status.scope_setup =
                            bench_arm_cancelled_state(InstrumentKind::Oscilloscope);
                        status.scope_snapshot = None;
                    }
                    status.setup_generation = generation;
                    status.applied_targets = BenchInstrumentTargets::None;
                    status.applied_preset = None;
                } else {
                    let outcome = execute_atomic_bench_setup(
                        usb.as_mut(),
                        &mut wavegen,
                        &mut scope,
                        allow_discovery,
                        targets,
                        preset,
                        WavegenOutputMode::ArmedOn {
                            sync: preset.wavegen.sync,
                        },
                    );
                    status.apply_setup_outcome(targets, generation, outcome);
                }
            }
        }
        mailbox.complete(command);
        publish_status(&state, &status, &wavegen, &scope);
    }
}
