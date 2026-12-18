use capture_sim::supervisor::SupervisorFault;
use capture_sim::{
    AcquisitionFault, FaultSpec, RunOutcome, ScenarioId, ScenarioPlan, SimSeed, TraceHash,
    run_scenario,
};
use sha2::{Digest, Sha256};

fn test_error(message: impl Into<String>) -> Box<dyn std::error::Error> {
    Box::new(std::io::Error::other(message.into()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn field(output: &str, key: &str) -> Result<String, Box<dyn std::error::Error>> {
    let prefix = format!("{key}=");
    output
        .lines()
        .find_map(|line| line.strip_prefix(&prefix).map(str::to_owned))
        .ok_or_else(|| test_error(format!("missing field {key} in output:\n{output}")))
}

fn token_field(line: &str, key: &str) -> Result<String, Box<dyn std::error::Error>> {
    let prefix = format!("{key}=");
    line.split_whitespace()
        .find_map(|token| token.strip_prefix(&prefix).map(str::to_owned))
        .ok_or_else(|| test_error(format!("missing token {key} in line: {line}")))
}

fn assert_deterministic(
    seed: u64,
    plan: &ScenarioPlan,
) -> Result<capture_sim::RunReport, Box<dyn std::error::Error>> {
    let first = run_scenario(SimSeed::new(seed), plan)?;
    let second = run_scenario(SimSeed::new(seed), plan)?;
    assert_eq!(
        first.outcome,
        RunOutcome::Passed,
        "scenario {} plan fault seed {seed}: {}",
        plan.scenario.name(),
        first.render_report()
    );
    assert_eq!(second.outcome, RunOutcome::Passed);
    assert_eq!(first.trace.bytes, second.trace.bytes);
    assert_eq!(first.trace.hash, second.trace.hash);
    assert_eq!(first.output, second.output);
    assert_eq!(first.output_hash, second.output_hash);
    assert_eq!(first.replay_command, second.replay_command);
    assert_eq!(
        first.trace.hash,
        TraceHash::from_hex(&sha256_hex(&first.trace.bytes))?
    );
    assert_eq!(
        first.output_hash.to_hex(),
        sha256_hex(&first.output),
        "output hash mismatch"
    );
    assert_eq!(first.trace.hash.to_hex(), sha256_hex(&first.trace.bytes));
    assert!(first.steps > 0);
    assert!(first.kernel.pending == 0);
    Ok(first)
}

fn plan_with_fault(scenario: ScenarioId, fault: FaultSpec) -> ScenarioPlan {
    let mut plan = ScenarioPlan::default_for(scenario);
    plan.faults.push(fault);
    plan
}

#[test]
fn acquisition_default_recording_replays_exactly_and_covers_every_channel()
-> Result<(), Box<dyn std::error::Error>> {
    let plan = ScenarioPlan::default_for(ScenarioId::AcquisitionRecording);
    for seed in [1_u64, 7, 42] {
        let report = assert_deterministic(seed, &plan)?;
        let output = String::from_utf8(report.output.clone())?;
        let trace = String::from_utf8(report.trace.bytes.clone())?;
        assert!(output.contains("scenario=acquisition_recording"));
        assert_eq!(field(&output, "seed")?, seed.to_string());
        assert_eq!(field(&output, "camera_opens")?, "1");
        assert_eq!(field(&output, "camera_reconnects")?, "0");
        assert_eq!(field(&output, "camera_retries")?, "0");
        assert_eq!(field(&output, "camera_topology_closes")?, "0");
        assert_eq!(field(&output, "camera_ambiguities")?, "0");
        assert_eq!(field(&output, "camera_ambiguity_resolutions")?, "0");
        assert_eq!(field(&output, "camera_ambiguity_rejections")?, "0");
        assert_eq!(field(&output, "camera_stale_probes_rejected")?, "0");
        assert_eq!(field(&output, "camera_retry_deadline_noops")?, "0");
        assert_eq!(field(&output, "camera_retry_backoff_ns")?, "0");
        assert_eq!(field(&output, "config_readbacks")?, "1");
        assert_eq!(field(&output, "session_reopens")?, "1");
        assert_eq!(field(&output, "start_rejections")?, "1");
        assert_eq!(field(&output, "clock_regressions")?, "0");
        assert_eq!(field(&output, "invalid_batches")?, "0");
        assert_eq!(field(&output, "decode_errors")?, "0");
        assert_eq!(field(&output, "protocol_overflows")?, "0");
        assert_eq!(field(&output, "queue_overflow_aborts")?, "0");
        assert!(
            field(&output, "hot_pixel_candidates")?
                .parse::<u64>()?
                >= 1
        );
        assert!(
            field(&output, "hot_pixel_packet_bytes")?
                .parse::<u64>()?
                > 0
        );
        assert!(field(&output, "preview_frames")?.parse::<u64>()? >= 1);
        assert_eq!(field(&output, "preview_skipped")?, "0");
        assert_eq!(field(&output, "preview_failures_recovered")?, "0");
        assert_eq!(field(&output, "rerun_skipped_batches")?, "0");
        assert_eq!(field(&output, "rerun_failures_recovered")?, "0");
        assert!(
            field(&output, "rerun_sampled_events")?
                .parse::<u64>()?
                > 0
        );
        let admitted_events: u64 = field(&output, "admitted_events")?.parse()?;
        let admitted_triggers: u64 = field(&output, "admitted_triggers")?.parse()?;
        let admitted_piezo: u64 = field(&output, "admitted_piezo")?.parse()?;
        assert!(admitted_events > 0);
        assert!(admitted_triggers > 0);
        assert!(admitted_piezo > 0);
        assert_eq!(
            field(&output, "derived_events")?,
            admitted_events.to_string()
        );
        assert_eq!(
            field(&output, "derived_triggers")?,
            admitted_triggers.to_string()
        );
        assert_eq!(field(&output, "derived_piezo")?, admitted_piezo.to_string());
        assert_eq!(
            field(&output, "raw_blocks_admitted")?,
            field(&output, "raw_blocks_written")?
        );
        assert_eq!(field(&output, "raw_complete")?, "1");
        assert_eq!(field(&output, "derived_complete")?, "1");
        assert_eq!(field(&output, "recording_lifecycle")?, "completed");
        assert_eq!(field(&output, "raw_phase")?, "complete");
        assert_eq!(field(&output, "derived_phase")?, "complete");
        assert_eq!(field(&output, "derived_recovery_attempts")?, "0");
        assert_eq!(field(&output, "raw_durable")?, "1");
        assert_eq!(field(&output, "derived_durable")?, "1");
        assert_eq!(field(&output, "derived_markers_present")?, "0");
        assert_eq!(field(&output, "failed_channels")?, "0");
        assert_eq!(field(&output, "failed_channel_names")?, "");
        assert_eq!(field(&output, "faults_applied")?, "0");
        assert_eq!(field(&output, "faults_observed")?, "0");
        assert_eq!(field(&output, "faults_recovered")?, "0");
        assert_eq!(field(&output, "storage_injected_faults")?, "0");
        assert_eq!(field(&output, "storage_open_handles")?, "0");
        assert!(field(&output, "storage_operations")?.parse::<u64>()? > 0);
        assert!(
            field(&output, "camera_decoded_blocks")?
                .parse::<u64>()?
                > 0
        );
        assert!(
            field(&output, "camera_polled_events")?
                .parse::<u64>()?
                > 0
        );
        assert!(
            field(&output, "camera_configuration_updates")?
                .parse::<u64>()?
                >= 1
        );
        assert!(field(&output, "piezo_waits")?.parse::<u64>()? > 0);
        assert!(field(&output, "piezo_waited_ns")?.parse::<u64>()? > 0);
        assert!(field(&output, "piezo_link_writes")?.parse::<u64>()? >= 3);
        assert!(
            field(&output, "piezo_spool_samples")?
                .parse::<u64>()?
                > 0
        );
        assert_eq!(field(&output, "queue_pending_bytes")?, "0");
        assert_eq!(field(&output, "queue_items")?, "0");

        for expected in [
            "capture-sim-trace 1",
            "scenario=acquisition_recording",
            "acquisition actor=501 event=camera action=enumerate",
            "event=camera action=enumerated",
            "event=camera action=opening",
            "event=camera action=opened",
            "event=configuration decision=begin_sensor_apply",
            "event=configuration decision=driver_call_returned",
            "event=configuration decision=reopened_readback",
            "event=hot_pixel status=running",
            "event=hot_pixel status=completed",
            "event=hot_pixel status=rejected",
            "event=batch",
            "outcome=accepted recorded=1",
            "event=piezo",
            "outcome=raw_queued",
            "event=recording state=starting",
            "event=recording state=recording",
            "event=recording state=flushing",
            "event=recording state=completed",
            "event=preview state=live",
            "event=preview state=paused",
            "event=preview state=frame",
            "event=rerun state=connecting",
            "event=rerun state=connected",
            "event=rerun state=disabled",
            "event=finalize",
            "event=shutdown",
        ] {
            assert!(
                trace.contains(expected),
                "trace missing {expected}:\n{trace}"
            );
        }
        for unexpected in [
            "outcome=rejected_clock_regression",
            "event=camera action=hotplug_detached",
            "event=camera action=session_closed",
            "event=camera action=reopened",
            "event=camera action=retry_scheduled",
            "event=camera action=failed_closed",
            "event=configuration decision=rejected_invalid",
            "event=configuration decision=rejected_stale_generation",
            "event=configuration decision=rejected_stale_ticket",
            "event=configuration decision=quarantined",
            "event=channel",
            "event=fault ",
            "fault_injected",
        ] {
            assert!(
                !trace.contains(unexpected),
                "baseline trace unexpectedly contains {unexpected}:\n{trace}"
            );
        }
        let finalize_index = trace
            .find("event=finalize")
            .ok_or_else(|| test_error("baseline trace missing event=finalize"))?;
        let shutdown_index = trace
            .find("event=shutdown")
            .ok_or_else(|| test_error("baseline trace missing event=shutdown"))?;
        let recording_completed = trace
            .rfind("event=recording state=completed")
            .ok_or_else(|| test_error("baseline trace missing recording completed"))?;
        assert!(recording_completed < finalize_index);
        assert!(finalize_index < shutdown_index);

        for line in trace.lines().filter(|line| line.contains("event=bounds")) {
            let bytes: u64 = token_field(line, "bytes")?.parse()?;
            let byte_limit: u64 = token_field(line, "byte_limit")?.parse()?;
            let count: u64 = token_field(line, "count")?.parse()?;
            let count_limit: u64 = token_field(line, "count_limit")?.parse()?;
            assert!(bytes <= byte_limit, "{line}");
            assert!(count <= count_limit, "{line}");
        }
    }
    Ok(())
}

#[test]
fn acquisition_fault_matrix_covers_typed_faults_and_isolation()
-> Result<(), Box<dyn std::error::Error>> {
    let baseline_plan = ScenarioPlan::default_for(ScenarioId::AcquisitionRecording);
    let baseline_report = assert_deterministic(9, &baseline_plan)?;
    let baseline_output = String::from_utf8(baseline_report.output.clone())?;
    let baseline_trace = String::from_utf8(baseline_report.trace.bytes.clone())?;
    assert_eq!(field(&baseline_output, "faults_applied")?, "0");
    assert_eq!(field(&baseline_output, "faults_observed")?, "0");
    assert_eq!(field(&baseline_output, "faults_recovered")?, "0");
    for fault in AcquisitionFault::ALL {
        let plan = plan_with_fault(
            ScenarioId::AcquisitionRecording,
            FaultSpec::Acquisition {
                ordinal: fault.ordinal(),
                fault,
            },
        );
        let report = assert_deterministic(9, &plan)?;
        let output = String::from_utf8(report.output.clone())?;
        let trace = String::from_utf8(report.trace.bytes.clone())?;
        assert_ne!(
            output,
            baseline_output,
            "fault {} did not change output",
            fault.name()
        );
        assert_ne!(
            trace,
            baseline_trace,
            "fault {} did not change trace",
            fault.name()
        );
        assert_eq!(field(&output, "faults_applied")?, "1");
        assert_eq!(field(&output, "faults_observed")?, "1");
        assert_eq!(field(&output, "faults_recovered")?, "1");
        assert!(trace.contains("fault_injected kind=acquisition_fault"));
        assert!(trace.contains(&format!("event=fault fault={} recovered=1", fault.name())));
        assert_eq!(trace.matches("event=fault ").count(), 1);
        assert_eq!(field(&output, "storage_open_handles")?, "0");
        let expected_storage_faults = match fault {
            AcquisitionFault::StorageStartFailure
            | AcquisitionFault::StorageDerivedFailure
            | AcquisitionFault::StoragePiezoFailure
            | AcquisitionFault::StorageRawFailure => "1",
            AcquisitionFault::StorageMcapFinishFailure => "2",
            _ => "0",
        };
        assert_eq!(
            field(&output, "storage_injected_faults")?,
            expected_storage_faults
        );
        match fault {
            AcquisitionFault::HotplugDisconnect => {
                assert!(field(&output, "camera_reconnects")?.parse::<u64>()? >= 1);
                assert!(field(&output, "camera_opens")?.parse::<u64>()? >= 2);
                assert_eq!(field(&output, "camera_retries")?, "0");
                assert_eq!(field(&output, "camera_topology_closes")?, "1");
                assert_eq!(field(&output, "camera_ambiguities")?, "1");
                assert_eq!(field(&output, "camera_ambiguity_resolutions")?, "1");
                assert_eq!(field(&output, "camera_ambiguity_rejections")?, "2");
                assert_eq!(field(&output, "camera_stale_probes_rejected")?, "1");
                assert_eq!(field(&output, "raw_complete")?, "1");
                assert_eq!(field(&output, "derived_complete")?, "1");
                assert_eq!(field(&output, "derived_markers_present")?, "0");
                assert!(trace.contains("event=camera action=hotplug_detached"));
                assert!(trace.contains("event=camera action=session_closed"));
                assert!(trace.contains("event=camera action=reopened"));
                assert!(trace.contains("event=camera action=enumerated"));
                assert!(trace.contains("devices=2"));
                assert!(trace.contains("event=camera action=opening"));
                assert!(trace.contains("event=camera action=opened"));
            }
            AcquisitionFault::UsbBusy => {
                assert!(field(&output, "camera_retries")?.parse::<u64>()? >= 1);
                assert_eq!(field(&output, "camera_opens")?, "1");
                assert_eq!(field(&output, "camera_reconnects")?, "0");
                assert_eq!(field(&output, "camera_retry_backoff_ns")?, "100000000");
                assert_eq!(field(&output, "camera_retry_deadline_noops")?, "1");
                assert_eq!(field(&output, "camera_ambiguities")?, "0");
                assert!(trace.contains("event=camera action=retry_scheduled"));
                assert!(trace.contains("event=camera action=retry_recovered"));
            }
            AcquisitionFault::EnumerationFailed => {
                assert!(trace.contains("event=camera action=failed_closed"));
                assert_eq!(field(&output, "camera_opens")?, "1");
                assert_eq!(field(&output, "camera_retries")?, "0");
                assert!(!trace.contains("event=camera action=retry_scheduled"));
            }
            AcquisitionFault::BadConfiguration => {
                assert!(trace.contains("event=configuration decision=rejected_invalid"));
                assert!(!trace.contains("event=configuration decision=quarantined"));
                assert!(field(&output, "config_readbacks")?.parse::<u64>()? >= 1);
                assert!(field(&output, "session_reopens")?.parse::<u64>()? >= 1);
            }
            AcquisitionFault::ConfigurationStaleTicket => {
                assert!(trace.contains("event=configuration decision=rejected_stale_generation"));
                assert!(trace.contains("event=configuration decision=rejected_stale_ticket"));
                assert!(trace.contains("event=configuration decision=quarantined"));
                assert!(trace.contains("event=configuration decision=reopened_readback"));
                assert!(!trace.contains("event=configuration decision=rejected_invalid"));
                assert!(field(&output, "config_readbacks")?.parse::<u64>()? >= 1);
                assert!(field(&output, "session_reopens")?.parse::<u64>()? >= 1);
            }
            AcquisitionFault::ProtocolOverflow => {
                assert!(field(&output, "protocol_overflows")?.parse::<u64>()? >= 1);
                assert!(field(&output, "clock_regressions")?.parse::<u64>()? >= 1);
                assert_eq!(field(&output, "decode_errors")?, "0");
            }
            AcquisitionFault::DecodeError => {
                assert!(field(&output, "decode_errors")?.parse::<u64>()? >= 1);
                assert_eq!(field(&output, "protocol_overflows")?, "0");
            }
            AcquisitionFault::QueueOverflow => {
                assert_eq!(field(&output, "queue_overflow_aborts")?, "1");
                assert_eq!(field(&output, "raw_complete")?, "1");
                assert_eq!(field(&output, "derived_complete")?, "1");
                assert_eq!(field(&output, "derived_recovery_attempts")?, "1");
                assert_eq!(field(&output, "raw_durable")?, "1");
                assert_eq!(field(&output, "derived_durable")?, "1");
                assert_eq!(field(&output, "derived_markers_present")?, "0");
                assert_eq!(field(&output, "failed_channels")?, "0");
                assert_eq!(field(&output, "failed_channel_names")?, "");
                assert_eq!(
                    field(&output, "raw_blocks_admitted")?,
                    field(&output, "raw_blocks_written")?
                );
                assert_eq!(
                    field(&output, "derived_events")?,
                    field(&output, "admitted_events")?
                );
                assert_eq!(
                    field(&output, "derived_triggers")?,
                    field(&output, "admitted_triggers")?
                );
                assert_eq!(
                    field(&output, "derived_piezo")?,
                    field(&output, "admitted_piezo")?
                );
                assert!(trace.contains("event=channel channel=derived_mcap health=failed"));
                assert!(trace.contains("event=channel channel=derived_mcap health=healthy"));
            }
            AcquisitionFault::StorageStartFailure => {
                assert!(field(&output, "start_rejections")?.parse::<u64>()? >= 2);
                assert!(field(&output, "storage_operations")?.parse::<u64>()? > 0);
                assert_eq!(field(&output, "raw_complete")?, "1");
                assert_eq!(field(&output, "derived_complete")?, "1");
                assert_eq!(field(&output, "derived_recovery_attempts")?, "0");
                assert_eq!(field(&output, "derived_markers_present")?, "0");
            }
            AcquisitionFault::SlowPreviewConsumer => {
                assert!(field(&output, "preview_skipped")?.parse::<u64>()? >= 1);
                assert_eq!(field(&output, "preview_failures_recovered")?, "0");
                assert!(!trace.contains("event=channel channel=preview health=failed"));
            }
            AcquisitionFault::FailedPreviewConsumer => {
                assert!(
                    field(&output, "preview_failures_recovered")?
                        .parse::<u64>()?
                        >= 1
                );
                assert_eq!(field(&output, "preview_skipped")?, "0");
                assert!(trace.contains("event=channel channel=preview health=failed"));
                assert!(trace.contains("event=channel channel=preview health=healthy"));
                assert_eq!(field(&output, "raw_complete")?, "1");
                assert_eq!(field(&output, "derived_complete")?, "1");
            }
            AcquisitionFault::SlowRerunConsumer => {
                assert!(
                    field(&output, "rerun_skipped_batches")?
                        .parse::<u64>()?
                        >= 1
                );
                assert_eq!(field(&output, "rerun_failures_recovered")?, "0");
                assert!(!trace.contains("event=channel channel=rerun health=failed"));
            }
            AcquisitionFault::FailedRerunConsumer => {
                assert!(
                    field(&output, "rerun_failures_recovered")?
                        .parse::<u64>()?
                        >= 1
                );
                assert_eq!(field(&output, "rerun_skipped_batches")?, "0");
                assert!(trace.contains("event=channel channel=rerun health=failed"));
                assert!(trace.contains("event=channel channel=rerun health=healthy"));
                assert_eq!(field(&output, "raw_complete")?, "1");
                assert_eq!(field(&output, "derived_complete")?, "1");
            }
            AcquisitionFault::StorageDerivedFailure => {
                assert_eq!(field(&output, "raw_complete")?, "1");
                assert_eq!(field(&output, "derived_complete")?, "1");
                assert_eq!(field(&output, "derived_recovery_attempts")?, "1");
                assert_eq!(field(&output, "raw_durable")?, "1");
                assert_eq!(field(&output, "derived_durable")?, "1");
                assert_eq!(field(&output, "derived_markers_present")?, "0");
                assert_eq!(field(&output, "failed_channels")?, "0");
                assert_eq!(field(&output, "failed_channel_names")?, "");
                assert_eq!(
                    field(&output, "raw_blocks_admitted")?,
                    field(&output, "raw_blocks_written")?
                );
                assert_eq!(
                    field(&output, "raw_bytes_admitted")?,
                    field(&output, "raw_bytes_written")?
                );
                assert_eq!(
                    field(&output, "derived_events")?,
                    field(&output, "admitted_events")?
                );
                assert_eq!(
                    field(&output, "derived_triggers")?,
                    field(&output, "admitted_triggers")?
                );
                assert_eq!(
                    field(&output, "derived_piezo")?,
                    field(&output, "admitted_piezo")?
                );
                assert!(trace.contains("event=channel channel=derived_mcap health=failed"));
                assert!(trace.contains("event=channel channel=derived_mcap health=healthy"));
                let lines: Vec<&str> = trace.lines().collect();
                let failed = lines
                    .iter()
                    .position(|line| {
                        line.contains("event=channel channel=derived_mcap health=failed")
                    })
                    .ok_or_else(|| test_error("trace missing derived_mcap failed marker"))?;
                let continued = lines.iter().skip(failed + 1).any(|line| {
                    line.contains("event=batch ") && line.contains("outcome=accepted recorded=1")
                });
                assert!(continued, "raw capture stopped after derived failure");
            }
            AcquisitionFault::StoragePiezoFailure => {
                assert!(field(&output, "failed_channel_names")?.contains("piezo_spool"));
                assert!(trace.contains("event=channel channel=piezo_spool health=failed"));
                assert_eq!(field(&output, "raw_complete")?, "1");
                assert_eq!(field(&output, "derived_complete")?, "1");
                assert_eq!(field(&output, "derived_recovery_attempts")?, "0");
                assert_eq!(field(&output, "raw_durable")?, "1");
                assert_eq!(field(&output, "derived_durable")?, "1");
                assert_eq!(field(&output, "derived_markers_present")?, "0");
                assert_eq!(
                    field(&output, "derived_piezo")?,
                    field(&output, "admitted_piezo")?
                );
            }
            AcquisitionFault::StorageRawFailure => {
                assert_eq!(field(&output, "raw_complete")?, "0");
                assert_eq!(field(&output, "derived_complete")?, "1");
                assert!(field(&output, "failed_channel_names")?.contains("raw_evidence"));
                assert!(trace.contains("event=channel channel=raw_evidence health=failed"));
                assert_eq!(field(&output, "raw_phase")?, "incomplete");
                assert_eq!(field(&output, "recording_lifecycle")?, "failed");
                assert_eq!(field(&output, "derived_recovery_attempts")?, "0");
                assert_eq!(field(&output, "raw_durable")?, "0");
                assert_eq!(field(&output, "derived_durable")?, "1");
                assert_eq!(field(&output, "derived_markers_present")?, "0");
            }
            AcquisitionFault::StorageMcapFinishFailure => {
                assert_eq!(field(&output, "raw_complete")?, "1");
                assert_eq!(field(&output, "derived_complete")?, "0");
                assert_eq!(field(&output, "derived_phase")?, "unavailable");
                assert_eq!(field(&output, "derived_recovery_attempts")?, "1");
                assert_eq!(field(&output, "raw_durable")?, "1");
                assert_eq!(field(&output, "derived_durable")?, "0");
                assert_eq!(field(&output, "derived_markers_present")?, "0");
                assert!(field(&output, "failed_channel_names")?.contains("derived_mcap"));
                assert!(trace.contains("event=channel channel=derived_mcap health=failed"));
                assert!(!trace.contains("event=channel channel=derived_mcap health=healthy"));
                assert_eq!(field(&output, "recording_lifecycle")?, "completed");
                assert!(field(&output, "admitted_events")?.parse::<u64>()? > 0);
                assert_eq!(field(&output, "derived_events")?, "0");
                assert_eq!(
                    field(&output, "raw_blocks_admitted")?,
                    field(&output, "raw_blocks_written")?
                );
                assert_eq!(
                    field(&output, "raw_bytes_admitted")?,
                    field(&output, "raw_bytes_written")?
                );
            }
        }
    }
    Ok(())
}

#[test]
fn acquisition_raw_derivation_recovery_is_durable_and_preserves_raw_on_failure()
-> Result<(), Box<dyn std::error::Error>> {
    for seed in [9_u64, 42] {
        let recovered_plan = plan_with_fault(
            ScenarioId::AcquisitionRecording,
            FaultSpec::Acquisition {
                ordinal: AcquisitionFault::StorageDerivedFailure.ordinal(),
                fault: AcquisitionFault::StorageDerivedFailure,
            },
        );
        let recovered = assert_deterministic(seed, &recovered_plan)?;
        let output = String::from_utf8(recovered.output.clone())?;
        let trace = String::from_utf8(recovered.trace.bytes.clone())?;
        assert_eq!(field(&output, "faults_applied")?, "1");
        assert_eq!(field(&output, "faults_observed")?, "1");
        assert_eq!(field(&output, "faults_recovered")?, "1");
        assert_eq!(field(&output, "storage_injected_faults")?, "1");
        assert_eq!(field(&output, "raw_complete")?, "1");
        assert_eq!(field(&output, "derived_complete")?, "1");
        assert_eq!(field(&output, "derived_recovery_attempts")?, "1");
        assert_eq!(field(&output, "raw_durable")?, "1");
        assert_eq!(field(&output, "derived_durable")?, "1");
        assert_eq!(field(&output, "derived_markers_present")?, "0");
        assert_eq!(field(&output, "failed_channels")?, "0");
        assert_eq!(
            field(&output, "derived_events")?,
            field(&output, "admitted_events")?
        );
        assert_eq!(
            field(&output, "derived_triggers")?,
            field(&output, "admitted_triggers")?
        );
        assert_eq!(
            field(&output, "derived_piezo")?,
            field(&output, "admitted_piezo")?
        );
        assert_eq!(
            field(&output, "raw_blocks_admitted")?,
            field(&output, "raw_blocks_written")?
        );
        assert!(trace.contains("event=channel channel=derived_mcap health=failed"));
        assert!(trace.contains("event=channel channel=derived_mcap health=healthy"));
        assert_eq!(trace.matches("event=fault ").count(), 1);

        let failed_plan = plan_with_fault(
            ScenarioId::AcquisitionRecording,
            FaultSpec::Acquisition {
                ordinal: AcquisitionFault::StorageMcapFinishFailure.ordinal(),
                fault: AcquisitionFault::StorageMcapFinishFailure,
            },
        );
        let failed = assert_deterministic(seed, &failed_plan)?;
        let output = String::from_utf8(failed.output.clone())?;
        let trace = String::from_utf8(failed.trace.bytes.clone())?;
        assert_eq!(field(&output, "faults_applied")?, "1");
        assert_eq!(field(&output, "faults_observed")?, "1");
        assert_eq!(field(&output, "faults_recovered")?, "1");
        assert_eq!(field(&output, "storage_injected_faults")?, "2");
        assert_eq!(field(&output, "raw_complete")?, "1");
        assert_eq!(field(&output, "derived_complete")?, "0");
        assert_eq!(field(&output, "derived_recovery_attempts")?, "1");
        assert_eq!(field(&output, "raw_durable")?, "1");
        assert_eq!(field(&output, "derived_durable")?, "0");
        assert_eq!(field(&output, "derived_markers_present")?, "0");
        assert!(field(&output, "failed_channel_names")?.contains("derived_mcap"));
        assert_eq!(
            field(&output, "raw_blocks_admitted")?,
            field(&output, "raw_blocks_written")?
        );
        assert_eq!(
            field(&output, "raw_bytes_admitted")?,
            field(&output, "raw_bytes_written")?
        );
        assert!(trace.contains("event=channel channel=derived_mcap health=failed"));
        assert!(!trace.contains("event=channel channel=derived_mcap health=healthy"));
        assert_eq!(trace.matches("event=fault ").count(), 1);
    }
    Ok(())
}

#[test]
fn acquisition_camera_reconciliation_drives_core_actions_deterministically()
-> Result<(), Box<dyn std::error::Error>> {
    for seed in [3_u64, 42] {
        let hotplug_plan = plan_with_fault(
            ScenarioId::AcquisitionRecording,
            FaultSpec::Acquisition {
                ordinal: AcquisitionFault::HotplugDisconnect.ordinal(),
                fault: AcquisitionFault::HotplugDisconnect,
            },
        );
        let hotplug = assert_deterministic(seed, &hotplug_plan)?;
        let output = String::from_utf8(hotplug.output.clone())?;
        let trace = String::from_utf8(hotplug.trace.bytes.clone())?;
        assert_eq!(field(&output, "camera_opens")?, "2");
        assert_eq!(field(&output, "camera_reconnects")?, "1");
        assert_eq!(field(&output, "camera_retries")?, "0");
        assert_eq!(field(&output, "camera_topology_closes")?, "1");
        assert_eq!(field(&output, "camera_ambiguities")?, "1");
        assert_eq!(field(&output, "camera_ambiguity_resolutions")?, "1");
        assert_eq!(field(&output, "camera_ambiguity_rejections")?, "2");
        assert_eq!(field(&output, "camera_stale_probes_rejected")?, "1");
        assert_eq!(field(&output, "faults_applied")?, "1");
        assert_eq!(field(&output, "faults_observed")?, "1");
        assert_eq!(field(&output, "faults_recovered")?, "1");
        assert_eq!(trace.matches("event=fault ").count(), 1);
        assert!(trace.contains("event=camera action=hotplug_detached"));
        assert!(trace.contains("event=camera action=session_closed"));
        assert!(trace.contains("event=camera action=reopened"));
        assert!(trace.contains("devices=2"));

        let busy_plan = plan_with_fault(
            ScenarioId::AcquisitionRecording,
            FaultSpec::Acquisition {
                ordinal: AcquisitionFault::UsbBusy.ordinal(),
                fault: AcquisitionFault::UsbBusy,
            },
        );
        let busy = assert_deterministic(seed, &busy_plan)?;
        let output = String::from_utf8(busy.output.clone())?;
        let trace = String::from_utf8(busy.trace.bytes.clone())?;
        assert_eq!(field(&output, "camera_opens")?, "1");
        assert_eq!(field(&output, "camera_reconnects")?, "0");
        assert_eq!(field(&output, "camera_retries")?, "1");
        assert_eq!(field(&output, "camera_retry_backoff_ns")?, "100000000");
        assert_eq!(field(&output, "camera_retry_deadline_noops")?, "1");
        assert_eq!(field(&output, "camera_topology_closes")?, "0");
        assert_eq!(field(&output, "faults_applied")?, "1");
        assert_eq!(field(&output, "faults_observed")?, "1");
        assert_eq!(field(&output, "faults_recovered")?, "1");
        assert_eq!(trace.matches("event=fault ").count(), 1);
        assert!(trace.contains("event=camera action=retry_scheduled"));
        assert!(trace.contains("event=camera action=retry_recovered"));

        let enumeration_plan = plan_with_fault(
            ScenarioId::AcquisitionRecording,
            FaultSpec::Acquisition {
                ordinal: AcquisitionFault::EnumerationFailed.ordinal(),
                fault: AcquisitionFault::EnumerationFailed,
            },
        );
        let enumeration = assert_deterministic(seed, &enumeration_plan)?;
        let output = String::from_utf8(enumeration.output.clone())?;
        let trace = String::from_utf8(enumeration.trace.bytes.clone())?;
        assert_eq!(field(&output, "camera_opens")?, "1");
        assert_eq!(field(&output, "camera_retries")?, "0");
        assert_eq!(field(&output, "camera_topology_closes")?, "0");
        assert_eq!(field(&output, "camera_ambiguities")?, "0");
        assert_eq!(field(&output, "faults_applied")?, "1");
        assert_eq!(field(&output, "faults_observed")?, "1");
        assert_eq!(field(&output, "faults_recovered")?, "1");
        assert_eq!(trace.matches("event=fault ").count(), 1);
        assert!(trace.contains("event=camera action=failed_closed"));
        assert!(!trace.contains("event=camera action=retry_scheduled"));
    }
    Ok(())
}

#[test]
fn acquisition_seed_replay_matches_exact_hashes_and_replay_command()
-> Result<(), Box<dyn std::error::Error>> {
    let plan = ScenarioPlan::default_for(ScenarioId::AcquisitionRecording);
    for seed in [2_u64, 3, 1024] {
        let report = assert_deterministic(seed, &plan)?;
        let plan_json = plan.canonical_json()?;
        let expected = format!(
            "capture-sim replay --seed {seed} --plan-json '{}' --expected-trace-hash {} --expected-output-hash {}",
            plan_json,
            report.trace.hash.to_hex(),
            report.output_hash.to_hex()
        );
        assert_eq!(report.replay_command, expected);
        assert_eq!(report.metadata.scenario, ScenarioId::AcquisitionRecording);
        assert_eq!(report.metadata.seed, SimSeed::new(seed));
        assert_eq!(report.metadata.config_hash, plan.config_hash()?);
    }
    Ok(())
}

#[test]
fn supervisor_process_scenario_covers_every_fault_with_deterministic_reports()
-> Result<(), Box<dyn std::error::Error>> {
    let plan = ScenarioPlan::default_for(ScenarioId::SupervisorProcess);
    let baseline = assert_deterministic(9, &plan)?;
    let output = String::from_utf8(baseline.output.clone())?;
    let trace = String::from_utf8(baseline.trace.bytes.clone())?;
    assert!(output.contains("scenario=supervisor_process"));
    assert!(output.contains("fault=baseline"));
    assert!(output.contains("faults_applied=0"));
    assert!(output.contains("outcome=completed"));
    assert!(output.contains("report_output_hash="));
    assert!(trace.contains("supervisor actor=601 event=spec seed=9 fault=baseline"));
    assert!(trace.contains("supervisor actor=601 event=outcome outcome=completed"));
    assert!(trace.contains("supervisor actor=601 event=verified verified=1"));
    assert!(trace.matches("supervisor actor=601 event=").count() >= 8);

    let expected_outcomes = [
        (SupervisorFault::Baseline, "completed"),
        (SupervisorFault::ChildCrash, "crashed"),
        (SupervisorFault::ChildHang, "escalated"),
        (SupervisorFault::ChildSignal, "signaled"),
        (SupervisorFault::GrandchildLeak, "completed"),
        (SupervisorFault::BrokenPipe, "control_failed"),
        (SupervisorFault::StalledControl, "control_failed"),
        (SupervisorFault::TruncatedFrame, "protocol_failed"),
        (SupervisorFault::OversizedFrame, "protocol_failed"),
        (SupervisorFault::MalformedFrame, "protocol_failed"),
        (SupervisorFault::StaleReply, "completed"),
        (SupervisorFault::CleanupEscalation, "escalated"),
        (SupervisorFault::PoisonedLock, "quarantined"),
        (SupervisorFault::SlowConsumer, "completed"),
        (SupervisorFault::CleanupBrokerGraceful, "completed"),
        (SupervisorFault::CleanupBrokerForced, "escalated"),
        (SupervisorFault::CleanupBrokerWatchdog, "escalated"),
        (SupervisorFault::CleanupBrokerControlStall, "escalated"),
        (SupervisorFault::CleanupBrokerRepeatedDeadline, "escalated"),
    ];
    assert_eq!(expected_outcomes.len(), SupervisorFault::ALL.len());
    for (fault, outcome) in expected_outcomes {
        let plan = plan_with_fault(
            ScenarioId::SupervisorProcess,
            FaultSpec::Supervisor { fault },
        );
        let report = assert_deterministic(9, &plan)?;
        let output = String::from_utf8(report.output.clone())?;
        let trace = String::from_utf8(report.trace.bytes.clone())?;
        assert_eq!(field(&output, "faults_applied")?, "1");
        assert_eq!(field(&output, "fault")?, fault.name());
        assert_eq!(field(&output, "outcome")?, outcome);
        assert!(trace.contains(&format!(
            "fault_injected kind=supervisor_fault fault={}",
            fault.name()
        )));
        assert!(trace.contains(&format!("event=spec seed=9 fault={}", fault.name())));
        assert!(trace.contains(&format!("event=outcome outcome={outcome}")));
        if fault == SupervisorFault::StaleReply {
            assert_eq!(field(&output, "stale_rejections")?, "1");
            assert_eq!(field(&output, "duplicate_rejections")?, "1");
        }
        if fault == SupervisorFault::SlowConsumer {
            assert_eq!(field(&output, "slow_consumer_latched")?, "true");
            assert!(
                field(&output, "stdout_rejected_bytes")?
                    .parse::<u64>()?
                    > 0
            );
        }
        if fault == SupervisorFault::PoisonedLock {
            assert_eq!(field(&output, "poisoned")?, "true");
        }
        if fault == SupervisorFault::CleanupBrokerGraceful {
            assert!(output.contains("reply:begin_cleanup:accepted"));
            assert!(output.contains("reply:start_viewer:started:token=1:"));
            assert!(output.contains("reply:start_viewer:rejected"));
            assert!(output.contains("reply:viewer_status:rejected"));
            assert!(output.contains("reply:stop_viewer:rejected"));
        }
        if fault == SupervisorFault::CleanupBrokerForced {
            assert!(output.contains("viewer_interrupt_ignored"));
            assert!(output.contains("reply:stop_viewer:rejected"));
            assert!(output.contains("diagnostic:owned viewer reaped; pid=300; forced=true"));
        }
        if fault == SupervisorFault::CleanupBrokerWatchdog {
            assert!(output.contains("diagnostic:watchdog requested cleanup escalation"));
            assert!(!output.contains("diagnostic:cleanup deadline exceeded"));
        }
        if fault == SupervisorFault::CleanupBrokerControlStall {
            assert!(
                output.contains("diagnostic:capture control delivery stalled; cleanup requested")
            );
            assert!(output.contains("diagnostic:cleanup deadline exceeded"));
        }
        if fault == SupervisorFault::CleanupBrokerRepeatedDeadline {
            assert!(output.contains("signal_viewer:SIGINT"));
            assert!(output.contains("kill_viewer"));
            assert!(output.contains("kill_worker"));
        }
    }
    Ok(())
}
