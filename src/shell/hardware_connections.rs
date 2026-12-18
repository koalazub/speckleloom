use std::time::{Duration, Instant};

use crate::*;

pub(crate) const USB_TOPOLOGY_COALESCE_DELAY: Duration = Duration::from_millis(25);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HardwareReconcileError {
    PiezoReconnect { detail: String },
}

impl std::fmt::Display for HardwareReconcileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PiezoReconnect { detail } => formatter.write_str(detail),
        }
    }
}

impl std::error::Error for HardwareReconcileError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HardwareReconcileTrigger {
    Startup,
    UsbTopologyChanged,
    BenchRecheck,
    PiezoReconnect,
    ReconnectAll,
    PendingCameraDiscovery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HardwareReconcileState {
    pub camera_worker_active: bool,
    pub bench_targets_active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BenchReconcilePlan {
    None,
    OperatorRecheck,
    UsbTopologyChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PiezoReconcilePlan {
    None,
    IfCameraRunning,
    Force,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CameraReconcilePlan {
    None,
    Startup,
    UsbEvent,
    DeferUntilInactive,
    ManualConnect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HardwareReconcilePlan {
    pub clear_optional_hardware_dismissals: bool,
    pub bench: BenchReconcilePlan,
    pub piezo: PiezoReconcilePlan,
    pub camera: CameraReconcilePlan,
}

pub(crate) fn hardware_reconcile_plan(
    trigger: HardwareReconcileTrigger,
    state: HardwareReconcileState,
) -> HardwareReconcilePlan {
    match trigger {
        HardwareReconcileTrigger::Startup => HardwareReconcilePlan {
            clear_optional_hardware_dismissals: false,
            bench: if state.bench_targets_active {
                BenchReconcilePlan::UsbTopologyChanged
            } else {
                BenchReconcilePlan::None
            },
            piezo: if state.camera_worker_active {
                PiezoReconcilePlan::IfCameraRunning
            } else {
                PiezoReconcilePlan::None
            },
            camera: CameraReconcilePlan::Startup,
        },
        HardwareReconcileTrigger::UsbTopologyChanged => HardwareReconcilePlan {
            clear_optional_hardware_dismissals: true,
            bench: if state.bench_targets_active {
                BenchReconcilePlan::UsbTopologyChanged
            } else {
                BenchReconcilePlan::None
            },
            piezo: if state.camera_worker_active {
                PiezoReconcilePlan::IfCameraRunning
            } else {
                PiezoReconcilePlan::None
            },
            camera: if state.camera_worker_active {
                CameraReconcilePlan::DeferUntilInactive
            } else {
                CameraReconcilePlan::UsbEvent
            },
        },
        HardwareReconcileTrigger::BenchRecheck => HardwareReconcilePlan {
            clear_optional_hardware_dismissals: true,
            bench: if state.bench_targets_active {
                BenchReconcilePlan::OperatorRecheck
            } else {
                BenchReconcilePlan::None
            },
            piezo: PiezoReconcilePlan::None,
            camera: CameraReconcilePlan::None,
        },
        HardwareReconcileTrigger::PiezoReconnect => HardwareReconcilePlan {
            clear_optional_hardware_dismissals: true,
            bench: BenchReconcilePlan::None,
            piezo: PiezoReconcilePlan::Force,
            camera: CameraReconcilePlan::None,
        },
        HardwareReconcileTrigger::ReconnectAll => HardwareReconcilePlan {
            clear_optional_hardware_dismissals: true,
            bench: if state.bench_targets_active {
                BenchReconcilePlan::UsbTopologyChanged
            } else {
                BenchReconcilePlan::None
            },
            piezo: PiezoReconcilePlan::Force,
            camera: CameraReconcilePlan::ManualConnect,
        },
        HardwareReconcileTrigger::PendingCameraDiscovery => HardwareReconcilePlan {
            clear_optional_hardware_dismissals: false,
            bench: BenchReconcilePlan::None,
            piezo: PiezoReconcilePlan::None,
            camera: CameraReconcilePlan::UsbEvent,
        },
    }
}

impl CaptureWindow {
    pub(crate) fn reconcile_hardware_connections(
        &mut self,
        trigger: HardwareReconcileTrigger,
        cx: &mut Context<'_, Self>,
    ) -> Option<Result<(), HardwareReconcileError>> {
        if self.close_state.borrow().blocks_actions() {
            return None;
        }
        let state = HardwareReconcileState {
            camera_worker_active: self.camera_worker_active(),
            bench_targets_active: self.effective_bench_requirements().active(),
        };
        let plan = hardware_reconcile_plan(trigger, state);
        if plan.clear_optional_hardware_dismissals {
            self.dismissed_notifications.clear_optional_hardware();
        }
        match plan.bench {
            BenchReconcilePlan::None => {}
            BenchReconcilePlan::OperatorRecheck => {
                self.reconcile_bench_connections(
                    process_supervisor::BenchReconcileTrigger::OperatorRecheck,
                );
            }
            BenchReconcilePlan::UsbTopologyChanged => {
                self.reconcile_bench_connections(
                    process_supervisor::BenchReconcileTrigger::UsbTopologyChanged,
                );
            }
        }
        let piezo_result = match plan.piezo {
            PiezoReconcilePlan::None => None,
            PiezoReconcilePlan::IfCameraRunning => {
                if state.camera_worker_active {
                    Some(
                        self.supervisor
                            .reconnect_piezo()
                            .map_err(|detail| HardwareReconcileError::PiezoReconnect { detail }),
                    )
                } else {
                    None
                }
            }
            PiezoReconcilePlan::Force => Some(
                self.supervisor
                    .reconnect_piezo()
                    .map_err(|detail| HardwareReconcileError::PiezoReconnect { detail }),
            ),
        };
        match plan.camera {
            CameraReconcilePlan::None => {}
            CameraReconcilePlan::Startup => {
                if matches!(
                    self.camera_discovery.state(),
                    camera_discovery::CameraDiscoveryState::Unknown
                ) {
                    self.request_camera_discovery(CameraDiscoveryOrigin::Startup, cx);
                }
            }
            CameraReconcilePlan::UsbEvent => {
                self.camera_usb_event_pending = false;
                self.request_camera_discovery(CameraDiscoveryOrigin::UsbEvent, cx);
            }
            CameraReconcilePlan::DeferUntilInactive => {
                self.camera_usb_event_pending = true;
            }
            CameraReconcilePlan::ManualConnect => {
                self.connect_camera(cx);
            }
        }
        cx.notify();
        piezo_result
    }

    fn reconcile_bench_connections(&mut self, trigger: process_supervisor::BenchReconcileTrigger) {
        let requirements = self.effective_bench_requirements();
        if !requirements.active() {
            return;
        }
        let targets = requirements.targets;
        let stamp = self.supervisor.pump_bench_state().updated_unix_ms;
        let accepted = match trigger {
            process_supervisor::BenchReconcileTrigger::OperatorRecheck => {
                self.supervisor.retry_bench_setup()
            }
            process_supervisor::BenchReconcileTrigger::UsbTopologyChanged => {
                self.supervisor.reconcile_bench(trigger)
            }
        };
        if accepted && !targets.is_empty() {
            self.pending_bench_apply = Some((targets, stamp, Instant::now()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BenchReconcilePlan, CameraReconcilePlan, HardwareReconcileError, HardwareReconcilePlan,
        HardwareReconcileState, HardwareReconcileTrigger, PiezoReconcilePlan,
        hardware_reconcile_plan,
    };

    fn state(camera_worker_active: bool, bench_targets_active: bool) -> HardwareReconcileState {
        HardwareReconcileState {
            camera_worker_active,
            bench_targets_active,
        }
    }

    #[test]
    fn usb_topology_change_reconciles_all_enabled_hardware_automatically() {
        assert_eq!(
            hardware_reconcile_plan(
                HardwareReconcileTrigger::UsbTopologyChanged,
                state(false, true)
            ),
            HardwareReconcilePlan {
                clear_optional_hardware_dismissals: true,
                bench: BenchReconcilePlan::UsbTopologyChanged,
                piezo: PiezoReconcilePlan::None,
                camera: CameraReconcilePlan::UsbEvent,
            }
        );
        assert_eq!(
            hardware_reconcile_plan(
                HardwareReconcileTrigger::UsbTopologyChanged,
                state(true, true)
            ),
            HardwareReconcilePlan {
                clear_optional_hardware_dismissals: true,
                bench: BenchReconcilePlan::UsbTopologyChanged,
                piezo: PiezoReconcilePlan::IfCameraRunning,
                camera: CameraReconcilePlan::DeferUntilInactive,
            }
        );
    }

    #[test]
    fn startup_and_manual_reconcile_paths_share_the_same_policy_table() {
        assert_eq!(
            hardware_reconcile_plan(HardwareReconcileTrigger::Startup, state(false, true)),
            HardwareReconcilePlan {
                clear_optional_hardware_dismissals: false,
                bench: BenchReconcilePlan::UsbTopologyChanged,
                piezo: PiezoReconcilePlan::None,
                camera: CameraReconcilePlan::Startup,
            }
        );
        assert_eq!(
            hardware_reconcile_plan(HardwareReconcileTrigger::BenchRecheck, state(false, true)),
            HardwareReconcilePlan {
                clear_optional_hardware_dismissals: true,
                bench: BenchReconcilePlan::OperatorRecheck,
                piezo: PiezoReconcilePlan::None,
                camera: CameraReconcilePlan::None,
            }
        );
        assert_eq!(
            hardware_reconcile_plan(HardwareReconcileTrigger::ReconnectAll, state(true, true)),
            HardwareReconcilePlan {
                clear_optional_hardware_dismissals: true,
                bench: BenchReconcilePlan::UsbTopologyChanged,
                piezo: PiezoReconcilePlan::Force,
                camera: CameraReconcilePlan::ManualConnect,
            }
        );
    }

    #[test]
    fn piezo_pending_and_startup_states_follow_the_same_policy_table() {
        assert_eq!(
            hardware_reconcile_plan(HardwareReconcileTrigger::PiezoReconnect, state(false, true)),
            HardwareReconcilePlan {
                clear_optional_hardware_dismissals: true,
                bench: BenchReconcilePlan::None,
                piezo: PiezoReconcilePlan::Force,
                camera: CameraReconcilePlan::None,
            }
        );
        assert_eq!(
            hardware_reconcile_plan(
                HardwareReconcileTrigger::PendingCameraDiscovery,
                state(false, true)
            ),
            HardwareReconcilePlan {
                clear_optional_hardware_dismissals: false,
                bench: BenchReconcilePlan::None,
                piezo: PiezoReconcilePlan::None,
                camera: CameraReconcilePlan::UsbEvent,
            }
        );
        assert_eq!(
            hardware_reconcile_plan(HardwareReconcileTrigger::Startup, state(true, true)),
            HardwareReconcilePlan {
                clear_optional_hardware_dismissals: false,
                bench: BenchReconcilePlan::UsbTopologyChanged,
                piezo: PiezoReconcilePlan::IfCameraRunning,
                camera: CameraReconcilePlan::Startup,
            }
        );
        assert_eq!(
            hardware_reconcile_plan(HardwareReconcileTrigger::BenchRecheck, state(true, false)),
            HardwareReconcilePlan {
                clear_optional_hardware_dismissals: true,
                bench: BenchReconcilePlan::None,
                piezo: PiezoReconcilePlan::None,
                camera: CameraReconcilePlan::None,
            }
        );
    }

    #[test]
    fn piezo_reconcile_errors_preserve_their_operational_detail() {
        let error = HardwareReconcileError::PiezoReconnect {
            detail: "USB device unavailable".to_owned(),
        };
        assert!(matches!(
            &error,
            HardwareReconcileError::PiezoReconnect { detail }
                if detail == "USB device unavailable"
        ));
        assert_eq!(error.to_string(), "USB device unavailable");
        assert!(std::error::Error::source(&error).is_none());
    }
}
