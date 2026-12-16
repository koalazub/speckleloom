use rerun::blueprint::{
    Blueprint, ContainerLike, Horizontal, Spatial2DView, Spatial3DView, Tabs, TensorView,
    TextLogView, TimeSeriesView, Vertical,
};

use crate::kymograph::{STATUS_ENTITY, X_ENTITY, Y_ENTITY};
use crate::signals::SignalConfig;

pub(super) fn make_blueprint(signal_config: SignalConfig, include_kymograph: bool) -> Blueprint {
    let overview = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("ON / OFF activity counts")
                .with_origin("events/activity")
                .into(),
            Spatial2DView::new("Last ON / OFF age; status distinguishes fresh, stale and unseen")
                .with_origin("events/age")
                .into(),
        ])
        .with_name("Activity and event age")
        .into(),
        Horizontal::new([
            TimeSeriesView::new("Sensor-time rates; only complete windows publish rates")
                .with_origin("events/temporal/rates")
                .with_contents(["events/temporal/rates/**"])
                .into(),
            TextLogView::new("Window completeness and unavailable-state status")
                .with_origin("events/window/status")
                .into(),
        ])
        .with_name("Rates and coverage")
        .into(),
    ])
    .with_name("Overview");

    let polarity = Horizontal::new([
        Spatial2DView::new("ON events · orange")
            .with_origin("events/activity_on")
            .into(),
        Spatial2DView::new("OFF events · cyan")
            .with_origin("events/activity_off")
            .into(),
    ])
    .with_name("Polarity");

    let age = Horizontal::new([
        Vertical::new([
            Spatial2DView::new("ON last-event age (ms)")
                .with_origin("events/age_on_ms")
                .into(),
            TextLogView::new("ON age coverage: fresh, stale and unseen cells")
                .with_origin("events/age_on_ms/status")
                .into(),
        ])
        .with_name("ON age")
        .into(),
        Vertical::new([
            Spatial2DView::new("OFF last-event age (ms)")
                .with_origin("events/age_off_ms")
                .into(),
            TextLogView::new("OFF age coverage: fresh, stale and unseen cells")
                .with_origin("events/age_off_ms/status")
                .into(),
        ])
        .with_name("OFF age")
        .into(),
    ])
    .with_name("Age");

    let temporal = Vertical::new([
        TimeSeriesView::new("Total / ON / OFF sensor-time event rates (Hz)")
            .with_origin("events/temporal/rates")
            .with_contents(["events/temporal/rates/**"])
            .into(),
        Horizontal::new([
            TimeSeriesView::new("ON / OFF events per window")
                .with_origin("events/window")
                .with_contents(["events/window/on_events", "events/window/off_events"])
                .into(),
            TimeSeriesView::new("Polarity balance: -1 OFF, 0 balanced, +1 ON")
                .with_origin("events/temporal/polarity_balance")
                .into(),
        ])
        .with_name("Counts and polarity balance")
        .into(),
        TextLogView::new("Exact origin, anchors, coverage and partial-window counts")
            .with_origin("analysis/provenance")
            .into(),
    ])
    .with_name("Temporal");

    let signal = Vertical::new([
        Horizontal::new([
            Spatial2DView::new(format!(
                "Polarity balance · {} · {} cells · ON magenta / OFF cyan",
                signal_config.window_text(),
                signal_config.grid_text()
            ))
            .with_origin("signals/field")
            .with_contents(["signals/field/**"])
            .into(),
            Spatial2DView::new("ON−OFF dipole · sensor pixel compass · +x right · +y down")
                .with_origin("signals/dipole")
                .with_contents(["signals/dipole/**"])
                .into(),
        ])
        .with_name("Polarity field and dipole")
        .into(),
        Horizontal::new([
            TimeSeriesView::new("Dipole magnitude and angle (px, deg)")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/dipole_magnitude_px",
                    "signals/temporal/dipole_angle_deg",
                ])
                .into(),
            TimeSeriesView::new("Polarity balance (−1 OFF to +1 ON)")
                .with_origin("signals/temporal")
                .with_contents(["signals/temporal/balance"])
                .into(),
            TimeSeriesView::new("Event-cloud centroid, axis and anisotropy")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/centroid_x_px",
                    "signals/temporal/centroid_y_px",
                    "signals/temporal/axis_deg",
                    "signals/temporal/anisotropy",
                ])
                .into(),
        ])
        .with_column_shares([1.0, 0.8, 1.2])
        .with_name("Dipole, balance and shape")
        .into(),
        Horizontal::new([
            TimeSeriesView::new("Coverage: complete windows and observed bins")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/coverage_complete",
                    "signals/temporal/observed_bins",
                ])
                .into(),
            TimeSeriesView::new("Polarity-gradient mean (balance per cell)")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/gradient_mean_magnitude",
                    "signals/temporal/gradient_mean_angle_deg",
                ])
                .into(),
        ])
        .with_column_shares([1.0, 1.0])
        .with_name("Coverage and gradient mean")
        .into(),
        TextLogView::new("Signal definitions, coverage and limits")
            .with_origin("signals")
            .with_contents(["signals/info", "signals/status"])
            .into(),
    ])
    .with_name("Signal");

    let xyt = Vertical::new([
        Spatial3DView::new(
            "Trigger-aligned XY-time sample; z is relative milliseconds; ON/OFF split and trigger plane",
        )
        .with_origin("events/xy_time")
        .into(),
        TextLogView::new("XY-time state, trigger anchor and sampling coverage")
            .with_origin("events/xy_time/status")
            .into(),
    ])
    .with_name("XY-time");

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

    let voxel = Vertical::new([
        Horizontal::new([
            Spatial3DView::new("Spatiotemporal voxel volume · x, y px · z ms")
                .with_origin("events/voxel/map")
                .into(),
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

    let kymograph = Vertical::new([
        Horizontal::new([
            Spatial2DView::new("x–t event density · columns x · rows time")
                .with_origin(X_ENTITY)
                .into(),
            Spatial2DView::new("y–t event density · columns y · rows time")
                .with_origin(Y_ENTITY)
                .into(),
        ])
        .with_name("x–t and y–t")
        .into(),
        TextLogView::new("Kymograph binning, coverage and limits")
            .with_origin(STATUS_ENTITY)
            .into(),
    ])
    .with_name("Kymograph");

    let triggers = Vertical::new([
        Spatial3DView::new("Trigger-aligned XY-time windows · montage separated along Y")
            .with_origin("events/trigger_windows")
            .with_contents(["events/trigger_windows/**"])
            .into(),
        TextLogView::new("Trigger window completeness, clipping and montage offset")
            .with_origin("events/trigger_windows")
            .with_contents(["events/trigger_windows/**"])
            .into(),
    ])
    .with_name("Trigger windows");

    let limits: ContainerLike = Vertical::new([
        TextLogView::new("Visual entity layout, formulas and sampling limits")
            .with_origin("events/visuals/info")
            .into(),
        TextLogView::new("Visual sampling, budgets, omissions and final status")
            .with_origin("events/visuals/status")
            .into(),
        TextLogView::new("Spatial sampling and cutoff status")
            .with_origin("analysis/spatial/status")
            .into(),
    ])
    .with_name("Limits")
    .into();

    let mut detail_tabs: Vec<ContainerLike> =
        vec![signal.into(), polarity.into(), age.into(), temporal.into()];
    if include_kymograph {
        detail_tabs.push(kymograph.into());
    }
    detail_tabs.extend([
        xyt.into(),
        frames.into(),
        surface.into(),
        voxel.into(),
        maps.into(),
        triggers.into(),
        limits,
    ]);
    let details_name = if include_kymograph {
        "Signal / Polarity / Age / Temporal / Kymograph / XY-time / Frames / Surface / Voxel / Maps / Triggers / Limits"
    } else {
        "Signal / Polarity / Age / Temporal / XY-time / Frames / Surface / Voxel / Maps / Triggers / Limits"
    };
    let details = Tabs::new(detail_tabs).with_name(details_name);

    Blueprint::new(Tabs::new([overview.into(), details.into()]).with_name("Event analysis"))
        .with_auto_layout(false)
        .with_auto_views(false)
}
