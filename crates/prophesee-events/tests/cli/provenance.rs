use super::*;
use anyhow::Context;
use native_stream_types::recording_context::{
    CONTEXT_METADATA_NAME, CalibrationStatus, ContextQuantity, ContextUnit, ContextValue,
    LoadingMode, RecordingContext, RecordingIntent,
};
use prophesee_events::provenance::{CompletionClassification, inspect as inspect_provenance};
use std::sync::atomic::AtomicBool;

fn declared_context() -> RecordingContext {
    RecordingContext {
        intent: RecordingIntent::ResearchDeclared,
        loading_mode: LoadingMode::Shear,
        skin_sample: ContextValue::Known("synthetic fixture Ω".into()),
        contact_force: ContextValue::Known(ContextQuantity {
            value: 12.5,
            unit: ContextUnit::RawCounts,
        }),
        contact_timing: ContextValue::NotApplicable,
        calibration_status: CalibrationStatus::Uncalibrated,
        ..Default::default()
    }
}

fn metadata_record(name: &str, fields: &[(String, String)]) -> Vec<u8> {
    fn text(bytes: &mut Vec<u8>, value: &str) {
        bytes.extend_from_slice(&(value.len() as u32).to_le_bytes());
        bytes.extend_from_slice(value.as_bytes());
    }
    let mut body = Vec::new();
    text(&mut body, name);
    let mut map = Vec::new();
    for (key, value) in fields {
        text(&mut map, key);
        text(&mut map, value);
    }
    body.extend_from_slice(&(map.len() as u32).to_le_bytes());
    body.extend_from_slice(&map);
    let mut record = vec![op::METADATA];
    record.extend_from_slice(&(body.len() as u64).to_le_bytes());
    record.extend_from_slice(&body);
    record
}

fn insert_metadata(source: &Path, output: &Path, metadata: &[u8]) -> anyhow::Result<()> {
    let mut bytes = fs::read(source).context("read metadata fixture source")?;
    let (offset, _) = top_level_record_offset(&bytes, op::DATA_END)
        .context("find data-end record in metadata fixture")?;
    bytes
        .get_mut(offset + 9..offset + 13)
        .context("metadata fixture data-end CRC bounds")?
        .fill(0);
    bytes.splice(offset..offset, metadata.iter().copied());
    fs::write(output, bytes).context("write metadata fixture")?;
    Ok(())
}

#[test]
fn provenance_inspection_reads_authoritative_context_and_exact_configuration_from_writer()
-> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("provenance-inspection")?;
    let (state, capabilities) = recording_snapshot_packets()?;
    let mut configuration =
        native_configuration_with_snapshots(Some(state.clone()), Some(capabilities.clone()));
    let expected_context = declared_context();
    configuration
        .set_recording_context(&expected_context)
        .context("set recording context on fixture configuration")?;
    let input = scratch.path().join("source.mcap");
    let (events, triggers) = production_records((1 << 63) + 123_456);
    record_native_with_configuration(
        &input,
        device(),
        events.clone(),
        triggers.clone(),
        &configuration,
    )?;
    let original = fs::read(&input).context("read provenance fixture source")?;
    let modified = input
        .metadata()
        .context("stat provenance fixture source")?
        .modified()
        .context("read provenance fixture source mtime")?;
    let actual = inspect_provenance(&input, &AtomicBool::new(false))
        .context("inspect authoritative provenance")?;
    assert_eq!(
        actual.path,
        input
            .canonicalize()
            .context("canonicalize provenance fixture")?
    );
    assert_eq!(actual.recording_context, Some(expected_context.clone()));
    assert_eq!(actual.configuration_state_packet.as_ref(), Some(&state));
    assert_eq!(
        actual.device_capabilities_packet.as_ref(),
        Some(&capabilities)
    );
    let metadata = actual
        .configuration_metadata
        .as_ref()
        .context("configuration metadata")?;
    assert_eq!(
        metadata
            .get("configuration_state_sha256")
            .context("configuration_state_sha256")?,
        &snapshot_sha256(&state)
    );
    assert_eq!(
        metadata
            .get("device_capabilities_sha256")
            .context("device_capabilities_sha256")?,
        &snapshot_sha256(&capabilities)
    );
    assert_eq!(
        actual
            .bench_metadata
            .as_ref()
            .context("bench metadata")?
            .get("source_kind")
            .context("source_kind metadata")?
            .as_str(),
        "synthetic"
    );
    assert_eq!(actual.completion, CompletionClassification::Verified);
    assert_eq!(actual.event_count, events.len() as u64);
    assert_eq!(actual.trigger_count, triggers.len() as u64);
    assert_eq!(actual.source_sha256, snapshot_sha256(&original));
    assert!(
        actual
            .notices
            .iter()
            .any(|notice| notice.contains("operator declarations"))
    );
    assert!(
        !actual
            .notices
            .iter()
            .any(|notice| notice.contains("legacy_unknown"))
    );
    assert_eq!(
        fs::read(&input).context("reread provenance source")?,
        original
    );
    assert_eq!(
        input
            .metadata()
            .context("restat provenance fixture source")?
            .modified()
            .context("reread provenance source mtime")?,
        modified
    );
    Ok(())
}

#[test]
fn provenance_absent_context_stays_none_even_with_legacy_bench_declarations() -> anyhow::Result<()>
{
    let scratch = ScratchDirectory::new("provenance-legacy")?;
    let base = scratch.path().join("legacy.mcap");
    let (events, triggers) = production_records(0);
    write_fixture_mcap(&base, &events, &triggers, false, "legacy")?;
    let input = scratch.path().join("bench.mcap");
    let bench = vec![
        ("research_trial".into(), "True".into()),
        ("skin_sample".into(), "legacy declaration".into()),
    ];
    insert_metadata(&base, &input, &metadata_record("bench", &bench))?;
    for path in [&base, &input] {
        let actual = inspect_provenance(path, &AtomicBool::new(false))
            .context("inspect absent-context provenance")?;
        assert_eq!(actual.recording_context, None);
        assert_eq!(actual.configuration_metadata, None);
        assert_eq!(actual.configuration_state_packet, None);
        assert_eq!(actual.device_capabilities_packet, None);
        assert_eq!(actual.completion, CompletionClassification::LegacyUnknown);
        assert_eq!(actual.event_count, events.len() as u64);
        assert_eq!(actual.trigger_count, triggers.len() as u64);
        assert!(
            actual
                .notices
                .iter()
                .any(|notice| notice.contains("context is absent"))
        );
    }
    let actual = inspect_provenance(&input, &AtomicBool::new(false))
        .context("inspect legacy bench provenance")?;
    assert_eq!(actual.bench_metadata, Some(bench.into_iter().collect()));
    Ok(())
}

#[test]
fn provenance_malformed_or_duplicate_context_fails_all_native_readers() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("provenance-invalid-context")?;
    let base = scratch.path().join("base.mcap");
    let (events, triggers) = production_records(0);
    write_fixture_mcap(&base, &events, &triggers, false, "context-validation")?;
    let valid = declared_context()
        .metadata()
        .context("build valid recording context metadata")?;
    let mut cases = Vec::new();
    for (label, key, value, expected) in [
        ("schema", "schema_version", "2".to_string(), "schema"),
        (
            "unit",
            "contact_force.unit",
            "s".to_string(),
            "incompatible unit",
        ),
        (
            "nonfinite",
            "contact_force.value",
            "NaN".to_string(),
            "finite",
        ),
        (
            "oversize",
            "skin_sample.value",
            "x".repeat(513),
            "512 bytes",
        ),
    ] {
        let mut fields = valid.clone();
        fields.insert(key.into(), value);
        cases.push((
            label,
            metadata_record(
                CONTEXT_METADATA_NAME,
                &fields.into_iter().collect::<Vec<_>>(),
            ),
            expected,
        ));
    }
    let mut missing = valid.clone();
    missing.remove("intent");
    cases.push((
        "missing",
        metadata_record(
            CONTEXT_METADATA_NAME,
            &missing.into_iter().collect::<Vec<_>>(),
        ),
        "26",
    ));
    let mut extra = valid.clone();
    extra.insert("extra".into(), "invalid".into());
    cases.push((
        "extra",
        metadata_record(
            CONTEXT_METADATA_NAME,
            &extra.into_iter().collect::<Vec<_>>(),
        ),
        "26 fields",
    ));
    let mut duplicate_fields = vec![("intent".into(), "bench".into())];
    duplicate_fields.extend(valid.clone());
    cases.push((
        "duplicate-field",
        metadata_record(CONTEXT_METADATA_NAME, &duplicate_fields),
        "duplicate field",
    ));
    let record = metadata_record(
        CONTEXT_METADATA_NAME,
        &valid.into_iter().collect::<Vec<_>>(),
    );
    cases.push((
        "duplicate-record",
        [record.clone(), record].concat(),
        "multiple recording_context",
    ));
    for (label, records, expected) in cases {
        let input = scratch.path().join(format!("{label}.mcap"));
        insert_metadata(&base, &input, &records)?;
        let original = fs::read(&input).context("read invalid context fixture")?;
        let error = expect_err(
            inspect_provenance(&input, &AtomicBool::new(false)),
            "malformed recording context must be rejected",
        )?;
        assert!(error.to_string().contains(expected), "{label}: {error}");
        assert!(assert_failure(&inspect(&input)?, label).contains(expected));
        for command in ["export", "observe", "analyze"] {
            let output = scratch.path().join(format!("{label}-{command}"));
            let result = run_cli(&[
                command.as_ref(),
                input.as_os_str(),
                "--output".as_ref(),
                output.as_os_str(),
            ])?;
            assert!(assert_failure(&result, label).contains(expected));
            assert!(
                !output.exists(),
                "{label}/{command} published invalid provenance"
            );
        }
        assert_eq!(
            fs::read(input).context("reread invalid context fixture")?,
            original
        );
    }
    Ok(())
}

#[test]
fn provenance_bench_limits_and_complete_source_crcs_are_enforced() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("provenance-bounds-crcs")?;
    let base = scratch.path().join("base.mcap");
    let (events, triggers) = production_records(0);
    write_fixture_mcap(&base, &events, &triggers, false, "bench-bounds")?;
    for (label, fields, expected) in [
        (
            "fields",
            (0..65)
                .map(|index| (format!("key{index}"), "value".into()))
                .collect::<Vec<_>>(),
            "64 fields",
        ),
        (
            "text",
            vec![("skin_sample".into(), "x".repeat(4097))],
            "4096 bytes",
        ),
        (
            "bytes",
            (0..33)
                .map(|index| (format!("key{index}"), "x".repeat(4096)))
                .collect(),
            "131072-byte",
        ),
        (
            "duplicate",
            vec![
                ("research_trial".into(), "False".into()),
                ("research_trial".into(), "True".into()),
            ],
            "duplicate field",
        ),
    ] {
        let input = scratch.path().join(format!("{label}.mcap"));
        insert_metadata(&base, &input, &metadata_record("bench", &fields))?;
        let error = expect_err(
            inspect_provenance(&input, &AtomicBool::new(false)),
            "oversized or duplicate bench metadata must be rejected",
        )?;
        assert!(error.to_string().contains(expected), "{label}: {error}");
    }
    let native = scratch.path().join("native.mcap");
    record_native(&native, events, triggers)?;
    for opcode in [op::DATA_END, op::FOOTER] {
        let input = scratch.path().join(format!("crc-{opcode}.mcap"));
        corrupt_record_checksum(&native, &input, opcode)?;
        let error = expect_err(
            inspect_provenance(&input, &AtomicBool::new(false)),
            "damaged trailing record checksum must be rejected",
        )?;
        assert!(error.to_string().to_lowercase().contains("crc"), "{error}");
    }
    let input = scratch.path().join("chunk-crc.mcap");
    corrupt_first_chunk_crc(&native, &input)?;
    let error = expect_err(
        inspect_provenance(&input, &AtomicBool::new(false)),
        "damaged chunk checksum must be rejected",
    )?;
    assert!(error.to_string().to_lowercase().contains("crc"), "{error}");
    Ok(())
}

#[test]
fn provenance_rejects_directory_and_fifo_without_waiting_for_a_writer() -> anyhow::Result<()> {
    let scratch = ScratchDirectory::new("provenance-nonregular")?;
    let cancelled = AtomicBool::new(false);
    let error = expect_err(
        inspect_provenance(scratch.path(), &cancelled),
        "directory source must be rejected",
    )?;
    assert!(error.to_string().contains("regular file"));
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let fifo = scratch.path().join("pipe.mcap");
        let name =
            std::ffi::CString::new(fifo.as_os_str().as_bytes()).context("fifo path bytes")?;
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let error = expect_err(
            inspect_provenance(&fifo, &cancelled),
            "fifo source must be rejected",
        )?;
        assert!(error.to_string().contains("regular file"));
        let link = scratch.path().join("pipe-link.mcap");
        std::os::unix::fs::symlink(&fifo, &link).context("create fifo symlink")?;
        let error = expect_err(
            inspect_provenance(&link, &cancelled),
            "fifo symlink source must be rejected",
        )?;
        assert!(error.to_string().contains("regular file"));
    }
    Ok(())
}
