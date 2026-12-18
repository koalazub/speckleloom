use super::*;
use mcap::{WriteOptions, Writer as McapWriter, records::Metadata};
use native_recording::NativeRecorder;
use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger};
use rerun::external::re_log_types::EntityPath;
use rerun::log::LogMsg;
use rerun::{Points2D, RecordingStreamBuilder, TextLog};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::BufReader,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

mod extended;
mod observe;
mod stream;

static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new() -> Self {
        let root = PathBuf::from(std::env::var_os("TMPDIR").expect("session scratch directory"));
        let path = root.join(format!(
            "prophesee-importer-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "importer test cleanup failed for {}: {error}",
                self.0.display()
            );
        }
    }
}

pub(super) fn statistics_fixture(path: &Path, events_total: &str) {
    let mut writer =
        McapWriter::with_options(fs::File::create(path).unwrap(), WriteOptions::new()).unwrap();
    writer
        .write_metadata(&Metadata {
            name: "run_stats".into(),
            metadata: BTreeMap::from([("events_total".into(), events_total.into())]),
        })
        .unwrap();
    writer.finish().unwrap();
}

pub(super) fn fixture(path: &Path, count: u64, triggers: bool) {
    fixture_with_spacing(path, count, triggers, 1);
}

pub(super) fn fixture_with_spacing(path: &Path, count: u64, triggers: bool, spacing_us: u64) {
    let mut recorder = NativeRecorder::start(
        path,
        &NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "importer-tests".into(),
            width: 4,
            height: 3,
        },
        None,
    )
    .unwrap();
    let mut start = 0;
    while start < count {
        let end = (start + 100_000).min(count);
        let events = (start..end)
            .map(|index| NativeEvent {
                t_us: 1_000_000 + index * spacing_us,
                x: (index % 4) as u16,
                y: (index % 3) as u16,
                on: index % 2 == 0,
            })
            .collect();
        let edges = if triggers && start == 0 {
            vec![NativeTrigger {
                t_us: 1_000_000 + spacing_us,
                id: 7,
                rising: true,
            }]
        } else if triggers && end == count {
            vec![NativeTrigger {
                t_us: 1_000_000 + (end - 1) * spacing_us,
                id: 7,
                rising: false,
            }]
        } else {
            vec![]
        };
        recorder
            .submit(Arc::new(NativeBatch {
                events,
                triggers: edges,
                sensor_clock_us: 1_000_000 + end * spacing_us,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        start = end;
    }
    let receipt = recorder.finish().unwrap();
    assert_eq!(receipt.events_written, count);
}

pub(super) fn decode_messages(path: &Path) -> Vec<LogMsg> {
    rerun::external::re_log_encoding::Decoder::<LogMsg>::decode_eager(BufReader::new(
        File::open(path).unwrap(),
    ))
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

pub(super) fn decode(path: &Path) -> Vec<rerun::log::Chunk> {
    decode_messages(path)
        .into_iter()
        .filter_map(|message| match message {
            LogMsg::ArrowMsg(_, arrow) => Some(rerun::log::Chunk::from_arrow_msg(&arrow).unwrap()),
            _ => None,
        })
        .collect()
}

pub(super) fn points(chunks: &[rerun::log::Chunk], path: &str) -> Vec<(i64, [f32; 2])> {
    let entity = EntityPath::from(path);
    let mut rows = Vec::new();
    for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
        let micros = chunk
            .timelines()
            .values()
            .find(|column| column.name() == SENSOR_MICROSECONDS)
            .unwrap();
        let nanos = chunk
            .timelines()
            .values()
            .find(|column| column.name() == SENSOR_TIMELINE)
            .unwrap();
        for (row, timestamp) in micros.times_raw().iter().copied().enumerate() {
            assert_eq!(nanos.times_raw()[row], timestamp * 1000);
            for position in chunk
                .component_batch::<rerun::components::Position2D>(
                    Points2D::descriptor_positions().component,
                    row,
                )
                .unwrap()
                .unwrap()
            {
                rows.push((timestamp, position.0.0));
            }
        }
    }
    rows.sort_by_key(|row| row.0);
    rows
}

pub(super) fn text(chunks: &[rerun::log::Chunk], path: &str) -> String {
    let entity = EntityPath::from(path);
    let mut output = String::new();
    for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
        for row in 0..chunk.num_rows() {
            for value in chunk
                .component_batch::<rerun::components::Text>(
                    TextLog::descriptor_text().component,
                    row,
                )
                .unwrap()
                .unwrap()
            {
                output.push_str(&format!("{value:?}"));
            }
        }
    }
    output
}

pub(super) fn scalars(chunks: &[rerun::log::Chunk], path: &str) -> Vec<(i64, Option<f64>)> {
    let entity = EntityPath::from(path);
    let mut rows = Vec::new();
    for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
        let Some(timeline) = chunk
            .timelines()
            .values()
            .find(|column| column.name() == SENSOR_MICROSECONDS)
        else {
            continue;
        };
        for (row, time) in timeline.times_raw().iter().copied().enumerate() {
            let values = chunk
                .component_batch::<rerun::components::Scalar>(
                    rerun::Scalars::descriptor_scalars().component,
                    row,
                )
                .unwrap()
                .unwrap();
            rows.push((time, values.first().map(|value| value.0.0)));
        }
    }
    rows.sort_by_key(|row| row.0);
    rows
}

pub(super) fn images(chunks: &[rerun::log::Chunk], path: &str) -> Vec<(i64, Vec<u8>)> {
    let entity = EntityPath::from(path);
    let mut rows = Vec::new();
    for chunk in chunks.iter().filter(|chunk| chunk.entity_path() == &entity) {
        let timeline = chunk
            .timelines()
            .values()
            .find(|column| column.name() == SENSOR_MICROSECONDS)
            .unwrap();
        for (row, time) in timeline.times_raw().iter().copied().enumerate() {
            let buffers = chunk
                .component_batch::<rerun::components::ImageBuffer>(
                    rerun::Image::descriptor_buffer().component,
                    row,
                )
                .unwrap()
                .unwrap();
            for buffer in buffers {
                rows.push((time, buffer.0.0.to_vec()));
            }
        }
    }
    rows.sort_by_key(|row| row.0);
    rows
}
