use crate::analyze::analyze_capture;
use crate::cli::{AnalyzeArgs, SweepArgs, TriggerEdgeChoice};
use crate::sweep_viz::write_sweep_svgs;
use crate::workbench::{CaptureDossier, SweepDossierSection, write_workbench_html};
use anyhow::{Context, Result, bail};
use evs_dsp::point_process::{
    CoincidenceConfig, CusumMode, StreamingCusumConfig, analyze_harmonic_drive,
    analyze_spatial_coincidence, run_spatial_coincidence_detector, run_streaming_cusum,
    score_alarms, slice_window,
};
use evs_io::read_trial;
use evs_schema::SensorGeometry;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Physical apparatus loading condition (Lo Preti two-stage characterisation).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepCondition {
    FreeAir,
    #[default]
    Membrane,
}

/// Experimental role aligned with `docs/proposal.typ` ("What Makes Touch, Touch?")
/// and the 30 Nov 2026 shaker calibration / piezo benchmark plan (AFFiNE `-qgV8aDMcG`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrialRole {
    /// Mechanical transfer / Embodiment Coefficient run (free air or membrane-loaded).
    #[default]
    Calibration,
    /// Sensitivity benchmark pairing EVS speckle stream with piezoelectric reference.
    PiezoBenchmark,
    /// Background drift only (no discrete contact) — measures false-positive floor under drift.
    DriftOnly,
    /// Discrete contact at minimal background drift — baseline onset latency & detection.
    ContactOnly,
    /// Background drift converging toward contact timescale — tests native reference-reset survival.
    Combined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PocRegime {
    /// Piezo SNR is below threshold (in noise) while EVS tracks drive above threshold.
    EvsAdvantage,
    BothDetect,
    BothInNoise,
    PiezoOnly,
    EvsOnlyNoPiezo,
    CalibrationOnly,
}

/// Native threshold-tolerance outcome for `drift_only`, `contact_only`, and `combined` trials.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToleranceStatus {
    /// Contact detected reliably (>= 80%), low drift FAR, short latency.
    Holds,
    /// Contact still detected or partial, but elevated drift FAR or latency degradation.
    Degrading,
    /// Contact lost (< 50% detection) or swamped by drift false alarms.
    BrokenDown,
    /// Drift-only floor measurement (evaluated via `drift_far_pol_ucb_hz`).
    DriftFloorMeasured,
    /// Calibration or harmonic-sensitivity run without discrete contact triggers.
    SensitivityOrCalibration,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SweepManifest {
    #[serde(default = "default_title")]
    pub title: String,
    /// Fixed contrast-threshold / bias setting identifier held constant across all trials
    /// (proposal invariant: native reference-reset tolerance without adaptive bias retuning).
    pub fixed_contrast_threshold: Option<String>,
    /// Optional verified side-view spatial scale (µm per pixel) used to convert `side_view_px`.
    pub side_view_um_per_px: Option<f64>,
    pub runs: Vec<SweepRunInput>,
}

fn default_title() -> String {
    "Native Threshold Tolerance & Shaker Calibration Sweep".to_owned()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SweepRunInput {
    pub label: String,
    #[serde(default)]
    pub role: TrialRole,
    #[serde(default)]
    pub condition: SweepCondition,
    /// Loading mode (`pressure`, `shear`, etc.); falls back to MCAP `trial.meta.loading_mode`.
    pub loading_mode: Option<String>,
    /// Compliant skin identifier; falls back to MCAP `trial.meta.skin_sample`.
    pub skin_sample: Option<String>,
    /// Contrast-threshold / bias label recorded for this run; checked against fixed invariant.
    pub contrast_threshold: Option<String>,
    /// Shaker / periodic excitation frequency in Hz (used for transfer & harmonic SNR when > 0).
    pub drive_hz: Option<f64>,
    pub drive_vpp: Option<f64>,
    pub drive_offset_v: Option<f64>,
    pub displacement_um: Option<f64>,
    pub side_view_px: Option<f64>,
    /// Background drift rate (e.g. µm/s or Hz) for drift-to-contact timescale convergence.
    pub drift_rate: Option<f64>,
    /// Contact rate (same units as `drift_rate`) for computing `drift_to_contact_ratio`.
    pub contact_rate: Option<f64>,
    /// Explicit drift-to-contact timescale/rate ratio (overrides `drift_rate / contact_rate`).
    pub drift_to_contact_ratio: Option<f64>,
    /// Piezoelectric benchmark voltage / SNR readings.
    pub piezo_vpp_mv: Option<f64>,
    pub piezo_noise_mv: Option<f64>,
    pub piezo_snr: Option<f64>,
    /// Optional MCAP recording path (resolved relative to manifest directory or `~/`).
    pub mcap: Option<PathBuf>,
    /// Trigger edge polarity for external contact-timing stamps (`rising`, `falling`, `both`).
    pub trigger_edge: Option<String>,
    /// Trigger alignment offset in ms (default `0.0`).
    pub trigger_offset_ms: Option<f64>,
    /// Baseline calibration window duration in seconds for streaming `POL-UCB` CUSUM (default `0.8`).
    pub calib_s: Option<f64>,
    pub window_start_s: Option<f64>,
    pub window_end_s: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SweepRunReport {
    pub label: String,
    pub role: TrialRole,
    pub condition: SweepCondition,
    pub loading_mode: Option<String>,
    pub skin_sample: Option<String>,
    pub contrast_threshold: Option<String>,
    pub bias_mismatch_warning: bool,
    pub drive_hz: Option<f64>,
    pub drive_vpp: Option<f64>,
    pub drive_offset_v: Option<f64>,
    pub clip_warning: bool,
    pub displacement_um: Option<f64>,
    pub gain_um_per_v: Option<f64>,
    pub drift_to_contact_ratio: Option<f64>,
    pub piezo_amp_snr: Option<f64>,
    pub n_events: Option<usize>,
    pub n_triggers: Option<usize>,
    pub duration_s: Option<f64>,
    pub mains_overlap_warning: bool,
    /// Pixel reference-reset & circuit diagnostics.
    pub same_pol_fraction: Option<f64>,
    pub lv: Option<f64>,
    /// Unbinned speckle grain geometry (tests pressure vs. shear decorrelation signatures).
    pub speckle_r_half_px: Option<f64>,
    pub g2_same_1px: Option<f64>,
    pub g2_opp_1px: Option<f64>,
    /// Periodic harmonic tracking SNR (linear amplitude scale, comparable to piezo V_sig/V_noise).
    pub evs_raw_amp_snr: Option<f64>,
    pub evs_same_pol_amp_snr: Option<f64>,
    pub evs_coinc_amp_snr: Option<f64>,
    pub evs_best_amp_snr: Option<f64>,
    pub evs_dominant_harmonic: Option<u8>,
    pub evs_rayleigh_z_best: Option<f64>,
    /// Native reference-reset tolerance metrics (against independent contact triggers & drift floor).
    pub contact_det_frac_pol_ucb: Option<f64>,
    pub contact_latency_ms_pol_ucb: Option<f64>,
    pub drift_far_hz_plain: Option<f64>,
    pub drift_far_hz_pol_ucb: Option<f64>,
    pub contact_det_frac_coinc: Option<f64>,
    pub contact_latency_ms_coinc: Option<f64>,
    pub drift_far_hz_coinc: Option<f64>,
    pub poc_regime: PocRegime,
    pub tolerance_status: ToleranceStatus,
}

#[derive(Clone, Debug, Serialize)]
pub struct EmbodimentPair {
    pub drive_hz: f64,
    pub drive_vpp: f64,
    pub free_air_label: String,
    pub membrane_label: String,
    pub d_free_air_um: f64,
    pub d_membrane_um: f64,
    /// Lo Preti Embodiment Coefficient `d_membrane / d_free_air`.
    pub embodiment_coeff: f64,
    pub gain_free_air_um_per_v: f64,
    pub gain_membrane_um_per_v: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct FrequencySummary {
    pub drive_hz: f64,
    pub condition: SweepCondition,
    pub n_runs: usize,
    pub max_displacement_um: Option<f64>,
    pub gain_low_um_per_v: Option<f64>,
    pub gain_high_um_per_v: Option<f64>,
    /// `gain_high / gain_low`: `< 0.85` flags nonlinear saturation / LED-style knee.
    pub compression_ratio: Option<f64>,
    pub min_detectable_evs_um: Option<f64>,
    pub min_detectable_piezo_um: Option<f64>,
    pub poc_advantage_runs: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct LoadingModeSummary {
    pub loading_mode: String,
    pub n_runs: usize,
    pub median_same_pol_fraction: Option<f64>,
    pub median_lv: Option<f64>,
    pub median_r_half_px: Option<f64>,
    pub median_g2_same_1px: Option<f64>,
    pub median_g2_opp_1px: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SweepReport {
    pub title: String,
    pub snr_threshold: f64,
    pub fixed_contrast_threshold: Option<String>,
    /// True iff all runs declaring a contrast threshold share the same fixed setting.
    pub fixed_threshold_consistent: bool,
    pub side_view_um_per_px: Option<f64>,
    pub runs: Vec<SweepRunReport>,
    pub embodiment_pairs: Vec<EmbodimentPair>,
    pub frequency_summaries: Vec<FrequencySummary>,
    pub loading_mode_summaries: Vec<LoadingModeSummary>,
    pub total_poc_advantage_runs: usize,
    /// Lowest drift-to-contact ratio where native reference-reset tolerance degrades or breaks down.
    pub tolerance_breakdown_ratio: Option<f64>,
}

pub fn run(args: &SweepArgs) -> Result<()> {
    if args.print_template {
        println!("{}", manifest_template_json());
        return Ok(());
    }
    let Some(manifest_path) = &args.manifest else {
        bail!("pass a JSON sweep manifest path, or run with --print-template to generate one");
    };
    if !args.snr_threshold.is_finite() || args.snr_threshold <= 0.0 {
        bail!("--snr-threshold must be finite and > 0");
    }

    let raw_json = fs::read_to_string(manifest_path)
        .with_context(|| format!("reading sweep manifest {}", manifest_path.display()))?;
    let manifest: SweepManifest = serde_json::from_str(&raw_json)
        .with_context(|| format!("parsing JSON sweep manifest {}", manifest_path.display()))?;
    if manifest.runs.is_empty() {
        bail!("sweep manifest contains zero runs");
    }

    let base_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let report = evaluate_manifest(&manifest, base_dir, args.snr_threshold, args.trim_start_s)?;
    print_report(&report);

    if let Some(svg_dir) = &args.svg_dir {
        write_sweep_svgs(svg_dir, &report)?;
        println!("\nwrote sweep SVG figures to {}", svg_dir.display());
    }
    if let Some(html_path) = &args.html {
        let mut captures = Vec::new();
        for (idx, item) in manifest.runs.iter().enumerate() {
            if let Some(mcap_rel) = &item.mcap {
                let mcap_path = resolve_mcap_path(base_dir, mcap_rel);
                let an_args = AnalyzeArgs {
                    path: mcap_path,
                    edge: parse_edge_choice(item.trigger_edge.as_deref()),
                    offset_ms: item.trigger_offset_ms.unwrap_or(0.0),
                    calib_start_s: item.window_start_s.unwrap_or(args.trim_start_s).max(0.0),
                    calib_s: item.calib_s.unwrap_or(0.8),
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
                let mut d =
                    CaptureDossier::from_analyze_output(analyze_capture(&an_args, true)?, idx);
                d.label = item.label.clone();
                captures.push(d);
            }
        }
        let calibrated = report
            .runs
            .iter()
            .any(|r| r.displacement_um.is_some_and(|d| d.is_finite() && d > 0.0));
        let subtitle = format!(
            "{} sweep run(s) · {} MCAP deep-dive capture(s) · fixed contrast threshold={}",
            report.runs.len(),
            captures.len(),
            report
                .fixed_contrast_threshold
                .as_deref()
                .unwrap_or("unspecified")
        );
        let title = report.title.clone();
        let sweep_sec = SweepDossierSection::from_report(report.clone());
        write_workbench_html(
            html_path,
            &title,
            &subtitle,
            calibrated,
            captures,
            Some(sweep_sec),
        )?;
        println!(
            "wrote unified interactive HTML workbench to {}",
            html_path.display()
        );
    }
    if let Some(json_path) = &args.json_out {
        if let Some(parent) = json_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(json_path, serde_json::to_string_pretty(&report)?)?;
        println!("wrote sweep JSON report to {}", json_path.display());
    }
    Ok(())
}

pub fn evaluate_manifest(
    manifest: &SweepManifest,
    base_dir: &Path,
    snr_threshold: f64,
    trim_start_s: f64,
) -> Result<SweepReport> {
    let mut run_reports = Vec::with_capacity(manifest.runs.len());
    let mut observed_thresholds: BTreeSet<String> = BTreeSet::new();

    for item in &manifest.runs {
        if let Some(f) = item.drive_hz
            && (!f.is_finite() || f <= 0.0)
        {
            bail!("run '{}' has invalid drive_hz={f}", item.label);
        }

        let displacement_um = item
            .displacement_um
            .or_else(|| Some(item.side_view_px? * manifest.side_view_um_per_px?));
        let gain_um_per_v = match (displacement_um, item.drive_vpp) {
            (Some(d), Some(v)) if v > 0.0 => Some(d / v),
            _ => None,
        };
        let clip_warning = match (item.drive_offset_v, item.drive_vpp) {
            (Some(off), Some(vpp)) => {
                let lo = off - 0.5 * vpp;
                let hi = off + 0.5 * vpp;
                lo < -1e-6 || hi > 1.0 + 1e-6
            }
            _ => false,
        };
        let drift_to_contact_ratio = item.drift_to_contact_ratio.or_else(|| {
            let dr = item.drift_rate?;
            let cr = item.contact_rate?;
            (cr > 0.0).then_some(dr / cr)
        });
        let piezo_amp_snr = item.piezo_snr.or_else(|| {
            let sig = item.piezo_vpp_mv?;
            let noise = item.piezo_noise_mv?;
            (noise > 0.0).then_some(sig / noise)
        });

        let mains_overlap_default = item.drive_hz.is_some_and(|f| {
            [50.0, 100.0, 150.0, 200.0]
                .iter()
                .any(|&m| (f - m).abs() < 2.0 || (2.0 * f - m).abs() < 2.0)
        });

        let mut loading_mode = item.loading_mode.clone();
        let mut skin_sample = item.skin_sample.clone();
        let mut contrast_threshold = item
            .contrast_threshold
            .clone()
            .or_else(|| manifest.fixed_contrast_threshold.clone());

        let mut n_events = None;
        let mut n_triggers = None;
        let mut duration_s = None;
        let mut mains_overlap_warning = mains_overlap_default;
        let mut same_pol_fraction = None;
        let mut lv = None;
        let mut speckle_r_half_px = None;
        let mut g2_same_1px = None;
        let mut g2_opp_1px = None;
        let mut evs_raw_amp_snr = None;
        let mut evs_same_pol_amp_snr = None;
        let mut evs_coinc_amp_snr = None;
        let mut evs_best_amp_snr = None;
        let mut evs_dominant_harmonic = None;
        let mut evs_rayleigh_z_best = None;

        let mut contact_det_frac_pol_ucb = None;
        let mut contact_latency_ms_pol_ucb = None;
        let mut drift_far_hz_plain = None;
        let mut drift_far_hz_pol_ucb = None;
        let mut contact_det_frac_coinc = None;
        let mut contact_latency_ms_coinc = None;
        let mut drift_far_hz_coinc = None;

        if let Some(mcap_rel) = &item.mcap {
            let mcap_path = resolve_mcap_path(base_dir, mcap_rel);
            let trial = read_trial(&mcap_path).with_context(|| {
                format!(
                    "reading MCAP for run '{}' at {}",
                    item.label,
                    mcap_path.display()
                )
            })?;

            if loading_mode.is_none() {
                loading_mode = trial.meta.loading_mode.as_ref().map(|m| match m {
                    evs_schema::LoadingMode::Pressure => "pressure".to_owned(),
                    evs_schema::LoadingMode::Shear => "shear".to_owned(),
                    evs_schema::LoadingMode::Custom(s) => s.clone(),
                });
            }
            if skin_sample.is_none() {
                skin_sample = trial.meta.skin_sample.clone();
            }
            if let Some(sensor) = &trial.meta.sensor
                && item.contrast_threshold.is_none()
                && let Some(ct) = sensor
                    .contrast_threshold_setting_verbatim
                    .as_ref()
                    .or(sensor.biases_verbatim.as_ref())
            {
                contrast_threshold = Some(ct.clone());
            }

            if let (Some(first), Some(last)) = (trial.events.first(), trial.events.last()) {
                let geometry = trial
                    .meta
                    .sensor
                    .as_ref()
                    .and_then(|s| s.geometry)
                    .unwrap_or(SensorGeometry {
                        width: 1280,
                        height: 720,
                    });
                let t0 = first.t_sensor_us;
                let t_end = last.t_sensor_us;
                let start_off_s = item.window_start_s.unwrap_or(trim_start_s).max(0.0);
                let lo = t0.saturating_add((start_off_s * 1e6).round() as u64);
                let hi = match item.window_end_s {
                    Some(end_s) if end_s > start_off_s => {
                        t0.saturating_add((end_s * 1e6).round() as u64).min(t_end)
                    }
                    _ => t_end,
                };
                let seg = slice_window(&trial.events, lo, hi);
                n_events = Some(seg.len());
                duration_s = Some(hi.saturating_sub(lo) as f64 * 1e-6);

                // 1. Harmonic periodic drive metrics (when drive_hz is specified).
                if let Some(drive_hz) = item.drive_hz {
                    let h = analyze_harmonic_drive(&trial.events, geometry, drive_hz, lo, hi);
                    mains_overlap_warning = h.mains_overlap_warning;
                    same_pol_fraction = opt_finite(h.same_pol_fraction);
                    lv = opt_finite(h.lv);
                    evs_raw_amp_snr = opt_finite(h.raw.amp_snr_best);
                    evs_same_pol_amp_snr = opt_finite(h.same_pol.amp_snr_best);
                    evs_coinc_amp_snr = opt_finite(h.coincidence.amp_snr_best);
                    evs_best_amp_snr = opt_finite(h.best_evs_amp_snr);
                    evs_dominant_harmonic = Some(if h.same_pol.amp_snr_best.is_finite() {
                        h.same_pol.dominant_harmonic
                    } else {
                        h.raw.dominant_harmonic
                    });
                    let z_best = [
                        h.same_pol.rayleigh_z_f1,
                        h.same_pol.rayleigh_z_f2,
                        h.coincidence.rayleigh_z_f1,
                        h.coincidence.rayleigh_z_f2,
                    ]
                    .into_iter()
                    .filter(|z| z.is_finite())
                    .fold(f64::NAN, |a, b| if !a.is_finite() || b > a { b } else { a });
                    evs_rayleigh_z_best = opt_finite(z_best);
                } else {
                    let summary = evs_dsp::point_process::analyze_pixel_process(
                        seg,
                        geometry,
                        Some(hi.saturating_sub(lo)),
                    );
                    same_pol_fraction = opt_finite(summary.polarity.same_pol_fraction);
                    lv = opt_finite(summary.iei.lv);
                }

                // 2. Unbinned speckle grain geometry g^(2)(r; 500 us) for pressure vs. shear separation.
                let g2_stride = (seg.len() / 120_000).max(1);
                let g2 =
                    analyze_spatial_coincidence(&trial.events, geometry, lo, hi, 500, g2_stride);
                speckle_r_half_px = g2.half_excess_radius_px;
                if let Some(b0) = g2.bins.first() {
                    g2_same_1px = opt_finite(b0.g2_same_pol);
                    g2_opp_1px = opt_finite(b0.g2_opp_pol);
                }

                // 3. Contact-timing & drift-tolerance evaluation (proposal core metrics).
                let edge_choice = parse_edge_choice(item.trigger_edge.as_deref());
                let offset_us = (item.trigger_offset_ms.unwrap_or(0.0) * 1_000.0).round() as i64;
                let anchors_us: Vec<u64> = trial
                    .triggers
                    .iter()
                    .filter(|tr| match edge_choice {
                        TriggerEdgeChoice::Rising => tr.rising,
                        TriggerEdgeChoice::Falling => !tr.rising,
                        TriggerEdgeChoice::Both => true,
                    })
                    .filter_map(|tr| u64::try_from(tr.t_sensor_us as i64 + offset_us).ok())
                    .filter(|&ts| ts >= lo && ts <= hi)
                    .collect();
                n_triggers = Some(anchors_us.len());

                let evaluate_tolerance = matches!(
                    item.role,
                    TrialRole::DriftOnly | TrialRole::ContactOnly | TrialRole::Combined
                ) || !anchors_us.is_empty();

                if evaluate_tolerance {
                    let cal_s = item.calib_s.unwrap_or(0.8).max(0.1);
                    let cal_lo = lo;
                    let cal_hi = cal_lo.saturating_add((cal_s * 1e6).round() as u64).min(hi);
                    if hi > cal_hi {
                        let base_cfg = StreamingCusumConfig {
                            tile_px: 8,
                            calib_start_us: cal_lo,
                            calib_end_us: cal_hi,
                            eval_start_us: cal_hi,
                            rate_ratio: 2.0,
                            threshold: 8.0,
                            min_calib_events: 10,
                            reset_on_alarm: true,
                            refractory_us: 10_000,
                            mode: CusumMode::PlainPoisson,
                        };
                        let r_plain = run_streaming_cusum(&trial.events, geometry, base_cfg);
                        let r_pol = run_streaming_cusum(
                            &trial.events,
                            geometry,
                            StreamingCusumConfig {
                                mode: CusumMode::PolarityCoherentUcb {
                                    fano_window_us: 10_000,
                                    ucb_z: 2.0,
                                },
                                ..base_cfg
                            },
                        );
                        let r_coinc = run_spatial_coincidence_detector(
                            &trial.events,
                            geometry,
                            CoincidenceConfig {
                                tile_px: 8,
                                coincidence_us: 500,
                                min_distinct_pixels: 5,
                                eval_start_us: cal_hi,
                                refractory_us: 10_000,
                                same_polarity_only: true,
                            },
                        );

                        let drift_intervals: Vec<(u64, u64)> =
                            if item.role == TrialRole::DriftOnly || anchors_us.is_empty() {
                                vec![(cal_hi, hi)]
                            } else {
                                let mut ivs = Vec::new();
                                for &anc in &anchors_us {
                                    let qlo = anc.saturating_sub(600_000).max(cal_hi);
                                    let qhi = anc.saturating_sub(100_000);
                                    if qhi > qlo {
                                        ivs.push((qlo, qhi));
                                    }
                                }
                                ivs
                            };

                        let s_plain =
                            score_alarms(&r_plain.alarms, &anchors_us, 200_000, &drift_intervals);
                        let s_pol =
                            score_alarms(&r_pol.alarms, &anchors_us, 200_000, &drift_intervals);
                        let s_coinc =
                            score_alarms(&r_coinc.alarms, &anchors_us, 200_000, &drift_intervals);

                        drift_far_hz_plain = opt_finite(s_plain.quiet_far_hz);
                        drift_far_hz_pol_ucb = opt_finite(s_pol.quiet_far_hz);
                        drift_far_hz_coinc = opt_finite(s_coinc.quiet_far_hz);
                        if !anchors_us.is_empty() {
                            contact_det_frac_pol_ucb = opt_finite(s_pol.detection_frac);
                            contact_latency_ms_pol_ucb = opt_finite(s_pol.median_latency_ms);
                            contact_det_frac_coinc = opt_finite(s_coinc.detection_frac);
                            contact_latency_ms_coinc = opt_finite(s_coinc.median_latency_ms);
                        }
                    }
                }
            }
        }

        if let Some(ct) = &contrast_threshold {
            observed_thresholds.insert(ct.clone());
        }
        let bias_mismatch_warning = match (&manifest.fixed_contrast_threshold, &contrast_threshold)
        {
            (Some(expected), Some(actual)) => expected != actual,
            _ => false,
        };

        let poc_regime = classify_poc_regime(piezo_amp_snr, evs_best_amp_snr, snr_threshold);
        let tolerance_status = classify_tolerance_status(
            item.role,
            contact_det_frac_pol_ucb,
            contact_latency_ms_pol_ucb,
            drift_far_hz_pol_ucb,
        );

        run_reports.push(SweepRunReport {
            label: item.label.clone(),
            role: item.role,
            condition: item.condition,
            loading_mode,
            skin_sample,
            contrast_threshold,
            bias_mismatch_warning,
            drive_hz: item.drive_hz,
            drive_vpp: item.drive_vpp,
            drive_offset_v: item.drive_offset_v,
            clip_warning,
            displacement_um,
            gain_um_per_v,
            drift_to_contact_ratio,
            piezo_amp_snr,
            n_events,
            n_triggers,
            duration_s,
            mains_overlap_warning,
            same_pol_fraction,
            lv,
            speckle_r_half_px,
            g2_same_1px,
            g2_opp_1px,
            evs_raw_amp_snr,
            evs_same_pol_amp_snr,
            evs_coinc_amp_snr,
            evs_best_amp_snr,
            evs_dominant_harmonic,
            evs_rayleigh_z_best,
            contact_det_frac_pol_ucb,
            contact_latency_ms_pol_ucb,
            drift_far_hz_plain,
            drift_far_hz_pol_ucb,
            contact_det_frac_coinc,
            contact_latency_ms_coinc,
            drift_far_hz_coinc,
            poc_regime,
            tolerance_status,
        });
    }

    let fixed_threshold_consistent =
        observed_thresholds.len() <= 1 && !run_reports.iter().any(|r| r.bias_mismatch_warning);
    let embodiment_pairs = compute_embodiment_pairs(&run_reports);
    let frequency_summaries = compute_frequency_summaries(&run_reports, snr_threshold);
    let loading_mode_summaries = compute_loading_mode_summaries(&run_reports);
    let total_poc_advantage_runs = run_reports
        .iter()
        .filter(|r| r.poc_regime == PocRegime::EvsAdvantage)
        .count();
    let tolerance_breakdown_ratio = run_reports
        .iter()
        .filter(|r| {
            matches!(
                r.tolerance_status,
                ToleranceStatus::Degrading | ToleranceStatus::BrokenDown
            )
        })
        .filter_map(|r| r.drift_to_contact_ratio)
        .filter(|v| v.is_finite())
        .reduce(f64::min);

    Ok(SweepReport {
        title: manifest.title.clone(),
        snr_threshold,
        fixed_contrast_threshold: manifest.fixed_contrast_threshold.clone(),
        fixed_threshold_consistent,
        side_view_um_per_px: manifest.side_view_um_per_px,
        runs: run_reports,
        embodiment_pairs,
        frequency_summaries,
        loading_mode_summaries,
        total_poc_advantage_runs,
        tolerance_breakdown_ratio,
    })
}

fn parse_edge_choice(raw: Option<&str>) -> TriggerEdgeChoice {
    match raw.map(str::to_ascii_lowercase).as_deref() {
        Some("falling") => TriggerEdgeChoice::Falling,
        Some("both") => TriggerEdgeChoice::Both,
        _ => TriggerEdgeChoice::Rising,
    }
}

fn opt_finite(v: f64) -> Option<f64> {
    v.is_finite().then_some(v)
}

fn resolve_mcap_path(base_dir: &Path, raw: &Path) -> PathBuf {
    if let Some(s) = raw.to_str()
        && let Some(rest) = s.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        base_dir.join(raw)
    }
}

fn classify_poc_regime(piezo_snr: Option<f64>, evs_snr: Option<f64>, threshold: f64) -> PocRegime {
    match (piezo_snr, evs_snr) {
        (Some(p), Some(e)) => match (p >= threshold, e >= threshold) {
            (false, true) => PocRegime::EvsAdvantage,
            (true, true) => PocRegime::BothDetect,
            (false, false) => PocRegime::BothInNoise,
            (true, false) => PocRegime::PiezoOnly,
        },
        (None, Some(_)) => PocRegime::EvsOnlyNoPiezo,
        _ => PocRegime::CalibrationOnly,
    }
}

fn classify_tolerance_status(
    role: TrialRole,
    det_frac: Option<f64>,
    lat_ms: Option<f64>,
    drift_far_hz: Option<f64>,
) -> ToleranceStatus {
    match role {
        TrialRole::DriftOnly => {
            if drift_far_hz.is_some() {
                ToleranceStatus::DriftFloorMeasured
            } else {
                ToleranceStatus::SensitivityOrCalibration
            }
        }
        TrialRole::ContactOnly | TrialRole::Combined => {
            let Some(det) = det_frac else {
                return ToleranceStatus::SensitivityOrCalibration;
            };
            let far = drift_far_hz.unwrap_or(0.0);
            let lat = lat_ms.unwrap_or(0.0);
            if det < 0.5 || far > 100.0 {
                ToleranceStatus::BrokenDown
            } else if det < 0.8 || far > 5.0 || lat > 25.0 {
                ToleranceStatus::Degrading
            } else {
                ToleranceStatus::Holds
            }
        }
        TrialRole::Calibration | TrialRole::PiezoBenchmark => {
            ToleranceStatus::SensitivityOrCalibration
        }
    }
}

fn compute_embodiment_pairs(runs: &[SweepRunReport]) -> Vec<EmbodimentPair> {
    let mut pairs = Vec::new();
    for air in runs
        .iter()
        .filter(|r| r.condition == SweepCondition::FreeAir)
    {
        let (Some(f_air), Some(v_air), Some(d_air)) =
            (air.drive_hz, air.drive_vpp, air.displacement_um)
        else {
            continue;
        };
        if v_air <= 0.0 || d_air <= 0.0 {
            continue;
        }
        if let Some(mem) = runs.iter().find(|m| {
            m.condition == SweepCondition::Membrane
                && m.drive_hz
                    .is_some_and(|fm| (fm - f_air).abs() <= 0.01 * f_air.max(1.0))
                && m.drive_vpp
                    .is_some_and(|vm| (vm - v_air).abs() <= 0.02 * v_air.max(1e-6))
                && m.displacement_um.is_some_and(|dm| dm > 0.0)
        }) && let (Some(v_mem), Some(d_mem)) = (mem.drive_vpp, mem.displacement_um)
        {
            pairs.push(EmbodimentPair {
                drive_hz: f_air,
                drive_vpp: v_air,
                free_air_label: air.label.clone(),
                membrane_label: mem.label.clone(),
                d_free_air_um: d_air,
                d_membrane_um: d_mem,
                embodiment_coeff: d_mem / d_air,
                gain_free_air_um_per_v: d_air / v_air,
                gain_membrane_um_per_v: d_mem / v_mem,
            });
        }
    }
    pairs.sort_by(|a, b| {
        a.drive_hz
            .total_cmp(&b.drive_hz)
            .then_with(|| a.drive_vpp.total_cmp(&b.drive_vpp))
    });
    pairs
}

fn compute_frequency_summaries(
    runs: &[SweepRunReport],
    snr_threshold: f64,
) -> Vec<FrequencySummary> {
    let mut groups: BTreeMap<(i64, SweepCondition), Vec<&SweepRunReport>> = BTreeMap::new();
    for r in runs {
        let Some(hz) = r.drive_hz else {
            continue;
        };
        let key = ((hz * 100.0).round() as i64, r.condition);
        groups.entry(key).or_default().push(r);
    }

    let mut out = Vec::with_capacity(groups.len());
    for ((fk, cond), grp) in groups {
        let max_displacement_um = grp
            .iter()
            .filter_map(|r| r.displacement_um)
            .filter(|d| d.is_finite())
            .reduce(f64::max);

        let mut vd: Vec<(f64, f64)> = grp
            .iter()
            .filter_map(|r| Some((r.drive_vpp?, r.displacement_um?)))
            .filter(|&(v, d)| v > 0.0 && d.is_finite())
            .collect();
        vd.sort_by(|a, b| a.0.total_cmp(&b.0));
        let gain_low = vd.first().map(|&(v, d)| d / v);
        let gain_high = vd.last().map(|&(v, d)| d / v);
        let compression_ratio = match (gain_low, gain_high) {
            (Some(gl), Some(gh)) if vd.len() >= 2 && gl > 0.0 => Some(gh / gl),
            _ => None,
        };

        let min_detectable_evs_um = grp
            .iter()
            .filter(|r| r.evs_best_amp_snr.is_some_and(|s| s >= snr_threshold))
            .filter_map(|r| r.displacement_um)
            .reduce(f64::min);
        let min_detectable_piezo_um = grp
            .iter()
            .filter(|r| r.piezo_amp_snr.is_some_and(|s| s >= snr_threshold))
            .filter_map(|r| r.displacement_um)
            .reduce(f64::min);
        let poc_advantage_runs = grp
            .iter()
            .filter(|r| r.poc_regime == PocRegime::EvsAdvantage)
            .count();

        out.push(FrequencySummary {
            drive_hz: fk as f64 / 100.0,
            condition: cond,
            n_runs: grp.len(),
            max_displacement_um,
            gain_low_um_per_v: gain_low,
            gain_high_um_per_v: gain_high,
            compression_ratio,
            min_detectable_evs_um,
            min_detectable_piezo_um,
            poc_advantage_runs,
        });
    }
    out
}

fn compute_loading_mode_summaries(runs: &[SweepRunReport]) -> Vec<LoadingModeSummary> {
    let mut groups: BTreeMap<String, Vec<&SweepRunReport>> = BTreeMap::new();
    for r in runs {
        let Some(mode) = &r.loading_mode else {
            continue;
        };
        groups.entry(mode.clone()).or_default().push(r);
    }
    groups
        .into_iter()
        .map(|(mode, grp)| LoadingModeSummary {
            loading_mode: mode,
            n_runs: grp.len(),
            median_same_pol_fraction: opt_median(grp.iter().filter_map(|r| r.same_pol_fraction)),
            median_lv: opt_median(grp.iter().filter_map(|r| r.lv)),
            median_r_half_px: opt_median(grp.iter().filter_map(|r| r.speckle_r_half_px)),
            median_g2_same_1px: opt_median(grp.iter().filter_map(|r| r.g2_same_1px)),
            median_g2_opp_1px: opt_median(grp.iter().filter_map(|r| r.g2_opp_1px)),
        })
        .collect()
}

fn opt_median<I: Iterator<Item = f64>>(iter: I) -> Option<f64> {
    let mut v: Vec<f64> = iter.filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let mid = v.len() / 2;
    if v.len() % 2 == 1 {
        Some(v[mid])
    } else {
        Some(0.5 * (v[mid - 1] + v[mid]))
    }
}

fn print_report(report: &SweepReport) {
    println!(
        "=== {} | {} runs | fixed_threshold_ok={} | PoC hits={} | breakdown_ratio={} ===",
        report.title,
        report.runs.len(),
        report.fixed_threshold_consistent,
        report.total_poc_advantage_runs,
        fmt_opt(report.tolerance_breakdown_ratio, 2),
    );
    println!("\n[1] Per-run calibration, harmonic SNR & native tolerance metrics:");
    println!(
        "  {:<20} {:<10} {:>5} {:>6} {:>6} | {:>5} {:>5} {:>5} | {:>5} {:>6} {:>7} | flags",
        "label",
        "role",
        "f(Hz)",
        "d(um)",
        "r_dc",
        "Piezo",
        "SameP",
        "Coinc",
        "det%",
        "lat_ms",
        "FAR_pol"
    );
    for r in &report.runs {
        let mut flags = Vec::new();
        if r.bias_mismatch_warning {
            flags.push("BIAS_MISMATCH");
        }
        if r.clip_warning {
            flags.push("CLIP>0-1V");
        }
        if r.mains_overlap_warning {
            flags.push("MAINS");
        }
        if r.poc_regime == PocRegime::EvsAdvantage {
            flags.push("POC_ADV");
        }
        if matches!(
            r.tolerance_status,
            ToleranceStatus::Holds | ToleranceStatus::Degrading | ToleranceStatus::BrokenDown
        ) {
            flags.push(match r.tolerance_status {
                ToleranceStatus::Holds => "TOL_HOLDS",
                ToleranceStatus::Degrading => "TOL_DEGRADING",
                ToleranceStatus::BrokenDown => "TOL_BROKEN",
                _ => "",
            });
        }
        println!(
            "  {:<20} {:<10} {:>5} {:>6} {:>6} | {:>5} {:>5} {:>5} | {:>5} {:>6} {:>7} | {}",
            r.label,
            match r.role {
                TrialRole::Calibration => "calib",
                TrialRole::PiezoBenchmark => "piezo_poc",
                TrialRole::DriftOnly => "drift_only",
                TrialRole::ContactOnly => "contact",
                TrialRole::Combined => "combined",
            },
            fmt_opt(r.drive_hz, 1),
            fmt_opt(r.displacement_um, 2),
            fmt_opt(r.drift_to_contact_ratio, 2),
            fmt_opt(r.piezo_amp_snr, 1),
            fmt_opt(r.evs_same_pol_amp_snr, 1),
            fmt_opt(r.evs_coinc_amp_snr, 1),
            fmt_opt(r.contact_det_frac_pol_ucb.map(|v| v * 100.0), 0),
            fmt_opt(r.contact_latency_ms_pol_ucb, 2),
            fmt_opt(r.drift_far_hz_pol_ucb, 2),
            flags.join(","),
        );
    }

    if !report.embodiment_pairs.is_empty() {
        println!("\n[2] Lo Preti Embodiment Coefficient EC(f) = d_membrane / d_free_air:");
        println!("  f(Hz)    Vpp   d_air(um)   d_mem(um)    EC(f)   gain_air  gain_mem (um/V)");
        for p in &report.embodiment_pairs {
            println!(
                "  {:5.1}  {:5.2}  {:10.2}  {:10.2}  {:7.3}  {:9.2}  {:8.2}",
                p.drive_hz,
                p.drive_vpp,
                p.d_free_air_um,
                p.d_membrane_um,
                p.embodiment_coeff,
                p.gain_free_air_um_per_v,
                p.gain_membrane_um_per_v,
            );
        }
    }

    if !report.loading_mode_summaries.is_empty() {
        println!("\n[3] Loading-mode speckle signature summary (pressure vs. shear):");
        println!("  mode        runs  P(same_pol)     Lv   r_half(px)  g2_same(1px)  g2_opp(1px)");
        for lm in &report.loading_mode_summaries {
            println!(
                "  {:<10}  {:4}  {:>11}  {:>5}  {:>10}  {:>12}  {:>11}",
                lm.loading_mode,
                lm.n_runs,
                fmt_opt(lm.median_same_pol_fraction, 3),
                fmt_opt(lm.median_lv, 3),
                fmt_opt(lm.median_r_half_px, 2),
                fmt_opt(lm.median_g2_same_1px, 2),
                fmt_opt(lm.median_g2_opp_1px, 2),
            );
        }
    }

    if !report.frequency_summaries.is_empty() {
        println!("\n[4] Frequency operating-range & nonlinearity summary:");
        println!(
            "  f(Hz)  cond      runs  max_d(um)  gain_lo  gain_hi  comp_rat  LoD_EVS  LoD_Piezo  PoC_hits"
        );
        for fs in &report.frequency_summaries {
            println!(
                "  {:5.1}  {:<8}  {:4}  {:>9}  {:>7}  {:>7}  {:>8}  {:>7}  {:>9}  {:>8}",
                fs.drive_hz,
                match fs.condition {
                    SweepCondition::FreeAir => "free_air",
                    SweepCondition::Membrane => "membrane",
                },
                fs.n_runs,
                fmt_opt(fs.max_displacement_um, 2),
                fmt_opt(fs.gain_low_um_per_v, 1),
                fmt_opt(fs.gain_high_um_per_v, 1),
                fmt_opt(fs.compression_ratio, 2),
                fmt_opt(fs.min_detectable_evs_um, 2),
                fmt_opt(fs.min_detectable_piezo_um, 2),
                fs.poc_advantage_runs,
            );
        }
    }
}

fn fmt_opt(val: Option<f64>, prec: usize) -> String {
    match val {
        Some(v) if v.is_finite() => format!("{v:.prec$}"),
        _ => "-".to_owned(),
    }
}

fn manifest_template_json() -> &'static str {
    r#"{
  "title": "Native Threshold Tolerance & Shaker Calibration Sweep",
  "fixed_contrast_threshold": "EVK4-high-sens-v1",
  "side_view_um_per_px": 1.0,
  "runs": [
    {
      "label": "10Hz-0.5V-air",
      "role": "calibration",
      "condition": "free_air",
      "drive_hz": 10.0,
      "drive_vpp": 0.50,
      "drive_offset_v": 0.50,
      "side_view_px": 15.0
    },
    {
      "label": "10Hz-0.5V-mem",
      "role": "piezo_benchmark",
      "condition": "membrane",
      "loading_mode": "pressure",
      "skin_sample": "silicone-A",
      "drive_hz": 10.0,
      "drive_vpp": 0.50,
      "drive_offset_v": 0.50,
      "side_view_px": 11.2,
      "piezo_vpp_mv": 18.0,
      "piezo_noise_mv": 2.0,
      "mcap": "path/to/10Hz-0.5V-mem.mcap"
    },
    {
      "label": "combined-ratio-0.1",
      "role": "combined",
      "condition": "membrane",
      "loading_mode": "pressure",
      "skin_sample": "silicone-A",
      "drift_rate": 10.0,
      "contact_rate": 100.0,
      "displacement_um": 12.0,
      "trigger_edge": "rising",
      "calib_s": 0.8,
      "mcap": "path/to/combined-r01.mcap"
    }
  ]
}"#
}

#[cfg(test)]
mod tests {
    use super::*;
    use evs_io::TrialWriter;
    use evs_schema::{EventCd, TrialMeta, TriggerEvent};

    fn write_modulated_trial(path: &Path, drive_hz: f64, burst_pixels: u16) -> Result<()> {
        let mut meta = TrialMeta::new("sweep-unit-test", "2026-12-01T00:00:00Z");
        meta.sensor = Some(evs_schema::SensorConfig {
            geometry: Some(SensorGeometry {
                width: 32,
                height: 32,
            }),
            contrast_threshold_setting_verbatim: Some("fixed-ct-1".to_owned()),
            ..Default::default()
        });
        let mut writer = TrialWriter::create_with_overwrite(path, &meta, true)?;

        let mut events = Vec::new();
        let mut seed = 0x5EED_CAFE_u64;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for px in 0..64u16 {
            let x = px % 16;
            let y = px / 16;
            let mut t = 5_000 + (next_u64() % 40_000);
            let mut pol = px % 2 == 0;
            while t < 2_000_000 {
                events.push(EventCd {
                    t_sensor_us: t,
                    x,
                    y,
                    polarity: pol,
                });
                pol = !pol;
                t += 60_000 + (next_u64() % 80_000);
            }
        }
        let half_period_us = (0.5e6 / drive_hz).round() as u64;
        let n_half = (2_000_000 / half_period_us).max(1);
        for k in 0..n_half {
            let t_peak = half_period_us / 2 + k * half_period_us;
            let pol = k % 2 == 0;
            for p in 0..burst_pixels {
                let x = 2 + (p % 4);
                let y = 2 + (p / 4);
                let jit = next_u64() % 150;
                events.push(EventCd {
                    t_sensor_us: t_peak + jit,
                    x,
                    y,
                    polarity: pol,
                });
                events.push(EventCd {
                    t_sensor_us: t_peak + jit + 350,
                    x,
                    y,
                    polarity: pol,
                });
            }
        }
        events.sort_by_key(|e| e.t_sensor_us);
        writer.write_events(&events)?;
        writer.finish("{}")?;
        Ok(())
    }

    fn write_combined_contact_trial(path: &Path, loading: evs_schema::LoadingMode) -> Result<()> {
        let mut meta = TrialMeta::new("combined-unit-test", "2026-12-01T00:00:00Z");
        meta.loading_mode = Some(loading);
        meta.sensor = Some(evs_schema::SensorConfig {
            geometry: Some(SensorGeometry {
                width: 32,
                height: 32,
            }),
            contrast_threshold_setting_verbatim: Some("fixed-ct-1".to_owned()),
            ..Default::default()
        });
        let mut writer = TrialWriter::create_with_overwrite(path, &meta, true)?;

        let mut events = Vec::new();
        // Low alternating baseline chatter across tile (0,0) (0..3s).
        for px in 0..16u16 {
            let x = px % 8;
            let y = px / 8;
            for k in 0..30u64 {
                events.push(EventCd {
                    t_sensor_us: 10_000 + k * 100_000 + u64::from(px) * 1_100,
                    x,
                    y,
                    polarity: k % 2 == 0,
                });
            }
        }
        // Two discrete contact bursts at t=1.6s and t=2.4s (same-pol monotonic grain staircase).
        let triggers = vec![
            TriggerEvent {
                t_sensor_us: 1_600_000,
                rising: true,
                id: 0,
            },
            TriggerEvent {
                t_sensor_us: 2_400_000,
                rising: true,
                id: 0,
            },
        ];
        for &anc in &[1_600_000u64, 2_400_000u64] {
            for step in 0..12u64 {
                for p in 0..6u16 {
                    events.push(EventCd {
                        t_sensor_us: anc + 1_000 + step * 350 + u64::from(p) * 30,
                        x: 1 + (p % 3),
                        y: 1 + (p / 3),
                        polarity: true,
                    });
                }
            }
        }
        events.sort_by_key(|e| e.t_sensor_us);
        writer.write_events(&events)?;
        writer.write_triggers(&triggers)?;
        writer.finish("{}")?;
        Ok(())
    }

    #[test]
    fn evaluate_manifest_checks_ec_poc_fixed_threshold_and_tolerance_survival() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("speckle-rec-sweep-test-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let mcap_hi = dir.join("10hz_hi.mcap");
        let mcap_lo = dir.join("10hz_lo.mcap");
        let mcap_comb = dir.join("combined_pressure.mcap");
        write_modulated_trial(&mcap_hi, 10.0, 8)?;
        write_modulated_trial(&mcap_lo, 10.0, 6)?;
        write_combined_contact_trial(&mcap_comb, evs_schema::LoadingMode::Pressure)?;

        let manifest = SweepManifest {
            title: "Unit-Test Research-Aligned Sweep".to_owned(),
            fixed_contrast_threshold: Some("fixed-ct-1".to_owned()),
            side_view_um_per_px: Some(1.5),
            runs: vec![
                SweepRunInput {
                    label: "10Hz-0.5V-air".to_owned(),
                    role: TrialRole::Calibration,
                    condition: SweepCondition::FreeAir,
                    loading_mode: None,
                    skin_sample: None,
                    contrast_threshold: None,
                    drive_hz: Some(10.0),
                    drive_vpp: Some(0.5),
                    drive_offset_v: Some(0.5),
                    displacement_um: None,
                    side_view_px: Some(10.0), // 15.0 um
                    drift_rate: None,
                    contact_rate: None,
                    drift_to_contact_ratio: None,
                    piezo_vpp_mv: None,
                    piezo_noise_mv: None,
                    piezo_snr: None,
                    mcap: None,
                    trigger_edge: None,
                    trigger_offset_ms: None,
                    calib_s: None,
                    window_start_s: None,
                    window_end_s: None,
                },
                SweepRunInput {
                    label: "10Hz-0.5V-mem".to_owned(),
                    role: TrialRole::PiezoBenchmark,
                    condition: SweepCondition::Membrane,
                    loading_mode: Some("pressure".to_owned()),
                    skin_sample: Some("silicone-A".to_owned()),
                    contrast_threshold: None,
                    drive_hz: Some(10.0),
                    drive_vpp: Some(0.5),
                    drive_offset_v: Some(0.5),
                    displacement_um: None,
                    side_view_px: Some(8.0), // 12.0 um -> EC = 0.80
                    drift_rate: None,
                    contact_rate: None,
                    drift_to_contact_ratio: None,
                    piezo_vpp_mv: Some(16.0),
                    piezo_noise_mv: Some(2.0), // Piezo SNR = 8.0
                    piezo_snr: None,
                    mcap: Some(mcap_hi),
                    trigger_edge: None,
                    trigger_offset_ms: None,
                    calib_s: None,
                    window_start_s: None,
                    window_end_s: None,
                },
                SweepRunInput {
                    label: "10Hz-0.05V-mem".to_owned(),
                    role: TrialRole::PiezoBenchmark,
                    condition: SweepCondition::Membrane,
                    loading_mode: Some("pressure".to_owned()),
                    skin_sample: Some("silicone-A".to_owned()),
                    contrast_threshold: None,
                    drive_hz: Some(10.0),
                    drive_vpp: Some(0.05),
                    drive_offset_v: Some(0.5),
                    displacement_um: Some(1.2),
                    side_view_px: None,
                    drift_rate: None,
                    contact_rate: None,
                    drift_to_contact_ratio: None,
                    piezo_vpp_mv: Some(2.2),
                    piezo_noise_mv: Some(2.0), // Piezo SNR = 1.1 (in noise!)
                    piezo_snr: None,
                    mcap: Some(mcap_lo),
                    trigger_edge: None,
                    trigger_offset_ms: None,
                    calib_s: None,
                    window_start_s: None,
                    window_end_s: None,
                },
                SweepRunInput {
                    label: "comb-r01-pressure".to_owned(),
                    role: TrialRole::Combined,
                    condition: SweepCondition::Membrane,
                    loading_mode: None, // auto-read from MCAP meta
                    skin_sample: Some("silicone-A".to_owned()),
                    contrast_threshold: None,
                    drive_hz: None,
                    drive_vpp: None,
                    drive_offset_v: None,
                    displacement_um: Some(12.0),
                    side_view_px: None,
                    drift_rate: Some(10.0),
                    contact_rate: Some(100.0), // ratio = 0.10
                    drift_to_contact_ratio: None,
                    piezo_vpp_mv: None,
                    piezo_noise_mv: None,
                    piezo_snr: None,
                    mcap: Some(mcap_comb),
                    trigger_edge: Some("rising".to_owned()),
                    trigger_offset_ms: Some(0.0),
                    calib_s: Some(0.8),
                    window_start_s: None,
                    window_end_s: None,
                },
            ],
        };

        let report = evaluate_manifest(&manifest, &dir, 3.0, 0.0)?;
        assert!(report.fixed_threshold_consistent);
        assert_eq!(report.embodiment_pairs.len(), 1);
        assert!((report.embodiment_pairs[0].embodiment_coeff - 0.80).abs() < 1e-9);
        assert_eq!(report.runs[1].poc_regime, PocRegime::BothDetect);
        assert_eq!(report.runs[2].poc_regime, PocRegime::EvsAdvantage);
        assert_eq!(report.runs[3].loading_mode.as_deref(), Some("pressure"));
        assert_eq!(report.runs[3].tolerance_status, ToleranceStatus::Holds);
        assert!(report.runs[3].contact_det_frac_pol_ucb.unwrap_or(0.0) >= 0.99);
        assert!(report.runs[3].drift_far_hz_pol_ucb.unwrap_or(99.0) <= 0.01);

        let svg_dir = dir.join("svgs");
        write_sweep_svgs(&svg_dir, &report)?;
        for name in [
            "calibration-transfer.svg",
            "poc-snr-vs-displacement.svg",
            "tolerance-survival-boundary.svg",
        ] {
            let body = fs::read_to_string(svg_dir.join(name))?;
            assert!(body.starts_with("<svg "), "{name} missing <svg");
            assert!(body.trim_end().ends_with("</svg>"), "{name} missing </svg>");
        }
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
