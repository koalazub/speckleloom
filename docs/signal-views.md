# Derived polarity signal views

The Signal tab adds a descriptive, event-derived layer to the Rerun viewer. It answers two narrow questions for a trailing sensor-time window:

- How much ON/OFF polarity asymmetry is present?
- In which direction is that asymmetry oriented?

It does not estimate force, calibrated displacement, shear direction or a validated tactile response. The primary MCAP remains the authoritative analysis record; raw EVT3 remains the authoritative acquisition evidence.

## Configuration

The trailing window, bin width and cell grid are explicit typed configuration, not an implicit production constant. The defaults are visible in one place and are also the values the packaged app and `analyze` use when no override is requested:

| Parameter | Default |
|---|---|
| Window | 100,000 µs trailing sensor time |
| Bins | 10 × 10,000 µs |
| Grid | 32 × 18 cells |
| Cell footprint at 1280 × 720 | 40 × 40 sensor pixels |
| Rendered map | 128 × 72 RGB (4 × cell resolution) |
| Minimum window events | 64 |
| Minimum polarity events | 16 per polarity |
| Minimum cell events | 16 |

The window must be a whole number of positive-microsecond bins and contain between one and 1,024 bins. The grid must be nonempty and at most 16,384 cells. A configuration whose retained bins would exceed 16 MiB is rejected before allocation. These limits keep the layer bounded independently of the recording length.

`analyze` exposes the configuration as `--signal-window-us`, `--signal-bin-us` and `--signal-grid COLUMNSxROWS`. Live native Rerun passes the same `SignalConfig` to `NativeRerun::start_with_wake`; the capture app uses the named `LIVE_SIGNAL_CONFIG` value rather than an environment variable or hidden fallback. Changing the values is an explicit request through those interfaces.

`signals/info` and the Signal tab title state the active window, bin and grid. `signals/status` repeats the active values for every published or incomplete window. The raw `observe` importer pass does not publish the derived Signal layer.

A window is published with direction and balance only when every configured bin was observed. The initial one-window warmup is omitted. After the first complete window, a window crossing a stream gap is marked incomplete and publishes no direction or balance. The map, centroids and dipole are cleared for those windows rather than carrying the previous value forward.

## Definitions

For each cell and for the whole window:

```text
balance = (N_on - N_off) / (N_on + N_off)
centroid = (1 / N) * sum(position)
dipole = centroid_on - centroid_off
angle = atan2(dipole_y, dipole_x)
```

The angle is in image coordinates: +x right, +y down. It is a direction in sensor pixels, not a physical orientation.

The event-cloud shape uses the second spatial moments of all events in the window:

```text
Cov = [[Var_x, Cov_xy], [Cov_xy, Var_y]]
axis = 0.5 * atan2(2 * Cov_xy, Var_x - Var_y)
anisotropy = (lambda_1 - lambda_2) / (lambda_1 + lambda_2)
```

The axis is the major axis of the event distribution. It is left unavailable below 0.05 anisotropy, where a major axis is not meaningful. The anisotropy is 0 for an isotropic cloud and approaches 1 for a long, narrow cloud. Neither is a motion estimate.

The balance map combines activity and polarity:

- brightness comes from `log1p(cell_events)` relative to the busiest cell;
- magenta means ON-dominant;
- cyan means OFF-dominant;
- black means fewer than the minimum cell events, or no activity.

## Polarity-gradient field

The gradient field smooths the cell balances with a 3 × 3 Gaussian kernel weighted by each cell's event count. Cells below the minimum count are excluded from the smoothing rather than treated as zero. Central differences of the smoothed map give a local gradient:

```text
g = (db/dx, db/dy)
```

The arrows point toward increasing balance — from OFF-dominant toward ON-dominant. The arrow length is scaled from the gradient magnitude and capped for readability. A 2-cell stride keeps the overlay uncluttered. The area-weighted mean gradient is also logged.

For a left/right split the arrows point across the transition. For a centered ring they point radially around the ring, and the whole-field mean cancels. A cancelled mean with a nonempty local field is therefore a radial signature, not a failure.

The gradient is a direction in the **polarity balance field**. It is not a motion vector.

## Rerun entities

| Entity | Type | Meaning |
|---|---|---|
| `signals/field/balance` | Image | Configured polarity-balance grid, rendered at 4 × cell resolution |
| `signals/field/on_centroid` | Points2D | ON centroid in rendered balance-map coordinates |
| `signals/field/off_centroid` | Points2D | OFF centroid in rendered balance-map coordinates |
| `signals/field/dipole` | Arrows2D | OFF centroid to ON centroid in rendered balance-map coordinates |
| `signals/field/gradient` | Arrows2D | Local direction of increasing polarity balance in rendered balance-map coordinates |
| `signals/dipole/arrow` | Arrows2D | ON-minus-OFF dipole in sensor pixels |
| `signals/dipole/axes`, `signals/dipole/labels` | LineStrips2D, Points2D | Static sensor-pixel compass |
| `signals/temporal/balance` | Scalar | Window polarity balance |
| `signals/temporal/dipole_x_px`, `dipole_y_px` | Scalars | Dipole components in sensor pixels |
| `signals/temporal/dipole_magnitude_px` | Scalar | Dipole length in sensor pixels |
| `signals/temporal/dipole_angle_deg` | Scalar | Dipole angle in image coordinates |
| `signals/temporal/centroid_x_px`, `centroid_y_px` | Scalars | All-event centroid |
| `signals/temporal/on_centroid_x_px`, `on_centroid_y_px` | Scalars | ON centroid |
| `signals/temporal/off_centroid_x_px`, `off_centroid_y_px` | Scalars | OFF centroid |
| `signals/temporal/gradient_mean_x`, `gradient_mean_y` | Scalars | Area-weighted mean polarity gradient |
| `signals/temporal/gradient_mean_magnitude`, `gradient_mean_angle_deg` | Scalars | Mean gradient magnitude and direction |
| `signals/temporal/axis_deg`, `anisotropy` | Scalars | Event-cloud major axis and anisotropy |
| `signals/temporal/spread_x_px`, `spread_y_px` | Scalars | Event-cloud standard deviations |
| `signals/temporal/coverage_complete`, `observed_bins` | Scalars | Window completeness |
| `signals/status` | TextLog | Per-window values and interpretation boundary |
| `signals/info` | TextLog | Static definition of the layer |

## Rerun layout

The Signal tab contains:

1. the polarity balance map beside the sensor-pixel dipole compass;
2. dipole magnitude/angle, polarity balance and event-cloud shape plots;
3. a coverage plot;
4. the signal status text.

The tab title and `signals/info` state the active window, bin and grid, so a non-default configuration is visible in the viewer itself.

Recorded analysis (`analyze`) and live capture (`native_rerun`) use the same entity paths and definitions. The raw importer pass (`observe`) does not publish this derived layer.

## Running

Recorded file to a derived RRD with the default configuration:

```sh
just analyze "INPUT.mcap" "OUTPUT.rrd"
```

Recorded file with an explicit configuration through the packaged CLI:

```sh
"result/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-events" analyze \
  "INPUT.mcap" --output "OUTPUT.rrd" \
  --signal-window-us 200000 --signal-bin-us 20000 --signal-grid 16x9
```

Recorded file through the packaged viewer:

```sh
just rerun-view "INPUT.mcap"
```

Live capture uses the Signal tab in the Rerun viewer launched by the app. The Signal tab is independent of recording start/stop and states the active configuration.

## Exploratory observations

Two existing recordings were used only as descriptive checks:

- `shear_2.mcap` at the displayed frame around 3.9 s showed a clear cyan-left / magenta-right balance pattern with a lateral ON-minus-OFF dipole of about 153 sensor pixels at 9.8° and a right-pointing compass arrow. The gradient arrows cross the transition from cyan toward magenta.
- `pressure_and_shear_top_bottom.mcap` at the displayed frame around 1.5 s showed a magenta interior with a cyan rim and a global dipole below 1 sensor pixel, which is a radial polarity pattern rather than a lateral split. The local gradient arrows circle the ring while the whole-field mean remains small.

These observations do not establish what loading produced either recording. The filenames and available metadata were not independently verified as ground truth; the bench metadata marks these files as `research_trial=false` with unknown contact force and contact timing. The patterns are hypotheses to test with the instrumented apparatus, not research conclusions.

## Limits

- The layer uses first and second spatial moments only. It does not implement correlation, block matching, optical flow, tracking, DMD/SVD, classification or learned models.
- A motion-vector layer is not enabled. Contrast maximization recovered synthetic translation exactly but produced flat, incoherent confidence on the current recordings.
- Polarity balance depends on illumination gradients, static speckle texture, sensor biases, contrast thresholds, preload and contact geometry. A left/right split alone does not prove shear; a radial ring alone does not prove pressure.
- A window with too few events is unavailable, not zero. A partial window is unavailable, not the last complete value.
- Invalid window, bin or grid settings are rejected before analysis begins; the layer does not silently fall back to the default configuration.
- The compass arrow can be large relative to the sensor because the dipole is measured in sensor pixels. Compare magnitude only within the same geometry and settings.
- Derived `.rrd` files are not substitutes for the primary MCAP. Re-run the analysis from the MCAP when definitions change.
