use crate::recording::{PreparationRequirements, PreparationStep};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HardwareDomain {
    Camera,
    Display,
    WaveformGenerator,
    Oscilloscope,
    Piezo,
}

impl HardwareDomain {
    pub const ALL: [Self; 5] = [
        Self::Camera,
        Self::Display,
        Self::WaveformGenerator,
        Self::Oscilloscope,
        Self::Piezo,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Display => "display",
            Self::WaveformGenerator => "wavegen",
            Self::Oscilloscope => "scope",
            Self::Piezo => "piezo",
        }
    }

    pub const fn code(self) -> u32 {
        match self {
            Self::Camera => 1,
            Self::Display => 2,
            Self::WaveformGenerator => 3,
            Self::Oscilloscope => 4,
            Self::Piezo => 5,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HardwarePresence {
    Available,
    Absent,
    Ambiguous,
    Unknown,
}

impl HardwarePresence {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Absent => "absent",
            Self::Ambiguous => "ambiguous",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareObservation {
    pub camera: HardwarePresence,
    pub piezo: HardwarePresence,
    pub oscilloscope: HardwarePresence,
    pub waveform_generator: HardwarePresence,
    pub display: HardwarePresence,
}

impl Default for HardwareObservation {
    fn default() -> Self {
        Self {
            camera: HardwarePresence::Unknown,
            piezo: HardwarePresence::Unknown,
            oscilloscope: HardwarePresence::Unknown,
            waveform_generator: HardwarePresence::Unknown,
            display: HardwarePresence::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HardwareRequirements {
    pub auto_connect_camera: bool,
    pub calibrate_hot_pixels: bool,
    pub darken_displays: bool,
    pub bench_enabled: bool,
    pub wavegen: bool,
    pub scope: bool,
}

impl HardwareRequirements {
    pub const fn new(
        auto_connect_camera: bool,
        calibrate_hot_pixels: bool,
        darken_displays: bool,
        bench_enabled: bool,
        wavegen: bool,
        scope: bool,
    ) -> Self {
        Self {
            auto_connect_camera,
            calibrate_hot_pixels,
            darken_displays,
            bench_enabled,
            wavegen,
            scope,
        }
    }

    pub const fn wavegen_required(self) -> bool {
        self.bench_enabled && self.wavegen
    }

    pub const fn scope_required(self) -> bool {
        self.bench_enabled && self.scope
    }

    pub const fn arm_bench_required(self) -> bool {
        self.bench_enabled && (self.wavegen || self.scope)
    }

    pub const fn camera_required(self) -> bool {
        self.auto_connect_camera || self.calibrate_hot_pixels || self.bench_enabled
    }

    pub const fn recording_preparation_enabled(self) -> bool {
        self.calibrate_hot_pixels || self.darken_displays || self.arm_bench_required()
    }

    pub const fn preparation(self) -> PreparationRequirements {
        PreparationRequirements::new(
            self.calibrate_hot_pixels,
            self.darken_displays,
            self.arm_bench_required(),
        )
    }

    pub fn required_domains(self) -> Vec<HardwareDomain> {
        let mut domains = Vec::new();
        if self.camera_required() {
            domains.push(HardwareDomain::Camera);
        }
        if self.darken_displays {
            domains.push(HardwareDomain::Display);
        }
        if self.wavegen_required() {
            domains.push(HardwareDomain::WaveformGenerator);
        }
        if self.scope_required() {
            domains.push(HardwareDomain::Oscilloscope);
        }
        domains
    }

    pub const fn required_for(self, domain: HardwareDomain) -> bool {
        match domain {
            HardwareDomain::Camera => self.camera_required(),
            HardwareDomain::Display => self.darken_displays,
            HardwareDomain::WaveformGenerator => self.wavegen_required(),
            HardwareDomain::Oscilloscope => self.scope_required(),
            HardwareDomain::Piezo => false,
        }
    }

    pub const fn preparation_step(self, step: PreparationStep) -> bool {
        match step {
            PreparationStep::CalibrateHotPixels => self.calibrate_hot_pixels,
            PreparationStep::DarkenDisplays => self.darken_displays,
            PreparationStep::ArmBench => self.arm_bench_required(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HardwareReconcileCommand {
    ConnectCamera,
    QueryCameraIdentity,
    ResolveCameraAmbiguity,
    StartHotPixelCalibration,
    DarkenDisplays,
    ConfigureWavegen,
    ConfigureScope,
    MarkOptionalUnavailable(HardwareDomain),
}

impl HardwareReconcileCommand {
    pub const fn name(self) -> &'static str {
        match self {
            Self::ConnectCamera => "connect_camera",
            Self::QueryCameraIdentity => "query_camera_identity",
            Self::ResolveCameraAmbiguity => "resolve_camera_ambiguity",
            Self::StartHotPixelCalibration => "start_hot_pixel_calibration",
            Self::DarkenDisplays => "darken_displays",
            Self::ConfigureWavegen => "configure_wavegen",
            Self::ConfigureScope => "configure_scope",
            Self::MarkOptionalUnavailable(_) => "mark_optional_unavailable",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareBlockReason {
    Missing(HardwareDomain),
    Ambiguous(HardwareDomain),
    Unknown(HardwareDomain),
}

impl HardwareBlockReason {
    pub const fn domain(self) -> HardwareDomain {
        match self {
            Self::Missing(domain) | Self::Ambiguous(domain) | Self::Unknown(domain) => domain,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Missing(_) => "missing",
            Self::Ambiguous(_) => "ambiguous",
            Self::Unknown(_) => "unknown",
        }
    }

    pub const fn code(self) -> u32 {
        let base = match self {
            Self::Missing(_) => 0,
            Self::Ambiguous(_) => 10,
            Self::Unknown(_) => 20,
        };
        base + self.domain().code()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DomainDisposition {
    Ready,
    Reconcile(HardwareReconcileCommand),
    OptionalStatus,
    Blocked(HardwareBlockReason),
}

impl DomainDisposition {
    pub const fn is_blocked(self) -> bool {
        matches!(self, Self::Blocked(_))
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Reconcile(_) => "reconcile",
            Self::OptionalStatus => "optional_status",
            Self::Blocked(_) => "blocked",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DomainStatus {
    pub domain: HardwareDomain,
    pub required: bool,
    pub presence: HardwarePresence,
    pub disposition: DomainDisposition,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconcilePlan {
    pub generation: u64,
    pub requirements: HardwareRequirements,
    pub observation: HardwareObservation,
    pub statuses: Vec<DomainStatus>,
    pub commands: Vec<HardwareReconcileCommand>,
    pub blocking: Option<HardwareBlockReason>,
    pub preparation: PreparationRequirements,
}

impl ReconcilePlan {
    pub fn recording_ready(&self) -> bool {
        self.blocking.is_none()
    }

    pub fn status(&self, domain: HardwareDomain) -> Option<&DomainStatus> {
        self.statuses.iter().find(|status| status.domain == domain)
    }

    pub fn has_command(&self, command: HardwareReconcileCommand) -> bool {
        self.commands.iter().any(|existing| *existing == command)
    }
}

fn presence_for(observation: HardwareObservation, domain: HardwareDomain) -> HardwarePresence {
    match domain {
        HardwareDomain::Camera => observation.camera,
        HardwareDomain::Display => observation.display,
        HardwareDomain::WaveformGenerator => observation.waveform_generator,
        HardwareDomain::Oscilloscope => observation.oscilloscope,
        HardwareDomain::Piezo => observation.piezo,
    }
}

fn block_for(domain: HardwareDomain, presence: HardwarePresence) -> Option<HardwareBlockReason> {
    match presence {
        HardwarePresence::Available => None,
        HardwarePresence::Absent => Some(HardwareBlockReason::Missing(domain)),
        HardwarePresence::Ambiguous => Some(HardwareBlockReason::Ambiguous(domain)),
        HardwarePresence::Unknown => Some(HardwareBlockReason::Unknown(domain)),
    }
}

pub fn reconcile(
    requirements: HardwareRequirements,
    observation: HardwareObservation,
    generation: u64,
) -> ReconcilePlan {
    let mut statuses = Vec::with_capacity(HardwareDomain::ALL.len());
    let mut commands = Vec::new();
    let mut blocking = None;
    for domain in HardwareDomain::ALL {
        let required = requirements.required_for(domain);
        let presence = presence_for(observation, domain);
        let (disposition, command) = if required {
            match presence {
                HardwarePresence::Available => {
                    let command = match domain {
                        HardwareDomain::Camera if requirements.calibrate_hot_pixels => {
                            Some(HardwareReconcileCommand::StartHotPixelCalibration)
                        }
                        HardwareDomain::Display => Some(HardwareReconcileCommand::DarkenDisplays),
                        HardwareDomain::WaveformGenerator => {
                            Some(HardwareReconcileCommand::ConfigureWavegen)
                        }
                        HardwareDomain::Oscilloscope => {
                            Some(HardwareReconcileCommand::ConfigureScope)
                        }
                        HardwareDomain::Camera
                        | HardwareDomain::WaveformGenerator
                        | HardwareDomain::Oscilloscope
                        | HardwareDomain::Piezo => None,
                    };
                    match command {
                        Some(step) => (DomainDisposition::Reconcile(step), Some(step)),
                        None => (DomainDisposition::Ready, None),
                    }
                }
                HardwarePresence::Absent
                | HardwarePresence::Unknown
                | HardwarePresence::Ambiguous => {
                    let reason =
                        block_for(domain, presence).unwrap_or(HardwareBlockReason::Unknown(domain));
                    let command = match (domain, presence) {
                        (HardwareDomain::Camera, HardwarePresence::Absent) => {
                            Some(HardwareReconcileCommand::ConnectCamera)
                        }
                        (HardwareDomain::Camera, HardwarePresence::Unknown) => {
                            Some(HardwareReconcileCommand::QueryCameraIdentity)
                        }
                        (HardwareDomain::Camera, HardwarePresence::Ambiguous) => {
                            Some(HardwareReconcileCommand::ResolveCameraAmbiguity)
                        }
                        _ => None,
                    };
                    if blocking.is_none() {
                        blocking = Some(reason);
                    }
                    (DomainDisposition::Blocked(reason), command)
                }
            }
        } else if presence == HardwarePresence::Available {
            (DomainDisposition::Ready, None)
        } else {
            (
                DomainDisposition::OptionalStatus,
                Some(HardwareReconcileCommand::MarkOptionalUnavailable(domain)),
            )
        };
        if let Some(command) = command {
            commands.push(command);
        }
        statuses.push(DomainStatus {
            domain,
            required,
            presence,
            disposition,
        });
    }
    ReconcilePlan {
        generation,
        requirements,
        observation,
        statuses,
        commands,
        blocking,
        preparation: requirements.preparation(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DomainDisposition, HardwareBlockReason, HardwareDomain, HardwareObservation,
        HardwarePresence, HardwareReconcileCommand, HardwareRequirements, reconcile,
    };

    fn all_available() -> HardwareObservation {
        HardwareObservation {
            camera: HardwarePresence::Available,
            piezo: HardwarePresence::Available,
            oscilloscope: HardwarePresence::Available,
            waveform_generator: HardwarePresence::Available,
            display: HardwarePresence::Available,
        }
    }

    #[test]
    fn missing_optional_piezo_and_peripherals_are_status_not_blocking() {
        let requirements = HardwareRequirements::new(true, false, false, false, false, false);
        let observation = HardwareObservation {
            camera: HardwarePresence::Available,
            piezo: HardwarePresence::Absent,
            oscilloscope: HardwarePresence::Absent,
            waveform_generator: HardwarePresence::Unknown,
            display: HardwarePresence::Absent,
        };
        let plan = reconcile(requirements, observation, 3);
        assert_eq!(plan.generation, 3);
        assert!(plan.recording_ready());
        assert_eq!(plan.blocking, None);
        let piezo = plan.status(HardwareDomain::Piezo).unwrap();
        assert!(!piezo.required);
        assert_eq!(piezo.disposition, DomainDisposition::OptionalStatus);
        assert_eq!(piezo.disposition, DomainDisposition::OptionalStatus);
        assert!(
            plan.has_command(HardwareReconcileCommand::MarkOptionalUnavailable(
                HardwareDomain::Piezo
            ))
        );
        assert!(
            !plan.has_command(HardwareReconcileCommand::MarkOptionalUnavailable(
                HardwareDomain::Camera
            ))
        );
    }

    #[test]
    fn absent_or_ambiguous_required_camera_blocks_with_actionable_command() {
        let requirements = HardwareRequirements::new(true, true, false, false, false, false);
        let absent = HardwareObservation {
            camera: HardwarePresence::Absent,
            ..all_available()
        };
        let plan = reconcile(requirements, absent, 1);
        assert!(!plan.recording_ready());
        assert_eq!(
            plan.blocking,
            Some(HardwareBlockReason::Missing(HardwareDomain::Camera))
        );
        assert!(plan.has_command(HardwareReconcileCommand::ConnectCamera));
        assert!(!plan.has_command(HardwareReconcileCommand::StartHotPixelCalibration));

        let ambiguous = HardwareObservation {
            camera: HardwarePresence::Ambiguous,
            ..all_available()
        };
        let plan = reconcile(requirements, ambiguous, 2);
        assert_eq!(
            plan.blocking,
            Some(HardwareBlockReason::Ambiguous(HardwareDomain::Camera))
        );
        assert!(plan.has_command(HardwareReconcileCommand::ResolveCameraAmbiguity));
        let camera = plan.status(HardwareDomain::Camera).unwrap();
        assert_eq!(
            camera.disposition,
            DomainDisposition::Blocked(HardwareBlockReason::Ambiguous(HardwareDomain::Camera))
        );

        let unknown = HardwareObservation {
            camera: HardwarePresence::Unknown,
            ..all_available()
        };
        let plan = reconcile(requirements, unknown, 3);
        assert_eq!(
            plan.blocking,
            Some(HardwareBlockReason::Unknown(HardwareDomain::Camera))
        );
        assert!(plan.has_command(HardwareReconcileCommand::QueryCameraIdentity));
        assert_eq!(
            HardwareBlockReason::Missing(HardwareDomain::Camera).name(),
            "missing"
        );
        assert_ne!(
            HardwareBlockReason::Missing(HardwareDomain::Camera).code(),
            HardwareBlockReason::Unknown(HardwareDomain::Camera).code()
        );
    }

    #[test]
    fn enabled_bench_requires_calibration_display_and_instruments_in_order() {
        let requirements = HardwareRequirements::new(true, true, true, true, true, true);
        assert!(requirements.recording_preparation_enabled());
        assert_eq!(
            requirements.required_domains(),
            vec![
                HardwareDomain::Camera,
                HardwareDomain::Display,
                HardwareDomain::WaveformGenerator,
                HardwareDomain::Oscilloscope,
            ]
        );
        let plan = reconcile(requirements, all_available(), 4);
        assert!(plan.recording_ready());
        assert_eq!(
            plan.commands,
            vec![
                HardwareReconcileCommand::StartHotPixelCalibration,
                HardwareReconcileCommand::DarkenDisplays,
                HardwareReconcileCommand::ConfigureWavegen,
                HardwareReconcileCommand::ConfigureScope,
            ]
        );
        let preparation = plan.preparation;
        assert!(preparation.calibrate_hot_pixels);
        assert!(preparation.darken_displays);
        assert!(preparation.arm_bench);
        assert_eq!(requirements.preparation(), preparation);
        assert_eq!(plan.statuses.len(), HardwareDomain::ALL.len());
    }

    #[test]
    fn required_wavegen_or_display_absence_blocks_while_disabled_wavegen_stays_optional() {
        let requirements = HardwareRequirements::new(true, false, true, true, true, false);
        let observation = HardwareObservation {
            waveform_generator: HardwarePresence::Absent,
            display: HardwarePresence::Absent,
            ..all_available()
        };
        let plan = reconcile(requirements, observation, 5);
        assert_eq!(
            plan.blocking,
            Some(HardwareBlockReason::Missing(HardwareDomain::Display))
        );
        assert!(
            !plan.has_command(HardwareReconcileCommand::MarkOptionalUnavailable(
                HardwareDomain::Piezo
            ))
        );
        assert_eq!(
            plan.status(HardwareDomain::WaveformGenerator)
                .unwrap()
                .disposition,
            DomainDisposition::Blocked(HardwareBlockReason::Missing(
                HardwareDomain::WaveformGenerator
            ))
        );
        let disabled = HardwareRequirements::new(true, false, false, false, true, true);
        let plan = reconcile(disabled, HardwareObservation::default(), 6);
        assert_eq!(
            plan.status(HardwareDomain::WaveformGenerator)
                .unwrap()
                .disposition,
            DomainDisposition::OptionalStatus
        );
        assert_eq!(
            plan.status(HardwareDomain::Oscilloscope)
                .unwrap()
                .disposition,
            DomainDisposition::OptionalStatus
        );
        assert!(
            plan.has_command(HardwareReconcileCommand::MarkOptionalUnavailable(
                HardwareDomain::Piezo
            ))
        );
        assert_eq!(
            plan.blocking,
            Some(HardwareBlockReason::Unknown(HardwareDomain::Camera))
        );
    }
}
