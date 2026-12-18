use super::*;
use native_preview::LatestSlot;
use native_stream_types::NativeTrigger;
use prophesee_events::signals::SignalConfig;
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
    let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(std::io::BufReader::new(
        File::open(path).expect("native rerun test operation"),
    ))
    .expect("native rerun test operation");
    let timeline: re_log_types::TimelineName = TIMELINE.into();
    let mut entities = BTreeMap::<String, Vec<i64>>::new();
    for message in decoder {
        if let LogMsg::ArrowMsg(_, arrow) = message.expect("native rerun test operation") {
            let chunk =
                re_chunk::Chunk::from_arrow_msg(&arrow).expect("native rerun test operation");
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

fn read_text(path: &Path, entity: &str) -> String {
    let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(std::io::BufReader::new(
        File::open(path).expect("native rerun test operation"),
    ))
    .expect("native rerun test operation");
    let mut text = String::new();
    for message in decoder {
        let LogMsg::ArrowMsg(_, arrow) = message.expect("native rerun test operation") else {
            continue;
        };
        let chunk = re_chunk::Chunk::from_arrow_msg(&arrow).expect("native rerun test operation");
        if chunk.entity_path().to_string() != format!("/{entity}") {
            continue;
        }
        for row in 0..chunk.num_rows() {
            for value in chunk
                .component_batch::<rerun::components::Text>(
                    rerun::TextLog::descriptor_text().component,
                    row,
                )
                .expect("native rerun test operation")
                .expect("native rerun test operation")
            {
                text.push_str(&value.0);
                text.push('\n');
            }
        }
    }
    text
}

#[test]
fn file_session_finalizes_and_retains_exact_sensor_trigger_times() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let path = directory.path().join("native.rrd");
    let session =
        NativeRerun::start_recording(path.clone(), 1280, 720).expect("native rerun test operation");
    session.submit(fixture_batch());
    assert!(session.wait_for_samples(3, Duration::from_secs(10)));
    let snapshot = session.shutdown();
    assert_eq!(snapshot.phase, Phase::Disabled);
    assert_eq!(snapshot.recording_state, RecordingState::Finalized);
    assert!(matches!(
        &snapshot.session_kind,
        SessionKind::Recording { path: recorded } if *recorded == path
    ));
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

fn memory_times(messages: &[LogMsg]) -> BTreeMap<String, Vec<i64>> {
    let timeline: re_log_types::TimelineName = TIMELINE.into();
    let mut entities = BTreeMap::<String, Vec<i64>>::new();
    for message in messages {
        if let LogMsg::ArrowMsg(_, arrow) = message {
            let chunk =
                re_chunk::Chunk::from_arrow_msg(arrow).expect("native rerun test operation");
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
fn streaming_session_is_view_only_and_reaches_bounded_memory_sink_windows() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let messages = Arc::new(Mutex::new(Vec::<LogMsg>::new()));
    let session = NativeRerun::start_streaming_to_memory(8, 8, Arc::clone(&messages))
        .expect("native rerun test operation");
    assert!(matches!(
        session.snapshot().session_kind,
        SessionKind::Streaming {
            sink: StreamSink::Memory(_)
        }
    ));
    assert_eq!(
        session.snapshot().recording_state,
        RecordingState::NotRecording
    );
    let batch = fixture_batch();
    let retained = batch.retained_bytes();
    for _ in 0..4 {
        session.submit(Arc::clone(&batch));
    }
    assert!(session.wait_for_samples(2, Duration::from_secs(10)));
    let snapshot = session.snapshot();
    assert_eq!(snapshot.recording_state, RecordingState::NotRecording);
    assert!(snapshot.queue_bytes <= retained);
    assert!(snapshot.skipped_batches <= 3);
    let snapshot = session.shutdown();
    let captured = std::mem::take(&mut *messages.lock().expect("native rerun test operation"));
    assert!(!captured.is_empty());
    let entities = memory_times(&captured);
    assert!(entities["events/activity"].contains(&2));
    assert_eq!(snapshot.phase, Phase::Disabled);
    assert_eq!(snapshot.recording_state, RecordingState::NotRecording);
    assert!(matches!(
        snapshot.session_kind,
        SessionKind::Streaming {
            sink: StreamSink::Memory(_)
        }
    ));
    assert_eq!(
        std::fs::read_dir(directory.path())
            .expect("native rerun test operation")
            .count(),
        0
    );
}

#[test]
fn live_signal_publishes_complete_polarity_window() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let path = directory.path().join("signal.rrd");
    let session =
        NativeRerun::start_recording(path.clone(), 64, 64).expect("native rerun test operation");
    let events = (0..500_u64)
        .map(|index| NativeEvent {
            t_us: 1_000_000 + index * 400,
            x: if index.is_multiple_of(2) { 48 } else { 12 },
            y: 32,
            on: index.is_multiple_of(2),
        })
        .collect::<Vec<_>>();
    let sensor_clock_us = events.last().expect("native rerun test operation").t_us;
    session.submit(Arc::new(NativeBatch {
        events,
        triggers: vec![],
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    }));
    assert!(session.wait_for_samples(500, Duration::from_secs(10)));
    let snapshot = session.shutdown();
    assert_eq!(snapshot.recording_state, RecordingState::Finalized);
    let entities = read_times(&path);
    for name in [
        "signals/field/balance",
        "signals/field/gradient",
        "signals/dipole/arrow",
        "signals/temporal/dipole_x_px",
        "signals/status",
    ] {
        assert!(entities.contains_key(name), "missing signal entity {name}");
    }
    assert!(
        entities["signals/field/balance"]
            .iter()
            .any(|time| *time >= 100_000),
        "signal balance image was not published after a complete 100 ms window"
    );
}

#[test]
fn live_signal_uses_explicit_window_bin_and_grid() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let path = directory.path().join("signal-configured.rrd");
    let signal = prophesee_events::signals::SignalConfig::new(40_000, 20_000, 8, 4);
    let session =
        NativeRerun::start_recording_with_wake(path.clone(), 64, 64, signal, Arc::new(|| {}))
            .expect("native rerun test operation");
    let events = (0..300_u64)
        .map(|index| NativeEvent {
            t_us: 1_000_000 + index * 400,
            x: if index.is_multiple_of(2) { 48 } else { 12 },
            y: 32,
            on: index.is_multiple_of(2),
        })
        .collect::<Vec<_>>();
    let sensor_clock_us = events.last().expect("native rerun test operation").t_us;
    session.submit(Arc::new(NativeBatch {
        events,
        triggers: vec![],
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    }));
    assert!(session.wait_for_samples(300, Duration::from_secs(10)));
    let snapshot = session.shutdown();
    assert_eq!(snapshot.recording_state, RecordingState::Finalized);

    let info = read_text(&path, "signals/info");
    assert!(info.contains("40 ms"), "signal info lacked 40 ms: {info}");
    assert!(
        info.contains("2 sensor-time bins of 20 ms"),
        "signal info lacked 20 ms bins: {info}"
    );
    assert!(
        info.contains("8×4 cell grid"),
        "signal info lacked the 8x4 grid: {info}"
    );

    let entities = read_times(&path);
    let first_balance = entities["signals/field/balance"]
        .iter()
        .min()
        .copied()
        .expect("configured signal balance frame");
    assert!(
        first_balance >= 40_000,
        "balance frame appeared before the configured 40 ms window: {first_balance}"
    );
    let status = read_text(&path, "signals/status");
    assert!(
        status.contains("window_us=40000") && status.contains("bin_us=20000"),
        "signal status lacked the configured window and bin: {status}"
    );
}

#[test]
fn native_spatial_blueprint_readback_has_exact_2d_and_3d_membership() {
    use rerun::external::re_sdk_types::blueprint::{
        archetypes::{ViewBlueprint, ViewContents},
        components::{QueryExpression, ViewClass, ViewOrigin},
    };
    let temporary = tempfile::tempdir().expect("native rerun test operation");
    let evidence = std::env::var_os("PROPHESEE_NATIVE_BLUEPRINT_EVIDENCE").map(PathBuf::from);
    let directory = evidence.as_deref().unwrap_or(temporary.path());
    fs::create_dir_all(directory).expect("native rerun test operation");
    let path = directory.join("native-spatial-blueprint.rrd");
    let session =
        NativeRerun::start_recording(path.clone(), 8, 8).expect("native rerun test operation");
    session.submit(fixture_batch());
    assert!(session.wait_for_samples(3, Duration::from_secs(10)));
    let snapshot = session.shutdown();
    assert_eq!(snapshot.recording_state, RecordingState::Finalized);
    assert_eq!(snapshot.phase, Phase::Disabled);
    let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(std::io::BufReader::new(
        File::open(&path).expect("native rerun test operation"),
    ))
    .expect("native rerun test operation");
    let mut classes = BTreeMap::<String, Vec<String>>::new();
    let mut origins = BTreeMap::<String, Vec<String>>::new();
    let mut queries = BTreeMap::<String, Vec<String>>::new();
    let mut images = std::collections::BTreeSet::new();
    let mut points_2d = std::collections::BTreeSet::new();
    let mut points = std::collections::BTreeSet::new();
    let mut activations = Vec::new();
    for message in decoder {
        match message.expect("native rerun test operation") {
            LogMsg::ArrowMsg(store, arrow) => {
                let chunk =
                    re_chunk::Chunk::from_arrow_msg(&arrow).expect("native rerun test operation");
                let entity = chunk.entity_path().to_string();
                assert!(
                    chunk
                        .component_descriptors()
                        .all(|value| !format!("{value:?}").to_lowercase().contains("pinhole"))
                );
                if store.kind() == re_log_types::StoreKind::Blueprint {
                    for row in chunk.iter_component::<ViewClass>(
                        ViewBlueprint::descriptor_class_identifier().component,
                    ) {
                        classes
                            .entry(entity.clone())
                            .or_default()
                            .extend(row.iter().map(|value| value.0.to_string()));
                    }
                    for row in chunk.iter_component::<ViewOrigin>(
                        ViewBlueprint::descriptor_space_origin().component,
                    ) {
                        origins
                            .entry(entity.clone())
                            .or_default()
                            .extend(row.iter().map(|value| value.0.to_string()));
                    }
                    for row in chunk.iter_component::<QueryExpression>(
                        ViewContents::descriptor_query().component,
                    ) {
                        queries
                            .entry(entity.clone())
                            .or_default()
                            .extend(row.iter().map(|value| value.0.to_string()));
                    }
                } else if !chunk.is_static() {
                    if chunk
                        .iter_component::<rerun::components::ImageBuffer>(
                            Image::descriptor_buffer().component,
                        )
                        .any(|row| row.iter().any(|buffer| !buffer.0.is_empty()))
                    {
                        images.insert(entity.clone());
                    }
                    if chunk
                        .iter_component::<rerun::components::Position2D>(
                            Points2D::descriptor_positions().component,
                        )
                        .any(|row| !row.is_empty())
                    {
                        points_2d.insert(entity.clone());
                    }
                    if chunk
                        .iter_component::<rerun::components::Position3D>(
                            Points3D::descriptor_positions().component,
                        )
                        .any(|row| !row.is_empty())
                    {
                        points.insert(entity);
                    }
                }
            }
            LogMsg::BlueprintActivationCommand(command) => {
                activations.push((command.make_active, command.make_default));
            }
            _ => {}
        }
    }
    let expected = BTreeMap::from([
        ("/events/activity", ("2D", "Image")),
        ("/events/age", ("2D", "Image")),
        ("/events/activity_on", ("2D", "Points2D")),
        ("/events/activity_off", ("2D", "Points2D")),
        ("/events/age_on_ms", ("2D", "Points2D")),
        ("/events/age_off_ms", ("2D", "Points2D")),
        ("/events/xy_time", ("3D", "Points3D")),
        ("/signals/field", ("2D", "Arrows2D")),
        ("/signals/dipole", ("2D", "Arrows2D")),
    ]);
    let mut seen = std::collections::BTreeSet::new();
    let mut receipt = String::new();
    for (entity, class) in classes {
        assert_eq!(class.len(), 1);
        if !matches!(class[0].as_str(), "2D" | "3D") {
            continue;
        }
        let origin = &origins[&entity];
        assert_eq!(origin.len(), 1);
        if origin[0].starts_with("/signals/") {
            assert_eq!(class[0], "2D");
            assert!(seen.insert(origin[0].clone()));
            continue;
        }
        let (expected_class, archetype) = expected[origin[0].as_str()];
        assert_eq!(expected_class, class[0]);
        assert!(seen.insert(origin[0].clone()));
        let query = &queries[&format!("{entity}/ViewContents")];
        assert_eq!(query, origin);
        assert_eq!(images.contains(&origin[0]), archetype == "Image");
        assert_eq!(points_2d.contains(&origin[0]), archetype == "Points2D");
        assert_eq!(points.contains(&origin[0]), archetype == "Points3D");
        receipt.push_str(&format!(
            "class={} origin={} query={query:?} archetype={archetype}\n",
            class[0], origin[0]
        ));
    }
    assert_eq!(
        seen,
        expected.keys().map(|value| value.to_string()).collect()
    );
    assert!(seen.contains("/signals/field"));
    assert!(seen.contains("/signals/dipole"));
    assert_eq!(activations, vec![(true, true)]);
    receipt.push_str(&format!(
        "activation={activations:?}\nimages={images:?}\npoints_2d={points_2d:?}\npoints_3d={points:?}\n"
    ));
    if evidence.is_some() {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join("blueprint-readback.txt"))
            .expect("native rerun test operation");
        output
            .write_all(receipt.as_bytes())
            .expect("native rerun test operation");
        output.sync_all().expect("native rerun test operation");
    }
    println!("NATIVE_SPATIAL_BLUEPRINT {}\n{receipt}", path.display());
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
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let first = NativeRerun::start_recording(directory.path().join("first.rrd"), 8, 8)
        .expect("native rerun test operation")
        .shutdown();
    let second = NativeRerun::start_recording(directory.path().join("second.rrd"), 8, 8)
        .expect("native rerun test operation")
        .shutdown();
    assert_eq!(first.recording_state, RecordingState::Finalized);
    assert_eq!(second.recording_state, RecordingState::Finalized);
    assert_eq!(first.sampled_events, 0);
    assert_eq!(second.sampled_events, 0);
    assert!(second.generation > first.generation);
    assert!(read_times(&directory.path().join("second.rrd")).contains_key("events/window/status"));
}

#[test]
fn existing_rrd_is_never_truncated() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let path = directory.path().join("existing.rrd");
    fs::write(&path, b"existing research artifact").expect("native rerun test operation");
    let session =
        NativeRerun::start_recording(path.clone(), 8, 8).expect("native rerun test operation");
    session.submit(fixture_batch());
    assert!(!session.wait_for_samples(1, Duration::from_secs(10)));
    assert_eq!(session.shutdown().phase, Phase::Failed);
    assert_eq!(
        fs::read(path).expect("native rerun test operation"),
        b"existing research artifact"
    );
}

#[test]
fn skipped_batches_invalidate_fixed_window_rate_coverage() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let rec = RecordingStreamBuilder::new("synthetic-coverage-fixture")
        .save(directory.path().join("coverage.rrd"))
        .expect("native rerun test operation");
    let mut state = Projection::new(
        validate_geometry(8, 8).expect("native rerun test operation"),
        SignalConfig::DEFAULT,
    )
    .expect("native rerun test operation");
    let first = fixture_batch();
    log_batch(&rec, &first, &mut state, 0).expect("native rerun test operation");
    let mut second = Arc::try_unwrap(fixture_batch()).expect("native rerun test operation");
    for event in &mut second.events {
        event.t_us += DISPLAY_WINDOW_US;
    }
    for trigger in &mut second.triggers {
        trigger.t_us += DISPLAY_WINDOW_US;
    }
    second.sensor_clock_us += DISPLAY_WINDOW_US;
    log_batch(&rec, &second, &mut state, 0).expect("native rerun test operation");
    assert!(
        second.sensor_clock_us
            - state
                .coverage_start_us
                .expect("native rerun test operation")
            >= DISPLAY_WINDOW_US
    );
    for event in &mut second.events {
        event.t_us += DISPLAY_WINDOW_US;
    }
    for trigger in &mut second.triggers {
        trigger.t_us += DISPLAY_WINDOW_US;
    }
    second.sensor_clock_us += DISPLAY_WINDOW_US;
    log_batch(&rec, &second, &mut state, 1).expect("native rerun test operation");
    assert_eq!(state.coverage_start_us, Some(second.sensor_clock_us));
    assert_eq!(state.skipped_batches, 1);
    rec.flush_with_timeout(FLUSH_TIMEOUT)
        .expect("native rerun test operation");
}

#[test]
fn bounded_slot_timeout_and_closed_state_do_not_accumulate_work() {
    let slot = LatestSlot::<Arc<NativeBatch>>::new();
    assert!(slot.wait_take_timeout(Duration::from_millis(1)).is_none());
    assert_eq!(slot.counters().waiting_consumers, 0);
    slot.publish(fixture_batch())
        .expect("native rerun test operation");
    slot.publish(fixture_batch())
        .expect("native rerun test operation");
    assert_eq!(slot.counters().pending_items, 1);
    assert_eq!(slot.counters().replacements, 1);
    assert!(slot.wait_take_timeout(Duration::from_secs(1)).is_some());
    slot.close();
    assert!(slot.wait_take_timeout(Duration::from_secs(1)).is_none());
    assert_eq!(slot.counters().waiting_consumers, 0);
}

#[test]
fn consumed_work_carries_its_gap_count_without_a_separate_status_publication() {
    let input = RerunInput::new();
    input.publish(fixture_batch());
    input.publish(fixture_batch());
    let first = input
        .take_at(Instant::now(), 120, Duration::ZERO)
        .expect("native rerun test operation");
    assert_eq!(first.skipped_batches, 1);
    input.publish(fixture_batch());
    input.publish(fixture_batch());
    let second = input
        .take_at(Instant::now(), 120, Duration::ZERO)
        .expect("native rerun test operation");
    assert_eq!(second.skipped_batches, 2);
    assert_eq!(first.skipped_batches, 1);
    assert_eq!(input.snapshot().0, 0);
}

#[test]
fn render_deadline_keeps_replace_latest_work_pending_without_expensive_projection() {
    let input = RerunInput::new();
    input.publish(fixture_batch());
    assert!(
        input
            .take_at(
                Instant::now() + Duration::from_secs(60),
                120,
                Duration::ZERO
            )
            .is_none()
    );
    assert!(input.snapshot().0 > 0);
    input.publish(fixture_batch());
    let work = input
        .take_at(Instant::now(), 120, Duration::ZERO)
        .expect("native rerun test operation");
    assert_eq!(work.skipped_batches, 1);
    input.close();
    assert!(input.take_at(Instant::now(), 120, Duration::ZERO).is_none());
}

#[test]
fn asynchronous_failure_and_completion_wake_an_idle_owner_without_sensor_batches() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let path = directory.path().join("existing.rrd");
    fs::write(&path, b"preserve existing bytes").expect("native rerun test operation");
    let (sender, receiver) = std::sync::mpsc::sync_channel(8);
    let session = NativeRerun::start_recording_with_wake(
        path.clone(),
        8,
        8,
        prophesee_events::signals::SignalConfig::DEFAULT,
        Arc::new(move || match sender.try_send(()) {
            Ok(()) => {}
            Err(std::sync::mpsc::TrySendError::Full(())) => {}
            Err(std::sync::mpsc::TrySendError::Disconnected(())) => {}
        }),
    )
    .expect("native rerun test operation");
    receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("failure wakes an idle capture owner");
    let snapshot = session
        .status
        .snapshot
        .lock()
        .expect("native rerun test operation");
    let (snapshot, timeout) = session
        .status
        .changed
        .wait_timeout_while(snapshot, Duration::from_secs(5), |_| !session.is_finished())
        .expect("native rerun test operation");
    assert!(!timeout.timed_out());
    drop(snapshot);
    assert!(session.is_finished());
    assert_eq!(session.shutdown().phase, Phase::Failed);
    assert_eq!(
        fs::read(path).expect("native rerun test operation"),
        b"preserve existing bytes"
    );
}

#[test]
fn owned_viewer_exec_restores_sigint_instead_of_inheriting_the_capture_wait_mask() {
    let mut blocked = crate::unix_lifecycle::signals::SignalSet::empty();
    blocked
        .add(crate::unix_lifecycle::signals::Signal::Interrupt)
        .expect("native rerun test operation");
    let previous =
        crate::unix_lifecycle::signals::block(&blocked).expect("native rerun test operation");
    let result = unblock_viewer_interrupt();
    let actual =
        crate::unix_lifecycle::signals::current_mask().expect("native rerun test operation");
    let interrupted = actual
        .contains(crate::unix_lifecycle::signals::Signal::Interrupt)
        .expect("native rerun test operation");
    previous.restore().expect("native rerun test operation");
    result.expect("native rerun test operation");
    assert!(!interrupted);
}

fn native_rrd_fixture(directory: &Path) -> (PathBuf, PathBuf, NativeRrdSink) {
    let path = directory.join("fixture.rrd");
    let marker = reserve_rrd(&path).expect("native rerun test operation");
    let sink = NativeRrdSink::open(&path).expect("native rerun test operation");
    let rec = RecordingStreamBuilder::new("synthetic-native-rrd-finish")
        .set_sinks(vec![Box::new(sink.clone()) as Box<dyn LogSink>])
        .expect("native rerun test operation");
    rec.log("synthetic/count", &Scalars::new([1.0]))
        .expect("native rerun test operation");
    rec.flush_with_timeout(FLUSH_TIMEOUT)
        .expect("native rerun test operation");
    drop(rec);
    (path, marker, sink)
}

#[test]
fn native_rrd_finish_acknowledgement_validates_footer_and_readback() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let (path, marker, sink) = native_rrd_fixture(directory.path());
    assert!(
        validate_rrd_footer(&mut File::open(&path).expect("native rerun test operation")).is_err()
    );
    finalize_rrd(&path, &marker, sink.finish()).expect("native rerun test operation");
    assert!(!marker.exists());
    assert!(sink.finish().is_ok());
    let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(std::io::BufReader::new(
        File::open(&path).expect("native rerun test operation"),
    ))
    .expect("native rerun test operation");
    let mut chunks = 0;
    for message in decoder {
        if let LogMsg::ArrowMsg(_, _) = message.expect("native rerun test operation") {
            chunks += 1;
        }
    }
    assert!(chunks > 0);
}

#[test]
fn native_rrd_valid_bytes_do_not_override_failed_finish_acknowledgement() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let (path, marker, sink) = native_rrd_fixture(directory.path());
    sink.finish().expect("native rerun test operation");
    let failure = "synthetic failed finish acknowledgement";
    assert_eq!(
        finalize_rrd(&path, &marker, Err(failure.into())),
        Err(failure.into())
    );
    assert!(
        fs::read_to_string(marker)
            .expect("native rerun test operation")
            .contains(failure)
    );
}

#[test]
fn native_rrd_rejects_missing_corrupt_unbounded_or_misframed_footers() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let (path, marker, sink) = native_rrd_fixture(directory.path());
    sink.finish().expect("native rerun test operation");
    let valid = fs::read(&path).expect("native rerun test operation");
    let footer_offset = valid.len() - StreamFooter::ENCODED_SIZE_BYTES;
    let footer =
        StreamFooter::from_rrd_bytes(&valid[footer_offset..]).expect("native rerun test operation");
    let span = footer.entries[0].rrd_footer_byte_span_from_start_excluding_header;
    for corruption in 0..9 {
        let mut bytes = valid.clone();
        match corruption {
            0 => bytes.truncate(footer_offset),
            1 => bytes[span.start as usize] ^= 0xff,
            2 => bytes[footer_offset..footer_offset + 8].copy_from_slice(&u64::MAX.to_le_bytes()),
            3 => bytes[footer_offset + 8..footer_offset + 16]
                .copy_from_slice(&u64::MAX.to_le_bytes()),
            4 => {
                let end = bytes.len();
                bytes[end - 4..].copy_from_slice(&2_u32.to_le_bytes());
            }
            5 => bytes[span.start as usize - MessageHeader::ENCODED_SIZE_BYTES] = 1,
            6 => bytes[span.start as usize - 8] ^= 1,
            7 => bytes.push(0),
            8 => bytes[0] = 0,
            _ => unreachable!(),
        }
        fs::write(&path, bytes).expect("native rerun test operation");
        assert!(
            finalize_rrd(&path, &marker, Ok(())).is_err(),
            "corruption {corruption}"
        );
        assert!(marker.exists());
    }
    fs::write(&path, &valid).expect("native rerun test operation");
    let file = OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("native rerun test operation");
    file.set_len(MAX_RRD_VALIDATION_BYTES + 1)
        .expect("native rerun test operation");
    assert!(
        finalize_rrd(&path, &marker, Ok(()))
            .unwrap_err()
            .contains("bounded validation")
    );
    assert!(marker.exists());
    fs::write(&path, &valid).expect("native rerun test operation");
    finalize_rrd(&path, &marker, Ok(())).expect("native rerun test operation");
    assert!(!marker.exists());
}

#[test]
fn native_rrd_directory_sync_failures_preserve_marker_and_provenance() {
    for failed_call in [1, 2] {
        let directory = tempfile::tempdir().expect("native rerun test operation");
        let (path, marker, sink) = native_rrd_fixture(directory.path());
        let mut calls = 0;
        let result = finalize_rrd_with_sync(&path, &marker, sink.finish(), |path| {
            calls += 1;
            if calls == failed_call {
                Err(std::io::Error::other(
                    "synthetic native directory sync failure",
                ))
            } else {
                sync_rrd_directory(path)
            }
        });
        assert!(
            result
                .unwrap_err()
                .contains("synthetic native directory sync failure")
        );
        assert!(
            fs::read_to_string(&marker)
                .expect("native rerun test operation")
                .contains("synthetic native directory sync failure")
        );
        finalize_rrd(&path, &marker, sink.finish()).expect("native rerun test operation");
        assert!(!marker.exists());
    }
}

#[test]
fn native_rrd_marker_restore_failure_keeps_owned_recovery_and_error() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let (path, marker, sink) = native_rrd_fixture(directory.path());
    let mut recovery = marker.as_os_str().to_os_string();
    recovery.push(".recovery");
    let recovery = PathBuf::from(recovery);
    let mut calls = 0;
    let error = finalize_rrd_with_sync(&path, &marker, sink.finish(), |path| {
        calls += 1;
        if calls == 2 {
            std::os::unix::fs::symlink(directory.path().join("absent"), &marker)?;
            Err(std::io::Error::other(
                "synthetic marker removal sync failure",
            ))
        } else {
            sync_rrd_directory(path)
        }
    })
    .unwrap_err();
    assert!(error.contains("cannot restore incomplete marker"));
    assert!(error.contains(&recovery.display().to_string()));
    assert!(
        fs::read_to_string(&recovery)
            .expect("native rerun test operation")
            .contains("synthetic marker removal sync failure")
    );
    assert!(
        fs::symlink_metadata(&marker)
            .expect("native rerun test operation")
            .file_type()
            .is_symlink()
    );
    assert!(!directory.path().join("absent").exists());
    fs::remove_file(&marker).expect("native rerun test operation");
    fs::hard_link(&recovery, &marker).expect("native rerun test operation");
    finalize_rrd(&path, &marker, sink.finish()).expect("native rerun test operation");
    assert!(!marker.exists() && !recovery.exists());
}

#[test]
fn native_rrd_footer_write_failure_in_owned_process_retains_marker() {
    let variable = "PROPHESEE_RRD_FOOTER_FAULT_DIR";
    let Some(directory) = std::env::var_os(variable) else {
        let directory = tempfile::tempdir().expect("native rerun test operation");
        let module = module_path!()
            .split_once("::")
            .expect("native rerun test operation")
            .1;
        let output = Command::new(std::env::current_exe().expect("native rerun test operation"))
            .args([
                "--exact",
                &format!(
                    "{module}::native_rrd_footer_write_failure_in_owned_process_retains_marker"
                ),
                "--nocapture",
            ])
            .env(variable, directory.path())
            .output()
            .expect("native rerun test operation");
        assert!(
            output.status.success(),
            "child failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    };
    let directory = PathBuf::from(directory);
    let (path, marker, sink) = native_rrd_fixture(&directory);
    let before = fs::metadata(&path)
        .expect("native rerun test operation")
        .len();
    let mut original = unsafe { std::mem::zeroed::<libc::rlimit>() };
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_FSIZE, &mut original) },
        0
    );
    let limit = libc::rlimit {
        rlim_cur: before + 1,
        rlim_max: original.rlim_max,
    };
    let previous_signal = unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
    assert_ne!(previous_signal, libc::SIG_ERR);
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &limit) }, 0);
    let finish = sink.finish();
    let restored_limit = unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &original) };
    let restored_signal = unsafe { libc::signal(libc::SIGXFSZ, previous_signal) };
    assert_eq!(restored_limit, 0);
    assert_ne!(restored_signal, libc::SIG_ERR);
    let failure = finish.as_ref().unwrap_err().clone();
    assert!(failure.contains("native RRD finish failed"));
    assert_eq!(sink.finish(), Err(failure.clone()));
    assert_eq!(
        fs::metadata(&path)
            .expect("native rerun test operation")
            .len(),
        before + 1
    );
    assert_eq!(finalize_rrd(&path, &marker, finish), Err(failure.clone()));
    assert!(
        fs::read_to_string(&marker)
            .expect("native rerun test operation")
            .contains(&failure)
    );
    assert!(
        validate_rrd_footer(&mut File::open(&path).expect("native rerun test operation")).is_err()
    );
}

#[test]
fn full_resolution_batch_log_cost_is_measured() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let path = directory.path().join("log-cost.rrd");
    let rec = RecordingStreamBuilder::new("native-rerun-log-cost")
        .save(&path)
        .expect("native rerun test operation");
    let mut state = Projection::new(
        validate_geometry(1_280, 720).expect("native rerun test operation"),
        SignalConfig::DEFAULT,
    )
    .expect("native rerun test operation");
    let batch = Arc::new(NativeBatch {
        events: (0..MAX_NATIVE_BATCH_EVENTS)
            .map(|index| NativeEvent {
                t_us: index as u64,
                x: ((index * 7_919) % 1_280) as u16,
                y: ((index * 104_729) % 720) as u16,
                on: index % 3 == 0,
            })
            .collect(),
        triggers: vec![],
        sensor_clock_us: MAX_NATIVE_BATCH_EVENTS as u64 - 1,
        received_at: Instant::now(),
        health: None,
    });
    let started = Instant::now();
    let sampled = log_batch(&rec, &batch, &mut state, 0).expect("native rerun test operation");
    let log_elapsed = started.elapsed();
    rec.flush_with_timeout(FLUSH_TIMEOUT)
        .expect("native rerun test operation");
    drop(rec);
    let rrd_bytes = fs::metadata(&path)
        .expect("native rerun test operation")
        .len();
    assert!(sampled > 0);
    assert!(state.retained_bytes() <= MAX_PROJECTION_MEMORY_BYTES);
    eprintln!(
        "NATIVE_RERUN_LOG_BATCH events={} sampled={} width=1280 height=720 image_bytes={} log_ms={:.3} rrd_bytes={rrd_bytes} retained_bytes={}",
        MAX_NATIVE_BATCH_EVENTS,
        sampled,
        1_280 * 720 * 3,
        log_elapsed.as_secs_f64() * 1_000.0,
        state.retained_bytes(),
    );
}

#[test]
fn projection_uses_full_sensor_resolution_with_bounded_state() {
    let projection = Projection::new(
        validate_geometry(1_280, 720).expect("native rerun test operation"),
        SignalConfig::DEFAULT,
    )
    .expect("native rerun test operation");
    assert_eq!(
        (projection.display_width, projection.display_height),
        (1_280, 720)
    );
    assert_eq!(display_index(0, 0, 1_280, 720, 1_280, 720), 0);
    assert_eq!(
        display_index(1_279, 719, 1_280, 720, 1_280, 720),
        719 * 1_280 + 1_279
    );
    assert!(projection.retained_bytes() <= MAX_PROJECTION_MEMORY_BYTES);
    assert!(
        Projection::estimated_allocation(
            1_280 * 720,
            1_280 * 720,
            SignalConfig::DEFAULT.retained_bytes()
        ) <= MAX_PROJECTION_MEMORY_BYTES
    );

    let full_hd = Projection::new(
        validate_geometry(1_920, 1_080).expect("native rerun test operation"),
        SignalConfig::DEFAULT,
    )
    .expect("native rerun test operation");
    assert_eq!(
        (full_hd.display_width, full_hd.display_height),
        (1_920, 1_080)
    );
    assert!(full_hd.retained_bytes() <= MAX_PROJECTION_MEMORY_BYTES);
    assert!(
        Projection::estimated_allocation(
            3_840 * 2_160,
            3_840 * 2_160,
            SignalConfig::DEFAULT.retained_bytes()
        ) > MAX_PROJECTION_MEMORY_BYTES
    );
    assert!(validate_geometry(3_840, 2_160).is_err());
    eprintln!(
        "NATIVE_RERUN_PROJECTION hd_retained_bytes={} full_hd_retained_bytes={} limit_bytes={}",
        projection.retained_bytes(),
        full_hd.retained_bytes(),
        MAX_PROJECTION_MEMORY_BYTES
    );
}

#[test]
fn full_resolution_rerun_images_and_points_keep_sensor_geometry() {
    let directory = tempfile::tempdir().expect("native rerun test operation");
    let path = directory.path().join("full-resolution.rrd");
    let session = NativeRerun::start_recording(path.clone(), 1_280, 720)
        .expect("native rerun test operation");
    let batch = Arc::new(NativeBatch {
        events: vec![
            NativeEvent {
                t_us: 10_000,
                x: 0,
                y: 0,
                on: true,
            },
            NativeEvent {
                t_us: 10_001,
                x: 1_279,
                y: 0,
                on: false,
            },
            NativeEvent {
                t_us: 10_002,
                x: 0,
                y: 719,
                on: true,
            },
            NativeEvent {
                t_us: 10_003,
                x: 1_279,
                y: 719,
                on: false,
            },
        ],
        triggers: vec![NativeTrigger {
            t_us: 10_000,
            id: 1,
            rising: true,
        }],
        sensor_clock_us: 10_003,
        received_at: Instant::now(),
        health: None,
    });
    let started = Instant::now();
    session.submit(batch);
    assert!(session.wait_for_samples(4, Duration::from_secs(20)));
    let elapsed = started.elapsed();
    let snapshot = session.shutdown();
    assert_eq!(snapshot.recording_state, RecordingState::Finalized);
    assert_eq!(snapshot.phase, Phase::Disabled);
    let rrd_bytes = fs::metadata(&path)
        .expect("native rerun test operation")
        .len();
    let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(std::io::BufReader::new(
        File::open(&path).expect("native rerun test operation"),
    ))
    .expect("native rerun test operation");
    let mut image_formats = BTreeMap::<String, (u32, u32)>::new();
    let mut image_bytes = BTreeMap::<String, usize>::new();
    let mut max_2d = (0.0_f32, 0.0_f32);
    let mut max_3d = (0.0_f32, 0.0_f32);
    for message in decoder {
        let LogMsg::ArrowMsg(store, arrow) = message.expect("native rerun test operation") else {
            continue;
        };
        if store.kind() == re_log_types::StoreKind::Blueprint {
            continue;
        }
        let chunk = re_chunk::Chunk::from_arrow_msg(&arrow).expect("native rerun test operation");
        let entity = chunk.entity_path().to_string();
        for row in chunk
            .iter_component::<rerun::components::ImageFormat>(Image::descriptor_format().component)
        {
            for format in row.iter() {
                image_formats.insert(entity.clone(), (format.0.width, format.0.height));
            }
        }
        for row in chunk
            .iter_component::<rerun::components::ImageBuffer>(Image::descriptor_buffer().component)
        {
            for buffer in row.iter() {
                image_bytes.insert(entity.clone(), buffer.0.len());
            }
        }
        for row in chunk.iter_component::<rerun::components::Position2D>(
            Points2D::descriptor_positions().component,
        ) {
            for position in row.iter() {
                max_2d.0 = max_2d.0.max(position.0[0]);
                max_2d.1 = max_2d.1.max(position.0[1]);
            }
        }
        for row in chunk.iter_component::<rerun::components::Position3D>(
            Points3D::descriptor_positions().component,
        ) {
            for position in row.iter() {
                max_3d.0 = max_3d.0.max(position.0[0]);
                max_3d.1 = max_3d.1.max(position.0[1]);
            }
        }
    }
    for entity in ["/events/activity", "/events/age"] {
        assert_eq!(image_formats[entity], (1_280, 720), "{entity}");
        assert_eq!(image_bytes[entity], 1_280 * 720 * 3, "{entity}");
    }
    assert_eq!(max_2d, (1_279.0, 719.0));
    assert_eq!(max_3d, (1_279.0, 719.0));
    eprintln!(
        "NATIVE_RERUN_FULL_RESOLUTION width=1280 height=720 image_bytes={} log_elapsed_ms={:.3} rrd_bytes={rrd_bytes}",
        1_280 * 720 * 3,
        elapsed.as_secs_f64() * 1_000.0
    );
}

#[test]
fn rrd_writer_failure_is_terminal_and_keeps_the_first_cause() {
    let mut failed = NativeRrdWriter {
        state: RrdWriterState::Failed("disk full".into()),
    };
    failed.reject("late append".into());
    assert_eq!(failed.state.failure(), Some("disk full"));

    let mut finished = NativeRrdWriter {
        state: RrdWriterState::Finished,
    };
    assert_eq!(finished.state.failure(), None);
    finished.reject("data after finish".into());
    assert_eq!(finished.state.failure(), Some("data after finish"));
}
