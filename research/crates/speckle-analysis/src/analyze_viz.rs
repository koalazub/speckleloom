use anyhow::{Context, Result};
use evs_dsp::point_process::{
    CusumAlarm, DispersionScale, PixelProcessSummary, SpatialCoincidenceResult,
};
use evs_schema::{EventCd, SensorGeometry};
use rerun::{
    Boxes2D, Color, Image, Mesh3D, Points2D, Position2D, RecordingStream, RecordingStreamBuilder,
    Scalars, TextLog, TimeCell,
};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

pub struct CusumSweepPoint {
    pub tile_px: u16,
    pub support_w_px: usize,
    pub med_latency_ms: f64,
    pub quiet_far_hz: f64,
    pub wall_s: f64,
}

pub struct SvgBundleInput<'a> {
    pub title: &'a str,
    pub quiet_sum: &'a PixelProcessSummary,
    pub burst_sum: Option<&'a PixelProcessSummary>,
    pub quiet_g2: &'a SpatialCoincidenceResult,
    pub burst_g2: Option<&'a SpatialCoincidenceResult>,
    pub disp_10ms: &'a [DispersionScale],
    pub plain_sweep: &'a [CusumSweepPoint],
    pub quasi_sweep: &'a [CusumSweepPoint],
    pub pol_ucb_sweep: &'a [CusumSweepPoint],
    pub best_coinc_lat_ms: Option<f64>,
    pub best_coinc_far_hz: Option<f64>,
}

const BG: &str = "#FFFFFF";
const PANEL_BG: &str = "#F8FAFC";
const GRID: &str = "#CBD5E1";
const TEXT: &str = "#0F172A";
const MUTED: &str = "#475569";
const NAVY: &str = "#1B365D";
const TEAL: &str = "#0F766E";
const CORAL: &str = "#C2410C";
const AMBER: &str = "#D97706";

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn write_analysis_svgs(out_dir: &Path, input: &SvgBundleInput<'_>) -> Result<()> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("creating SVG directory {}", out_dir.display()))?;
    fs::write(out_dir.join("speckle-g2.svg"), render_g2_svg(input))
        .context("writing speckle-g2.svg")?;
    fs::write(
        out_dir.join("cusum-support-sweep.svg"),
        render_sweep_svg(input),
    )
    .context("writing cusum-support-sweep.svg")?;
    fs::write(
        out_dir.join("circuit-and-dispersion.svg"),
        render_circuit_dispersion_svg(input),
    )
    .context("writing circuit-and-dispersion.svg")?;
    Ok(())
}

pub(crate) fn render_g2_svg(input: &SvgBundleInput<'_>) -> String {
    let w = 920.0f64;
    let h = 420.0f64;
    let mut s = String::with_capacity(16_384);
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif">"#
    );
    let _ = writeln!(s, r#"<rect width="{w}" height="{h}" fill="{BG}"/>"#);
    let _ = writeln!(
        s,
        r#"<text x="24" y="30" font-size="14.5" font-weight="700" fill="{NAVY}">Spatial Coincidence g^(2)(r; Δt = {} µs)</text>"#,
        input.quiet_g2.dt_us
    );
    let _ = writeln!(
        s,
        r#"<text x="24" y="48" font-size="11" fill="{MUTED}">{} · marginal-rate normalised (1.0 = independent pixels)</text>"#,
        esc(input.title)
    );

    let panels: [(&str, Option<&SpatialCoincidenceResult>, f64); 2] = [
        ("A. Quiet / Calibration Window", Some(input.quiet_g2), 56.0),
        ("B. Active Burst Window (100 ms)", input.burst_g2, 492.0),
    ];

    let pw = 392.0f64;
    let ph = 278.0f64;
    let py0 = 78.0f64;

    let mut y_max = 3.0f64;
    for res in [Some(input.quiet_g2), input.burst_g2].into_iter().flatten() {
        for b in &res.bins {
            for v in [b.g2_same_pol, b.g2_opp_pol, b.g2_total] {
                if v.is_finite() && v > y_max {
                    y_max = v;
                }
            }
        }
    }
    y_max = (y_max * 1.12).ceil();

    for (label, opt_res, px0) in panels {
        let _ = writeln!(
            s,
            r#"<rect x="{px0}" y="{py0}" width="{pw}" height="{ph}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
        );
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{}" font-size="12.5" font-weight="600" fill="{TEXT}">{}</text>"#,
            px0,
            py0 - 8.0,
            esc(label)
        );

        let Some(res) = opt_res else {
            let _ = writeln!(
                s,
                r#"<text x="{}" y="{}" text-anchor="middle" font-size="12" fill="{MUTED}">No burst anchor available</text>"#,
                px0 + pw * 0.5,
                py0 + ph * 0.5
            );
            continue;
        };

        let x_map = |r: f64| -> f64 {
            let lmin = 1.0f64.ln();
            let lmax = 24.0f64.ln();
            let frac = ((r.max(1.0).ln() - lmin) / (lmax - lmin)).clamp(0.0, 1.0);
            px0 + 18.0 + frac * (pw - 32.0)
        };
        let y_map = |v: f64| -> f64 {
            let frac = (v / y_max).clamp(0.0, 1.0);
            py0 + ph - 14.0 - frac * (ph - 28.0)
        };

        let n_ticks = 5usize;
        for ti in 0..=n_ticks {
            let val = y_max * (ti as f64) / (n_ticks as f64);
            let y = y_map(val);
            let _ = writeln!(
                s,
                r#"<line x1="{px0}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
                px0 + pw
            );
            let _ = writeln!(
                s,
                r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{val:.1}</text>"#,
                px0 - 6.0,
                y + 3.5
            );
        }

        let y1 = y_map(1.0);
        let _ = writeln!(
            s,
            r#"<line x1="{px0}" y1="{y1:.1}" x2="{}" y2="{y1:.1}" stroke="{MUTED}" stroke-width="1.2" stroke-dasharray="5,4"/>"#,
            px0 + pw
        );

        for &rt in &[1.0, 2.0, 3.0, 6.0, 12.0, 24.0] {
            let x = x_map(rt);
            let _ = writeln!(
                s,
                r#"<line x1="{x:.1}" y1="{py0}" x2="{x:.1}" y2="{}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
                py0 + ph
            );
            let _ = writeln!(
                s,
                r#"<text x="{x:.1}" y="{}" text-anchor="middle" font-size="10" fill="{MUTED}">{rt:.0}</text>"#,
                py0 + ph + 15.0
            );
        }
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{}" text-anchor="middle" font-size="11" fill="{TEXT}">Spatial lag r (px, log scale; 1 px = 4.86 µm)</text>"#,
            px0 + pw * 0.5,
            py0 + ph + 34.0
        );

        if let Some(rh) = res.half_excess_radius_px {
            let xr = x_map(rh);
            let _ = writeln!(
                s,
                r#"<line x1="{xr:.1}" y1="{py0}" x2="{xr:.1}" y2="{}" stroke="{AMBER}" stroke-width="1.4" stroke-dasharray="4,3"/>"#,
                py0 + ph
            );
            let _ = writeln!(
                s,
                r#"<text x="{:.1}" y="{:.1}" font-size="10.5" font-weight="600" fill="{AMBER}">r_half = {rh:.2} px</text>"#,
                xr + 5.0,
                py0 + 18.0
            );
        }

        draw_polyline(
            &mut s,
            res.bins
                .iter()
                .filter(|b| b.g2_total.is_finite())
                .map(|b| (x_map(b.radius_px), y_map(b.g2_total))),
            NAVY,
            1.4,
            Some("2,2"),
            None,
        );
        draw_polyline(
            &mut s,
            res.bins
                .iter()
                .filter(|b| b.g2_opp_pol.is_finite())
                .map(|b| (x_map(b.radius_px), y_map(b.g2_opp_pol))),
            CORAL,
            2.1,
            Some("6,3"),
            Some("square"),
        );
        draw_polyline(
            &mut s,
            res.bins
                .iter()
                .filter(|b| b.g2_same_pol.is_finite())
                .map(|b| (x_map(b.radius_px), y_map(b.g2_same_pol))),
            TEAL,
            2.4,
            None,
            Some("circle"),
        );
    }

    let ly = 406.0;
    let _ = writeln!(
        s,
        r#"<line x1="60" y1="{ly}" x2="84" y2="{ly}" stroke="{TEAL}" stroke-width="2.5"/><text x="90" y="{}" font-size="11" fill="{TEXT}">g2_same_pol (within grain)</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="275" y1="{ly}" x2="299" y2="{ly}" stroke="{CORAL}" stroke-width="2.2" stroke-dasharray="6,3"/><text x="305" y="{}" font-size="11" fill="{TEXT}">g2_opp_pol (anti-bunch / dipole)</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="520" y1="{ly}" x2="544" y2="{ly}" stroke="{NAVY}" stroke-width="1.6" stroke-dasharray="2,2"/><text x="550" y="{}" font-size="11" fill="{TEXT}">g2_total</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="628" y1="{ly}" x2="652" y2="{ly}" stroke="{MUTED}" stroke-width="1.2" stroke-dasharray="5,4"/><text x="658" y="{}" font-size="11" fill="{MUTED}">1.0 independent Poisson</text>"#,
        ly + 4.0
    );
    let _ = writeln!(s, "</svg>");
    s
}

pub(crate) fn render_sweep_svg(input: &SvgBundleInput<'_>) -> String {
    let w = 920.0f64;
    let h = 420.0f64;
    let mut s = String::with_capacity(16_384);
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif">"#
    );
    let _ = writeln!(s, r#"<rect width="{w}" height="{h}" fill="{BG}"/>"#);
    let _ = writeln!(
        s,
        r#"<text x="24" y="30" font-size="14.5" font-weight="700" fill="{NAVY}">Detector Scaling Across Spatial Support w</text>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="24" y="48" font-size="11" fill="{MUTED}">{} · Plain Poisson vs. Quasi-Fano vs. POL-UCB (w = 1–4096 px²)</text>"#,
        esc(input.title)
    );

    let pw = 382.0f64;
    let ph = 272.0f64;
    let py0 = 80.0f64;

    let x_map_panel = |px0: f64, w_px: usize| -> f64 {
        let l = (w_px.max(1) as f64).log2();
        let frac = (l / 12.0).clamp(0.0, 1.0);
        px0 + 18.0 + frac * (pw - 32.0)
    };

    let px_a = 68.0f64;
    let _ = writeln!(
        s,
        r#"<rect x="{px_a}" y="{py0}" width="{pw}" height="{ph}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="{px_a}" y="{}" font-size="12.5" font-weight="600" fill="{TEXT}">A. Quiet False-Alarm Rate (alarms/s, log scale)</text>"#,
        py0 - 8.0
    );

    let mut max_far = 10.0f64;
    for series in [input.plain_sweep, input.quasi_sweep, input.pol_ucb_sweep] {
        for p in series {
            if p.quiet_far_hz.is_finite() && p.quiet_far_hz > max_far {
                max_far = p.quiet_far_hz;
            }
        }
    }
    let lfar_min = 0.1f64.log10();
    let lfar_max = (max_far * 1.6).log10().max(1.0);
    let y_far = |far: f64| -> f64 {
        let lv = (far.max(0.0) + 0.1).log10();
        let frac = ((lv - lfar_min) / (lfar_max - lfar_min)).clamp(0.0, 1.0);
        py0 + ph - 14.0 - frac * (ph - 28.0)
    };

    for &(tick_val, tick_lbl) in &[
        (0.0, "0"),
        (1.0, "1"),
        (10.0, "10"),
        (100.0, "100"),
        (1000.0, "1k"),
        (10000.0, "10k"),
    ] {
        if tick_val > max_far * 1.5 && tick_val > 10.0 {
            continue;
        }
        let y = y_far(tick_val);
        let _ = writeln!(
            s,
            r#"<line x1="{px_a}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            px_a + pw
        );
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{tick_lbl}</text>"#,
            px_a - 6.0,
            y + 3.5
        );
    }

    for &wp in &[1usize, 4, 16, 64, 256, 1024, 4096] {
        let x = x_map_panel(px_a, wp);
        let _ = writeln!(
            s,
            r#"<line x1="{x:.1}" y1="{py0}" x2="{x:.1}" y2="{}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            py0 + ph
        );
        let _ = writeln!(
            s,
            r#"<text x="{x:.1}" y="{}" text-anchor="middle" font-size="9.5" fill="{MUTED}">{wp}</text>"#,
            py0 + ph + 15.0
        );
    }
    let _ = writeln!(
        s,
        r#"<text x="{}" y="{}" text-anchor="middle" font-size="11" fill="{TEXT}">Spatial support w (px²)</text>"#,
        px_a + pw * 0.5,
        py0 + ph + 34.0
    );

    draw_polyline(
        &mut s,
        input
            .plain_sweep
            .iter()
            .filter(|p| p.quiet_far_hz.is_finite())
            .map(|p| (x_map_panel(px_a, p.support_w_px), y_far(p.quiet_far_hz))),
        CORAL,
        2.2,
        Some("6,3"),
        Some("square"),
    );
    draw_polyline(
        &mut s,
        input
            .quasi_sweep
            .iter()
            .filter(|p| p.quiet_far_hz.is_finite())
            .map(|p| (x_map_panel(px_a, p.support_w_px), y_far(p.quiet_far_hz))),
        AMBER,
        2.0,
        Some("3,3"),
        Some("diamond"),
    );
    draw_polyline(
        &mut s,
        input
            .pol_ucb_sweep
            .iter()
            .filter(|p| p.quiet_far_hz.is_finite())
            .map(|p| (x_map_panel(px_a, p.support_w_px), y_far(p.quiet_far_hz))),
        TEAL,
        2.6,
        None,
        Some("circle"),
    );

    let px_b = 508.0f64;
    let _ = writeln!(
        s,
        r#"<rect x="{px_b}" y="{py0}" width="{pw}" height="{ph}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="{px_b}" y="{}" font-size="12.5" font-weight="600" fill="{TEXT}">B. Median Unbinned Latency (ms, log scale)</text>"#,
        py0 - 8.0
    );

    let llat_min = 0.05f64.log10();
    let llat_max = 100.0f64.log10();
    let y_lat = |lat_ms: f64| -> f64 {
        let lv = lat_ms.max(0.05).log10();
        let frac = ((lv - llat_min) / (llat_max - llat_min)).clamp(0.0, 1.0);
        py0 + ph - 14.0 - frac * (ph - 28.0)
    };

    for &(tv, tl) in &[
        (0.1, "0.1"),
        (0.5, "0.5"),
        (1.0, "1"),
        (5.0, "5"),
        (10.0, "10"),
        (50.0, "50"),
    ] {
        let y = y_lat(tv);
        let _ = writeln!(
            s,
            r#"<line x1="{px_b}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            px_b + pw
        );
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{tl}</text>"#,
            px_b - 6.0,
            y + 3.5
        );
    }
    for &wp in &[1usize, 4, 16, 64, 256, 1024, 4096] {
        let x = x_map_panel(px_b, wp);
        let _ = writeln!(
            s,
            r#"<line x1="{x:.1}" y1="{py0}" x2="{x:.1}" y2="{}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            py0 + ph
        );
        let _ = writeln!(
            s,
            r#"<text x="{x:.1}" y="{}" text-anchor="middle" font-size="9.5" fill="{MUTED}">{wp}</text>"#,
            py0 + ph + 15.0
        );
    }
    let _ = writeln!(
        s,
        r#"<text x="{}" y="{}" text-anchor="middle" font-size="11" fill="{TEXT}">Spatial support w (px²)</text>"#,
        px_b + pw * 0.5,
        py0 + ph + 34.0
    );

    draw_polyline(
        &mut s,
        input
            .plain_sweep
            .iter()
            .filter(|p| p.med_latency_ms.is_finite())
            .map(|p| (x_map_panel(px_b, p.support_w_px), y_lat(p.med_latency_ms))),
        CORAL,
        2.2,
        Some("6,3"),
        Some("square"),
    );
    draw_polyline(
        &mut s,
        input
            .quasi_sweep
            .iter()
            .filter(|p| p.med_latency_ms.is_finite())
            .map(|p| (x_map_panel(px_b, p.support_w_px), y_lat(p.med_latency_ms))),
        AMBER,
        2.0,
        Some("3,3"),
        Some("diamond"),
    );
    draw_polyline(
        &mut s,
        input
            .pol_ucb_sweep
            .iter()
            .filter(|p| p.med_latency_ms.is_finite())
            .map(|p| (x_map_panel(px_b, p.support_w_px), y_lat(p.med_latency_ms))),
        TEAL,
        2.6,
        None,
        Some("circle"),
    );

    if let (Some(lat), Some(far)) = (input.best_coinc_lat_ms, input.best_coinc_far_hz) {
        if far.is_finite() {
            let xc_a = x_map_panel(px_a, 64);
            let yc_a = y_far(far);
            let _ = writeln!(
                s,
                r#"<polygon points="{xc_a:.1},{:.1} {:.1},{yc_a:.1} {xc_a:.1},{:.1} {:.1},{yc_a:.1}" fill="{NAVY}" stroke="{BG}" stroke-width="1"/>"#,
                yc_a - 6.0,
                xc_a + 6.0,
                yc_a + 6.0,
                xc_a - 6.0
            );
            let _ = writeln!(
                s,
                r#"<text x="{:.1}" y="{:.1}" font-size="9.5" font-weight="600" fill="{NAVY}">Coinc (w=64): {far:.1}/s</text>"#,
                xc_a + 9.0,
                yc_a - 7.0
            );
        }
        if lat.is_finite() {
            let xc = x_map_panel(px_b, 64);
            let yc = y_lat(lat);
            let _ = writeln!(
                s,
                r#"<polygon points="{xc:.1},{:.1} {:.1},{yc:.1} {xc:.1},{:.1} {:.1},{yc:.1}" fill="{NAVY}" stroke="{BG}" stroke-width="1"/>"#,
                yc - 6.0,
                xc + 6.0,
                yc + 6.0,
                xc - 6.0
            );
            let lbl_y = if yc > py0 + ph - 52.0 {
                yc - 11.0
            } else {
                yc + 16.0
            };
            let _ = writeln!(
                s,
                r#"<text x="{:.1}" y="{lbl_y:.1}" text-anchor="middle" font-size="9.5" font-weight="600" fill="{NAVY}">Coinc (w=64): {lat:.2}ms</text>"#,
                xc,
            );
        }
    }

    let ly = 406.0;
    let _ = writeln!(
        s,
        r#"<line x1="68" y1="{ly}" x2="92" y2="{ly}" stroke="{CORAL}" stroke-width="2.2" stroke-dasharray="6,3"/><text x="98" y="{}" font-size="11" fill="{TEXT}">Plain Poisson</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="224" y1="{ly}" x2="248" y2="{ly}" stroke="{AMBER}" stroke-width="2.0" stroke-dasharray="3,3"/><text x="254" y="{}" font-size="11" fill="{TEXT}">Quasi-Fano</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="362" y1="{ly}" x2="386" y2="{ly}" stroke="{TEAL}" stroke-width="2.6"/><text x="392" y="{}" font-size="11" fill="{TEXT}">POL-UCB</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<polygon points="484,{} 490,{ly} 484,{} 478,{ly}" fill="{NAVY}"/><text x="498" y="{}" font-size="11" fill="{TEXT}">Same-Pol Coincidence (w = 64)</text>"#,
        ly - 5.0,
        ly + 5.0,
        ly + 4.0
    );
    let _ = writeln!(s, "</svg>");
    s
}

pub(crate) fn render_circuit_dispersion_svg(input: &SvgBundleInput<'_>) -> String {
    let w = 920.0f64;
    let h = 420.0f64;
    let mut s = String::with_capacity(16_384);
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif">"#
    );
    let _ = writeln!(s, r#"<rect width="{w}" height="{h}" fill="{BG}"/>"#);
    let _ = writeln!(
        s,
        r#"<text x="24" y="30" font-size="14.5" font-weight="700" fill="{NAVY}">Pixel Renewal Signature &amp; Count Dispersion F(w)</text>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="24" y="48" font-size="11" fill="{MUTED}">{} · quiet vs. burst polarity transitions, Lv, and 10 ms Fano factor</text>"#,
        esc(input.title)
    );

    let pw = 382.0f64;
    let ph = 272.0f64;
    let py0 = 80.0f64;

    let px_a = 68.0f64;
    let _ = writeln!(
        s,
        r#"<rect x="{px_a}" y="{py0}" width="{pw}" height="{ph}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="{px_a}" y="{}" font-size="12.5" font-weight="600" fill="{TEXT}">A. Single-Pixel Renewal &amp; Polarity Signature</text>"#,
        py0 - 8.0
    );

    let y_max_a = 1.5f64;
    let y_a = |v: f64| -> f64 {
        let frac = (v / y_max_a).clamp(0.0, 1.0);
        py0 + ph - 14.0 - frac * (ph - 28.0)
    };
    for &tv in &[0.0, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5] {
        let y = y_a(tv);
        let _ = writeln!(
            s,
            r#"<line x1="{px_a}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            px_a + pw
        );
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{tv:.2}</text>"#,
            px_a - 6.0,
            y + 3.5
        );
    }
    let y_pois = y_a(1.0);
    let _ = writeln!(
        s,
        r#"<line x1="{px_a}" y1="{y_pois:.1}" x2="{}" y2="{y_pois:.1}" stroke="{MUTED}" stroke-width="1.2" stroke-dasharray="5,4"/>"#,
        px_a + pw
    );

    let metrics = [
        (
            "ON fraction",
            input.quiet_sum.polarity.on_fraction,
            input.burst_sum.map(|b| b.polarity.on_fraction),
        ),
        (
            "P(same_pol)",
            input.quiet_sum.polarity.same_pol_fraction,
            input.burst_sum.map(|b| b.polarity.same_pol_fraction),
        ),
        (
            "Shinomoto Lv",
            input.quiet_sum.iei.lv,
            input.burst_sum.map(|b| b.iei.lv),
        ),
    ];
    let group_w = pw / 3.0;
    let bar_w = 36.0f64;
    for (gi, (name, qv, bv)) in metrics.iter().enumerate() {
        let gx = px_a + (gi as f64 + 0.5) * group_w;
        if qv.is_finite() {
            let ytop = y_a(*qv);
            let ybot = y_a(0.0);
            let _ = writeln!(
                s,
                r#"<rect x="{:.1}" y="{ytop:.1}" width="{bar_w}" height="{:.1}" fill="{NAVY}" opacity="0.85"/>"#,
                gx - bar_w - 3.0,
                (ybot - ytop).max(1.0)
            );
            let _ = writeln!(
                s,
                r#"<text x="{:.1}" y="{:.1}" text-anchor="middle" font-size="10" font-weight="600" fill="{NAVY}">{qv:.2}</text>"#,
                gx - bar_w * 0.5 - 3.0,
                ytop - 5.0
            );
        }
        if let Some(bval) = bv
            && bval.is_finite()
        {
            let ytop = y_a(*bval);
            let ybot = y_a(0.0);
            let _ = writeln!(
                s,
                r#"<rect x="{:.1}" y="{ytop:.1}" width="{bar_w}" height="{:.1}" fill="{TEAL}" opacity="0.9"/>"#,
                gx + 3.0,
                (ybot - ytop).max(1.0)
            );
            let _ = writeln!(
                s,
                r#"<text x="{:.1}" y="{:.1}" text-anchor="middle" font-size="10" font-weight="600" fill="{TEAL}">{bval:.2}</text>"#,
                gx + bar_w * 0.5 + 3.0,
                ytop - 5.0
            );
        }
        let _ = writeln!(
            s,
            r#"<text x="{gx:.1}" y="{}" text-anchor="middle" font-size="10.5" fill="{TEXT}">{name}</text>"#,
            py0 + ph + 18.0
        );
    }

    let px_b = 508.0f64;
    let _ = writeln!(
        s,
        r#"<rect x="{px_b}" y="{py0}" width="{pw}" height="{ph}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="{px_b}" y="{}" font-size="12.5" font-weight="600" fill="{TEXT}">B. Quiet Count Dispersion F(w, 10 ms) = Var/Mean</text>"#,
        py0 - 8.0
    );

    let mut max_f = 4.0f64;
    for d in input.disp_10ms {
        for v in [d.median_fano, d.p90_fano] {
            if v.is_finite() && v > max_f {
                max_f = v;
            }
        }
    }
    let lf_min = 0.5f64.log10();
    let lf_max = (max_f * 1.4).log10();
    let y_f = |v: f64| -> f64 {
        let lv = v.max(0.5).log10();
        let frac = ((lv - lf_min) / (lf_max - lf_min)).clamp(0.0, 1.0);
        py0 + ph - 14.0 - frac * (ph - 28.0)
    };
    let x_b = |w_px: usize| -> f64 {
        let frac = ((w_px.max(1) as f64).log2() / 12.0).clamp(0.0, 1.0);
        px_b + 18.0 + frac * (pw - 32.0)
    };

    for &(tv, tl) in &[
        (1.0, "1"),
        (2.0, "2"),
        (5.0, "5"),
        (10.0, "10"),
        (50.0, "50"),
        (200.0, "200"),
        (500.0, "500"),
        (1000.0, "1k"),
    ] {
        if tv > max_f * 1.35 && tv > 2.0 {
            continue;
        }
        let y = y_f(tv);
        let _ = writeln!(
            s,
            r#"<line x1="{px_b}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            px_b + pw
        );
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{tl}</text>"#,
            px_b - 6.0,
            y + 3.5
        );
    }
    let y1f = y_f(1.0);
    let _ = writeln!(
        s,
        r#"<line x1="{px_b}" y1="{y1f:.1}" x2="{}" y2="{y1f:.1}" stroke="{MUTED}" stroke-width="1.2" stroke-dasharray="5,4"/>"#,
        px_b + pw
    );

    for &wp in &[1usize, 4, 16, 64, 256, 1024, 4096] {
        let x = x_b(wp);
        let _ = writeln!(
            s,
            r#"<line x1="{x:.1}" y1="{py0}" x2="{x:.1}" y2="{}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            py0 + ph
        );
        let _ = writeln!(
            s,
            r#"<text x="{x:.1}" y="{}" text-anchor="middle" font-size="9.5" fill="{MUTED}">{wp}</text>"#,
            py0 + ph + 15.0
        );
    }
    let _ = writeln!(
        s,
        r#"<text x="{}" y="{}" text-anchor="middle" font-size="11" fill="{TEXT}">Spatial support w (px²)</text>"#,
        px_b + pw * 0.5,
        py0 + ph + 34.0
    );

    draw_polyline(
        &mut s,
        input
            .disp_10ms
            .iter()
            .filter(|d| d.p90_fano.is_finite())
            .map(|d| (x_b(d.support_w_px), y_f(d.p90_fano))),
        CORAL,
        2.0,
        Some("5,3"),
        Some("square"),
    );
    draw_polyline(
        &mut s,
        input
            .disp_10ms
            .iter()
            .filter(|d| d.median_fano.is_finite())
            .map(|d| (x_b(d.support_w_px), y_f(d.median_fano))),
        TEAL,
        2.5,
        None,
        Some("circle"),
    );

    let ly = 406.0;
    let _ = writeln!(
        s,
        r#"<rect x="68" y="{}" width="14" height="10" fill="{NAVY}" opacity="0.85"/><text x="88" y="{}" font-size="11" fill="{TEXT}">Quiet window</text>"#,
        ly - 8.0,
        ly + 2.0
    );
    let _ = writeln!(
        s,
        r#"<rect x="190" y="{}" width="14" height="10" fill="{TEAL}" opacity="0.9"/><text x="210" y="{}" font-size="11" fill="{TEXT}">Burst window</text>"#,
        ly - 8.0,
        ly + 2.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="508" y1="{ly}" x2="532" y2="{ly}" stroke="{TEAL}" stroke-width="2.5"/><text x="538" y="{}" font-size="11" fill="{TEXT}">median F(w)</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="635" y1="{ly}" x2="659" y2="{ly}" stroke="{CORAL}" stroke-width="2.0" stroke-dasharray="5,3"/><text x="665" y="{}" font-size="11" fill="{TEXT}">p90 F(w)</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="742" y1="{ly}" x2="766" y2="{ly}" stroke="{MUTED}" stroke-width="1.2" stroke-dasharray="5,4"/><text x="772" y="{}" font-size="11" fill="{MUTED}">Poisson = 1.0</text>"#,
        ly + 4.0
    );
    let _ = writeln!(s, "</svg>");
    s
}

fn draw_polyline<I: Iterator<Item = (f64, f64)>>(
    s: &mut String,
    pts: I,
    color: &str,
    width: f64,
    dash: Option<&str>,
    marker: Option<&str>,
) {
    let collected: Vec<(f64, f64)> = pts.collect();
    if collected.is_empty() {
        return;
    }
    let mut path_pts = String::new();
    for (x, y) in &collected {
        let _ = write!(path_pts, "{x:.1},{y:.1} ");
    }
    let dash_attr = dash.map_or(String::new(), |d| format!(r#" stroke-dasharray="{d}""#));
    let _ = writeln!(
        s,
        r#"<polyline fill="none" stroke="{color}" stroke-width="{width}"{dash_attr} points="{path_pts}"/>"#
    );
    if let Some(kind) = marker {
        for (x, y) in &collected {
            match kind {
                "circle" => {
                    let _ = writeln!(
                        s,
                        r#"<circle cx="{x:.1}" cy="{y:.1}" r="3.4" fill="{color}" stroke="{BG}" stroke-width="0.9"/>"#
                    );
                }
                "square" => {
                    let _ = writeln!(
                        s,
                        r#"<rect x="{:.1}" y="{:.1}" width="6.0" height="6.0" fill="{color}" stroke="{BG}" stroke-width="0.9"/>"#,
                        x - 3.0,
                        y - 3.0
                    );
                }
                _ => {
                    let _ = writeln!(
                        s,
                        r#"<polygon points="{x:.1},{:.1} {:.1},{y:.1} {x:.1},{:.1} {:.1},{y:.1}" fill="{color}" stroke="{BG}" stroke-width="0.8"/>"#,
                        y - 4.0,
                        x + 4.0,
                        y + 4.0,
                        x - 4.0
                    );
                }
            }
        }
    }
}

fn rrd_entity(prefix: &str, suffix: &str) -> String {
    if prefix.is_empty() {
        suffix.to_owned()
    } else {
        format!("{prefix}/{suffix}")
    }
}

const MANIFOLD_COLUMNS: usize = 32;
const MANIFOLD_SIGMA: f32 = 1.1;
const MANIFOLD_HEIGHT_SCALE: f32 = 90.0;
const MANIFOLD_MAX_HEIGHT: f32 = 400.0;

struct ManifoldFrame {
    positions: Vec<[f32; 3]>,
    colors: Vec<Color>,
    triangles: Vec<[u32; 3]>,
    peak_au: f32,
    rms_au: f32,
    centroid: [f32; 2],
    spread: [f32; 2],
    balance: f32,
}

fn gaussian_kernel(sigma: f32) -> Vec<f32> {
    let radius = (3.0 * sigma).ceil() as isize;
    let mut kernel = (-radius..=radius)
        .map(|offset| (-((offset * offset) as f32) / (2.0 * sigma * sigma)).exp())
        .collect::<Vec<_>>();
    let sum = kernel.iter().sum::<f32>();
    for weight in &mut kernel {
        *weight /= sum;
    }
    kernel
}

fn blur_grid(grid: &[f32], cols: usize, rows: usize, kernel: &[f32]) -> Vec<f32> {
    let radius = (kernel.len() / 2) as isize;
    let mut horizontal = vec![0.0; grid.len()];
    for y in 0..rows {
        for x in 0..cols {
            let mut total = 0.0;
            for (index, weight) in kernel.iter().enumerate() {
                let source = (x as isize + index as isize - radius).clamp(0, cols as isize - 1);
                if let Some(value) = grid.get(y * cols + source as usize) {
                    total += *value * *weight;
                }
            }
            if let Some(slot) = horizontal.get_mut(y * cols + x) {
                *slot = total;
            }
        }
    }
    let mut out = vec![0.0; grid.len()];
    for y in 0..rows {
        for x in 0..cols {
            let mut total = 0.0;
            for (index, weight) in kernel.iter().enumerate() {
                let source = (y as isize + index as isize - radius).clamp(0, rows as isize - 1);
                if let Some(value) = horizontal.get(source as usize * cols + x) {
                    total += *value * *weight;
                }
            }
            if let Some(slot) = out.get_mut(y * cols + x) {
                *slot = total;
            }
        }
    }
    out
}

fn manifold_color(balance: f32) -> Color {
    let (target_r, target_g, target_b) = if balance >= 0.0 {
        (255.0, 150.0, 40.0)
    } else {
        (40.0, 200.0, 230.0)
    };
    let amount = balance.abs().clamp(0.0, 1.0);
    let channel =
        |neutral: f32, target: f32| (neutral + (target - neutral) * amount).round() as u8;
    Color::from_rgb(
        channel(120.0, target_r),
        channel(124.0, target_g),
        channel(136.0, target_b),
    )
}

fn manifold_triangles(cols: usize, rows: usize) -> Vec<[u32; 3]> {
    let mut triangles = Vec::with_capacity(cols.saturating_sub(1) * rows.saturating_sub(1) * 2);
    for y in 0..rows.saturating_sub(1) {
        for x in 0..cols.saturating_sub(1) {
            let top_left = (y * cols + x) as u32;
            let top_right = top_left + 1;
            let bottom_left = top_left + cols as u32;
            let bottom_right = bottom_left + 1;
            triangles.push([top_left, bottom_left, top_right]);
            triangles.push([top_right, bottom_left, bottom_right]);
        }
    }
    triangles
}

fn manifold_frame(
    on: &[u32],
    off: &[u32],
    cols: usize,
    rows: usize,
    cell_width: f32,
    cell_height: f32,
    kernel: &[f32],
) -> ManifoldFrame {
    let on = on.iter().map(|value| *value as f32).collect::<Vec<_>>();
    let off = off.iter().map(|value| *value as f32).collect::<Vec<_>>();
    let on = blur_grid(&on, cols, rows, kernel);
    let off = blur_grid(&off, cols, rows, kernel);
    let total = on
        .iter()
        .zip(&off)
        .map(|(on, off)| on + off)
        .collect::<Vec<_>>();
    let heights = total
        .iter()
        .map(|value| (MANIFOLD_HEIGHT_SCALE * (1.0 + value).ln()).min(MANIFOLD_MAX_HEIGHT))
        .collect::<Vec<_>>();
    let balances = on
        .iter()
        .zip(&off)
        .map(|(on, off)| (on - off) / (on + off).max(1.0e-3))
        .collect::<Vec<_>>();
    let mut weight = 0.0;
    let mut centroid_x = 0.0f64;
    let mut centroid_y = 0.0f64;
    let mut balance = 0.0f64;
    for y in 0..rows {
        for x in 0..cols {
            let index = y * cols + x;
            let (Some(&height), Some(&cell_balance)) =
                (heights.get(index), balances.get(index))
            else {
                continue;
            };
            let z = f64::from(height);
            weight += z;
            centroid_x += z * x as f64;
            centroid_y += z * y as f64;
            balance += z * f64::from(cell_balance);
        }
    }
    if weight > 0.0 {
        centroid_x /= weight;
        centroid_y /= weight;
        balance /= weight;
    }
    let mut spread_x = 0.0f64;
    let mut spread_y = 0.0f64;
    for y in 0..rows {
        for x in 0..cols {
            let Some(&height) = heights.get(y * cols + x) else {
                continue;
            };
            let z = f64::from(height);
            spread_x += z * (x as f64 - centroid_x).powi(2);
            spread_y += z * (y as f64 - centroid_y).powi(2);
        }
    }
    if weight > 0.0 {
        spread_x = (spread_x / weight).sqrt();
        spread_y = (spread_y / weight).sqrt();
    }
    let peak_au = heights.iter().copied().fold(0.0, f32::max);
    let rms_au = (heights.iter().map(|height| height * height).sum::<f32>()
        / heights.len().max(1) as f32)
        .sqrt();
    let mut positions = Vec::with_capacity(cols * rows);
    for y in 0..rows {
        for x in 0..cols {
            if let Some(&height) = heights.get(y * cols + x) {
                positions.push([
                    (x as f32 + 0.5) * cell_width,
                    (y as f32 + 0.5) * cell_height,
                    height,
                ]);
            }
        }
    }
    ManifoldFrame {
        positions,
        colors: balances
            .iter()
            .map(|value| manifold_color(*value))
            .collect(),
        triangles: manifold_triangles(cols, rows),
        peak_au,
        rms_au,
        centroid: [centroid_x as f32, centroid_y as f32],
        spread: [spread_x as f32, spread_y as f32],
        balance: balance as f32,
    }
}

pub struct AnalysisRrdInput<'a> {
    pub events: &'a [EventCd],
    pub geometry: SensorGeometry,
    pub anchors_us: &'a [u64],
    pub tile_px: u16,
    pub plain_alarms: &'a [CusumAlarm],
    pub pol_ucb_alarms: &'a [CusumAlarm],
    pub coinc_alarms: &'a [CusumAlarm],
}

pub(crate) fn write_analysis_rrd(rrd_path: &Path, input: AnalysisRrdInput<'_>) -> Result<()> {
    if let Some(parent) = rrd_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let rec = RecordingStreamBuilder::new("speckle_point_process")
        .save(rrd_path)
        .with_context(|| format!("opening Rerun output {}", rrd_path.display()))?;
    write_analysis_rrd_into(&rec, "", input)?;
    rec.flush_blocking()
        .context("flushing Rerun analysis recording")?;
    Ok(())
}

pub(crate) fn write_analysis_rrd_into(
    rec: &RecordingStream,
    prefix: &str,
    input: AnalysisRrdInput<'_>,
) -> Result<()> {
    let AnalysisRrdInput {
        events,
        geometry,
        anchors_us,
        tile_px,
        plain_alarms,
        pol_ucb_alarms,
        coinc_alarms,
    } = input;
    let scale_px = 4usize;
    let img_w = (geometry.width as usize).div_ceil(scale_px);
    let img_h = (geometry.height as usize).div_ceil(scale_px);
    rec.log_static(
        rrd_entity(prefix, "sensor/bounds"),
        &Boxes2D::from_mins_and_sizes([(0.0f32, 0.0f32)], [(img_w as f32, img_h as f32)])
            .with_colors([Color::from_rgb(148, 163, 184)]),
    )?;

    let Some(first) = events.first() else {
        return Ok(());
    };
    let Some(last) = events.last() else {
        return Ok(());
    };
    let t0 = first.t_sensor_us;
    let t_end = last.t_sensor_us;
    let bin_us = 10_000u64;
    let n_bins = (t_end.saturating_sub(t0) / bin_us + 1) as usize;

    let mut tot_cnt = vec![0u32; n_bins];
    let mut on_cnt = vec![0u32; n_bins];
    let mut off_cnt = vec![0u32; n_bins];
    let mut same_cnt = vec![0u32; n_bins];
    let mut opp_cnt = vec![0u32; n_bins];
    let w = geometry.width as usize;
    let h = geometry.height as usize;
    let mut last_pol = vec![0u8; w * h];
    for e in events {
        let bi = ((e.t_sensor_us - t0) / bin_us) as usize;
        let x = e.x as usize;
        let y = e.y as usize;
        if let Some(slot) = tot_cnt.get_mut(bi) {
            *slot = slot.saturating_add(1);
            let polarity_bins = if e.polarity { &mut on_cnt } else { &mut off_cnt };
            if let Some(slot) = polarity_bins.get_mut(bi) {
                *slot = slot.saturating_add(1);
            }
            if x < w && y < h {
                let idx = y * w + x;
                let p = if e.polarity { 2u8 } else { 1u8 };
                if let Some(prev) = last_pol.get_mut(idx) {
                    let prev_value = *prev;
                    if prev_value != 0 {
                        let counter = if prev_value == p {
                            &mut same_cnt
                        } else {
                            &mut opp_cnt
                        };
                        if let Some(slot) = counter.get_mut(bi) {
                            *slot = slot.saturating_add(1);
                        }
                    }
                    *prev = p;
                }
            }
        }
    }

    let tile = tile_px.max(1) as usize;
    let cols = (geometry.width as usize).div_ceil(tile);
    let inv_scale = 1.0f32 / scale_px as f32;

    let mut plain_bins = vec![0u32; n_bins];
    for a in plain_alarms {
        let bi = (a.t_sensor_us.saturating_sub(t0) / bin_us) as usize;
        if let Some(slot) = plain_bins.get_mut(bi) {
            *slot = slot.saturating_add(1);
        }
    }

    let mut pol_pts: Vec<Vec<Position2D>> = vec![Vec::new(); n_bins];
    for a in pol_ucb_alarms {
        let bi = (a.t_sensor_us.saturating_sub(t0) / bin_us) as usize;
        if let Some(points) = pol_pts.get_mut(bi) {
            let ch = a.channel as usize;
            let cx = (((ch % cols) * tile) as f32 + tile as f32 * 0.5) * inv_scale;
            let cy = (((ch / cols) * tile) as f32 + tile as f32 * 0.5) * inv_scale;
            points.push(Position2D::new(cx, cy));
        }
    }

    let mut coinc_pts: Vec<Vec<Position2D>> = vec![Vec::new(); n_bins];
    for a in coinc_alarms {
        let bi = (a.t_sensor_us.saturating_sub(t0) / bin_us) as usize;
        if let Some(points) = coinc_pts.get_mut(bi) {
            let ch = a.channel as usize;
            let cx = (((ch % cols) * tile) as f32 + tile as f32 * 0.5) * inv_scale;
            let cy = (((ch / cols) * tile) as f32 + tile as f32 * 0.5) * inv_scale;
            points.push(Position2D::new(cx, cy));
        }
    }

    for &anc in anchors_us {
        let rel_ns = (anc.saturating_sub(t0).saturating_mul(1_000)).min(i64::MAX as u64) as i64;
        rec.set_time("sensor_s", TimeCell::from_duration_nanos(rel_ns));
        rec.log(
            rrd_entity(prefix, "triggers/anchor"),
            &Scalars::new([1.0f64]),
        )?;
    }

    let manifold_cols = MANIFOLD_COLUMNS;
    let manifold_rows = ((manifold_cols as f64 * f64::from(geometry.height)
        / f64::from(geometry.width))
    .round() as usize)
        .clamp(2, 64);
    let manifold_cell_width = geometry.width as f32 / manifold_cols as f32;
    let manifold_cell_height = geometry.height as f32 / manifold_rows as f32;
    let manifold_kernel = gaussian_kernel(MANIFOLD_SIGMA);
    let mut manifold_on = vec![0u32; manifold_cols * manifold_rows];
    let mut manifold_off = vec![0u32; manifold_cols * manifold_rows];
    let manifold_triangles = manifold_triangles(manifold_cols, manifold_rows);
    let reference_positions = (0..manifold_rows)
        .flat_map(|y| {
            (0..manifold_cols).map(move |x| {
                [
                    (x as f32 + 0.5) * manifold_cell_width,
                    (y as f32 + 0.5) * manifold_cell_height,
                    0.0,
                ]
            })
        })
        .collect::<Vec<_>>();
    rec.log_static(
        rrd_entity(prefix, "manifold/reference"),
        &Mesh3D::new(reference_positions)
            .with_triangle_indices(manifold_triangles.iter().copied())
            .with_vertex_colors(std::iter::repeat_n(
                Color::from_rgb(70, 80, 95),
                manifold_cols * manifold_rows,
            )),
    )?;
    rec.log_static(
        rrd_entity(prefix, "manifold/info"),
        &TextLog::new(format!(
            "Descriptive Gaussian activity manifold over a {manifold_cols}×{manifold_rows} cell grid. Height is log-scaled Gaussian-smoothed event count in arbitrary units (a.u.); color is ON/OFF polarity balance (orange ON, cyan OFF). It is not calibrated force, displacement, contact or a tactile mechanism; the source MCAP remains authoritative."
        )),
    )?;

    let mut ev_cursor = 0usize;
    let mut frame_on = vec![0u16; img_w * img_h];
    let mut frame_off = vec![0u16; img_w * img_h];
    let mut frame_rgb = vec![0u8; img_w * img_h * 3];

    for bi in 0..n_bins {
        manifold_on.fill(0);
        manifold_off.fill(0);
        let bin_end = t0.saturating_add((bi as u64 + 1) * bin_us);
        while let Some(e) = events.get(ev_cursor) {
            if e.t_sensor_us >= bin_end {
                break;
            }
            let x = e.x as usize;
            let y = e.y as usize;
            if x < w && y < h {
                let idx = (y / scale_px) * img_w + (x / scale_px);
                let frame_bins = if e.polarity {
                    &mut frame_on
                } else {
                    &mut frame_off
                };
                if let Some(slot) = frame_bins.get_mut(idx) {
                    *slot = slot.saturating_add(1);
                }
                let mx = x * manifold_cols / w;
                let my = y * manifold_rows / h;
                let manifold_index = my * manifold_cols + mx;
                let manifold_bins = if e.polarity {
                    &mut manifold_on
                } else {
                    &mut manifold_off
                };
                if let Some(slot) = manifold_bins.get_mut(manifold_index) {
                    *slot = slot.saturating_add(1);
                }
            }
            ev_cursor += 1;
        }

        let rel_ns =
            ((bi as u64 * bin_us + bin_us / 2).saturating_mul(1_000)).min(i64::MAX as u64) as i64;
        rec.set_time("sensor_s", TimeCell::from_duration_nanos(rel_ns));

        let Some(&tot) = tot_cnt.get(bi) else {
            continue;
        };
        let Some(&on) = on_cnt.get(bi) else {
            continue;
        };
        let Some(&off) = off_cnt.get(bi) else {
            continue;
        };
        let Some(&same) = same_cnt.get(bi) else {
            continue;
        };
        let Some(&opp) = opp_cnt.get(bi) else {
            continue;
        };
        let Some(&plain) = plain_bins.get(bi) else {
            continue;
        };
        let Some(pol_points) = pol_pts.get(bi) else {
            continue;
        };
        let Some(coinc_points) = coinc_pts.get(bi) else {
            continue;
        };

        rec.log(
            rrd_entity(prefix, "rates/total_mevs"),
            &Scalars::new([f64::from(tot) * 1e-4]),
        )?;
        rec.log(
            rrd_entity(prefix, "rates/on_mevs"),
            &Scalars::new([f64::from(on) * 1e-4]),
        )?;
        rec.log(
            rrd_entity(prefix, "rates/off_mevs"),
            &Scalars::new([f64::from(off) * 1e-4]),
        )?;
        let trans = u64::from(same) + u64::from(opp);
        let p_same = if trans >= 10 {
            f64::from(same) / trans as f64
        } else {
            0.0
        };
        rec.log(
            rrd_entity(prefix, "rates/same_pol_frac"),
            &Scalars::new([p_same]),
        )?;
        rec.log(
            rrd_entity(prefix, "detectors/plain_cusum_per_10ms"),
            &Scalars::new([f64::from(plain)]),
        )?;
        rec.log(
            rrd_entity(prefix, "detectors/pol_ucb_per_10ms"),
            &Scalars::new([pol_points.len() as f64]),
        )?;
        rec.log(
            rrd_entity(prefix, "detectors/coincidence_per_10ms"),
            &Scalars::new([coinc_points.len() as f64]),
        )?;

        let manifold = manifold_frame(
            &manifold_on,
            &manifold_off,
            manifold_cols,
            manifold_rows,
            manifold_cell_width,
            manifold_cell_height,
            &manifold_kernel,
        );
        rec.log(
            rrd_entity(prefix, "manifold/surface"),
            &Mesh3D::new(manifold.positions)
                .with_triangle_indices(manifold.triangles)
                .with_vertex_colors(manifold.colors),
        )?;
        let [centroid_x, centroid_y] = manifold.centroid;
        let [spread_x, spread_y] = manifold.spread;
        for (suffix, value) in [
            ("manifold/metrics/peak_au", f64::from(manifold.peak_au)),
            ("manifold/metrics/rms_au", f64::from(manifold.rms_au)),
            (
                "manifold/metrics/centroid_x_px",
                f64::from(centroid_x),
            ),
            (
                "manifold/metrics/centroid_y_px",
                f64::from(centroid_y),
            ),
            ("manifold/metrics/spread_x_px", f64::from(spread_x)),
            ("manifold/metrics/spread_y_px", f64::from(spread_y)),
            ("manifold/metrics/balance", f64::from(manifold.balance)),
        ] {
            rec.log(rrd_entity(prefix, suffix), &Scalars::new([value]))?;
        }

        {
            for ((&frame_on_count, &frame_off_count), pixel) in frame_on
                .iter()
                .zip(frame_off.iter())
                .zip(frame_rgb.as_chunks_mut::<3>().0.iter_mut())
            {
                let on = f64::from(frame_on_count);
                let off = f64::from(frame_off_count);
                let tot = on + off;
                let (r, g, b) = if tot == 0.0 {
                    (14u8, 20u8, 30u8)
                } else {
                    let gain = ((tot + 1.0).ln() / 3.0).clamp(0.35, 1.0);
                    let ow = on / tot;
                    let fw = off / tot;
                    (
                        ((34.0 * ow + 251.0 * fw) * gain).min(255.0) as u8,
                        ((211.0 * ow + 113.0 * fw) * gain).min(255.0) as u8,
                        ((238.0 * ow + 60.0 * fw) * gain).min(255.0) as u8,
                    )
                };
                pixel.copy_from_slice(&[r, g, b]);
            }
            rec.log(
                rrd_entity(prefix, "sensor/activity"),
                &Image::from_rgb24(frame_rgb.clone(), [img_w as u32, img_h as u32]),
            )?;
            frame_on.fill(0);
            frame_off.fill(0);
        }

        rec.log(
            rrd_entity(prefix, "sensor/pol_ucb_alarms"),
            &Points2D::new(pol_points.iter().copied())
                .with_colors([Color::from_rgb(16, 185, 129)])
                .with_radii([1.5]),
        )?;
        rec.log(
            rrd_entity(prefix, "sensor/coincidence_alarms"),
            &Points2D::new(coinc_points.iter().copied())
                .with_colors([Color::from_rgb(250, 204, 21)])
                .with_radii([1.2]),
        )?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use evs_dsp::point_process::{
        IeiStats, PolarityStats, SpatialCoincidenceBin, SpatialCoincidenceResult,
    };

    #[test]
    fn manifold_frame_builds_a_bounded_gaussian_surface() {
        let (cols, rows) = (4, 3);
        let kernel = gaussian_kernel(MANIFOLD_SIGMA);
        let mut on = vec![0u32; cols * rows];
        on[cols + 1] = 100;
        let off = vec![0u32; cols * rows];
        let frame = manifold_frame(&on, &off, cols, rows, 10.0, 10.0, &kernel);
        assert_eq!(frame.positions.len(), cols * rows);
        assert_eq!(frame.colors.len(), cols * rows);
        assert_eq!(frame.triangles.len(), (cols - 1) * (rows - 1) * 2);
        assert!(frame.peak_au > 0.0);
        assert!(frame.peak_au <= MANIFOLD_MAX_HEIGHT);
        assert!(frame.positions[cols + 1][2] > frame.positions[0][2]);
        assert!(frame.balance > 0.0);
        assert!((frame.centroid[0] - 1.0).abs() < 0.5);
        assert!((frame.centroid[1] - 1.0).abs() < 0.5);
    }

    #[test]
    fn manifold_frame_is_empty_and_finite_without_events() {
        let (cols, rows) = (4, 3);
        let kernel = gaussian_kernel(MANIFOLD_SIGMA);
        let frame = manifold_frame(
            &vec![0u32; cols * rows],
            &vec![0u32; cols * rows],
            cols,
            rows,
            10.0,
            10.0,
            &kernel,
        );
        assert_eq!(frame.peak_au, 0.0);
        assert_eq!(frame.rms_au, 0.0);
        assert_eq!(frame.balance, 0.0);
        assert!(
            frame
                .positions
                .iter()
                .all(|position| position[2].is_finite())
        );
        assert_eq!(frame.colors.len(), cols * rows);
    }

    #[test]
    fn manifold_polarity_color_separates_on_and_off_activity() {
        let (cols, rows) = (4, 3);
        let kernel = gaussian_kernel(MANIFOLD_SIGMA);
        let mut on = vec![0u32; cols * rows];
        on[cols + 2] = 100;
        let on_frame = manifold_frame(
            &on,
            &vec![0u32; cols * rows],
            cols,
            rows,
            10.0,
            10.0,
            &kernel,
        );
        let off_frame = manifold_frame(
            &vec![0u32; cols * rows],
            &on,
            cols,
            rows,
            10.0,
            10.0,
            &kernel,
        );
        assert!(on_frame.balance > 0.0);
        assert!(off_frame.balance < 0.0);
        assert_ne!(on_frame.colors[cols + 2], off_frame.colors[cols + 2]);
    }

    #[test]
    fn rrd_entity_prefixes_capture_paths() {
        assert_eq!(rrd_entity("", "rates/total_mevs"), "rates/total_mevs");
        assert_eq!(
            rrd_entity("captures/cap-0", "rates/total_mevs"),
            "captures/cap-0/rates/total_mevs"
        );
    }

    fn sample_summary() -> PixelProcessSummary {
        PixelProcessSummary {
            duration_s: 1.0,
            active_pixels: 100,
            total_pixels: 1000,
            mean_rate_hz_all: 1.0,
            median_rate_hz_active: 5.0,
            p99_rate_hz_active: 20.0,
            max_rate_hz: 30.0,
            polarity: PolarityStats {
                total_events: 1000,
                on_events: 520,
                off_events: 480,
                on_fraction: 0.52,
                same_pol_transitions: 180,
                opp_pol_transitions: 720,
                same_pol_fraction: 0.20,
                same_pol_median_iei_us: 20_000.0,
                opp_pol_median_iei_us: 5_000.0,
            },
            iei: IeiStats {
                n_intervals: 900,
                zero_dt_count: 0,
                zero_dt_fraction: 0.0,
                min_nonzero_us: 100,
                mean_us: 12_000.0,
                std_us: 13_200.0,
                cv: 1.1,
                lv: 1.2,
                p01_us: 200.0,
                p05_us: 500.0,
                p10_us: 1_000.0,
                p50_us: 8_000.0,
                p90_us: 40_000.0,
                p99_us: 80_000.0,
            },
            wall_s: 0.01,
        }
    }

    #[test]
    fn write_analysis_svgs_renders_metrics_and_escapes_title() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let sum = sample_summary();
        let title = "quiet <burst> & probe";
        let escaped_title = "quiet &lt;burst&gt; &amp; probe";
        let g2 = SpatialCoincidenceResult {
            dt_us: 500,
            sampled_events: 100,
            far_ring_g2_total: 1.0,
            far_ring_g2_same_pol: 1.0,
            half_excess_radius_px: Some(1.4),
            bins: vec![
                SpatialCoincidenceBin {
                    radius_px: 1.0,
                    observed_pairs: 100,
                    expected_indep_pairs: 62.5,
                    g2_total: 1.6,
                    g2_same_pol: 2.5,
                    g2_opp_pol: 0.2,
                },
                SpatialCoincidenceBin {
                    radius_px: 3.0,
                    observed_pairs: 80,
                    expected_indep_pairs: 80.0,
                    g2_total: 1.0,
                    g2_same_pol: 1.0,
                    g2_opp_pol: 1.2,
                },
            ],
            wall_s: 0.01,
        };
        let disp = vec![DispersionScale {
            tile_px: 8,
            support_w_px: 64,
            window_ms: 10.0,
            n_windows: 80,
            active_tiles: 10,
            mean_count_per_window: 5.0,
            median_fano: 1.4,
            mean_fano: 1.5,
            p90_fano: 2.1,
            implied_within_corr: Some(0.01),
        }];
        let sweep = vec![CusumSweepPoint {
            tile_px: 8,
            support_w_px: 64,
            med_latency_ms: 2.1,
            quiet_far_hz: 0.0,
            wall_s: 0.09,
        }];
        write_analysis_svgs(
            dir,
            &SvgBundleInput {
                title,
                quiet_sum: &sum,
                burst_sum: Some(&sum),
                quiet_g2: &g2,
                burst_g2: Some(&g2),
                disp_10ms: &disp,
                plain_sweep: &sweep,
                quasi_sweep: &sweep,
                pol_ucb_sweep: &sweep,
                best_coinc_lat_ms: Some(0.93),
                best_coinc_far_hz: Some(0.0),
            },
        )?;
        let g2_svg = fs::read_to_string(dir.join("speckle-g2.svg"))?;
        assert!(g2_svg.starts_with("<svg "));
        assert!(g2_svg.trim_end().ends_with("</svg>"));
        assert!(g2_svg.contains(escaped_title));
        assert!(g2_svg.contains("Spatial Coincidence g^(2)(r; Δt = 500 µs)"));
        assert!(g2_svg.contains("B. Active Burst Window (100 ms)"));
        assert!(g2_svg.contains("r_half = 1.40 px"));
        assert_eq!(g2_svg.matches("<polyline ").count(), 6);
        assert_eq!(g2_svg.matches("<circle ").count(), 4);
        assert!(!g2_svg.contains("<burst>"));
        assert!(!g2_svg.contains("NaN"));
        assert!(!g2_svg.contains("inf"));

        let sweep_svg = fs::read_to_string(dir.join("cusum-support-sweep.svg"))?;
        assert!(sweep_svg.starts_with("<svg "));
        assert!(sweep_svg.trim_end().ends_with("</svg>"));
        assert!(sweep_svg.contains(escaped_title));
        assert!(sweep_svg.contains("Detector Scaling Across Spatial Support w"));
        assert!(sweep_svg.contains("A. Quiet False-Alarm Rate (alarms/s, log scale)"));
        assert!(sweep_svg.contains("B. Median Unbinned Latency (ms, log scale)"));
        assert!(sweep_svg.contains("Coinc (w=64): 0.0/s"));
        assert!(sweep_svg.contains("Coinc (w=64): 0.93ms"));
        assert!(!sweep_svg.contains("<burst>"));
        assert!(!sweep_svg.contains("NaN"));
        assert!(!sweep_svg.contains("inf"));

        let circuit_svg = fs::read_to_string(dir.join("circuit-and-dispersion.svg"))?;
        assert!(circuit_svg.starts_with("<svg "));
        assert!(circuit_svg.trim_end().ends_with("</svg>"));
        assert!(circuit_svg.contains(escaped_title));
        assert!(circuit_svg.contains("Pixel Renewal Signature &amp; Count Dispersion F(w)"));
        assert!(circuit_svg.contains("A. Single-Pixel Renewal &amp; Polarity Signature"));
        assert!(circuit_svg.contains("B. Quiet Count Dispersion F(w, 10 ms)"));
        assert!(circuit_svg.contains(">ON fraction<"));
        assert!(circuit_svg.contains(">P(same_pol)<"));
        assert!(circuit_svg.contains(">Shinomoto Lv<"));
        assert!(circuit_svg.contains(">0.52<"));
        assert!(circuit_svg.contains(">0.20<"));
        assert!(circuit_svg.contains(">1.20<"));
        assert_eq!(circuit_svg.matches("<polyline ").count(), 2);
        assert_eq!(circuit_svg.matches("<circle ").count(), 1);
        assert!(!circuit_svg.contains("<burst>"));
        assert!(!circuit_svg.contains("NaN"));
        assert!(!circuit_svg.contains("inf"));
        drop(temp);
        Ok(())
    }
}
