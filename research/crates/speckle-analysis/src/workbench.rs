use crate::analyze::{AnalyzeOutput, RrdTarget, analyze_capture_into};
use crate::cli::{AnalyzeArgs, TriggerEdgeChoice, WorkbenchArgs};
use crate::pattern_viz::TimelineSeries;
use crate::sweep::SweepReport;
use crate::sweep_viz::{render_poc_svg, render_tolerance_svg, render_transfer_svg};
use anyhow::{Context, Result, bail};
use rerun::{
    RecordingStreamBuilder,
    blueprint::{
        Blueprint, ContainerLike, Horizontal, Spatial2DView, Spatial3DView, Tabs, TextLogView,
        TimeSeriesView, Vertical,
    },
};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
pub struct CaptureDossier {
    pub id: String,
    pub label: String,
    pub file: String,
    pub n_events: usize,
    pub duration_s: f64,
    pub width: u16,
    pub height: u16,
    pub centroid_x: usize,
    pub centroid_y: usize,
    pub n_triggers: usize,
    pub trigger_spec: String,
    pub quiet_rate_med_hz: f64,
    pub quiet_same_pol: f64,
    pub quiet_lv: f64,
    pub burst_rate_med_hz: Option<f64>,
    pub burst_same_pol: Option<f64>,
    pub burst_lv: Option<f64>,
    pub mains_50hz_snr: f64,
    pub mains_100hz_snr: f64,
    pub grain_r_half_px: Option<f64>,
    pub g2_same_1px: Option<f64>,
    pub g2_opp_1px: Option<f64>,
    pub pol_ucb_t8_lat_ms: Option<f64>,
    pub pol_ucb_t8_far_hz: Option<f64>,
    pub pol_ucb_t8_wall_ms: Option<f64>,
    pub coinc_t8_lat_ms: Option<f64>,
    pub coinc_t8_far_hz: Option<f64>,
    pub plain_t8_far_hz: Option<f64>,
    pub timeline: Option<TimelineSeries>,
    pub svg_timeline: String,
    pub svg_spatial: String,
    pub svg_kymograph: String,
    pub svg_g2: String,
    pub svg_circuit_disp: String,
    pub svg_cusum_sweep: String,
}

#[derive(Serialize)]
pub struct SweepDossierSection {
    pub title: String,
    pub fixed_contrast_threshold: Option<String>,
    pub fixed_threshold_consistent: bool,
    pub total_poc_advantage_runs: usize,
    pub tolerance_breakdown_ratio: Option<f64>,
    pub svg_transfer: String,
    pub svg_poc: String,
    pub svg_tolerance: String,
    pub report: SweepReport,
}

#[derive(Serialize)]
struct WorkbenchPayload {
    title: String,
    subtitle: String,
    calibrated: bool,
    captures: Vec<CaptureDossier>,
    sweep: Option<SweepDossierSection>,
}

impl CaptureDossier {
    pub fn from_analyze_output(out: AnalyzeOutput, id_index: usize) -> Self {
        let label = out
            .file_name
            .strip_suffix(".mcap")
            .unwrap_or(&out.file_name)
            .to_owned();
        let (centroid_x, centroid_y, timeline, svg_timeline, svg_spatial, svg_kymograph) =
            match out.pattern {
                Some(p) => (
                    p.centroid_x,
                    p.centroid_y,
                    Some(p.timeline),
                    p.svg_timeline,
                    p.svg_spatial,
                    p.svg_kymograph,
                ),
                None => (
                    out.geometry.width as usize / 2,
                    out.geometry.height as usize / 2,
                    None,
                    String::new(),
                    String::new(),
                    String::new(),
                ),
            };
        Self {
            id: format!("cap-{id_index}"),
            label,
            file: out.file_name,
            n_events: out.n_events,
            duration_s: out.duration_s,
            width: out.geometry.width,
            height: out.geometry.height,
            centroid_x,
            centroid_y,
            n_triggers: out.n_triggers,
            trigger_spec: out.trigger_spec,
            quiet_rate_med_hz: out.quiet_rate_med_hz,
            quiet_same_pol: out.quiet_same_pol,
            quiet_lv: out.quiet_lv,
            burst_rate_med_hz: out.burst_rate_med_hz,
            burst_same_pol: out.burst_same_pol,
            burst_lv: out.burst_lv,
            mains_50hz_snr: out.mains_50hz_snr,
            mains_100hz_snr: out.mains_100hz_snr,
            grain_r_half_px: out.grain_r_half_px,
            g2_same_1px: out.g2_same_1px,
            g2_opp_1px: out.g2_opp_1px,
            pol_ucb_t8_lat_ms: out.pol_ucb_t8_lat_ms,
            pol_ucb_t8_far_hz: out.pol_ucb_t8_far_hz,
            pol_ucb_t8_wall_ms: out.pol_ucb_t8_wall_ms,
            coinc_t8_lat_ms: out.coinc_t8_lat_ms,
            coinc_t8_far_hz: out.coinc_t8_far_hz,
            plain_t8_far_hz: out.plain_t8_far_hz,
            timeline,
            svg_timeline,
            svg_spatial,
            svg_kymograph,
            svg_g2: out.svg_g2,
            svg_circuit_disp: out.svg_circuit_disp,
            svg_cusum_sweep: out.svg_cusum_sweep,
        }
    }
}

impl SweepDossierSection {
    pub fn from_report(report: SweepReport) -> Self {
        let svg_transfer = render_transfer_svg(&report);
        let svg_poc = render_poc_svg(&report);
        let svg_tolerance = render_tolerance_svg(&report);
        Self {
            title: report.title.clone(),
            fixed_contrast_threshold: report.fixed_contrast_threshold.clone(),
            fixed_threshold_consistent: report.fixed_threshold_consistent,
            total_poc_advantage_runs: report.total_poc_advantage_runs,
            tolerance_breakdown_ratio: report.tolerance_breakdown_ratio,
            svg_transfer,
            svg_poc,
            svg_tolerance,
            report,
        }
    }
}

fn research_blueprint(captures: usize) -> Blueprint {
    let mut tabs: Vec<ContainerLike> = Vec::with_capacity(captures);
    for index in 0..captures {
        let base = format!("captures/cap-{index}");
        let rates: ContainerLike =
            TimeSeriesView::new(format!("Research · Capture {index} · rates"))
                .with_origin(format!("{base}/rates"))
                .with_contents([format!("{base}/rates/**")])
                .into();
        let detectors: ContainerLike =
            TimeSeriesView::new(format!("Research · Capture {index} · detectors"))
                .with_origin(format!("{base}/detectors"))
                .with_contents([format!("{base}/detectors/**")])
                .into();
        let anchors: ContainerLike =
            TimeSeriesView::new(format!("Research · Capture {index} · trigger anchors"))
                .with_origin(format!("{base}/triggers/anchor"))
                .with_contents([format!("{base}/triggers/anchor")])
                .into();
        let manifold: ContainerLike =
            Spatial3DView::new(format!("Research · Capture {index} · activity manifold"))
                .with_origin(format!("{base}/manifold/surface"))
                .into();
        let manifold_metrics: ContainerLike =
            TimeSeriesView::new(format!("Research · Capture {index} · manifold metrics"))
                .with_origin(format!("{base}/manifold/metrics"))
                .with_contents([format!("{base}/manifold/metrics/**")])
                .into();
        let manifold_info: ContainerLike =
            TextLogView::new(format!("Research · Capture {index} · manifold definitions"))
                .with_origin(format!("{base}/manifold/info"))
                .into();
        let activity: ContainerLike =
            Spatial2DView::new(format!("Research · Capture {index} · sensor activity"))
                .with_origin(format!("{base}/sensor/activity"))
                .into();
        let alarms: ContainerLike =
            Spatial2DView::new(format!("Research · Capture {index} · alarm locations"))
                .with_origin(format!("{base}/sensor/pol_ucb_alarms"))
                .into();
        let coincidence: ContainerLike =
            Spatial2DView::new(format!("Research · Capture {index} · coincidence alarms"))
                .with_origin(format!("{base}/sensor/coincidence_alarms"))
                .into();
        let bounds: ContainerLike =
            Spatial2DView::new(format!("Research · Capture {index} · sensor bounds"))
                .with_origin(format!("{base}/sensor/bounds"))
                .into();
        let spatial: ContainerLike = Horizontal::new([alarms, coincidence, bounds])
            .with_name(format!("Research · Capture {index} · alarm map"))
            .into();
        let column: ContainerLike = Vertical::new([
            rates,
            detectors,
            anchors,
            manifold,
            manifold_metrics,
            manifold_info,
            activity,
            spatial,
        ])
        .with_name(format!("Research · Capture {index}"))
        .into();
        tabs.push(column);
    }
    Blueprint::new(Tabs::new(tabs).with_name("Research analysis"))
        .with_auto_layout(false)
        .with_auto_views(false)
}

pub(crate) fn run(args: &WorkbenchArgs) -> Result<()> {
    if args.inputs.is_empty() {
        bail!("pass at least one MCAP input (optional suffix: path.mcap@falling:+185)");
    }
    let recording = if let Some(rrd_path) = &args.rrd {
        if let Some(parent) = rrd_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        Some(
            RecordingStreamBuilder::new("speckle_workbench")
                .with_blueprint(research_blueprint(args.inputs.len()))
                .save(rrd_path)
                .with_context(|| format!("opening Rerun output {}", rrd_path.display()))?,
        )
    } else {
        None
    };
    let mut captures = Vec::with_capacity(args.inputs.len());
    for (idx, raw_spec) in args.inputs.iter().enumerate() {
        let (path, edge, offset_ms) = parse_capture_spec(raw_spec, args.edge, args.offset_ms)?;
        let an_args = AnalyzeArgs {
            path,
            edge,
            offset_ms,
            calib_start_s: args.calib_start_s,
            calib_s: args.calib_s,
            rate_ratio: 2.0,
            threshold: 8.0,
            min_calib_events: 10,
            g2_dt_us: 500,
            fano_window_us: 10_000,
            refractory_us: 10_000,
            json_out: None,
            svg_dir: None,
            rrd: None,
            html: None,
        };
        let prefix = format!("captures/cap-{idx}");
        let target = recording.as_ref().map(|stream| RrdTarget {
            stream,
            prefix: prefix.as_str(),
        });
        let out = analyze_capture_into(&an_args, true, target)?;
        captures.push(CaptureDossier::from_analyze_output(out, idx));
    }

    let title = args
        .title
        .as_deref()
        .unwrap_or("EVK4 Speckle Pattern Analysis")
        .to_owned();
    write_workbench_html(&args.out, &title, "", false, captures, None)?;
    if let Some(rec) = &recording {
        rec.flush_blocking()
            .context("flushing Rerun workbench recording")?;
        if let Some(rrd_path) = &args.rrd {
            println!("wrote Rerun recording to {}", rrd_path.display());
        }
    }
    println!("wrote workbench: {}", args.out.display());
    Ok(())
}

fn parse_capture_spec(
    raw: &str,
    default_edge: TriggerEdgeChoice,
    default_offset_ms: f64,
) -> Result<(PathBuf, TriggerEdgeChoice, f64)> {
    let (path_str, edge, offset_ms) = if let Some((p, spec)) = raw.rsplit_once('@') {
        let (edge_str, off_opt) = match spec.split_once(':') {
            Some((e, o)) => (e, Some(o)),
            None => (spec, None),
        };
        let edge = match edge_str.to_ascii_lowercase().as_str() {
            "rising" => TriggerEdgeChoice::Rising,
            "falling" => TriggerEdgeChoice::Falling,
            "both" => TriggerEdgeChoice::Both,
            other => bail!("invalid trigger edge '{other}' in '{raw}' (use rising|falling|both)"),
        };
        let off = match off_opt {
            Some(o) => o
                .parse::<f64>()
                .with_context(|| format!("invalid trigger offset '{o}' in '{raw}'"))?,
            None => default_offset_ms,
        };
        (p, edge, off)
    } else {
        (raw, default_edge, default_offset_ms)
    };

    if path_str.starts_with("~/") {
        bail!("capture path '{path_str}' uses ~; pass an expanded path");
    }
    Ok((PathBuf::from(path_str), edge, offset_ms))
}

pub(crate) fn write_workbench_html(
    out_path: &Path,
    title: &str,
    subtitle: &str,
    calibrated: bool,
    captures: Vec<CaptureDossier>,
    sweep: Option<SweepDossierSection>,
) -> Result<()> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let payload = WorkbenchPayload {
        title: title.to_owned(),
        subtitle: subtitle.to_owned(),
        calibrated,
        captures,
        sweep,
    };
    let json_raw = serde_json::to_string(&payload).context("serializing workbench payload")?;
    let json_safe = json_raw.replace("</", "<\\/");
    let html = render_workbench_document(title, &json_safe);
    fs::write(out_path, html)
        .with_context(|| format!("writing HTML workbench {}", out_path.display()))?;
    Ok(())
}

fn esc_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn render_workbench_document(title: &str, json_payload: &str) -> String {
    let safe_title = esc_html(title);
    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{safe_title}</title>
<style>
:root {{
  color-scheme: light;
  --bg: #f6f7f9;
  --surface: #ffffff;
  --surface-soft: #eef2f6;
  --text: #17202a;
  --muted: #52606d;
  --line: #d7dee6;
  --accent: #1b365d;
  --accent-soft: #dce8f5;
  --teal: #0f766e;
  --amber: #b45309;
  --coral: #9a3412;
  --shadow: 0 6px 20px rgb(23 32 42 / 5%);
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Helvetica, Arial, sans-serif;
}}
@media (prefers-color-scheme: dark) {{
  :root {{
    color-scheme: dark;
    --bg: #11161c;
    --surface: #182028;
    --surface-soft: #202b35;
    --text: #e8edf2;
    --muted: #a7b3bf;
    --line: #33414e;
    --accent: #9fc2e8;
    --accent-soft: #243b53;
    --teal: #5eead4;
    --amber: #f5b971;
    --coral: #f29d7a;
    --shadow: none;
  }}
}}
*, *::before, *::after {{ box-sizing: border-box; }}
body {{
  margin: 0;
  background: var(--bg);
  color: var(--text);
  line-height: 1.45;
  font-size: 13.5px;
}}
button, select {{ font: inherit; color: inherit; }}
button:focus-visible, select:focus-visible, input:focus-visible, [tabindex]:focus-visible {{
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}}
@media (prefers-reduced-motion: reduce) {{
  *, *::before, *::after {{ transition: none !important; scroll-behavior: auto !important; }}
}}

.wb-header {{
  background: var(--surface);
  border-bottom: 1px solid var(--line);
  padding: 1rem clamp(1rem, 3vw, 2.2rem);
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: center;
  gap: 0.75rem;
}}
.eyebrow {{
  margin: 0;
  font-size: 0.7rem;
  font-weight: 700;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--muted);
}}
.wb-header h1 {{
  margin: 0.12rem 0 0;
  font-family: "Iowan Old Style", Palatino, Georgia, serif;
  font-size: clamp(1.3rem, 2.2vw, 1.75rem);
  font-weight: 600;
  line-height: 1.15;
  color: var(--accent);
}}
.badge {{
  display: inline-flex;
  align-items: center;
  padding: 0.25rem 0.65rem;
  border-radius: 999px;
  font-size: 0.74rem;
  font-weight: 600;
  border: 1px solid var(--line);
  background: var(--surface-soft);
}}
.badge.warn {{ border-color: var(--amber); color: var(--amber); }}
.badge.ok {{ border-color: var(--teal); color: var(--teal); }}

.wb-controls {{
  position: sticky;
  top: 0;
  z-index: 20;
  background: var(--surface);
  border-bottom: 1px solid var(--line);
  padding: 0.55rem clamp(1rem, 3vw, 2.2rem);
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
}}
.tablist {{ display: flex; flex-wrap: wrap; gap: 0.25rem; }}
.tab-btn {{
  border: 1px solid transparent;
  background: transparent;
  padding: 0.38rem 0.75rem;
  border-radius: 6px;
  cursor: pointer;
  font-weight: 600;
  font-size: 0.82rem;
  color: var(--muted);
}}
.tab-btn:hover {{ background: var(--surface-soft); color: var(--text); }}
.tab-btn[aria-selected="true"] {{
  background: var(--accent-soft);
  border-color: var(--accent);
  color: var(--accent);
}}
.view-bar {{
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.45rem;
  font-size: 0.8rem;
}}
.view-bar select, .action-btn {{
  padding: 0.3rem 0.6rem;
  border-radius: 6px;
  border: 1px solid var(--line);
  background: var(--surface);
  cursor: pointer;
  font-weight: 500;
}}
.action-btn:hover {{ background: var(--surface-soft); }}
.action-btn.primary {{
  background: var(--accent);
  color: #ffffff;
  border-color: var(--accent);
}}

.wb-main {{
  max-width: 1520px;
  margin: 0 auto;
  padding: 1rem clamp(1rem, 3vw, 2.2rem) 2.5rem;
  display: flex;
  flex-direction: column;
  gap: 1rem;
}}

.summary-strip {{
  background: var(--surface);
  border: 1px solid var(--line);
  border-radius: 8px;
  overflow-x: auto;
  box-shadow: var(--shadow);
}}

.grid-compare {{ display: grid; gap: 1rem; grid-template-columns: 1fr; }}
.grid-compare.two-col {{ grid-template-columns: repeat(auto-fit, minmax(600px, 1fr)); }}

.panel {{
  background: var(--surface);
  border: 1px solid var(--line);
  border-radius: 8px;
  padding: 0.85rem 1rem;
  box-shadow: var(--shadow);
}}
.panel-bar {{
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 0.5rem;
  margin-bottom: 0.6rem;
}}
.panel-bar h2 {{
  margin: 0;
  font-size: 0.92rem;
  font-weight: 700;
  color: var(--accent);
}}
.panel-meta {{
  font-size: 0.78rem;
  color: var(--muted);
  font-variant-numeric: tabular-nums;
}}

.svg-frame {{
  background: #ffffff;
  border: 1px solid var(--line);
  border-radius: 6px;
  padding: 0.25rem;
  overflow: hidden;
  cursor: zoom-in;
}}
.svg-frame svg {{ display: block; width: 100%; height: auto; }}

.scrub-toolbar {{
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  margin-bottom: 0.5rem;
  font-size: 0.78rem;
}}
.scrub-checks {{
  display: flex;
  flex-wrap: wrap;
  gap: 0.6rem;
  align-items: center;
}}
.scrub-checks label {{
  display: inline-flex;
  align-items: center;
  gap: 0.25rem;
  cursor: pointer;
  user-select: none;
}}
.swatch {{ display: inline-block; width: 9px; height: 9px; border-radius: 2px; }}

.readout-grid {{
  display: grid;
  grid-template-columns: repeat(7, minmax(0, 1fr));
  gap: 1px;
  background: var(--line);
  border: 1px solid var(--line);
  border-radius: 6px;
  overflow: hidden;
  margin-bottom: 0.5rem;
}}
.ro-cell {{
  background: var(--surface-soft);
  padding: 0.3rem 0.5rem;
  min-width: 0;
}}
.ro-k {{
  font-size: 0.67rem;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--muted);
}}
.ro-v {{
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 0.8rem;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}}
@media (max-width: 720px) {{
  .readout-grid {{ grid-template-columns: repeat(4, minmax(0, 1fr)); }}
}}

.scrub-canvas-wrap {{
  background: #ffffff;
  border: 1px solid var(--line);
  border-radius: 6px;
  padding: 4px;
}}
.scrub-canvas {{ display: block; width: 100%; height: 300px; cursor: crosshair; }}

.trig-jumps {{
  display: flex;
  flex-wrap: wrap;
  gap: 0.3rem;
  margin-top: 0.45rem;
  align-items: center;
  font-size: 0.75rem;
  color: var(--muted);
}}
.trig-btn {{
  padding: 0.15rem 0.48rem;
  border-radius: 4px;
  border: 1px solid var(--line);
  background: var(--surface-soft);
  cursor: pointer;
  font-variant-numeric: tabular-nums;
  font-size: 0.74rem;
}}
.trig-btn:hover {{ border-color: var(--amber); color: var(--amber); }}

.table-wrap {{
  overflow-x: auto;
  border: 1px solid var(--line);
  border-radius: 6px;
}}
table {{
  width: 100%;
  border-collapse: collapse;
  font-size: 0.81rem;
  font-variant-numeric: tabular-nums;
}}
th, td {{
  padding: 0.45rem 0.7rem;
  border-bottom: 1px solid var(--line);
  text-align: right;
  white-space: nowrap;
}}
tr:last-child td {{ border-bottom: none; }}
th:first-child, td:first-child {{ text-align: left; font-weight: 600; }}
th {{
  background: var(--surface-soft);
  color: var(--muted);
  font-size: 0.71rem;
  text-transform: uppercase;
  letter-spacing: 0.04em;
}}

.lightbox {{
  position: fixed;
  inset: 0;
  z-index: 100;
  background: rgb(15 23 42 / 88%);
  display: none;
  flex-direction: column;
  padding: 1rem;
}}
.lightbox.open {{ display: flex; }}
.lb-bar {{
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 0.75rem;
  color: #ffffff;
  margin-bottom: 0.6rem;
}}
.lb-controls {{ display: flex; gap: 0.35rem; align-items: center; }}
.lb-btn {{
  background: #1e293b;
  color: #ffffff;
  border: 1px solid #475569;
  border-radius: 6px;
  padding: 0.3rem 0.65rem;
  cursor: pointer;
  font-weight: 600;
}}
.lb-btn[aria-pressed="true"] {{ background: #0f766e; border-color: #2dd4bf; }}
.lb-stage {{
  flex: 1;
  overflow: auto;
  background: #ffffff;
  border-radius: 8px;
  padding: 0.75rem;
}}
.lb-inner {{ transform-origin: top left; }}
.lb-inner svg {{ display: block; width: 100%; height: auto; }}
</style>
</head>
<body>
<header class="wb-header">
  <div>
    <p class="eyebrow">What Makes Touch, Touch?</p>
    <h1 id="wb-title"></h1>
  </div>
  <div id="wb-status"></div>
</header>

<nav class="wb-controls" aria-label="Analysis views and layout">
  <div class="tablist" role="tablist" id="wb-tabs"></div>
  <div class="view-bar">
    <select id="wb-mode" aria-label="Layout mode">
      <option value="side">Side-by-side</option>
      <option value="stack">Stack all</option>
      <option value="single">Single capture</option>
    </select>
    <select id="wb-cap-a" aria-label="Capture A"></select>
    <select id="wb-cap-b" aria-label="Capture B"></select>
  </div>
</nav>

<main class="wb-main">
  <section class="summary-strip" id="wb-summary" aria-label="Active capture summary"></section>
  <section id="wb-stage" aria-live="polite"></section>
</main>

<div class="lightbox" id="wb-lightbox" role="dialog" aria-modal="true" aria-labelledby="lb-title">
  <div class="lb-bar">
    <strong id="lb-title">Figure</strong>
    <div class="lb-controls">
      <button type="button" class="lb-btn" data-zoom="1" aria-pressed="true">1×</button>
      <button type="button" class="lb-btn" data-zoom="2" aria-pressed="false">2×</button>
      <button type="button" class="lb-btn" data-zoom="3" aria-pressed="false">3×</button>
      <button type="button" class="lb-btn" data-zoom="4" aria-pressed="false">4×</button>
      <button type="button" class="lb-btn" id="lb-close">Close</button>
    </div>
  </div>
  <div class="lb-stage">
    <div class="lb-inner" id="lb-inner"></div>
  </div>
</div>

<script id="wb-data" type="application/json">{json_payload}</script>
<script>
(() => {{
  const DATA = JSON.parse(document.getElementById("wb-data").textContent);
  const CAPS = DATA.captures || [];

  document.getElementById("wb-title").textContent = DATA.title;
  const statusEl = document.getElementById("wb-status");
  const pill = document.createElement("span");
  pill.className = "badge " + (DATA.calibrated ? "ok" : "warn");
  pill.textContent = DATA.calibrated ? "Calibrated sweep" : "Uncalibrated bench";
  statusEl.appendChild(pill);

  const TABS = [
    {{ id: "timeline", label: "Timeline" }},
    {{ id: "spatial", label: "Spatial Field" }},
    {{ id: "kymograph", label: "Kymographs" }},
    {{ id: "physics", label: "Optics & Circuit" }},
    {{ id: "detectors", label: "Detectors" }},
    ...(DATA.sweep ? [{{ id: "sweep", label: "Calibration & Tolerance" }}] : []),
    {{ id: "matrix", label: "Summary Table" }}
  ];

  const state = {{
    tab: "timeline",
    mode: CAPS.length >= 2 ? "side" : "single",
    capA: 0,
    capB: CAPS.length >= 2 ? 1 : 0,
    seriesVis: {{ total: true, same: true, opp: true, psame: true, pol: true, coinc: true, trig: true }},
    zoomByCap: {{}}
  }};

  const modeSel = document.getElementById("wb-mode");
  const selA = document.getElementById("wb-cap-a");
  const selB = document.getElementById("wb-cap-b");
  CAPS.forEach((c, idx) => {{
    const opt = document.createElement("option");
    opt.value = String(idx);
    opt.textContent = c.label;
    selA.appendChild(opt);
    selB.appendChild(opt.cloneNode(true));
  }});
  modeSel.value = state.mode;
  selA.value = String(state.capA);
  selB.value = String(state.capB);
  if (CAPS.length < 2) {{
    modeSel.style.display = "none";
    selB.style.display = "none";
  }}

  const tabBar = document.getElementById("wb-tabs");
  const tabBtns = [];
  TABS.forEach((t, i) => {{
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "tab-btn";
    btn.role = "tab";
    btn.id = "tab-" + t.id;
    btn.textContent = t.label;
    btn.setAttribute("aria-selected", t.id === state.tab ? "true" : "false");
    btn.addEventListener("click", () => selectTab(t.id));
    btn.addEventListener("keydown", (ev) => {{
      if (ev.key === "ArrowRight") {{
        ev.preventDefault();
        const next = TABS[(i + 1) % TABS.length];
        selectTab(next.id);
        document.getElementById("tab-" + next.id).focus();
      }} else if (ev.key === "ArrowLeft") {{
        ev.preventDefault();
        const prev = TABS[(i - 1 + TABS.length) % TABS.length];
        selectTab(prev.id);
        document.getElementById("tab-" + prev.id).focus();
      }}
    }});
    tabBar.appendChild(btn);
    tabBtns.push(btn);
  }});

  function selectTab(id) {{
    state.tab = id;
    tabBtns.forEach((b) => b.setAttribute("aria-selected", b.id === "tab-" + id ? "true" : "false"));
    render();
  }}

  modeSel.addEventListener("change", () => {{
    state.mode = modeSel.value;
    selB.style.display = state.mode === "side" && CAPS.length >= 2 ? "" : "none";
    selA.style.display = state.mode === "stack" ? "none" : "";
    render();
  }});
  selA.addEventListener("change", () => {{ state.capA = Number(selA.value); render(); }});
  selB.addEventListener("change", () => {{ state.capB = Number(selB.value); render(); }});

  const fmt = (v, d = 2) => (v === null || v === undefined || Number.isNaN(v)) ? "—" : Number(v).toFixed(d);
  const activeCaptures = () => {{
    if (CAPS.length === 0) return [];
    if (state.mode === "single") return [CAPS[state.capA]];
    if (state.mode === "side" && CAPS.length >= 2) return [CAPS[state.capA], CAPS[state.capB]];
    return CAPS;
  }};

  const lb = document.getElementById("wb-lightbox");
  const lbInner = document.getElementById("lb-inner");
  const lbTitle = document.getElementById("lb-title");
  function openLightbox(title, svgMarkup) {{
    lbTitle.textContent = title;
    lbInner.innerHTML = svgMarkup;
    setLbZoom(1);
    lb.classList.add("open");
    document.getElementById("lb-close").focus();
  }}
  function setLbZoom(z) {{
    lbInner.style.width = (z * 100) + "%";
    lb.querySelectorAll("[data-zoom]").forEach((btn) => {{
      btn.setAttribute("aria-pressed", Number(btn.dataset.zoom) === z ? "true" : "false");
    }});
  }}
  lb.querySelectorAll("[data-zoom]").forEach((btn) => {{
    btn.addEventListener("click", () => setLbZoom(Number(btn.dataset.zoom)));
  }});
  document.getElementById("lb-close").addEventListener("click", () => lb.classList.remove("open"));
  lb.addEventListener("click", (ev) => {{ if (ev.target === lb) lb.classList.remove("open"); }});
  document.addEventListener("keydown", (ev) => {{ if (ev.key === "Escape") lb.classList.remove("open"); }});

  function makeSvgCard(label, meta, svgMarkup) {{
    const card = document.createElement("article");
    card.className = "panel";
    const bar = document.createElement("div");
    bar.className = "panel-bar";
    const h = document.createElement("h2");
    h.textContent = label;
    bar.appendChild(h);
    const right = document.createElement("div");
    right.style.display = "flex";
    right.style.alignItems = "center";
    right.style.gap = "0.5rem";
    if (meta) {{
      const m = document.createElement("span");
      m.className = "panel-meta";
      m.textContent = meta;
      right.appendChild(m);
    }}
    const zBtn = document.createElement("button");
    zBtn.type = "button";
    zBtn.className = "action-btn";
    zBtn.textContent = "Zoom";
    zBtn.addEventListener("click", () => {{ if (svgMarkup) openLightbox(label, svgMarkup); }});
    right.appendChild(zBtn);
    bar.appendChild(right);
    card.appendChild(bar);

    const frame = document.createElement("div");
    frame.className = "svg-frame";
    frame.tabIndex = 0;
    frame.setAttribute("role", "button");
    frame.setAttribute("aria-label", `Zoom ${{label}}`);
    frame.innerHTML = svgMarkup || "";
    const launch = () => {{ if (svgMarkup) openLightbox(label, svgMarkup); }};
    frame.addEventListener("click", launch);
    frame.addEventListener("keydown", (ev) => {{ if (ev.key === "Enter" || ev.key === " ") {{ ev.preventDefault(); launch(); }} }});
    card.appendChild(frame);
    return card;
  }}

  function renderSummaryStrip() {{
    const strip = document.getElementById("wb-summary");
    const shown = activeCaptures();
    if (shown.length === 0 || state.tab === "matrix") {{
      strip.style.display = "none";
      return;
    }}
    strip.style.display = "";
    strip.innerHTML = `
      <table>
        <thead>
          <tr>
            <th>Capture</th>
            <th>Stream</th>
            <th>Quiet P(same)</th>
            <th>Quiet Lv</th>
            <th>Burst P(same)</th>
            <th>Burst Lv</th>
            <th>Grain Ø</th>
            <th>POL-UCB (w=64)</th>
            <th>Coinc (w=64)</th>
          </tr>
        </thead>
        <tbody>
          ${{shown.map((c) => {{
            const grainUm = c.grain_r_half_px ? (2 * c.grain_r_half_px * 4.86).toFixed(1) + " µm" : "—";
            return `<tr>
              <td>${{c.label}}</td>
              <td>${{(c.n_events/1e6).toFixed(2)}} M · ${{c.duration_s.toFixed(2)}} s</td>
              <td>${{fmt(c.quiet_same_pol, 3)}}</td>
              <td>${{fmt(c.quiet_lv, 2)}}</td>
              <td>${{fmt(c.burst_same_pol, 3)}}</td>
              <td>${{fmt(c.burst_lv, 2)}}</td>
              <td>${{grainUm}}</td>
              <td>${{fmt(c.pol_ucb_t8_lat_ms, 2)}} ms · ${{fmt(c.pol_ucb_t8_far_hz, 2)}}/s</td>
              <td>${{fmt(c.coinc_t8_lat_ms, 2)}} ms · ${{fmt(c.coinc_t8_far_hz, 2)}}/s</td>
            </tr>`;
          }}).join("")}}
        </tbody>
      </table>`;
  }}

  function makeInteractiveTimelineCard(c) {{
    const card = document.createElement("article");
    card.className = "panel";
    const bar = document.createElement("div");
    bar.className = "panel-bar";
    bar.innerHTML = `<h2>${{c.label}}</h2><span class="panel-meta">${{(c.n_events/1e6).toFixed(2)}} M ev · ${{c.duration_s.toFixed(2)}} s · ${{c.n_triggers}} triggers</span>`;
    card.appendChild(bar);

    const tl = c.timeline;
    if (!tl || !tl.total_mevs || tl.total_mevs.length < 2) {{
      card.appendChild(makeSvgCard(c.label, "", c.svg_timeline));
      return card;
    }}

    if (!state.zoomByCap[c.id]) {{
      state.zoomByCap[c.id] = {{ lo: 0, hi: tl.total_mevs.length - 1 }};
    }}

    const toolbar = document.createElement("div");
    toolbar.className = "scrub-toolbar";
    const checks = document.createElement("div");
    checks.className = "scrub-checks";
    const seriesDefs = [
      ["total", "Total", "#1b365d"],
      ["same", "Same-pol", "#0f766e"],
      ["opp", "Chatter", "#c2410c"],
      ["psame", "P(same)", "#0f172a"],
      ["pol", "POL-UCB", "#14b8a6"],
      ["coinc", "Coinc", "#d97706"],
      ["trig", "Triggers", "#eab308"]
    ];
    seriesDefs.forEach(([key, lbl, col]) => {{
      const l = document.createElement("label");
      const inp = document.createElement("input");
      inp.type = "checkbox";
      inp.checked = state.seriesVis[key];
      inp.addEventListener("change", () => {{
        state.seriesVis[key] = inp.checked;
        draw();
      }});
      l.appendChild(inp);
      const sw = document.createElement("span");
      sw.className = "swatch";
      sw.style.background = col;
      l.appendChild(sw);
      l.appendChild(document.createTextNode(lbl));
      checks.appendChild(l);
    }});
    toolbar.appendChild(checks);

    const resetBtn = document.createElement("button");
    resetBtn.type = "button";
    resetBtn.className = "action-btn";
    resetBtn.textContent = "Reset";
    resetBtn.addEventListener("click", () => {{
      state.zoomByCap[c.id] = {{ lo: 0, hi: tl.total_mevs.length - 1 }};
      draw();
    }});
    toolbar.appendChild(resetBtn);
    card.appendChild(toolbar);

    const roGrid = document.createElement("div");
    roGrid.className = "readout-grid";
    const roSpecs = [
      ["Time", "t"],
      ["Total", "tot"],
      ["Same-pol", "same"],
      ["Chatter", "opp"],
      ["P(same)", "ps"],
      ["POL-UCB", "pol"],
      ["Coinc", "coinc"]
    ];
    const roVals = {{}};
    roSpecs.forEach(([k, id]) => {{
      const cell = document.createElement("div");
      cell.className = "ro-cell";
      cell.innerHTML = `<div class="ro-k">${{k}}</div><div class="ro-v">—</div>`;
      roVals[id] = cell.querySelector(".ro-v");
      roGrid.appendChild(cell);
    }});
    card.appendChild(roGrid);

    const wrap = document.createElement("div");
    wrap.className = "scrub-canvas-wrap";
    const canvas = document.createElement("canvas");
    canvas.className = "scrub-canvas";
    wrap.appendChild(canvas);
    card.appendChild(wrap);

    if (tl.triggers_s && tl.triggers_s.length > 0) {{
      const jumps = document.createElement("div");
      jumps.className = "trig-jumps";
      jumps.appendChild(document.createTextNode("Triggers: "));
      tl.triggers_s.slice(0, 14).forEach((ts, ti) => {{
        const jb = document.createElement("button");
        jb.type = "button";
        jb.className = "trig-btn";
        jb.textContent = `#${{ti + 1}} (${{ts.toFixed(2)}}s)`;
        jb.addEventListener("click", () => {{
          const cBin = Math.round((ts * 1000) / tl.bin_ms);
          const half = Math.round(250 / tl.bin_ms);
          state.zoomByCap[c.id] = {{
            lo: Math.max(0, cBin - half),
            hi: Math.min(tl.total_mevs.length - 1, cBin + half)
          }};
          draw();
        }});
        jumps.appendChild(jb);
      }});
      card.appendChild(jumps);
    }}

    let hoverBin = null;
    let dragStartX = null;
    let dragCurX = null;

    function setReadout(bi) {{
      if (bi === null) {{
        Object.values(roVals).forEach((el) => el.textContent = "—");
        return;
      }}
      roVals.t.textContent = ((bi * tl.bin_ms) / 1000).toFixed(3) + " s";
      roVals.tot.textContent = tl.total_mevs[bi].toFixed(2) + " M/s";
      roVals.same.textContent = tl.same_mevs[bi].toFixed(2) + " M/s";
      roVals.opp.textContent = tl.opp_mevs[bi].toFixed(2) + " M/s";
      roVals.ps.textContent = tl.p_same[bi].toFixed(3);
      roVals.pol.textContent = String(tl.pol_alarms[bi]);
      roVals.coinc.textContent = String(tl.coinc_alarms[bi]);
    }}

    function draw() {{
      const dpr = window.devicePixelRatio || 1;
      const rect = canvas.getBoundingClientRect();
      const cw = Math.max(320, Math.round(rect.width));
      const ch = Math.max(250, Math.round(rect.height));
      if (canvas.width !== cw * dpr || canvas.height !== ch * dpr) {{
        canvas.width = cw * dpr;
        canvas.height = ch * dpr;
      }}
      const ctx = canvas.getContext("2d");
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, cw, ch);

      const padL = 50, padR = 12, padT = 12, padB = 24, gap = 20;
      const plotW = cw - padL - padR;
      const topH = Math.round((ch - padT - padB - gap) * 0.56);
      const botY = padT + topH + gap;
      const botH = ch - botY - padB;

      const z = state.zoomByCap[c.id];
      const lo = Math.max(0, Math.min(z.lo, tl.total_mevs.length - 2));
      const hi = Math.max(lo + 1, Math.min(z.hi, tl.total_mevs.length - 1));
      const span = hi - lo;
      const xOf = (bi) => padL + ((bi - lo) / span) * plotW;

      ctx.fillStyle = "#f8fafc";
      ctx.fillRect(padL, padT, plotW, topH);
      ctx.fillRect(padL, botY, plotW, botH);
      ctx.strokeStyle = "#cbd5e1";
      ctx.lineWidth = 1;
      ctx.strokeRect(padL, padT, plotW, topH);
      ctx.strokeRect(padL, botY, plotW, botH);

      let maxMevs = 0.5, maxPol = 1, maxCoinc = 1;
      for (let i = lo; i <= hi; i++) {{
        if (tl.total_mevs[i] > maxMevs) maxMevs = tl.total_mevs[i];
        if (tl.pol_alarms[i] > maxPol) maxPol = tl.pol_alarms[i];
        if (tl.coinc_alarms[i] > maxCoinc) maxCoinc = tl.coinc_alarms[i];
      }}
      maxMevs *= 1.1;
      const yTop = (v) => padT + topH - 4 - (v / maxMevs) * (topH - 12);
      const yBot = (v) => botY + botH - 4 - Math.max(0, Math.min(1, v)) * (botH - 12);

      ctx.font = "10px -apple-system, sans-serif";
      ctx.fillStyle = "#475569";
      ctx.textAlign = "right";
      for (let k = 0; k <= 3; k++) {{
        const val = (maxMevs * k) / 3;
        const y = yTop(val);
        ctx.strokeStyle = "#e2e8f0";
        ctx.beginPath(); ctx.moveTo(padL, y); ctx.lineTo(padL + plotW, y); ctx.stroke();
        ctx.fillText(val.toFixed(1), padL - 6, y + 3);
      }}
      [0, 0.5, 1.0].forEach((val) => {{
        const y = yBot(val);
        ctx.strokeStyle = val === 0.5 ? "#94a3b8" : "#e2e8f0";
        ctx.setLineDash(val === 0.5 ? [4, 4] : []);
        ctx.beginPath(); ctx.moveTo(padL, y); ctx.lineTo(padL + plotW, y); ctx.stroke();
        ctx.setLineDash([]);
        ctx.fillText(val.toFixed(1), padL - 6, y + 3);
      }});

      ctx.textAlign = "left";
      ctx.fillStyle = "#0f172a";
      ctx.font = "600 10px -apple-system, sans-serif";
      ctx.fillText("Rate (Mev/s)", padL + 6, padT + 12);
      ctx.fillText("P(same_pol) & alarms", padL + 6, botY + 12);

      if (state.seriesVis.trig && tl.triggers_s) {{
        ctx.strokeStyle = "#d97706";
        ctx.lineWidth = 1.2;
        ctx.setLineDash([4, 3]);
        tl.triggers_s.forEach((ts) => {{
          const bi = (ts * 1000) / tl.bin_ms;
          if (bi >= lo && bi <= hi) {{
            const x = xOf(bi);
            ctx.beginPath();
            ctx.moveTo(x, padT); ctx.lineTo(x, padT + topH);
            ctx.moveTo(x, botY); ctx.lineTo(x, botY + botH);
            ctx.stroke();
          }}
        }});
        ctx.setLineDash([]);
      }}

      const drawLine = (arr, yFn, color, width, dash, fillAlpha) => {{
        ctx.beginPath();
        for (let i = lo; i <= hi; i++) {{
          const x = xOf(i), y = yFn(arr[i]);
          if (i === lo) ctx.moveTo(x, y); else ctx.lineTo(x, y);
        }}
        if (fillAlpha) {{
          ctx.lineTo(xOf(hi), yFn(0));
          ctx.lineTo(xOf(lo), yFn(0));
          ctx.closePath();
          ctx.fillStyle = color;
          ctx.globalAlpha = fillAlpha;
          ctx.fill();
          ctx.globalAlpha = 1;
        }} else {{
          ctx.strokeStyle = color;
          ctx.lineWidth = width;
          ctx.setLineDash(dash || []);
          ctx.stroke();
          ctx.setLineDash([]);
        }}
      }};

      if (state.seriesVis.total) {{
        drawLine(tl.total_mevs, yTop, "#1b365d", 1.1, null, 0.12);
        drawLine(tl.total_mevs, yTop, "#1b365d", 1.1, null, 0);
      }}
      if (state.seriesVis.opp) drawLine(tl.opp_mevs, yTop, "#c2410c", 1.3, [4, 2], 0);
      if (state.seriesVis.same) drawLine(tl.same_mevs, yTop, "#0f766e", 2.0, null, 0);
      if (state.seriesVis.pol) drawLine(tl.pol_alarms, (v) => yBot(0.92 * Math.sqrt(v / maxPol)), "#14b8a6", 1.2, null, 0.25);
      if (state.seriesVis.coinc) drawLine(tl.coinc_alarms, (v) => yBot(0.92 * Math.sqrt(v / maxCoinc)), "#d97706", 1.4, null, 0);
      if (state.seriesVis.psame) drawLine(tl.p_same, yBot, "#0f172a", 1.9, null, 0);

      ctx.fillStyle = "#475569";
      ctx.font = "10px -apple-system, sans-serif";
      ctx.textAlign = "center";
      for (let k = 0; k <= 6; k++) {{
        const bi = lo + (span * k) / 6;
        ctx.fillText(((bi * tl.bin_ms) / 1000).toFixed(2) + "s", xOf(bi), ch - 6);
      }}

      if (dragStartX !== null && dragCurX !== null) {{
        const x1 = Math.max(padL, Math.min(dragStartX, dragCurX));
        const x2 = Math.min(padL + plotW, Math.max(dragStartX, dragCurX));
        ctx.fillStyle = "rgba(15, 118, 110, 0.16)";
        ctx.fillRect(x1, padT, x2 - x1, botY + botH - padT);
        ctx.strokeStyle = "#0f766e";
        ctx.lineWidth = 1;
        ctx.strokeRect(x1, padT, x2 - x1, botY + botH - padT);
      }}

      if (hoverBin !== null && hoverBin >= lo && hoverBin <= hi) {{
        const x = xOf(hoverBin);
        ctx.strokeStyle = "#0f172a";
        ctx.lineWidth = 1;
        ctx.beginPath();
        ctx.moveTo(x, padT); ctx.lineTo(x, botY + botH);
        ctx.stroke();
        setReadout(hoverBin);
      }}
    }}

    const xToBin = (clientX) => {{
      const rect = canvas.getBoundingClientRect();
      const padL = 50, padR = 12;
      const plotW = Math.max(1, rect.width - padL - padR);
      const frac = Math.max(0, Math.min(1, (clientX - rect.left - padL) / plotW));
      const z = state.zoomByCap[c.id];
      return Math.round(z.lo + frac * (z.hi - z.lo));
    }};

    canvas.addEventListener("mousemove", (ev) => {{
      const rect = canvas.getBoundingClientRect();
      hoverBin = xToBin(ev.clientX);
      if (dragStartX !== null) dragCurX = ev.clientX - rect.left;
      draw();
    }});
    canvas.addEventListener("mouseleave", () => {{
      hoverBin = null;
      setReadout(null);
      if (dragStartX === null) draw();
    }});
    canvas.addEventListener("mousedown", (ev) => {{
      const rect = canvas.getBoundingClientRect();
      dragStartX = ev.clientX - rect.left;
      dragCurX = dragStartX;
    }});
    window.addEventListener("mouseup", (ev) => {{
      if (dragStartX === null) return;
      const rect = canvas.getBoundingClientRect();
      const endX = ev.clientX - rect.left;
      if (Math.abs(endX - dragStartX) > 12) {{
        const b1 = xToBin(rect.left + Math.min(dragStartX, endX));
        const b2 = xToBin(rect.left + Math.max(dragStartX, endX));
        if (b2 > b1 + 2) state.zoomByCap[c.id] = {{ lo: b1, hi: b2 }};
      }}
      dragStartX = null;
      dragCurX = null;
      draw();
    }});
    canvas.addEventListener("dblclick", () => {{
      state.zoomByCap[c.id] = {{ lo: 0, hi: tl.total_mevs.length - 1 }};
      draw();
    }});

    requestAnimationFrame(draw);
    window.addEventListener("resize", draw);
    return card;
  }}

  function renderMatrix(stage) {{
    const card = document.createElement("article");
    card.className = "panel";
    const bar = document.createElement("div");
    bar.className = "panel-bar";
    bar.innerHTML = `<h2>Capture Metrics</h2>`;
    const actions = document.createElement("div");
    actions.style.display = "flex";
    actions.style.gap = "0.45rem";

    const copyBtn = document.createElement("button");
    copyBtn.type = "button";
    copyBtn.className = "action-btn";
    copyBtn.textContent = "Copy Markdown";
    copyBtn.addEventListener("click", () => {{
      const cols = ["Capture","Events","Dur(s)","Quiet P(same)","Quiet Lv","Burst P(same)","Burst Lv","r_half(px)","g2_same(1px)","g2_opp(1px)","POL-UCB lat(ms)","POL-UCB FAR(/s)","Coinc lat(ms)","Coinc FAR(/s)"];
      const rows = CAPS.map((c) => [
        c.label, (c.n_events/1e6).toFixed(2)+"M", c.duration_s.toFixed(2),
        fmt(c.quiet_same_pol,3), fmt(c.quiet_lv,3), fmt(c.burst_same_pol,3), fmt(c.burst_lv,3),
        fmt(c.grain_r_half_px,2), fmt(c.g2_same_1px,2), fmt(c.g2_opp_1px,2),
        fmt(c.pol_ucb_t8_lat_ms,2), fmt(c.pol_ucb_t8_far_hz,2), fmt(c.coinc_t8_lat_ms,2), fmt(c.coinc_t8_far_hz,2)
      ]);
      const md = "| " + cols.join(" | ") + " |\n|" + cols.map(() => "---").join("|") + "|\n" + rows.map((r) => "| " + r.join(" | ") + " |").join("\n");
      navigator.clipboard.writeText(md).then(() => {{
        copyBtn.textContent = "Copied";
        setTimeout(() => copyBtn.textContent = "Copy Markdown", 1400);
      }});
    }});

    const dlBtn = document.createElement("button");
    dlBtn.type = "button";
    dlBtn.className = "action-btn primary";
    dlBtn.textContent = "Export JSON";
    dlBtn.addEventListener("click", () => {{
      const compact = {{
        title: DATA.title,
        calibrated: DATA.calibrated,
        captures: CAPS.map(({{ svg_timeline, svg_spatial, svg_kymograph, svg_g2, svg_circuit_disp, svg_cusum_sweep, timeline, ...rest }}) => rest),
        sweep: DATA.sweep ? DATA.sweep.report : null
      }};
      const blob = new Blob([JSON.stringify(compact, null, 2)], {{ type: "application/json" }});
      const a = document.createElement("a");
      a.href = URL.createObjectURL(blob);
      a.download = "speckle-metrics.json";
      a.click();
    }});

    actions.appendChild(copyBtn);
    actions.appendChild(dlBtn);
    bar.appendChild(actions);
    card.appendChild(bar);

    const wrap = document.createElement("div");
    wrap.className = "table-wrap";
    wrap.innerHTML = `
      <table>
        <thead>
          <tr>
            <th>Capture</th><th>Events</th><th>Dur (s)</th><th>Centroid</th>
            <th>Quiet P(same)</th><th>Quiet Lv</th><th>Burst P(same)</th><th>Burst Lv</th>
            <th>r_half (px)</th><th>g2_same</th><th>g2_opp</th>
            <th>Plain FAR</th><th>POL-UCB lat</th><th>POL-UCB FAR</th><th>Coinc lat</th><th>Coinc FAR</th>
          </tr>
        </thead>
        <tbody>
          ${{CAPS.map((c) => `
            <tr>
              <td>${{c.label}}</td>
              <td>${{(c.n_events/1e6).toFixed(2)}}M</td>
              <td>${{c.duration_s.toFixed(2)}}</td>
              <td>(${{c.centroid_x}}, ${{c.centroid_y}})</td>
              <td>${{fmt(c.quiet_same_pol,3)}}</td>
              <td>${{fmt(c.quiet_lv,3)}}</td>
              <td>${{fmt(c.burst_same_pol,3)}}</td>
              <td>${{fmt(c.burst_lv,3)}}</td>
              <td>${{fmt(c.grain_r_half_px,2)}}</td>
              <td>${{fmt(c.g2_same_1px,2)}}</td>
              <td>${{fmt(c.g2_opp_1px,2)}}</td>
              <td>${{fmt(c.plain_t8_far_hz,1)}}/s</td>
              <td>${{fmt(c.pol_ucb_t8_lat_ms,2)}} ms</td>
              <td>${{fmt(c.pol_ucb_t8_far_hz,2)}}/s</td>
              <td>${{fmt(c.coinc_t8_lat_ms,2)}} ms</td>
              <td>${{fmt(c.coinc_t8_far_hz,2)}}/s</td>
            </tr>`).join("")}}
        </tbody>
      </table>`;
    card.appendChild(wrap);
    stage.appendChild(card);
  }}

  function render() {{
    renderSummaryStrip();
    const stage = document.getElementById("wb-stage");
    stage.innerHTML = "";
    const shown = activeCaptures();
    const twoCol = state.mode === "side" && shown.length === 2;

    if (state.tab === "matrix") {{
      renderMatrix(stage);
      return;
    }}

    if (state.tab === "sweep" && DATA.sweep) {{
      const g = document.createElement("div");
      g.className = "grid-compare";
      g.appendChild(makeSvgCard("Survival Boundary", DATA.sweep.fixed_contrast_threshold || "", DATA.sweep.svg_tolerance));
      g.appendChild(makeSvgCard("Transfer & Embodiment", "", DATA.sweep.svg_transfer));
      g.appendChild(makeSvgCard("Optical Sensitivity", "", DATA.sweep.svg_poc));
      stage.appendChild(g);
      return;
    }}

    const grid = document.createElement("div");
    grid.className = "grid-compare" + (twoCol ? " two-col" : "");

    shown.forEach((c) => {{
      if (state.tab === "timeline") {{
        grid.appendChild(makeInteractiveTimelineCard(c));
      }} else if (state.tab === "spatial") {{
        grid.appendChild(makeSvgCard(c.label, `(${{c.centroid_x}}, ${{c.centroid_y}})`, c.svg_spatial));
      }} else if (state.tab === "kymograph") {{
        grid.appendChild(makeSvgCard(c.label, "", c.svg_kymograph));
      }} else if (state.tab === "physics") {{
        grid.appendChild(makeSvgCard(c.label, `r_half = ${{fmt(c.grain_r_half_px,2)}} px`, c.svg_g2));
        grid.appendChild(makeSvgCard(c.label, "", c.svg_circuit_disp));
      }} else if (state.tab === "detectors") {{
        grid.appendChild(makeSvgCard(c.label, `POL-UCB: ${{fmt(c.pol_ucb_t8_lat_ms,2)}} ms · ${{fmt(c.pol_ucb_t8_far_hz,2)}}/s`, c.svg_cusum_sweep));
      }}
    }});
    stage.appendChild(grid);
  }}

  render();
}})();
</script>
</body>
</html>"##
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_workbench_html_embeds_escaped_payload_and_self_contained_document() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let out = dir.path().join("workbench.html");
        let title = "Unit <Workbench> & \"Probe\"";
        let label = "unit-pressure </script><script>alert(1)</script>";
        let cap = CaptureDossier {
            id: "cap-0".to_owned(),
            label: label.to_owned(),
            file: "unit-pressure.mcap".to_owned(),
            n_events: 100_000,
            duration_s: 2.0,
            width: 320,
            height: 240,
            centroid_x: 160,
            centroid_y: 120,
            n_triggers: 2,
            trigger_spec: "Rising +0.0ms".to_owned(),
            quiet_rate_med_hz: 1.5,
            quiet_same_pol: 0.12,
            quiet_lv: 1.25,
            burst_rate_med_hz: Some(35.0),
            burst_same_pol: Some(0.58),
            burst_lv: Some(0.60),
            mains_50hz_snr: 2.0,
            mains_100hz_snr: 3.0,
            grain_r_half_px: Some(1.42),
            g2_same_1px: Some(2.6),
            g2_opp_1px: Some(0.16),
            pol_ucb_t8_lat_ms: Some(2.4),
            pol_ucb_t8_far_hz: Some(0.0),
            pol_ucb_t8_wall_ms: Some(90.0),
            coinc_t8_lat_ms: Some(0.95),
            coinc_t8_far_hz: Some(0.0),
            plain_t8_far_hz: Some(210.0),
            timeline: None,
            svg_timeline: "<svg></svg>".to_owned(),
            svg_spatial: "<svg></svg>".to_owned(),
            svg_kymograph: "<svg></svg>".to_owned(),
            svg_g2: "<svg></svg>".to_owned(),
            svg_circuit_disp: "<svg></svg>".to_owned(),
            svg_cusum_sweep: "<svg></svg>".to_owned(),
        };
        write_workbench_html(&out, title, "subtitle", true, vec![cap], None)?;
        let body = fs::read_to_string(&out)?;
        assert!(body.starts_with("<!DOCTYPE html>\n<html lang=\"en\">"));
        assert!(body.trim_end().ends_with("</html>"));
        assert!(body.contains("<meta charset=\"utf-8\">"));
        assert!(body.contains("<title>Unit &lt;Workbench&gt; &amp; &quot;Probe&quot;</title>"));
        assert!(!body.contains("<title>Unit <Workbench>"));
        assert!(!body.contains("<link"));
        assert!(!body.contains(" src="));
        assert!(!body.contains("http://"));
        assert!(!body.contains("https://"));
        assert_eq!(body.matches("</script>").count(), 2);
        let marker = "<script id=\"wb-data\" type=\"application/json\">";
        let payload_start = body.find(marker).expect("workbench data script") + marker.len();
        let payload_end = payload_start
            + body[payload_start..]
                .find("</script>")
                .expect("workbench data script end");
        let payload_text = &body[payload_start..payload_end];
        assert!(!payload_text.contains("</script>"));
        assert!(payload_text.contains("<\\/script>"));
        let payload: serde_json::Value = serde_json::from_str(payload_text)?;
        assert_eq!(payload["title"], title);
        assert_eq!(payload["subtitle"], "subtitle");
        assert_eq!(payload["calibrated"], true);
        assert_eq!(payload["captures"][0]["id"], "cap-0");
        assert_eq!(payload["captures"][0]["label"], label);
        assert_eq!(payload["captures"][0]["file"], "unit-pressure.mcap");
        assert_eq!(payload["captures"][0]["n_events"], 100_000);
        assert_eq!(payload["captures"][0]["svg_g2"], "<svg></svg>");
        assert!(payload["sweep"].is_null());
        assert!(body.contains("JSON.parse(document.getElementById(\"wb-data\").textContent)"));
        assert!(body.contains("const CAPS = DATA.captures || [];"));
        assert!(body.contains("<section id=\"wb-stage\" aria-live=\"polite\"></section>"));
        drop(dir);
        Ok(())
    }
}
