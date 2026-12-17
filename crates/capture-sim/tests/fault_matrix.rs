use std::collections::BTreeSet;

use capture_sim::supervisor::SupervisorFault;
use capture_sim::{
    AcquisitionFault, ActorId, FAULT_KIND_NAMES, FaultSpec, OracleId, OracleRegistry, ReplayFault,
    RunFailure, RunOutcome, RunReport, ScenarioId, ScenarioPlan, SimSeed, StorageFault,
    run_scenario,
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

fn application_fault_kind(fault: FaultSpec) -> &'static str {
    match fault {
        FaultSpec::DelayWake { .. } => "delay_wake",
        FaultSpec::StallWake { .. } => "stall_wake",
        FaultSpec::DropMessage { .. } => "drop_message",
        FaultSpec::DuplicateMessage { .. } => "duplicate_message",
        FaultSpec::CorruptSequence { .. } => "corrupt_sequence",
        FaultSpec::Replay { .. } => "replay_fault",
        FaultSpec::Acquisition { .. } => "acquisition_fault",
        FaultSpec::Supervisor { .. } => "supervisor_fault",
        FaultSpec::Storage { .. } => "storage_fault",
    }
}

fn replay_fault_kind(fault: ReplayFault) -> &'static str {
    match fault {
        ReplayFault::MalformedFrame => "malformed_frame",
        ReplayFault::TruncatedFrame => "truncated_frame",
        ReplayFault::OversizedFrame => "oversized_frame",
        ReplayFault::UnknownEnum => "unknown_enum",
        ReplayFault::StaleGeneration => "stale_generation",
        ReplayFault::DuplicateCommand => "duplicate_command",
        ReplayFault::OutputQueueFull => "output_queue_full",
        ReplayFault::OutputStall => "output_stall",
        ReplayFault::OutputEpipe => "output_epipe",
        ReplayFault::OutputDrainTimeout => "output_drain_timeout",
        ReplayFault::DiskFailure => "disk_failure",
        ReplayFault::SourceMutation => "source_mutation",
        ReplayFault::SourceCorruption => "source_corruption",
        ReplayFault::LateCompletion => "late_completion",
        ReplayFault::ExportTimeout => "export_timeout",
        ReplayFault::RelocateFailure => "relocate_failure",
        ReplayFault::IndexFailure => "index_failure",
        ReplayFault::PreviewError => "preview_error",
    }
}

fn expected_replay_command(seed: SimSeed, plan: &ScenarioPlan, report: &RunReport) -> String {
    format!(
        "capture-sim replay --seed {} --plan-json '{}' --expected-trace-hash {} --expected-output-hash {}",
        seed.value(),
        plan.canonical_json().unwrap(),
        report.trace.hash.to_hex(),
        report.output_hash.to_hex()
    )
}

fn plan_with_fault(scenario: ScenarioId, fault: FaultSpec) -> ScenarioPlan {
    let mut plan = ScenarioPlan::default_for(scenario);
    plan.faults.push(fault);
    plan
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
fn application_fault_matrix_covers_all_kinds_and_replays_deterministically() {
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
        assert_eq!(application_fault_kind(fault), fault.kind_name());
        for seed in [3_u64, 9, 42] {
            let first = run_scenario(SimSeed::new(seed), &plan).unwrap();
            let second = run_scenario(SimSeed::new(seed), &plan).unwrap();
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
                expected_replay_command(SimSeed::new(seed), &plan, &first)
            );
            let trace = String::from_utf8(first.trace.bytes.clone()).unwrap();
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
    assert_eq!(application_fault_kind(stall_fault), "stall_wake");
    for seed in [3_u64, 9, 42] {
        let first = run_scenario(SimSeed::new(seed), &stall_plan).unwrap();
        let second = run_scenario(SimSeed::new(seed), &stall_plan).unwrap();
        assert_deterministic(&first, &second, &format!("stall seed {seed}"));
        assert_eq!(
            first.replay_command,
            expected_replay_command(SimSeed::new(seed), &stall_plan, &first)
        );
        let trace = String::from_utf8(first.trace.bytes.clone()).unwrap();
        assert!(trace.contains("fault_injected kind=stall_wake"));
        assert!(trace.contains("wake_canceled"));
        if seed == 9 {
            match &first.outcome {
                RunOutcome::Failed(RunFailure::Oracle(failure)) => {
                    assert_eq!(failure.oracle, OracleId::Liveness);
                    assert_eq!(failure.violation.family(), "liveness");
                    assert_eq!(failure.code(), "liveness.stalled");
                }
                other => panic!("expected typed liveness oracle failure, got {other:?}"),
            }
            let report = first.render_report();
            assert!(report.contains("status=failed"));
            assert!(report.contains("failure=oracle"));
            assert!(report.contains("detail=liveness oracle failed"));
            assert!(report.contains(&format!("replay_command={}", first.replay_command)));
        }
    }
    covered_kinds.insert(stall_fault.kind_name());
    covered_kinds.insert("replay_fault");

    for fault in AcquisitionFault::ALL {
        let spec = FaultSpec::Acquisition {
            ordinal: fault.ordinal(),
            fault,
        };
        assert_eq!(application_fault_kind(spec), "acquisition_fault");
        assert_eq!(spec.kind_name(), "acquisition_fault");
        let plan = plan_with_fault(ScenarioId::AcquisitionRecording, spec);
        for seed in [3_u64, 9, 42] {
            let first = run_scenario(SimSeed::new(seed), &plan).unwrap();
            let second = run_scenario(SimSeed::new(seed), &plan).unwrap();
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
                expected_replay_command(SimSeed::new(seed), &plan, &first)
            );
            let trace = String::from_utf8(first.trace.bytes.clone()).unwrap();
            assert!(trace.contains("fault_injected kind=acquisition_fault"));
            assert!(trace.contains(&format!("fault={}", fault.name())));
            let output = String::from_utf8(first.output.clone()).unwrap();
            assert!(output.contains("faults_applied=1"), "{case}: {output}");
        }
    }
    covered_kinds.insert("acquisition_fault");

    for fault in SupervisorFault::ALL {
        let spec = FaultSpec::Supervisor { fault };
        assert_eq!(application_fault_kind(spec), "supervisor_fault");
        assert_eq!(spec.kind_name(), "supervisor_fault");
        let plan = plan_with_fault(ScenarioId::SupervisorProcess, spec);
        for seed in [3_u64, 9, 42] {
            let first = run_scenario(SimSeed::new(seed), &plan).unwrap();
            let second = run_scenario(SimSeed::new(seed), &plan).unwrap();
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
                expected_replay_command(SimSeed::new(seed), &plan, &first)
            );
            let trace = String::from_utf8(first.trace.bytes.clone()).unwrap();
            assert!(trace.contains("fault_injected kind=supervisor_fault"));
            assert!(trace.contains(&format!("fault={}", fault.name())));
            let output = String::from_utf8(first.output.clone()).unwrap();
            assert!(output.contains("faults_applied=1"), "{case}: {output}");
            assert!(output.contains(&format!("fault={}", fault.name())));
        }
    }
    covered_kinds.insert("supervisor_fault");

    for fault in StorageFault::ALL {
        let spec = FaultSpec::Storage {
            ordinal: fault.ordinal(),
            fault,
        };
        assert_eq!(application_fault_kind(spec), "storage_fault");
        assert_eq!(spec.kind_name(), "storage_fault");
        let plan = plan_with_fault(ScenarioId::StorageLifecycle, spec);
        for seed in [3_u64, 9, 42] {
            let first = run_scenario(SimSeed::new(seed), &plan).unwrap();
            let second = run_scenario(SimSeed::new(seed), &plan).unwrap();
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
                expected_replay_command(SimSeed::new(seed), &plan, &first)
            );
            let trace = String::from_utf8(first.trace.bytes.clone()).unwrap();
            assert!(trace.contains("fault_injected kind=storage_fault"));
            assert!(trace.contains(&format!("fault={}", fault.name())));
            assert!(trace.contains("storage actor=701 event=fault"));
            let output = String::from_utf8(first.output.clone()).unwrap();
            assert!(output.contains("faults_applied=1"), "{case}: {output}");
            assert!(output.contains("faults_verified=1"), "{case}: {output}");
            assert!(
                output.contains(&format!(
                    "fault={} recovered=1 durable_after=1",
                    fault.name()
                )),
                "{case}: {output}"
            );
            assert!(output.contains("finalization_verified=true"));
        }
        covered_kinds.insert("storage_fault");
    }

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
}

#[test]
fn replay_fault_matrix_covers_every_replay_fault_variant() {
    let mut covered = BTreeSet::new();
    for &(ordinal, fault) in REPLAY_FAULT_CASES {
        assert_eq!(replay_fault_kind(fault), fault.name());
        for seed in [1_u64, 9] {
            let spec = FaultSpec::Replay { ordinal, fault };
            assert_eq!(application_fault_kind(spec), "replay_fault");
            let plan = plan_with_fault(ScenarioId::ReplayWorker, spec);
            let first = run_scenario(SimSeed::new(seed), &plan).unwrap();
            let second = run_scenario(SimSeed::new(seed), &plan).unwrap();
            let case = format!(
                "replay fault {} ordinal {ordinal} seed {seed}",
                fault.name()
            );
            assert_deterministic(&first, &second, &case);
            assert_eq!(
                first.replay_command,
                expected_replay_command(SimSeed::new(seed), &plan, &first)
            );
            let trace = String::from_utf8(first.trace.bytes.clone()).unwrap();
            assert!(trace.contains("fault_injected kind=replay_fault"));
            assert!(trace.contains(&format!("fault={}", fault.name())));
            let output = String::from_utf8(first.output.clone()).unwrap();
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
        covered.insert(replay_fault_kind(fault));
    }
    let expected = ALL_REPLAY_FAULTS
        .iter()
        .copied()
        .map(|fault| {
            assert_eq!(replay_fault_kind(fault), fault.name());
            fault.name()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(expected.len(), ALL_REPLAY_FAULTS.len());
    assert_eq!(covered, expected);
}

#[test]
fn fault_plan_json_round_trips_every_fault_kind() {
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
        let json = plan.canonical_json().unwrap();
        let parsed = ScenarioPlan::from_json_str(&json).unwrap();
        assert_eq!(parsed, plan);
        assert_eq!(parsed.faults[0], fault);
        assert_eq!(parsed.faults[0].kind_name(), fault.kind_name());
        assert_eq!(application_fault_kind(fault), fault.kind_name());
        assert_eq!(
            parsed.config_hash().unwrap().to_hex(),
            plan.config_hash().unwrap().to_hex()
        );
        kinds.insert(parsed.faults[0].kind_name());
    }
    assert_eq!(
        kinds,
        FAULT_KIND_NAMES.iter().copied().collect::<BTreeSet<_>>()
    );
}

#[test]
fn standard_oracle_registry_exposes_every_typed_invariant() {
    let registry = OracleRegistry::standard();
    assert_eq!(registry.len(), OracleId::ALL.len());
    assert!(!registry.is_empty());
    let mut names = BTreeSet::new();
    let mut codes = BTreeSet::new();
    for &id in OracleId::ALL {
        assert!(registry.contains(id));
        assert!(names.insert(id.name()));
        assert!(codes.insert(id.code()));
        assert!(!id.name().is_empty());
    }
    assert_eq!(names.len(), OracleId::ALL.len());
    assert_eq!(codes.len(), OracleId::ALL.len());
}

#[test]
fn every_scenario_default_plan_validates_runs_and_executes_every_oracle() {
    let registry = OracleRegistry::standard();
    let mut scenario_names = BTreeSet::new();
    for &scenario in ScenarioId::ALL {
        assert!(scenario_names.insert(scenario.name()));
        let plan = ScenarioPlan::default_for(scenario);
        plan.validate().unwrap();
        assert!(plan.faults.is_empty());
        let canonical = plan.canonical_json().unwrap();
        let parsed = ScenarioPlan::from_json_str(&canonical).unwrap();
        assert_eq!(parsed, plan);
        assert_eq!(parsed.config_hash().unwrap(), plan.config_hash().unwrap());
        let first = run_scenario(SimSeed::new(9), &plan).unwrap();
        let second = run_scenario(SimSeed::new(9), &plan).unwrap();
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
        }
        let trace = String::from_utf8(first.trace.bytes.clone()).unwrap();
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
}
