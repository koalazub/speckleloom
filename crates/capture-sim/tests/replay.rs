use capture_sim::{
    FaultSpec, ReplayFault, RunOutcome, ScenarioId, ScenarioPlan, SimSeed, TraceHash, run_scenario,
};
use native_replay::replay_core::{
    DIAGNOSTICS_MIN_INTERVAL, DiagnosticsPriority, DiagnosticsScheduler, ImmediateFrame, Playback,
    PreviewRuntime, ReplayTime, ReplayWaitKind, ReplayWaitPlan, SourceState, pacing_delay,
    replay_wait_plan, synthetic_wait_plan,
};
use sha2::{Digest, Sha256};
use std::time::Duration;

fn test_error(message: impl Into<String>) -> Box<dyn std::error::Error> {
    Box::new(std::io::Error::other(message.into()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn replay_plan() -> ScenarioPlan {
    ScenarioPlan::default_for(ScenarioId::ReplayWorker)
}

#[test]
fn replay_core_wait_plan_and_pacing_contract_is_deterministic()
-> Result<(), Box<dyn std::error::Error>> {
    let now = ReplayTime::from_nanoseconds(1_000);
    let deadline = ReplayTime::from_nanoseconds(9_000);
    let clean = PreviewRuntime::RunningClean;
    let dirty = PreviewRuntime::RunningDirty;
    let paused_dirty = PreviewRuntime::PausedDirty;

    assert_eq!(
        replay_wait_plan(
            ImmediateFrame::Requested,
            Playback::Paused,
            false,
            SourceState::Exhausted,
            &clean,
            deadline,
            now,
        ),
        ReplayWaitPlan::Immediate
    );
    assert_eq!(
        replay_wait_plan(
            ImmediateFrame::NotRequested,
            Playback::Playing,
            false,
            SourceState::Exhausted,
            &clean,
            deadline,
            now,
        ),
        ReplayWaitPlan::Idle
    );
    assert_eq!(
        replay_wait_plan(
            ImmediateFrame::NotRequested,
            Playback::Paused,
            true,
            SourceState::Exhausted,
            &clean,
            deadline,
            now,
        ),
        ReplayWaitPlan::Idle
    );
    assert_eq!(
        replay_wait_plan(
            ImmediateFrame::NotRequested,
            Playback::Playing,
            true,
            SourceState::Exhausted,
            &clean,
            deadline,
            now,
        ),
        ReplayWaitPlan::Until {
            deadline,
            kind: ReplayWaitKind::LoopFrame,
        }
    );
    assert_eq!(
        replay_wait_plan(
            ImmediateFrame::NotRequested,
            Playback::Playing,
            true,
            SourceState::Exhausted,
            &clean,
            deadline,
            deadline,
        ),
        ReplayWaitPlan::Immediate
    );
    assert_eq!(
        replay_wait_plan(
            ImmediateFrame::NotRequested,
            Playback::Paused,
            false,
            SourceState::Exhausted,
            &dirty,
            deadline,
            now,
        ),
        ReplayWaitPlan::Until {
            deadline,
            kind: ReplayWaitKind::Frame,
        }
    );
    assert_eq!(
        replay_wait_plan(
            ImmediateFrame::NotRequested,
            Playback::Paused,
            false,
            SourceState::Exhausted,
            &paused_dirty,
            deadline,
            now,
        ),
        ReplayWaitPlan::Idle
    );
    assert_eq!(
        replay_wait_plan(
            ImmediateFrame::NotRequested,
            Playback::Playing,
            false,
            SourceState::Active,
            &clean,
            deadline,
            now,
        ),
        ReplayWaitPlan::Immediate
    );
    assert_eq!(
        synthetic_wait_plan(&clean, deadline, now),
        ReplayWaitPlan::Idle
    );
    assert_eq!(
        synthetic_wait_plan(&dirty, deadline, now),
        ReplayWaitPlan::Until {
            deadline,
            kind: ReplayWaitKind::Frame,
        }
    );
    assert_eq!(
        synthetic_wait_plan(&dirty, deadline, deadline),
        ReplayWaitPlan::Immediate
    );
    assert_eq!(
        synthetic_wait_plan(&paused_dirty, deadline, now),
        ReplayWaitPlan::Idle
    );
    assert_eq!(pacing_delay(1_000, 1_001_000, 0.5), Duration::from_secs(2));
    Ok(())
}

#[test]
fn replay_core_diagnostics_scheduler_coalesces_and_honors_forced_updates()
-> Result<(), Box<dyn std::error::Error>> {
    let start = ReplayTime::from_nanoseconds(1_000_000);
    let mut scheduler = DiagnosticsScheduler::default();
    let mut published = 0_u64;
    for frame in 0..600_u64 {
        let clock = ReplayTime::from_nanoseconds(start.nanoseconds() + frame * 4_166_000);
        scheduler.request(clock, DiagnosticsPriority::Coalesced);
        while let Some(ticket) = scheduler.take(clock) {
            scheduler.complete(clock, ticket);
            published += 1;
        }
    }
    let counters = scheduler.counters();
    assert_eq!(counters.requested, 600);
    assert_eq!(counters.published, published);
    assert_eq!(counters.forced, 0);
    let uncoalesced = published + u64::from(scheduler.pending_deadline().is_some());
    assert_eq!(counters.coalesced, 600 - uncoalesced);
    assert!((15..=20).contains(&published), "{published}");
    assert!(counters.coalesced > 570);

    let start = ReplayTime::from_nanoseconds(2_000_000);
    let mut scheduler = DiagnosticsScheduler::default();
    scheduler.request(start, DiagnosticsPriority::Forced);
    let initial = scheduler
        .take(start)
        .ok_or_else(|| test_error("initial diagnostics"))?;
    assert!(initial.forced);
    scheduler.complete(start, initial);
    let early = start.saturating_add(Duration::from_millis(10));
    scheduler.request(early, DiagnosticsPriority::Coalesced);
    assert!(scheduler.take(early).is_none());
    assert_eq!(
        scheduler.pending_deadline(),
        Some(start.saturating_add(DIAGNOSTICS_MIN_INTERVAL))
    );
    let forced_at = start.saturating_add(Duration::from_millis(20));
    scheduler.request(forced_at, DiagnosticsPriority::Forced);
    assert_eq!(scheduler.pending_deadline(), Some(forced_at));
    let forced = scheduler
        .take(forced_at)
        .ok_or_else(|| test_error("forced diagnostics"))?;
    assert!(forced.forced);
    scheduler.complete(forced_at, forced);
    assert!(scheduler.take(forced_at).is_none());
    let coalesced_at = start.saturating_add(Duration::from_millis(30));
    scheduler.request(coalesced_at, DiagnosticsPriority::Coalesced);
    let flush_at = start.saturating_add(Duration::from_millis(40));
    scheduler.flush(flush_at);
    let flushed = scheduler
        .take(flush_at)
        .ok_or_else(|| test_error("flushed diagnostics"))?;
    assert!(!flushed.forced);
    scheduler.complete(flush_at, flushed);
    let counters = scheduler.counters();
    assert_eq!(counters.requested, 4);
    assert_eq!(counters.published, 3);
    assert_eq!(counters.forced, 2);
    assert_eq!(counters.coalesced, 1);
    Ok(())
}

#[test]
fn replay_worker_seeds_replay_identically_and_complete_both_sessions()
-> Result<(), Box<dyn std::error::Error>> {
    for seed in [1_u64, 2, 3, 4] {
        let plan = replay_plan();
        let first = run_scenario(SimSeed::new(seed), &plan)?;
        let second = run_scenario(SimSeed::new(seed), &plan)?;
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
        let output = String::from_utf8(first.output.clone())?;
        assert!(output.contains("scenario=replay_worker"));
        assert!(output.contains("sessions=2"));
        assert!(output.contains("generation=7"));
        assert!(output.contains("generation=8"));
        let trace = String::from_utf8(first.trace.bytes.clone())?;
        assert!(trace.contains("replay actor=102 event=lifecycle state=created"));
        assert!(trace.contains("replay actor=102 event=lifecycle state=ready"));
        assert!(trace.contains("replay actor=102 event=command"));
        assert!(trace.contains("replay actor=102 event=export"));
        assert!(trace.contains("replay actor=102 event=output"));
        assert!(trace.contains("replay actor=102 event=finalized"));
        assert!(trace.contains("replay actor=202 event=lifecycle state=created"));
        assert!(trace.contains("event=finalized"));
    }
    Ok(())
}

#[test]
fn replay_worker_slow_consumer_replaces_frames_and_drains_cleanly()
-> Result<(), Box<dyn std::error::Error>> {
    let plan = replay_plan();
    let report = run_scenario(SimSeed::new(4), &plan)?;
    assert_eq!(report.outcome, RunOutcome::Passed);
    let output = String::from_utf8(report.output.clone())?;
    let session_b = output
        .lines()
        .find(|line| line.starts_with("session generation=8 "))
        .ok_or_else(|| test_error("session b summary"))?;
    assert!(session_b.contains("outcome=clean"), "{session_b}");
    assert!(
        !session_b.contains("dropped_frames=0"),
        "slow consumer did not replace frames: {session_b}"
    );
    let trace = String::from_utf8(report.trace.bytes.clone())?;
    assert!(trace.contains("event=output output=enqueued packet=frame"));
    assert!(trace.contains("event=output output=written packet=frame"));
    assert!(trace.contains("event=output output=closed"));
    Ok(())
}

#[test]
fn replay_fault_matrix_replays_identically_and_preserves_oracles()
-> Result<(), Box<dyn std::error::Error>> {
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
        let first = run_scenario(SimSeed::new(9), &plan)?;
        let second = run_scenario(SimSeed::new(9), &plan)?;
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
        let trace = String::from_utf8(first.trace.bytes.clone())?;
        assert!(trace.contains("fault_injected kind=replay_fault"));
        assert!(trace.contains(&format!("fault={}", fault.name())));
        let output = String::from_utf8(first.output.clone())?;
        assert!(output.contains("faults_applied=1"), "{output}");
    }
    Ok(())
}

#[test]
fn every_scenario_seed_replays_exact_trace_and_output_hashes()
-> Result<(), Box<dyn std::error::Error>> {
    for &scenario in ScenarioId::ALL {
        let plan = ScenarioPlan::default_for(scenario);
        let plan_json = plan.canonical_json()?;
        for seed in [1_u64, 2, 3, 7, 42, 99, 1024, 65_535] {
            let first = run_scenario(SimSeed::new(seed), &plan)?;
            let second = run_scenario(SimSeed::new(seed), &plan)?;
            assert_eq!(
                first.outcome,
                RunOutcome::Passed,
                "scenario {} seed {seed}: {}",
                scenario.name(),
                first.render_report()
            );
            assert_eq!(second.outcome, RunOutcome::Passed);
            assert_eq!(first.trace.bytes, second.trace.bytes);
            assert_eq!(first.trace.hash, second.trace.hash);
            assert_eq!(first.output, second.output);
            assert_eq!(first.output_hash, second.output_hash);
            assert_eq!(
                first.trace.hash,
                TraceHash::from_hex(&sha256_hex(&first.trace.bytes))?
            );
            let expected_command = format!(
                "capture-sim replay --seed {seed} --plan-json '{plan_json}' --expected-trace-hash {} --expected-output-hash {}",
                first.trace.hash.to_hex(),
                first.output_hash.to_hex()
            );
            assert_eq!(first.replay_command, expected_command);
            let output = String::from_utf8(first.output.clone())?;
            assert!(output.contains(&format!("scenario={}", scenario.name())));
        }
    }
    Ok(())
}

#[test]
fn replay_timeout_and_late_completion_outcomes_are_typed()
-> Result<(), Box<dyn std::error::Error>> {
    let mut timeout_plan = replay_plan();
    timeout_plan.faults.push(FaultSpec::Replay {
        ordinal: 17,
        fault: ReplayFault::ExportTimeout,
    });
    let timeout = run_scenario(SimSeed::new(5), &timeout_plan)?;
    assert_eq!(timeout.outcome, RunOutcome::Passed);
    let timeout_trace = String::from_utf8(timeout.trace.bytes.clone())?;
    assert!(timeout_trace.contains("event=export request_id=17 phase=failed"));
    assert!(timeout_trace.contains("event=lifecycle state=finalized"));
    let timeout_output = String::from_utf8(timeout.output.clone())?;
    assert!(timeout_output.contains("generation=7 outcome=failed"));

    let mut late_plan = replay_plan();
    late_plan.faults.push(FaultSpec::Replay {
        ordinal: 17,
        fault: ReplayFault::LateCompletion,
    });
    let late = run_scenario(SimSeed::new(5), &late_plan)?;
    assert_eq!(late.outcome, RunOutcome::Passed);
    let late_trace = String::from_utf8(late.trace.bytes.clone())?;
    assert!(late_trace.contains("phase=completed"));
    assert!(late_trace.contains("phase=late_completion_ignored"));
    Ok(())
}

#[test]
fn replay_output_failures_finalize_as_failed_with_closed_output()
-> Result<(), Box<dyn std::error::Error>> {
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
        let report = run_scenario(SimSeed::new(6), &plan)?;
        assert_eq!(
            report.outcome,
            RunOutcome::Passed,
            "fault {}: {}",
            fault.name(),
            report.render_report()
        );
        let trace = String::from_utf8(report.trace.bytes.clone())?;
        assert!(trace.contains("replay actor=202 event=output output=closed"));
        assert!(trace.contains("replay actor=202 event=finalized"));
        let output = String::from_utf8(report.output.clone())?;
        assert!(
            output.contains("generation=8 outcome=failed"),
            "fault {}: {output}",
            fault.name()
        );
    }
    Ok(())
}
