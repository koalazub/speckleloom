use std::{
    ffi::OsString,
    fs::File,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};

use crate::analysis;
use crate::cancellation::Cancellation;
use crate::child_progress;
use crate::export::{NpyOutput, OutputDirectory, create_new_file, metadata_json};
use crate::files::{file_identity, verify_input_unchanged, verify_recording_completion_markers};
use crate::importer;
use crate::mcap::{SensorRecord, report_progress, scan_mcap, scan_mcap_with_progress};
use crate::raw_evt3;

pub(super) fn viewer_state(
    input: &Path,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<(), String> {
    let mut endpoint = None;
    let mut seek = None;
    let mut playing = false;
    while let Some(option) = args.next() {
        let value = args
            .next()
            .and_then(|value| value.into_string().ok())
            .ok_or_else(|| format!("{} requires a value", option.to_string_lossy()))?;
        match option.to_str() {
            Some("--endpoint") => endpoint = Some(value),
            Some("--seek-us") => {
                seek = Some(
                    value
                        .parse::<u64>()
                        .map_err(|error| format!("Invalid sensor cursor: {error}"))?,
                )
            }
            Some("--play") => {
                playing = value
                    .parse::<bool>()
                    .map_err(|error| format!("Invalid playback state: {error}"))?
            }
            _ => {
                return Err(format!(
                    "Unknown viewer-state option: {}",
                    option.to_string_lossy()
                ));
            }
        }
    }
    let mut viewer = crate::viewer_control::ViewerConnection::connect(
        &endpoint
            .ok_or_else(|| "viewer-state requires --endpoint http://127.0.0.1:PORT".to_owned())?,
    )
    .map_err(|error| error.to_string())?;
    if let Some(sensor_time_us) = seek {
        viewer
            .seek_source_when_ready(
                input,
                crate::viewer_control::PlaybackCursor {
                    sensor_time_us,
                    playing,
                },
            )
            .map_err(|error| error.to_string())?;
        println!("Acknowledged sensor_time_us={sensor_time_us} playing={playing}");
    }
    println!("{:?}", viewer.state().map_err(|error| error.to_string())?);
    Ok(())
}

pub(super) fn replay_index(
    input: &Path,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<(), String> {
    let Some(option) = args.next() else {
        return Err(usage_error());
    };
    if option != "--output" {
        return Err("replay-index requires --output NEW_FILE".into());
    }
    let Some(output) = args.next().map(PathBuf::from) else {
        return Err("replay-index requires --output NEW_FILE".into());
    };
    if args.next().is_some() {
        return Err(usage_error());
    }
    let report = crate::replay_index::build_replay_index(input, &output)
        .map_err(|error| error.to_string())?;
    println!(
        "Replay index complete: {} chunks, {} sensor entries, {} events, {} triggers, {}..{} us, crc_verified={}, workers={}, total_ms={:.3}",
        report.chunk_count,
        report.entry_count,
        report.event_count,
        report.trigger_count,
        report.sensor_start_us,
        report.sensor_end_us,
        report.crc_verified,
        report.workers,
        report.total.as_secs_f64() * 1_000.0
    );
    Ok(())
}

pub(super) fn derive_raw(
    input: &Path,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<(), String> {
    let mut output = None;
    let mut checkpoint_blocks = None;
    while let Some(option) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("{} requires a value", option.to_string_lossy()))?;
        match option.to_str() {
            Some("--output") if output.is_none() => output = Some(PathBuf::from(value)),
            Some("--checkpoint-blocks") if checkpoint_blocks.is_none() => {
                let text = value
                    .to_str()
                    .ok_or_else(|| "--checkpoint-blocks requires a positive integer".to_string())?;
                let parsed = text.parse::<u32>().map_err(|error| {
                    format!("invalid --checkpoint-blocks value {text:?}: {error}")
                })?;
                if parsed == 0 {
                    return Err("--checkpoint-blocks must be positive".into());
                }
                checkpoint_blocks = Some(parsed);
            }
            Some("--output") | Some("--checkpoint-blocks") => {
                return Err(format!(
                    "{} may be given only once",
                    option.to_string_lossy()
                ));
            }
            _ => {
                return Err(format!(
                    "Unknown derive-raw option: {}",
                    option.to_string_lossy()
                ));
            }
        }
    }
    let output = output.ok_or_else(|| "derive-raw requires --output NEW_FILE.mcap".to_string())?;
    let options = raw_evt3::DerivationOptions {
        checkpoint_interval_blocks: checkpoint_blocks
            .unwrap_or(raw_evt3::DEFAULT_CHECKPOINT_INTERVAL_BLOCKS),
    };
    let report = raw_evt3::derive_raw_evt3_container(input, &output, &options)
        .map_err(|error| error.to_string())?;
    print_raw_derivation_report(&report);
    Ok(())
}

pub(super) fn raw_seek(
    input: &Path,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<(), String> {
    let mut checkpoint = None;
    let mut from_block = None;
    let mut resynchronise = false;
    let mut verify_full = false;
    while let Some(option) = args.next() {
        match option.to_str() {
            Some("--resynchronise") if !resynchronise => {
                resynchronise = true;
                continue;
            }
            Some("--resynchronise") => {
                return Err("--resynchronise may be given only once".into());
            }
            Some("--verify-full") if !verify_full => {
                verify_full = true;
                continue;
            }
            Some("--verify-full") => {
                return Err("--verify-full may be given only once".into());
            }
            _ => {}
        }
        let value = args
            .next()
            .ok_or_else(|| format!("{} requires a value", option.to_string_lossy()))?;
        match option.to_str() {
            Some("--checkpoint") if checkpoint.is_none() => {
                checkpoint = Some(PathBuf::from(value));
            }
            Some("--from-block") if from_block.is_none() => {
                let text = value
                    .to_str()
                    .ok_or_else(|| "--from-block requires a nonnegative integer".to_string())?;
                from_block =
                    Some(text.parse::<u64>().map_err(|error| {
                        format!("invalid --from-block value {text:?}: {error}")
                    })?);
            }
            Some("--checkpoint") | Some("--from-block") => {
                return Err(format!(
                    "{} may be given only once",
                    option.to_string_lossy()
                ));
            }
            _ => {
                return Err(format!(
                    "Unknown raw-seek option: {}",
                    option.to_string_lossy()
                ));
            }
        }
    }
    if resynchronise && verify_full {
        return Err(
            "--resynchronise and --verify-full are mutually exclusive; resynchronisation suppresses an unlocked prefix"
                .into(),
        );
    }
    let checkpoint_path =
        checkpoint.ok_or_else(|| "raw-seek requires --checkpoint SIDECAR.pcapckp".to_string())?;
    let from_block = from_block.ok_or_else(|| "raw-seek requires --from-block N".to_string())?;
    let recording = raw_evt3::RawEvt3Recording::read(input).map_err(|error| error.to_string())?;
    let index =
        raw_evt3::read_checkpoint_sidecar(&checkpoint_path).map_err(|error| error.to_string())?;
    let report =
        raw_evt3::seek_raw_evt3_tail(&recording, &index, from_block, resynchronise, |_| {})
            .map_err(|error| error.to_string())?;
    if verify_full {
        let sequential =
            raw_evt3::sequential_tail_digest(&recording, report.checkpoint_next_block_sequence)
                .map_err(|error| error.to_string())?;
        if sequential != report.digest_sha256 {
            return Err(format!(
                "checkpoint tail digest {} disagrees with the sequential tail digest {}",
                report.digest_sha256, sequential
            ));
        }
    }
    print_raw_seek_report(input, &checkpoint_path, &index, &report, verify_full);
    Ok(())
}

pub(super) fn inspect(input: &Path) -> Result<(), String> {
    verify_recording_completion_markers(input)?;
    let mut file = File::open(input)
        .map_err(|error| format!("cannot open MCAP input {}: {error}", input.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input: {error}"))?;
    if !metadata.is_file() {
        return Err("MCAP input must be a regular file".into());
    }
    let identity = file_identity(&metadata);
    let scan = scan_mcap(&mut file, |_| Ok(()))?;
    verify_input_unchanged(input, &file, &identity)?;
    print!("{}", metadata_json(&scan.stats, &scan.source_sha256)?);
    Ok(())
}

pub(super) fn list_triggers(input: &Path) -> Result<(), String> {
    let inventory = importer::list_triggers(input)?;
    let geometry = inventory.geometry_px.map_or_else(
        || "unknown".to_owned(),
        |(width, height)| format!("{width}x{height}"),
    );
    println!(
        "Recorded /triggers inventory for {} (geometry={}, origin_us={:?}, total_triggers={}, recording_completion.status={}; recorded trigger edges only, not calibrated contact onset):",
        input.display(),
        geometry,
        inventory.origin_us,
        inventory.triggers.len(),
        inventory.recording_completion_status
    );
    let origin = inventory.origin_us.unwrap_or(0);
    for (index, trigger) in inventory.triggers.iter().enumerate() {
        let rel_ms = (i128::from(trigger.t_us) - i128::from(origin)) as f64 / 1_000.0;
        let edge = if trigger.rising { "rising" } else { "falling" };
        println!(
            "  [{index}] sensor_time_us={} delta_ms={rel_ms:.3} id={} edge={edge}",
            trigger.t_us, trigger.id
        );
    }
    Ok(())
}

pub(super) fn export(
    input: &Path,
    destination: &Path,
    cancellation: Cancellation<'_>,
) -> Result<(), String> {
    verify_recording_completion_markers(input)?;
    let mut output = OutputDirectory::reserve(destination)?;
    let mut file = File::open(input)
        .map_err(|error| format!("cannot open MCAP input {}: {error}", input.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input: {error}"))?;
    if !metadata.is_file() {
        return Err("MCAP input must be a regular file".into());
    }
    let identity = file_identity(&metadata);
    let first_pass = scan_mcap_with_progress(&mut file, &mut |_| Ok(()), "validate", cancellation)?;
    verify_input_unchanged(input, &file, &identity)?;
    let mut arrays = NpyOutput::create(&output.path, &first_pass.stats)?;
    eprintln!(
        "writing bounded NPY arrays inside {}",
        output.path.display()
    );
    io::stderr()
        .flush()
        .map_err(|error| format!("cannot flush export progress: {error}"))?;
    let second_pass = scan_mcap_with_progress(
        &mut file,
        &mut |record| match record {
            SensorRecord::Event(event) => arrays.write_event(event),
            SensorRecord::Trigger(trigger) => arrays.write_trigger(trigger),
        },
        "export",
        cancellation,
    )?;
    cancellation.check()?;
    verify_input_unchanged(input, &file, &identity)?;
    if second_pass != first_pass {
        return Err("MCAP contents or source bytes changed between export passes".into());
    }
    arrays.finish()?;
    cancellation.check()?;
    let metadata_path = output.path.join("metadata.json");
    let mut metadata_file = BufWriter::new(create_new_file(&metadata_path)?);
    let metadata = metadata_json(&first_pass.stats, &first_pass.source_sha256)?;
    metadata_file
        .write_all(metadata.as_bytes())
        .map_err(|error| format!("cannot write metadata.json: {error}"))?;
    metadata_file
        .flush()
        .map_err(|error| format!("cannot flush metadata.json: {error}"))?;
    metadata_file
        .get_ref()
        .sync_all()
        .map_err(|error| format!("cannot sync metadata.json: {error}"))?;
    drop(metadata_file);
    cancellation.check()?;
    report_progress("finalize", 0, 0);
    verify_input_unchanged(input, &file, &identity)?;
    output.commit()?;
    println!(
        "Export complete: {} ({} events, {} triggers; sensor timestamps in microseconds). {}",
        destination.display(),
        first_pass.stats.events.count,
        first_pass.stats.triggers.count,
        first_pass.stats.recording_completion.description()
    );
    Ok(())
}

pub(super) fn view(
    input: &Path,
    args: &mut impl Iterator<Item = OsString>,
    cancellation: Cancellation<'_>,
) -> Result<(), String> {
    use super::coverage::{is_coverage_option, parse_coverage_option, resolve_coverage_cli};
    let mut viewer = None;
    let mut headless = false;
    let mut options = Vec::new();
    while let Some(option) = args.next() {
        if option == "--headless" {
            headless = true;
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| format!("{} requires a value", option.to_string_lossy()))?;
        match option.to_str() {
            Some("--viewer-app") => viewer = Some(PathBuf::from(value)),
            Some(flag) if is_coverage_option(flag) => {
                if let Some(parsed) = parse_coverage_option(flag, &value)? {
                    options.push(parsed);
                }
            }
            _ => return Err(format!("Unknown view option: {}", option.to_string_lossy())),
        }
    }
    let application = viewer.ok_or_else(|| "view requires --viewer-app Rerun.app".to_owned())?;
    let coverage = resolve_coverage_cli(input, &options)?;
    let coverage = importer::capacity_safe_overview(input, coverage);
    let executable = std::env::current_exe()
        .map_err(|error| format!("Cannot locate packaged importer: {error}"))?;
    let importer = executable.with_file_name("rerun-importer-prophesee");
    let port = importer::open_viewer(
        input,
        &application,
        &importer,
        coverage,
        headless,
        cancellation,
    )?;
    println!("{}{port}", child_progress::SOURCE_VIEWER_PREFIX);
    println!(
        "Rerun acknowledged sensor-time rows for the original MCAP at display start {} µs and stride {}. No event data passes through Capture; loading and integrity remain viewer-owned.",
        coverage.start_us, coverage.stride
    );
    Ok(())
}

pub(super) fn observe(
    input: &Path,
    args: &mut impl Iterator<Item = OsString>,
    cancellation: Cancellation<'_>,
) -> Result<(), String> {
    use super::coverage::{
        format_coverage_roi_note, is_coverage_option, parse_coverage_option, resolve_coverage_cli,
    };
    let mut output = None;
    let mut options = Vec::new();
    while let Some(option) = args.next() {
        match option.to_str() {
            Some("--output") if output.is_none() => {
                output = Some(PathBuf::from(
                    args.next()
                        .ok_or("observe --output requires a new RRD file path")?,
                ));
            }
            Some(flag) if is_coverage_option(flag) => {
                let value = args
                    .next()
                    .ok_or_else(|| format!("{flag} requires a value"))?;
                if let Some(parsed) = parse_coverage_option(flag, &value)? {
                    options.push(parsed);
                }
            }
            _ => {
                return Err(format!(
                    "Unknown or repeated observe option: {}",
                    option.to_string_lossy()
                ));
            }
        }
    }
    let output = output.ok_or("observe requires --output NEW_FILE.rrd")?;
    let coverage = resolve_coverage_cli(input, &options)?;
    let summary = importer::run_to_rrd_with_cancellation(input, &output, coverage, cancellation)?;
    println!(
        "Observation complete: {} displayed of {} events, {} displayed of {} triggers; stride {}, interval [{}, {}) sensor microseconds{}. The original MCAP is unchanged. recording_completion.status={}",
        summary.events_displayed,
        summary.events_seen,
        summary.triggers_displayed,
        summary.triggers_seen,
        coverage.stride,
        coverage.start_us,
        coverage.end_us_exclusive,
        format_coverage_roi_note(coverage),
        summary.recording_completion_status
    );
    Ok(())
}

pub(super) fn analyze(
    input: &Path,
    args: &mut impl Iterator<Item = OsString>,
    cancellation: Cancellation<'_>,
) -> Result<(), String> {
    let mut output = None;
    let mut viewer_app = None;
    let mut config = analysis::AnalysisConfig::default();
    while let Some(option) = args.next() {
        match option.to_str() {
            Some("--output") => {
                output = args.next().map(PathBuf::from);
                if output.is_none() {
                    return Err("analyze requires an output RRD path".into());
                }
            }
            Some("--viewer-app") => {
                viewer_app = args.next().map(PathBuf::from);
                if viewer_app.is_none() {
                    return Err("--viewer-app requires a packaged Rerun.app path".into());
                }
            }
            Some("--window-us") => {
                let value = args
                    .next()
                    .and_then(|value| value.to_str().map(str::to_owned))
                    .ok_or_else(|| "--window-us requires an unsigned integer".to_string())?;
                let parsed = value
                    .parse::<u64>()
                    .map_err(|error| format!("invalid --window-us value: {error}"))?;
                config.set_window_us(parsed);
            }
            Some("--signal-window-us") => {
                let value = args
                    .next()
                    .and_then(|value| value.to_str().map(str::to_owned))
                    .ok_or_else(|| "--signal-window-us requires an unsigned integer".to_string())?;
                let parsed = value
                    .parse::<u64>()
                    .map_err(|error| format!("invalid --signal-window-us value: {error}"))?;
                config.set_signal_window_us(parsed);
            }
            Some("--signal-bin-us") => {
                let value = args
                    .next()
                    .and_then(|value| value.to_str().map(str::to_owned))
                    .ok_or_else(|| "--signal-bin-us requires an unsigned integer".to_string())?;
                let parsed = value
                    .parse::<u64>()
                    .map_err(|error| format!("invalid --signal-bin-us value: {error}"))?;
                config.set_signal_bin_us(parsed);
            }
            Some("--signal-grid") => {
                let value = args
                    .next()
                    .and_then(|value| value.to_str().map(str::to_owned))
                    .ok_or_else(|| "--signal-grid requires COLUMNSxROWS".to_string())?;
                let (columns, rows) = value
                    .split_once('x')
                    .ok_or_else(|| "--signal-grid requires COLUMNSxROWS".to_string())?;
                let columns = columns
                    .parse::<usize>()
                    .map_err(|error| format!("invalid --signal-grid COLUMNS value: {error}"))?;
                let rows = rows
                    .parse::<usize>()
                    .map_err(|error| format!("invalid --signal-grid ROWS value: {error}"))?;
                config.set_signal_grid(columns, rows);
            }
            Some("--xy-slab-us") => {
                let value = args
                    .next()
                    .and_then(|value| value.to_str().map(str::to_owned))
                    .ok_or_else(|| "--xy-slab-us requires an unsigned integer".to_string())?;
                let parsed = value
                    .parse::<u64>()
                    .map_err(|error| format!("invalid --xy-slab-us value: {error}"))?;
                config.set_xy_slab_us(parsed);
            }
            Some("--spatial-soft-budget-bytes") => {
                let value = args
                    .next()
                    .and_then(|value| value.to_str().map(str::to_owned))
                    .ok_or_else(|| {
                        "--spatial-soft-budget-bytes requires an unsigned integer".to_string()
                    })?;
                let parsed = value.parse::<u64>().map_err(|error| {
                    format!("invalid --spatial-soft-budget-bytes value: {error}")
                })?;
                config.set_spatial_soft_budget_bytes(parsed);
            }
            Some("--visual-soft-budget-bytes") => {
                let value = args
                    .next()
                    .and_then(|value| value.to_str().map(str::to_owned))
                    .ok_or_else(|| {
                        "--visual-soft-budget-bytes requires an unsigned integer".to_string()
                    })?;
                let parsed = value.parse::<u64>().map_err(|error| {
                    format!("invalid --visual-soft-budget-bytes value: {error}")
                })?;
                config.set_visual_soft_budget_bytes(parsed);
            }
            Some("--no-xy-time") => config.set_xy_time_enabled(false),
            _ => return Err(usage_error()),
        }
    }
    match (viewer_app, output) {
        (Some(viewer_app), None) => {
            analysis::run_live_with_cancellation(input, &viewer_app, config, cancellation)
                .map(|_| ())
        }
        (Some(_), Some(_)) => {
            Err("live analysis streams to the Rerun viewer and does not accept --output".into())
        }
        (None, Some(output)) => {
            analysis::run_with_cancellation(input, &output, config, cancellation).map(|_| ())
        }
        (None, None) => Err("offline analyze requires --output NEW_FILE.rrd".into()),
    }
}

fn print_raw_derivation_report(report: &raw_evt3::RawDerivationReport) {
    println!("Raw EVT3 derivation complete: {}", report.output.display());
    println!(
        "  container: {} version={} bytes={} sha256={}",
        report.container_name,
        report.container_version,
        report.container_bytes,
        report.container_sha256
    );
    println!(
        "  session: {} created_unix_ns={} completed_unix_ns={} capture_elapsed_seconds={:.6}",
        report.session_id,
        report.created_unix_ns,
        report.completed_unix_ns,
        report.capture_elapsed_seconds
    );
    println!(
        "  source: kind={} model={} name={:?} serial={:?}",
        report.source_kind, report.source_model, report.source_name, report.source_serial
    );
    println!(
        "  evidence: blocks={} evt3_payload_bytes={} completion_payload_crc32={:08x} manifest_entries={}",
        report.block_count,
        report.evt3_payload_bytes,
        report.completion_payload_crc32,
        report.manifest_entry_count
    );
    println!(
        "  decoded: events={} triggers={} first_event_us={:?} last_event_us={:?} first_trigger_us={:?} last_trigger_us={:?}",
        report.event_count,
        report.trigger_count,
        report.first_event_us,
        report.last_event_us,
        report.first_trigger_us,
        report.last_trigger_us
    );
    println!(
        "  receipts: first_unix_ns={:?} last_unix_ns={:?} clock_contract={} clock_anchors={} piezo_samples={} lvdt_samples={}",
        report.first_receipt_unix_ns,
        report.last_receipt_unix_ns,
        report.host_clock_contract,
        report.clock_anchor_count,
        report.piezo_sample_count,
        report.lvdt_sample_count
    );
    println!(
        "  checkpoints: count={} interval_blocks={} resynchronisations={} suppressed_events={} suppressed_triggers={}",
        report.checkpoint_index.len(),
        report.checkpoint_index.interval_blocks(),
        report.resynchronisations,
        report.suppressed_events,
        report.suppressed_triggers
    );
    println!(
        "  checkpoint_sidecar: {} bytes={}",
        report.checkpoint_sidecar.display(),
        report.checkpoint_sidecar_bytes
    );
    println!(
        "  attachments: present={} reproduced={:?} unavailable={:?}",
        report.attachment_count, report.reproduced_attachments, report.unavailable_attachments
    );
    println!("  output_bytes={}", report.output_bytes);
}

fn print_raw_seek_report(
    input: &Path,
    checkpoint_path: &Path,
    index: &raw_evt3::CheckpointIndex,
    report: &raw_evt3::TailSeekReport,
    verified: bool,
) {
    println!("Raw EVT3 seek complete: {}", input.display());
    println!("  sidecar: {}", checkpoint_path.display());
    println!(
        "  checkpoint: block={} offset={} sensor_time_us={} overflows={} locked={} resynchronising={}",
        report.checkpoint_next_block_sequence,
        report.checkpoint_next_block_offset,
        report.checkpoint_sensor_time_us,
        report.checkpoint_overflows,
        report.checkpoint_locked,
        report.checkpoint_resynchronising
    );
    println!(
        "  sidecar_index: entries={} interval_blocks={} container_bytes={}",
        index.len(),
        index.interval_blocks(),
        index.binding().map_or(0, |binding| binding.container_bytes)
    );
    println!(
        "  tail: blocks={} events={} triggers={} first_block={:?} last_block={:?}",
        report.decoded_blocks,
        report.event_count,
        report.trigger_count,
        report.first_block_sequence,
        report.last_block_sequence
    );
    println!(
        "  events: first_us={:?} last_us={:?}",
        report.first_event_us, report.last_event_us
    );
    println!(
        "  triggers: first_us={:?} last_us={:?}",
        report.first_trigger_us, report.last_trigger_us
    );
    println!(
        "  recovery: resynchronisations={} suppressed_events={} suppressed_triggers={} discontinuities={:?}",
        report.resynchronisations,
        report.suppressed_events,
        report.suppressed_triggers,
        report
            .discontinuities
            .iter()
            .map(|discontinuity| (
                discontinuity.expected_sequence,
                discontinuity.found_sequence
            ))
            .collect::<Vec<_>>()
    );
    println!(
        "  sensor_clock_us={} digest_sha256={}",
        report.sensor_clock_us, report.digest_sha256
    );
    println!("  verification: sequential_tail_exact={verified}");
}

fn usage_error() -> String {
    super::usage().into()
}
