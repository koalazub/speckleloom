use std::fs;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, anyhow};
use native_recording::NativeRecorder;
use native_stream_types::{
    LvdtBatch, LvdtChannel, LvdtSample, NativeBatch, NativeDeviceInfo, NativeEvent,
    NativeRecordingConfiguration,
};
use prophesee_events::replay_index::{ReplayIndexError, build_replay_index};

const HEADER_BYTES: usize = 140;
const ENTRY_BYTES: usize = 51;
const CHANNEL_BYTES: usize = 10;
const BIN_COUNT: usize = 256;
const ACTIVITY_BYTES: usize = BIN_COUNT * 2 * size_of::<u64>();

fn expect_err<T, E>(result: std::result::Result<T, E>, context: &str) -> anyhow::Result<E> {
    match result {
        Ok(_) => Err(anyhow!("{context}: expected error")),
        Err(error) => Ok(error),
    }
}

fn u32_at(data: &[u8], offset: usize) -> anyhow::Result<u32> {
    let end = offset
        .checked_add(4)
        .context("four-byte field offset overflow")?;
    let bytes: [u8; 4] = data
        .get(offset..end)
        .context("four-byte field bounds")?
        .try_into()
        .context("four-byte field width")?;
    Ok(u32::from_le_bytes(bytes))
}

fn u64_at(data: &[u8], offset: usize) -> anyhow::Result<u64> {
    let end = offset
        .checked_add(8)
        .context("eight-byte field offset overflow")?;
    let bytes: [u8; 8] = data
        .get(offset..end)
        .context("eight-byte field bounds")?
        .try_into()
        .context("eight-byte field width")?;
    Ok(u64::from_le_bytes(bytes))
}

#[test]
fn replay_index_activity_bins_match_event_timestamps_across_an_empty_leading_chunk()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temporary directory")?;
    let source = directory.path().join("activity.mcap");
    let index = directory.path().join("activity.idx");
    let device = NativeDeviceInfo {
        name: "activity-fixture".into(),
        serial: "replay-index-test".into(),
        width: 4,
        height: 3,
    };
    let configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![("source_kind".into(), "synthetic".into())],
    };
    let mut recorder =
        NativeRecorder::start(&source, &device, Some(&configuration)).context("start recorder")?;
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![
                NativeEvent {
                    t_us: 0,
                    x: 0,
                    y: 0,
                    on: true,
                },
                NativeEvent {
                    t_us: 10_000,
                    x: 1,
                    y: 0,
                    on: false,
                },
                NativeEvent {
                    t_us: 1_280_000,
                    x: 2,
                    y: 0,
                    on: true,
                },
                NativeEvent {
                    t_us: 2_559_999,
                    x: 3,
                    y: 0,
                    on: false,
                },
            ],
            triggers: Vec::new(),
            sensor_clock_us: 2_559_999,
            received_at: Instant::now(),
            health: None,
        }))
        .context("submit events")?;
    recorder.finish().context("finish recording")?;

    build_replay_index(&source, &index).context("build replay index")?;
    let data = fs::read(&index).context("read replay index")?;
    assert_eq!(
        data.get(..8).context("replay index magic")?,
        b"PCAPRIDX".as_slice()
    );
    assert_eq!(u32_at(&data, 8)?, 3);
    assert_eq!(u32_at(&data, 12)?, HEADER_BYTES as u32);
    assert_eq!(u64_at(&data, 112)?, 0);
    assert_eq!(u64_at(&data, 120)?, 2_559_999);
    let entry_count = usize::try_from(u64_at(&data, 80)?).context("entry count")?;
    let channel_count = u32_at(&data, 128)? as usize;
    assert_eq!(entry_count, 1);
    let activity_start = HEADER_BYTES + entry_count * ENTRY_BYTES + channel_count * CHANNEL_BYTES;
    assert_eq!(data.len(), activity_start + ACTIVITY_BYTES);
    let on = (0..BIN_COUNT)
        .map(|bin| u64_at(&data, activity_start + bin * 8))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let off = (0..BIN_COUNT)
        .map(|bin| u64_at(&data, activity_start + BIN_COUNT * 8 + bin * 8))
        .collect::<anyhow::Result<Vec<_>>>()?;
    assert_eq!(on.iter().sum::<u64>(), 2);
    assert_eq!(off.iter().sum::<u64>(), 2);
    assert_eq!(on.first().copied().context("on bin 0")?, 1);
    assert_eq!(on.get(128).copied().context("on bin 128")?, 1);
    assert_eq!(off.get(1).copied().context("off bin 1")?, 1);
    assert_eq!(off.get(255).copied().context("off bin 255")?, 1);
    Ok(())
}

#[test]
fn replay_index_missing_source_preserves_the_io_source() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temporary directory")?;
    let error = expect_err(
        build_replay_index(
            &directory.path().join("missing.mcap"),
            &directory.path().join("missing.idx"),
        ),
        "a missing source must be rejected",
    )?;
    let ReplayIndexError::InspectSource { source } = &error else {
        return Err(anyhow!("expected source inspection failure, got {error}"));
    };
    assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
    assert!(std::error::Error::source(&error).is_some());
    Ok(())
}

#[test]
fn replay_index_truncated_source_is_typed_and_publishes_nothing() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temporary directory")?;
    let source = directory.path().join("truncated.mcap");
    let index = directory.path().join("truncated.idx");
    fs::write(&source, b"PCAP").context("truncated fixture")?;
    let error = expect_err(
        build_replay_index(&source, &index),
        "truncated source must be rejected",
    )?;
    assert!(matches!(&error, ReplayIndexError::TruncatedSource { .. }));
    assert!(!index.exists());
    Ok(())
}

#[test]
fn replay_index_schema_mismatch_is_typed_and_publishes_nothing() -> anyhow::Result<()> {
    use std::collections::BTreeMap;

    use mcap::{WriteOptions, Writer as McapWriter, records::Metadata};

    let directory = tempfile::tempdir().context("temporary directory")?;
    let source = directory.path().join("schema.mcap");
    let index = directory.path().join("schema.idx");
    let mut writer = McapWriter::with_options(
        fs::File::create(&source).context("create schema fixture")?,
        WriteOptions::new(),
    )
    .context("create MCAP writer")?;
    let schema = writer
        .add_schema(
            "speckle.events.v1",
            "speckle-bin-v1",
            b"XVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64",
        )
        .context("add mismatched schema")?;
    writer
        .add_channel(schema, "/events", "speckle-bin-v1", &BTreeMap::new())
        .context("add events channel")?;
    writer
        .write_metadata(&Metadata {
            name: "run_stats".into(),
            metadata: BTreeMap::from([
                ("sensor_width".into(), "4".into()),
                ("sensor_height".into(), "3".into()),
                ("events_total".into(), "0".into()),
                ("triggers_total".into(), "0".into()),
            ]),
        })
        .context("write run stats")?;
    writer.finish().context("finish schema fixture")?;
    let error = expect_err(
        build_replay_index(&source, &index),
        "mismatched schema must be rejected",
    )?;
    let ReplayIndexError::SchemaMismatch { topic, expected } = &error else {
        return Err(anyhow!("expected schema mismatch, got {error}"));
    };
    assert_eq!(topic, "/events");
    assert_eq!(*expected, "EVB1");
    assert!(!index.exists());
    Ok(())
}

fn write_replay_index_source(source: &std::path::Path) -> anyhow::Result<()> {
    let device = NativeDeviceInfo {
        name: "activity-fixture".into(),
        serial: "replay-index-test".into(),
        width: 4,
        height: 3,
    };
    let configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![("source_kind".into(), "synthetic".into())],
    };
    let mut recorder =
        NativeRecorder::start(source, &device, Some(&configuration)).context("start recorder")?;
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![NativeEvent {
                t_us: 0,
                x: 0,
                y: 0,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us: 0,
            received_at: Instant::now(),
            health: None,
        }))
        .context("submit events")?;
    recorder.finish().context("finish recording")?;
    Ok(())
}

#[test]
fn replay_index_refuses_to_overwrite_existing_destination() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temporary directory")?;
    let source = directory.path().join("source.mcap");
    let index = directory.path().join("source.idx");
    write_replay_index_source(&source)?;
    fs::write(&index, b"known-good-index").context("existing index fixture")?;
    let error = expect_err(
        build_replay_index(&source, &index),
        "existing index must not be replaced",
    )?;
    assert!(matches!(
        &error,
        ReplayIndexError::DestinationExists { destination } if destination == &index
    ));
    assert_eq!(
        fs::read(&index).context("preserved index")?,
        b"known-good-index"
    );
    Ok(())
}

#[test]
fn replay_index_accepts_native_lvdt_batches() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temporary directory")?;
    let source = directory.path().join("lvdt.mcap");
    let index = directory.path().join("lvdt.idx");
    let device = NativeDeviceInfo {
        name: "lvdt-fixture".into(),
        serial: "replay-index-test".into(),
        width: 4,
        height: 3,
    };
    let configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![("source_kind".into(), "synthetic".into())],
    };
    let mut recorder =
        NativeRecorder::start(&source, &device, Some(&configuration)).context("start recorder")?;
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![NativeEvent {
                t_us: 0,
                x: 0,
                y: 0,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us: 0,
            received_at: Instant::now(),
            health: None,
        }))
        .context("submit event")?;
    recorder
        .submit_lvdt(Arc::new(LvdtBatch {
            channel: LvdtChannel::Three,
            samples: vec![
                LvdtSample {
                    host_mono_ns: 5_000_000,
                    voltage_v: -0.125,
                },
                LvdtSample {
                    host_mono_ns: 5_000_100,
                    voltage_v: 0.5,
                },
            ],
        }))
        .context("submit lvdt batch")?;
    let receipt = recorder.finish().context("finish recording")?;
    assert_eq!(receipt.lvdt_samples_written, 2);

    let report = build_replay_index(&source, &index).context("build replay index")?;
    assert_eq!(report.event_count, 1);
    assert!(report.message_count >= 2);
    let data = fs::read(&index).context("read replay index")?;
    assert_eq!(u32_at(&data, 8)?, 3);
    assert!(u32_at(&data, 128)? >= 1);
    Ok(())
}

#[test]
fn replay_index_writes_durable_exclusive_output_with_no_temporary_files() -> anyhow::Result<()> {
    let directory = tempfile::tempdir().context("temporary directory")?;
    let source = directory.path().join("source.mcap");
    let index = directory.path().join("source.idx");
    write_replay_index_source(&source)?;
    build_replay_index(&source, &index).context("build replay index")?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory.path()).context("directory entries")? {
        entries.push(entry.context("directory entry")?.file_name());
    }
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert!(entries.iter().any(|name| name == "source.idx"));
    assert!(entries.iter().any(|name| name == "source.mcap"));
    Ok(())
}
