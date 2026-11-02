use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::sweep::{PocRegime, SweepCondition, SweepReport, SweepRunReport};

const BG: &str = "#FFFFFF";
const PANEL_BG: &str = "#F8FAFC";
const GRID: &str = "#CBD5E1";
const TEXT: &str = "#0F172A";
const MUTED: &str = "#475569";
const NAVY: &str = "#1B365D";
const TEAL: &str = "#0F766E";
const CORAL: &str = "#C2410C";
const AMBER: &str = "#D97706";
const EMERALD_BG: &str = "#ECFDF5";
const NOISE_BG: &str = "#FEF2F2";

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn freq_color(idx: usize) -> &'static str {
    match idx % 4 {
        0 => NAVY,
        1 => TEAL,
        2 => CORAL,
        _ => AMBER,
    }
}

pub fn write_sweep_svgs(out_dir: &Path, report: &SweepReport) -> Result<()> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("creating SVG directory {}", out_dir.display()))?;
    fs::write(
        out_dir.join("calibration-transfer.svg"),
        render_transfer_svg(report),
    )
    .context("writing calibration-transfer.svg")?;
    fs::write(
        out_dir.join("poc-snr-vs-displacement.svg"),
        render_poc_svg(report),
    )
    .context("writing poc-snr-vs-displacement.svg")?;
    fs::write(
        out_dir.join("tolerance-survival-boundary.svg"),
        render_tolerance_svg(report),
    )
    .context("writing tolerance-survival-boundary.svg")?;
    Ok(())
}

pub(crate) fn render_transfer_svg(report: &SweepReport) -> String {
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
        r#"<text x="24" y="30" font-size="14.5" font-weight="700" fill="{NAVY}">Shaker Transfer &amp; Embodiment Coefficient</text>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="24" y="48" font-size="11" fill="{MUTED}">{} · free air (dashed) vs. membrane-loaded (solid)</text>"#,
        esc(&report.title)
    );

    let pw = 382.0f64;
    let ph = 268.0f64;
    let py0 = 80.0f64;
    let px_a = 68.0f64;
    let px_b = 508.0f64;

    let mut freq_keys: Vec<i64> = report
        .runs
        .iter()
        .filter_map(|r| r.drive_hz)
        .map(|hz| (hz * 100.0).round() as i64)
        .collect();
    freq_keys.sort_unstable();
    freq_keys.dedup();

    // Panel A: Vpp -> Displacement (um)
    let _ = writeln!(
        s,
        r#"<rect x="{px_a}" y="{py0}" width="{pw}" height="{ph}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="{px_a}" y="{}" font-size="12.5" font-weight="600" fill="{TEXT}">A. Realised Displacement vs. Command Voltage</text>"#,
        py0 - 8.0
    );

    let mut max_v = 1.0f64;
    let mut max_d = 10.0f64;
    let mut has_transfer = false;
    for r in &report.runs {
        if let (Some(v), Some(d)) = (r.drive_vpp, r.displacement_um)
            && v.is_finite()
            && d.is_finite()
        {
            has_transfer = true;
            if v > max_v {
                max_v = v;
            }
            if d > max_d {
                max_d = d;
            }
        }
    }
    max_v = (max_v * 1.08).max(0.1);
    max_d = (max_d * 1.15).ceil().max(5.0);

    if has_transfer {
        let x_v = |v: f64| -> f64 { px_a + 14.0 + (v / max_v).clamp(0.0, 1.0) * (pw - 28.0) };
        let y_d = |d: f64| -> f64 { py0 + ph - 14.0 - (d / max_d).clamp(0.0, 1.0) * (ph - 28.0) };

        for ti in 0..=4usize {
            let val = max_d * ti as f64 / 4.0;
            let y = y_d(val);
            let _ = writeln!(
                s,
                r#"<line x1="{px_a}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
                px_a + pw
            );
            let _ = writeln!(
                s,
                r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{val:.0}</text>"#,
                px_a - 6.0,
                y + 3.5
            );
        }
        for ti in 0..=4usize {
            let val = max_v * ti as f64 / 4.0;
            let x = x_v(val);
            let _ = writeln!(
                s,
                r#"<line x1="{x:.1}" y1="{py0}" x2="{x:.1}" y2="{}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
                py0 + ph
            );
            let _ = writeln!(
                s,
                r#"<text x="{x:.1}" y="{}" text-anchor="middle" font-size="10" fill="{MUTED}">{val:.2}</text>"#,
                py0 + ph + 15.0
            );
        }
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{}" text-anchor="middle" font-size="11" fill="{TEXT}">Commanded amplitude Vpp (V)</text>"#,
            px_a + pw * 0.5,
            py0 + ph + 34.0
        );
        let _ = writeln!(
            s,
            r#"<text x="18" y="{:.1}" text-anchor="middle" font-size="11" fill="{TEXT}" transform="rotate(-90 18 {:.1})">Displacement (µm)</text>"#,
            py0 + ph * 0.5,
            py0 + ph * 0.5
        );

        for (fi, &fk) in freq_keys.iter().enumerate() {
            let color = freq_color(fi);
            for (cond, dash, marker) in [
                (SweepCondition::FreeAir, Some("6,3"), "square"),
                (SweepCondition::Membrane, None, "circle"),
            ] {
                let mut pts: Vec<(f64, f64)> = report
                    .runs
                    .iter()
                    .filter(|r| {
                        r.drive_hz
                            .is_some_and(|hz| (hz * 100.0).round() as i64 == fk)
                            && r.condition == cond
                    })
                    .filter_map(|r| Some((r.drive_vpp?, r.displacement_um?)))
                    .filter(|(v, d)| v.is_finite() && d.is_finite())
                    .collect();
                pts.sort_by(|a, b| a.0.total_cmp(&b.0));
                if !pts.is_empty() {
                    draw_polyline(
                        &mut s,
                        pts.into_iter().map(|(v, d)| (x_v(v), y_d(d))),
                        color,
                        if cond == SweepCondition::Membrane {
                            2.4
                        } else {
                            1.8
                        },
                        dash,
                        Some(marker),
                    );
                }
            }
        }
    } else {
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{}" text-anchor="middle" font-size="11.5" fill="{MUTED}">No paired (drive_vpp, displacement_um) data yet</text>"#,
            px_a + pw * 0.5,
            py0 + ph * 0.5
        );
    }

    // Panel B: Embodiment Coefficient EC(f) = d_mem / d_air (or gain um/V if unpaired).
    let _ = writeln!(
        s,
        r#"<rect x="{px_b}" y="{py0}" width="{pw}" height="{ph}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );
    let has_ec = !report.embodiment_pairs.is_empty();
    let panel_b_title = if has_ec {
        "B. Lo Preti Embodiment Coefficient EC = d_mem / d_air"
    } else {
        "B. Actuator Gain (µm / Vpp) by Frequency"
    };
    let _ = writeln!(
        s,
        r#"<text x="{px_b}" y="{}" font-size="12.5" font-weight="600" fill="{TEXT}">{panel_b_title}</text>"#,
        py0 - 8.0
    );

    if has_ec {
        let mut by_freq: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
        for p in &report.embodiment_pairs {
            if p.embodiment_coeff.is_finite() {
                by_freq
                    .entry((p.drive_hz * 100.0).round() as i64)
                    .or_default()
                    .push(p.embodiment_coeff);
            }
        }
        let max_ec = by_freq.values().flatten().copied().fold(1.25f64, f64::max) * 1.15;
        let y_ec = |v: f64| -> f64 { py0 + ph - 14.0 - (v / max_ec).clamp(0.0, 1.0) * (ph - 28.0) };

        for ti in 0..=4usize {
            let val = max_ec * ti as f64 / 4.0;
            let y = y_ec(val);
            let _ = writeln!(
                s,
                r#"<line x1="{px_b}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
                px_b + pw
            );
            let _ = writeln!(
                s,
                r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{val:.2}</text>"#,
                px_b - 6.0,
                y + 3.5
            );
        }
        let y_one = y_ec(1.0);
        let _ = writeln!(
            s,
            r#"<line x1="{px_b}" y1="{y_one:.1}" x2="{}" y2="{y_one:.1}" stroke="{MUTED}" stroke-width="1.2" stroke-dasharray="5,4"/>"#,
            px_b + pw
        );

        let n_grp = by_freq.len().max(1);
        let group_w = pw / n_grp as f64;
        let bar_w = (group_w * 0.42).clamp(24.0, 56.0);
        for (gi, (&fk, vals)) in by_freq.iter().enumerate() {
            let mean_ec = vals.iter().sum::<f64>() / vals.len() as f64;
            let gx = px_b + (gi as f64 + 0.5) * group_w;
            let ytop = y_ec(mean_ec);
            let ybot = y_ec(0.0);
            let fi = freq_keys.iter().position(|&k| k == fk).unwrap_or(gi);
            let color = freq_color(fi);
            let _ = writeln!(
                s,
                r#"<rect x="{:.1}" y="{ytop:.1}" width="{bar_w:.1}" height="{:.1}" fill="{color}" opacity="0.88"/>"#,
                gx - bar_w * 0.5,
                (ybot - ytop).max(1.0)
            );
            let _ = writeln!(
                s,
                r#"<text x="{gx:.1}" y="{:.1}" text-anchor="middle" font-size="10.5" font-weight="600" fill="{color}">{mean_ec:.2}</text>"#,
                ytop - 5.0
            );
            let hz = fk as f64 / 100.0;
            let _ = writeln!(
                s,
                r#"<text x="{gx:.1}" y="{}" text-anchor="middle" font-size="10.5" fill="{TEXT}">{hz:.0} Hz</text>"#,
                py0 + ph + 16.0
            );
        }
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{}" text-anchor="middle" font-size="11" fill="{TEXT}">Shaker drive frequency (1.0 = no membrane loading loss)</text>"#,
            px_b + pw * 0.5,
            py0 + ph + 34.0
        );
    } else {
        let mut gains: Vec<(f64, f64)> = report
            .frequency_summaries
            .iter()
            .filter_map(|fs| Some((fs.drive_hz, fs.gain_low_um_per_v?)))
            .filter(|(_, g)| g.is_finite())
            .collect();
        if gains.is_empty() {
            let _ = writeln!(
                s,
                r#"<text x="{}" y="{}" text-anchor="middle" font-size="11.5" fill="{MUTED}">Add matching free_air + membrane runs for EC(f)</text>"#,
                px_b + pw * 0.5,
                py0 + ph * 0.5
            );
        } else {
            gains.sort_by(|a, b| a.0.total_cmp(&b.0));
            let max_g = gains.iter().map(|&(_, g)| g).fold(10.0f64, f64::max) * 1.15;
            let y_g =
                |v: f64| -> f64 { py0 + ph - 14.0 - (v / max_g).clamp(0.0, 1.0) * (ph - 28.0) };
            let group_w = pw / gains.len() as f64;
            let bar_w = (group_w * 0.42).clamp(24.0, 56.0);
            for (gi, &(hz, g)) in gains.iter().enumerate() {
                let gx = px_b + (gi as f64 + 0.5) * group_w;
                let ytop = y_g(g);
                let ybot = y_g(0.0);
                let color = freq_color(gi);
                let _ = writeln!(
                    s,
                    r#"<rect x="{:.1}" y="{ytop:.1}" width="{bar_w:.1}" height="{:.1}" fill="{color}" opacity="0.88"/>"#,
                    gx - bar_w * 0.5,
                    (ybot - ytop).max(1.0)
                );
                let _ = writeln!(
                    s,
                    r#"<text x="{gx:.1}" y="{:.1}" text-anchor="middle" font-size="10.5" font-weight="600" fill="{color}">{g:.1}</text>"#,
                    ytop - 5.0
                );
                let _ = writeln!(
                    s,
                    r#"<text x="{gx:.1}" y="{}" text-anchor="middle" font-size="10.5" fill="{TEXT}">{hz:.0} Hz</text>"#,
                    py0 + ph + 16.0
                );
            }
        }
    }

    let ly = 406.0;
    let mut lx = 68.0f64;
    for (fi, &fk) in freq_keys.iter().take(4).enumerate() {
        let hz = fk as f64 / 100.0;
        let color = freq_color(fi);
        let _ = writeln!(
            s,
            r#"<line x1="{lx:.1}" y1="{ly}" x2="{:.1}" y2="{ly}" stroke="{color}" stroke-width="2.5"/><text x="{:.1}" y="{}" font-size="11" fill="{TEXT}">{hz:.0} Hz</text>"#,
            lx + 22.0,
            lx + 28.0,
            ly + 4.0
        );
        lx += 92.0;
    }
    let _ = writeln!(
        s,
        r#"<line x1="508" y1="{ly}" x2="532" y2="{ly}" stroke="{TEXT}" stroke-width="2.2"/><text x="538" y="{}" font-size="11" fill="{TEXT}">Membrane (solid)</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="670" y1="{ly}" x2="694" y2="{ly}" stroke="{TEXT}" stroke-width="1.8" stroke-dasharray="6,3"/><text x="700" y="{}" font-size="11" fill="{TEXT}">Free air (dashed)</text>"#,
        ly + 4.0
    );
    let _ = writeln!(s, "</svg>");
    s
}

pub(crate) fn render_poc_svg(report: &SweepReport) -> String {
    let w = 920.0f64;
    let h = 440.0f64;
    let mut s = String::with_capacity(16_384);
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif">"#
    );
    let _ = writeln!(s, r#"<rect width="{w}" height="{h}" fill="{BG}"/>"#);
    let _ = writeln!(
        s,
        r#"<text x="24" y="30" font-size="14.5" font-weight="700" fill="{NAVY}">Optical Sensitivity vs. Piezo &amp; Human Thresholds</text>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="24" y="48" font-size="11" fill="{MUTED}">{} · linear amplitude SNR across displacement</text>"#,
        esc(&report.title)
    );

    let px0 = 78.0f64;
    let py0 = 78.0f64;
    let pw = 804.0f64;
    let ph = 286.0f64;

    let _ = writeln!(
        s,
        r#"<rect x="{px0}" y="{py0}" width="{pw}" height="{ph}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );

    let use_um = report
        .runs
        .iter()
        .any(|r| r.displacement_um.is_some_and(|d| d.is_finite() && d > 0.0));
    let x_val = |r: &SweepRunReport| -> Option<f64> {
        if use_um {
            r.displacement_um.filter(|&v| v.is_finite() && v > 0.0)
        } else {
            r.drive_vpp.filter(|&v| v.is_finite() && v > 0.0)
        }
    };

    let mut xs: Vec<f64> = report.runs.iter().filter_map(x_val).collect();
    if xs.is_empty() {
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{}" text-anchor="middle" font-size="12" fill="{MUTED}">No positive displacement_um or drive_vpp runs in manifest</text>"#,
            px0 + pw * 0.5,
            py0 + ph * 0.5
        );
        let _ = writeln!(s, "</svg>");
        return s;
    }
    xs.sort_by(f64::total_cmp);
    let x_min = (xs.first().copied().unwrap_or(0.1) * 0.65).min(if use_um { 0.3 } else { 0.01 });
    let x_max = (xs.last().copied().unwrap_or(30.0) * 1.4).max(if use_um { 35.0 } else { 1.0 });
    let lx_min = x_min.log10();
    let lx_max = x_max.log10();

    let mut y_max = 30.0f64;
    for r in &report.runs {
        for v in [
            r.piezo_amp_snr,
            r.evs_raw_amp_snr,
            r.evs_same_pol_amp_snr,
            r.evs_coinc_amp_snr,
        ]
        .into_iter()
        .flatten()
        {
            if v.is_finite() && v > y_max {
                y_max = v;
            }
        }
    }
    let ly_min = 0.5f64.log10();
    let ly_max = (y_max * 1.5).log10().max(1.5);

    let x_map = |v: f64| -> f64 {
        let frac = ((v.max(x_min).log10() - lx_min) / (lx_max - lx_min)).clamp(0.0, 1.0);
        px0 + 18.0 + frac * (pw - 36.0)
    };
    let y_map = |v: f64| -> f64 {
        let frac = ((v.max(0.5).log10() - ly_min) / (ly_max - ly_min)).clamp(0.0, 1.0);
        py0 + ph - 14.0 - frac * (ph - 28.0)
    };

    let y_thr = y_map(report.snr_threshold);
    let y_bot = py0 + ph;
    let _ = writeln!(
        s,
        r#"<rect x="{px0}" y="{y_thr:.1}" width="{pw}" height="{:.1}" fill="{NOISE_BG}" opacity="0.7"/>"#,
        (y_bot - y_thr).max(0.0)
    );
    let _ = writeln!(
        s,
        r#"<line x1="{px0}" y1="{y_thr:.1}" x2="{}" y2="{y_thr:.1}" stroke="{CORAL}" stroke-width="1.2" stroke-dasharray="5,4"/>"#,
        px0 + pw
    );
    let _ = writeln!(
        s,
        r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" font-weight="600" fill="{CORAL}">Detection threshold SNR = {:.1}</text>"#,
        px0 + pw - 8.0,
        y_thr - 5.0,
        report.snr_threshold
    );

    let poc_xs: Vec<f64> = report
        .runs
        .iter()
        .filter(|r| r.poc_regime == PocRegime::EvsAdvantage)
        .filter_map(x_val)
        .collect();
    if !poc_xs.is_empty() {
        let lo = poc_xs.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = poc_xs.iter().copied().fold(0.0f64, f64::max);
        let x1 = (x_map(lo) - 18.0).max(px0);
        let x2 = (x_map(hi) + 18.0).min(px0 + pw);
        let _ = writeln!(
            s,
            r#"<rect x="{x1:.1}" y="{py0}" width="{:.1}" height="{:.1}" fill="{EMERALD_BG}" opacity="0.65"/>"#,
            (x2 - x1).max(8.0),
            (y_thr - py0).max(0.0)
        );
        let _ = writeln!(
            s,
            r#"<text x="{:.1}" y="{:.1}" text-anchor="middle" font-size="10.5" font-weight="700" fill="{TEAL}">EVS &gt; Piezo Zone</text>"#,
            0.5 * (x1 + x2),
            py0 + 18.0
        );
    }

    for &(tv, tl) in &[
        (0.5, "0.5"),
        (1.0, "1"),
        (3.0, "3"),
        (10.0, "10"),
        (30.0, "30"),
        (100.0, "100"),
        (300.0, "300"),
    ] {
        if tv > y_max * 1.45 && tv > 10.0 {
            continue;
        }
        let y = y_map(tv);
        let _ = writeln!(
            s,
            r#"<line x1="{px0}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            px0 + pw
        );
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{tl}</text>"#,
            px0 - 8.0,
            y + 3.5
        );
    }

    let x_ticks: &[(f64, &str)] = if use_um {
        &[
            (0.1, "0.1"),
            (0.3, "0.3"),
            (1.0, "1"),
            (3.0, "3"),
            (10.0, "10"),
            (30.0, "30"),
            (100.0, "100"),
        ]
    } else {
        &[
            (0.01, "0.01"),
            (0.03, "0.03"),
            (0.1, "0.1"),
            (0.3, "0.3"),
            (1.0, "1.0"),
        ]
    };
    for &(xv, xl) in x_ticks {
        if xv < x_min * 0.95 || xv > x_max * 1.05 {
            continue;
        }
        let x = x_map(xv);
        let _ = writeln!(
            s,
            r#"<line x1="{x:.1}" y1="{py0}" x2="{x:.1}" y2="{}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            py0 + ph
        );
        let _ = writeln!(
            s,
            r#"<text x="{x:.1}" y="{}" text-anchor="middle" font-size="10" fill="{MUTED}">{xl}</text>"#,
            py0 + ph + 16.0
        );
    }

    // Separate biological reference tasks per docs/proposal.typ §Analytic Strategy:
    // Reschechtko et al. (2025) active single-shot feature (2 um) vs.
    // Johansson & Vallbo (1979) static indentation PC (9.2 um) / RA (13.8 um).
    if use_um {
        for &(ref_um, lbl, y_off) in &[
            (2.0, "Active scan (2.0 µm)", 32.0),
            (9.2, "Static PC (9.2 µm)", 32.0),
            (13.8, "Static RA (13.8 µm)", 47.0),
        ] {
            if ref_um >= x_min && ref_um <= x_max {
                let xr = x_map(ref_um);
                let _ = writeln!(
                    s,
                    r#"<line x1="{xr:.1}" y1="{py0}" x2="{xr:.1}" y2="{}" stroke="{NAVY}" stroke-width="1.0" stroke-dasharray="3,4" opacity="0.55"/>"#,
                    py0 + ph
                );
                let _ = writeln!(
                    s,
                    r#"<text x="{:.1}" y="{:.1}" font-size="9.2" fill="{NAVY}" opacity="0.85">{lbl}</text>"#,
                    xr + 4.0,
                    py0 + y_off
                );
            }
        }
    }

    let x_axis_title = if use_um {
        "Realised peak-to-peak displacement (µm, log scale)"
    } else {
        "Commanded drive amplitude Vpp (V, log scale)"
    };
    let _ = writeln!(
        s,
        r#"<text x="{}" y="{}" text-anchor="middle" font-size="11.5" fill="{TEXT}">{x_axis_title}</text>"#,
        px0 + pw * 0.5,
        py0 + ph + 36.0
    );
    let _ = writeln!(
        s,
        r#"<text x="20" y="{:.1}" text-anchor="middle" font-size="11.5" fill="{TEXT}" transform="rotate(-90 20 {:.1})">Amplitude SNR (log scale)</text>"#,
        py0 + ph * 0.5,
        py0 + ph * 0.5
    );

    let has_mem_snr = report.runs.iter().any(|r| {
        r.condition == SweepCondition::Membrane
            && (r.evs_same_pol_amp_snr.is_some() || r.piezo_amp_snr.is_some())
    });
    let active_runs: Vec<&SweepRunReport> = report
        .runs
        .iter()
        .filter(|r| !has_mem_snr || r.condition == SweepCondition::Membrane)
        .collect();

    let collect_series = |extract: fn(&SweepRunReport) -> Option<f64>| -> Vec<(f64, f64)> {
        let mut pts: Vec<(f64, f64)> = active_runs
            .iter()
            .filter_map(|r| Some((x_val(r)?, extract(r)?)))
            .filter(|(_, y)| y.is_finite() && *y > 0.0)
            .collect();
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        pts
    };

    let raw_pts = collect_series(|r| r.evs_raw_amp_snr);
    let coinc_pts = collect_series(|r| r.evs_coinc_amp_snr);
    let same_pts = collect_series(|r| r.evs_same_pol_amp_snr);
    let piezo_pts = collect_series(|r| r.piezo_amp_snr);

    draw_polyline(
        &mut s,
        raw_pts.into_iter().map(|(x, y)| (x_map(x), y_map(y))),
        NAVY,
        1.5,
        Some("2,3"),
        None,
    );
    draw_polyline(
        &mut s,
        coinc_pts.into_iter().map(|(x, y)| (x_map(x), y_map(y))),
        AMBER,
        2.1,
        Some("4,2"),
        Some("diamond"),
    );
    draw_polyline(
        &mut s,
        same_pts.into_iter().map(|(x, y)| (x_map(x), y_map(y))),
        TEAL,
        2.6,
        None,
        Some("circle"),
    );
    draw_polyline(
        &mut s,
        piezo_pts.into_iter().map(|(x, y)| (x_map(x), y_map(y))),
        CORAL,
        2.4,
        Some("6,3"),
        Some("square"),
    );

    let ly = 424.0;
    let _ = writeln!(
        s,
        r#"<line x1="78" y1="{ly}" x2="104" y2="{ly}" stroke="{TEAL}" stroke-width="2.6"/><text x="110" y="{}" font-size="11" fill="{TEXT}">EVS Same-Pol</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="224" y1="{ly}" x2="250" y2="{ly}" stroke="{AMBER}" stroke-width="2.1" stroke-dasharray="4,2"/><text x="256" y="{}" font-size="11" fill="{TEXT}">EVS Coincidence</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="392" y1="{ly}" x2="418" y2="{ly}" stroke="{NAVY}" stroke-width="1.6" stroke-dasharray="2,3"/><text x="424" y="{}" font-size="11" fill="{TEXT}">EVS Raw</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="506" y1="{ly}" x2="532" y2="{ly}" stroke="{CORAL}" stroke-width="2.4" stroke-dasharray="6,3"/><text x="538" y="{}" font-size="11" fill="{TEXT}">Piezo Benchmark</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<rect x="676" y="{:.1}" width="14" height="10" fill="{EMERALD_BG}" stroke="{TEAL}" stroke-width="0.9"/><text x="696" y="{}" font-size="11" fill="{TEAL}">EVS &gt; Piezo Zone</text>"#,
        ly - 7.0,
        ly + 4.0
    );
    let _ = writeln!(s, "</svg>");
    s
}

/// Core dissertation figure from `docs/proposal.typ`:
/// Native reference-reset survival boundary under a fixed contrast threshold
/// as background drift approaches the contact rate (`drift_to_contact_ratio -> 1`).
pub(crate) fn render_tolerance_svg(report: &SweepReport) -> String {
    let w = 920.0f64;
    let h = 420.0f64;
    let mut s = String::with_capacity(16_384);
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif">"#
    );
    let _ = writeln!(s, r#"<rect width="{w}" height="{h}" fill="{BG}"/>"#);
    let ct_lbl = report
        .fixed_contrast_threshold
        .as_deref()
        .unwrap_or("unspecified");
    let _ = writeln!(
        s,
        r#"<text x="24" y="30" font-size="14.5" font-weight="700" fill="{NAVY}">Native Reference-Reset Survival Boundary</text>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="24" y="48" font-size="11" fill="{MUTED}">{} · fixed threshold: {} (consistent: {})</text>"#,
        esc(&report.title),
        esc(ct_lbl),
        report.fixed_threshold_consistent
    );

    let pw = 382.0f64;
    let ph = 268.0f64;
    let py0 = 80.0f64;
    let px_a = 68.0f64;
    let px_b = 508.0f64;

    let _ = writeln!(
        s,
        r#"<rect x="{px_a}" y="{py0}" width="{pw}" height="{ph}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="{px_a}" y="{}" font-size="12.5" font-weight="600" fill="{TEXT}">A. Drift False-Positive Rate (alarms/s, log)</text>"#,
        py0 - 8.0
    );
    let _ = writeln!(
        s,
        r#"<rect x="{px_b}" y="{py0}" width="{pw}" height="{ph}" fill="{PANEL_BG}" stroke="{GRID}" stroke-width="1"/>"#
    );
    let _ = writeln!(
        s,
        r#"<text x="{px_b}" y="{}" font-size="12.5" font-weight="600" fill="{TEXT}">B. Contact Onset Latency vs. Trigger (ms, log)</text>"#,
        py0 - 8.0
    );

    let tol_runs: Vec<&SweepRunReport> = report
        .runs
        .iter()
        .filter(|r| {
            r.drift_to_contact_ratio
                .is_some_and(|x| x.is_finite() && x > 0.0)
                && (r.drift_far_hz_pol_ucb.is_some() || r.contact_latency_ms_pol_ucb.is_some())
        })
        .collect();

    if tol_runs.is_empty() {
        for px in [px_a, px_b] {
            let _ = writeln!(
                s,
                r#"<text x="{}" y="{}" text-anchor="middle" font-size="11.5" fill="{MUTED}">Add drift_to_contact_ratio + triggered MCAP runs</text>"#,
                px + pw * 0.5,
                py0 + ph * 0.5
            );
        }
        let _ = writeln!(s, "</svg>");
        return s;
    }

    let r_min = tol_runs
        .iter()
        .filter_map(|r| r.drift_to_contact_ratio)
        .fold(0.01f64, f64::min)
        .min(0.01);
    let r_max = tol_runs
        .iter()
        .filter_map(|r| r.drift_to_contact_ratio)
        .fold(1.5f64, f64::max)
        .max(1.2);
    let lr_min = r_min.log10();
    let lr_max = r_max.log10();

    let x_panel = |px0: f64, ratio: f64| -> f64 {
        let frac = ((ratio.max(r_min).log10() - lr_min) / (lr_max - lr_min)).clamp(0.0, 1.0);
        px0 + 16.0 + frac * (pw - 32.0)
    };

    // Panel A: Drift FAR (Plain vs POL-UCB vs Coinc)
    let mut max_far = 10.0f64;
    for r in &tol_runs {
        for v in [
            r.drift_far_hz_plain,
            r.drift_far_hz_pol_ucb,
            r.drift_far_hz_coinc,
        ]
        .into_iter()
        .flatten()
        {
            if v.is_finite() && v > max_far {
                max_far = v;
            }
        }
    }
    let lf_min = 0.1f64.log10();
    let lf_max = (max_far * 1.6).log10().max(1.2);
    let y_far = |v: f64| -> f64 {
        let frac = (((v.max(0.0) + 0.1).log10() - lf_min) / (lf_max - lf_min)).clamp(0.0, 1.0);
        py0 + ph - 14.0 - frac * (ph - 28.0)
    };
    for &(tv, tl) in &[
        (0.0, "0"),
        (1.0, "1"),
        (10.0, "10"),
        (100.0, "100"),
        (1000.0, "1k"),
    ] {
        if tv > max_far * 1.5 && tv > 10.0 {
            continue;
        }
        let y = y_far(tv);
        let _ = writeln!(
            s,
            r#"<line x1="{px_a}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
            px_a + pw
        );
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{:.1}" text-anchor="end" font-size="10" fill="{MUTED}">{tl}</text>"#,
            px_a - 6.0,
            y + 3.5
        );
    }

    // Panel B: Contact latency (ms)
    let ll_min = 0.2f64.log10();
    let ll_max = 100.0f64.log10();
    let y_lat = |v: f64| -> f64 {
        let frac = ((v.max(0.2).log10() - ll_min) / (ll_max - ll_min)).clamp(0.0, 1.0);
        py0 + ph - 14.0 - frac * (ph - 28.0)
    };
    for &(tv, tl) in &[
        (0.5, "0.5"),
        (1.0, "1"),
        (5.0, "5"),
        (10.0, "10"),
        (25.0, "25"),
        (100.0, "100"),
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

    // Shared x-ticks & ratio = 1.0 convergence boundary on both panels.
    for px in [px_a, px_b] {
        for &(rv, rl) in &[(0.01, "0.01"), (0.1, "0.1"), (0.3, "0.3"), (1.0, "1.0")] {
            if rv < r_min * 0.9 || rv > r_max * 1.1 {
                continue;
            }
            let x = x_panel(px, rv);
            let _ = writeln!(
                s,
                r#"<line x1="{x:.1}" y1="{py0}" x2="{x:.1}" y2="{}" stroke="{GRID}" stroke-width="0.6" stroke-dasharray="2,3"/>"#,
                py0 + ph
            );
            let _ = writeln!(
                s,
                r#"<text x="{x:.1}" y="{}" text-anchor="middle" font-size="10" fill="{MUTED}">{rl}</text>"#,
                py0 + ph + 15.0
            );
        }
        let x1 = x_panel(px, 1.0);
        let _ = writeln!(
            s,
            r#"<line x1="{x1:.1}" y1="{py0}" x2="{x1:.1}" y2="{}" stroke="{CORAL}" stroke-width="1.2" stroke-dasharray="5,3"/>"#,
            py0 + ph
        );
        let _ = writeln!(
            s,
            r#"<text x="{:.1}" y="{:.1}" text-anchor="end" font-size="9.5" font-weight="600" fill="{CORAL}">drift = contact (1.0)</text>"#,
            x1 - 4.0,
            py0 + 16.0
        );
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{}" text-anchor="middle" font-size="11" fill="{TEXT}">Drift-to-contact rate ratio (log scale)</text>"#,
            px + pw * 0.5,
            py0 + ph + 34.0
        );
    }

    let collect = |extract: fn(&SweepRunReport) -> Option<f64>| -> Vec<(f64, f64)> {
        let mut pts: Vec<(f64, f64)> = tol_runs
            .iter()
            .filter_map(|r| Some((r.drift_to_contact_ratio?, extract(r)?)))
            .filter(|(_, y)| y.is_finite())
            .collect();
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        pts
    };

    draw_polyline(
        &mut s,
        collect(|r| r.drift_far_hz_plain)
            .into_iter()
            .map(|(x, y)| (x_panel(px_a, x), y_far(y))),
        CORAL,
        2.1,
        Some("6,3"),
        Some("square"),
    );
    draw_polyline(
        &mut s,
        collect(|r| r.drift_far_hz_pol_ucb)
            .into_iter()
            .map(|(x, y)| (x_panel(px_a, x), y_far(y))),
        TEAL,
        2.6,
        None,
        Some("circle"),
    );
    draw_polyline(
        &mut s,
        collect(|r| r.drift_far_hz_coinc)
            .into_iter()
            .map(|(x, y)| (x_panel(px_a, x), y_far(y))),
        AMBER,
        2.0,
        Some("4,2"),
        Some("diamond"),
    );

    draw_polyline(
        &mut s,
        collect(|r| r.contact_latency_ms_pol_ucb)
            .into_iter()
            .map(|(x, y)| (x_panel(px_b, x), y_lat(y))),
        TEAL,
        2.6,
        None,
        Some("circle"),
    );
    draw_polyline(
        &mut s,
        collect(|r| r.contact_latency_ms_coinc)
            .into_iter()
            .map(|(x, y)| (x_panel(px_b, x), y_lat(y))),
        AMBER,
        2.1,
        Some("4,2"),
        Some("diamond"),
    );

    let ly = 406.0;
    let _ = writeln!(
        s,
        r#"<line x1="68" y1="{ly}" x2="92" y2="{ly}" stroke="{CORAL}" stroke-width="2.1" stroke-dasharray="6,3"/><text x="98" y="{}" font-size="11" fill="{TEXT}">Plain Poisson CUSUM</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="258" y1="{ly}" x2="282" y2="{ly}" stroke="{TEAL}" stroke-width="2.6"/><text x="288" y="{}" font-size="11" fill="{TEXT}">POL-UCB CUSUM (tile=8)</text>"#,
        ly + 4.0
    );
    let _ = writeln!(
        s,
        r#"<line x1="472" y1="{ly}" x2="496" y2="{ly}" stroke="{AMBER}" stroke-width="2.1" stroke-dasharray="4,2"/><text x="502" y="{}" font-size="11" fill="{TEXT}">Same-Pol Grain Coincidence</text>"#,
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
                        r#"<circle cx="{x:.1}" cy="{y:.1}" r="3.8" fill="{color}" stroke="{BG}" stroke-width="1.0"/>"#
                    );
                }
                "square" => {
                    let _ = writeln!(
                        s,
                        r#"<rect x="{:.1}" y="{:.1}" width="6.6" height="6.6" fill="{color}" stroke="{BG}" stroke-width="1.0"/>"#,
                        x - 3.3,
                        y - 3.3
                    );
                }
                _ => {
                    let _ = writeln!(
                        s,
                        r#"<polygon points="{x:.1},{:.1} {:.1},{y:.1} {x:.1},{:.1} {:.1},{y:.1}" fill="{color}" stroke="{BG}" stroke-width="0.9"/>"#,
                        y - 4.4,
                        x + 4.4,
                        y + 4.4,
                        x - 4.4
                    );
                }
            }
        }
    }
}
