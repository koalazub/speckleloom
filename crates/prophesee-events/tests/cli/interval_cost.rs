use super::*;
use anyhow::Context;
use prophesee_events::importer::{
    DisplayCoverage, MAX_DISPLAYED_EVENTS_PER_POLARITY, OVERVIEW_STRIDE, capacity_safe_overview,
    stream_source,
};
use rerun::{Points2D, RecordingStreamBuilder, TextLog, log::LogMsg};

use mcap::records::Metadata;

const ORIGIN_US: u64 = 1_000_000;
const SPACING_US: u64 = 100;
const BATCH_EVENTS: u64 = 10_000;

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn event(index: u64) -> NativeEvent {
    NativeEvent {
        t_us: ORIGIN_US + index * SPACING_US,
        x: (index % 640) as u16,
        y: (index / 640 % 480) as u16,
        on: !index.is_multiple_of(3),
    }
}

fn fixture(path: &Path, count: u64, indexed: bool) -> anyhow::Result<()> {
    let mut writer = McapWriter::with_options(
        File::create(path).context("create interval fixture file")?,
        WriteOptions::new()
            .compression(Some(mcap::Compression::Zstd))
            .use_chunks(true)
            .emit_message_indexes(indexed)
            .emit_chunk_indexes(indexed)
            .emit_summary_records(indexed)
            .emit_summary_offsets(indexed)
            .calculate_data_section_crc(true),
    )
    .context("create interval fixture MCAP writer")?;
    let events = writer
        .add_schema(EVENT_SCHEMA_NAME, "speckle-bin-v1", EVENT_SCHEMA_DATA)
        .context("register interval fixture event schema")?;
    let events = writer
        .add_channel(events, "/events", "speckle-bin-v1", &BTreeMap::new())
        .context("register interval fixture event channel")?;
    let triggers = writer
        .add_schema(TRIGGER_SCHEMA_NAME, "speckle-bin-v1", TRIGGER_SCHEMA_DATA)
        .context("register interval fixture trigger schema")?;
    let triggers = writer
        .add_channel(triggers, "/triggers", "speckle-bin-v1", &BTreeMap::new())
        .context("register interval fixture trigger channel")?;
    writer
        .attach(&Attachment {
            log_time: 1,
            create_time: 1,
            name: "device.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(device_attachment_bytes(640, 480)),
        })
        .context("attach interval fixture device geometry")?;
    for start in (0..count).step_by(BATCH_EVENTS as usize) {
        let end = (start + BATCH_EVENTS).min(count);
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id: events,
                    sequence: (start / BATCH_EVENTS) as u32,
                    log_time: start,
                    publish_time: start,
                },
                &encode_event_batch(&(start..end).map(event).collect::<Vec<_>>())?,
            )
            .context("write interval fixture event batch")?;
    }
    let edges = [0, count / 2, count - 1001]
        .into_iter()
        .enumerate()
        .map(|(id, offset)| NativeTrigger {
            t_us: event(offset + 1).t_us,
            id: id as u8 + 1,
            rising: id % 2 == 0,
        })
        .collect::<Vec<_>>();
    writer
        .write_to_known_channel(
            &MessageHeader {
                channel_id: triggers,
                sequence: 0,
                log_time: 1,
                publish_time: 1,
            },
            &encode_trigger_batch(&edges),
        )
        .context("write interval fixture trigger batch")?;
    writer
        .finish()
        .context("finalize interval fixture MCAP")?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct ObservationFingerprint {
    events: String,
    triggers: String,
    event_count: usize,
    trigger_count: usize,
    complete_source_scan: bool,
}

fn fingerprints(path: &Path) -> anyhow::Result<ObservationFingerprint> {
    let file = File::open(path).context("open interval observation output")?;
    let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(BufReader::new(file))
        .context("decode interval observation output")?;
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let mut complete_source_scan = false;
    for message in decoder {
        let LogMsg::ArrowMsg(_, arrow) =
            message.context("decode interval observation message")?
        else {
            continue;
        };
        let chunk = rerun::log::Chunk::from_arrow_msg(&arrow)
            .context("decode interval observation chunk")?;
        let path = chunk.entity_path().to_string();
        if path == "/recording/integrity" {
            for row in 0..chunk.num_rows() {
                let texts = chunk
                    .component_batch::<rerun::components::Text>(
                        TextLog::descriptor_text().component,
                        row,
                    )
                    .context("interval integrity text batch")?
                    .context("decode interval integrity text batch")?;
                for text in texts {
                    complete_source_scan |= text.0.contains("Complete source scan");
                }
            }
            continue;
        }
        if path != "/events/raw/plane/on"
            && path != "/events/raw/plane/off"
            && path != "/triggers/raw/edges"
        {
            continue;
        }
        let timeline = chunk
            .timelines()
            .values()
            .find(|timeline| timeline.name() == "sensor_time_us")
            .context("sensor_time_us timeline")?;
        for (row, timestamp) in timeline.times_raw().iter().copied().enumerate() {
            if path == "/triggers/raw/edges" {
                let texts = chunk
                    .component_batch::<rerun::components::Text>(
                        TextLog::descriptor_text().component,
                        row,
                    )
                    .context("interval trigger text batch")?
                    .context("decode interval trigger text batch")?;
                for text in texts {
                    triggers.push((timestamp, text.0.to_string()));
                }
            } else {
                let points = chunk
                    .component_batch::<rerun::components::Position2D>(
                        Points2D::descriptor_positions().component,
                        row,
                    )
                    .context("interval event position batch")?
                    .context("decode interval event position batch")?;
                for point in points {
                    let [x, y] = point.0.0;
                    events.push((
                        timestamp as u64,
                        x as u16,
                        y as u16,
                        path.ends_with("/on"),
                    ));
                }
            }
        }
    }
    events.sort_unstable();
    triggers.sort_unstable();
    let mut event_hash = Sha256::new();
    for (time, x, y, on) in &events {
        event_hash.update(time.to_le_bytes());
        event_hash.update(x.to_le_bytes());
        event_hash.update(y.to_le_bytes());
        event_hash.update([u8::from(*on)]);
    }
    let mut trigger_hash = Sha256::new();
    for (time, text) in &triggers {
        trigger_hash.update(time.to_le_bytes());
        trigger_hash.update(text.as_bytes());
    }
    Ok(ObservationFingerprint {
        events: hex_digest(event_hash.finalize()),
        triggers: hex_digest(trigger_hash.finalize()),
        event_count: events.len(),
        trigger_count: triggers.len(),
        complete_source_scan,
    })
}

fn observe(input: &Path, output: &Path, coverage: DisplayCoverage) -> anyhow::Result<()> {
    let rec = RecordingStreamBuilder::new("interval-cache-integrity")
        .save(output)
        .context("create interval observation output")?;
    match stream_source(input, rec, coverage) {
        Ok(_) => Ok(()),
        Err(error) => Err(anyhow::Error::msg(error)),
    }
}

fn observe_fingerprints(
    input: &Path,
    output: &Path,
    coverage: DisplayCoverage,
) -> anyhow::Result<ObservationFingerprint> {
    observe(input, output, coverage)?;
    let fingerprint = fingerprints(output)?;
    assert!(fingerprint.complete_source_scan);
    Ok(fingerprint)
}

#[test]
fn cached_intervals_match_full_rows_and_preserve_source_and_stride() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("interval-cache-exact")?;
    for indexed in [false, true] {
        let input = scratch.path().join(format!("{indexed}.mcap"));
        fixture(&input, 30_005, indexed)?;
        let original = fs::read(&input).context("read interval fixture source")?;
        for (ordinal, start) in [0, 29_004].into_iter().enumerate() {
            let coverage = DisplayCoverage {
                start_us: event(start).t_us,
                end_us_exclusive: u128::from(event(start + 1001).t_us),
                stride: 7,
                ..DisplayCoverage::default()
            };
            let output = scratch.path().join(format!("{indexed}-{ordinal}.rrd"));
            let actual = observe_fingerprints(&input, &output, coverage)?;
            let mut expected_events = Vec::new();
            for index in start..start + 1001 {
                let event = event(index);
                let previous_off = index.div_ceil(3);
                let polarity_ordinal = if event.on {
                    index - previous_off
                } else {
                    previous_off
                };
                if polarity_ordinal % 7 != 0 {
                    continue;
                }
                expected_events.push((event.t_us, event.x, event.y, event.on));
            }
            expected_events.sort_unstable();
            let count = expected_events.len();
            let mut expected = Sha256::new();
            for (time, x, y, on) in &expected_events {
                expected.update(time.to_le_bytes());
                expected.update(x.to_le_bytes());
                expected.update(y.to_le_bytes());
                expected.update([u8::from(*on)]);
            }
            assert_eq!(actual.events, hex_digest(expected.finalize()));
            assert_eq!(actual.event_count, count);
            if indexed && ordinal == 1 {
                let repeat_output = scratch
                    .path()
                    .join(format!("{indexed}-{ordinal}-repeat.rrd"));
                assert_eq!(
                    observe_fingerprints(&input, &repeat_output, coverage)?,
                    actual
                );
            }
        }
        assert_eq!(
            fs::read(&input).context("reread interval fixture source")?,
            original
        );
    }
    Ok(())
}

#[test]
fn excluded_batches_still_validate_interior_events_and_schemas() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("interval-excluded-validation")?;
    let events = [event(0), event(1), event(2)];
    for (label, schema, payload, expected_error) in [
        (
            "polarity",
            EVENT_SCHEMA_DATA,
            {
                let mut payload = encode_event_batch(&events)?;
                *payload
                    .get_mut(16 + 10 + 8)
                    .context("first event polarity byte")? = 2;
                payload
            },
            "polarity",
        ),
        (
            "regression",
            EVENT_SCHEMA_DATA,
            {
                let mut payload = encode_event_batch(&events)?;
                payload
                    .get_mut(26..30)
                    .context("second event timestamp bytes")?
                    .copy_from_slice(&1000_u32.to_le_bytes());
                payload
            },
            "regress",
        ),
        (
            "schema",
            b"invalid sensor schema".as_slice(),
            encode_event_batch(&events)?,
            "schema",
        ),
    ] {
        let input = scratch.path().join(format!("{label}.mcap"));
        write_unindexed_event_messages(&input, schema, &[payload])?;
        let error = expect_err(
            observe(
                &input,
                &scratch.path().join(format!("{label}.rrd")),
                DisplayCoverage {
                    start_us: 9_000_000,
                    end_us_exclusive: 9_000_100,
                    stride: 1,
                    ..DisplayCoverage::default()
                },
            ),
            "excluded batch validation must fail",
        )?;
        assert!(error.to_string().contains(expected_error), "{error}");
    }
    Ok(())
}

#[test]
fn cached_source_rechecks_markers_and_rejects_crc_damage_with_restored_mtime()
-> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("interval-cache-veto")?;
    let input = scratch.path().join("source.mcap");
    fixture(&input, 20_005, true)?;
    let coverage = DisplayCoverage {
        start_us: event(0).t_us,
        end_us_exclusive: u128::from(event(5).t_us),
        stride: 1,
        ..DisplayCoverage::default()
    };
    observe(&input, &scratch.path().join("valid.rrd"), coverage)?;
    for suffix in [".incomplete", ".incomplete.recovery"] {
        let marker = PathBuf::from(format!("{}{suffix}", input.display()));
        fs::write(&marker, b"unconfirmed synthetic fixture")
            .context("write interval cache marker")?;
        let error = expect_err(
            observe(
                &input,
                &scratch.path().join(format!("{suffix}.rrd")),
                coverage,
            ),
            "incomplete marker must veto cached observation",
        )?;
        assert!(error.to_string().contains("incomplete"), "{error}");
        fs::remove_file(marker).context("remove interval cache marker")?;
    }
    let modified = input
        .metadata()
        .context("stat interval source fixture")?
        .modified()
        .context("read interval source mtime")?;
    let damaged = scratch.path().join("damaged.mcap");
    corrupt_record_checksum(&input, &damaged, op::FOOTER)?;
    fs::write(
        &input,
        fs::read(&damaged).context("read CRC-damaged interval source")?,
    )
    .context("replace interval source with CRC-damaged bytes")?;
    File::options()
        .write(true)
        .open(&input)
        .context("open interval source to restore mtime")?
        .set_times(fs::FileTimes::new().set_modified(modified))
        .context("restore interval source mtime")?;
    assert_eq!(
        input
            .metadata()
            .context("restat interval source fixture")?
            .modified()
            .context("reread interval source mtime")?,
        modified
    );
    let output = scratch.path().join("damaged.rrd");
    let error = expect_err(
        observe(&input, &output, coverage),
        "CRC-damaged cached source must be rejected",
    )?;
    assert!(error.to_string().to_lowercase().contains("crc"), "{error}");
    assert!(
        !read_rrd_entity_text(&output, "recording/integrity")?
            .contains("Complete source scan")
    );
    Ok(())
}

#[test]
fn cursor_positioned_overview_derives_capacity_safe_stride() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("cursor-overview-capacity")?;
    let input = scratch.path().join("declared-total.mcap");
    let events_total = MAX_DISPLAYED_EVENTS_PER_POLARITY * OVERVIEW_STRIDE + 1;
    let mut writer = McapWriter::with_options(
        File::create(&input).context("create declared-total fixture")?,
        WriteOptions::new(),
    )
    .context("create declared-total MCAP writer")?;
    writer
        .write_metadata(&Metadata {
            name: "run_stats".into(),
            metadata: BTreeMap::from([("events_total".into(), events_total.to_string())]),
        })
        .context("write declared-total metadata")?;
    writer
        .finish()
        .context("finalize declared-total fixture")?;

    let coverage = DisplayCoverage {
        start_us: 14_239_330,
        end_us_exclusive: u128::from(u64::MAX) + 1,
        stride: OVERVIEW_STRIDE,
        ..DisplayCoverage::default()
    };
    let safe = capacity_safe_overview(&input, coverage);
    assert_eq!(safe.start_us, coverage.start_us);
    assert_eq!(safe.end_us_exclusive, coverage.end_us_exclusive);
    assert_eq!(safe.stride, OVERVIEW_STRIDE + 1);
    assert!(events_total.div_ceil(safe.stride) <= MAX_DISPLAYED_EVENTS_PER_POLARITY);

    let selected = DisplayCoverage {
        start_us: 1_000_000,
        end_us_exclusive: 1_001_000,
        stride: 1,
        ..DisplayCoverage::default()
    };
    assert_eq!(capacity_safe_overview(&input, selected), selected);
    Ok(())
}
