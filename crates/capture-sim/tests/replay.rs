use capture_sim::{
    FaultSpec, ReplayFault, RunOutcome, ScenarioId, ScenarioPlan, SimSeed, run_scenario,
};

fn replay_plan() -> ScenarioPlan {
    ScenarioPlan::default_for(ScenarioId::ReplayWorker)
}

#[test]
fn replay_worker_seeds_replay_identically_and_complete_both_sessions() {
    for seed in [1_u64, 2, 3, 4] {
        let plan = replay_plan();
        let first = run_scenario(SimSeed::new(seed), &plan).expect("first run");
        let second = run_scenario(SimSeed::new(seed), &plan).expect("second run");
        assert_eq!(
            first.outcome,
            RunOutcome::Passed,
            "seed {seed}: {:?}",
            first.render_report()
        );
        assert_eq!(second.outcome, RunOutcome::Passed);
        assert_eq!(first.trace.bytes, second.trace.bytes);
        assert_eq!(first.trace.hash, second.trace.hash);
        assert_eq!(first.output, second.output);
        assert_eq!(first.output_hash, second.output_hash);
        assert!(first.trace.stats.stored_records > 0);
        let output = String::from_utf8(first.output.clone()).expect("utf8 output");
        assert!(output.contains("scenario=replay_worker"));
        assert!(output.contains("sessions=2"));
        assert!(output.contains("generation=7"));
        assert!(output.contains("generation=8"));
        let trace = String::from_utf8(first.trace.bytes.clone()).expect("utf8 trace");
        assert!(trace.contains("replay actor=102 event=lifecycle state=created"));
        assert!(trace.contains("replay actor=102 event=lifecycle state=ready"));
        assert!(trace.contains("replay actor=102 event=command"));
        assert!(trace.contains("replay actor=102 event=export"));
        assert!(trace.contains("replay actor=102 event=output"));
        assert!(trace.contains("replay actor=102 event=finalized"));
        assert!(trace.contains("replay actor=202 event=lifecycle state=created"));
        assert!(trace.contains("event=finalized"));
    }
}

#[test]
fn replay_worker_slow_consumer_replaces_frames_and_drains_cleanly() {
    let plan = replay_plan();
    let report = run_scenario(SimSeed::new(4), &plan).expect("run");
    assert_eq!(report.outcome, RunOutcome::Passed);
    let output = String::from_utf8(report.output.clone()).expect("utf8 output");
    let session_b = output
        .lines()
        .find(|line| line.starts_with("session generation=8 "))
        .expect("session b summary");
    assert!(session_b.contains("outcome=clean"), "{session_b}");
    assert!(
        !session_b.contains("dropped_frames=0"),
        "slow consumer did not replace frames: {session_b}"
    );
    let trace = String::from_utf8(report.trace.bytes.clone()).expect("utf8 trace");
    assert!(trace.contains("event=output output=enqueued packet=frame"));
    assert!(trace.contains("event=output output=written packet=frame"));
    assert!(trace.contains("event=output output=closed"));
}

#[test]
fn replay_fault_matrix_replays_identically_and_preserves_oracles() {
    let cases = [
        (1, ReplayFault::SourceMutation),
        (1, ReplayFault::SourceCorruption),
        (1, ReplayFault::IndexFailure),
        (4, ReplayFault::UnknownEnum),
        (5, ReplayFault::StaleGeneration),
        (6, ReplayFault::DuplicateCommand),
        (7, ReplayFault::PreviewError),
        (10, ReplayFault::OutputQueueFull),
        (10, ReplayFault::OutputStall),
        (10, ReplayFault::OutputEpipe),
        (17, ReplayFault::DiskFailure),
        (17, ReplayFault::ExportTimeout),
        (17, ReplayFault::LateCompletion),
        (22, ReplayFault::RelocateFailure),
        (101, ReplayFault::OutputQueueFull),
        (101, ReplayFault::OutputStall),
        (101, ReplayFault::OutputEpipe),
    ];
    for (ordinal, fault) in cases {
        let mut plan = replay_plan();
        plan.faults.push(FaultSpec::Replay { ordinal, fault });
        let first = run_scenario(SimSeed::new(9), &plan).expect("first run");
        let second = run_scenario(SimSeed::new(9), &plan).expect("second run");
        assert_eq!(
            first.outcome,
            RunOutcome::Passed,
            "ordinal {ordinal} fault {}: {}",
            fault.name(),
            first.render_report()
        );
        assert_eq!(second.outcome, RunOutcome::Passed);
        assert_eq!(
            first.trace.bytes,
            second.trace.bytes,
            "fault {} trace differed",
            fault.name()
        );
        assert_eq!(first.output, second.output);
        let trace = String::from_utf8(first.trace.bytes.clone()).expect("utf8 trace");
        assert!(trace.contains("fault_injected kind=replay_fault"));
        assert!(trace.contains(&format!("fault={}", fault.name())));
        let output = String::from_utf8(first.output.clone()).expect("utf8 output");
        assert!(output.contains("faults_applied=1"), "{output}");
    }
}

#[test]
fn replay_timeout_and_late_completion_outcomes_are_typed() {
    let mut timeout_plan = replay_plan();
    timeout_plan.faults.push(FaultSpec::Replay {
        ordinal: 17,
        fault: ReplayFault::ExportTimeout,
    });
    let timeout = run_scenario(SimSeed::new(5), &timeout_plan).expect("timeout run");
    assert_eq!(timeout.outcome, RunOutcome::Passed);
    let timeout_trace = String::from_utf8(timeout.trace.bytes.clone()).expect("utf8 trace");
    assert!(timeout_trace.contains("event=export request_id=17 phase=failed"));
    assert!(timeout_trace.contains("event=lifecycle state=finalized"));
    let timeout_output = String::from_utf8(timeout.output.clone()).expect("utf8 output");
    assert!(timeout_output.contains("generation=7 outcome=failed"));

    let mut late_plan = replay_plan();
    late_plan.faults.push(FaultSpec::Replay {
        ordinal: 17,
        fault: ReplayFault::LateCompletion,
    });
    let late = run_scenario(SimSeed::new(5), &late_plan).expect("late run");
    assert_eq!(late.outcome, RunOutcome::Passed);
    let late_trace = String::from_utf8(late.trace.bytes.clone()).expect("utf8 trace");
    assert!(late_trace.contains("phase=completed"));
    assert!(late_trace.contains("phase=late_completion_ignored"));
}

#[test]
fn replay_output_failures_finalize_as_failed_with_closed_output() {
    for fault in [
        ReplayFault::OutputQueueFull,
        ReplayFault::OutputStall,
        ReplayFault::OutputEpipe,
    ] {
        let mut plan = replay_plan();
        plan.faults.push(FaultSpec::Replay {
            ordinal: 101,
            fault,
        });
        let report = run_scenario(SimSeed::new(6), &plan).expect("run");
        assert_eq!(
            report.outcome,
            RunOutcome::Passed,
            "fault {}: {}",
            fault.name(),
            report.render_report()
        );
        let trace = String::from_utf8(report.trace.bytes.clone()).expect("utf8 trace");
        assert!(trace.contains("replay actor=202 event=output output=closed"));
        assert!(trace.contains("replay actor=202 event=finalized"));
        let output = String::from_utf8(report.output.clone()).expect("utf8 output");
        assert!(
            output.contains("generation=8 outcome=failed"),
            "fault {}: {output}",
            fault.name()
        );
    }
}
