use rerun::{
    RecordingStream, RecordingStreamBuilder, Transform3D,
    blueprint::{
        Blueprint, ContainerLike, Horizontal, Spatial2DView, Spatial3DView, Tabs, TensorView,
        TextLogView, TimePanel, TimeSeriesView, Vertical,
    },
    log::LogMsg,
};

use crate::{DeviceGeometry, viewer_control::SENSOR_TIMELINE};

use super::kinematics;
use super::roi;
use super::{RAW_PLANE_TRAIL_NS, SPACE_TIME_HALF_WINDOW_NS, SPACE_TIME_TRANSFORM_STEP_US, times};

pub(super) fn sensor_frame_2d(geometry: DeviceGeometry) -> [[f32; 2]; 5] {
    let max_x = geometry.width as f32 - 0.5;
    let max_y = geometry.height as f32 - 0.5;
    [
        [-0.5, -0.5],
        [max_x, -0.5],
        [max_x, max_y],
        [-0.5, max_y],
        [-0.5, -0.5],
    ]
}

pub(super) fn sensor_frame_3d(geometry: DeviceGeometry, z_ms: f32) -> [[f32; 3]; 5] {
    let max_x = geometry.width as f32 - 0.5;
    let max_y = geometry.height as f32 - 0.5;
    [
        [-0.5, -0.5, z_ms],
        [max_x, -0.5, z_ms],
        [max_x, max_y, z_ms],
        [-0.5, max_y, z_ms],
        [-0.5, -0.5, z_ms],
    ]
}

pub(super) fn relative_ms(origin_us: u64, time_us: u64) -> f32 {
    ((i128::from(time_us) - i128::from(origin_us)) as f64 / 1000.0) as f32
}

pub(super) fn log_space_time_transforms(
    rec: &RecordingStream,
    last_transform_us: &mut Option<u64>,
    origin: u64,
    timestamps: impl IntoIterator<Item = u64>,
) -> Result<(), String> {
    let mut transform_times = Vec::new();
    let mut translations = Vec::new();
    let mut last_seen = None;
    for time_us in timestamps {
        last_seen = Some(time_us);
        if last_transform_us
            .is_none_or(|last| time_us.saturating_sub(last) >= SPACE_TIME_TRANSFORM_STEP_US)
        {
            *last_transform_us = Some(time_us);
            transform_times.push(time_us);
            translations.push([0.0_f32, 0.0_f32, -relative_ms(origin, time_us)]);
        }
    }
    if let Some(last_us) = last_seen
        && last_transform_us.is_none_or(|last| last_us > last)
    {
        *last_transform_us = Some(last_us);
        transform_times.push(last_us);
        translations.push([0.0_f32, 0.0_f32, -relative_ms(origin, last_us)]);
    }
    if transform_times.is_empty() {
        return Ok(());
    }
    let transforms = Transform3D::update_fields()
        .with_many_translation(translations)
        .columns_of_unit_batches()
        .map_err(|error| format!("Cannot encode 3D space-time cursor transforms: {error}"))?;
    rec.send_columns("events/raw/xy_time", times(transform_times)?, transforms)
        .map_err(|error| format!("Cannot stream 3D space-time cursor transforms: {error}"))
}

pub(super) fn send_blueprint(
    rec: &RecordingStream,
    has_sensor_timeline: bool,
    geometry: Option<DeviceGeometry>,
    roi_context: Option<roi::RoiBlueprintInfo>,
    kinematics_context: Option<kinematics::KinematicsBlueprintInfo>,
) -> Result<(), String> {
    use rerun::datatypes::{Range1D, Range2D, TimeInt, TimeRange, TimeRangeBoundary};
    use rerun::external::re_sdk_types::blueprint::{
        archetypes::{SpatialInformation, VisibleTimeRanges, VisualBounds2D},
        components::VisibleTimeRange,
    };
    let application_id = rec
        .store_info()
        .ok_or_else(|| "Observation recording is unavailable for its blueprint.".to_owned())?
        .application_id()
        .clone();
    let blueprint_path = |view: &ContainerLike| -> Result<String, String> {
        match view {
            ContainerLike::View(view) => Ok(view.blueprint_path().to_string()),
            _ => Err("Observation blueprint container is not a view.".to_owned()),
        }
    };
    let overview_space_time: ContainerLike =
        Spatial3DView::new("Space-time · x, y px · z ms (±250 ms)")
            .with_origin("events/raw")
            .with_contents(["events/raw/xy_time/**", "events/raw/cursor_frame"])
            .into();
    let overview_space_time_path = blueprint_path(&overview_space_time)?;
    let plane: ContainerLike = Spatial2DView::new("Raw events · ON orange · OFF cyan (last 50 ms)")
        .with_origin("events/raw/plane")
        .with_contents(["events/raw/plane/**"])
        .into();
    let plane_path = blueprint_path(&plane)?;
    let space_time: ContainerLike = Spatial3DView::new("Space-time · x, y px · z ms (±250 ms)")
        .with_origin("events/raw")
        .with_contents(["events/raw/xy_time/**", "events/raw/cursor_frame"])
        .into();
    let space_time_path = blueprint_path(&space_time)?;
    let overview = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("Activity · events/cell/50 ms")
                .with_origin("events/inspection/activity")
                .into(),
            Spatial2DView::new("Last-event age · ms")
                .with_origin("events/inspection/age_ms")
                .into(),
            overview_space_time,
        ])
        .with_name("Spatial activity and space-time")
        .into(),
        Horizontal::new([
            TimeSeriesView::new("Event rate · events/s")
                .with_origin("events/inspection/rates")
                .with_contents(["events/inspection/rates/**"])
                .into(),
            TimeSeriesView::new("Window counts · events/50 ms")
                .with_origin("events/inspection/counts")
                .with_contents(["events/inspection/counts/**"])
                .into(),
        ])
        .with_name("Temporal rates and counts")
        .into(),
    ])
    .with_name("Overview");
    let raw = Vertical::new([
        Horizontal::new([plane, space_time])
            .with_name("Plane and space-time")
            .into(),
        TextLogView::new("XY-time interpretation and limits")
            .with_origin("events/visuals/xy_time_status")
            .into(),
    ])
    .with_name("Raw events");
    let polarity = Horizontal::new([
        Spatial2DView::new("ON activity · events/cell/50 ms")
            .with_origin("events/inspection/on")
            .into(),
        Spatial2DView::new("OFF activity · events/cell/50 ms")
            .with_origin("events/inspection/off")
            .into(),
    ])
    .with_name("Polarity");
    let timing = Vertical::new([
        TimeSeriesView::new("Polarity balance · −1 OFF to +1 ON")
            .with_origin("events/inspection/polarity_balance")
            .into(),
        TextLogView::new("Recorded trigger edges")
            .with_origin("triggers/raw/edges")
            .into(),
    ])
    .with_name("Timing");
    let contact = Vertical::new([
        TimeSeriesView::new("Piezo pin voltage · mV (device clock)")
            .with_origin("piezo/voltage_mv")
            .with_contents(["piezo/voltage_mv"])
            .into(),
        TextLogView::new("Piezo status and onset candidates")
            .with_origin("piezo")
            .with_contents(["piezo/status", "piezo/clock_alignment", "piezo/onsets"])
            .into(),
    ])
    .with_row_shares([2.0, 1.0])
    .with_name("Contact");
    let frames = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("Full-resolution ON event frame · log1p intensity")
                .with_origin("events/frames/on")
                .into(),
            Spatial2DView::new("Full-resolution OFF event frame · log1p intensity")
                .with_origin("events/frames/off")
                .into(),
        ])
        .with_name("Polarity-separated accumulation")
        .into(),
        Spatial2DView::new("Full-resolution polarity frame · ON orange · OFF cyan")
            .with_origin("events/frames/polarity")
            .into(),
        TextLogView::new("Accumulation interval, counts and sampling limits")
            .with_origin("events/frames")
            .into(),
    ])
    .with_name("Event frames");
    let surface = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("Exponential time surface · ON")
                .with_origin("events/surface/on")
                .into(),
            Spatial2DView::new("Exponential time surface · OFF")
                .with_origin("events/surface/off")
                .into(),
        ])
        .with_name("SAE / exponential decay")
        .into(),
        Spatial2DView::new("Combined time surface · ON orange · OFF cyan")
            .with_origin("events/surface/combined")
            .into(),
        TextLogView::new("Surface decay constant and sampling limits")
            .with_origin("events/surface/status")
            .into(),
    ])
    .with_name("Time surface");
    let voxel_map: ContainerLike =
        Spatial3DView::new("Spatiotemporal voxel volume · x, y px · z ms")
            .with_origin("events/voxel/map")
            .into();
    let voxel_map_path = blueprint_path(&voxel_map)?;
    let voxel = Vertical::new([
        Horizontal::new([
            voxel_map,
            TensorView::new("Voxel tensor · bins × height × width")
                .with_origin("events/voxel/tensor")
                .into(),
        ])
        .with_name("Volume and tensor")
        .into(),
        TextLogView::new("Voxel bins, grid, stride, tensor shape and limits")
            .with_origin("events/voxel/status")
            .into(),
    ])
    .with_name("Voxel volume");
    let maps = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("Event age · bright recent · black unseen")
                .with_origin("events/maps/age_ms")
                .into(),
            Spatial2DView::new("Event density · log-scaled counts")
                .with_origin("events/maps/density")
                .into(),
            Spatial2DView::new("Event rate · Hz")
                .with_origin("events/maps/rate_hz")
                .into(),
        ])
        .with_name("Age, density and rate")
        .into(),
        TextLogView::new("Map scales, clipping and sampling limits")
            .with_origin("events/maps/status")
            .into(),
    ])
    .with_name("Age / density / rate");
    let trigger_windows_view: ContainerLike =
        Spatial3DView::new("Trigger-aligned XY-time windows · montage separated along +Y")
            .with_origin("events/trigger_windows")
            .with_contents(["events/trigger_windows/**"])
            .into();
    let trigger_windows_path = blueprint_path(&trigger_windows_view)?;
    let triggers = Vertical::new([
        trigger_windows_view,
        TextLogView::new("Trigger window completeness, clipping and montage offset")
            .with_origin("events/trigger_windows")
            .with_contents(["events/trigger_windows/**"])
            .into(),
    ])
    .with_name("Trigger windows");
    let mut limit_views: Vec<ContainerLike> = vec![
        TextLogView::new("Visual entity layout, formulas and sampling limits")
            .with_origin("events/visuals/info")
            .into(),
        TextLogView::new("Visual sampling, budgets, omissions and final status")
            .with_origin("events/visuals/status")
            .into(),
        TextLogView::new("Descriptive display and inspection limits")
            .with_origin("recording/display")
            .into(),
    ];
    let mut roi_cube_paths = Vec::new();
    let mut kinematics_surface_paths = Vec::new();
    let mut kinematics_patch_paths = Vec::new();
    let mut kinematics_collapse_path = None;
    let mut tabs: Vec<ContainerLike> = Vec::new();
    if let Some(kctx) = kinematics_context {
        let bin_label = if kctx.bin_us == 1_000 {
            "1 ms".to_owned()
        } else if kctx.bin_us.is_multiple_of(1_000) {
            format!("{} ms", kctx.bin_us / 1_000)
        } else {
            format!("{} µs", kctx.bin_us)
        };
        let flow_field: ContainerLike = Spatial2DView::new(format!(
            "Event-native speckle flow · {}×{} px · SAE + velocity vectors ({bin_label})",
            kctx.analysis_region.width_px(),
            kctx.analysis_region.height_px(),
        ))
        .with_origin("kinematics/flow_field")
        .with_contents(["kinematics/flow_field/**"])
        .into();
        kinematics_surface_paths.push(blueprint_path(&flow_field)?);
        let spatial_dist: ContainerLike =
            Spatial2DView::new("Spatial distribution · beam-normalised coherence & 2σ footprint")
                .with_origin("kinematics/spatial")
                .with_contents(["kinematics/spatial/**"])
                .into();
        kinematics_surface_paths.push(blueprint_path(&spatial_dist)?);
        let speckle_flow_tab = Vertical::new([
            Horizontal::new([flow_field, spatial_dist])
                .with_column_shares([1.25, 1.0])
                .with_name("Event-native flow field and spatial distribution")
                .into(),
            Horizontal::new([
                TimeSeriesView::new(format!(
                    "{bin_label} event & coherent flow rate · kEvents/s"
                ))
                .with_origin("kinematics/rates")
                .with_contents(["kinematics/rates/**"])
                .into(),
                Vertical::new([
                    TimeSeriesView::new(format!(
                        "{bin_label} speckle rate derivative · d(same-pol)/dt"
                    ))
                    .with_origin("kinematics/derivatives")
                    .with_contents(["kinematics/derivatives/**"])
                    .into(),
                    TimeSeriesView::new(format!(
                        "{bin_label} flow acceleration & boiling rate · |dv/dt| & d(boil)/dt"
                    ))
                    .with_origin("kinematics/kinematic_deriv")
                    .with_contents(["kinematics/kinematic_deriv/**"])
                    .into(),
                ])
                .with_name("Speckle change derivatives")
                .into(),
                TimeSeriesView::new(format!(
                    "{bin_label} speckle velocity · SAE vs ZNCC (px/ms)"
                ))
                .with_origin("kinematics/velocity")
                .with_contents(["kinematics/velocity/**"])
                .into(),
            ])
            .with_column_shares([1.0, 1.15, 1.0])
            .with_name("Millisecond flow, derivatives and velocity")
            .into(),
        ])
        .with_row_shares([1.15, 1.0])
        .with_name(format!("Speckle Flow ({bin_label})"));
        tabs.push(speckle_flow_tab.into());

        let patch_dim = format!(
            "{}×{} px",
            kctx.patch_roi.width_px(),
            kctx.patch_roi.height_px()
        );
        let fps30_view: ContainerLike = Spatial2DView::new(format!(
            "Simulated 30 fps (33.3 ms) · {patch_dim} · motion-blurred"
        ))
        .with_origin("kinematics/frames_vs_events/fps30")
        .into();
        kinematics_patch_paths.push(blueprint_path(&fps30_view)?);
        let fps100_view: ContainerLike = Spatial2DView::new(format!(
            "Simulated 100 fps (10 ms) · {patch_dim} · past grain ceiling"
        ))
        .with_origin("kinematics/frames_vs_events/fps100")
        .into();
        kinematics_patch_paths.push(blueprint_path(&fps100_view)?);
        let event_native_view: ContainerLike = Spatial2DView::new(format!(
            "Event-native moving speckles · {patch_dim} · SAE + flow arrows"
        ))
        .with_origin("kinematics/frames_vs_events/event_native")
        .with_contents(["kinematics/frames_vs_events/event_native/**"])
        .into();
        kinematics_patch_paths.push(blueprint_path(&event_native_view)?);
        let mut compare_top = vec![fps30_view, fps100_view, event_native_view];
        if let Some(ctx) = roi_context {
            let window_note = match ctx.timing.cube_mode {
                roi::CubeMode::StationaryFullInterval => {
                    format!("full interval · stride {}", ctx.stride)
                }
                roi::CubeMode::SlidingWindow { half_window_ns } => {
                    format!(
                        "±{} ms sliding · stride {}",
                        half_window_ns / 1_000_000,
                        ctx.stride
                    )
                }
            };
            let region_note = if ctx.automatic {
                format!(
                    "{}×{} px (default center)",
                    ctx.primary.width_px(),
                    ctx.primary.height_px()
                )
            } else {
                format!("{}×{} px", ctx.primary.width_px(), ctx.primary.height_px())
            };
            let roi_cube: ContainerLike = Spatial3DView::new(format!(
                "Moving speckle ribbons (x, y, t) · {region_note} · {window_note}",
            ))
            .with_origin("roi/primary/cube")
            .with_contents(["roi/primary/cube/**"])
            .into();
            roi_cube_paths.push(blueprint_path(&roi_cube)?);
            compare_top.push(roi_cube);
        }
        let collapse_view: ContainerLike =
            Spatial2DView::new("Inter-slice correlation collapse · r(Δt) across 1–33 ms")
                .with_origin("kinematics/frames_vs_events/collapse")
                .with_contents(["kinematics/frames_vs_events/collapse/**"])
                .into();
        kinematics_collapse_path = Some(blueprint_path(&collapse_view)?);
        let why_not_frames_tab = Vertical::new([
            Horizontal::new(compare_top)
                .with_name("Frame cameras vs event-native moving speckles")
                .into(),
            Horizontal::new([
                collapse_view,
                TextLogView::new("Why frames fail · correlation, continuity & bandwidth")
                    .with_origin("kinematics/frames_vs_events/summary")
                    .into(),
            ])
            .with_column_shares([1.2, 1.0])
            .with_name("Quantitative frame collapse and bandwidth proof")
            .into(),
        ])
        .with_row_shares([1.25, 1.0])
        .with_name("Why Not Frames?");
        tabs.push(why_not_frames_tab.into());

        let nyq = kctx.nyquist_hz;
        let motion_tab = Vertical::new([
            Horizontal::new([
                Spatial2DView::new(format!(
                    "Unsigned rate spectrogram · 0–{nyq:.0} Hz (2f₀ speed peaks)"
                ))
                .with_origin("kinematics/spectrum/unsigned")
                .with_contents(["kinematics/spectrum/unsigned/**"])
                .into(),
                Spatial2DView::new(format!(
                    "Signed velocity spectrogram · 0–{nyq:.0} Hz (true f₀)"
                ))
                .with_origin("kinematics/spectrum/signed")
                .with_contents(["kinematics/spectrum/signed/**"])
                .into(),
            ])
            .with_name("Vibration spectrograms (unsigned vs signed flow)")
            .into(),
            Horizontal::new([
                TimeSeriesView::new("Instantaneous frequency · signed f₀ vs unsigned 2f₀ (Hz)")
                    .with_origin("kinematics/motion/frequency")
                    .with_contents(["kinematics/motion/frequency/**"])
                    .into(),
                TimeSeriesView::new("Optical kinematic amplitude · integrated displacement (px)")
                    .with_origin("kinematics/motion/amplitude")
                    .with_contents(["kinematics/motion/amplitude/**"])
                    .into(),
            ])
            .with_name("Vibration frequency and optical amplitude")
            .into(),
            Horizontal::new([
                Vertical::new([
                    TimeSeriesView::new(
                        "Spatial motion mode · coherence R, boiling, vibration share",
                    )
                    .with_origin("kinematics/motion/modes")
                    .with_contents(["kinematics/motion/modes/**"])
                    .into(),
                    TimeSeriesView::new("Field operators · divergence & curl (1/ms)")
                        .with_origin("kinematics/motion/field_ops")
                        .with_contents(["kinematics/motion/field_ops/**"])
                        .into(),
                ])
                .with_name("Spatial motion mode decomposition")
                .into(),
                TextLogView::new("Motion, vibration & spatial summary")
                    .with_origin("kinematics/motion/summary")
                    .into(),
            ])
            .with_column_shares([1.3, 1.0])
            .with_name("Motion modes and evidence boundary")
            .into(),
        ])
        .with_row_shares([1.15, 0.9, 1.0])
        .with_name("Motion & Vibrations");
        tabs.push(motion_tab.into());
    }
    if let Some(ctx) = roi_context {
        limit_views.insert(
            0,
            TextLogView::new("Single-impulse ROI summary, kymograph and raster tracks")
                .with_origin("roi")
                .with_contents([
                    "roi/status",
                    "roi/primary/kymograph/status",
                    "roi/primary/raster/status",
                ])
                .into(),
        );
        if let Some(compare) = ctx.compare {
            let primary_cmp_cube: ContainerLike = Spatial3DView::new(format!(
                "Primary ROI · {}×{} @ ({},{})",
                ctx.primary.width_px(),
                ctx.primary.height_px(),
                ctx.primary.x_min,
                ctx.primary.y_min
            ))
            .with_origin("roi/primary/cube")
            .with_contents(["roi/primary/cube/**"])
            .into();
            roi_cube_paths.push(blueprint_path(&primary_cmp_cube)?);
            let compare_cmp_cube: ContainerLike = Spatial3DView::new(format!(
                "Compare ROI · {}×{} @ ({},{})",
                compare.width_px(),
                compare.height_px(),
                compare.x_min,
                compare.y_min
            ))
            .with_origin("roi/compare/cube")
            .with_contents(["roi/compare/cube/**"])
            .into();
            roi_cube_paths.push(blueprint_path(&compare_cmp_cube)?);
            let compare_tab = Vertical::new([
                Horizontal::new([primary_cmp_cube, compare_cmp_cube])
                    .with_name("Primary vs Compare 3D impulse cubes")
                    .into(),
                Horizontal::new([
                    Spatial2DView::new("Primary X–time kymograph")
                        .with_origin("roi/primary/kymograph/x_time")
                        .with_contents(["roi/primary/kymograph/x_time/**"])
                        .into(),
                    Spatial2DView::new("Compare X–time kymograph")
                        .with_origin("roi/compare/kymograph/x_time")
                        .with_contents(["roi/compare/kymograph/x_time/**"])
                        .into(),
                ])
                .with_name("Primary vs Compare kymographs")
                .into(),
                Horizontal::new([
                    TimeSeriesView::new("Primary vs Compare total rate · events/s")
                        .with_origin("roi")
                        .with_contents(["roi/primary/rates/total", "roi/compare/rates/total"])
                        .into(),
                    TextLogView::new("ROI comparison summary")
                        .with_origin("roi/status")
                        .into(),
                ])
                .with_name("Rate comparison and summary")
                .into(),
            ])
            .with_name("ROI vs Compare");
            tabs.push(compare_tab.into());
        }
    }
    let limits: ContainerLike = Vertical::new(limit_views).with_name("Limits").into();
    let details = TextLogView::new("Recording details")
        .with_origin("recording")
        .with_contents(["recording/**"]);
    tabs.extend([
        overview.into(),
        raw.into(),
        polarity.into(),
        timing.into(),
        contact.into(),
        frames.into(),
        surface.into(),
        voxel.into(),
        maps.into(),
        triggers.into(),
        limits,
        details.into(),
    ]);
    let mut blueprint = Blueprint::new(Tabs::new(tabs))
        .with_auto_layout(false)
        .with_auto_views(false);
    if has_sensor_timeline {
        blueprint = blueprint.with_time_panel(TimePanel::new().with_timeline(SENSOR_TIMELINE));
    }
    let (collector, storage) = RecordingStreamBuilder::new(application_id.clone())
        .memory()
        .map_err(|error| format!("Cannot initialise observation blueprint: {error}"))?;
    blueprint
        .send(&collector, Default::default())
        .map_err(|error| format!("Cannot encode observation blueprint: {error}"))?;
    let messages = storage.take();
    let activation = messages
        .iter()
        .find_map(|message| match message {
            LogMsg::BlueprintActivationCommand(command) => Some(command.clone()),
            _ => None,
        })
        .ok_or_else(|| "Observation blueprint has no activation command.".to_owned())?;
    for message in messages.into_iter().filter(|message| {
        message.store_id() == &activation.blueprint_id
            && !matches!(message, LogMsg::BlueprintActivationCommand(_))
    }) {
        rec.record_msg(message);
    }
    let (properties, storage) = RecordingStreamBuilder::new(application_id)
        .blueprint()
        .memory()
        .map_err(|error| format!("Cannot initialise temporal view properties: {error}"))?;
    if has_sensor_timeline {
        let plane_range =
            VisibleTimeRanges::new([VisibleTimeRange(rerun::datatypes::VisibleTimeRange {
                timeline: SENSOR_TIMELINE.into(),
                range: TimeRange {
                    start: TimeRangeBoundary::CursorRelative(TimeInt(-RAW_PLANE_TRAIL_NS)),
                    end: TimeRangeBoundary::CursorRelative(TimeInt(0)),
                },
            })]);
        properties
            .log_static(format!("{plane_path}/VisibleTimeRanges"), &plane_range)
            .map_err(|error| format!("Cannot set 2D temporal range: {error}"))?;
        let space_time_range =
            VisibleTimeRanges::new([VisibleTimeRange(rerun::datatypes::VisibleTimeRange {
                timeline: SENSOR_TIMELINE.into(),
                range: TimeRange {
                    start: TimeRangeBoundary::CursorRelative(TimeInt(-SPACE_TIME_HALF_WINDOW_NS)),
                    end: TimeRangeBoundary::CursorRelative(TimeInt(SPACE_TIME_HALF_WINDOW_NS)),
                },
            })]);
        for path in [&overview_space_time_path, &space_time_path] {
            properties
                .log_static(format!("{path}/VisibleTimeRanges"), &space_time_range)
                .map_err(|error| format!("Cannot set 3D space-time temporal range: {error}"))?;
        }
        if let Some(ctx) = roi_context {
            let roi_cube_range =
                VisibleTimeRanges::new([VisibleTimeRange(rerun::datatypes::VisibleTimeRange {
                    timeline: SENSOR_TIMELINE.into(),
                    range: match ctx.timing.cube_mode {
                        roi::CubeMode::StationaryFullInterval => TimeRange {
                            start: TimeRangeBoundary::Infinite,
                            end: TimeRangeBoundary::Infinite,
                        },
                        roi::CubeMode::SlidingWindow { half_window_ns } => TimeRange {
                            start: TimeRangeBoundary::CursorRelative(TimeInt(-half_window_ns)),
                            end: TimeRangeBoundary::CursorRelative(TimeInt(half_window_ns)),
                        },
                    },
                })]);
            for path in &roi_cube_paths {
                properties
                    .log_static(format!("{path}/VisibleTimeRanges"), &roi_cube_range)
                    .map_err(|error| format!("Cannot set ROI 3D cube temporal range: {error}"))?;
            }
        }
    }
    if let Some(geometry) = geometry
        && geometry.width > 0
        && geometry.height > 0
    {
        let bounds = VisualBounds2D::new(Range2D {
            x_range: Range1D([-0.5, f64::from(geometry.width) - 0.5]),
            y_range: Range1D([-0.5, f64::from(geometry.height) - 0.5]),
        });
        properties
            .log_static(format!("{plane_path}/VisualBounds2D"), &bounds)
            .map_err(|error| format!("Cannot set 2D sensor visual bounds: {error}"))?;
    }
    if let Some(kctx) = kinematics_context {
        let surface_bounds = VisualBounds2D::new(Range2D {
            x_range: Range1D([-0.5, f64::from(kctx.surface_width) - 0.5]),
            y_range: Range1D([-0.5, f64::from(kctx.surface_height) - 0.5]),
        });
        for path in &kinematics_surface_paths {
            properties
                .log_static(format!("{path}/VisualBounds2D"), &surface_bounds)
                .map_err(|error| format!("Cannot set kinematics surface visual bounds: {error}"))?;
        }
        let patch_bounds = VisualBounds2D::new(Range2D {
            x_range: Range1D([-0.5, f64::from(kctx.patch_roi.width_px()) - 0.5]),
            y_range: Range1D([-0.5, f64::from(kctx.patch_roi.height_px()) - 0.5]),
        });
        for path in &kinematics_patch_paths {
            properties
                .log_static(format!("{path}/VisualBounds2D"), &patch_bounds)
                .map_err(|error| format!("Cannot set kinematics patch visual bounds: {error}"))?;
        }
        if let Some(collapse_path) = &kinematics_collapse_path {
            let collapse_bounds = VisualBounds2D::new(Range2D {
                x_range: Range1D([-6.0, 68.0]),
                y_range: Range1D([-42.0, 42.0]),
            });
            properties
                .log_static(format!("{collapse_path}/VisualBounds2D"), &collapse_bounds)
                .map_err(|error| format!("Cannot set frame collapse visual bounds: {error}"))?;
        }
    }
    let spatial_info = SpatialInformation::update_fields().with_show_axes(true);
    for path in [
        &overview_space_time_path,
        &space_time_path,
        &voxel_map_path,
        &trigger_windows_path,
    ]
    .into_iter()
    .chain(roi_cube_paths.iter())
    {
        properties
            .log_static(format!("{path}/SpatialInformation"), &spatial_info)
            .map_err(|error| format!("Cannot set 3D spatial axes visibility: {error}"))?;
    }
    for mut message in storage.take() {
        if let LogMsg::ArrowMsg(store, _) = &mut message {
            *store = activation.blueprint_id.clone();
            rec.record_msg(message);
        }
    }
    rec.record_msg(LogMsg::BlueprintActivationCommand(activation));
    Ok(())
}
