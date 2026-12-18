use super::*;
use anyhow::Context;
use prophesee_events::signals::{SIGNAL_GRID_COLUMNS, SIGNAL_GRID_ROWS};

const SIGNAL_BALANCE_SCALE: usize = 4;

fn signal_fixture(path: &Path) -> anyhow::Result<()> {
    let events = (0..2_000_u64)
        .map(|index| NativeEvent {
            t_us: 1_000_000 + index * 1_000,
            x: if index.is_multiple_of(2) { 50 } else { 10 },
            y: 32,
            on: index.is_multiple_of(2),
        })
        .collect::<Vec<_>>();
    signal_fixture_with_events(path, &events)
}

fn signal_fixture_with_events(path: &Path, events: &[NativeEvent]) -> anyhow::Result<()> {
    let file = File::create(path).context("create signal fixture file")?;
    let mut writer = McapWriter::with_options(file, WriteOptions::new())
        .context("create signal fixture MCAP")?;
    let schema = writer
        .add_schema(EVENT_SCHEMA_NAME, "speckle-bin-v1", EVENT_SCHEMA_DATA)
        .context("register signal fixture event schema")?;
    let channel = writer
        .add_channel(schema, "/events", "speckle-bin-v1", &BTreeMap::new())
        .context("register signal fixture event channel")?;
    writer
        .attach(&Attachment {
            log_time: 1,
            create_time: 1,
            name: "device.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(device_attachment_bytes(64, 64)),
        })
        .context("attach signal fixture device geometry")?;
    for (sequence, batch) in events.chunks(200).enumerate() {
        let first = batch.first().context("signal fixture event batch")?;
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id: channel,
                    sequence: sequence as u32,
                    log_time: first.t_us,
                    publish_time: first.t_us,
                },
                &encode_event_batch(batch)?,
            )
            .context("write signal fixture event batch")?;
    }
    writer.finish().context("finalize signal fixture MCAP")?;
    Ok(())
}

fn source_digest(path: &Path) -> anyhow::Result<[u8; 32]> {
    let bytes = fs::read(path).context("read signal source for digest")?;
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    Ok(digest)
}

fn read_rrd_entity_rows(output: &Path, entity: &str) -> anyhow::Result<usize> {
    use rerun::log::LogMsg;

    let file = fs::File::open(output).context("open rerun signal output")?;
    let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(std::io::BufReader::new(file))
        .context("decode rerun signal output")?;
    let mut rows = 0;
    for message in decoder {
        let LogMsg::ArrowMsg(_, arrow) = message.context("decode rerun signal message")? else {
            continue;
        };
        let chunk =
            rerun::log::Chunk::from_arrow_msg(&arrow).context("decode rerun signal chunk")?;
        if chunk.entity_path().to_string() == format!("/{entity}") {
            rows += chunk.num_rows();
        }
    }
    Ok(rows)
}

#[test]
fn analysis_publishes_derived_polarity_signal_without_changing_source() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("signal-entities")?;
    let input = scratch.path().join("signal.mcap");
    signal_fixture(&input)?;
    let digest_before = source_digest(&input)?;
    let output = scratch.path().join("signal.rrd");
    let result = analyze_cli(&input, &output, &[])?;
    assert_success(&result, "analyze derived polarity signal");
    assert_eq!(
        source_digest(&input)?,
        digest_before,
        "analysis changed the primary MCAP"
    );

    let expected_bytes =
        SIGNAL_GRID_COLUMNS * SIGNAL_GRID_ROWS * SIGNAL_BALANCE_SCALE * SIGNAL_BALANCE_SCALE * 3;
    let image_lengths = read_rrd_image_lengths(&output, "signals/field/balance")?;
    assert!(
        image_lengths.contains(&expected_bytes),
        "missing {expected_bytes}-byte balance image; observed {image_lengths:?}"
    );

    let status = read_rrd_entity_text(&output, "signals/status")?;
    assert!(
        status.contains("signal window complete"),
        "signal status lacks a complete window: {status}"
    );
    assert!(
        status.contains("dipole_px="),
        "signal status lacks a dipole: {status}"
    );
    assert!(
        status.contains("not force, calibrated displacement or shear direction"),
        "signal status lacks its interpretation boundary: {status}"
    );
    assert!(
        status.contains("gradient_mean_balance_per_cell="),
        "signal status lacks the polarity gradient: {status}"
    );
    assert!(
        read_rrd_entity_rows(&output, "signals/field/gradient")? > 0,
        "missing polarity-gradient arrow field"
    );

    let dipole = rerun_entity_text(&output, "signals/temporal/dipole_x_px")?;
    assert!(
        dipole.contains("dipole_x_px"),
        "missing scalar entity for dipole x: {dipole}"
    );

    let verify = run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()])?;
    assert_success(&verify, "Rerun verify of signal analysis output");
    Ok(())
}

#[test]
fn analysis_applies_explicit_signal_window_bin_and_grid() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("signal-config")?;
    let input = scratch.path().join("signal-config.mcap");
    signal_fixture(&input)?;
    let digest_before = source_digest(&input)?;
    let output = scratch.path().join("signal-config.rrd");
    let result = analyze_cli(
        &input,
        &output,
        &[
            "--signal-window-us".as_ref(),
            "200000".as_ref(),
            "--signal-bin-us".as_ref(),
            "20000".as_ref(),
            "--signal-grid".as_ref(),
            "16x9".as_ref(),
        ],
    )?;
    assert_success(&result, "analyze explicit signal configuration");
    assert_eq!(
        source_digest(&input)?,
        digest_before,
        "configured analysis changed the primary MCAP"
    );

    let expected_bytes = 16 * 9 * SIGNAL_BALANCE_SCALE * SIGNAL_BALANCE_SCALE * 3;
    let image_lengths = read_rrd_image_lengths(&output, "signals/field/balance")?;
    assert!(
        image_lengths.contains(&expected_bytes),
        "missing {expected_bytes}-byte configured balance image; observed {image_lengths:?}"
    );

    let info = read_rrd_entity_text(&output, "signals/info")?;
    for expected in [
        "Signal window 200 ms (200000 µs)",
        "10 sensor-time bins of 20 ms (20000 µs)",
        "16×9 cell grid",
    ] {
        assert!(
            info.contains(expected),
            "signals/info lacked {expected}: {info}"
        );
    }
    let status = read_rrd_entity_text(&output, "signals/status")?;
    assert!(
        status.contains("window_us=200000") && status.contains("bin_us=20000"),
        "signal status lacked the configured window and bin: {status}"
    );
    assert!(
        status.contains("grid=16×9 cells"),
        "signal status lacked the configured grid: {status}"
    );
    let verify = run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()])?;
    assert_success(&verify, "Rerun verify of configured signal output");
    Ok(())
}

#[test]
fn analysis_rejects_incompatible_signal_configuration() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("signal-invalid")?;
    let input = scratch.path().join("signal-invalid.mcap");
    signal_fixture(&input)?;
    let output = scratch.path().join("signal-invalid.rrd");
    let result = analyze_cli(
        &input,
        &output,
        &[
            "--signal-window-us".as_ref(),
            "100000".as_ref(),
            "--signal-bin-us".as_ref(),
            "30000".as_ref(),
        ],
    )?;
    let error = assert_failure(&result, "analyze incompatible signal configuration");
    assert!(
        error.contains("invalid signal configuration") && error.contains("whole number"),
        "unexpected signal configuration error: {error}"
    );
    assert!(!output.exists());
    Ok(())
}

#[test]
fn analysis_marks_configured_incomplete_window_after_a_stream_gap() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("signal-gap")?;
    let input = scratch.path().join("signal-gap.mcap");
    let mut events = (0..500_u64)
        .map(|index| NativeEvent {
            t_us: 1_000_000 + index * 1_000,
            x: if index.is_multiple_of(2) { 50 } else { 10 },
            y: 32,
            on: index.is_multiple_of(2),
        })
        .collect::<Vec<_>>();
    events.extend((0..500_u64).map(|index| NativeEvent {
        t_us: 1_800_000 + index * 1_000,
        x: if index.is_multiple_of(2) { 50 } else { 10 },
        y: 32,
        on: index.is_multiple_of(2),
    }));
    signal_fixture_with_events(&input, &events)?;
    let digest_before = source_digest(&input)?;
    let output = scratch.path().join("signal-gap.rrd");
    let result = analyze_cli(
        &input,
        &output,
        &[
            "--signal-window-us".as_ref(),
            "100000".as_ref(),
            "--signal-bin-us".as_ref(),
            "10000".as_ref(),
        ],
    )?;
    assert_success(&result, "analyze signal gap");
    assert_eq!(
        source_digest(&input)?,
        digest_before,
        "gap analysis changed the primary MCAP"
    );
    let status = read_rrd_entity_text(&output, "signals/status")?;
    assert!(
        status.contains("signal window incomplete"),
        "gap did not produce an incomplete signal window: {status}"
    );
    assert!(
        status.contains("window_us=100000") && status.contains("bin_us=10000"),
        "incomplete status lacked the configured window and bin: {status}"
    );
    assert!(
        status.contains("direction and balance unavailable"),
        "incomplete status published direction or balance: {status}"
    );
    Ok(())
}
