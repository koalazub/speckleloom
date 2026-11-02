use crate::analyze_viz::{
    AnalysisRrdInput, CusumSweepPoint, SvgBundleInput, render_circuit_dispersion_svg,
    render_g2_svg, render_sweep_svg, write_analysis_rrd, write_analysis_rrd_into,
    write_analysis_svgs,
};
use crate::cli::{AnalyzeArgs, TriggerEdgeChoice};
use crate::pattern_viz::{
    PatternBundle, PatternVizInput, build_pattern_bundle, write_pattern_svgs,
};
use crate::workbench::{CaptureDossier, write_workbench_html};
use anyhow::{Context, Result, bail};
use evs_dsp::point_process::{
    CoincidenceConfig, CusumAlarm, CusumMode, PixelProcessSummary, StreamingCusumConfig,
    analyze_dispersion_scales, analyze_pixel_process, analyze_rate_spectrum,
    analyze_spatial_coincidence, run_spatial_coincidence_detector, run_streaming_cusum,
    score_alarms, slice_window,
};
use evs_io::read_trial;
use evs_schema::SensorGeometry;
use rerun::RecordingStream;
use serde::Serialize;
use std::time::Instant;

#[derive(Serialize)]
struct JsonReport {
    file: String,
    n_events: usize,
    n_triggers_selected: usize,
    duration_s: f64,
    load_wall_s: f64,
    quiet_summary: SummaryJson,
    burst_summary: Option<SummaryJson>,
    full_summary: SummaryJson,
    quiet_spectrum_1ms: SpectrumJson,
    quiet_dispersion_1ms: Vec<DispersionJson>,
    quiet_dispersion_10ms: Vec<DispersionJson>,
    quiet_g2: G2Json,
    burst_g2: Option<G2Json>,
    cusum_plain_sweep: Vec<CusumRowJson>,
    cusum_quasi_sweep: Vec<CusumRowJson>,
    cusum_pol_ucb_sweep: Vec<CusumRowJson>,
    coincidence_rows: Vec<CoincidenceRowJson>,
}

#[derive(Serialize)]
struct SummaryJson {
    duration_s: f64,
    active_pixels: usize,
    total_pixels: usize,
    mean_rate_hz_all: f64,
    median_rate_hz_active: f64,
    p99_rate_hz_active: f64,
    max_rate_hz: f64,
    on_fraction: f64,
    same_pol_fraction: f64,
    same_pol_median_iei_us: f64,
    opp_pol_median_iei_us: f64,
    min_nonzero_iei_us: u64,
    zero_dt_fraction: f64,
    iei_p01_us: f64,
    iei_p50_us: f64,
    iei_p99_us: f64,
    cv: f64,
    lv: f64,
    wall_s: f64,
}

#[derive(Serialize)]
struct SpectrumJson {
    bin_ms: f64,
    duration_s: f64,
    snr_50hz: f64,
    snr_100hz: f64,
    snr_150hz: f64,
    snr_200hz: f64,
    top_peaks: Vec<(f64, f64)>,
}

#[derive(Serialize)]
struct DispersionJson {
    tile_px: u16,
    support_w_px: usize,
    active_tiles: usize,
    mean_count: f64,
    median_fano: f64,
    p90_fano: f64,
    implied_within_corr: Option<f64>,
}

#[derive(Serialize)]
struct G2Json {
    dt_us: u64,
    sampled_events: u64,
    far_ring_g2_total: f64,
    far_ring_g2_same_pol: f64,
    half_excess_radius_px: Option<f64>,
    bins: Vec<(f64, f64, f64, f64)>,
    wall_s: f64,
}

#[derive(Serialize)]
struct CusumRowJson {
    tile_px: u16,
    support_w_px: usize,
    n_qualifying: usize,
    median_quiet_fano: f64,
    alarms: usize,
    det_frac: f64,
    med_latency_ms: f64,
    quiet_far_hz: f64,
    wall_s: f64,
}

#[derive(Serialize)]
struct CoincidenceRowJson {
    tile_px: u16,
    coincidence_us: u64,
    min_distinct_pixels: u16,
    same_polarity_only: bool,
    alarms: usize,
    det_frac: f64,
    med_latency_ms: f64,
    quiet_far_hz: f64,
    wall_s: f64,
}

fn to_summary_json(s: &PixelProcessSummary) -> SummaryJson {
    SummaryJson {
        duration_s: s.duration_s,
        active_pixels: s.active_pixels,
        total_pixels: s.total_pixels,
        mean_rate_hz_all: s.mean_rate_hz_all,
        median_rate_hz_active: s.median_rate_hz_active,
        p99_rate_hz_active: s.p99_rate_hz_active,
        max_rate_hz: s.max_rate_hz,
        on_fraction: s.polarity.on_fraction,
        same_pol_fraction: s.polarity.same_pol_fraction,
        same_pol_median_iei_us: s.polarity.same_pol_median_iei_us,
        opp_pol_median_iei_us: s.polarity.opp_pol_median_iei_us,
        min_nonzero_iei_us: s.iei.min_nonzero_us,
        zero_dt_fraction: s.iei.zero_dt_fraction,
        iei_p01_us: s.iei.p01_us,
        iei_p50_us: s.iei.p50_us,
        iei_p99_us: s.iei.p99_us,
        cv: s.iei.cv,
        lv: s.iei.lv,
        wall_s: s.wall_s,
    }
}

fn print_summary(label: &str, s: &PixelProcessSummary) {
    println!(
        "  {label:<6} dur={:.3}s  events={:>10}  active_px={:>7}/{}  rate(med={:.2} p99={:.1} max={:.0} Hz)",
        s.duration_s,
        s.polarity.total_events,
        s.active_pixels,
        s.total_pixels,
        s.median_rate_hz_active,
        s.p99_rate_hz_active,
        s.max_rate_hz,
    );
    println!(
        "         ON={:.3}  P(same_pol)={:.3}  IEI_med(same={:.0}us opp={:.0}us all={:.0}us)  p01={:.0}us min_nz={}us zero_dt={:.4}  CV={:.3} Lv={:.3}  ({:.3}s)",
        s.polarity.on_fraction,
        s.polarity.same_pol_fraction,
        s.polarity.same_pol_median_iei_us,
        s.polarity.opp_pol_median_iei_us,
        s.iei.p50_us,
        s.iei.p01_us,
        s.iei.min_nonzero_us,
        s.iei.zero_dt_fraction,
        s.iei.cv,
        s.iei.lv,
        s.wall_s,
    );
}

pub struct AnalyzeOutput {
    pub file_name: String,
    pub n_events: usize,
    pub duration_s: f64,
    pub geometry: SensorGeometry,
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
    pub pattern: Option<PatternBundle>,
    pub svg_g2: String,
    pub svg_circuit_disp: String,
    pub svg_cusum_sweep: String,
}

pub fn run(args: &AnalyzeArgs) -> Result<()> {
    let want_bundle = args.html.is_some();
    let out = analyze_capture(args, want_bundle)?;
    if let Some(html_path) = &args.html {
        let title = format!("{} — Speckle Pattern Workbench", out.file_name);
        let subtitle = format!(
            "{} events ({:.2} s) · single-capture multi-perspective workbench",
            out.n_events, out.duration_s
        );
        let dossier = CaptureDossier::from_analyze_output(out, 0);
        write_workbench_html(html_path, &title, &subtitle, false, vec![dossier], None)?;
        println!(
            "wrote unified interactive HTML workbench to {}",
            html_path.display()
        );
    }
    Ok(())
}

pub struct RrdTarget<'a> {
    pub stream: &'a RecordingStream,
    pub prefix: &'a str,
}

pub fn analyze_capture(args: &AnalyzeArgs, build_in_memory: bool) -> Result<AnalyzeOutput> {
    analyze_capture_into(args, build_in_memory, None)
}

pub fn analyze_capture_into(
    args: &AnalyzeArgs,
    build_in_memory: bool,
    rrd_target: Option<RrdTarget<'_>>,
) -> Result<AnalyzeOutput> {
    let t_load0 = Instant::now();
    let trial =
        read_trial(&args.path).with_context(|| format!("reading trial {}", args.path.display()))?;
    let load_wall_s = t_load0.elapsed().as_secs_f64();

    if trial.events.is_empty() {
        bail!("trial {} contains zero events", args.path.display());
    }

    let geometry = trial
        .meta
        .sensor
        .as_ref()
        .and_then(|s| s.geometry)
        .unwrap_or(SensorGeometry {
            width: 1280,
            height: 720,
        });

    let t0 = trial.events[0].t_sensor_us;
    let t_end = trial.events.last().map_or(t0, |e| e.t_sensor_us);
    let dur_s = t_end.saturating_sub(t0) as f64 * 1e-6;

    let offset_us = (args.offset_ms * 1_000.0).round() as i64;
    let anchors_us: Vec<u64> = trial
        .triggers
        .iter()
        .filter(|tr| match args.edge {
            TriggerEdgeChoice::Rising => tr.rising,
            TriggerEdgeChoice::Falling => !tr.rising,
            TriggerEdgeChoice::Both => true,
        })
        .filter_map(|tr| {
            let shifted = tr.t_sensor_us as i64 + offset_us;
            u64::try_from(shifted).ok()
        })
        .collect();

    let cal_lo = t0.saturating_add((args.calib_start_s * 1e6).round() as u64);
    let cal_hi = cal_lo
        .saturating_add((args.calib_s * 1e6).round() as u64)
        .min(t_end);

    let file_name = args
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_owned();

    println!(
        "=== {file_name} | {} events ({:.2}s) | {}x{} | {} anchors ({:?} {:+.1}ms) | load={:.3}s ===",
        trial.events.len(),
        dur_s,
        geometry.width,
        geometry.height,
        anchors_us.len(),
        args.edge,
        args.offset_ms,
        load_wall_s,
    );

    // 1. Single-pixel point-process & circuit physics: quiet, first burst, full.
    println!("\n[1] Single-pixel point-process & DVS circuit diagnostics:");
    let quiet_seg = slice_window(&trial.events, cal_lo, cal_hi);
    let quiet_sum = analyze_pixel_process(quiet_seg, geometry, Some(cal_hi.saturating_sub(cal_lo)));
    print_summary("quiet", &quiet_sum);

    let burst_window = anchors_us.first().map(|&a0| {
        let b_lo = a0;
        let b_hi = a0.saturating_add(100_000).min(t_end);
        (b_lo, b_hi)
    });
    let burst_sum = burst_window.map(|(b_lo, b_hi)| {
        let b_seg = slice_window(&trial.events, b_lo, b_hi);
        let bs = analyze_pixel_process(b_seg, geometry, Some(b_hi.saturating_sub(b_lo)));
        print_summary("burst", &bs);
        bs
    });

    let full_sum = analyze_pixel_process(&trial.events, geometry, Some(t_end.saturating_sub(t0)));
    print_summary("full", &full_sum);

    // 2. Quiet-window temporal rate spectrum (mains 50/100 Hz ripple test).
    let spec = analyze_rate_spectrum(&trial.events, cal_lo, cal_hi, 1_000);
    println!(
        "\n[2] Quiet-window 1ms rate spectrum ({:.2}s): SNR 50Hz={:.1}x  100Hz={:.1}x  150Hz={:.1}x  200Hz={:.1}x",
        spec.duration_s, spec.snr_50hz, spec.snr_100hz, spec.snr_150hz, spec.snr_200hz,
    );
    let peak_str: Vec<String> = spec
        .top_peaks
        .iter()
        .map(|p| format!("{:.1}Hz({:.1}x)", p.freq_hz, p.snr_vs_median))
        .collect();
    println!("    top peaks: {}", peak_str.join(", "));

    // 3. Multi-scale Fano factor dispersion F(w, T) on quiet window.
    let tiles: &[u16] = &[1, 2, 4, 8, 16, 32, 64];
    let disp_1ms =
        analyze_dispersion_scales(&trial.events, geometry, tiles, 1_000, cal_lo, cal_hi, 5);
    let disp_10ms =
        analyze_dispersion_scales(&trial.events, geometry, tiles, 10_000, cal_lo, cal_hi, 5);
    println!("\n[3] Quiet-window count dispersion Fano factor F(w, T) = Var(N)/Mean(N):");
    println!(
        "  tile   w(px) | T=1ms: active  mean_cnt  med_F   p90_F | T=10ms: active  mean_cnt  med_F   p90_F  rho_within"
    );
    for (d1, d10) in disp_1ms.iter().zip(disp_10ms.iter()) {
        let rho_str = match d10.implied_within_corr {
            Some(r) => format!("{r:+.4}"),
            None => "   n/a".to_owned(),
        };
        println!(
            "  {:4} {:7} | {:6} {:9.2} {:6.2} {:7.2} | {:6} {:9.2} {:6.2} {:7.2}  {rho_str}",
            d1.tile_px,
            d1.support_w_px,
            d1.active_tiles,
            d1.mean_count_per_window,
            d1.median_fano,
            d1.p90_fano,
            d10.active_tiles,
            d10.mean_count_per_window,
            d10.median_fano,
            d10.p90_fano,
        );
    }

    // 4. Direct event-domain spatial coincidence g^(2)(r; dt_us) (marginal-rate normalized).
    let quiet_stride = (quiet_seg.len() / 200_000).max(1);
    let g2_quiet = analyze_spatial_coincidence(
        &trial.events,
        geometry,
        cal_lo,
        cal_hi,
        args.g2_dt_us,
        quiet_stride,
    );
    println!(
        "\n[4] Event-domain spatial coincidence g^(2)(r; dt={}us) [marginal-rate normalized]:",
        args.g2_dt_us
    );
    println!(
        "  QUIET (sampled={}, wall={:.3}s, far_same={:.2}, r_half={:?}):",
        g2_quiet.sampled_events,
        g2_quiet.wall_s,
        g2_quiet.far_ring_g2_same_pol,
        g2_quiet.half_excess_radius_px,
    );
    print_g2_table(&g2_quiet.bins);

    let g2_burst = burst_window.map(|(b_lo, b_hi)| {
        let b_seg = slice_window(&trial.events, b_lo, b_hi);
        let b_stride = (b_seg.len() / 200_000).max(1);
        let g2_b = analyze_spatial_coincidence(
            &trial.events,
            geometry,
            b_lo,
            b_hi,
            args.g2_dt_us,
            b_stride,
        );
        println!(
            "  BURST (sampled={}, wall={:.3}s, far_same={:.2}, r_half={:?}):",
            g2_b.sampled_events, g2_b.wall_s, g2_b.far_ring_g2_same_pol, g2_b.half_excess_radius_px,
        );
        print_g2_table(&g2_b.bins);
        g2_b
    });

    // Build quiet scoring intervals ahead of anchors.
    let mut quiet_intervals: Vec<(u64, u64)> = Vec::new();
    for &anc in &anchors_us {
        let lo = anc.saturating_sub(600_000).max(cal_hi);
        let hi = anc.saturating_sub(100_000);
        if hi > lo {
            quiet_intervals.push((lo, hi));
        }
    }

    // 5. Native Rust single-pass streaming CUSUM sweep: Plain vs Quasi-Fano vs Polarity-Coherent UCB.
    println!(
        "\n[5] Single-pass Rust streaming CUSUM sweep (ratio={:.1}, h={:.1}, refrac={}ms):",
        args.rate_ratio,
        args.threshold,
        args.refractory_us / 1_000,
    );
    println!(
        "  tile   w(px)   qual | PLAIN:   det% lat(ms)   FAR(/s) wall(s) | QUASI:   det% lat(ms)   FAR(/s) wall(s) | POL-UCB: det% lat(ms)   FAR(/s) wall(s)"
    );
    let mut plain_rows = Vec::new();
    let mut quasi_rows = Vec::new();
    let mut pol_ucb_rows = Vec::new();
    let mut plain_sweep_pts = Vec::new();
    let mut quasi_sweep_pts = Vec::new();
    let mut pol_sweep_pts = Vec::new();
    let mut plain_t8_alarms: Vec<CusumAlarm> = Vec::new();
    let mut pol_t8_alarms: Vec<CusumAlarm> = Vec::new();
    for &tile in tiles {
        let base_cfg = StreamingCusumConfig {
            tile_px: tile,
            calib_start_us: cal_lo,
            calib_end_us: cal_hi,
            eval_start_us: cal_hi,
            rate_ratio: args.rate_ratio,
            threshold: args.threshold,
            min_calib_events: args.min_calib_events,
            reset_on_alarm: true,
            refractory_us: args.refractory_us,
            mode: CusumMode::PlainPoisson,
        };
        let r_plain = run_streaming_cusum(&trial.events, geometry, base_cfg);
        let s_plain = score_alarms(&r_plain.alarms, &anchors_us, 200_000, &quiet_intervals);

        let quasi_cfg = StreamingCusumConfig {
            mode: CusumMode::QuasiDispersion {
                fano_window_us: args.fano_window_us,
            },
            ..base_cfg
        };
        let r_quasi = run_streaming_cusum(&trial.events, geometry, quasi_cfg);
        let s_quasi = score_alarms(&r_quasi.alarms, &anchors_us, 200_000, &quiet_intervals);

        let pol_ucb_cfg = StreamingCusumConfig {
            mode: CusumMode::PolarityCoherentUcb {
                fano_window_us: args.fano_window_us,
                ucb_z: 2.0,
            },
            ..base_cfg
        };
        let r_pol = run_streaming_cusum(&trial.events, geometry, pol_ucb_cfg);
        let s_pol = score_alarms(&r_pol.alarms, &anchors_us, 200_000, &quiet_intervals);

        println!(
            "  {:4} {:7} {:6} | {:5.0}% {:7.2} {:9.2} {:7.3} | {:5.0}% {:7.2} {:9.2} {:7.3} | {:5.0}% {:7.2} {:9.2} {:7.3}",
            tile,
            r_plain.support_w_px,
            r_plain.n_qualifying,
            100.0 * s_plain.detection_frac,
            s_plain.median_latency_ms,
            s_plain.quiet_far_hz,
            r_plain.wall_s,
            100.0 * s_quasi.detection_frac,
            s_quasi.median_latency_ms,
            s_quasi.quiet_far_hz,
            r_quasi.wall_s,
            100.0 * s_pol.detection_frac,
            s_pol.median_latency_ms,
            s_pol.quiet_far_hz,
            r_pol.wall_s,
        );

        plain_sweep_pts.push(CusumSweepPoint {
            tile_px: tile,
            support_w_px: r_plain.support_w_px,
            med_latency_ms: s_plain.median_latency_ms,
            quiet_far_hz: s_plain.quiet_far_hz,
            wall_s: r_plain.wall_s,
        });
        quasi_sweep_pts.push(CusumSweepPoint {
            tile_px: tile,
            support_w_px: r_quasi.support_w_px,
            med_latency_ms: s_quasi.median_latency_ms,
            quiet_far_hz: s_quasi.quiet_far_hz,
            wall_s: r_quasi.wall_s,
        });
        pol_sweep_pts.push(CusumSweepPoint {
            tile_px: tile,
            support_w_px: r_pol.support_w_px,
            med_latency_ms: s_pol.median_latency_ms,
            quiet_far_hz: s_pol.quiet_far_hz,
            wall_s: r_pol.wall_s,
        });

        let plain_n = r_plain.alarms.len();
        let quasi_n = r_quasi.alarms.len();
        let pol_n = r_pol.alarms.len();
        if tile == 8 {
            plain_t8_alarms = r_plain.alarms;
            pol_t8_alarms = r_pol.alarms;
        }

        plain_rows.push(CusumRowJson {
            tile_px: tile,
            support_w_px: r_plain.support_w_px,
            n_qualifying: r_plain.n_qualifying,
            median_quiet_fano: r_plain.median_quiet_fano,
            alarms: plain_n,
            det_frac: s_plain.detection_frac,
            med_latency_ms: s_plain.median_latency_ms,
            quiet_far_hz: s_plain.quiet_far_hz,
            wall_s: r_plain.wall_s,
        });
        quasi_rows.push(CusumRowJson {
            tile_px: tile,
            support_w_px: r_quasi.support_w_px,
            n_qualifying: r_quasi.n_qualifying,
            median_quiet_fano: r_quasi.median_quiet_fano,
            alarms: quasi_n,
            det_frac: s_quasi.detection_frac,
            med_latency_ms: s_quasi.median_latency_ms,
            quiet_far_hz: s_quasi.quiet_far_hz,
            wall_s: r_quasi.wall_s,
        });
        pol_ucb_rows.push(CusumRowJson {
            tile_px: tile,
            support_w_px: r_pol.support_w_px,
            n_qualifying: r_pol.n_qualifying,
            median_quiet_fano: r_pol.median_quiet_fano,
            alarms: pol_n,
            det_frac: s_pol.detection_frac,
            med_latency_ms: s_pol.median_latency_ms,
            quiet_far_hz: s_pol.quiet_far_hz,
            wall_s: r_pol.wall_s,
        });
    }

    // 6. Event-driven local spatial-coincidence receptive-field detector (no frame clock).
    println!(
        "\n[6] Event-driven local spatial-coincidence detector (receptive-field recruitment):"
    );
    println!("  tile  dt(us)  min_px  same_pol | alarms   det%  lat(ms)   FAR(/s)  wall(s)");
    let mut coinc_rows = Vec::new();
    let mut best_coinc_lat_ms: Option<f64> = None;
    let mut best_coinc_far_hz: Option<f64> = None;
    let mut coinc_t8_alarms: Vec<CusumAlarm> = Vec::new();
    for &(tile, dt_us, min_px, same_pol) in &[
        (4u16, 500u64, 3u16, true),
        (4, 500, 4, true),
        (8, 500, 5, true),
        (8, 500, 8, true),
        (8, 500, 8, false),
    ] {
        let rc = run_spatial_coincidence_detector(
            &trial.events,
            geometry,
            CoincidenceConfig {
                tile_px: tile,
                coincidence_us: dt_us,
                min_distinct_pixels: min_px,
                eval_start_us: cal_hi,
                refractory_us: args.refractory_us,
                same_polarity_only: same_pol,
            },
        );
        let sc = score_alarms(&rc.alarms, &anchors_us, 200_000, &quiet_intervals);
        println!(
            "  {:4} {:7} {:7} {:9} | {:6} {:5.0}% {:8.2} {:9.2} {:8.3}",
            tile,
            dt_us,
            min_px,
            same_pol,
            rc.alarms.len(),
            100.0 * sc.detection_frac,
            sc.median_latency_ms,
            sc.quiet_far_hz,
            rc.wall_s,
        );
        let rc_n = rc.alarms.len();
        if tile == 8
            && same_pol
            && (coinc_t8_alarms.is_empty()
                || best_coinc_far_hz.is_none_or(|prev_far| sc.quiet_far_hz < prev_far))
        {
            best_coinc_lat_ms = Some(sc.median_latency_ms);
            best_coinc_far_hz = Some(sc.quiet_far_hz);
            coinc_t8_alarms = rc.alarms;
        }
        coinc_rows.push(CoincidenceRowJson {
            tile_px: tile,
            coincidence_us: dt_us,
            min_distinct_pixels: min_px,
            same_polarity_only: same_pol,
            alarms: rc_n,
            det_frac: sc.detection_frac,
            med_latency_ms: sc.median_latency_ms,
            quiet_far_hz: sc.quiet_far_hz,
            wall_s: rc.wall_s,
        });
    }

    let svg_bundle_in = SvgBundleInput {
        title: &file_name,
        quiet_sum: &quiet_sum,
        burst_sum: burst_sum.as_ref(),
        quiet_g2: &g2_quiet,
        burst_g2: g2_burst.as_ref(),
        disp_10ms: &disp_10ms,
        plain_sweep: &plain_sweep_pts,
        quasi_sweep: &quasi_sweep_pts,
        pol_ucb_sweep: &pol_sweep_pts,
        best_coinc_lat_ms,
        best_coinc_far_hz,
    };

    if let Some(svg_dir) = &args.svg_dir {
        let t_svg = Instant::now();
        write_analysis_svgs(svg_dir, &svg_bundle_in)?;
        write_pattern_svgs(
            svg_dir,
            &PatternVizInput {
                title: &file_name,
                events: &trial.events,
                geometry,
                anchors_us: &anchors_us,
                pol_ucb_alarms: &pol_t8_alarms,
                coinc_alarms: &coinc_t8_alarms,
            },
        )?;
        println!(
            "\nwrote SVG figures to {} ({:.3}s)",
            svg_dir.display(),
            t_svg.elapsed().as_secs_f64()
        );
    }

    let (pattern, svg_g2, svg_circuit_disp, svg_cusum_sweep) = if build_in_memory {
        let pat = build_pattern_bundle(&PatternVizInput {
            title: &file_name,
            events: &trial.events,
            geometry,
            anchors_us: &anchors_us,
            pol_ucb_alarms: &pol_t8_alarms,
            coinc_alarms: &coinc_t8_alarms,
        });
        (
            pat,
            render_g2_svg(&svg_bundle_in),
            render_circuit_dispersion_svg(&svg_bundle_in),
            render_sweep_svg(&svg_bundle_in),
        )
    } else {
        (None, String::new(), String::new(), String::new())
    };

    let rrd_input = AnalysisRrdInput {
        events: &trial.events,
        geometry,
        anchors_us: &anchors_us,
        tile_px: 8,
        plain_alarms: &plain_t8_alarms,
        pol_ucb_alarms: &pol_t8_alarms,
        coinc_alarms: &coinc_t8_alarms,
    };
    if let Some(target) = rrd_target {
        write_analysis_rrd_into(target.stream, target.prefix, rrd_input)?;
    } else if let Some(rrd_path) = &args.rrd {
        let t_rrd = Instant::now();
        write_analysis_rrd(rrd_path, rrd_input)?;
        println!(
            "wrote Rerun recording to {} ({:.3}s)",
            rrd_path.display(),
            t_rrd.elapsed().as_secs_f64()
        );
    }

    let g2_ref = g2_burst.as_ref().unwrap_or(&g2_quiet);
    let grain_r_half_px = g2_ref.half_excess_radius_px;
    let g2_same_1px = g2_ref
        .bins
        .first()
        .map(|b| b.g2_same_pol)
        .filter(|v| v.is_finite());
    let g2_opp_1px = g2_ref
        .bins
        .first()
        .map(|b| b.g2_opp_pol)
        .filter(|v| v.is_finite());
    let pol_t8 = pol_sweep_pts.iter().find(|p| p.tile_px == 8);
    let plain_t8 = plain_sweep_pts.iter().find(|p| p.tile_px == 8);
    let trigger_spec = format!("{:?} {:+.1}ms", args.edge, args.offset_ms);
    let out = AnalyzeOutput {
        file_name: file_name.clone(),
        n_events: trial.events.len(),
        duration_s: dur_s,
        geometry,
        n_triggers: anchors_us.len(),
        trigger_spec,
        quiet_rate_med_hz: quiet_sum.median_rate_hz_active,
        quiet_same_pol: quiet_sum.polarity.same_pol_fraction,
        quiet_lv: quiet_sum.iei.lv,
        burst_rate_med_hz: burst_sum.as_ref().map(|b| b.median_rate_hz_active),
        burst_same_pol: burst_sum.as_ref().map(|b| b.polarity.same_pol_fraction),
        burst_lv: burst_sum.as_ref().map(|b| b.iei.lv),
        mains_50hz_snr: spec.snr_50hz,
        mains_100hz_snr: spec.snr_100hz,
        grain_r_half_px,
        g2_same_1px,
        g2_opp_1px,
        pol_ucb_t8_lat_ms: pol_t8.map(|p| p.med_latency_ms).filter(|v| v.is_finite()),
        pol_ucb_t8_far_hz: pol_t8.map(|p| p.quiet_far_hz).filter(|v| v.is_finite()),
        pol_ucb_t8_wall_ms: pol_t8.map(|p| p.wall_s * 1e3),
        coinc_t8_lat_ms: best_coinc_lat_ms.filter(|v| v.is_finite()),
        coinc_t8_far_hz: best_coinc_far_hz.filter(|v| v.is_finite()),
        plain_t8_far_hz: plain_t8.map(|p| p.quiet_far_hz).filter(|v| v.is_finite()),
        pattern,
        svg_g2,
        svg_circuit_disp,
        svg_cusum_sweep,
    };

    if let Some(json_path) = &args.json_out {
        let report = JsonReport {
            file: file_name,
            n_events: trial.events.len(),
            n_triggers_selected: anchors_us.len(),
            duration_s: dur_s,
            load_wall_s,
            quiet_summary: to_summary_json(&quiet_sum),
            burst_summary: burst_sum.as_ref().map(to_summary_json),
            full_summary: to_summary_json(&full_sum),
            quiet_spectrum_1ms: SpectrumJson {
                bin_ms: spec.bin_ms,
                duration_s: spec.duration_s,
                snr_50hz: spec.snr_50hz,
                snr_100hz: spec.snr_100hz,
                snr_150hz: spec.snr_150hz,
                snr_200hz: spec.snr_200hz,
                top_peaks: spec
                    .top_peaks
                    .iter()
                    .map(|p| (p.freq_hz, p.snr_vs_median))
                    .collect(),
            },
            quiet_dispersion_1ms: disp_1ms
                .iter()
                .map(|d| DispersionJson {
                    tile_px: d.tile_px,
                    support_w_px: d.support_w_px,
                    active_tiles: d.active_tiles,
                    mean_count: d.mean_count_per_window,
                    median_fano: d.median_fano,
                    p90_fano: d.p90_fano,
                    implied_within_corr: d.implied_within_corr,
                })
                .collect(),
            quiet_dispersion_10ms: disp_10ms
                .iter()
                .map(|d| DispersionJson {
                    tile_px: d.tile_px,
                    support_w_px: d.support_w_px,
                    active_tiles: d.active_tiles,
                    mean_count: d.mean_count_per_window,
                    median_fano: d.median_fano,
                    p90_fano: d.p90_fano,
                    implied_within_corr: d.implied_within_corr,
                })
                .collect(),
            quiet_g2: G2Json {
                dt_us: g2_quiet.dt_us,
                sampled_events: g2_quiet.sampled_events,
                far_ring_g2_total: g2_quiet.far_ring_g2_total,
                far_ring_g2_same_pol: g2_quiet.far_ring_g2_same_pol,
                half_excess_radius_px: g2_quiet.half_excess_radius_px,
                bins: g2_quiet
                    .bins
                    .iter()
                    .map(|b| (b.radius_px, b.g2_total, b.g2_same_pol, b.g2_opp_pol))
                    .collect(),
                wall_s: g2_quiet.wall_s,
            },
            burst_g2: g2_burst.map(|g| G2Json {
                dt_us: g.dt_us,
                sampled_events: g.sampled_events,
                far_ring_g2_total: g.far_ring_g2_total,
                far_ring_g2_same_pol: g.far_ring_g2_same_pol,
                half_excess_radius_px: g.half_excess_radius_px,
                bins: g
                    .bins
                    .iter()
                    .map(|b| (b.radius_px, b.g2_total, b.g2_same_pol, b.g2_opp_pol))
                    .collect(),
                wall_s: g.wall_s,
            }),
            cusum_plain_sweep: plain_rows,
            cusum_quasi_sweep: quasi_rows,
            cusum_pol_ucb_sweep: pol_ucb_rows,
            coincidence_rows: coinc_rows,
        };
        if let Some(parent) = json_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(json_path, serde_json::to_string_pretty(&report)?)?;
        println!("\nwrote JSON diagnostics to {}", json_path.display());
    }

    Ok(out)
}

fn print_g2_table(bins: &[evs_dsp::point_process::SpatialCoincidenceBin]) {
    println!("    r(px)   g2_tot  g2_same   g2_opp   obs_pairs");
    for b in bins {
        println!(
            "    {:5.2}   {:6.2}   {:6.2}   {:6.2}   {:9}",
            b.radius_px, b.g2_total, b.g2_same_pol, b.g2_opp_pol, b.observed_pairs
        );
    }
}
