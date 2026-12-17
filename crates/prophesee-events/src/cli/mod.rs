mod commands;
mod coverage;

use std::{env, path::PathBuf, sync::atomic::AtomicBool};

use crate::cancellation::Cancellation;

pub(super) fn usage() -> &'static str {
    concat!(
        "Usage:\n  prophesee-events inspect INPUT.mcap\n",
        "  prophesee-events triggers INPUT.mcap\n",
        "  prophesee-events replay-index INPUT.mcap --output NEW_FILE.idx\n",
        "  prophesee-events derive-raw INPUT.evt3 --output NEW_FILE.mcap [--checkpoint-blocks N]\n",
        "  prophesee-events raw-seek INPUT.evt3 --checkpoint SIDECAR.pcapckp --from-block N [--resynchronise | --verify-full]\n",
        "  prophesee-events view INPUT.mcap --viewer-app Rerun.app [--start-us N --end-us N | --trigger-index N [--trigger-edge any|rising|falling] [--pre-ms N] [--post-ms N]] [--roi X0,Y0,X1,Y1 [--compare-roi X0,Y0,X1,Y1]] [--stride N] [--headless]\n",
        "  prophesee-events viewer-state INPUT.mcap --endpoint http://127.0.0.1:PORT [--seek-us N --play true|false]\n",
        "  prophesee-events observe INPUT.mcap --output NEW_FILE.rrd [--start-us N --end-us N | --trigger-index N [--trigger-edge any|rising|falling] [--pre-ms N] [--post-ms N]] [--roi X0,Y0,X1,Y1 [--compare-roi X0,Y0,X1,Y1]] [--stride N]\n",
        "  prophesee-events export INPUT.mcap --output NEW_DIRECTORY\n",
        "  prophesee-events analyze INPUT.mcap --output NEW_FILE.rrd [--window-us N] [--xy-slab-us N] [--signal-window-us N] [--signal-bin-us N] [--signal-grid COLUMNSxROWS] [--spatial-soft-budget-bytes N] [--visual-soft-budget-bytes N] [--no-xy-time]\n",
        "  prophesee-events analyze INPUT.mcap --viewer-app Rerun.app [--window-us N] [--xy-slab-us N] [--signal-window-us N] [--signal-bin-us N] [--signal-grid COLUMNSxROWS] [--spatial-soft-budget-bytes N] [--visual-soft-budget-bytes N] [--no-xy-time]\n\n",
        "view opens the original MCAP in an independent Rerun Viewer. The Viewer owns incremental import; Capture need not run. No intermediate recording is written. Overview retains one in 256 events per polarity across the source; stride 1 requests exact bounded interval inspection. Both spatial views share sensor_time in seconds and sensor_time_us as exact integers. viewer-state inspects the real control server and can seek the same source.\n",
        "observe writes the same production importer observation writer to a derived RRD for headless readback: exact event rows on the shared sensor_time and sensor_time_us timelines, a bounded selected interval or a whole-recording stride sample. Coverage, stride, capacity, empty trigger state and integrity are logged explicitly; exceeding capacity fails visibly instead of keeping a prefix. The original MCAP is never modified. view remains the app-selected viewer-owned route.\n",
        "export writes lossless events.npy and triggers.npy. analyze is a separate derived operation, not the file-opening route. Offline observe/analyze RRDs use private staging and are published without overwriting only after flush, close and sync. NPY exports remain marker-gated; reject them while INCOMPLETE.txt exists.\n",
        "analyze publishes a derived Signal layer using an explicit typed configuration. Defaults are 100000 µs window, 10000 µs bins and a 32x18 cell grid; --signal-window-us, --signal-bin-us and --signal-grid COLUMNSxROWS select other values within the bounded limits. The Rerun Signal tab and signals/info state the active window, bin and grid. observe remains the raw importer pass without the derived Signal layer.\n",
        "derive-raw is the strict offline path from a completed raw EVT3 evidence container to the derived event MCAP. It refuses incomplete or truncated containers, existing output paths and replay-source evidence, and it reproduces typed configuration-state and device-capabilities attachments byte-for-byte when the container carries them. --checkpoint-blocks selects the decoder checkpoint interval. Derivation also publishes NEW_FILE.mcap.pcapckp atomically without overwriting an existing sidecar; the sidecar is bound to the raw container SHA-256, byte length and session. The raw container is never modified.\n",
        "raw-seek resumes decoding at the newest PCAPCKP1 checkpoint at or before --from-block, using the checkpoint's exact EVT3 adapter state. It refuses a sidecar bound to another raw container, corrupt checkpoint records and incomplete raw evidence. --verify-full also decodes the same block range sequentially and fails unless the tail digest matches exactly. --resynchronise is the explicit recovery mode for a missed or partially written block: it reports the gap, suppresses the unlocked prefix until the decoder relocks, and records the suppressed event and trigger counts. The two verification modes are exclusive.\n",
        "All readers reject failed, malformed, duplicate or count-mismatched completion.pcapmsg attachments. Files without completion.pcapmsg are accepted as legacy_unknown: decoded records remain available, but acquisition completion is unknown.\n",
    )
}

pub fn run_cli() -> Result<(), String> {
    let flag = AtomicBool::new(false);
    run_cli_with_cancellation(&flag)
}

pub fn run_cli_with_cancellation(cancellation_flag: &AtomicBool) -> Result<(), String> {
    run_cli_anyhow(cancellation_flag).map_err(render_cli_error)
}

fn render_cli_error(error: anyhow::Error) -> String {
    format!("{error:#}")
}

fn run_cli_anyhow(cancellation_flag: &AtomicBool) -> anyhow::Result<()> {
    use anyhow::{Context, anyhow};

    let cancellation = Cancellation::from_flag(cancellation_flag);
    let mut args = env::args_os();
    let _program = args.next();
    let Some(command) = args.next() else {
        return Err(anyhow!(usage()));
    };
    if command == "--help" || command == "-h" || command == "help" {
        print!("{}", usage());
        return Ok(());
    }
    let Some(input) = args.next().map(PathBuf::from) else {
        return Err(anyhow!(usage()));
    };
    let result: Result<(), String> = match command.to_str() {
        Some("viewer-state") => commands::viewer_state(&input, &mut args),
        Some("replay-index") => commands::replay_index(&input, &mut args),
        Some("derive-raw") => commands::derive_raw(&input, &mut args),
        Some("raw-seek") => commands::raw_seek(&input, &mut args),
        Some("inspect") => {
            if args.next().is_some() {
                Err(usage().to_owned())
            } else {
                commands::inspect(&input)
            }
        }
        Some("triggers") => {
            if args.next().is_some() {
                Err(usage().to_owned())
            } else {
                commands::list_triggers(&input)
            }
        }
        Some("export") => {
            if let Some(option) = args.next() {
                if option != "--output" {
                    Err("export requires --output NEW_DIRECTORY".into())
                } else if let Some(destination) = args.next().map(PathBuf::from) {
                    if args.next().is_some() {
                        Err(usage().to_owned())
                    } else {
                        commands::export(&input, &destination, cancellation)
                    }
                } else {
                    Err("export requires an output directory".into())
                }
            } else {
                Err(usage().to_owned())
            }
        }
        Some("view") => commands::view(&input, &mut args, cancellation),
        Some("observe") => commands::observe(&input, &mut args, cancellation),
        Some("analyze") => commands::analyze(&input, &mut args, cancellation),
        _ => Err(usage().to_owned()),
    };
    result
        .map_err(anyhow::Error::msg)
        .with_context(|| format!("prophesee-events {} failed", command.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    #[test]
    fn cli_boundary_preserves_context_chain_and_leaf_cause() {
        let error = anyhow::Error::msg("leaf CLI cause").context("outer command context");
        let rendered = super::render_cli_error(error);
        assert!(rendered.contains("outer command context"), "{rendered}");
        assert!(rendered.contains("leaf CLI cause"), "{rendered}");
    }

    #[test]
    fn cli_boundary_keeps_uncontextualized_messages_stable() {
        assert_eq!(
            super::render_cli_error(anyhow::anyhow!("usage text")),
            "usage text"
        );
    }
}
