use super::*;
use anyhow::Context;
use prophesee_events::provenance::{CompletionClassification, inspect as inspect_provenance};
use rerun::{Points2D, TextLog, log::LogMsg};
use std::{os::unix::fs::symlink, sync::atomic::AtomicBool};

fn aliases(root: &Path, source: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let alias = root.join("alias.mcap");
    symlink(source, &alias).context("create source alias symlink")?;
    let chain = root.join("chained.mcap");
    symlink("alias.mcap", &chain).context("create chained alias symlink")?;
    let directory = root.join("directory-alias");
    let source_parent = source.parent().context("source parent directory")?;
    symlink(source_parent, &directory).context("create directory alias symlink")?;
    let source_name = source.file_name().context("source file name")?;
    let leaf = source_parent.join("leaf.mcap");
    symlink(source_name, &leaf).context("create leaf symlink")?;
    Ok(vec![
        alias,
        chain,
        directory.join(source_name),
        directory.join("leaf.mcap"),
    ])
}

fn add_marker(source: &Path, suffix: &str, dangling: bool) -> anyhow::Result<PathBuf> {
    let mut name = source.as_os_str().to_owned();
    name.push(suffix);
    let marker = PathBuf::from(name);
    if dangling {
        symlink("missing-marker-target", &marker)
            .context("create dangling completion marker symlink")?;
    } else {
        fs::write(&marker, b"synthetic unconfirmed finalization")
            .context("write synthetic completion marker")?;
    }
    Ok(marker)
}

#[test]
fn completion_alias_markers_veto_inspect_provenance_export_and_observe()
-> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("completion-aliases")?;
    let real = scratch.path().join("real");
    fs::create_dir(&real).context("create real alias target directory")?;
    let source = real.join("source.mcap");
    let (events, triggers) = completion_records();
    record_native(&source, events, triggers)?;
    let original = fs::read(&source).context("read alias source fixture")?;
    for alias in aliases(scratch.path(), &source)? {
        for marked in [&alias, &source] {
            for suffix in [".incomplete", ".incomplete.recovery"] {
                for dangling in [false, true] {
                    let marker = add_marker(marked, suffix, dangling)?;
                    let inspected = inspect(&alias)?;
                    assert!(
                        assert_failure(&inspected, "alias inspect")
                            .contains("incomplete or finalization is unconfirmed")
                    );
                    assert!(inspected.stdout.is_empty());
                    let error = expect_err(
                        inspect_provenance(&alias, &AtomicBool::new(false)),
                        "incomplete marker must veto alias provenance",
                    )?;
                    assert!(
                        error
                            .to_string()
                            .contains("incomplete or finalization is unconfirmed"),
                        "{error}"
                    );
                    for command in ["export", "observe"] {
                        let output = scratch.path().join(format!("rejected-{command}"));
                        let result = run_cli(&[
                            command.as_ref(),
                            alias.as_os_str(),
                            "--output".as_ref(),
                            output.as_os_str(),
                        ])?;
                        assert!(
                            assert_failure(&result, command)
                                .contains("incomplete or finalization is unconfirmed")
                        );
                        assert!(result.stdout.is_empty());
                        assert!(!output.exists());
                    }
                    assert_eq!(
                        fs::read(&source).context("reread alias source fixture")?,
                        original
                    );
                    fs::remove_file(marker).context("remove synthetic completion marker")?;
                }
            }
        }
    }
    Ok(())
}

type ObservedEvents = Vec<(u64, u16, u16, bool)>;
type ObservedTriggers = Vec<(u64, String)>;
type ObservationTuples = (ObservedEvents, ObservedTriggers);

fn observation_tuples(path: &Path) -> anyhow::Result<ObservationTuples> {
    let file = File::open(path).context("open alias observation output")?;
    let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(BufReader::new(file))
        .context("decode alias observation output")?;
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    for message in decoder {
        let LogMsg::ArrowMsg(_, arrow) =
            message.context("decode alias observation message")?
        else {
            continue;
        };
        let chunk = rerun::log::Chunk::from_arrow_msg(&arrow)
            .context("decode alias observation chunk")?;
        let entity = chunk.entity_path().to_string();
        if ![
            "/events/raw/plane/on",
            "/events/raw/plane/off",
            "/triggers/raw/edges",
        ]
        .contains(&entity.as_str())
        {
            continue;
        }
        let timeline = chunk
            .timelines()
            .values()
            .find(|timeline| timeline.name() == "sensor_time_us")
            .context("sensor_time_us timeline")?;
        for (row, time) in timeline.times_raw().iter().copied().enumerate() {
            if entity == "/triggers/raw/edges" {
                let texts = chunk
                    .component_batch::<rerun::components::Text>(
                        TextLog::descriptor_text().component,
                        row,
                    )
                    .context("alias trigger text batch")?
                    .context("decode alias trigger text batch")?;
                for text in texts {
                    triggers.push((time as u64, text.0.to_string()));
                }
            } else {
                let points = chunk
                    .component_batch::<rerun::components::Position2D>(
                        Points2D::descriptor_positions().component,
                        row,
                    )
                    .context("alias event position batch")?
                    .context("decode alias event position batch")?;
                for point in points {
                    let [x, y] = point.0.0;
                    events.push((time as u64, x as u16, y as u16, entity.ends_with("/on")));
                }
            }
        }
    }
    events.sort_unstable();
    triggers.sort_unstable();
    Ok((events, triggers))
}

#[test]
fn completion_alias_valid_and_legacy_inputs_preserve_exact_export_and_observation_tuples()
-> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("completion-valid-aliases")?;
    let real = scratch.path().join("real");
    fs::create_dir(&real).context("create real alias target directory")?;
    completion_fixtures(&real)?;
    let (events, triggers) = completion_records();
    let mut expected_events = events
        .iter()
        .map(|event| (event.t_us, event.x, event.y, event.on))
        .collect::<Vec<_>>();
    expected_events.sort_unstable();
    let mut expected_triggers = triggers
        .iter()
        .map(|edge| {
            (
                edge.t_us,
                format!(
                    "sensor_time_us={} id={} rising={}",
                    edge.t_us, edge.id, edge.rising
                ),
            )
        })
        .collect::<Vec<_>>();
    expected_triggers.sort_unstable();
    for (name, status, completion) in [
        ("success", "verified", CompletionClassification::Verified),
        (
            "legacy",
            "legacy_unknown",
            CompletionClassification::LegacyUnknown,
        ),
    ] {
        let source = real.join(format!("{name}.mcap"));
        let original = fs::read(&source).context("read alias source fixture")?;
        let alias_root = scratch.path().join(name);
        fs::create_dir(&alias_root).context("create alias root directory")?;
        for (index, alias) in aliases(&alias_root, &source)?.into_iter().enumerate() {
            let inspected = inspect(&alias)?;
            assert_success(&inspected, "valid alias inspect");
            assert!(
                String::from_utf8_lossy(&inspected.stdout).contains(&format!(
                    "\"recording_completion\": {{\"status\":\"{status}\""
                ))
            );
            let provenance = inspect_provenance(&alias, &AtomicBool::new(false))
                .context("inspect valid alias provenance")?;
            assert_eq!(provenance.completion, completion);
            assert_eq!(provenance.event_count, events.len() as u64);
            assert_eq!(provenance.trigger_count, triggers.len() as u64);
            let exported = alias_root.join(format!("export-{index}"));
            assert_success(&export(&alias, &exported)?, "valid alias export");
            verify_export_readback(&source, &exported, &events, &triggers, false)?;
            let observed = alias_root.join(format!("observe-{index}.rrd"));
            let result = run_cli(&[
                "observe".as_ref(),
                alias.as_os_str(),
                "--output".as_ref(),
                observed.as_os_str(),
                "--stride".as_ref(),
                "1".as_ref(),
            ])?;
            assert_success(&result, "valid alias observe");
            assert_eq!(
                observation_tuples(&observed)?,
                (expected_events.clone(), expected_triggers.clone())
            );
            assert_eq!(
                fs::read(&source).context("reread alias source fixture")?,
                original
            );
        }
        fs::remove_file(real.join("leaf.mcap")).context("remove leaf alias source")?;
    }
    Ok(())
}

#[test]
fn completion_alias_resolution_errors_and_nonregular_targets_fail_explicitly()
-> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("completion-alias-errors")?;
    let missing = scratch.path().join("missing.mcap");
    symlink("missing-target", &missing).context("create missing-target alias")?;
    let cycle = scratch.path().join("cycle.mcap");
    symlink("cycle.mcap", &cycle).context("create cyclic alias")?;
    let fifo = scratch.path().join("pipe");
    use std::os::unix::ffi::OsStrExt;
    let fifo_name = std::ffi::CString::new(fifo.as_os_str().as_bytes())
        .context("fifo path bytes")?;
    assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
    let fifo_alias = scratch.path().join("pipe.mcap");
    symlink(&fifo, &fifo_alias).context("create fifo alias")?;
    for (path, expected) in [
        (&missing, "cannot resolve"),
        (&cycle, "cannot resolve"),
        (&fifo_alias, "regular file"),
    ] {
        assert!(assert_failure(&inspect(path)?, "invalid alias inspect").contains(expected));
        let error = expect_err(
            inspect_provenance(path, &AtomicBool::new(false)),
            "invalid alias provenance must be rejected",
        )?;
        assert!(error.to_string().contains(expected), "{error}");
        for command in ["export", "observe"] {
            let output = scratch.path().join(format!("invalid-{command}"));
            let result = run_cli(&[
                command.as_ref(),
                path.as_os_str(),
                "--output".as_ref(),
                output.as_os_str(),
            ])?;
            assert!(assert_failure(&result, command).contains(expected));
            assert!(!output.exists());
        }
        let error = expect_err(
            inspect_provenance(path, &AtomicBool::new(true)),
            "cancelled alias provenance must be rejected",
        )?;
        assert!(error.to_string().contains("cancelled"), "{error}");
    }
    Ok(())
}
