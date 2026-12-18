use std::collections::BTreeSet;
use std::io;

use capture_sim::supervisor::SupervisorFault;
use capture_sim::{
    AcquisitionFault, ActorId, BuildRevision, FAULT_KIND_NAMES, FaultSpec, Oracle, OracleContext,
    OracleFailure, OracleId, OracleRegistry, OracleRegistryError, ReplayFault, RunFailure,
    RunOutcome, RunReport, RunnerOptions, ScenarioId, ScenarioPlan, SimSeed, StorageFault,
    TraceRecord, run_scenario, run_scenario_with_options,
};

const REPLAY_FAULT_CASES: &[(u32, ReplayFault)] = &[
    (1, ReplayFault::SourceMutation),
    (1, ReplayFault::SourceCorruption),
    (1, ReplayFault::IndexFailure),
    (4, ReplayFault::MalformedFrame),
    (4, ReplayFault::TruncatedFrame),
    (4, ReplayFault::OversizedFrame),
    (4, ReplayFault::UnknownEnum),
    (5, ReplayFault::StaleGeneration),
    (6, ReplayFault::DuplicateCommand),
    (7, ReplayFault::PreviewError),
    (10, ReplayFault::OutputQueueFull),
    (10, ReplayFault::OutputStall),
    (10, ReplayFault::OutputDrainTimeout),
    (10, ReplayFault::OutputEpipe),
    (17, ReplayFault::DiskFailure),
    (17, ReplayFault::ExportTimeout),
    (17, ReplayFault::LateCompletion),
    (22, ReplayFault::RelocateFailure),
    (101, ReplayFault::OutputQueueFull),
    (101, ReplayFault::OutputStall),
    (101, ReplayFault::OutputDrainTimeout),
    (101, ReplayFault::OutputEpipe),
];

const ALL_REPLAY_FAULTS: [ReplayFault; 18] = ReplayFault::ALL;

struct NonEvaluatingOracle {
    id: OracleId,
}

impl Oracle for NonEvaluatingOracle {
    fn id(&self) -> OracleId {
        self.id
    }

    fn observe(
        &mut self,
        _record: &TraceRecord,
        _context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        Ok(())
    }

    fn finish(&mut self, _context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        Ok(())
    }
}

fn required_evaluations(scenario: ScenarioId, id: OracleId) -> &'static [&'static str] {
    match (scenario, id) {
        (ScenarioId::ProtocolPipeline, OracleId::Protocol) => &[
            "protocol.request_issued",
            "protocol.request_accepted",
            "protocol.response_accepted",
        ],
        (ScenarioId::ProtocolPipeline, OracleId::Liveness) => &[
            "liveness.request_issued",
            "liveness.response_accepted",
            "liveness.completion",
        ],
        (ScenarioId::ProtocolPipeline, OracleId::Accounting) => &[
            "accounting.message_sent",
            "accounting.message_delivered",
            "accounting.message_balance",
            "accounting.byte_balance",
            "accounting.event_balance",
            "accounting.trace_balance",
        ],
        (ScenarioId::ProtocolPipeline, OracleId::Bounds) => &[
            "bounds.steps",
            "bounds.virtual_time",
            "bounds.pending_wakes",
            "bounds.trace_records",
            "bounds.trace_bytes",
        ],
        (ScenarioId::AppService, OracleId::Liveness) => &["liveness.completion"],
        (ScenarioId::AppService, OracleId::Accounting) => &[
            "accounting.message_balance",
            "accounting.byte_balance",
            "accounting.event_balance",
            "accounting.trace_balance",
        ],
        (ScenarioId::AppService, OracleId::Bounds) => &[
            "bounds.steps",
            "bounds.virtual_time",
            "bounds.pending_wakes",
            "bounds.trace_records",
            "bounds.trace_bytes",
        ],
        (ScenarioId::ReplayWorker, OracleId::Liveness) => &["liveness.completion"],
        (ScenarioId::ReplayWorker, OracleId::Accounting) => &[
            "accounting.message_balance",
            "accounting.byte_balance",
            "accounting.event_balance",
            "accounting.trace_balance",
        ],
        (ScenarioId::ReplayWorker, OracleId::Bounds) => &[
            "bounds.steps",
            "bounds.virtual_time",
            "bounds.pending_wakes",
            "bounds.trace_records",
            "bounds.trace_bytes",
        ],
        (ScenarioId::ReplayWorker, OracleId::Replay) => &[
            "replay.lifecycle",
            "replay.command_outcome",
            "replay.batch_accepted",
            "replay.frame_emitted",
            "replay.export",
            "replay.output",
            "replay.finalized",
        ],
        (ScenarioId::AcquisitionRecording, OracleId::Liveness) => &["liveness.completion"],
        (ScenarioId::AcquisitionRecording, OracleId::Accounting) => &[
            "accounting.message_balance",
            "accounting.byte_balance",
            "accounting.event_balance",
            "accounting.trace_balance",
        ],
        (ScenarioId::AcquisitionRecording, OracleId::Bounds) => &[
            "bounds.steps",
            "bounds.virtual_time",
            "bounds.pending_wakes",
            "bounds.trace_records",
            "bounds.trace_bytes",
        ],
        (ScenarioId::AcquisitionRecording, OracleId::Acquisition) => &[
            "acquisition.camera",
            "acquisition.configuration",
            "acquisition.recording",
            "acquisition.start_rejected",
            "acquisition.batch",
            "acquisition.piezo",
            "acquisition.preview",
            "acquisition.rerun",
            "acquisition.hot_pixel",
            "acquisition.bounds",
            "acquisition.finalize",
            "acquisition.shutdown",
            "acquisition.completion",
        ],
        (ScenarioId::SupervisorProcess, OracleId::Liveness) => &["liveness.completion"],
        (ScenarioId::SupervisorProcess, OracleId::Accounting) => &[
            "accounting.message_balance",
            "accounting.byte_balance",
            "accounting.event_balance",
            "accounting.trace_balance",
        ],
        (ScenarioId::SupervisorProcess, OracleId::Bounds) => &[
            "bounds.steps",
            "bounds.virtual_time",
            "bounds.pending_wakes",
            "bounds.trace_records",
            "bounds.trace_bytes",
        ],
        (ScenarioId::StorageLifecycle, OracleId::Liveness) => &["liveness.completion"],
        (ScenarioId::StorageLifecycle, OracleId::Accounting) => &[
            "accounting.message_balance",
            "accounting.byte_balance",
            "accounting.event_balance",
            "accounting.trace_balance",
        ],
        (ScenarioId::StorageLifecycle, OracleId::Bounds) => &[
            "bounds.steps",
            "bounds.virtual_time",
            "bounds.pending_wakes",
            "bounds.trace_records",
            "bounds.trace_bytes",
        ],
        (ScenarioId::StorageLifecycle, OracleId::Storage) => &[
            "storage.phase",
            "storage.crash",
            "storage.accounting",
            "storage.finalize",
            "storage.completion",
        ],
        _ => &[],
    }
}

fn assert_evaluation_coverage(scenario: ScenarioId, report: &RunReport) {
    for &id in OracleId::ALL {
        let required = required_evaluations(scenario, id);
        if required.is_empty() {
            assert_eq!(
                report.oracle_execution.total_evaluations(id),
                0,
                "scenario {} oracle {} evaluated unrelated domain",
                scenario.name(),
                id.name()
            );
            assert!(
                report.oracle_execution.evaluation_kinds(id).is_empty(),
                "scenario {} oracle {} has unexpected evaluation kinds",
                scenario.name(),
                id.name()
            );
        } else {
            for &kind in required {
                assert!(
                    report.oracle_execution.evaluation_count(id, kind) > 0,
                    "scenario {} oracle {} did not evaluate {}",
                    scenario.name(),
                    id.name(),
                    kind
                );
            }
            let prefix = format!("{}.", id.name());
            for kind in report.oracle_execution.evaluation_kinds(id) {
                assert!(
                    kind.starts_with(prefix.as_str()),
                    "scenario {} oracle {} evaluated foreign kind {}",
                    scenario.name(),
                    id.name(),
                    kind
                );
            }
        }
    }
}

fn expected_replay_command(
    seed: SimSeed,
    plan: &ScenarioPlan,
    report: &RunReport,
) -> Result<String, Box<dyn std::error::Error>> {
    Ok(format!(
        "capture-sim replay --seed {} --plan-json '{}' --expected-trace-hash {} --expected-output-hash {}",
        seed.value(),
        plan.canonical_json()?,
        report.trace.hash.to_hex(),
        report.output_hash.to_hex()
    ))
}

fn plan_with_fault(scenario: ScenarioId, fault: FaultSpec) -> ScenarioPlan {
    let mut plan = ScenarioPlan::default_for(scenario);
    plan.faults.push(fault);
    plan
}

fn field<'a>(output: &'a str, key: &str) -> Result<&'a str, Box<dyn std::error::Error>> {
    let prefix = format!("{key}=");
    let value = output
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .ok_or_else(|| io::Error::other(format!("missing field {key} in output:\n{output}")))?;
    Ok(value)
}

fn assert_deterministic(first: &RunReport, second: &RunReport, case: &str) {
    assert_eq!(first.outcome, second.outcome, "{case}");
    assert_eq!(first.trace.bytes, second.trace.bytes, "{case}");
    assert_eq!(first.trace.hash, second.trace.hash, "{case}");
    assert_eq!(first.output, second.output, "{case}");
    assert_eq!(first.output_hash, second.output_hash, "{case}");
    assert_eq!(first.steps, second.steps, "{case}");
    assert_eq!(first.final_time, second.final_time, "{case}");
    assert_eq!(first.replay_command, second.replay_command, "{case}");
}

#[test]
fn application_fault_matrix_covers_all_kinds_and_replays_deterministically()
-> Result<(), Box<dyn std::error::Error>> {
    let passing_cases = [
        (
            ScenarioId::ProtocolPipeline,
            FaultSpec::DelayWake {
                actor: ActorId::new(1),
                ordinal: 1,
                delay_ns: 77,
            },
        ),
        (
            ScenarioId::ProtocolPipeline,
            FaultSpec::DropMessage { ordinal: 1 },
        ),
        (
            ScenarioId::ProtocolPipeline,
            FaultSpec::DuplicateMessage { ordinal: 1 },
        ),
        (
            ScenarioId::ProtocolPipeline,
            FaultSpec::CorruptSequence {
                ordinal: 1,
                delta: 1000,
            },
        ),
    ];
    let mut covered_kinds = BTreeSet::new();
    for (scenario, fault) in passing_cases {
        let plan = plan_with_fault(scenario, fault);
        let case = format!("scenario {} fault {}", scenario.name(), fault.kind_name());
        for seed in [3_u64, 9, 42] {
            let first = run_scenario(SimSeed::new(seed), &plan)?;
            let second = run_scenario(SimSeed::new(seed), &plan)?;
            assert_deterministic(&first, &second, &format!("{case} seed {seed}"));
            if seed == 9 {
                assert_eq!(
                    first.outcome,
                    RunOutcome::Passed,
                    "{case}: {}",
                    first.render_report()
                );
            }
            assert_eq!(
                first.replay_command,
                expected_replay_command(SimSeed::new(seed), &plan, &first)?
            );
            let trace = String::from_utf8(first.trace.bytes.clone())?;
            assert!(trace.contains("fault_injected"));
            assert!(trace.contains(&format!("kind={}", fault.kind_name())));
        }
        covered_kinds.insert(fault.kind_name());
    }

    let stall_fault = FaultSpec::StallWake {
        actor: ActorId::new(2),
        ordinal: 1,
    };
    let stall_plan = plan_with_fault(ScenarioId::ProtocolPipeline, stall_fault);
    for seed in [3_u64, 9, 42] {
        let first = run_scenario(SimSeed::new(seed), &stall_plan)?;
        let second = run_scenario(SimSeed::new(seed), &stall_plan)?;
        assert_deterministic(&first, &second, &format!("stall seed {seed}"));
        assert_eq!(
            first.replay_command,
            expected_replay_command(SimSeed::new(seed), &stall_plan, &first)?
        );
        let trace = String::from_utf8(first.trace.bytes.clone())?;
        assert!(trace.contains("fault_injected kind=stall_wake"));
        assert!(trace.contains("wake_canceled"));
        if seed == 9 {
            match &first.outcome {
                RunOutcome::Failed(RunFailure::Oracle(failure)) => {
                    assert_eq!(failure.oracle, OracleId::Liveness);
                    assert_eq!(failure.violation.family(), "liveness");
                    assert_eq!(failure.code(), "liveness.stalled");
                }
                other => {
                    return Err(io::Error::other(format!(
                        "expected typed liveness oracle failure, got {other:?}"
                    ))
                    .into());
                }
            }
            let report = first.render_report();
            assert!(report.contains("status=failed"));
            assert!(report.contains("failure=oracle"));
            assert!(report.contains("detail=liveness oracle failed"));
            assert!(report.contains(&format!("replay_command={}", first.replay_command)));
        }
    }
    covered_kinds.insert(stall_fault.kind_name());

    let replay_fault = FaultSpec::Replay {
        ordinal: 1,
        fault: ReplayFault::SourceMutation,
    };
    let replay_plan = plan_with_fault(ScenarioId::ReplayWorker, replay_fault);
    for seed in [1_u64, 9] {
        let first = run_scenario(SimSeed::new(seed), &replay_plan)?;
        let second = run_scenario(SimSeed::new(seed), &replay_plan)?;
        let case = format!("replay fault seed {seed}");
        assert_deterministic(&first, &second, &case);
        if seed == 9 {
            assert_eq!(
                first.outcome,
                RunOutcome::Passed,
                "{case}: {}",
                first.render_report()
            );
        }
        assert_eq!(
            first.replay_command,
            expected_replay_command(SimSeed::new(seed), &replay_plan, &first)?
        );
        let trace = String::from_utf8(first.trace.bytes.clone())?;
        assert!(trace.contains("fault_injected kind=replay_fault"));
        assert!(trace.contains("fault=source_mutation"));
        let output = String::from_utf8(first.output.clone())?;
        assert_eq!(field(&output, "faults_applied")?, "1");
    }
    covered_kinds.insert(replay_fault.kind_name());

    let mut acquisition_faults = BTreeSet::new();
    for fault in AcquisitionFault::ALL {
        assert!(
            acquisition_faults.insert(fault.name()),
            "duplicate acquisition fault name {}",
            fault.name()
        );
        let spec = FaultSpec::Acquisition {
            ordinal: fault.ordinal(),
            fault,
        };
        assert_eq!(spec.kind_name(), "acquisition_fault");
        covered_kinds.insert(spec.kind_name());
        let plan = plan_with_fault(ScenarioId::AcquisitionRecording, spec);
        for seed in [3_u64, 9, 42] {
            let first = run_scenario(SimSeed::new(seed), &plan)?;
            let second = run_scenario(SimSeed::new(seed), &plan)?;
            let case = format!("acquisition fault {} seed {seed}", fault.name());
            assert_deterministic(&first, &second, &case);
            assert_eq!(
                first.outcome,
                RunOutcome::Passed,
                "{case}: {}",
                first.render_report()
            );
            assert_eq!(
                first.replay_command,
                expected_replay_command(SimSeed::new(seed), &plan, &first)?
            );
            let trace = String::from_utf8(first.trace.bytes.clone())?;
            assert!(trace.contains("fault_injected kind=acquisition_fault"));
            assert!(trace.contains(&format!("fault={}", fault.name())));
            assert!(
                first
                    .oracle_execution
                    .evaluation_count(OracleId::Acquisition, "acquisition.fault")
                    > 0
            );
            let output = String::from_utf8(first.output.clone())?;
            assert_eq!(field(&output, "faults_applied")?, "1", "{case}: {output}");
        }
    }
    assert_eq!(acquisition_faults.len(), AcquisitionFault::ALL.len());

    let mut supervisor_faults = BTreeSet::new();
    for fault in SupervisorFault::ALL {
        assert!(
            supervisor_faults.insert(fault.name()),
            "duplicate supervisor fault name {}",
            fault.name()
        );
        let spec = FaultSpec::Supervisor { fault };
        assert_eq!(spec.kind_name(), "supervisor_fault");
        covered_kinds.insert(spec.kind_name());
        let plan = plan_with_fault(ScenarioId::SupervisorProcess, spec);
        for seed in [3_u64, 9, 42] {
            let first = run_scenario(SimSeed::new(seed), &plan)?;
            let second = run_scenario(SimSeed::new(seed), &plan)?;
            let case = format!("supervisor fault {} seed {seed}", fault.name());
            assert_deterministic(&first, &second, &case);
            assert_eq!(
                first.outcome,
                RunOutcome::Passed,
                "{case}: {}",
                first.render_report()
            );
            assert_eq!(
                first.replay_command,
                expected_replay_command(SimSeed::new(seed), &plan, &first)?
            );
            let trace = String::from_utf8(first.trace.bytes.clone())?;
            assert!(trace.contains("fault_injected kind=supervisor_fault"));
            assert!(trace.contains(&format!("fault={}", fault.name())));
            let output = String::from_utf8(first.output.clone())?;
            assert_eq!(field(&output, "faults_applied")?, "1", "{case}: {output}");
            assert!(output.contains(&format!("fault={}", fault.name())));
            if fault.is_cleanup_broker() {
                let effects = field(&output, "cleanup_effects")?;
                assert!(
                    effects.contains("reply:begin_cleanup:accepted"),
                    "{case}: {output}"
                );
                match fault {
                    SupervisorFault::CleanupBrokerForced => {
                        assert!(effects.contains("reply:stop_viewer:rejected"), "{case}");
                        assert!(!effects.contains("cleanup deadline exceeded"), "{case}");
                    }
                    SupervisorFault::CleanupBrokerWatchdog => {
                        assert!(
                            effects.contains("diagnostic:watchdog requested cleanup escalation"),
                            "{case}"
                        );
                        assert!(!effects.contains("cleanup deadline exceeded"), "{case}");
                    }
                    SupervisorFault::CleanupBrokerControlStall => {
                        assert!(
                            effects.contains(
                                "diagnostic:capture control delivery stalled; cleanup requested"
                            ),
                            "{case}"
                        );
                        assert!(
                            effects.contains("diagnostic:cleanup deadline exceeded"),
                            "{case}"
                        );
                    }
                    SupervisorFault::CleanupBrokerRepeatedDeadline => {
                        assert!(effects.contains("signal_viewer:SIGINT"), "{case}");
                        assert!(effects.contains("kill_viewer"), "{case}");
                        assert!(effects.contains("kill_worker"), "{case}");
                    }
                    SupervisorFault::CleanupBrokerGraceful => {
                        assert!(
                            effects.contains("reply:start_viewer:started:token=1:"),
                            "{case}"
                        );
                        assert!(effects.contains("reply:start_viewer:rejected"), "{case}");
                        assert!(effects.contains("reply:viewer_status:rejected"), "{case}");
                        assert!(effects.contains("reply:stop_viewer:rejected"), "{case}");
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(supervisor_faults.len(), SupervisorFault::ALL.len());

    let mut storage_faults = BTreeSet::new();
    for fault in StorageFault::ALL {
        assert!(
            storage_faults.insert(fault.name()),
            "duplicate storage fault name {}",
            fault.name()
        );
        let spec = FaultSpec::Storage {
            ordinal: fault.ordinal(),
            fault,
        };
        assert_eq!(spec.kind_name(), "storage_fault");
        covered_kinds.insert(spec.kind_name());
        let expected_phase = match fault {
            StorageFault::NoSpace => "derived_mcap",
            StorageFault::IoError => "mcap_recording",
            StorageFault::ShortWrite => "piezo_spool",
            StorageFault::CrashBeforeSync => "raw_evt3",
            StorageFault::CrashAfterSync => "settings",
            StorageFault::MarkerCleanupFailure => "staged_rrd",
            StorageFault::StaleCorruptArtifact => "replay_index",
            StorageFault::SourceMutation => "clip_export",
        };
        let plan = plan_with_fault(ScenarioId::StorageLifecycle, spec);
        for seed in [3_u64, 9, 42] {
            let first = run_scenario(SimSeed::new(seed), &plan)?;
            let second = run_scenario(SimSeed::new(seed), &plan)?;
            let case = format!("storage fault {} seed {seed}", fault.name());
            assert_deterministic(&first, &second, &case);
            assert_eq!(
                first.outcome,
                RunOutcome::Passed,
                "{case}: {}",
                first.render_report()
            );
            assert_eq!(
                first.replay_command,
                expected_replay_command(SimSeed::new(seed), &plan, &first)?
            );
            let trace = String::from_utf8(first.trace.bytes.clone())?;
            assert!(trace.contains("fault_injected kind=storage_fault"));
            assert!(trace.contains(&format!("fault={}", fault.name())));
            assert!(trace.contains(&format!(
                "storage actor=701 event=fault fault={} injected=1 recovered=1 durable_after=1",
                fault.name()
            )));
            for phase in [
                "raw_evt3",
                "mcap_recording",
                "derived_mcap",
                "native_rrd",
                "staged_rrd",
                "export_directory",
                "piezo_spool",
                "settings",
                "replay_index",
                "clip_export",
            ] {
                let outcome = if phase == expected_phase {
                    "recovered"
                } else {
                    "completed"
                };
                assert!(
                    trace.contains(&format!(
                        "storage actor=701 event=phase phase={phase} outcome={outcome}"
                    )),
                    "{case}: trace missing {outcome} phase {phase}:\n{trace}"
                );
            }
            assert!(
                trace
                    .contains("storage actor=701 event=phase phase=quarantine outcome=quarantined"),
                "{case}:\n{trace}"
            );
            assert!(trace.contains("storage actor=701 event=crash"));
            assert!(trace.contains("durable_artifacts=10 verified=1"));
            assert!(trace.contains("storage actor=701 event=accounting"));
            assert!(
                trace.contains(
                    "storage actor=701 event=finalize artifacts=10 faults_recovered=1 verified=1"
                ),
                "{case}:\n{trace}"
            );
            assert_eq!(
                first
                    .oracle_execution
                    .evaluation_count(OracleId::Storage, "storage.fault"),
                1
            );
            assert!(
                first
                    .oracle_execution
                    .evaluation_count(OracleId::Storage, "storage.crash")
                    > 0
            );
            assert!(
                first
                    .oracle_execution
                    .evaluation_count(OracleId::Storage, "storage.finalize")
                    > 0
            );
            let output = String::from_utf8(first.output.clone())?;
            assert_eq!(field(&output, "faults_applied")?, "1", "{case}: {output}");
            assert_eq!(field(&output, "faults_verified")?, "1", "{case}: {output}");
            assert_eq!(field(&output, "artifacts")?, "10", "{case}: {output}");
            assert_eq!(field(&output, "phases")?, "16", "{case}: {output}");
            assert_eq!(field(&output, "open_handles")?, "0", "{case}: {output}");
            assert_eq!(field(&output, "history_dropped")?, "0", "{case}: {output}");
            assert!(
                output.contains(&format!(
                    "fault={} recovered=1 durable_after=1",
                    fault.name()
                )),
                "{case}: {output}"
            );
            assert_eq!(
                field(&output, "finalization_verified")?,
                "true",
                "{case}: {output}"
            );
            assert_eq!(
                field(&output, "crash_verified")?,
                "true",
                "{case}: {output}"
            );
        }
    }
    assert_eq!(storage_faults.len(), StorageFault::ALL.len());

    let expected_kinds = FAULT_KIND_NAMES.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(covered_kinds, expected_kinds);
    assert_eq!(
        FAULT_KIND_NAMES
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .len(),
        FAULT_KIND_NAMES.len()
    );
    Ok(())
}

#[test]
fn replay_fault_matrix_covers_every_replay_fault_variant() -> Result<(), Box<dyn std::error::Error>>
{
    let mut covered = BTreeSet::new();
    for &(ordinal, fault) in REPLAY_FAULT_CASES {
        assert!(!fault.name().is_empty());
        for seed in [1_u64, 9] {
            let spec = FaultSpec::Replay { ordinal, fault };
            assert_eq!(spec.kind_name(), "replay_fault");
            let plan = plan_with_fault(ScenarioId::ReplayWorker, spec);
            let first = run_scenario(SimSeed::new(seed), &plan)?;
            let second = run_scenario(SimSeed::new(seed), &plan)?;
            let case = format!(
                "replay fault {} ordinal {ordinal} seed {seed}",
                fault.name()
            );
            assert_deterministic(&first, &second, &case);
            assert_eq!(
                first.replay_command,
                expected_replay_command(SimSeed::new(seed), &plan, &first)?
            );
            let trace = String::from_utf8(first.trace.bytes.clone())?;
            assert!(trace.contains("fault_injected kind=replay_fault"));
            assert!(trace.contains(&format!("fault={}", fault.name())));
            let output = String::from_utf8(first.output.clone())?;
            assert!(output.contains("faults_applied=1"), "{case}: {output}");
            if seed == 9 {
                assert_eq!(
                    first.outcome,
                    RunOutcome::Passed,
                    "{case}: {}",
                    first.render_report()
                );
            }
        }
        covered.insert(fault.name());
    }
    let expected = ALL_REPLAY_FAULTS
        .iter()
        .copied()
        .map(|fault| fault.name())
        .collect::<BTreeSet<_>>();
    assert_eq!(expected.len(), ALL_REPLAY_FAULTS.len());
    assert_eq!(covered, expected);
    Ok(())
}

#[test]
fn fault_plan_json_round_trips_every_fault_kind() -> Result<(), Box<dyn std::error::Error>> {
    let specs = [
        (
            ScenarioId::ProtocolPipeline,
            FaultSpec::DelayWake {
                actor: ActorId::new(1),
                ordinal: 1,
                delay_ns: 77,
            },
        ),
        (
            ScenarioId::ProtocolPipeline,
            FaultSpec::StallWake {
                actor: ActorId::new(2),
                ordinal: 1,
            },
        ),
        (
            ScenarioId::ProtocolPipeline,
            FaultSpec::DropMessage { ordinal: 1 },
        ),
        (
            ScenarioId::ProtocolPipeline,
            FaultSpec::DuplicateMessage { ordinal: 2 },
        ),
        (
            ScenarioId::ProtocolPipeline,
            FaultSpec::CorruptSequence {
                ordinal: 3,
                delta: 99,
            },
        ),
        (
            ScenarioId::ReplayWorker,
            FaultSpec::Replay {
                ordinal: 5,
                fault: ReplayFault::StaleGeneration,
            },
        ),
        (
            ScenarioId::AcquisitionRecording,
            FaultSpec::Acquisition {
                ordinal: AcquisitionFault::SlowPreviewConsumer.ordinal(),
                fault: AcquisitionFault::SlowPreviewConsumer,
            },
        ),
        (
            ScenarioId::SupervisorProcess,
            FaultSpec::Supervisor {
                fault: SupervisorFault::StaleReply,
            },
        ),
        (
            ScenarioId::StorageLifecycle,
            FaultSpec::Storage {
                ordinal: StorageFault::SourceMutation.ordinal(),
                fault: StorageFault::SourceMutation,
            },
        ),
    ];
    let mut kinds = BTreeSet::new();
    for (scenario, fault) in specs {
        let plan = plan_with_fault(scenario, fault);
        let json = plan.canonical_json()?;
        let parsed = ScenarioPlan::from_json_str(&json)?;
        assert_eq!(parsed, plan);
        let parsed_fault = parsed
            .faults
            .first()
            .ok_or_else(|| io::Error::other("parsed plan is missing the fault"))?;
        assert_eq!(parsed_fault, &fault);
        assert_eq!(parsed_fault.kind_name(), fault.kind_name());
        assert!(!fault.kind_name().is_empty());
        assert_eq!(parsed.config_hash()?.to_hex(), plan.config_hash()?.to_hex());
        kinds.insert(parsed_fault.kind_name());
    }
    assert_eq!(
        kinds,
        FAULT_KIND_NAMES.iter().copied().collect::<BTreeSet<_>>()
    );
    Ok(())
}

#[test]
fn standard_oracle_registry_exposes_every_typed_invariant() -> Result<(), Box<dyn std::error::Error>>
{
    let mut registry = OracleRegistry::standard();
    assert_eq!(registry.len(), OracleId::ALL.len());
    assert!(!registry.is_empty());
    assert_eq!(registry.ids().collect::<Vec<_>>(), OracleId::ALL.to_vec());
    let mut names = BTreeSet::new();
    let mut codes = BTreeSet::new();
    for &id in OracleId::ALL {
        assert!(registry.contains(id));
        assert!(names.insert(id.name()));
        assert!(codes.insert(id.code()));
        assert!(!id.name().is_empty());
        assert_eq!(
            registry.register(Box::new(NonEvaluatingOracle { id })),
            Err(OracleRegistryError::DuplicateId { id })
        );
    }
    assert_eq!(names.len(), OracleId::ALL.len());
    assert_eq!(codes.len(), OracleId::ALL.len());
    assert_eq!(
        codes.into_iter().collect::<Vec<_>>(),
        (1..=OracleId::ALL.len() as u32).collect::<Vec<_>>()
    );
    let empty = OracleRegistry::new();
    assert_eq!(empty.len(), 0);
    assert!(empty.is_empty());
    assert_eq!(empty.ids().count(), 0);
    Ok(())
}

#[test]
fn non_evaluating_oracle_is_detected_by_domain_evaluation_counters()
-> Result<(), Box<dyn std::error::Error>> {
    let plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
    let mut registry = OracleRegistry::new();
    registry.register(Box::new(NonEvaluatingOracle {
        id: OracleId::Protocol,
    }))?;
    let report = run_scenario_with_options(
        SimSeed::new(9),
        &plan,
        RunnerOptions {
            build_revision: BuildRevision::current(),
            registry,
        },
    )?;
    assert_eq!(report.outcome, RunOutcome::Passed);
    assert!(report.oracle_execution.observe_calls(OracleId::Protocol) > 0);
    assert_eq!(report.oracle_execution.finish_calls(OracleId::Protocol), 1);
    assert_eq!(
        report
            .oracle_execution
            .total_evaluations(OracleId::Protocol),
        0
    );
    assert!(
        report
            .oracle_execution
            .evaluation_kinds(OracleId::Protocol)
            .is_empty()
    );
    let standard = run_scenario(SimSeed::new(9), &plan)?;
    assert!(
        standard
            .oracle_execution
            .evaluation_count(OracleId::Protocol, "protocol.request_issued")
            > 0
    );
    assert!(
        standard
            .oracle_execution
            .total_evaluations(OracleId::Protocol)
            > 0
    );
    Ok(())
}

#[test]
fn every_scenario_default_plan_validates_runs_and_executes_every_oracle()
-> Result<(), Box<dyn std::error::Error>> {
    let registry = OracleRegistry::standard();
    let mut scenario_names = BTreeSet::new();
    for &scenario in ScenarioId::ALL {
        assert!(scenario_names.insert(scenario.name()));
        let plan = ScenarioPlan::default_for(scenario);
        plan.validate()?;
        assert!(plan.faults.is_empty());
        assert_eq!(ScenarioId::parse(scenario.name())?, scenario);
        let canonical = plan.canonical_json()?;
        assert!(canonical.contains(&format!("\"scenario\":\"{}\"", scenario.name())));
        let parsed = ScenarioPlan::from_json_str(&canonical)?;
        assert_eq!(parsed, plan);
        assert_eq!(parsed.config_hash()?, plan.config_hash()?);
        let first = run_scenario(SimSeed::new(9), &plan)?;
        let second = run_scenario(SimSeed::new(9), &plan)?;
        assert_eq!(
            first.outcome,
            RunOutcome::Passed,
            "scenario {}: {}",
            scenario.name(),
            first.render_report()
        );
        assert_eq!(second.outcome, RunOutcome::Passed);
        assert_eq!(first.trace.bytes, second.trace.bytes);
        assert_eq!(first.output, second.output);
        assert!(first.steps > 0);
        assert!(first.trace.stats.stored_records > 0);
        assert!(first.output.len() <= capture_sim::MAX_RUN_OUTPUT_BYTES);
        assert_evaluation_coverage(scenario, &first);
        assert_evaluation_coverage(scenario, &second);
        for &id in OracleId::ALL {
            assert!(registry.contains(id));
            assert!(
                first.oracle_execution.observe_calls(id) > 0,
                "scenario {} oracle {} did not observe",
                scenario.name(),
                id.name()
            );
            assert_eq!(
                first.oracle_execution.finish_calls(id),
                1,
                "scenario {} oracle {} did not finish",
                scenario.name(),
                id.name()
            );
            assert_eq!(
                first.oracle_execution.observe_calls(id),
                second.oracle_execution.observe_calls(id)
            );
            assert_eq!(
                first.oracle_execution.finish_calls(id),
                second.oracle_execution.finish_calls(id)
            );
            assert_eq!(
                first.oracle_execution.evaluation_kinds(id),
                second.oracle_execution.evaluation_kinds(id)
            );
            assert_eq!(
                first.oracle_execution.total_evaluations(id),
                second.oracle_execution.total_evaluations(id)
            );
        }
        assert_eq!(
            first.oracle_execution.total_finish_calls(),
            OracleId::ALL.len() as u64
        );
        let trace = String::from_utf8(first.trace.bytes.clone())?;
        assert!(trace.contains(&format!("scenario={}", scenario.name())));
        match scenario {
            ScenarioId::ProtocolPipeline => {
                assert!(trace.contains("request_issued"));
                assert!(trace.contains("response_accepted"));
            }
            ScenarioId::AppService => assert!(trace.contains("service actor=301")),
            ScenarioId::ReplayWorker => assert!(trace.contains("replay actor=102")),
            ScenarioId::AcquisitionRecording => assert!(trace.contains("acquisition actor=501")),
            ScenarioId::SupervisorProcess => assert!(trace.contains("supervisor actor=601")),
            ScenarioId::StorageLifecycle => {
                assert!(trace.contains("storage actor=701 event=phase"));
                assert!(trace.contains("storage actor=701 event=crash"));
                assert!(trace.contains("storage actor=701 event=accounting"));
                assert!(trace.contains("storage actor=701 event=finalize"));
            }
        }
    }
    assert_eq!(scenario_names.len(), ScenarioId::ALL.len());
    Ok(())
}

#[test]
fn storage_faults_hit_single_main_lifecycle_and_preserve_channels()
-> Result<(), Box<dyn std::error::Error>> {
    let mut plan = ScenarioPlan::default_for(ScenarioId::StorageLifecycle);
    for fault in StorageFault::ALL {
        plan.faults.push(FaultSpec::Storage {
            ordinal: fault.ordinal(),
            fault,
        });
    }
    plan.validate()?;
    for seed in [1_u64, 9, 42] {
        let first = run_scenario(SimSeed::new(seed), &plan)?;
        let second = run_scenario(SimSeed::new(seed), &plan)?;
        let case = format!("combined storage faults seed {seed}");
        assert_deterministic(&first, &second, &case);
        assert_eq!(
            first.outcome,
            RunOutcome::Passed,
            "{case}: {}",
            first.render_report()
        );
        assert_eq!(
            first.replay_command,
            expected_replay_command(SimSeed::new(seed), &plan, &first)?
        );
        let output = String::from_utf8(first.output.clone())?;
        assert_eq!(field(&output, "faults_applied")?, "8");
        assert_eq!(field(&output, "faults_verified")?, "8");
        assert_eq!(field(&output, "artifacts")?, "10");
        assert_eq!(field(&output, "phases")?, "16");
        assert_eq!(field(&output, "crash_verified")?, "true");
        assert_eq!(field(&output, "finalization_verified")?, "true");
        assert_eq!(field(&output, "open_handles")?, "0");
        assert_eq!(field(&output, "history_dropped")?, "0");
        assert!(field(&output, "crashes")?.parse::<u64>()? >= 2);
        assert!(field(&output, "short_writes")?.parse::<u64>()? >= 1);
        assert!(field(&output, "injected_faults")?.parse::<u64>()? >= 5);
        for fault in StorageFault::ALL {
            assert!(output.contains(&format!(
                "fault={} recovered=1 durable_after=1",
                fault.name()
            )));
        }
        let trace = String::from_utf8(first.trace.bytes.clone())?;
        assert_eq!(
            trace
                .lines()
                .filter(|line| line.contains("storage actor=701 event=fault "))
                .count(),
            StorageFault::ALL.len()
        );
        for fault in StorageFault::ALL {
            assert!(trace.contains(&format!(
                "storage actor=701 event=fault fault={} injected=1 recovered=1 durable_after=1",
                fault.name()
            )));
        }
        for phase in [
            "raw_evt3",
            "mcap_recording",
            "derived_mcap",
            "staged_rrd",
            "piezo_spool",
            "settings",
            "replay_index",
            "clip_export",
        ] {
            assert!(
                trace.contains(&format!(
                    "storage actor=701 event=phase phase={phase} outcome=recovered"
                )),
                "{case}: missing recovered phase {phase}:\n{trace}"
            );
        }
        for phase in ["native_rrd", "export_directory"] {
            assert!(trace.contains(&format!(
                "storage actor=701 event=phase phase={phase} outcome=completed"
            )));
        }
        assert!(
            trace.contains("storage actor=701 event=phase phase=quarantine outcome=quarantined")
        );
        assert!(trace.contains("durable_artifacts=10 verified=1"));
        assert!(trace.contains(
            "storage actor=701 event=finalize artifacts=10 faults_recovered=8 verified=1"
        ));
        assert_eq!(
            first
                .oracle_execution
                .evaluation_count(OracleId::Storage, "storage.fault"),
            StorageFault::ALL.len() as u64
        );
        assert!(
            first
                .oracle_execution
                .evaluation_count(OracleId::Storage, "storage.phase")
                >= 16
        );
        assert!(
            first
                .oracle_execution
                .evaluation_count(OracleId::Storage, "storage.crash")
                >= 1
        );
    }
    Ok(())
}
