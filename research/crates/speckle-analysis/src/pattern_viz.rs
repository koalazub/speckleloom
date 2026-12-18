use anyhow::{Context, Result};
use evs_dsp::point_process::CusumAlarm;
use evs_schema::{EventCd, SensorGeometry};
use serde::Serialize;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

const BG: &str = "#FFFFFF";
const PANEL_BG: &str = "#F8FAFC";
const GRID: &str = "#CBD5E1";
const TEXT: &str = "#0F172A";
const MUTED: &str = "#475569";
const NAVY: &str = "#1B365D";
const TEAL: &str = "#0F766E";
const CORAL: &str = "#C2410C";
const AMBER: &str = "#D97706";
const SKY: &str = "#38BDF8";
const CYAN_ON: &str = "#22D3EE";
const ORANGE_OFF: &str = "#FB713C";
const YELLOW_TRIG: &str = "#FACC15";

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub struct PatternVizInput<'a> {
    pub title: &'a str,
    pub events: &'a [EventCd],
    pub geometry: SensorGeometry,
    pub anchors_us: &'a [u64],
    pub pol_ucb_alarms: &'a [CusumAlarm],
    pub coinc_alarms: &'a [CusumAlarm],
}

#[derive(Clone, Debug, Serialize)]
pub struct TimelineSeries {
    pub bin_ms: f64,
    pub duration_s: f64,
    pub total_mevs: Vec<f32>,
    pub same_mevs: Vec<f32>,
    pub opp_mevs: Vec<f32>,
    pub p_same: Vec<f32>,
    pub pol_alarms: Vec<u32>,
    pub coinc_alarms: Vec<u32>,
    pub triggers_s: Vec<f64>,
}

pub struct PatternBundle {
    pub centroid_x: usize,
    pub centroid_y: usize,
    pub timeline: TimelineSeries,
    pub svg_timeline: String,
    pub svg_spatial: String,
    pub svg_kymograph: String,
}

pub fn build_pattern_bundle(input: &PatternVizInput<'_>) -> Option<PatternBundle> {
    let first = input.events.first()?;
    let last = input.events.last()?;
    let t0 = first.t_sensor_us;
    let t_end = last.t_sensor_us;
    if t_end <= t0 {
        return None;
    }

    let w = input.geometry.width as usize;
    let h = input.geometry.height as usize;
    let npix = w * h;

    let bin_us = 10_000u64;
    let n_bins = (t_end.saturating_sub(t0) / bin_us + 1) as usize;
    let mut tot_bin = vec![0u32; n_bins];
    let mut same_bin = vec![0u32; n_bins];
    let mut opp_bin = vec![0u32; n_bins];

    let scale = 4usize;
    let sw = w.div_ceil(scale);
    let sh = h.div_ceil(scale);
    let mut density_map = vec![0u32; sw * sh];
    let mut same_map = vec![0u32; sw * sh];
    let mut trans_map = vec![0u32; sw * sh];

    const MAX_GAP_US: u64 = 50_000;
    let mut last_pol = vec![0u8; npix];
    let mut last_t = vec![u64::MAX; npix];
    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    let mut sum_same_w = 0.0f64;

    for e in input.events {
        let x = e.x as usize;
        let y = e.y as usize;
        if x >= w || y >= h {
            continue;
        }
        let bi = (e.t_sensor_us.saturating_sub(t0) / bin_us) as usize;
        let sidx = (y / scale) * sw + (x / scale);
        if let Some(slot) = density_map.get_mut(sidx) {
            *slot = slot.saturating_add(1);
        }
        if let Some(slot) = tot_bin.get_mut(bi) {
            *slot = slot.saturating_add(1);
        }

        let pidx = y * w + x;
        let p = if e.polarity { 2u8 } else { 1u8 };
        if let (Some(&prev_p), Some(&prev_t)) = (last_pol.get(pidx), last_t.get(pidx))
            && prev_p != 0
            && prev_t != u64::MAX
        {
            let dt = e.t_sensor_us.saturating_sub(prev_t);
            if let Some(slot) = trans_map.get_mut(sidx) {
                *slot = slot.saturating_add(1);
            }
            if prev_p == p {
                if let Some(slot) = same_map.get_mut(sidx) {
                    *slot = slot.saturating_add(1);
                }
                if dt <= MAX_GAP_US {
                    if let Some(slot) = same_bin.get_mut(bi) {
                        *slot = slot.saturating_add(1);
                    }
                    sum_x += x as f64;
                    sum_y += y as f64;
                    sum_same_w += 1.0;
                }
            } else if let Some(slot) = opp_bin.get_mut(bi) {
                *slot = slot.saturating_add(1);
            }
        }
        if let Some(slot) = last_pol.get_mut(pidx) {
            *slot = p;
        }
        if let Some(slot) = last_t.get_mut(pidx) {
            *slot = e.t_sensor_us;
        }
    }

    let (cx, cy) = if sum_same_w > 100.0 {
        (
            (sum_x / sum_same_w).round().clamp(0.0, (w - 1) as f64) as usize,
            (sum_y / sum_same_w).round().clamp(0.0, (h - 1) as f64) as usize,
        )
    } else {
        (w / 2, h / 2)
    };

    let peak_bi = same_bin
        .iter()
        .enumerate()
        .max_by_key(|&(_, &c)| c)
        .map_or(0, |(i, _)| i);
    let active_t_us = input
        .anchors_us
        .first()
        .copied()
        .map(|a| a.saturating_add(15_000).min(t_end.saturating_sub(20_000)))
        .unwrap_or(t0.saturating_add(peak_bi as u64 * bin_us));

    let mut pol_alarms = vec![0u32; n_bins];
    for a in input.pol_ucb_alarms {
        let bi = (a.t_sensor_us.saturating_sub(t0) / bin_us) as usize;
        if let Some(slot) = pol_alarms.get_mut(bi) {
            *slot = slot.saturating_add(1);
        }
    }
    let mut coinc_alarms = vec![0u32; n_bins];
    for a in input.coinc_alarms {
        let bi = (a.t_sensor_us.saturating_sub(t0) / bin_us) as usize;
        if let Some(slot) = coinc_alarms.get_mut(bi) {
            *slot = slot.saturating_add(1);
        }
    }

    let round3 = |x: f64| -> f32 { ((x * 1000.0).round() / 1000.0) as f32 };
    let total_mevs: Vec<f32> = tot_bin
        .iter()
        .map(|&c| round3(f64::from(c) * 1e-4))
        .collect();
    let same_mevs: Vec<f32> = same_bin
        .iter()
        .map(|&c| round3(f64::from(c) * 1e-4))
        .collect();
    let opp_mevs: Vec<f32> = opp_bin
        .iter()
        .map(|&c| round3(f64::from(c) * 1e-4))
        .collect();
    let p_same: Vec<f32> = same_bin
        .iter()
        .zip(opp_bin.iter())
        .map(|(&s, &o)| {
            let tot = u64::from(s) + u64::from(o);
            if tot >= 15 {
                round3(f64::from(s) / tot as f64)
            } else {
                0.0
            }
        })
        .collect();
    let triggers_s: Vec<f64> = input
        .anchors_us
        .iter()
        .map(|&a| ((a.saturating_sub(t0) as f64 * 1e-6) * 10_000.0).round() / 10_000.0)
        .collect();

    let svg_timeline = render_timeline_svg(
        input.title,
        t0,
        t_end,
        bin_us,
        &tot_bin,
        &same_bin,
        &opp_bin,
        input.anchors_us,
        input.pol_ucb_alarms,
        input.coinc_alarms,
    );
    let svg_spatial = render_spatial_svg(
        input.title,
        input.events,
        w,
        h,
        sw,
        sh,
        scale,
        &density_map,
        &same_map,
        &trans_map,
        cx,
        cy,
        active_t_us,
        t0,
    );
    let kymo_start = active_t_us.saturating_sub(80_000).max(t0);
    let kymo_dur_us = 400_000u64.min(t_end.saturating_sub(kymo_start));
    let svg_kymograph = render_kymograph_svg(
        input.title,
        input.events,
        w,
        h,
        cx,
        cy,
        kymo_start,
        kymo_dur_us,
        t0,
        input.anchors_us,
    );

    Some(PatternBundle {
        centroid_x: cx,
        centroid_y: cy,
        timeline: TimelineSeries {
            bin_ms: bin_us as f64 * 1e-3,
            duration_s: t_end.saturating_sub(t0) as f64 * 1e-6,
            total_mevs,
            same_mevs,
            opp_mevs,
            p_same,
            pol_alarms,
            coinc_alarms,
            triggers_s,
        },
        svg_timeline,
        svg_spatial,
        svg_kymograph,
    })
}

pub(crate) fn write_pattern_svgs(out_dir: &Path, input: &PatternVizInput<'_>) -> Result<()> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("creating SVG directory {}", out_dir.display()))?;
    let Some(bundle) = build_pattern_bundle(input) else {
        return Ok(());
    };
    fs::write(out_dir.join("pattern-timeline.svg"), bundle.svg_timeline)
        .context("writing pattern-timeline.svg")?;
    fs::write(out_dir.join("pattern-spatial.svg"), bundle.svg_spatial)
        .context("writing pattern-spatial.svg")?;
    fs::write(out_dir.join("pattern-kymograph.svg"), bundle.svg_kymograph)
        .context("writing pattern-kymograph.svg")?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_timeline_svg(
    title: &str,
    t0: u64,
    t_end: u64,
    bin_us: u64,
    tot_bin: &[u32],
    same_bin: &[u32],
    opp_bin: &[u32],
    anchors_us: &[u64],
    pol_ucb_alarms: &[CusumAlarm],
    coinc_alarms: &[CusumAlarm],
) -> String {
    let w = 1080.0f64;
    let h = 500.0f64;
    let mut s = String::with_capacity(65_536);
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif">"#
    );
    let _ = writeln!(s, r#"<rect width="{w}" height="{h}" fill="{BG}"/>"#);
    let dur_s = t_end.saturating_sub(t0) as f64 * 1e-6;
    let _ = writeln!(
        s,
        r#"<text x="24" y="28" font-size="14.5" font-weight="700" fill="{NAVY}">Event Timeline &amp; Polarity Coherence ({:.2} s)</text>"#,
        dur_s
    );
    let _ = writeln!(
        s,
        r#"<text x="24" y="46" font-size="11" fill="{MUTED}">{} · 10 ms bins</text>"#,
        esc(title)
    );

    let px0 = 76.0f64;
    let pw = 972.0f64;
    let py_a = 72.0f64;
    let ph_a = 178.0f64;
    let py_b = 286.0f64;
    let ph_b = 152.0f64;

    let n_bins = tot_bin.len().max(1);
    let x_bin =
        |bi: usize| -> f64 { px0 + (bi as f64 / (n_bins.saturating_sub(1).max(1) as f64)) * pw };
    let x_time = |t_us: u64| -> f64 {
        let frac = (t_us.saturating_sub(t0) as f64 / t_end.saturating_sub(t0).max(1) as f64)
            .clamp(0.0, 1.0);
        px0 + frac * pw
    };

    let _ = writeln!(
        s,
        r#"<rect x="{px0}" y="{py_a}" width="{pw}" height="{ph_a}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="{px0}" y="{}" font-size="12" font-weight="600" fill="{TEXT}">A. Event Rate Decomposition (Mev/s)</text>"#,
        py_a - 7.0
    );

    let max_mevs = tot_bin
        .iter()
        .copied()
        .max()
        .map_or(1.0, |c| f64::from(c) * 1e-4)
        .max(0.1)
        * 1.12;
    let y_a =
        |v: f64| -> f64 { py_a + ph_a - 8.0 - (v / max_mevs).clamp(0.0, 1.0) * (ph_a - 18.0) };

    for ti in 0..=4usize {
        let val = max_mevs * ti as f64 / 4.0;
        let y = y_a(val);
        let _ = writeln!(
            s,
            r#"<line x1="{px0}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            px0 + pw
        );
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{val:.1}</text>"#,
            px0 - 8.0,
            y + 3.5
        );
    }

    for &anc in anchors_us {
        let x = x_time(anc);
        let _ = writeln!(
            s,
            r#"<line x1="{x:.1}" y1="{py_a}" x2="{x:.1}" y2="{}" stroke="{AMBER}" stroke-width="1.3" stroke-dasharray="4,3" opacity="0.85"/>"#,
            py_a + ph_a
        );
        let _ = writeln!(
            s,
            r#"<line x1="{x:.1}" y1="{py_b}" x2="{x:.1}" y2="{}" stroke="{AMBER}" stroke-width="1.3" stroke-dasharray="4,3" opacity="0.85"/>"#,
            py_b + ph_b
        );
    }

    let stride = (n_bins / 720).max(1);
    let build_trace = |bins: &[u32], scale_f: f64, y_fn: &dyn Fn(f64) -> f64| -> String {
        let mut pts = String::new();
        for (chunk_index, chunk) in bins.chunks(stride).enumerate() {
            let best = chunk.iter().copied().fold(0u32, u32::max);
            let i = chunk_index * stride;
            let _ = write!(
                pts,
                "{:.1},{:.1} ",
                x_bin(i),
                y_fn(f64::from(best) * scale_f)
            );
        }
        pts
    };

    let tot_pts = build_trace(tot_bin, 1e-4, &y_a);
    let opp_pts = build_trace(opp_bin, 1e-4, &y_a);
    let same_pts = build_trace(same_bin, 1e-4, &y_a);

    let y_zero_a = y_a(0.0);
    let _ = writeln!(
        s,
        r#"<polygon fill="{NAVY}" opacity="0.11" points="{px0:.1},{y_zero_a:.1} {tot_pts}{:.1},{y_zero_a:.1}"/>"#,
        px0 + pw
    );
    let _ = writeln!(
        s,
        r#"<polyline fill="none" stroke="{NAVY}" stroke-width="1.2" opacity="0.55" points="{tot_pts}"/>"#
    );
    let _ = writeln!(
        s,
        r#"<polyline fill="none" stroke="{CORAL}" stroke-width="1.4" stroke-dasharray="4,2" opacity="0.85" points="{opp_pts}"/>"#
    );
    let _ = writeln!(
        s,
        r#"<polyline fill="none" stroke="{TEAL}" stroke-width="2.0" points="{same_pts}"/>"#
    );

    let _ = writeln!(
        s,
        r#"<rect x="{px0}" y="{py_b}" width="{pw}" height="{ph_b}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="{px0}" y="{}" font-size="12" font-weight="600" fill="{TEXT}">B. Instantaneous Polarity Coherence P(same_pol) &amp; Detector Alarm Activity</text>"#,
        py_b - 7.0
    );

    let y_b = |v: f64| -> f64 { py_b + ph_b - 8.0 - v.clamp(0.0, 1.0) * (ph_b - 18.0) };
    for &tv in &[0.0, 0.25, 0.5, 0.75, 1.0] {
        let y = y_b(tv);
        let _ = writeln!(
            s,
            r#"<line x1="{px0}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            px0 + pw
        );
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{tv:.2}</text>"#,
            px0 - 8.0,
            y + 3.5
        );
    }
    let y_half = y_b(0.5);
    let _ = writeln!(
        s,
        r#"<line x1="{px0}" y1="{y_half:.1}" x2="{}" y2="{y_half:.1}" stroke="{MUTED}" stroke-width="1.0" stroke-dasharray="5,4"/>"#,
        px0 + pw
    );

    let mut pol_bins = vec![0u32; n_bins];
    for a in pol_ucb_alarms {
        let bi = (a.t_sensor_us.saturating_sub(t0) / bin_us) as usize;
        if let Some(slot) = pol_bins.get_mut(bi) {
            *slot = slot.saturating_add(1);
        }
    }
    let mut coinc_bins = vec![0u32; n_bins];
    for a in coinc_alarms {
        let bi = (a.t_sensor_us.saturating_sub(t0) / bin_us) as usize;
        if let Some(slot) = coinc_bins.get_mut(bi) {
            *slot = slot.saturating_add(1);
        }
    }
    let max_pol = f64::from(pol_bins.iter().copied().max().unwrap_or(1).max(1));
    let max_coinc = f64::from(coinc_bins.iter().copied().max().unwrap_or(1).max(1));

    let mut pol_alarm_pts = String::new();
    let mut coinc_alarm_pts = String::new();
    let mut psame_pts = String::new();
    let mut i = 0usize;
    while i < n_bins {
        let end = (i + stride).min(n_bins);
        let mut s_sum = 0u64;
        let mut o_sum = 0u64;
        let mut pa_max = 0u32;
        let mut ca_max = 0u32;
        for bi in i..end {
            if let Some(&value) = same_bin.get(bi) {
                s_sum += u64::from(value);
            }
            if let Some(&value) = opp_bin.get(bi) {
                o_sum += u64::from(value);
            }
            if let Some(&value) = pol_bins.get(bi) {
                pa_max = pa_max.max(value);
            }
            if let Some(&value) = coinc_bins.get(bi) {
                ca_max = ca_max.max(value);
            }
        }
        let x = x_bin(i);
        let frac = if s_sum + o_sum >= 20 {
            s_sum as f64 / (s_sum + o_sum) as f64
        } else {
            0.0
        };
        let _ = write!(psame_pts, "{x:.1},{:.1} ", y_b(frac));
        let _ = write!(
            pol_alarm_pts,
            "{x:.1},{:.1} ",
            y_b(0.92 * (f64::from(pa_max) / max_pol).sqrt())
        );
        let _ = write!(
            coinc_alarm_pts,
            "{x:.1},{:.1} ",
            y_b(0.92 * (f64::from(ca_max) / max_coinc).sqrt())
        );
        i = end;
    }

    let y_zero_b = y_b(0.0);
    let _ = writeln!(
        s,
        r#"<polygon fill="{TEAL}" opacity="0.18" points="{px0:.1},{y_zero_b:.1} {pol_alarm_pts}{:.1},{y_zero_b:.1}"/>"#,
        px0 + pw
    );
    let _ = writeln!(
        s,
        r#"<polyline fill="none" stroke="{AMBER}" stroke-width="1.3" opacity="0.85" points="{coinc_alarm_pts}"/>"#
    );
    let _ = writeln!(
        s,
        r#"<polyline fill="none" stroke="{NAVY}" stroke-width="2.1" points="{psame_pts}"/>"#
    );

    let n_ticks = 8usize;
    for ti in 0..=n_ticks {
        let sec = dur_s * ti as f64 / n_ticks as f64;
        let x = px0 + pw * ti as f64 / n_ticks as f64;
        let _ = writeln!(
            s,
            r#"<line x1="{x:.1}" y1="{py_b}" x2="{x:.1}" y2="{}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            py_b + ph_b
        );
        let _ = writeln!(
            s,
            r#"<text x="{x:.1}" y="{}" text-anchor="middle" font-size="10" fill="{MUTED}">{sec:.1}s</text>"#,
            py_b + ph_b + 15.0
        );
    }

    let ly = 484.0;
    let _ = writeln!(
        s,
        r#"<line x1="76" y1="{ly}" x2="100" y2="{ly}" stroke="{TEAL}" stroke-width="2.3"/><text x="106" y="{}" font-size="10.5" fill="{TEXT}">Same-pol coherent rate</text>"#,
        ly + 3.5
    );
    let _ = writeln!(
        s,
        r#"<line x1="262" y1="{ly}" x2="286" y2="{ly}" stroke="{CORAL}" stroke-width="1.6" stroke-dasharray="4,2"/><text x="292" y="{}" font-size="10.5" fill="{TEXT}">Alternating chatter rate</text>"#,
        ly + 3.5
    );
    let _ = writeln!(
        s,
        r#"<line x1="450" y1="{ly}" x2="474" y2="{ly}" stroke="{NAVY}" stroke-width="2.1"/><text x="480" y="{}" font-size="10.5" fill="{TEXT}">P(same_pol)(t)</text>"#,
        ly + 3.5
    );
    let _ = writeln!(
        s,
        r#"<rect x="590" y="{}" width="14" height="9" fill="{TEAL}" opacity="0.25" stroke="{TEAL}" stroke-width="0.8"/><text x="610" y="{}" font-size="10.5" fill="{TEXT}">POL-UCB alarms (sqrt norm)</text>"#,
        ly - 6.0,
        ly + 3.5
    );
    let _ = writeln!(
        s,
        r#"<line x1="788" y1="{ly}" x2="812" y2="{ly}" stroke="{AMBER}" stroke-width="1.6" stroke-dasharray="4,3"/><text x="818" y="{}" font-size="10.5" fill="{TEXT}">Triggers / Coinc alarms</text>"#,
        ly + 3.5
    );
    let _ = writeln!(s, "</svg>");
    s
}

#[allow(clippy::too_many_arguments)]
fn render_spatial_svg(
    title: &str,
    events: &[EventCd],
    w: usize,
    h: usize,
    sw: usize,
    sh: usize,
    scale: usize,
    density_map: &[u32],
    same_map: &[u32],
    trans_map: &[u32],
    cx: usize,
    cy: usize,
    active_t_us: u64,
    t0: u64,
) -> String {
    let mut max_log = 1.0f64;
    for &c in density_map {
        let v = (f64::from(c) + 1.0).ln();
        if v > max_log {
            max_log = v;
        }
    }
    let mut rgb_a = vec![0u8; sw * sh * 3];
    for (&density, pixel) in density_map
        .iter()
        .zip(rgb_a.as_chunks_mut::<3>().0.iter_mut())
    {
        let frac = ((f64::from(density) + 1.0).ln() / max_log).clamp(0.0, 1.0);
        let (r, g, b) = inferno_rgb(frac);
        pixel.copy_from_slice(&[r, g, b]);
    }

    let mut rgb_b = vec![0u8; sw * sh * 3];
    for ((&trans, &same), pixel) in trans_map
        .iter()
        .zip(same_map.iter())
        .zip(rgb_b.as_chunks_mut::<3>().0.iter_mut())
    {
        let frac = if trans >= 12 {
            (f64::from(same) / f64::from(trans)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (r, g, b) = viridis_rgb(frac);
        pixel.copy_from_slice(&[r, g, b]);
    }

    let z_size = 160usize;
    let x0 = cx.saturating_sub(z_size / 2).min(w.saturating_sub(z_size));
    let y0 = cy.saturating_sub(z_size / 2).min(h.saturating_sub(z_size));
    let win_lo = active_t_us;
    let win_hi = active_t_us.saturating_add(4_000);
    let mut on_z = vec![0u16; z_size * z_size];
    let mut off_z = vec![0u16; z_size * z_size];

    let start_idx = events.partition_point(|e| e.t_sensor_us < win_lo);
    for e in events.iter().skip(start_idx) {
        if e.t_sensor_us >= win_hi {
            break;
        }
        let ex = e.x as usize;
        let ey = e.y as usize;
        if ex >= x0 && ex < x0 + z_size && ey >= y0 && ey < y0 + z_size {
            let zi = (ey - y0) * z_size + (ex - x0);
            let z_bins = if e.polarity { &mut on_z } else { &mut off_z };
            if let Some(slot) = z_bins.get_mut(zi) {
                *slot = slot.saturating_add(1);
            }
        }
    }
    let mut rgb_c = vec![0u8; z_size * z_size * 3];
    for ((&on_count, &off_count), pixel) in on_z
        .iter()
        .zip(off_z.iter())
        .zip(rgb_c.as_chunks_mut::<3>().0.iter_mut())
    {
        let on = f64::from(on_count);
        let off = f64::from(off_count);
        let tot = on + off;
        let (r, g, b) = if tot == 0.0 {
            (14u8, 20u8, 30u8)
        } else {
            let intensity = (tot / 2.5).clamp(0.45, 1.0);
            let on_w = on / tot;
            let off_w = off / tot;
            (
                ((34.0 * on_w + 251.0 * off_w) * intensity).min(255.0) as u8,
                ((211.0 * on_w + 113.0 * off_w) * intensity).min(255.0) as u8,
                ((238.0 * on_w + 60.0 * off_w) * intensity).min(255.0) as u8,
            )
        };
        pixel.copy_from_slice(&[r, g, b]);
    }

    let uri_a = encode_rgb_png_data_uri(&rgb_a, sw as u32, sh as u32);
    let uri_b = encode_rgb_png_data_uri(&rgb_b, sw as u32, sh as u32);
    let uri_c = encode_rgb_png_data_uri(&rgb_c, z_size as u32, z_size as u32);

    let svg_w = 1140.0f64;
    let svg_h = 415.0f64;
    let mut s = String::with_capacity(uri_a.len() + uri_b.len() + uri_c.len() + 8192);
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{svg_w}" height="{svg_h}" viewBox="0 0 {svg_w} {svg_h}" font-family="-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif">"#
    );
    let _ = writeln!(s, r#"<rect width="{svg_w}" height="{svg_h}" fill="{BG}"/>"#);
    let _ = writeln!(
        s,
        r#"<text x="24" y="28" font-size="14.5" font-weight="700" fill="{NAVY}">2D Speckle Field, Coherence Footprint &amp; Grains</text>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="24" y="46" font-size="11" fill="{MUTED}">{} · {}×{} (4.86 µm/px) · centroid ({cx}, {cy}) · close-up at t = {:.3} s</text>"#,
        esc(title),
        w,
        h,
        active_t_us.saturating_sub(t0) as f64 * 1e-6
    );

    let py = 74.0f64;
    let full_w = 368.0f64;
    let full_h = 207.0f64;
    let pa_x = 24.0f64;
    let pb_x = 412.0f64;
    let pc_x = 816.0f64;
    let pc_size = 292.0f64;

    let _ = writeln!(
        s,
        r#"<text x="{pa_x}" y="{}" font-size="12" font-weight="600" fill="{TEXT}">A. Log Event Density (Full Frame)</text>"#,
        py - 8.0
    );
    let _ = writeln!(
        s,
        r#"<image x="{pa_x}" y="{py}" width="{full_w}" height="{full_h}" preserveAspectRatio="none" href="{uri_a}"/>"#
    );
    let _ = writeln!(
        s,
        r#"<rect x="{pa_x}" y="{py}" width="{full_w}" height="{full_h}" fill="none" stroke="{GRID}" stroke-width="1"/>"#
    );
    let rx = pa_x + (x0 as f64 / w as f64) * full_w;
    let ry = py + (y0 as f64 / h as f64) * full_h;
    let rw = (z_size as f64 / w as f64) * full_w;
    let rh = (z_size as f64 / h as f64) * full_h;
    let _ = writeln!(
        s,
        r#"<rect x="{rx:.1}" y="{ry:.1}" width="{rw:.1}" height="{rh:.1}" fill="none" stroke="{SKY}" stroke-width="1.5"/>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="{pa_x}" y="{}" font-size="10.5" fill="{MUTED}">Inferno log1p(events) | blue box = 160×160 px zoom ROI</text>"#,
        py + full_h + 18.0
    );

    let _ = writeln!(
        s,
        r#"<text x="{pb_x}" y="{}" font-size="12" font-weight="600" fill="{TEXT}">B. Spatial Polarity Coherence P(same_pol)</text>"#,
        py - 8.0
    );
    let _ = writeln!(
        s,
        r#"<image x="{pb_x}" y="{py}" width="{full_w}" height="{full_h}" preserveAspectRatio="none" href="{uri_b}"/>"#
    );
    let _ = writeln!(
        s,
        r#"<rect x="{pb_x}" y="{py}" width="{full_w}" height="{full_h}" fill="none" stroke="{GRID}" stroke-width="1"/>"#
    );
    let ccx = pb_x + (cx as f64 / w as f64) * full_w;
    let ccy = py + (cy as f64 / h as f64) * full_h;
    let _ = writeln!(
        s,
        r#"<line x1="{:.1}" y1="{ccy:.1}" x2="{:.1}" y2="{ccy:.1}" stroke="{BG}" stroke-width="1.1"/><line x1="{ccx:.1}" y1="{:.1}" x2="{ccx:.1}" y2="{:.1}" stroke="{BG}" stroke-width="1.1"/>"#,
        ccx - 8.0,
        ccx + 8.0,
        ccy - 8.0,
        ccy + 8.0
    );
    let _ = writeln!(
        s,
        r#"<text x="{pb_x}" y="{}" font-size="10.5" fill="{MUTED}">Viridis 0.0 (dark alternating noise) → 1.0 (bright coherent speckle)</text>"#,
        py + full_h + 18.0
    );
    let _ = writeln!(
        s,
        r#"<text x="{pa_x}" y="{}" font-size="10.5" fill="{MUTED}">Scale: {scale}×4 px tiles ({sw}×{sh}); full sensor width = {:.2} mm × {:.2} mm</text>"#,
        py + full_h + 40.0,
        w as f64 * 4.86e-3,
        h as f64 * 4.86e-3
    );

    let _ = writeln!(
        s,
        r#"<text x="{pc_x}" y="{}" font-size="12" font-weight="600" fill="{TEXT}">C. Speckle Grains (160×160 px, 4 ms)</text>"#,
        py - 8.0
    );
    let _ = writeln!(
        s,
        r#"<image x="{pc_x}" y="{py}" width="{pc_size}" height="{pc_size}" style="image-rendering:pixelated" href="{uri_c}"/>"#
    );
    let _ = writeln!(
        s,
        r#"<rect x="{pc_x}" y="{py}" width="{pc_size}" height="{pc_size}" fill="none" stroke="{GRID}" stroke-width="1"/>"#
    );
    let bar_svg = (100.0 / 4.86) / (z_size as f64) * pc_size;
    let bx = pc_x + 14.0;
    let by = py + pc_size - 14.0;
    let _ = writeln!(
        s,
        r#"<line x1="{bx:.1}" y1="{by:.1}" x2="{:.1}" y2="{by:.1}" stroke="{BG}" stroke-width="3"/><text x="{bx:.1}" y="{:.1}" font-size="10" font-weight="700" fill="{BG}">100 µm (~21 px)</text>"#,
        bx + bar_svg,
        by - 6.0
    );
    let _ = writeln!(
        s,
        r#"<rect x="{pc_x}" y="{}" width="11" height="9" fill="{CYAN_ON}"/><text x="{}" y="{}" font-size="10.5" fill="{TEXT}">ON</text>"#,
        py + pc_size + 11.0,
        pc_x + 16.0,
        py + pc_size + 19.0
    );
    let _ = writeln!(
        s,
        r#"<rect x="{}" y="{}" width="11" height="9" fill="{ORANGE_OFF}"/><text x="{}" y="{}" font-size="10.5" fill="{TEXT}">OFF (160 px = 778 µm)</text>"#,
        pc_x + 48.0,
        py + pc_size + 11.0,
        pc_x + 64.0,
        py + pc_size + 19.0
    );

    let _ = writeln!(s, "</svg>");
    s
}

#[allow(clippy::too_many_arguments)]
fn render_kymograph_svg(
    title: &str,
    events: &[EventCd],
    w: usize,
    h: usize,
    cx: usize,
    cy: usize,
    t_start: u64,
    dur_us: u64,
    t0: u64,
    anchors_us: &[u64],
) -> String {
    let t_cols = 400usize;
    let strip_span = 240usize;
    let half_band = 4usize;

    let x0 = cx
        .saturating_sub(strip_span / 2)
        .min(w.saturating_sub(strip_span));
    let y0 = cy
        .saturating_sub(strip_span / 2)
        .min(h.saturating_sub(strip_span));

    let mut xt_on = vec![0u16; strip_span * t_cols];
    let mut xt_off = vec![0u16; strip_span * t_cols];
    let mut yt_on = vec![0u16; strip_span * t_cols];
    let mut yt_off = vec![0u16; strip_span * t_cols];

    let dur = dur_us.max(1_000);
    let t_end = t_start.saturating_add(dur);
    let start_idx = events.partition_point(|e| e.t_sensor_us < t_start);
    for e in events.iter().skip(start_idx) {
        if e.t_sensor_us >= t_end {
            break;
        }
        let col = (((e.t_sensor_us - t_start) as u128 * t_cols as u128) / dur as u128) as usize;
        if col >= t_cols {
            continue;
        }
        let ex = e.x as usize;
        let ey = e.y as usize;
        if ey.abs_diff(cy) <= half_band && ex >= x0 && ex < x0 + strip_span {
            let ri = (ex - x0) * t_cols + col;
            let xt_bins = if e.polarity { &mut xt_on } else { &mut xt_off };
            if let Some(slot) = xt_bins.get_mut(ri) {
                *slot = slot.saturating_add(1);
            }
        }
        if ex.abs_diff(cx) <= half_band && ey >= y0 && ey < y0 + strip_span {
            let ri = (ey - y0) * t_cols + col;
            let yt_bins = if e.polarity { &mut yt_on } else { &mut yt_off };
            if let Some(slot) = yt_bins.get_mut(ri) {
                *slot = slot.saturating_add(1);
            }
        }
    }

    let make_kymo_rgb = |on: &[u16], off: &[u16]| -> Vec<u8> {
        let mut rgb = vec![0u8; strip_span * t_cols * 3];
        for ((&on_count, &off_count), pixel) in on
            .iter()
            .zip(off.iter())
            .zip(rgb.as_chunks_mut::<3>().0.iter_mut())
        {
            let a = f64::from(on_count);
            let b = f64::from(off_count);
            let tot = a + b;
            let (r, g, b) = if tot == 0.0 {
                (14u8, 20u8, 30u8)
            } else {
                let gain = ((tot + 1.0).ln() / 3.2).clamp(0.35, 1.0);
                let on_w = a / tot;
                let off_w = b / tot;
                (
                    ((34.0 * on_w + 251.0 * off_w) * gain).min(255.0) as u8,
                    ((211.0 * on_w + 113.0 * off_w) * gain).min(255.0) as u8,
                    ((238.0 * on_w + 60.0 * off_w) * gain).min(255.0) as u8,
                )
            };
            pixel.copy_from_slice(&[r, g, b]);
        }
        rgb
    };

    let uri_xt = encode_rgb_png_data_uri(
        &make_kymo_rgb(&xt_on, &xt_off),
        t_cols as u32,
        strip_span as u32,
    );
    let uri_yt = encode_rgb_png_data_uri(
        &make_kymo_rgb(&yt_on, &yt_off),
        t_cols as u32,
        strip_span as u32,
    );

    let svg_w = 1080.0f64;
    let svg_h = 520.0f64;
    let mut s = String::with_capacity(uri_xt.len() + uri_yt.len() + 8192);
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{svg_w}" height="{svg_h}" viewBox="0 0 {svg_w} {svg_h}" font-family="-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif">"#
    );
    let _ = writeln!(s, r#"<rect width="{svg_w}" height="{svg_h}" fill="{BG}"/>"#);
    let t_start_s = t_start.saturating_sub(t0) as f64 * 1e-6;
    let dur_ms = dur as f64 * 1e-3;
    let _ = writeln!(
        s,
        r#"<text x="24" y="28" font-size="14.5" font-weight="700" fill="{NAVY}">Space-Time Kymographs (t = {:.3} s + {:.0} ms)</text>"#,
        t_start_s, dur_ms
    );
    let _ = writeln!(
        s,
        r#"<text x="24" y="46" font-size="11" fill="{MUTED}">{} · 240 px (1.17 mm) centroid ribbons</text>"#,
        esc(title)
    );

    let px0 = 84.0f64;
    let pw = 964.0f64;
    let ph = 182.0f64;
    let py_a = 72.0f64;
    let py_b = 286.0f64;

    for (label, py, uri, axis_lbl, lo_px) in [
        (
            format!(
                "A. Horizontal x–t Ribbon (y = {cy} ± {half_band} px; span = 240 px = 1.17 mm)"
            ),
            py_a,
            &uri_xt,
            "x (px)",
            x0,
        ),
        (
            format!("B. Vertical y–t Ribbon (x = {cx} ± {half_band} px; span = 240 px = 1.17 mm)"),
            py_b,
            &uri_yt,
            "y (px)",
            y0,
        ),
    ] {
        let _ = writeln!(
            s,
            r#"<text x="{px0}" y="{}" font-size="12" font-weight="600" fill="{TEXT}">{}</text>"#,
            py - 7.0,
            esc(&label)
        );
        let _ = writeln!(
            s,
            r#"<image x="{px0}" y="{py}" width="{pw}" height="{ph}" preserveAspectRatio="none" href="{uri}"/>"#
        );
        let _ = writeln!(
            s,
            r#"<rect x="{px0}" y="{py}" width="{pw}" height="{ph}" fill="none" stroke="{GRID}" stroke-width="1"/>"#
        );
        for (frac, val) in [
            (0.0, lo_px),
            (0.5, lo_px + strip_span / 2),
            (1.0, lo_px + strip_span),
        ] {
            let y = py + frac * ph;
            let _ = writeln!(
                s,
                r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{val}</text>"#,
                px0 - 8.0,
                y + 3.5
            );
        }
        let _ = writeln!(
            s,
            r#"<text x="24" y="{:.1}" text-anchor="middle" font-size="11" fill="{TEXT}" transform="rotate(-90 24 {:.1})">{axis_lbl}</text>"#,
            py + ph * 0.5,
            py + ph * 0.5
        );
        for &anc in anchors_us {
            if anc >= t_start && anc <= t_end {
                let ax = px0 + ((anc - t_start) as f64 / dur as f64) * pw;
                let _ = writeln!(
                    s,
                    r#"<line x1="{ax:.1}" y1="{py}" x2="{ax:.1}" y2="{}" stroke="{YELLOW_TRIG}" stroke-width="1.5" stroke-dasharray="4,3"/>"#,
                    py + ph
                );
            }
        }
    }

    for ti in 0..=8usize {
        let ms = dur_ms * ti as f64 / 8.0;
        let x = px0 + pw * ti as f64 / 8.0;
        let _ = writeln!(
            s,
            r#"<text x="{x:.1}" y="{}" text-anchor="middle" font-size="10" fill="{MUTED}">+{ms:.0} ms</text>"#,
            py_b + ph + 16.0
        );
    }
    let _ = writeln!(
        s,
        r#"<rect x="84" y="497" width="12" height="9" fill="{CYAN_ON}"/><text x="102" y="505" font-size="10.5" fill="{TEXT}">ON events</text>"#
    );
    let _ = writeln!(
        s,
        r#"<rect x="190" y="497" width="12" height="9" fill="{ORANGE_OFF}"/><text x="208" y="505" font-size="10.5" fill="{TEXT}">OFF events</text>"#
    );
    let _ = writeln!(
        s,
        r#"<line x1="305" y1="502" x2="329" y2="502" stroke="{YELLOW_TRIG}" stroke-width="1.8" stroke-dasharray="4,3"/><text x="335" y="505" font-size="10.5" fill="{TEXT}">Trigger anchor</text>"#
    );
    let _ = writeln!(s, "</svg>");
    s
}

fn lerp_lut(lut: &[(u8, u8, u8)], t: f64) -> (u8, u8, u8) {
    let clamped = t.clamp(0.0, 1.0);
    let last = lut.len().saturating_sub(1);
    let pos = clamped * last as f64;
    let i0 = (pos.floor() as usize).min(last);
    let i1 = (i0 + 1).min(last);
    let f = pos - i0 as f64;
    let Some((&(r0, g0, b0), &(r1, g1, b1))) = lut.get(i0).zip(lut.get(i1)) else {
        return (0, 0, 0);
    };
    (
        (f64::from(r0) + (f64::from(r1) - f64::from(r0)) * f).round() as u8,
        (f64::from(g0) + (f64::from(g1) - f64::from(g0)) * f).round() as u8,
        (f64::from(b0) + (f64::from(b1) - f64::from(b0)) * f).round() as u8,
    )
}

fn inferno_rgb(t: f64) -> (u8, u8, u8) {
    const LUT: [(u8, u8, u8); 7] = [
        (10, 10, 22),
        (55, 16, 98),
        (134, 33, 107),
        (203, 65, 73),
        (244, 125, 29),
        (252, 196, 48),
        (252, 255, 164),
    ];
    lerp_lut(&LUT, t)
}

fn viridis_rgb(t: f64) -> (u8, u8, u8) {
    const LUT: [(u8, u8, u8); 7] = [
        (18, 22, 42),
        (59, 44, 118),
        (46, 109, 142),
        (32, 152, 139),
        (82, 197, 105),
        (173, 220, 48),
        (253, 231, 37),
    ];
    lerp_lut(&LUT, t)
}

fn encode_rgb_png_data_uri(rgb: &[u8], width: u32, height: u32) -> String {
    let png = encode_rgb_png(rgb, width, height);
    let mut out = String::with_capacity(22 + (png.len() * 4) / 3 + 4);
    out.push_str("data:image/png;base64,");
    base64_push(&mut out, &png);
    out
}

fn encode_rgb_png(rgb: &[u8], width: u32, height: u32) -> Vec<u8> {
    let row_bytes = width as usize * 3;
    let raw_len = height as usize * (1 + row_bytes);
    let mut raw = Vec::with_capacity(raw_len);
    for y in 0..height as usize {
        raw.push(0u8);
        let start = y * row_bytes;
        let end = start.saturating_add(row_bytes).min(rgb.len());
        let copied = end.saturating_sub(start);
        if let Some(row) = rgb.get(start..end) {
            raw.extend_from_slice(row);
        }
        if copied < row_bytes {
            raw.resize(raw.len() + (row_bytes - copied), 0);
        }
    }

    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65_535);
        let is_last = offset + chunk_len >= raw.len();
        zlib.push(if is_last { 0x01 } else { 0x00 });
        let len_u16 = chunk_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        if let Some(chunk) = raw.get(offset..offset.saturating_add(chunk_len)) {
            zlib.extend_from_slice(chunk);
        }
        offset += chunk_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 128);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    let header_bytes = width
        .to_be_bytes()
        .into_iter()
        .chain(height.to_be_bytes())
        .chain([8u8, 2, 0, 0, 0]);
    for (slot, byte) in ihdr.iter_mut().zip(header_bytes) {
        *slot = byte;
    }
    push_png_chunk(&mut png, *b"IHDR", &ihdr);
    push_png_chunk(&mut png, *b"IDAT", &zlib);
    push_png_chunk(&mut png, *b"IEND", &[]);
    png
}

fn push_png_chunk(dst: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
    dst.extend_from_slice(&kind);
    dst.extend_from_slice(data);
    let crc = crc32(&kind, data);
    dst.extend_from_slice(&crc.to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

fn crc32(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in kind.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn base64_push(out: &mut String, bytes: &[u8]) {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let table_char = |index: usize| TABLE.get(index).copied().map(char::from);
    for chunk in bytes.chunks(3) {
        let Some(&b0) = chunk.first() else {
            continue;
        };
        let b0 = u32::from(b0);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let n = (b0 << 16) | (b1 << 8) | b2;
        for index in [((n >> 18) & 63) as usize, ((n >> 12) & 63) as usize] {
            if let Some(ch) = table_char(index) {
                out.push(ch);
            }
        }
        let third = if chunk.len() > 1 {
            table_char(((n >> 6) & 63) as usize)
        } else {
            None
        };
        out.push(third.unwrap_or('='));
        let fourth = if chunk.len() > 2 {
            table_char((n & 63) as usize)
        } else {
            None
        };
        out.push(fourth.unwrap_or('='));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_pattern_svgs_renders_geometry_content_and_escapes_title() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let geo = SensorGeometry {
            width: 320,
            height: 240,
        };
        let mut events = Vec::new();
        for k in 0..400u64 {
            events.push(EventCd {
                t_sensor_us: k * 2_000,
                x: (120 + (k % 40)) as u16,
                y: (100 + ((k / 5) % 40)) as u16,
                polarity: k % 3 != 0,
            });
        }
        let title = "coherence <probe> & grain";
        let escaped_title = "coherence &lt;probe&gt; &amp; grain";
        write_pattern_svgs(
            dir,
            &PatternVizInput {
                title,
                events: &events,
                geometry: geo,
                anchors_us: &[200_000],
                pol_ucb_alarms: &[],
                coinc_alarms: &[],
            },
        )?;

        let timeline = fs::read_to_string(dir.join("pattern-timeline.svg"))?;
        assert!(timeline.starts_with("<svg "));
        assert!(timeline.trim_end().ends_with("</svg>"));
        assert!(timeline.contains(escaped_title));
        assert!(timeline.contains("Event Timeline &amp; Polarity Coherence (0.80 s)"));
        assert!(timeline.contains("A. Event Rate Decomposition (Mev/s)"));
        assert!(timeline.contains(
            "B. Instantaneous Polarity Coherence P(same_pol) &amp; Detector Alarm Activity"
        ));
        assert_eq!(timeline.matches("<polyline ").count(), 5);
        assert_eq!(timeline.matches("<polygon ").count(), 2);
        assert!(!timeline.contains("<probe>"));

        let spatial = fs::read_to_string(dir.join("pattern-spatial.svg"))?;
        assert!(spatial.starts_with("<svg "));
        assert!(spatial.trim_end().ends_with("</svg>"));
        assert!(spatial.contains(escaped_title));
        assert!(spatial.contains("320×240"));
        assert!(spatial.contains("centroid (160, 120)"));
        assert!(spatial.contains("A. Log Event Density (Full Frame)"));
        assert!(spatial.contains("B. Spatial Polarity Coherence P(same_pol)"));
        assert!(spatial.contains("C. Speckle Grains (160×160 px, 4 ms)"));
        assert_eq!(spatial.matches("<image ").count(), 3);
        assert_eq!(spatial.matches("href=").count(), 3);
        assert_eq!(
            spatial
                .matches("href=\"data:image/png;base64,iVBORw0KGgo")
                .count(),
            3
        );
        assert!(!spatial.contains("<probe>"));

        let kymograph = fs::read_to_string(dir.join("pattern-kymograph.svg"))?;
        assert!(kymograph.starts_with("<svg "));
        assert!(kymograph.trim_end().ends_with("</svg>"));
        assert!(kymograph.contains(escaped_title));
        assert!(kymograph.contains("Space-Time Kymographs (t = 0.135 s + 400 ms)"));
        assert!(kymograph.contains("y = 120 ± 4 px"));
        assert!(kymograph.contains("x = 160 ± 4 px"));
        assert!(kymograph.contains("ON events"));
        assert!(kymograph.contains("OFF events"));
        assert!(kymograph.contains("Trigger anchor"));
        assert_eq!(kymograph.matches("<image ").count(), 2);
        assert_eq!(kymograph.matches("href=").count(), 2);
        assert_eq!(
            kymograph
                .matches("href=\"data:image/png;base64,iVBORw0KGgo")
                .count(),
            2
        );
        assert!(!kymograph.contains("<probe>"));
        drop(temp);
        Ok(())
    }
}
