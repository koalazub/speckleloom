use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use capture_sim::supervisor::SupervisorFault;
use capture_sim::{
    AcquisitionFault, ActorId, BoundFailure, BuildRevision, FaultSpec, MAX_RUN_OUTPUT_BYTES,
    MIN_TRACE_BYTES, OracleId, PlanError, PlanField, ReplayFault, RunError, RunFailure, RunOutcome,
    RunReport, ScenarioId, ScenarioPlan, SimSeed, StorageFault, TraceLimits, run_scenario,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

const CORPUS_SEEDS: [u64; 8] = [1, 2, 3, 7, 42, 99, 1024, 65_535];
const CLI_SEEDS: [u64; 2] = [2, 9];

static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(1);

fn test_error(message: impl Into<String>) -> Box<dyn std::error::Error> {
    Box::new(std::io::Error::other(message.into()))
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let id = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "capture-sim-corpus-{}-{id}-{label}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        match fs::remove_dir_all(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => eprintln!(
                "failed to remove test directory {}: {error}",
                self.path.display()
            ),
        }
    }
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_capture-sim")
}

fn run_cli(arguments: &[&str]) -> Result<Output, Box<dyn std::error::Error>> {
    Ok(Command::new(binary()).args(arguments).output()?)
}

fn stdout(output: &Output) -> Result<String, Box<dyn std::error::Error>> {
    Ok(String::from_utf8(output.stdout.clone())?)
}

fn stderr(output: &Output) -> Result<String, Box<dyn std::error::Error>> {
    Ok(String::from_utf8(output.stderr.clone())?)
}

fn path_text(path: &Path) -> Result<&str, Box<dyn std::error::Error>> {
    path.to_str()
        .ok_or_else(|| test_error(format!("path is not valid UTF-8: {}", path.display())))
}

fn field(output: &str, key: &str) -> Result<String, Box<dyn std::error::Error>> {
    let prefix = format!("{key}=");
    output
        .lines()
        .find_map(|line| line.strip_prefix(&prefix).map(str::to_owned))
        .ok_or_else(|| test_error(format!("missing field {key} in output:\n{output}")))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn expected_replay_command(
    seed: SimSeed,
    plan: &ScenarioPlan,
    report: &RunReport,
) -> Result<String, Box<dyn std::error::Error>> {
    let plan_json = plan.canonical_json()?;
    Ok(format!(
        "capture-sim replay --seed {} --plan-json '{}' --expected-trace-hash {} --expected-output-hash {}",
        seed.value(),
        plan_json,
        report.trace.hash.to_hex(),
        report.output_hash.to_hex()
    ))
}

fn assert_report_invariants(
    report: &RunReport,
    plan: &ScenarioPlan,
    seed: SimSeed,
) -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(report.metadata.seed, seed);
    assert_eq!(report.metadata.scenario, plan.scenario);
    assert_eq!(report.metadata.config_hash, plan.config_hash()?);
    assert_eq!(report.metadata.build_revision, BuildRevision::current());
    assert!(report.steps <= plan.limits.max_steps);
    assert!(report.final_time.nanoseconds() <= plan.limits.max_virtual_time_ns);
    assert!(report.trace.bytes.len() as u64 <= plan.trace.max_bytes);
    assert!(report.trace.stats.stored_records <= plan.trace.max_records);
    assert!(report.trace.stats.stored_bytes <= plan.trace.max_bytes);
    assert!(report.output.len() <= MAX_RUN_OUTPUT_BYTES);
    assert_eq!(report.trace.hash.to_hex(), sha256_hex(&report.trace.bytes));
    assert_eq!(report.output_hash.to_hex(), sha256_hex(&report.output));
    assert_eq!(
        report.replay_command,
        expected_replay_command(seed, plan, report)?
    );
    Ok(())
}

fn flip_hex_digit(input: &str) -> Result<String, Box<dyn std::error::Error>> {
    let mut bytes = input.as_bytes().to_vec();
    let first = bytes
        .first_mut()
        .ok_or_else(|| test_error(format!("cannot flip hex digit in empty input '{input}'")))?;
    let current = *first;
    *first = if current == b'0' { b'1' } else { b'0' };
    Ok(String::from_utf8(bytes)?)
}

fn primary_oracle_evaluation(scenario: ScenarioId) -> (OracleId, &'static str) {
    match scenario {
        ScenarioId::ProtocolPipeline => (OracleId::Protocol, "protocol.request_issued"),
        ScenarioId::AppService => (OracleId::Liveness, "liveness.completion"),
        ScenarioId::ReplayWorker => (OracleId::Replay, "replay.lifecycle"),
        ScenarioId::AcquisitionRecording => (OracleId::Acquisition, "acquisition.recording"),
        ScenarioId::SupervisorProcess => (OracleId::Liveness, "liveness.completion"),
        ScenarioId::StorageLifecycle => (OracleId::Storage, "storage.phase"),
    }
}

fn assert_domain_evaluations(scenario: ScenarioId, report: &RunReport) {
    let (primary_id, primary_kind) = primary_oracle_evaluation(scenario);
    assert!(
        report
            .oracle_execution
            .evaluation_count(primary_id, primary_kind)
            > 0,
        "scenario {} oracle {} did not evaluate {}",
        scenario.name(),
        primary_id.name(),
        primary_kind
    );
    assert!(
        report
            .oracle_execution
            .evaluation_count(OracleId::Bounds, "bounds.steps")
            > 0
    );
    assert!(
        report
            .oracle_execution
            .evaluation_count(OracleId::Accounting, "accounting.event_balance")
            > 0
    );
    assert!(
        report
            .oracle_execution
            .evaluation_count(OracleId::Accounting, "accounting.trace_balance")
            > 0
    );
    assert_eq!(
        report.oracle_execution.total_finish_calls(),
        OracleId::ALL.len() as u64
    );
    for &id in OracleId::ALL {
        if id != primary_id
            && !matches!(
                id,
                OracleId::Bounds | OracleId::Accounting | OracleId::Liveness
            )
        {
            assert_eq!(
                report.oracle_execution.total_evaluations(id),
                0,
                "scenario {} unrelated oracle {} evaluated records",
                scenario.name(),
                id.name()
            );
        }
    }
}

fn failure_label(failure: &RunFailure) -> String {
    match failure {
        RunFailure::Oracle(oracle) => {
            format!("oracle:{}:{}", oracle.oracle.name(), oracle.code())
        }
        RunFailure::Bound(bound) => match bound {
            BoundFailure::Steps { .. } => "bound:steps".to_owned(),
            BoundFailure::VirtualTime { .. } => "bound:virtual_time".to_owned(),
            BoundFailure::PendingWakes { .. } => "bound:pending_wakes".to_owned(),
        },
        RunFailure::Simulation(error) => match error {
            capture_sim::SimulationError::TimeLimit { .. } => "simulation:time_limit".to_owned(),
            capture_sim::SimulationError::OutputTooLarge { .. } => {
                "simulation:output_too_large".to_owned()
            }
            capture_sim::SimulationError::InvalidFault { .. } => {
                "simulation:invalid_fault".to_owned()
            }
            _ => "simulation:other".to_owned(),
        },
        RunFailure::Stalled { .. } => "stalled".to_owned(),
    }
}

fn minimize_seed(
    plan: &ScenarioPlan,
    initial_seed: u64,
) -> Result<Option<(u64, String)>, Box<dyn std::error::Error>> {
    let report = run_scenario(SimSeed::new(initial_seed), plan)?;
    let RunOutcome::Failed(failure) = &report.outcome else {
        return Ok(None);
    };
    let label = failure_label(failure);
    let mut seed = initial_seed;
    for bit in (0..64).rev() {
        let candidate = seed & !(1_u64 << bit);
        if candidate == seed {
            continue;
        }
        let candidate_report = run_scenario(SimSeed::new(candidate), plan)?;
        if let RunOutcome::Failed(candidate_failure) = &candidate_report.outcome
            && failure_label(candidate_failure) == label
        {
            seed = candidate;
        }
    }
    Ok(Some((seed, label)))
}

fn sweep_seed_env(name: &str, default: u64) -> Result<u64, Box<dyn std::error::Error>> {
    let Ok(raw) = env::var(name) else {
        return Ok(default);
    };
    match raw.parse::<u64>() {
        Ok(value) => Ok(value),
        Err(error) => Err(test_error(format!("{name} must be a u64: {error}"))),
    }
}

#[test]
fn seed_corpus_replays_identically_across_scenarios_and_seeds()
-> Result<(), Box<dyn std::error::Error>> {
    for &scenario in ScenarioId::ALL {
        let plan = ScenarioPlan::default_for(scenario);
        let config_hex = plan.config_hash()?.to_hex();
        let mut unique_hashes = BTreeSet::new();
        for seed in CORPUS_SEEDS {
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
            assert_eq!(first.steps, second.steps);
            assert_eq!(first.final_time, second.final_time);
            assert_eq!(first.replay_command, second.replay_command);
            assert!(first.steps > 0);
            assert_eq!(first.kernel.pending, 0);
            assert_report_invariants(&first, &plan, SimSeed::new(seed))?;
            assert_domain_evaluations(scenario, &first);
            assert_domain_evaluations(scenario, &second);
            assert_eq!(first.metadata.config_hash.to_hex(), config_hex);
            assert!(first.render_report().contains("status=passed"));
            let output_text = String::from_utf8(first.output.clone())?;
            assert!(output_text.contains(&format!("scenario={}", scenario.name())));
            let trace_text = String::from_utf8(first.trace.bytes.clone())?;
            assert!(trace_text.contains(&format!("scenario={}", scenario.name())));
            assert!(trace_text.contains("capture-sim-trace 1"));
            unique_hashes.insert(first.trace.hash.to_hex());
        }
        assert!(
            unique_hashes.len() > 1,
            "scenario {} produced one trace hash across seeds",
            scenario.name()
        );
    }
    Ok(())
}

#[test]
fn seed_corpus_fault_plans_replay_identically_across_scenarios_and_seeds()
-> Result<(), Box<dyn std::error::Error>> {
    let cases = [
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
            ScenarioId::ReplayWorker,
            FaultSpec::Replay {
                ordinal: 1,
                fault: ReplayFault::SourceMutation,
            },
        ),
        (
            ScenarioId::ReplayWorker,
            FaultSpec::Replay {
                ordinal: 101,
                fault: ReplayFault::OutputQueueFull,
            },
        ),
        (
            ScenarioId::AcquisitionRecording,
            FaultSpec::Acquisition {
                ordinal: AcquisitionFault::StorageDerivedFailure.ordinal(),
                fault: AcquisitionFault::StorageDerivedFailure,
            },
        ),
        (
            ScenarioId::SupervisorProcess,
            FaultSpec::Supervisor {
                fault: SupervisorFault::ChildHang,
            },
        ),
        (
            ScenarioId::SupervisorProcess,
            FaultSpec::Supervisor {
                fault: SupervisorFault::CleanupBrokerForced,
            },
        ),
        (
            ScenarioId::StorageLifecycle,
            FaultSpec::Storage {
                ordinal: StorageFault::ShortWrite.ordinal(),
                fault: StorageFault::ShortWrite,
            },
        ),
    ];
    for (scenario, fault) in cases {
        for seed in [1_u64, 2, 3, 9, 42] {
            let mut plan = ScenarioPlan::default_for(scenario);
            plan.faults.push(fault);
            let first = run_scenario(SimSeed::new(seed), &plan)?;
            let second = run_scenario(SimSeed::new(seed), &plan)?;
            if seed == 9 {
                assert_eq!(
                    first.outcome,
                    RunOutcome::Passed,
                    "scenario {} fault {} seed {seed}: {}",
                    scenario.name(),
                    fault.kind_name(),
                    first.render_report()
                );
            }
            assert_eq!(first.outcome, second.outcome);
            assert_eq!(first.trace.bytes, second.trace.bytes);
            assert_eq!(first.trace.hash, second.trace.hash);
            assert_eq!(first.output, second.output);
            assert_eq!(first.output_hash, second.output_hash);
            assert_eq!(first.replay_command, second.replay_command);
            assert_report_invariants(&first, &plan, SimSeed::new(seed))?;
            let trace_text = String::from_utf8(first.trace.bytes.clone())?;
            assert!(trace_text.contains("fault_injected"));
            assert!(trace_text.contains(&format!("kind={}", fault.kind_name())));
            match scenario {
                ScenarioId::ProtocolPipeline | ScenarioId::AppService => {}
                ScenarioId::ReplayWorker
                | ScenarioId::AcquisitionRecording
                | ScenarioId::SupervisorProcess
                | ScenarioId::StorageLifecycle => {
                    let output_text = String::from_utf8(first.output.clone())?;
                    assert_eq!(
                        field(&output_text, "faults_applied")?,
                        "1",
                        "scenario {} fault {} seed {seed}: {output_text}",
                        scenario.name(),
                        fault.kind_name()
                    );
                    if scenario == ScenarioId::StorageLifecycle {
                        assert_eq!(field(&output_text, "faults_verified")?, "1");
                        assert_eq!(field(&output_text, "artifacts")?, "10");
                        assert_eq!(field(&output_text, "finalization_verified")?, "true");
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn seed_corpus_cli_runs_and_replays_every_scenario_across_seeds()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDir::new("cli-corpus")?;
    for &scenario in ScenarioId::ALL {
        let plan = ScenarioPlan::default_for(scenario);
        for seed in CLI_SEEDS {
            let seed_text = seed.to_string();
            let trace_path = directory.join(&format!("{}-{seed}.trace", scenario.name()));
            let run = run_cli(&[
                "run",
                "--seed",
                &seed_text,
                "--scenario",
                scenario.name(),
                "--trace",
                path_text(&trace_path)?,
                "--json",
            ])?;
            assert!(
                run.status.success(),
                "scenario {} seed {seed}: {}",
                scenario.name(),
                stderr(&run)?
            );
            let run_stdout = stdout(&run)?;
            let value: Value = serde_json::from_str(run_stdout.trim())?;
            let api = run_scenario(SimSeed::new(seed), &plan)?;
            let config_hex = plan.config_hash()?.to_hex();
            let api_trace_hash = api.trace.hash.to_hex();
            let api_output_hash = api.output_hash.to_hex();
            assert_eq!(
                value.get("status").and_then(Value::as_str),
                Some("passed")
            );
            assert_eq!(value.get("seed").and_then(Value::as_u64), Some(seed));
            assert_eq!(
                value.get("scenario").and_then(Value::as_str),
                Some(scenario.name())
            );
            assert_eq!(
                value.get("config_sha256").and_then(Value::as_str),
                Some(config_hex.as_str())
            );
            assert_eq!(
                value.get("trace_sha256").and_then(Value::as_str),
                Some(api_trace_hash.as_str())
            );
            assert_eq!(
                value.get("output_sha256").and_then(Value::as_str),
                Some(api_output_hash.as_str())
            );
            assert_eq!(
                value.get("steps").and_then(Value::as_u64),
                Some(api.steps)
            );
            assert_eq!(fs::read(&trace_path)?, api.trace.bytes);
            assert_eq!(sha256_hex(&fs::read(&trace_path)?), api_trace_hash);

            let trace_hash = value
                .get("trace_sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| test_error("run json missing trace_sha256"))?;
            let output_hash = value
                .get("output_sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| test_error("run json missing output_sha256"))?;
            let replay = run_cli(&[
                "replay",
                "--seed",
                &seed_text,
                "--scenario",
                scenario.name(),
                "--expected-trace-hash",
                trace_hash,
                "--expected-output-hash",
                output_hash,
                "--json",
            ])?;
            assert!(replay.status.success(), "{}", stderr(&replay)?);
            let replay_value: Value = serde_json::from_str(stdout(&replay)?.trim())?;
            assert_eq!(
                replay_value.get("status").and_then(Value::as_str),
                Some("passed")
            );
            assert_eq!(
                replay_value.get("replay_match").and_then(Value::as_bool),
                Some(true)
            );
            assert_eq!(
                replay_value.get("trace_sha256").and_then(Value::as_str),
                Some(trace_hash)
            );
            assert_eq!(
                replay_value.get("output_sha256").and_then(Value::as_str),
                Some(output_hash)
            );

            let drifted = flip_hex_digit(trace_hash)?;
            let drift = run_cli(&[
                "replay",
                "--seed",
                &seed_text,
                "--scenario",
                scenario.name(),
                "--expected-trace-hash",
                &drifted,
                "--expected-output-hash",
                output_hash,
                "--json",
            ])?;
            assert_eq!(drift.status.code(), Some(1));
            let drift_value: Value = serde_json::from_str(stdout(&drift)?.trim())?;
            assert_eq!(
                drift_value.get("replay_match").and_then(Value::as_bool),
                Some(false)
            );
            assert_eq!(
                drift_value
                    .get("expected_trace_sha256")
                    .and_then(Value::as_str),
                Some(drifted.as_str())
            );
        }
    }
    let list = run_cli(&["list-scenarios"])?;
    assert!(list.status.success());
    let listed = stdout(&list)?;
    let listed = listed.lines().collect::<Vec<_>>();
    let expected = ScenarioId::ALL
        .iter()
        .map(|scenario| scenario.name())
        .collect::<Vec<_>>();
    assert_eq!(listed, expected);
    Ok(())
}

#[test]
fn trace_output_step_and_time_limits_are_bounded_and_typed()
-> Result<(), Box<dyn std::error::Error>> {
    for &scenario in ScenarioId::ALL {
        let base = ScenarioPlan::default_for(scenario);
        let truncation = ScenarioPlan {
            trace: TraceLimits {
                max_records: 8,
                max_bytes: 4096,
            },
            ..base.clone()
        };
        let first = run_scenario(SimSeed::new(11), &truncation)?;
        let second = run_scenario(SimSeed::new(11), &truncation)?;
        assert_eq!(
            first.outcome,
            RunOutcome::Passed,
            "scenario {}: {}",
            scenario.name(),
            first.render_report()
        );
        assert_eq!(first.trace.bytes, second.trace.bytes);
        assert_eq!(first.trace.hash, second.trace.hash);
        assert_eq!(first.output, second.output);
        assert_eq!(first.output_hash, second.output_hash);
        assert_eq!(first.replay_command, second.replay_command);
        assert!(first.trace.stats.stored_records <= 8);
        assert!(first.trace.stats.stored_bytes <= 4096);
        assert!(first.trace.bytes.len() <= 4096);
        assert!(first.trace.stats.dropped_records > 0);
        assert!(first.trace.stats.dropped_bytes > 0);
        assert_eq!(
            first.trace.stats.total_records,
            first.trace.stats.stored_records + first.trace.stats.dropped_records
        );
        assert_report_invariants(&first, &truncation, SimSeed::new(11))?;

        let byte_limited = ScenarioPlan {
            trace: TraceLimits {
                max_records: capture_sim::MAX_TRACE_RECORDS,
                max_bytes: MIN_TRACE_BYTES,
            },
            ..base.clone()
        };
        let byte_report = run_scenario(SimSeed::new(5), &byte_limited)?;
        assert_eq!(
            byte_report.outcome,
            RunOutcome::Passed,
            "scenario {}: {}",
            scenario.name(),
            byte_report.render_report()
        );
        assert!(byte_report.trace.bytes.len() as u64 <= MIN_TRACE_BYTES);
        assert!(byte_report.trace.stats.stored_bytes <= MIN_TRACE_BYTES);
        assert!(byte_report.trace.stats.dropped_bytes > 0);
        assert_report_invariants(&byte_report, &byte_limited, SimSeed::new(5))?;

        let step_plan = ScenarioPlan {
            limits: capture_sim::RunLimits {
                max_steps: 1,
                ..base.limits
            },
            ..base.clone()
        };
        let step_report = run_scenario(SimSeed::new(5), &step_plan)?;
        match &step_report.outcome {
            RunOutcome::Failed(RunFailure::Bound(BoundFailure::Steps { steps, limit })) => {
                assert_eq!(*steps, 1);
                assert_eq!(*limit, 1);
            }
            other => {
                return Err(test_error(format!(
                    "scenario {} expected step bound, got {other:?}",
                    scenario.name()
                )));
            }
        }
        assert!(step_report.render_report().contains("failure=bound"));
        assert_eq!(
            step_report.replay_command,
            expected_replay_command(SimSeed::new(5), &step_plan, &step_report)?
        );
        assert_report_invariants(&step_report, &step_plan, SimSeed::new(5))?;

        let time_plan = ScenarioPlan {
            limits: capture_sim::RunLimits {
                max_virtual_time_ns: 10,
                ..base.limits
            },
            ..base.clone()
        };
        let time_report = run_scenario(SimSeed::new(5), &time_plan)?;
        assert!(
            matches!(
                time_report.outcome,
                RunOutcome::Failed(RunFailure::Bound(BoundFailure::VirtualTime {
                    limit_ns: 10,
                    ..
                }))
            ),
            "scenario {} unexpected time outcome: {:?}",
            scenario.name(),
            time_report.outcome
        );
        assert_eq!(
            time_report.replay_command,
            expected_replay_command(SimSeed::new(5), &time_plan, &time_report)?
        );
        assert_report_invariants(&time_report, &time_plan, SimSeed::new(5))?;

        let pending_plan = ScenarioPlan {
            limits: capture_sim::RunLimits {
                max_pending_wakes: 1,
                ..base.limits
            },
            ..base.clone()
        };
        let pending_report = run_scenario(SimSeed::new(5), &pending_plan)?;
        match scenario {
            ScenarioId::AppService
            | ScenarioId::SupervisorProcess
            | ScenarioId::StorageLifecycle => {
                assert_eq!(
                    pending_report.outcome,
                    RunOutcome::Passed,
                    "scenario {}",
                    scenario.name()
                );
                assert_eq!(pending_report.kernel.peak_pending, 1);
            }
            ScenarioId::ProtocolPipeline
            | ScenarioId::ReplayWorker
            | ScenarioId::AcquisitionRecording => {
                assert!(
                    matches!(
                        pending_report.outcome,
                        RunOutcome::Failed(RunFailure::Bound(BoundFailure::PendingWakes {
                            limit: 1
                        }))
                    ),
                    "scenario {} unexpected pending outcome: {:?}",
                    scenario.name(),
                    pending_report.outcome
                );
            }
        }
        assert_eq!(
            pending_report.replay_command,
            expected_replay_command(SimSeed::new(5), &pending_plan, &pending_report)?
        );
        assert_report_invariants(&pending_report, &pending_plan, SimSeed::new(5))?;
        assert!(first.output.len() <= MAX_RUN_OUTPUT_BYTES);
        assert_eq!(
            first.metadata.trace_schema_version,
            capture_sim::TRACE_SCHEMA_VERSION
        );
        assert_eq!(
            first.metadata.protocol_schema_version,
            capture_sim::PROTOCOL_SCHEMA_VERSION
        );
    }
    Ok(())
}

#[test]
fn invalid_plans_are_rejected_before_execution_with_typed_plan_errors()
-> Result<(), Box<dyn std::error::Error>> {
    let base = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
    let zero_steps = ScenarioPlan {
        limits: capture_sim::RunLimits {
            max_steps: 0,
            ..base.limits
        },
        ..base.clone()
    };
    assert!(matches!(
        run_scenario(SimSeed::new(1), &zero_steps),
        Err(RunError::Plan(PlanError::ZeroField {
            field: PlanField::MaxSteps
        }))
    ));
    let tiny_trace = ScenarioPlan {
        trace: TraceLimits {
            max_records: 1,
            max_bytes: MIN_TRACE_BYTES - 1,
        },
        ..base.clone()
    };
    assert!(matches!(
        run_scenario(SimSeed::new(1), &tiny_trace),
        Err(RunError::Plan(PlanError::BelowMinimum {
            field: PlanField::TraceMaxBytes,
            ..
        }))
    ));
    for &scenario in ScenarioId::ALL {
        let plan = ScenarioPlan::default_for(scenario);
        let canonical = plan.canonical_json()?;
        let parsed = ScenarioPlan::from_json_str(&canonical)?;
        assert_eq!(parsed, plan);
        assert_eq!(parsed.config_hash()?, plan.config_hash()?);
    }
    Ok(())
}

#[test]
fn failure_seed_minimization_labels_and_replays_exact_trace()
-> Result<(), Box<dyn std::error::Error>> {
    let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
    plan.faults.push(FaultSpec::StallWake {
        actor: ActorId::new(2),
        ordinal: 1,
    });
    let original_seed = 42_u64;
    let (minimized, label) = minimize_seed(&plan, original_seed)?
        .ok_or_else(|| test_error("failing seed"))?;
    assert_eq!(label, "oracle:liveness:liveness.stalled");
    assert!(minimized < original_seed);
    assert_eq!(
        minimize_seed(&plan, original_seed)?,
        Some((minimized, label.clone()))
    );

    let first = run_scenario(SimSeed::new(minimized), &plan)?;
    let second = run_scenario(SimSeed::new(minimized), &plan)?;
    let failure = match &first.outcome {
        RunOutcome::Failed(failure) => failure,
        other => {
            return Err(test_error(format!(
                "expected typed failure, got {other:?}"
            )));
        }
    };
    assert_eq!(failure_label(failure), label);
    assert_eq!(first.trace.bytes, second.trace.bytes);
    assert_eq!(first.trace.hash, second.trace.hash);
    assert_eq!(first.output, second.output);
    assert_eq!(first.output_hash, second.output_hash);
    assert_report_invariants(&first, &plan, SimSeed::new(minimized))?;
    let report = first.render_report();
    assert!(report.contains("status=failed"));
    assert!(report.contains("failure=oracle"));
    assert!(report.contains("detail=liveness oracle failed"));
    assert!(report.contains(&format!("replay_command={}", first.replay_command)));

    let directory = TestDir::new("minimized-failure")?;
    let plan_json = plan.canonical_json()?;
    let plan_path = directory.join("failing-plan.json");
    fs::write(&plan_path, &plan_json)?;
    let trace_path = directory.join("first-trace.log");
    let seed_text = minimized.to_string();
    let run = run_cli(&[
        "run",
        "--seed",
        &seed_text,
        "--plan",
        path_text(&plan_path)?,
        "--trace",
        path_text(&trace_path)?,
    ])?;
    assert_eq!(run.status.code(), Some(1));
    let run_stdout = stdout(&run)?;
    assert!(run_stdout.contains("status=failed"));
    assert!(run_stdout.contains("failure=oracle"));
    assert_eq!(field(&run_stdout, "seed")?, seed_text);
    assert_eq!(
        field(&run_stdout, "trace_sha256")?,
        first.trace.hash.to_hex()
    );
    assert_eq!(
        field(&run_stdout, "output_sha256")?,
        first.output_hash.to_hex()
    );
    assert_eq!(field(&run_stdout, "replay_command")?, first.replay_command);
    let trace_hash = field(&run_stdout, "trace_sha256")?;
    let output_hash = field(&run_stdout, "output_sha256")?;
    let replay_trace_path = directory.join("replay-trace.log");
    let replay = run_cli(&[
        "replay",
        "--seed",
        &seed_text,
        "--plan",
        path_text(&plan_path)?,
        "--expected-trace-hash",
        &trace_hash,
        "--expected-output-hash",
        &output_hash,
        "--trace",
        path_text(&replay_trace_path)?,
    ])?;
    assert_eq!(replay.status.code(), Some(1));
    let replay_stdout = stdout(&replay)?;
    assert!(replay_stdout.contains("status=failed"));
    assert!(replay_stdout.contains("replay_match=true"));
    assert_eq!(field(&replay_stdout, "trace_sha256")?, trace_hash);
    assert_eq!(field(&replay_stdout, "output_sha256")?, output_hash);
    assert_eq!(
        fs::read(&trace_path)?,
        fs::read(&replay_trace_path)?
    );
    assert_eq!(fs::read(&replay_trace_path)?, first.trace.bytes);
    Ok(())
}

const DEFAULT_SWEEP_SEEDS: u64 = 8;
const MAX_SWEEP_SEEDS: u64 = 256;

#[test]
fn storage_lifecycle_default_executes_finalization_recovery_and_accounting()
-> Result<(), Box<dyn std::error::Error>> {
    let plan = ScenarioPlan::default_for(ScenarioId::StorageLifecycle);
    for seed in [1_u64, 2, 9, 17, 65_535] {
        let report = run_scenario(SimSeed::new(seed), &plan)?;
        assert_eq!(
            report.outcome,
            RunOutcome::Passed,
            "seed {seed}: {}",
            report.render_report()
        );
        assert_report_invariants(&report, &plan, SimSeed::new(seed))?;
        let output = String::from_utf8(report.output.clone())?;
        assert_eq!(field(&output, "seed")?, seed.to_string());
        assert_eq!(field(&output, "faults_applied")?, "0");
        assert_eq!(field(&output, "faults_verified")?, "0");
        assert_eq!(field(&output, "artifacts")?, "10");
        assert_eq!(field(&output, "phases")?, "16");
        assert_eq!(field(&output, "crash_verified")?, "true");
        assert_eq!(field(&output, "finalization_verified")?, "true");
        assert_eq!(field(&output, "open_handles")?, "0");
        assert_eq!(field(&output, "history_dropped")?, "0");
        assert_eq!(field(&output, "state_sha256")?.len(), 64);
        assert!(field(&output, "total_file_bytes")?.parse::<u64>()? > 0);
        assert_eq!(
            field(&output, "total_file_bytes")?,
            field(&output, "durable_file_bytes")?
        );
        assert_eq!(field(&output, "volatile_file_bytes")?, "0");
        assert!(
            field(&output, "peak_file_bytes")?.parse::<u64>()?
                >= field(&output, "total_file_bytes")?.parse::<u64>()?
        );
        assert!(field(&output, "crashes")?.parse::<u64>()? >= 1);
        let trace = String::from_utf8(report.trace.bytes.clone())?;
        for phase in [
            "prepare",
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
            assert!(
                trace.contains(&format!(
                    "storage actor=701 event=phase phase={phase} outcome=completed"
                )),
                "trace missing completed phase {phase}:\n{trace}"
            );
        }
        assert!(
            trace.contains("storage actor=701 event=phase phase=quarantine outcome=quarantined")
        );
        assert!(
            trace.contains("storage actor=701 event=phase phase=crash_recovery outcome=completed")
        );
        assert!(
            trace.contains(
                "storage actor=701 event=phase phase=storage_fault outcome=not_requested"
            )
        );
        assert!(trace.contains("storage actor=701 event=phase phase=accounting outcome=completed"));
        assert!(trace.contains("storage actor=701 event=phase phase=finalize outcome=completed"));
        assert!(trace.contains("storage actor=701 event=crash"));
        assert!(trace.contains("durable_artifacts=10 verified=1"));
        assert!(trace.contains("storage actor=701 event=accounting"));
        assert!(trace.contains("storage actor=701 event=finalize artifacts=10"));
        assert!(trace.contains("faults_recovered=0 verified=1"));
        assert_eq!(
            report
                .oracle_execution
                .evaluation_count(OracleId::Storage, "storage.phase"),
            16
        );
        assert_eq!(
            report
                .oracle_execution
                .evaluation_count(OracleId::Storage, "storage.completion"),
            1
        );
        assert!(
            report
                .oracle_execution
                .evaluation_count(OracleId::Storage, "storage.crash")
                > 0
        );
        assert!(
            report
                .oracle_execution
                .evaluation_count(OracleId::Storage, "storage.accounting")
                > 0
        );
        assert!(
            report
                .oracle_execution
                .evaluation_count(OracleId::Storage, "storage.finalize")
                > 0
        );
        assert_eq!(
            report
                .oracle_execution
                .evaluation_count(OracleId::Storage, "storage.fault"),
            0
        );
        assert_domain_evaluations(ScenarioId::StorageLifecycle, &report);
    }
    Ok(())
}

#[test]
fn storage_bound_failure_minimizes_and_replays_exact_cli_trace()
-> Result<(), Box<dyn std::error::Error>> {
    let mut plan = ScenarioPlan::default_for(ScenarioId::StorageLifecycle);
    plan.limits.max_steps = 2;
    let original_seed = 42_u64;
    let (minimized, label) = minimize_seed(&plan, original_seed)?
        .ok_or_else(|| test_error("failing storage seed"))?;
    assert_eq!(label, "bound:steps");
    assert!(minimized < original_seed);
    assert_eq!(
        minimize_seed(&plan, original_seed)?,
        Some((minimized, label.clone()))
    );
    let first = run_scenario(SimSeed::new(minimized), &plan)?;
    let second = run_scenario(SimSeed::new(minimized), &plan)?;
    match &first.outcome {
        RunOutcome::Failed(RunFailure::Bound(BoundFailure::Steps { steps, limit })) => {
            assert_eq!(*steps, 2);
            assert_eq!(*limit, 2);
        }
        other => {
            return Err(test_error(format!("expected step bound, got {other:?}")));
        }
    }
    assert_eq!(first.trace.bytes, second.trace.bytes);
    assert_eq!(first.output, second.output);
    assert_report_invariants(&first, &plan, SimSeed::new(minimized))?;
    let directory = TestDir::new("storage-bound-minimized")?;
    let plan_path = directory.join("storage-bound-plan.json");
    fs::write(&plan_path, plan.canonical_json()?)?;
    let trace_path = directory.join("first.trace");
    let seed_text = minimized.to_string();
    let run = run_cli(&[
        "run",
        "--seed",
        &seed_text,
        "--plan",
        path_text(&plan_path)?,
        "--trace",
        path_text(&trace_path)?,
    ])?;
    assert_eq!(run.status.code(), Some(1));
    let run_stdout = stdout(&run)?;
    assert!(run_stdout.contains("status=failed"));
    assert!(run_stdout.contains("failure=bound"));
    assert_eq!(
        field(&run_stdout, "trace_sha256")?,
        first.trace.hash.to_hex()
    );
    assert_eq!(
        field(&run_stdout, "output_sha256")?,
        first.output_hash.to_hex()
    );
    assert_eq!(field(&run_stdout, "replay_command")?, first.replay_command);
    let replay_trace_path = directory.join("replay.trace");
    let replay = run_cli(&[
        "replay",
        "--seed",
        &seed_text,
        "--plan",
        path_text(&plan_path)?,
        "--expected-trace-hash",
        &first.trace.hash.to_hex(),
        "--expected-output-hash",
        &first.output_hash.to_hex(),
        "--trace",
        path_text(&replay_trace_path)?,
    ])?;
    assert_eq!(replay.status.code(), Some(1));
    let replay_stdout = stdout(&replay)?;
    assert!(replay_stdout.contains("replay_match=true"));
    assert_eq!(fs::read(&trace_path)?, first.trace.bytes);
    assert_eq!(fs::read(&replay_trace_path)?, first.trace.bytes);
    Ok(())
}

#[test]
fn supervisor_process_outer_plan_bounds_inner_actor_steps()
-> Result<(), Box<dyn std::error::Error>> {
    let plan = ScenarioPlan::default_for(ScenarioId::SupervisorProcess);
    let first = run_scenario(SimSeed::new(1), &plan)?;
    let second = run_scenario(SimSeed::new(2), &plan)?;
    assert_eq!(first.outcome, RunOutcome::Passed);
    assert_eq!(second.outcome, RunOutcome::Passed);
    let first_output = String::from_utf8(first.output.clone())?;
    let second_output = String::from_utf8(second.output.clone())?;
    assert_eq!(
        field(&first_output, "report_steps")?,
        first.steps.to_string()
    );
    assert_eq!(
        field(&second_output, "report_steps")?,
        second.steps.to_string()
    );
    assert_eq!(first.kernel.fired, first.steps);
    assert_eq!(first.kernel.scheduled, first.steps);
    assert_eq!(first.kernel.canceled, 0);
    assert_eq!(first.kernel.pending, 0);
    let first_command = first_output
        .lines()
        .find(|line| line.starts_with("command sequence=1 "))
        .ok_or_else(|| test_error("first output missing command sequence=1"))?;
    let second_command = second_output
        .lines()
        .find(|line| line.starts_with("command sequence=1 "))
        .ok_or_else(|| test_error("second output missing command sequence=1"))?;
    assert_ne!(first_command, second_command);

    let mut step_plan = plan.clone();
    step_plan.limits.max_steps = 1;
    let limited = run_scenario(SimSeed::new(5), &step_plan)?;
    assert!(matches!(
        limited.outcome,
        RunOutcome::Failed(RunFailure::Bound(BoundFailure::Steps {
            steps: 1,
            limit: 1
        }))
    ));
    let mut time_plan = plan;
    time_plan.limits.max_virtual_time_ns = 10;
    let timed = run_scenario(SimSeed::new(5), &time_plan)?;
    assert!(matches!(
        timed.outcome,
        RunOutcome::Failed(RunFailure::Bound(BoundFailure::VirtualTime {
            limit_ns: 10,
            ..
        }))
    ));
    Ok(())
}

#[test]
fn bounded_seed_sweep_replays_all_scenarios_within_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let start = sweep_seed_env("CAPTURE_SIM_SWEEP_START", 0)?;
    let count = sweep_seed_env("CAPTURE_SIM_SWEEP_COUNT", DEFAULT_SWEEP_SEEDS)?;
    assert!(
        count > 0 && count <= MAX_SWEEP_SEEDS,
        "sweep count {count} outside 1..={MAX_SWEEP_SEEDS}"
    );
    assert!(
        start.checked_add(count).is_some(),
        "sweep range starting at {start} with count {count} overflows"
    );
    let mut scenario_names = BTreeSet::new();
    for &scenario in ScenarioId::ALL {
        assert!(scenario_names.insert(scenario.name()));
        let plan = ScenarioPlan::default_for(scenario);
        for offset in 0..count {
            let seed_value = start
                .checked_add(offset)
                .ok_or_else(|| test_error(format!("sweep seed overflow at offset {offset}")))?;
            let seed = SimSeed::new(seed_value);
            let first = run_scenario(seed, &plan)?;
            let second = run_scenario(seed, &plan)?;
            assert_eq!(
                first.outcome,
                RunOutcome::Passed,
                "scenario {} seed {seed_value}: {}",
                scenario.name(),
                first.render_report()
            );
            assert_eq!(second.outcome, RunOutcome::Passed);
            assert_eq!(first.trace.bytes, second.trace.bytes);
            assert_eq!(first.trace.hash, second.trace.hash);
            assert_eq!(first.output, second.output);
            assert_eq!(first.output_hash, second.output_hash);
            assert_eq!(first.steps, second.steps);
            assert_eq!(first.final_time, second.final_time);
            assert_eq!(first.replay_command, second.replay_command);
            assert!(first.steps <= plan.limits.max_steps);
            assert!(first.final_time.nanoseconds() <= plan.limits.max_virtual_time_ns);
            assert_eq!(first.kernel.pending, 0);
            assert_eq!(
                first.oracle_execution.total_finish_calls(),
                OracleId::ALL.len() as u64
            );
            assert_eq!(
                second.oracle_execution.total_finish_calls(),
                OracleId::ALL.len() as u64
            );
            assert_domain_evaluations(scenario, &first);
            for &id in OracleId::ALL {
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
            assert_report_invariants(&first, &plan, seed)?;
        }
    }
    assert_eq!(scenario_names.len(), ScenarioId::ALL.len());
    Ok(())
}
