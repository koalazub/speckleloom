//! Event-domain point-process statistics, speckle-physics diagnostics, and
//! single-pass streaming detectors.
//!
//! Operates directly on chronological `(t_sensor_us, x, y, polarity)` streams
//! without global sorting or frame binning.

use evs_schema::{EventCd, SensorGeometry};
use std::f64::consts::PI;
use std::time::Instant;

const LOG_HIST_MIN_EXP: f64 = 0.0; // 1 us
const LOG_HIST_MAX_EXP: f64 = 7.0; // 10 s
const LOG_HIST_BINS_PER_DECADE: usize = 8;
const LOG_HIST_BINS: usize = 56; // 7 decades * 8 bins/decade

/// Polarity balance and same-pixel polarity-transition statistics.
#[derive(Clone, Debug, PartialEq)]
pub struct PolarityStats {
    pub total_events: u64,
    pub on_events: u64,
    pub off_events: u64,
    pub on_fraction: f64,
    pub same_pol_transitions: u64,
    pub opp_pol_transitions: u64,
    pub same_pol_fraction: f64,
    pub same_pol_median_iei_us: f64,
    pub opp_pol_median_iei_us: f64,
}

/// Single-pixel inter-event interval (IEI) distribution and renewal diagnostics.
///
/// `cv` is the global coefficient of variation (`std / mean`, `1.0` for
/// homogeneous Poisson). `lv` is Shinomoto's local variation (`1.0` for any
/// inhomogeneous Poisson process with smooth rate modulation, `< 1` for
/// refractory/regular spiking, `> 1` for genuine local micro-bursting).
#[derive(Clone, Debug, PartialEq)]
pub struct IeiStats {
    pub n_intervals: u64,
    pub zero_dt_count: u64,
    pub zero_dt_fraction: f64,
    pub min_nonzero_us: u64,
    pub mean_us: f64,
    pub std_us: f64,
    pub cv: f64,
    pub lv: f64,
    pub p01_us: f64,
    pub p05_us: f64,
    pub p10_us: f64,
    pub p50_us: f64,
    pub p90_us: f64,
    pub p99_us: f64,
}

/// Combined single-pixel point-process summary over a segment.
#[derive(Clone, Debug, PartialEq)]
pub struct PixelProcessSummary {
    pub duration_s: f64,
    pub active_pixels: usize,
    pub total_pixels: usize,
    pub mean_rate_hz_all: f64,
    pub median_rate_hz_active: f64,
    pub p99_rate_hz_active: f64,
    pub max_rate_hz: f64,
    pub polarity: PolarityStats,
    pub iei: IeiStats,
    pub wall_s: f64,
}

/// Count-dispersion (Fano factor) measurement at one spatial support `w = tile^2`
/// and one counting window `window_us`.
#[derive(Clone, Debug, PartialEq)]
pub struct DispersionScale {
    pub tile_px: u16,
    pub support_w_px: usize,
    pub window_ms: f64,
    pub n_windows: usize,
    pub active_tiles: usize,
    pub mean_count_per_window: f64,
    pub median_fano: f64,
    pub mean_fano: f64,
    pub p90_fano: f64,
    /// Effective mean pairwise correlation implied by `F(w) = F(1) + (w - 1) * rho`.
    pub implied_within_corr: Option<f64>,
}

/// Marginal-rate-normalized event coincidence `g^(2)(r; dt)` at one spatial lag.
#[derive(Clone, Debug, PartialEq)]
pub struct SpatialCoincidenceBin {
    pub radius_px: f64,
    pub g2_total: f64,
    pub g2_same_pol: f64,
    pub g2_opp_pol: f64,
    pub observed_pairs: u64,
    pub expected_indep_pairs: f64,
}

/// Direct event-domain spatio-temporal coincidence profile (unbinned `g^(2)`).
#[derive(Clone, Debug, PartialEq)]
pub struct SpatialCoincidenceResult {
    pub dt_us: u64,
    pub sampled_events: u64,
    pub bins: Vec<SpatialCoincidenceBin>,
    /// Global common-mode baseline `g^(2)(r_far)` measured at the farthest ring.
    pub far_ring_g2_total: f64,
    pub far_ring_g2_same_pol: f64,
    /// Local speckle correlation radius (pixels) where `g2_same(r) - g2_same(r_far)`
    /// drops to half of its `r = 1 px` excess, if monotonically detectable.
    pub half_excess_radius_px: Option<f64>,
    pub wall_s: f64,
}

/// One frequency peak in the event-rate power spectrum.
#[derive(Clone, Debug, PartialEq)]
pub struct SpectralPeak {
    pub freq_hz: f64,
    pub power: f64,
    pub snr_vs_median: f64,
}

/// Narrowband spectral check of event-rate modulation (e.g., 50/100 Hz mains ripple).
#[derive(Clone, Debug, PartialEq)]
pub struct RateSpectrumResult {
    pub bin_ms: f64,
    pub n_bins: usize,
    pub duration_s: f64,
    pub median_power: f64,
    pub snr_50hz: f64,
    pub snr_100hz: f64,
    pub snr_150hz: f64,
    pub snr_200hz: f64,
    pub top_peaks: Vec<SpectralPeak>,
}

/// Periodic harmonic tracking statistics for one asynchronous event stream
/// (raw CD events, causal same-polarity continuations, or spatial-coincidence alarms)
/// driven at mechanical frequency `f_drive`.
///
/// Sinusoidal shaker excitation produces velocity `|v(t)| ~ |cos(2*pi*f_drive*t)|`,
/// concentrating unsigned event modulation at `2 * f_drive` and asymmetric
/// loading/polarity modulation at `f_drive`. `amp_snr_*` is the square-root
/// power ratio `sqrt(P_target / noise_psd_est)` against mains-excluded local
/// sidebands, placing EVS SNR on the same linear amplitude scale as an
/// oscilloscope voltage ratio `V_sig / V_noise`.
#[derive(Clone, Debug, PartialEq)]
pub struct HarmonicStreamResult {
    pub n_events: usize,
    pub rate_hz: f64,
    /// Exact unbinned continuous-time Rayleigh/Schuster statistic `2/N * |sum e^{i 2 pi f t}|^2` at `f_drive`.
    pub rayleigh_z_f1: f64,
    /// Exact unbinned continuous-time Rayleigh/Schuster statistic at `2 * f_drive`.
    pub rayleigh_z_f2: f64,
    /// Sideband-normalized Hann-windowed amplitude SNR at `f_drive`.
    pub amp_snr_f1: f64,
    /// Sideband-normalized Hann-windowed amplitude SNR at `2 * f_drive`.
    pub amp_snr_f2: f64,
    /// `max(amp_snr_f1, amp_snr_f2)`.
    pub amp_snr_best: f64,
    /// `1` if fundamental `f_drive` dominates, `2` if rectified `2 * f_drive` dominates.
    pub dominant_harmonic: u8,
}

/// Combined harmonic-tracking result for a shaker drive run across three
/// event-domain representations (raw, causal same-polarity, and grain coincidence).
#[derive(Clone, Debug, PartialEq)]
pub struct HarmonicDriveResult {
    pub drive_hz: f64,
    pub duration_s: f64,
    /// True when `f_drive` or `2 * f_drive` lies within 2 Hz of 50/100/150/200 Hz mains.
    pub mains_overlap_warning: bool,
    pub same_pol_fraction: f64,
    pub lv: f64,
    pub raw: HarmonicStreamResult,
    pub same_pol: HarmonicStreamResult,
    pub coincidence: HarmonicStreamResult,
    /// Best amplitude SNR among the physics-filtered streams (`same_pol`, `coincidence`),
    /// falling back to `raw` if filtered streams are empty.
    pub best_evs_amp_snr: f64,
    pub wall_s: f64,
}

/// Likelihood / dispersion mode for single-pass streaming Page's CUSUM.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CusumMode {
    /// Textbook independent-Poisson log-likelihood increment:
    /// `l_k = ln(gamma) - (gamma - 1) * lam0 * dt_k`.
    PlainPoisson,
    /// Quasi-likelihood dispersion adjustment dividing each channel's increment
    /// by its quiet-window Fano factor `max(F_c, 1.0)` so intra-grain correlation
    /// and overdispersion do not inflate quiet false-alarm rates.
    QuasiDispersion { fano_window_us: u64 },
    /// Circuit- and statistics-matched CUSUM:
    /// 1) Keeps only same-polarity single-pixel continuations (rejecting alternating
    ///    ON<->OFF band-limited photoreceptor shot-noise chatter per Graca et al. 2023
    ///    while preserving monotonic Send-on-Delta speckle staircases per Miskowicz 2006).
    /// 2) Uses a Gamma-Poisson upper confidence bound on each channel's baseline rate
    ///    `(N + 1 + ucb_z * sqrt(N + 1)) / T_cal` to eliminate finite-sample plug-in
    ///    underestimation drift across thousands of parallel tiles.
    /// 3) Applies per-channel Fano dispersion scaling `1 / max(F_c, 1.0)`.
    PolarityCoherentUcb { fano_window_us: u64, ucb_z: f64 },
}

/// Configuration for single-pass streaming pooled Page's CUSUM.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamingCusumConfig {
    pub tile_px: u16,
    pub calib_start_us: u64,
    pub calib_end_us: u64,
    pub eval_start_us: u64,
    pub rate_ratio: f64,
    pub threshold: f64,
    pub min_calib_events: u64,
    pub reset_on_alarm: bool,
    pub refractory_us: u64,
    pub mode: CusumMode,
}

/// One alarm emitted by a streaming point-process detector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CusumAlarm {
    pub t_sensor_us: u64,
    pub channel: u32,
}

/// Output of single-pass streaming pooled Page's CUSUM.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamingCusumResult {
    pub tile_px: u16,
    pub support_w_px: usize,
    pub cols: usize,
    pub rows: usize,
    pub n_channels: usize,
    pub n_qualifying: usize,
    pub median_quiet_fano: f64,
    pub alarms: Vec<CusumAlarm>,
    pub max_s: f64,
    pub wall_s: f64,
}

/// Detection / FAR scoring summary for an alarm stream against reference anchors.
#[derive(Clone, Debug, PartialEq)]
pub struct AlarmScore {
    pub n_anchors: usize,
    pub n_detected: usize,
    pub detection_frac: f64,
    pub median_latency_ms: f64,
    pub quiet_far_hz: f64,
    pub total_alarms: usize,
}

/// Event-driven local spatial-coincidence detector (no frame clock): fires when
/// at least `min_distinct_pixels` distinct pixels inside a `tile_px x tile_px`
/// receptive field emit events within `coincidence_us` of one another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoincidenceConfig {
    pub tile_px: u16,
    pub coincidence_us: u64,
    pub min_distinct_pixels: u16,
    pub eval_start_us: u64,
    pub refractory_us: u64,
    pub same_polarity_only: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoincidenceResult {
    pub tile_px: u16,
    pub alarms: Vec<CusumAlarm>,
    pub wall_s: f64,
}

#[inline]
fn log_hist_bin(dt_us: u64) -> usize {
    if dt_us <= 1 {
        return 0;
    }
    let exp = (dt_us as f64).log10();
    let scaled = ((exp - LOG_HIST_MIN_EXP) * LOG_HIST_BINS_PER_DECADE as f64).floor();
    if scaled <= 0.0 {
        0
    } else {
        (scaled as usize).min(LOG_HIST_BINS - 1)
    }
}

fn log_hist_quantile(counts: &[u64; LOG_HIST_BINS], total: u64, q: f64) -> f64 {
    if total == 0 {
        return f64::NAN;
    }
    let target = (q.clamp(0.0, 1.0) * total as f64).ceil().max(1.0) as u64;
    let mut acc = 0u64;
    for (idx, &c) in counts.iter().enumerate() {
        let next = acc + c;
        if next >= target && c > 0 {
            let frac = (target - acc) as f64 / c as f64;
            let lo_exp = LOG_HIST_MIN_EXP + idx as f64 / LOG_HIST_BINS_PER_DECADE as f64;
            let hi_exp = LOG_HIST_MIN_EXP + (idx + 1) as f64 / LOG_HIST_BINS_PER_DECADE as f64;
            return 10f64.powf((lo_exp + frac * (hi_exp - lo_exp)).min(LOG_HIST_MAX_EXP));
        }
        acc = next;
    }
    10f64.powf(LOG_HIST_MAX_EXP)
}

fn median_sorted(sorted: &[f64]) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        0.5 * (sorted[mid - 1] + sorted[mid])
    }
}

fn quantile_sorted(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let idx =
        ((q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64).round() as usize).min(sorted.len() - 1);
    sorted[idx]
}

/// Slice `[t_lo, t_hi)` from a chronologically ordered event stream.
pub fn slice_window(events: &[EventCd], t_lo_us: u64, t_hi_us: u64) -> &[EventCd] {
    if t_hi_us <= t_lo_us || events.is_empty() {
        return &[];
    }
    let i0 = events.partition_point(|e| e.t_sensor_us < t_lo_us);
    let i1 = events.partition_point(|e| e.t_sensor_us < t_hi_us);
    &events[i0..i1]
}

/// Single-pass per-pixel polarity, firing-rate, IEI, CV, and Shinomoto Lv summary.
pub fn analyze_pixel_process(
    events: &[EventCd],
    geometry: SensorGeometry,
    duration_us: Option<u64>,
) -> PixelProcessSummary {
    let wall0 = Instant::now();
    let w = geometry.width as usize;
    let h = geometry.height as usize;
    let npix = w * h;

    let dur_us = duration_us.unwrap_or_else(|| match (events.first(), events.last()) {
        (Some(a), Some(b)) => b.t_sensor_us.saturating_sub(a.t_sensor_us).max(1),
        _ => 1,
    });
    let duration_s = (dur_us.max(1) as f64) * 1e-6;

    let mut counts = vec![0u32; npix];
    let mut last_t = vec![0u64; npix];
    // 0 = unseen, 1 = OFF, 2 = ON
    let mut last_pol = vec![0u8; npix];
    let mut prev_dt = vec![0u64; npix];
    let mut has_prev_dt = vec![false; npix];

    let mut on_events = 0u64;
    let mut off_events = 0u64;
    let mut same_pol = 0u64;
    let mut opp_pol = 0u64;

    let mut hist_all = [0u64; LOG_HIST_BINS];
    let mut hist_same = [0u64; LOG_HIST_BINS];
    let mut hist_opp = [0u64; LOG_HIST_BINS];

    let mut n_intervals = 0u64;
    let mut zero_dt_count = 0u64;
    let mut min_nonzero_us = u64::MAX;
    // Welford online mean/M2 for global IEI CV.
    let mut mean_dt = 0.0f64;
    let mut m2_dt = 0.0f64;
    // Shinomoto local variation Lv accumulator.
    let mut lv_sum = 0.0f64;
    let mut lv_count = 0u64;

    for e in events {
        let x = e.x as usize;
        let y = e.y as usize;
        if x >= w || y >= h {
            continue;
        }
        let idx = y * w + x;
        counts[idx] = counts[idx].saturating_add(1);
        let pol_code = if e.polarity {
            on_events += 1;
            2u8
        } else {
            off_events += 1;
            1u8
        };

        let prev_p = last_pol[idx];
        if prev_p != 0 {
            let dt = e.t_sensor_us.saturating_sub(last_t[idx]);
            n_intervals += 1;
            if dt == 0 {
                zero_dt_count += 1;
            } else if dt < min_nonzero_us {
                min_nonzero_us = dt;
            }

            let dt_f = dt as f64;
            let delta = dt_f - mean_dt;
            mean_dt += delta / n_intervals as f64;
            m2_dt += delta * (dt_f - mean_dt);

            let bin = log_hist_bin(dt);
            hist_all[bin] += 1;
            if prev_p == pol_code {
                same_pol += 1;
                hist_same[bin] += 1;
            } else {
                opp_pol += 1;
                hist_opp[bin] += 1;
            }

            if has_prev_dt[idx] {
                let d0 = prev_dt[idx] as f64;
                let denom = d0 + dt_f;
                if denom > 0.0 {
                    let ratio = (d0 - dt_f) / denom;
                    lv_sum += ratio * ratio;
                    lv_count += 1;
                }
            }
            prev_dt[idx] = dt;
            has_prev_dt[idx] = true;
        }
        last_t[idx] = e.t_sensor_us;
        last_pol[idx] = pol_code;
    }

    let mut active_rates: Vec<f64> = counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| f64::from(c) / duration_s)
        .collect();
    active_rates.sort_by(f64::total_cmp);

    let total_events = on_events + off_events;
    let std_dt = if n_intervals > 1 {
        (m2_dt / (n_intervals - 1) as f64).sqrt()
    } else {
        f64::NAN
    };
    let cv = if mean_dt > 0.0 && std_dt.is_finite() {
        std_dt / mean_dt
    } else {
        f64::NAN
    };
    let lv = if lv_count > 0 {
        3.0 * lv_sum / lv_count as f64
    } else {
        f64::NAN
    };
    let trans_tot = same_pol + opp_pol;

    PixelProcessSummary {
        duration_s,
        active_pixels: active_rates.len(),
        total_pixels: npix,
        mean_rate_hz_all: total_events as f64 / (duration_s * npix.max(1) as f64),
        median_rate_hz_active: median_sorted(&active_rates),
        p99_rate_hz_active: quantile_sorted(&active_rates, 0.99),
        max_rate_hz: active_rates.last().copied().unwrap_or(0.0),
        polarity: PolarityStats {
            total_events,
            on_events,
            off_events,
            on_fraction: if total_events > 0 {
                on_events as f64 / total_events as f64
            } else {
                f64::NAN
            },
            same_pol_transitions: same_pol,
            opp_pol_transitions: opp_pol,
            same_pol_fraction: if trans_tot > 0 {
                same_pol as f64 / trans_tot as f64
            } else {
                f64::NAN
            },
            same_pol_median_iei_us: log_hist_quantile(&hist_same, same_pol, 0.5),
            opp_pol_median_iei_us: log_hist_quantile(&hist_opp, opp_pol, 0.5),
        },
        iei: IeiStats {
            n_intervals,
            zero_dt_count,
            zero_dt_fraction: if n_intervals > 0 {
                zero_dt_count as f64 / n_intervals as f64
            } else {
                f64::NAN
            },
            min_nonzero_us: if min_nonzero_us == u64::MAX {
                0
            } else {
                min_nonzero_us
            },
            mean_us: if n_intervals > 0 { mean_dt } else { f64::NAN },
            std_us: std_dt,
            cv,
            lv,
            p01_us: log_hist_quantile(&hist_all, n_intervals, 0.01),
            p05_us: log_hist_quantile(&hist_all, n_intervals, 0.05),
            p10_us: log_hist_quantile(&hist_all, n_intervals, 0.10),
            p50_us: log_hist_quantile(&hist_all, n_intervals, 0.50),
            p90_us: log_hist_quantile(&hist_all, n_intervals, 0.90),
            p99_us: log_hist_quantile(&hist_all, n_intervals, 0.99),
        },
        wall_s: wall0.elapsed().as_secs_f64(),
    }
}

/// Compute per-tile count Fano factors `Var(N) / Mean(N)` over non-overlapping
/// `window_us` slices inside `[t_lo, t_hi)`.
///
/// Uses a single chronological pass over events without allocating a dense
/// `(n_windows x n_tiles)` matrix: accumulates `sum_c` and `sum_sq_c` by flushing
/// only tiles touched in each window.
pub fn tile_fano_factors(
    events: &[EventCd],
    geometry: SensorGeometry,
    tile_px: u16,
    window_us: u64,
    t_lo_us: u64,
    t_hi_us: u64,
) -> (Vec<f64>, Vec<f64>, usize) {
    let tile = tile_px.max(1) as usize;
    let w = geometry.width as usize;
    let h = geometry.height as usize;
    let cols = w.div_ceil(tile);
    let rows = h.div_ceil(tile);
    let n_ch = rows * cols;
    let win = window_us.max(1);

    let n_windows = (t_hi_us.saturating_sub(t_lo_us) / win) as usize;
    if n_windows < 2 {
        return (vec![f64::NAN; n_ch], vec![0.0; n_ch], n_windows);
    }
    let t_end_aligned = t_lo_us + n_windows as u64 * win;
    let seg = slice_window(events, t_lo_us, t_end_aligned);

    let mut sum = vec![0u64; n_ch];
    let mut sum_sq = vec![0u64; n_ch];
    let mut cur_count = vec![0u32; n_ch];
    let mut touched: Vec<usize> = Vec::with_capacity(4096);
    let mut cur_win = 0usize;

    let flush =
        |touched: &mut Vec<usize>, cur_count: &mut [u32], sum: &mut [u64], sum_sq: &mut [u64]| {
            for &ch in touched.iter() {
                let c = u64::from(cur_count[ch]);
                sum[ch] += c;
                sum_sq[ch] += c * c;
                cur_count[ch] = 0;
            }
            touched.clear();
        };

    for e in seg {
        let x = e.x as usize;
        let y = e.y as usize;
        if x >= w || y >= h {
            continue;
        }
        let wi = ((e.t_sensor_us - t_lo_us) / win) as usize;
        if wi >= n_windows {
            break;
        }
        if wi != cur_win {
            flush(&mut touched, &mut cur_count, &mut sum, &mut sum_sq);
            cur_win = wi;
        }
        let ch = (y / tile) * cols + (x / tile);
        if cur_count[ch] == 0 {
            touched.push(ch);
        }
        cur_count[ch] = cur_count[ch].saturating_add(1);
    }
    flush(&mut touched, &mut cur_count, &mut sum, &mut sum_sq);

    let nw_f = n_windows as f64;
    let mut fanos = vec![f64::NAN; n_ch];
    let mut means = vec![0.0f64; n_ch];
    for ch in 0..n_ch {
        if sum[ch] == 0 {
            continue;
        }
        let mean = sum[ch] as f64 / nw_f;
        means[ch] = mean;
        // Unbiased sample variance across all `n_windows` (including zero-count windows).
        let var = ((sum_sq[ch] as f64) - nw_f * mean * mean).max(0.0) / (nw_f - 1.0);
        fanos[ch] = var / mean;
    }
    (fanos, means, n_windows)
}

/// Measure count dispersion (Fano factor) across multiple spatial supports
/// `w = tile_px^2` and counting windows over a stationary segment.
pub fn analyze_dispersion_scales(
    events: &[EventCd],
    geometry: SensorGeometry,
    tile_sizes: &[u16],
    window_us: u64,
    t_lo_us: u64,
    t_hi_us: u64,
    min_total_events: u64,
) -> Vec<DispersionScale> {
    let mut out = Vec::with_capacity(tile_sizes.len());
    let mut fano_w1: Option<f64> = None;

    for &tile in tile_sizes {
        let (fanos, means, n_windows) =
            tile_fano_factors(events, geometry, tile, window_us, t_lo_us, t_hi_us);
        let min_mean = if n_windows > 0 {
            min_total_events as f64 / n_windows as f64
        } else {
            f64::INFINITY
        };
        let mut active_fanos: Vec<f64> = fanos
            .iter()
            .zip(means.iter())
            .filter(|&(&f, &m)| f.is_finite() && m >= min_mean)
            .map(|(&f, _)| f)
            .collect();
        active_fanos.sort_by(f64::total_cmp);

        let active_means_sum: f64 = means
            .iter()
            .zip(fanos.iter())
            .filter(|&(&m, &f)| f.is_finite() && m >= min_mean)
            .map(|(&m, _)| m)
            .sum();

        let active_tiles = active_fanos.len();
        let median_fano = median_sorted(&active_fanos);
        let mean_fano = if active_tiles > 0 {
            active_fanos.iter().sum::<f64>() / active_tiles as f64
        } else {
            f64::NAN
        };
        let p90_fano = quantile_sorted(&active_fanos, 0.90);
        let mean_count = if active_tiles > 0 {
            active_means_sum / active_tiles as f64
        } else {
            0.0
        };

        let w_px = (tile.max(1) as usize) * (tile.max(1) as usize);
        if w_px == 1 && median_fano.is_finite() {
            fano_w1 = Some(median_fano);
        }
        let implied_within_corr = match (fano_w1, w_px > 1 && median_fano.is_finite()) {
            (Some(f1), true) => Some((median_fano - f1) / (w_px - 1) as f64),
            _ => None,
        };

        out.push(DispersionScale {
            tile_px: tile,
            support_w_px: w_px,
            window_ms: window_us as f64 * 1e-3,
            n_windows,
            active_tiles,
            mean_count_per_window: mean_count,
            median_fano,
            mean_fano,
            p90_fano,
            implied_within_corr,
        });
    }
    out
}

/// Measure direct event-domain spatial coincidence `g^(2)(r; dt_us)` normalized
/// by each neighbour pixel's exact marginal firing probability `1 - exp(-lam_j * dt)`.
///
/// Exact marginal normalization removes any static beam-intensity gradient so
/// independent inhomogeneous-intensity Poisson pixels yield `g^(2)(r) = 1.0` at
/// every radius. Comparing small `r` against `r = 24 px` separates local speckle-grain
/// coherence from whole-beam temporal modulation.
pub fn analyze_spatial_coincidence(
    events: &[EventCd],
    geometry: SensorGeometry,
    t_lo_us: u64,
    t_hi_us: u64,
    dt_us: u64,
    sample_stride: usize,
) -> SpatialCoincidenceResult {
    let wall0 = Instant::now();
    let w = geometry.width as usize;
    let h = geometry.height as usize;
    let npix = w * h;
    let seg = slice_window(events, t_lo_us, t_hi_us);
    let dur_s = (t_hi_us.saturating_sub(t_lo_us).max(1) as f64) * 1e-6;
    let dt_s = (dt_us.max(1) as f64) * 1e-6;

    // Pass 1: exact per-pixel marginal ON and OFF rates in this segment.
    let mut on_cnt = vec![0u32; npix];
    let mut off_cnt = vec![0u32; npix];
    for e in seg {
        let x = e.x as usize;
        let y = e.y as usize;
        if x < w && y < h {
            let idx = y * w + x;
            if e.polarity {
                on_cnt[idx] = on_cnt[idx].saturating_add(1);
            } else {
                off_cnt[idx] = off_cnt[idx].saturating_add(1);
            }
        }
    }

    // Ring offsets `(radius_px, &[(dx, dy), ...])`: isotropic 4-way or 8-way probes.
    let rings: &[(f64, &[(i32, i32)])] = &[
        (1.0, &[(1, 0), (-1, 0), (0, 1), (0, -1)]),
        (1.414, &[(1, 1), (1, -1), (-1, 1), (-1, -1)]),
        (2.0, &[(2, 0), (-2, 0), (0, 2), (0, -2)]),
        (3.0, &[(3, 0), (-3, 0), (0, 3), (0, -3), (2, 2), (-2, -2)]),
        (4.0, &[(4, 0), (-4, 0), (0, 4), (0, -4), (3, 3), (-3, -3)]),
        (6.0, &[(6, 0), (-6, 0), (0, 6), (0, -6), (4, 4), (-4, -4)]),
        (8.0, &[(8, 0), (-8, 0), (0, 8), (0, -8), (6, 6), (-6, -6)]),
        (12.0, &[(12, 0), (-12, 0), (0, 12), (0, -12)]),
        (16.0, &[(16, 0), (-16, 0), (0, 16), (0, -16)]),
        (24.0, &[(24, 0), (-24, 0), (0, 24), (0, -24)]),
    ];

    let n_rings = rings.len();
    let mut obs_tot = vec![0u64; n_rings];
    let mut obs_same = vec![0u64; n_rings];
    let mut obs_opp = vec![0u64; n_rings];
    let mut exp_tot = vec![0.0f64; n_rings];
    let mut exp_same = vec![0.0f64; n_rings];
    let mut exp_opp = vec![0.0f64; n_rings];

    // Time surfaces (separate ON/OFF timestamps so opposite-polarity hits aren't masked).
    let mut last_on_t = vec![u64::MAX; npix];
    let mut last_off_t = vec![u64::MAX; npix];
    let stride = sample_stride.max(1);
    let mut sampled = 0u64;

    for (ev_i, e) in seg.iter().enumerate() {
        let x = e.x as i32;
        let y = e.y as i32;
        if x < 0 || y < 0 || x as usize >= w || y as usize >= h {
            continue;
        }
        let t = e.t_sensor_us;
        // Skip first dt_us warm-up so backward time-surface window is full.
        if ev_i % stride == 0 && t >= t_lo_us.saturating_add(dt_us) {
            sampled += 1;
            for (ri, &(_, offsets)) in rings.iter().enumerate() {
                for &(dx, dy) in offsets {
                    let nx = x + dx;
                    let ny = y + dy;
                    if nx < 0 || ny < 0 || nx as usize >= w || ny as usize >= h {
                        continue;
                    }
                    let nidx = ny as usize * w + nx as usize;
                    let lam_on = f64::from(on_cnt[nidx]) / dur_s;
                    let lam_off = f64::from(off_cnt[nidx]) / dur_s;
                    let p_tot = -(-(lam_on + lam_off) * dt_s).exp_m1();
                    let (lam_same, lam_opp) = if e.polarity {
                        (lam_on, lam_off)
                    } else {
                        (lam_off, lam_on)
                    };
                    let p_same = -(-lam_same * dt_s).exp_m1();
                    let p_opp = -(-lam_opp * dt_s).exp_m1();

                    exp_tot[ri] += p_tot;
                    exp_same[ri] += p_same;
                    exp_opp[ri] += p_opp;

                    let hit_on =
                        last_on_t[nidx] != u64::MAX && t.saturating_sub(last_on_t[nidx]) <= dt_us;
                    let hit_off =
                        last_off_t[nidx] != u64::MAX && t.saturating_sub(last_off_t[nidx]) <= dt_us;
                    if hit_on || hit_off {
                        obs_tot[ri] += 1;
                    }
                    let (hit_same, hit_opp) = if e.polarity {
                        (hit_on, hit_off)
                    } else {
                        (hit_off, hit_on)
                    };
                    if hit_same {
                        obs_same[ri] += 1;
                    }
                    if hit_opp {
                        obs_opp[ri] += 1;
                    }
                }
            }
        }

        let idx = y as usize * w + x as usize;
        if e.polarity {
            last_on_t[idx] = t;
        } else {
            last_off_t[idx] = t;
        }
    }

    let mut bins = Vec::with_capacity(n_rings);
    for (ri, &(radius_px, _)) in rings.iter().enumerate() {
        let g2_tot = if exp_tot[ri] > 0.0 {
            obs_tot[ri] as f64 / exp_tot[ri]
        } else {
            f64::NAN
        };
        let g2_same = if exp_same[ri] > 0.0 {
            obs_same[ri] as f64 / exp_same[ri]
        } else {
            f64::NAN
        };
        let g2_opp = if exp_opp[ri] > 0.0 {
            obs_opp[ri] as f64 / exp_opp[ri]
        } else {
            f64::NAN
        };
        bins.push(SpatialCoincidenceBin {
            radius_px,
            g2_total: g2_tot,
            g2_same_pol: g2_same,
            g2_opp_pol: g2_opp,
            observed_pairs: obs_tot[ri],
            expected_indep_pairs: exp_tot[ri],
        });
    }

    let far_tot = bins.last().map_or(f64::NAN, |b| b.g2_total);
    let far_same = bins.last().map_or(f64::NAN, |b| b.g2_same_pol);
    let half_excess_radius_px = estimate_half_excess_radius(&bins, far_same);

    SpatialCoincidenceResult {
        dt_us,
        sampled_events: sampled,
        bins,
        far_ring_g2_total: far_tot,
        far_ring_g2_same_pol: far_same,
        half_excess_radius_px,
        wall_s: wall0.elapsed().as_secs_f64(),
    }
}

fn estimate_half_excess_radius(bins: &[SpatialCoincidenceBin], far_same: f64) -> Option<f64> {
    let first = bins.first()?;
    if !first.g2_same_pol.is_finite() || !far_same.is_finite() {
        return None;
    }
    let peak_excess = first.g2_same_pol - far_same;
    if peak_excess <= 0.15 {
        return None;
    }
    let half_target = far_same + 0.5 * peak_excess;
    for pair in bins.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if a.g2_same_pol >= half_target && b.g2_same_pol <= half_target {
            let span = a.g2_same_pol - b.g2_same_pol;
            let frac = if span > 1e-12 {
                (a.g2_same_pol - half_target) / span
            } else {
                0.0
            };
            return Some(a.radius_px + frac * (b.radius_px - a.radius_px));
        }
    }
    None
}

/// Evaluate exact Hann-windowed DFT power spectrum of the 1 ms event-rate trace
/// over `[t_lo, t_hi)` to test for periodic illumination ripple (50/100 Hz mains).
pub fn analyze_rate_spectrum(
    events: &[EventCd],
    t_lo_us: u64,
    t_hi_us: u64,
    bin_us: u64,
) -> RateSpectrumResult {
    let bin = bin_us.max(500);
    let n_bins = (t_hi_us.saturating_sub(t_lo_us) / bin) as usize;
    if n_bins < 16 {
        return RateSpectrumResult {
            bin_ms: bin as f64 * 1e-3,
            n_bins,
            duration_s: (n_bins as f64 * bin as f64) * 1e-6,
            median_power: f64::NAN,
            snr_50hz: f64::NAN,
            snr_100hz: f64::NAN,
            snr_150hz: f64::NAN,
            snr_200hz: f64::NAN,
            top_peaks: vec![],
        };
    }

    let t_end = t_lo_us + n_bins as u64 * bin;
    let seg = slice_window(events, t_lo_us, t_end);
    let mut series = vec![0.0f64; n_bins];
    for e in seg {
        let idx = ((e.t_sensor_us - t_lo_us) / bin) as usize;
        if idx < n_bins {
            series[idx] += 1.0;
        }
    }
    let mean = series.iter().sum::<f64>() / n_bins as f64;
    // Subtract mean and apply Hann window.
    let mut win_series = Vec::with_capacity(n_bins);
    for (i, &val) in series.iter().enumerate() {
        let w_hann = 0.5 * (1.0 - (2.0 * PI * i as f64 / (n_bins - 1) as f64).cos());
        win_series.push((val - mean) * w_hann);
    }

    let fs_hz = 1e6 / bin as f64;
    let n_freqs = n_bins / 2;
    let df = fs_hz / n_bins as f64;
    let mut powers = Vec::with_capacity(n_freqs);
    for k in 1..=n_freqs {
        let omega = 2.0 * PI * k as f64 / n_bins as f64;
        let mut re = 0.0f64;
        let mut im = 0.0f64;
        for (n, &x) in win_series.iter().enumerate() {
            let ang = omega * n as f64;
            re += x * ang.cos();
            im -= x * ang.sin();
        }
        powers.push((k as f64 * df, (re * re + im * im) / (n_bins as f64)));
    }

    let mut sorted_p: Vec<f64> = powers.iter().map(|&(_, p)| p).collect();
    sorted_p.sort_by(f64::total_cmp);
    let med_p = median_sorted(&sorted_p).max(1e-18);

    let band_snr = |target_hz: f64| -> f64 {
        let mut best = 0.0f64;
        for &(f, p) in &powers {
            if (f - target_hz).abs() <= df.max(2.5) && p > best {
                best = p;
            }
        }
        best / med_p
    };

    let mut ranked = powers.clone();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    let top_peaks: Vec<SpectralPeak> = ranked
        .into_iter()
        .take(5)
        .map(|(f, p)| SpectralPeak {
            freq_hz: f,
            power: p,
            snr_vs_median: p / med_p,
        })
        .collect();

    RateSpectrumResult {
        bin_ms: bin as f64 * 1e-3,
        n_bins,
        duration_s: (n_bins as f64 * bin as f64) * 1e-6,
        median_power: med_p,
        snr_50hz: band_snr(50.0),
        snr_100hz: band_snr(100.0),
        snr_150hz: band_snr(150.0),
        snr_200hz: band_snr(200.0),
        top_peaks,
    }
}

/// Evaluate exact unbinned Rayleigh/Schuster phase-locking (`Z(f1), Z(2*f1)`)
/// and local mains-excluded sideband-normalized amplitude SNR at `drive_hz` and
/// `2 * drive_hz` across three event-domain representations:
/// 1. Raw CD events,
/// 2. Causal 50 ms single-pixel same-polarity continuations (rejecting alternating
///    ON<->OFF photoreceptor shot-noise chatter),
/// 3. Same-polarity spatial-coincidence alarms (`tile=8, dt=500 us, min_px=5`)
///    with drive-aware refractory spacing (`<= period / 8`) so `1..100 Hz`
///    excitation does not alias.
pub fn analyze_harmonic_drive(
    events: &[EventCd],
    geometry: SensorGeometry,
    drive_hz: f64,
    t_lo_us: u64,
    t_hi_us: u64,
) -> HarmonicDriveResult {
    let wall0 = Instant::now();
    let seg = slice_window(events, t_lo_us, t_hi_us);
    let dur_us = t_hi_us.saturating_sub(t_lo_us);
    let duration_s = dur_us as f64 * 1e-6;
    let mains_overlap_warning = [50.0, 100.0, 150.0, 200.0]
        .iter()
        .any(|&m| (drive_hz - m).abs() < 2.0 || (2.0 * drive_hz - m).abs() < 2.0);

    let empty_stream = HarmonicStreamResult {
        n_events: 0,
        rate_hz: 0.0,
        rayleigh_z_f1: f64::NAN,
        rayleigh_z_f2: f64::NAN,
        amp_snr_f1: f64::NAN,
        amp_snr_f2: f64::NAN,
        amp_snr_best: f64::NAN,
        dominant_harmonic: 1,
    };

    if seg.is_empty() || duration_s <= 0.0 || !drive_hz.is_finite() || drive_hz <= 0.0 {
        return HarmonicDriveResult {
            drive_hz,
            duration_s,
            mains_overlap_warning,
            same_pol_fraction: f64::NAN,
            lv: f64::NAN,
            raw: empty_stream.clone(),
            same_pol: empty_stream.clone(),
            coincidence: empty_stream,
            best_evs_amp_snr: f64::NAN,
            wall_s: wall0.elapsed().as_secs_f64(),
        };
    }

    // Single pass to compute same-polarity continuations + circuit diagnostics (same_pol_fraction, Lv).
    const MAX_CONTINUATION_GAP_US: u64 = 50_000;
    let w = geometry.width as usize;
    let h = geometry.height as usize;
    let npix = w * h;
    let mut last_pol = vec![0u8; npix];
    let mut last_t = vec![u64::MAX; npix];
    let mut prev_dt = vec![0u64; npix];
    let mut has_prev_dt = vec![false; npix];
    let mut raw_ts = Vec::with_capacity(seg.len());
    let mut same_pol_ts = Vec::with_capacity(seg.len() / 2);
    let mut same_trans = 0u64;
    let mut opp_trans = 0u64;
    let mut lv_sum = 0.0f64;
    let mut lv_cnt = 0u64;

    for e in seg {
        raw_ts.push(e.t_sensor_us);
        let x = e.x as usize;
        let y = e.y as usize;
        if x >= w || y >= h {
            continue;
        }
        let idx = y * w + x;
        let p = if e.polarity { 2u8 } else { 1u8 };
        let prev_p = last_pol[idx];
        let prev_t = last_t[idx];
        if prev_p != 0 && prev_t != u64::MAX {
            let dt = e.t_sensor_us.saturating_sub(prev_t);
            if prev_p == p {
                same_trans += 1;
                if dt <= MAX_CONTINUATION_GAP_US {
                    same_pol_ts.push(e.t_sensor_us);
                }
            } else {
                opp_trans += 1;
            }
            if has_prev_dt[idx] {
                let d0 = prev_dt[idx] as f64;
                let d1 = dt as f64;
                let denom = d0 + d1;
                if denom > 0.0 {
                    let r = (d0 - d1) / denom;
                    lv_sum += r * r;
                    lv_cnt += 1;
                }
            }
            prev_dt[idx] = dt;
            has_prev_dt[idx] = true;
        }
        last_pol[idx] = p;
        last_t[idx] = e.t_sensor_us;
    }

    let trans_tot = same_trans + opp_trans;
    let same_pol_fraction = if trans_tot > 0 {
        same_trans as f64 / trans_tot as f64
    } else {
        f64::NAN
    };
    let lv = if lv_cnt > 0 {
        3.0 * lv_sum / lv_cnt as f64
    } else {
        f64::NAN
    };

    // Drive-aware refractory: <= period / 8 so 100 Hz (200 Hz rectified) never aliases.
    let period_us = (1e6 / drive_hz).round() as u64;
    let coinc_refrac_us = (period_us / 8).clamp(500, 10_000);
    let coinc_res = run_spatial_coincidence_detector(
        seg,
        geometry,
        CoincidenceConfig {
            tile_px: 8,
            coincidence_us: 500,
            min_distinct_pixels: 5,
            eval_start_us: t_lo_us,
            refractory_us: coinc_refrac_us,
            same_polarity_only: true,
        },
    );
    let coinc_ts: Vec<u64> = coinc_res.alarms.iter().map(|a| a.t_sensor_us).collect();

    let raw = harmonic_metrics_for_timestamps(&raw_ts, drive_hz, t_lo_us, t_hi_us);
    let same_pol = harmonic_metrics_for_timestamps(&same_pol_ts, drive_hz, t_lo_us, t_hi_us);
    let coincidence = harmonic_metrics_for_timestamps(&coinc_ts, drive_hz, t_lo_us, t_hi_us);

    let mut best_evs = f64::NAN;
    for cand in [same_pol.amp_snr_best, coincidence.amp_snr_best] {
        if cand.is_finite() && (!best_evs.is_finite() || cand > best_evs) {
            best_evs = cand;
        }
    }
    if !best_evs.is_finite() {
        best_evs = raw.amp_snr_best;
    }

    HarmonicDriveResult {
        drive_hz,
        duration_s,
        mains_overlap_warning,
        same_pol_fraction,
        lv,
        raw,
        same_pol,
        coincidence,
        best_evs_amp_snr: best_evs,
        wall_s: wall0.elapsed().as_secs_f64(),
    }
}

fn harmonic_metrics_for_timestamps(
    timestamps_us: &[u64],
    drive_hz: f64,
    t_lo_us: u64,
    t_hi_us: u64,
) -> HarmonicStreamResult {
    let dur_us = t_hi_us.saturating_sub(t_lo_us);
    let duration_s = dur_us as f64 * 1e-6;
    let n = timestamps_us.len();
    if n < 8 || duration_s <= 0.0 || !drive_hz.is_finite() || drive_hz <= 0.0 {
        return HarmonicStreamResult {
            n_events: n,
            rate_hz: if duration_s > 0.0 {
                n as f64 / duration_s
            } else {
                0.0
            },
            rayleigh_z_f1: f64::NAN,
            rayleigh_z_f2: f64::NAN,
            amp_snr_f1: f64::NAN,
            amp_snr_f2: f64::NAN,
            amp_snr_best: f64::NAN,
            dominant_harmonic: 1,
        };
    }

    // 1. Exact unbinned continuous-time Rayleigh/Schuster vector strength at f1 and 2*f1
    //    using one sin_cos per event plus double-angle identities.
    let omega1 = 2.0 * PI * drive_hz * 1e-6;
    let mut c1 = 0.0f64;
    let mut s1 = 0.0f64;
    let mut c2 = 0.0f64;
    let mut s2 = 0.0f64;
    for &t in timestamps_us {
        let dt = t.saturating_sub(t_lo_us) as f64;
        let (sin1, cos1) = (omega1 * dt).sin_cos();
        c1 += cos1;
        s1 += sin1;
        c2 += 2.0 * cos1 * cos1 - 1.0;
        s2 += 2.0 * sin1 * cos1;
    }
    let nf = n as f64;
    let rayleigh_z_f1 = 2.0 * (c1 * c1 + s1 * s1) / nf;
    let rayleigh_z_f2 = 2.0 * (c2 * c2 + s2 * s2) / nf;

    // 2. Local sideband-normalized Hann-windowed amplitude SNR at f1 and 2*f1.
    //    Choose fine bin size (fs >= 40 * drive_hz, max 1 ms) so sinc attenuation < 0.8%.
    let bin_us: u64 = if drive_hz >= 80.0 {
        200
    } else if drive_hz >= 20.0 {
        250
    } else {
        1_000
    };
    let n_bins = (dur_us / bin_us) as usize;
    if n_bins < 32 {
        return HarmonicStreamResult {
            n_events: n,
            rate_hz: n as f64 / duration_s,
            rayleigh_z_f1,
            rayleigh_z_f2,
            amp_snr_f1: f64::NAN,
            amp_snr_f2: f64::NAN,
            amp_snr_best: f64::NAN,
            dominant_harmonic: if rayleigh_z_f2 > rayleigh_z_f1 { 2 } else { 1 },
        };
    }

    let mut counts = vec![0.0f64; n_bins];
    for &t in timestamps_us {
        let bi = (t.saturating_sub(t_lo_us) / bin_us) as usize;
        if bi < n_bins {
            counts[bi] += 1.0;
        }
    }
    let mean = counts.iter().sum::<f64>() / n_bins as f64;
    let denom_hann = (n_bins - 1) as f64;
    for (i, v) in counts.iter_mut().enumerate() {
        let w_hann = 0.5 * (1.0 - (2.0 * PI * i as f64 / denom_hann).cos());
        *v = (*v - mean) * w_hann;
    }

    let fs_hz = 1e6 / bin_us as f64;
    let t_eff = n_bins as f64 / fs_hz;
    let amp_snr_f1 = eval_local_harmonic_amp_snr(&counts, fs_hz, t_eff, drive_hz, drive_hz);
    let amp_snr_f2 = eval_local_harmonic_amp_snr(&counts, fs_hz, t_eff, 2.0 * drive_hz, drive_hz);

    let (amp_snr_best, dominant_harmonic) = match (amp_snr_f1.is_finite(), amp_snr_f2.is_finite()) {
        (true, true) => {
            if amp_snr_f2 > amp_snr_f1 {
                (amp_snr_f2, 2)
            } else {
                (amp_snr_f1, 1)
            }
        }
        (true, false) => (amp_snr_f1, 1),
        (false, true) => (amp_snr_f2, 2),
        (false, false) => (f64::NAN, 1),
    };

    HarmonicStreamResult {
        n_events: n,
        rate_hz: n as f64 / duration_s,
        rayleigh_z_f1,
        rayleigh_z_f2,
        amp_snr_f1,
        amp_snr_f2,
        amp_snr_best,
        dominant_harmonic,
    }
}

/// Evaluate Hann-windowed periodogram power at one exact frequency `freq_hz`
/// using a renormalized unit-circle phasor recurrence (numerically exact from
/// sub-Hz to Nyquist with zero per-sample trig overhead).
fn exact_dft_power(series: &[f64], fs_hz: f64, freq_hz: f64) -> f64 {
    let omega = 2.0 * PI * freq_hz / fs_hz;
    let (sw, cw) = omega.sin_cos();
    let mut cos_k = 1.0f64;
    let mut sin_k = 0.0f64;
    let mut re = 0.0f64;
    let mut im = 0.0f64;
    for (i, &x) in series.iter().enumerate() {
        re += x * cos_k;
        im -= x * sin_k;
        let next_c = cos_k * cw - sin_k * sw;
        let next_s = sin_k * cw + cos_k * sw;
        cos_k = next_c;
        sin_k = next_s;
        if (i & 1023) == 1023 {
            let norm = (cos_k * cos_k + sin_k * sin_k).sqrt();
            if norm > 0.0 {
                cos_k /= norm;
                sin_k /= norm;
            }
        }
    }
    (re * re + im * im) / series.len().max(1) as f64
}

fn eval_local_harmonic_amp_snr(
    win_series: &[f64],
    fs_hz: f64,
    duration_s: f64,
    target_hz: f64,
    base_drive_hz: f64,
) -> f64 {
    let df = 1.0 / duration_s.max(1e-6);
    if target_hz <= 1.5 * df || target_hz >= 0.45 * fs_hz {
        return f64::NAN;
    }

    // Small ±1.0*df search around target_hz absorbs crystal clock mismatch between
    // waveform generator and EVK4 without inflating null peak bias.
    let mut p_target = 0.0f64;
    for step in -2..=2i32 {
        let f = target_hz + (step as f64) * 0.5 * df;
        if f > df && f < 0.48 * fs_hz {
            let p = exact_dft_power(win_series, fs_hz, f);
            if p > p_target {
                p_target = p;
            }
        }
    }

    // Build clean local sideband frequencies avoiding integer drive harmonics and
    // 50/100/150/200 Hz mains harmonics.
    let step_hz = (2.5 * df).max(0.04 * target_hz);
    let harm_guard = (2.0 * df).max(0.03 * base_drive_hz);
    let mains_guard = (2.0 * df).max(1.5);
    let mut sidebands = Vec::with_capacity(24);
    for k in 2..=13i32 {
        for sign in [-1.0f64, 1.0f64] {
            let f = target_hz + sign * (k as f64) * step_hz;
            if f <= 2.5 * df || f >= 0.46 * fs_hz {
                continue;
            }
            let near_drive_harm =
                (1..=6u32).any(|m| (f - m as f64 * base_drive_hz).abs() < harm_guard);
            let near_mains = [50.0, 100.0, 150.0, 200.0]
                .iter()
                .any(|&m| (f - m).abs() < mains_guard);
            if near_drive_harm || near_mains {
                continue;
            }
            sidebands.push(exact_dft_power(win_series, fs_hz, f));
            if sidebands.len() >= 20 {
                break;
            }
        }
        if sidebands.len() >= 20 {
            break;
        }
    }
    if sidebands.len() < 4 {
        return f64::NAN;
    }
    sidebands.sort_by(f64::total_cmp);
    // For Exp(mean) periodogram noise, median = mean * ln(2), so median / ln(2) is an
    // outlier-robust estimator of the local noise PSD mean.
    let noise_psd = (median_sorted(&sidebands) / std::f64::consts::LN_2).max(1e-18);
    (p_target / noise_psd).sqrt()
}

/// True `O(N)` single-pass chronological Page's CUSUM with optional tile pooling
/// and optional quiet-Fano quasi-likelihood dispersion correction.
///
/// Zero global sorting, zero per-event heap allocations; mutable state per channel
/// fits in L2 cache (`tile=8` => 14,400 channels => ~345 KB).
pub fn run_streaming_cusum(
    events: &[EventCd],
    geometry: SensorGeometry,
    cfg: StreamingCusumConfig,
) -> StreamingCusumResult {
    let wall0 = Instant::now();
    let tile = cfg.tile_px.max(1) as usize;
    let w = geometry.width as usize;
    let h = geometry.height as usize;
    let cols = w.div_ceil(tile);
    let rows = h.div_ceil(tile);
    let n_ch = rows * cols;
    let w_px = tile * tile;

    if events.is_empty() || cfg.calib_end_us <= cfg.calib_start_us || cfg.rate_ratio <= 1.0 {
        return StreamingCusumResult {
            tile_px: cfg.tile_px.max(1),
            support_w_px: w_px,
            cols,
            rows,
            n_channels: n_ch,
            n_qualifying: 0,
            median_quiet_fano: f64::NAN,
            alarms: vec![],
            max_s: 0.0,
            wall_s: wall0.elapsed().as_secs_f64(),
        };
    }

    let same_pol_only = matches!(cfg.mode, CusumMode::PolarityCoherentUcb { .. });
    let ucb_z = match cfg.mode {
        CusumMode::PolarityCoherentUcb { ucb_z, .. } => ucb_z.max(0.0),
        _ => 0.0,
    };
    let fano_win_opt = match cfg.mode {
        CusumMode::PlainPoisson => None,
        CusumMode::QuasiDispersion { fano_window_us }
        | CusumMode::PolarityCoherentUcb { fano_window_us, .. } => Some(fano_window_us),
    };

    // Optional single-pixel polarity-continuation filter: passes only events matching
    // that pixel's immediately preceding polarity within a causal slope window (50 ms),
    // suppressing both alternating ON<->OFF shot-noise chatter (Graca et al. 2023) and
    // stale polarity memory carried across long silent intervals.
    const MAX_CONTINUATION_GAP_US: u64 = 50_000;
    let filtered_storage: Vec<EventCd>;
    let stream: &[EventCd] = if same_pol_only {
        let mut last_pol = vec![0u8; w * h];
        let mut last_pix_t = vec![0u64; w * h];
        let mut kept = Vec::with_capacity(events.len() / 2);
        for e in events {
            let x = e.x as usize;
            let y = e.y as usize;
            if x >= w || y >= h {
                continue;
            }
            let pidx = y * w + x;
            let code = if e.polarity { 2u8 } else { 1u8 };
            if last_pol[pidx] == code
                && e.t_sensor_us.saturating_sub(last_pix_t[pidx]) <= MAX_CONTINUATION_GAP_US
            {
                kept.push(*e);
            }
            last_pol[pidx] = code;
            last_pix_t[pidx] = e.t_sensor_us;
        }
        filtered_storage = kept;
        &filtered_storage
    } else {
        events
    };

    // 1. Calibrate per-channel quiet rate lam0 (and raw illumination activity mask).
    let raw_cal_seg = slice_window(events, cfg.calib_start_us, cfg.calib_end_us);
    let mut raw_cal_counts = vec![0u64; n_ch];
    for e in raw_cal_seg {
        let x = e.x as usize;
        let y = e.y as usize;
        if x < w && y < h {
            let ch = (y / tile) * cols + (x / tile);
            raw_cal_counts[ch] += 1;
        }
    }

    let cal_seg = slice_window(stream, cfg.calib_start_us, cfg.calib_end_us);
    let cal_dur_s = (cfg.calib_end_us - cfg.calib_start_us) as f64 * 1e-6;
    let mut cal_counts = vec![0u64; n_ch];
    for e in cal_seg {
        let x = e.x as usize;
        let y = e.y as usize;
        if x < w && y < h {
            let ch = (y / tile) * cols + (x / tile);
            cal_counts[ch] += 1;
        }
    }

    // Optional per-channel quiet Fano dispersion factor for quasi-likelihood adjustment.
    let mut inv_disp = vec![1.0f64; n_ch];
    let mut median_quiet_fano = 1.0f64;
    if let Some(fano_window_us) = fano_win_opt {
        let (fanos, _, _) = tile_fano_factors(
            stream,
            geometry,
            cfg.tile_px.max(1),
            fano_window_us,
            cfg.calib_start_us,
            cfg.calib_end_us,
        );
        let mut valid_f: Vec<f64> = Vec::new();
        for ch in 0..n_ch {
            if raw_cal_counts[ch] >= cfg.min_calib_events && fanos[ch].is_finite() {
                let f_clamped = fanos[ch].max(1.0);
                inv_disp[ch] = 1.0 / f_clamped;
                valid_f.push(fanos[ch]);
            }
        }
        valid_f.sort_by(f64::total_cmp);
        if !valid_f.is_empty() {
            median_quiet_fano = median_sorted(&valid_f);
        }
    }

    // Precompute per-channel drift penalty `(gamma - 1) * lam0 / F_c` and reward `ln(gamma) / F_c`.
    let log_ratio = cfg.rate_ratio.ln();
    let ratio_m1 = cfg.rate_ratio - 1.0;
    let mut qual = vec![false; n_ch];
    let mut reward = vec![0.0f64; n_ch];
    let mut penalty_per_us = vec![0.0f64; n_ch];
    let mut n_qualifying = 0usize;

    for ch in 0..n_ch {
        if raw_cal_counts[ch] >= cfg.min_calib_events {
            qual[ch] = true;
            n_qualifying += 1;
            let n_eff = if ucb_z > 0.0 {
                let n_p1 = cal_counts[ch] as f64 + 1.0;
                n_p1 + ucb_z * n_p1.sqrt()
            } else {
                cal_counts[ch] as f64
            };
            let lam0 = n_eff / cal_dur_s;
            let scale = inv_disp[ch];
            reward[ch] = log_ratio * scale;
            penalty_per_us[ch] = ratio_m1 * lam0 * 1e-6 * scale;
        }
    }

    if n_qualifying == 0 {
        return StreamingCusumResult {
            tile_px: cfg.tile_px.max(1),
            support_w_px: w_px,
            cols,
            rows,
            n_channels: n_ch,
            n_qualifying: 0,
            median_quiet_fano,
            alarms: vec![],
            max_s: 0.0,
            wall_s: wall0.elapsed().as_secs_f64(),
        };
    }

    // 2. Single chronological pass over all events from `eval_start_us` onward.
    let e0 = stream.partition_point(|e| e.t_sensor_us < cfg.eval_start_us);
    let mut last_t = vec![u64::MAX; n_ch];
    let mut state_s = vec![0.0f64; n_ch];
    let mut blocked_until = vec![0u64; n_ch];
    let mut fired_once = vec![false; n_ch];
    let mut alarms: Vec<CusumAlarm> = Vec::new();
    let mut max_s = 0.0f64;

    for e in &stream[e0..] {
        let x = e.x as usize;
        let y = e.y as usize;
        if x >= w || y >= h {
            continue;
        }
        let ch = (y / tile) * cols + (x / tile);
        if !qual[ch] {
            continue;
        }
        let t = e.t_sensor_us;
        let prev = last_t[ch];
        // First event in channel anchors its clock (no free +log_ratio credit).
        if prev == u64::MAX {
            last_t[ch] = t;
            continue;
        }
        let dt_us = t.saturating_sub(prev);
        last_t[ch] = t;

        if !cfg.reset_on_alarm && fired_once[ch] {
            continue;
        }
        if cfg.reset_on_alarm && t < blocked_until[ch] {
            continue;
        }

        let inc = reward[ch] - penalty_per_us[ch] * (dt_us as f64);
        let next_s = (state_s[ch] + inc).max(0.0);
        if next_s > max_s {
            max_s = next_s;
        }
        if next_s > cfg.threshold {
            alarms.push(CusumAlarm {
                t_sensor_us: t,
                channel: ch as u32,
            });
            if cfg.reset_on_alarm {
                state_s[ch] = 0.0;
                blocked_until[ch] = t.saturating_add(cfg.refractory_us);
            } else {
                state_s[ch] = next_s;
                fired_once[ch] = true;
            }
        } else {
            state_s[ch] = next_s;
        }
    }

    StreamingCusumResult {
        tile_px: cfg.tile_px.max(1),
        support_w_px: w_px,
        cols,
        rows,
        n_channels: n_ch,
        n_qualifying,
        median_quiet_fano,
        alarms,
        max_s,
        wall_s: wall0.elapsed().as_secs_f64(),
    }
}

/// Event-driven local spatial-coincidence detector: no frame binning, fires when
/// `min_distinct_pixels` distinct pixels inside a `tile_px x tile_px` receptive field
/// have fired within the trailing `coincidence_us` window.
pub fn run_spatial_coincidence_detector(
    events: &[EventCd],
    geometry: SensorGeometry,
    cfg: CoincidenceConfig,
) -> CoincidenceResult {
    let wall0 = Instant::now();
    let tile = cfg.tile_px.max(1) as usize;
    let w = geometry.width as usize;
    let h = geometry.height as usize;
    let cols = w.div_ceil(tile);
    let rows = h.div_ceil(tile);
    let n_ch = rows * cols;
    let npix = w * h;

    let e0 = events.partition_point(|e| e.t_sensor_us < cfg.eval_start_us);
    let mut pix_last_t = vec![u64::MAX; npix];
    let mut pix_last_pol = vec![false; npix];
    let mut blocked_until = vec![0u64; n_ch];
    let mut alarms: Vec<CusumAlarm> = Vec::new();
    let min_req = cfg.min_distinct_pixels.max(1) as usize;

    for e in &events[e0..] {
        let x = e.x as usize;
        let y = e.y as usize;
        if x >= w || y >= h {
            continue;
        }
        let t = e.t_sensor_us;
        let pidx = y * w + x;
        pix_last_t[pidx] = t;
        pix_last_pol[pidx] = e.polarity;

        let tx = x / tile;
        let ty = y / tile;
        let ch = ty * cols + tx;
        if t < blocked_until[ch] {
            continue;
        }

        // Count distinct pixels in this receptive field active within `coincidence_us`.
        let x0 = tx * tile;
        let y0 = ty * tile;
        let x1 = (x0 + tile).min(w);
        let y1 = (y0 + tile).min(h);
        let cutoff = t.saturating_sub(cfg.coincidence_us);
        let mut active_distinct = 0usize;
        'scan: for py in y0..y1 {
            let row_off = py * w;
            for px in x0..x1 {
                let p = row_off + px;
                let pt = pix_last_t[p];
                if pt != u64::MAX
                    && pt >= cutoff
                    && (!cfg.same_polarity_only || pix_last_pol[p] == e.polarity)
                {
                    active_distinct += 1;
                    if active_distinct >= min_req {
                        break 'scan;
                    }
                }
            }
        }
        if active_distinct >= min_req {
            alarms.push(CusumAlarm {
                t_sensor_us: t,
                channel: ch as u32,
            });
            blocked_until[ch] = t.saturating_add(cfg.refractory_us);
        }
    }

    CoincidenceResult {
        tile_px: cfg.tile_px.max(1),
        alarms,
        wall_s: wall0.elapsed().as_secs_f64(),
    }
}

/// Score chronological alarms against reference contact anchors and quiet intervals.
pub fn score_alarms(
    alarms: &[CusumAlarm],
    anchors_us: &[u64],
    horizon_us: u64,
    quiet_intervals_us: &[(u64, u64)],
) -> AlarmScore {
    let mut lats_ms: Vec<f64> = Vec::with_capacity(anchors_us.len());
    for &anc in anchors_us {
        let i0 = alarms.partition_point(|a| a.t_sensor_us < anc);
        if let Some(hit) = alarms.get(i0)
            && hit.t_sensor_us <= anc.saturating_add(horizon_us)
        {
            lats_ms.push((hit.t_sensor_us - anc) as f64 * 1e-3);
        }
    }
    lats_ms.sort_by(f64::total_cmp);

    let mut quiet_s = 0.0f64;
    let mut quiet_alarms = 0usize;
    for &(lo, hi) in quiet_intervals_us {
        if hi <= lo {
            continue;
        }
        quiet_s += (hi - lo) as f64 * 1e-6;
        let q0 = alarms.partition_point(|a| a.t_sensor_us < lo);
        let q1 = alarms.partition_point(|a| a.t_sensor_us < hi);
        quiet_alarms += q1.saturating_sub(q0);
    }

    let n_anchors = anchors_us.len();
    let n_detected = lats_ms.len();
    AlarmScore {
        n_anchors,
        n_detected,
        detection_frac: if n_anchors > 0 {
            n_detected as f64 / n_anchors as f64
        } else {
            f64::NAN
        },
        median_latency_ms: median_sorted(&lats_ms),
        quiet_far_hz: if quiet_s > 0.0 {
            quiet_alarms as f64 / quiet_s
        } else {
            f64::NAN
        },
        total_alarms: alarms.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(t: u64, x: u16, y: u16, polarity: bool) -> EventCd {
        EventCd {
            t_sensor_us: t,
            x,
            y,
            polarity,
        }
    }

    // Simple deterministic SplitMix64 PRNG so tests need zero extra dependencies.
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn next_f64(&mut self) -> f64 {
            // (0, 1) open on 0
            ((self.next_u64() >> 11) as f64 + 0.5) / ((1u64 << 53) as f64)
        }
        fn exp_us(&mut self, rate_hz: f64) -> u64 {
            let dt_s = -self.next_f64().ln() / rate_hz;
            (dt_s * 1e6).round().max(1.0) as u64
        }
    }

    #[test]
    fn regular_vs_poisson_vs_bursty_lv_and_cv() {
        let geo = SensorGeometry {
            width: 4,
            height: 4,
        };
        // 1. Strictly periodic clock (1000 us): CV = 0, Lv = 0.
        let reg: Vec<EventCd> = (0..200u64).map(|i| ev(i * 1_000, 1, 1, true)).collect();
        let s_reg = analyze_pixel_process(&reg, geo, Some(200_000));
        assert!(s_reg.iei.cv < 1e-9);
        assert!(s_reg.iei.lv < 1e-9);

        // 2. Homogeneous Poisson pixel: CV ~ 1, Lv ~ 1.
        let mut rng = Rng(42);
        let mut pois = Vec::with_capacity(4000);
        let mut t = 0u64;
        for _ in 0..4000 {
            t += rng.exp_us(500.0);
            pois.push(ev(t, 2, 2, rng.next_u64() & 1 == 1));
        }
        let s_pois = analyze_pixel_process(&pois, geo, Some(t));
        assert!((s_pois.iei.cv - 1.0).abs() < 0.08, "cv={}", s_pois.iei.cv);
        assert!((s_pois.iei.lv - 1.0).abs() < 0.08, "lv={}", s_pois.iei.lv);

        // 3. Bursty alternating (50 us pairs separated by 5000 us quiet): Lv >> 1.
        let mut bursty = Vec::new();
        let mut tb = 0u64;
        for _ in 0..300 {
            bursty.push(ev(tb, 0, 0, true));
            tb += 50;
            bursty.push(ev(tb, 0, 0, false));
            tb += 5_000;
        }
        let s_b = analyze_pixel_process(&bursty, geo, Some(tb));
        assert!(s_b.iei.lv > 2.0, "lv={}", s_b.iei.lv);
        assert!(s_b.polarity.same_pol_fraction < 0.01);
    }

    #[test]
    fn fano_factor_distinguishes_poisson_from_correlated_grain_bursts() {
        let geo = SensorGeometry {
            width: 16,
            height: 16,
        };
        // Independent Poisson across 4x4 tiles -> Fano ~ 1.0 at tile=1 and tile=4.
        let mut rng = Rng(7);
        let mut events = Vec::new();
        for y in 0..16u16 {
            for x in 0..16u16 {
                let mut t = 0u64;
                while t < 2_000_000 {
                    t += rng.exp_us(40.0);
                    if t < 2_000_000 {
                        events.push(ev(t, x, y, true));
                    }
                }
            }
        }
        events.sort_by_key(|e| e.t_sensor_us);
        let scales = analyze_dispersion_scales(&events, geo, &[1, 4], 10_000, 0, 2_000_000, 20);
        assert!((scales[0].median_fano - 1.0).abs() < 0.15);
        assert!((scales[1].median_fano - 1.0).abs() < 0.15);

        // Now inject coherent 4x4 grain bursts (all 16 pixels fire together): F(4) >> F(1).
        let mut coh = Vec::new();
        let mut t = 0u64;
        while t < 2_000_000 {
            t += rng.exp_us(120.0);
            if t >= 2_000_000 {
                break;
            }
            for dy in 0..4u16 {
                for dx in 0..4u16 {
                    coh.push(ev(t, dx, dy, true));
                }
            }
        }
        let c_scales = analyze_dispersion_scales(&coh, geo, &[1, 4], 10_000, 0, 2_000_000, 20);
        assert!((c_scales[0].median_fano - 1.0).abs() < 0.25);
        assert!(
            c_scales[1].median_fano > 10.0,
            "expected F(4) ~ 16, got {}",
            c_scales[1].median_fano
        );
    }

    #[test]
    fn spatial_coincidence_g2_is_unity_for_inhomogeneous_poisson_and_peaks_for_grains() {
        let geo = SensorGeometry {
            width: 64,
            height: 64,
        };
        let mut rng = Rng(99);
        // Strong static Gaussian beam profile (5x brighter at centre) of independent Poisson pixels.
        let mut indep = Vec::new();
        for y in 0..64u16 {
            for x in 0..64u16 {
                let dx = f64::from(x) - 32.0;
                let dy = f64::from(y) - 32.0;
                let rate = 30.0 + 150.0 * (-(dx * dx + dy * dy) / (2.0 * 10.0 * 10.0)).exp();
                let mut t = 0u64;
                while t < 500_000 {
                    t += rng.exp_us(rate);
                    if t < 500_000 {
                        indep.push(ev(t, x, y, rng.next_u64() & 1 == 1));
                    }
                }
            }
        }
        indep.sort_by_key(|e| e.t_sensor_us);
        let g2_indep = analyze_spatial_coincidence(&indep, geo, 0, 500_000, 1_000, 1);
        assert!(
            (g2_indep.bins[0].g2_total - 1.0).abs() < 0.12,
            "r=1 g2={}",
            g2_indep.bins[0].g2_total
        );
        assert!(g2_indep.half_excess_radius_px.is_none());

        // Inject coherent 3x3 same-polarity speckle flashes across the sensor: r=1..2 spikes, r=24 stays ~1.
        let mut grain = indep;
        let mut tg = 5_000u64;
        while tg < 495_000 {
            tg += 400;
            let cx = 8 + (rng.next_u64() % 48) as u16;
            let cy = 8 + (rng.next_u64() % 48) as u16;
            let pol = rng.next_u64() & 1 == 1;
            for dy in 0..3u16 {
                for dx in 0..3u16 {
                    grain.push(ev(tg + u64::from(dy * 3 + dx) * 10, cx + dx, cy + dy, pol));
                }
            }
        }
        grain.sort_by_key(|e| e.t_sensor_us);
        let g2_grain = analyze_spatial_coincidence(&grain, geo, 0, 500_000, 500, 1);
        assert!(
            g2_grain.bins[0].g2_same_pol > 2.0,
            "r=1 same g2={}",
            g2_grain.bins[0].g2_same_pol
        );
        assert!(g2_grain.far_ring_g2_same_pol < 1.3);
        assert!(g2_grain.bins[0].g2_same_pol > 1.8 * g2_grain.far_ring_g2_same_pol);
        let rad = g2_grain.half_excess_radius_px.unwrap_or(0.0);
        assert!((1.0..=4.0).contains(&rad), "estimated radius={rad}");
    }

    #[test]
    fn rate_spectrum_detects_100hz_mains_modulation() {
        let mut rng = Rng(11);
        let mut events = Vec::new();
        for ms in 0..2000u64 {
            let t_s = ms as f64 * 1e-3;
            let jitter = (rng.next_u64() % 7) as i64 - 3;
            let rate_per_ms = 20.0 + 8.0 * (2.0 * PI * 100.0 * t_s).sin() + jitter as f64;
            let n = rate_per_ms.round().max(1.0) as u64;
            for k in 0..n {
                events.push(ev(
                    ms * 1000 + (k * 900 / n),
                    (rng.next_u64() % 16) as u16,
                    0,
                    true,
                ));
            }
        }
        let spec = analyze_rate_spectrum(&events, 0, 2_000_000, 1_000);
        assert!(spec.snr_100hz > 100.0, "snr_100hz={}", spec.snr_100hz);
        assert!(spec.snr_50hz < 15.0, "snr_50hz={}", spec.snr_50hz);
        assert!(
            (spec.top_peaks[0].freq_hz - 100.0).abs() < 1.0,
            "top_peak={:?}",
            spec.top_peaks[0]
        );
    }

    #[test]
    fn streaming_cusum_matches_curriculum_worked_case_and_quasi_dispersion_tames_overdispersion() {
        let geo = SensorGeometry {
            width: 8,
            height: 8,
        };
        // Curriculum worked case: lam0 = 1 Hz, lam1 = 4 Hz (ratio=4), h=5.0.
        // Calibrate 10 s with 10 spikes -> lam0 = 1.0 Hz.
        let mut events = Vec::new();
        for i in 0..10u64 {
            events.push(ev(i * 1_000_000 + 500_000, 0, 0, true));
        }
        // Anchor spike at t=10.0s, 3 quiet gaps of 1.0s, then 5 burst gaps of 0.1s.
        let mut t = 10_000_000u64;
        events.push(ev(t, 0, 0, true));
        for _ in 0..3 {
            t += 1_000_000;
            events.push(ev(t, 0, 0, true));
        }
        for _ in 0..5 {
            t += 100_000;
            events.push(ev(t, 0, 0, true));
        }
        let res = run_streaming_cusum(
            &events,
            geo,
            StreamingCusumConfig {
                tile_px: 1,
                calib_start_us: 0,
                calib_end_us: 10_000_000,
                eval_start_us: 10_000_000,
                rate_ratio: 4.0,
                threshold: 5.0,
                min_calib_events: 10,
                reset_on_alarm: false,
                refractory_us: 0,
                mode: CusumMode::PlainPoisson,
            },
        );
        assert_eq!(res.alarms.len(), 1);
        assert_eq!(res.alarms[0].t_sensor_us, 13_500_000);
        assert!((res.max_s - 5.0 * (4.0f64.ln() - 0.3)).abs() < 1e-9);

        // Overdispersed stationary quiet bursts: all 16 pixels in a 4x4 tile fire together.
        let mut rng = Rng(555);
        let mut burst_q = Vec::new();
        let mut tq = 0u64;
        while tq < 4_000_000 {
            tq += rng.exp_us(30.0);
            if tq >= 4_000_000 {
                break;
            }
            for dy in 0..4u16 {
                for dx in 0..4u16 {
                    burst_q.push(ev(tq + u64::from(dy * 4 + dx) * 5, dx, dy, true));
                }
            }
        }
        let plain = run_streaming_cusum(
            &burst_q,
            geo,
            StreamingCusumConfig {
                tile_px: 4,
                calib_start_us: 0,
                calib_end_us: 2_000_000,
                eval_start_us: 2_000_000,
                rate_ratio: 2.0,
                threshold: 6.0,
                min_calib_events: 10,
                reset_on_alarm: true,
                refractory_us: 10_000,
                mode: CusumMode::PlainPoisson,
            },
        );
        let quasi = run_streaming_cusum(
            &burst_q,
            geo,
            StreamingCusumConfig {
                tile_px: 4,
                calib_start_us: 0,
                calib_end_us: 2_000_000,
                eval_start_us: 2_000_000,
                rate_ratio: 2.0,
                threshold: 6.0,
                min_calib_events: 10,
                reset_on_alarm: true,
                refractory_us: 10_000,
                mode: CusumMode::QuasiDispersion {
                    fano_window_us: 10_000,
                },
            },
        );
        assert!(
            quasi.alarms.len() < plain.alarms.len(),
            "quasi ({}) should suppress overdispersed false alarms vs plain ({})",
            quasi.alarms.len(),
            plain.alarms.len()
        );
    }

    #[test]
    fn spatial_coincidence_detector_rejects_single_pixel_chatter_and_catches_grain_hit() {
        let geo = SensorGeometry {
            width: 16,
            height: 16,
        };
        // One hot pixel chattering 100 times in 5 ms should NOT trigger min_distinct_pixels=4.
        let mut events: Vec<EventCd> = (0..100u64)
            .map(|i| ev(10_000 + i * 50, 2, 2, true))
            .collect();
        // Coherent 4-pixel grain activation at t=50 ms within 200 us.
        events.push(ev(50_000, 1, 1, true));
        events.push(ev(50_050, 1, 2, true));
        events.push(ev(50_100, 2, 1, true));
        events.push(ev(50_150, 2, 3, true));

        let res = run_spatial_coincidence_detector(
            &events,
            geo,
            CoincidenceConfig {
                tile_px: 4,
                coincidence_us: 500,
                min_distinct_pixels: 4,
                eval_start_us: 0,
                refractory_us: 5_000,
                same_polarity_only: true,
            },
        );
        assert_eq!(res.alarms.len(), 1);
        assert_eq!(res.alarms[0].t_sensor_us, 50_150);
    }

    #[test]
    fn polarity_coherent_ucb_cusum_rejects_alternating_chatter_and_detects_monotonic_staircase() {
        let geo = SensorGeometry {
            width: 8,
            height: 8,
        };
        let mut events = Vec::new();
        // Calibration (0..1s): 20 alternating ON/OFF noise events at pixel (1,1).
        for i in 0..20u64 {
            events.push(ev(i * 50_000, 1, 1, i % 2 == 0));
        }
        // Quiet evaluation (1..2s): rapid alternating ON/OFF chatter burst (50 events in 50 ms).
        for i in 0..50u64 {
            events.push(ev(1_200_000 + i * 1_000, 1, 1, i % 2 == 0));
        }
        // True monotonic speckle ramp at t=2.0s: 20 consecutive ON events 500 us apart.
        for i in 0..20u64 {
            events.push(ev(2_000_000 + i * 500, 1, 1, true));
        }

        let res = run_streaming_cusum(
            &events,
            geo,
            StreamingCusumConfig {
                tile_px: 4,
                calib_start_us: 0,
                calib_end_us: 1_000_000,
                eval_start_us: 1_000_000,
                rate_ratio: 2.0,
                threshold: 5.0,
                min_calib_events: 10,
                reset_on_alarm: false,
                refractory_us: 10_000,
                mode: CusumMode::PolarityCoherentUcb {
                    fano_window_us: 10_000,
                    ucb_z: 2.0,
                },
            },
        );
        assert_eq!(res.alarms.len(), 1);
        assert!(
            res.alarms[0].t_sensor_us >= 2_000_000,
            "should reject alternating chatter at 1.2s and alarm only on monotonic ramp at 2.0s, got {}",
            res.alarms[0].t_sensor_us
        );
    }

    #[test]
    fn harmonic_drive_detects_rectified_10hz_signal_buried_in_alternating_chatter() {
        let geo = SensorGeometry {
            width: 16,
            height: 16,
        };
        let mut rng = Rng(9001);
        let mut events = Vec::new();
        // 1. Heavy unmodulated alternating ON<->OFF photoreceptor shot noise across all 256 pixels (2.0 s).
        //    15 Hz/px (~12x real EVK4 quiet rate) => ~7,680 noise events vs. 480 signal events (16:1 noise/signal).
        for px in 0..256u16 {
            let x = px % 16;
            let y = px / 16;
            let mut t = rng.exp_us(15.0);
            let mut pol = px % 2 == 0;
            while t < 2_000_000 {
                events.push(ev(t, x, y, pol));
                pol = !pol; // pure alternating chatter
                t += rng.exp_us(15.0).max(500);
            }
        }
        // 2. Weak 10 Hz sinusoidal speckle bursts (peaks at 2 * 10 Hz = 20 Hz, same-pol grain of 6 pixels).
        let drive_hz = 10.0f64;
        let half_period_us = 50_000u64; // 20 Hz velocity peaks
        for k in 0..40u64 {
            let t_peak = 25_000 + k * half_period_us;
            let pol = k % 2 == 0;
            // Two consecutive same-pol events per pixel inside a 6-pixel grain.
            for p in 0..6u16 {
                let x = 2 + (p % 3);
                let y = 2 + (p / 3);
                let jitter = rng.next_u64() % 180;
                events.push(ev(t_peak + jitter, x, y, pol));
                events.push(ev(t_peak + jitter + 400, x, y, pol));
            }
        }
        events.sort_by_key(|e| e.t_sensor_us);

        let res = analyze_harmonic_drive(&events, geo, drive_hz, 0, 2_000_000);
        assert!(!res.mains_overlap_warning);
        assert!(
            res.same_pol.amp_snr_f2 > 6.0,
            "same_pol 2*f0 SNR should clearly exceed 6.0, got {:.2}",
            res.same_pol.amp_snr_f2
        );
        assert!(
            res.same_pol.amp_snr_best > res.raw.amp_snr_best,
            "same_pol filter ({:.2}) should boost SNR over raw chatter-contaminated stream ({:.2})",
            res.same_pol.amp_snr_best,
            res.raw.amp_snr_best
        );
        assert!(
            res.coincidence.amp_snr_f2 > 6.0,
            "coincidence 2*f0 SNR should clearly exceed 6.0, got {:.2}",
            res.coincidence.amp_snr_f2
        );
        assert_eq!(res.same_pol.dominant_harmonic, 2);
    }

    #[test]
    fn harmonic_drive_null_on_unmodulated_poisson_and_flags_100hz_mains_overlap() {
        let geo = SensorGeometry {
            width: 16,
            height: 16,
        };
        let mut rng = Rng(12345);
        let mut events = Vec::new();
        let mut t = 0u64;
        while t < 2_000_000 {
            t += rng.exp_us(4_000.0).max(50);
            if t >= 2_000_000 {
                break;
            }
            let x = (rng.next_u64() % 16) as u16;
            let y = (rng.next_u64() % 16) as u16;
            let pol = (rng.next_u64() & 1) == 0;
            events.push(ev(t, x, y, pol));
        }

        let res = analyze_harmonic_drive(&events, geo, 100.0, 0, 2_000_000);
        assert!(
            res.mains_overlap_warning,
            "100 Hz drive should flag Australian 50/100 Hz mains overlap warning"
        );
        assert!(
            res.raw.amp_snr_best < 3.0,
            "unmodulated Poisson null should stay below SNR=3.0, got {:.2}",
            res.raw.amp_snr_best
        );
    }
}
