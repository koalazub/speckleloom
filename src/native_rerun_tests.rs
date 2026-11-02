use super::*;
use native_stream_types::NativeTrigger;
use std::collections::BTreeMap;

pub(super) fn fixture_batch() -> Arc<NativeBatch> {
    Arc::new(NativeBatch {
        events: vec![
            NativeEvent {
                t_us: 10_000,
                x: 2,
                y: 3,
                on: true,
            },
            NativeEvent {
                t_us: 10_001,
                x: 4,
                y: 5,
                on: false,
            },
            NativeEvent {
                t_us: 10_002,
                x: 6,
                y: 7,
                on: true,
            },
        ],
        triggers: vec![
            NativeTrigger {
                t_us: 10_001,
                id: 1,
                rising: true,
            },
            NativeTrigger {
                t_us: 10_002,
                id: 1,
                rising: false,
            },
        ],
        sensor_clock_us: 10_002,
        received_at: Instant::now(),
        health: None,
    })
}

fn read_times(path: &Path) -> BTreeMap<String, Vec<i64>> {
    let decoder = re_log_encoding::Decoder::<re_log_types::LogMsg>::decode_eager(
        std::io::BufReader::new(File::open(path).unwrap()),
    )
    .unwrap();
    let timeline: re_log_types::TimelineName = TIMELINE.into();
    let mut entities = BTreeMap::<String, Vec<i64>>::new();
    for message in decoder {
        if let re_log_types::LogMsg::ArrowMsg(_, arrow) = message.unwrap() {
            let chunk = re_chunk::Chunk::from_arrow_msg(&arrow).unwrap();
            let times = entities
                .entry(
                    chunk
                        .entity_path()
                        .to_string()
                        .trim_start_matches('/')
                        .to_owned(),
                )
                .or_default();
            times.extend(
                chunk
                    .iter_timepoints()
                    .filter_map(|point| point.get(&timeline).map(|time| time.get())),
            );
        }
    }
    entities
}

#[test]
fn file_session_finalizes_and_retains_exact_sensor_trigger_times() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.rrd");
    let session = NativeRerun::start(Some(path.clone()), false, 1280, 720).unwrap();
    session.submit(fixture_batch());
    assert!(session.wait_for_samples(3, Duration::from_secs(10)));
    let snapshot = session.shutdown();
    assert_eq!(snapshot.phase, Phase::Disabled);
    assert!(snapshot.file_finalized);
    assert!(!directory.path().join("native.rrd.INCOMPLETE.txt").exists());
    let entities = read_times(&path);
    for name in [
        "events/activity",
        "events/age",
        "events/activity_on",
        "events/activity_off",
        "events/xy_time",
    ] {
        assert!(
            entities[name].contains(&2),
            "missing frame timestamp for {name}"
        );
    }
    assert_eq!(entities["triggers/edges/rising"], vec![1]);
    assert_eq!(entities["triggers/edges/falling"], vec![2]);
    assert!(entities.contains_key("analysis/provenance"));
}

#[test]
fn spatial_sampling_caps_each_polarity_without_changing_input() {
    let batch = NativeBatch {
        events: (0..30_000)
            .map(|index| NativeEvent {
                t_us: index,
                x: (index % 1280) as u16,
                y: ((index / 1280) % 720) as u16,
                on: index % 2 == 0,
            })
            .collect(),
        triggers: vec![],
        sensor_clock_us: 30_000,
        received_at: Instant::now(),
        health: None,
    };
    let (on, off) = sampled_points(&batch);
    assert!(!on.is_empty() && !off.is_empty());
    assert!(on.len() <= MAX_POINTS_PER_POLARITY && off.len() <= MAX_POINTS_PER_POLARITY);
    assert_eq!(batch.events.len(), 30_000);
}

#[test]
fn independent_empty_sessions_finalize_and_cannot_share_generations() {
    let directory = tempfile::tempdir().unwrap();
    let first = NativeRerun::start(Some(directory.path().join("first.rrd")), false, 8, 8)
        .unwrap()
        .shutdown();
    let second = NativeRerun::start(Some(directory.path().join("second.rrd")), false, 8, 8)
        .unwrap()
        .shutdown();
    assert!(first.file_finalized && second.file_finalized);
    assert_eq!(first.sampled_events, 0);
    assert_eq!(second.sampled_events, 0);
    assert!(second.generation > first.generation);
    assert!(read_times(&directory.path().join("second.rrd")).contains_key("events/window/status"));
}

#[test]
fn existing_rrd_is_never_truncated() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("existing.rrd");
    fs::write(&path, b"existing research artifact").unwrap();
    let session = NativeRerun::start(Some(path.clone()), false, 8, 8).unwrap();
    session.submit(fixture_batch());
    assert!(!session.wait_for_samples(1, Duration::from_secs(10)));
    assert_eq!(session.shutdown().phase, Phase::Failed);
    assert_eq!(fs::read(path).unwrap(), b"existing research artifact");
}

#[test]
fn skipped_batches_invalidate_fixed_window_rate_coverage() {
    let directory = tempfile::tempdir().unwrap();
    let rec = RecordingStreamBuilder::new("synthetic-coverage-fixture")
        .save(directory.path().join("coverage.rrd"))
        .unwrap();
    let mut state = Projection::new(8, 8).unwrap();
    let first = fixture_batch();
    log_batch(&rec, &first, &mut state, 0).unwrap();
    let mut second = Arc::try_unwrap(fixture_batch()).unwrap();
    for event in &mut second.events {
        event.t_us += DISPLAY_WINDOW_US;
    }
    for trigger in &mut second.triggers {
        trigger.t_us += DISPLAY_WINDOW_US;
    }
    second.sensor_clock_us += DISPLAY_WINDOW_US;
    log_batch(&rec, &second, &mut state, 0).unwrap();
    assert!(second.sensor_clock_us - state.coverage_start_us.unwrap() >= DISPLAY_WINDOW_US);
    for event in &mut second.events {
        event.t_us += DISPLAY_WINDOW_US;
    }
    for trigger in &mut second.triggers {
        trigger.t_us += DISPLAY_WINDOW_US;
    }
    second.sensor_clock_us += DISPLAY_WINDOW_US;
    log_batch(&rec, &second, &mut state, 1).unwrap();
    assert_eq!(state.coverage_start_us, Some(second.sensor_clock_us));
    assert_eq!(state.skipped_batches, 1);
    rec.flush_with_timeout(FLUSH_TIMEOUT).unwrap();
}

#[test]
fn bounded_slot_timeout_and_closed_state_do_not_accumulate_work() {
    let slot = LatestSlot::<Arc<NativeBatch>>::new();
    assert!(slot.wait_take_timeout(Duration::from_millis(1)).is_none());
    assert_eq!(slot.counters().waiting_consumers, 0);
    slot.publish(fixture_batch()).unwrap();
    slot.publish(fixture_batch()).unwrap();
    assert_eq!(slot.counters().pending_items, 1);
    assert_eq!(slot.counters().replacements, 1);
    assert!(slot.wait_take_timeout(Duration::from_secs(1)).is_some());
    slot.close();
    assert!(slot.wait_take_timeout(Duration::from_secs(1)).is_none());
    assert_eq!(slot.counters().waiting_consumers, 0);
}
