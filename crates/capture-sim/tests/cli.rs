use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use capture_sim::{
    ActorId, FAULT_KIND_NAMES, FaultSpec, MAX_PLAN_INPUT_BYTES, ScenarioId, ScenarioPlan,
    StorageFault,
};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn test_error(message: impl Into<String>) -> Box<dyn std::error::Error> {
    Box::new(std::io::Error::other(message.into()))
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "capture-sim-test-{}-{id}-{label}",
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

fn parse_replay_command(command: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let rest = command
        .strip_prefix("capture-sim replay --seed ")
        .ok_or_else(|| test_error(format!("missing replay seed prefix in: {command}")))?;
    let (seed, rest) = rest
        .split_once(" --plan-json '")
        .ok_or_else(|| test_error(format!("missing plan-json separator in: {command}")))?;
    let (plan_json, rest) = rest
        .split_once("' --expected-trace-hash ")
        .ok_or_else(|| test_error(format!("missing trace hash separator in: {command}")))?;
    let (trace_hash, output_hash) = rest
        .split_once(" --expected-output-hash ")
        .ok_or_else(|| test_error(format!("missing output hash separator in: {command}")))?;
    Ok(vec![
        "replay".to_owned(),
        "--seed".to_owned(),
        seed.to_owned(),
        "--plan-json".to_owned(),
        plan_json.to_owned(),
        "--expected-trace-hash".to_owned(),
        trace_hash.to_owned(),
        "--expected-output-hash".to_owned(),
        output_hash.to_owned(),
    ])
}

#[test]
fn cli_run_is_identical_across_plan_paths_working_directories_and_time()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDir::new("host-independence")?;
    let first_dir = directory.join("first");
    let second_dir = directory.join("second");
    fs::create_dir_all(&first_dir)?;
    fs::create_dir_all(&second_dir)?;
    let plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
    let canonical = plan.canonical_json()?;
    let first_plan = first_dir.join("alpha-plan.json");
    let second_plan = second_dir.join("unrelated-name-plan.json");
    fs::write(&first_plan, &canonical)?;
    fs::write(&second_plan, format!("\n  {canonical}\n"))?;
    let first_trace_path = directory.join("first-trace.log");
    let second_trace_path = directory.join("second-trace.log");

    let first = Command::new(binary())
        .current_dir(&first_dir)
        .args([
            "run",
            "--seed",
            "7",
            "--plan",
            path_text(&first_plan)?,
            "--trace",
            path_text(&first_trace_path)?,
        ])
        .output()?;
    let second = Command::new(binary())
        .current_dir(&second_dir)
        .args([
            "run",
            "--seed",
            "7",
            "--plan",
            path_text(&second_plan)?,
            "--trace",
            path_text(&second_trace_path)?,
        ])
        .output()?;
    assert!(first.status.success(), "{}", stderr(&first)?);
    assert!(second.status.success(), "{}", stderr(&second)?);
    let first_stdout = stdout(&first)?;
    let second_stdout = stdout(&second)?;
    assert_eq!(first_stdout.as_bytes(), second_stdout.as_bytes());
    assert_eq!(field(&first_stdout, "status")?, "passed");
    assert_eq!(field(&first_stdout, "seed")?, "7");
    assert_eq!(field(&first_stdout, "scenario")?, "protocol_pipeline");
    assert_eq!(
        fs::read(&first_trace_path)?,
        fs::read(&second_trace_path)?
    );
    assert_eq!(
        field(&first_stdout, "trace_sha256")?,
        field(&second_stdout, "trace_sha256")?
    );
    assert_eq!(
        field(&first_stdout, "output_sha256")?,
        field(&second_stdout, "output_sha256")?
    );
    assert_eq!(
        field(&first_stdout, "config_sha256")?,
        plan.config_hash()?.to_hex()
    );
    Ok(())
}

#[test]
fn cli_failure_prints_replay_command_that_reproduces_identical_trace()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDir::new("failure-replay")?;
    let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
    plan.faults.push(FaultSpec::StallWake {
        actor: ActorId::new(2),
        ordinal: 1,
    });
    let plan_json = plan.canonical_json()?;
    let plan_path = directory.join("failing-plan.json");
    fs::write(&plan_path, &plan_json)?;
    let trace_path = directory.join("failure-trace.log");
    let first = run_cli(&[
        "run",
        "--seed",
        "42",
        "--plan",
        path_text(&plan_path)?,
        "--trace",
        path_text(&trace_path)?,
    ])?;
    assert!(!first.status.success());
    assert_eq!(first.status.code(), Some(1));
    let first_stdout = stdout(&first)?;
    assert!(first_stdout.contains("status=failed"));
    assert!(first_stdout.contains("seed=42"));
    assert!(first_stdout.contains("failure=oracle"));
    assert!(first_stdout.contains("detail=liveness oracle failed"));
    let trace_hash = field(&first_stdout, "trace_sha256")?;
    let output_hash = field(&first_stdout, "output_sha256")?;
    let replay_command = field(&first_stdout, "replay_command")?;
    assert_eq!(
        replay_command,
        format!(
            "capture-sim replay --seed 42 --plan-json '{}' --expected-trace-hash {} --expected-output-hash {}",
            plan_json, trace_hash, output_hash
        )
    );
    let first_trace = fs::read(&trace_path)?;
    let replay_arguments = parse_replay_command(&replay_command)?;
    let replay_trace_path = directory.join("replay-trace.log");
    let mut command = Command::new(binary());
    command
        .args(&replay_arguments)
        .args(["--trace", path_text(&replay_trace_path)?]);
    let replay = command.output()?;
    assert_eq!(replay.status.code(), Some(1));
    let replay_stdout = stdout(&replay)?;
    assert!(replay_stdout.contains("status=failed"));
    assert!(replay_stdout.contains("replay_match=true"));
    assert_eq!(field(&replay_stdout, "trace_sha256")?, trace_hash);
    assert_eq!(field(&replay_stdout, "output_sha256")?, output_hash);
    assert_eq!(fs::read(&replay_trace_path)?, first_trace);
    Ok(())
}

#[test]
fn cli_replay_verifies_expected_hashes_for_passing_seed()
-> Result<(), Box<dyn std::error::Error>> {
    let plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
    let plan_json = plan.canonical_json()?;
    let run = run_cli(&["run", "--seed", "5", "--plan-json", &plan_json])?;
    assert!(run.status.success(), "{}", stderr(&run)?);
    let run_stdout = stdout(&run)?;
    let trace_hash = field(&run_stdout, "trace_sha256")?;
    let output_hash = field(&run_stdout, "output_sha256")?;
    let replay = run_cli(&[
        "replay",
        "--seed",
        "5",
        "--plan-json",
        &plan_json,
        "--expected-trace-hash",
        &trace_hash,
        "--expected-output-hash",
        &output_hash,
    ])?;
    assert!(replay.status.success(), "{}", stderr(&replay)?);
    let replay_stdout = stdout(&replay)?;
    assert!(replay_stdout.contains("status=passed"));
    assert!(replay_stdout.contains("replay_match=true"));
    assert_eq!(field(&replay_stdout, "trace_sha256")?, trace_hash);
    assert_eq!(field(&replay_stdout, "output_sha256")?, output_hash);

    let wrong_hash = "0".repeat(64);
    let mismatch = run_cli(&[
        "replay",
        "--seed",
        "5",
        "--plan-json",
        &plan_json,
        "--expected-trace-hash",
        &wrong_hash,
    ])?;
    assert_eq!(mismatch.status.code(), Some(1));
    let mismatch_stdout = stdout(&mismatch)?;
    assert!(mismatch_stdout.contains("replay_match=false"));
    assert!(mismatch_stdout.contains(&format!("expected_trace_sha256={wrong_hash}")));
    Ok(())
}

#[test]
fn cli_rejects_invalid_and_oversized_plans() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TestDir::new("invalid-plans")?;
    let invalid_path = directory.join("invalid.json");
    fs::write(
        &invalid_path,
        r#"{"plan_version":1,"scenario":"protocol_pipeline","limits":{"max_steps":0,"max_virtual_time_ns":1000,"max_pending_wakes":4},"trace":{"max_records":16,"max_bytes":4096},"faults":[]}"#,
    )?;
    let invalid = run_cli(&["validate-plan", "--plan", path_text(&invalid_path)?])?;
    assert_eq!(invalid.status.code(), Some(2));
    assert!(stderr(&invalid)?.contains("must be nonzero"));

    let run_invalid = run_cli(&[
        "run",
        "--seed",
        "1",
        "--plan",
        path_text(&invalid_path)?,
    ])?;
    assert_eq!(run_invalid.status.code(), Some(2));

    let oversized_path = directory.join("oversized.json");
    fs::write(&oversized_path, vec![b' '; MAX_PLAN_INPUT_BYTES + 1])?;
    let oversized = run_cli(&["validate-plan", "--plan", path_text(&oversized_path)?])?;
    assert_eq!(oversized.status.code(), Some(2));
    assert!(stderr(&oversized)?.contains("exceeds limit"));

    let unknown = run_cli(&["validate-plan", "--scenario", "unknown_scenario"])?;
    assert_eq!(unknown.status.code(), Some(2));
    assert!(stderr(&unknown)?.contains("unknown scenario"));

    let malformed = run_cli(&["validate-plan", "--plan-json", "{"])?;
    assert_eq!(malformed.status.code(), Some(2));
    assert!(stderr(&malformed)?.contains("plan syntax error"));

    let missing_source = run_cli(&["run", "--seed", "1"])?;
    assert_eq!(missing_source.status.code(), Some(2));
    assert!(stderr(&missing_source)?.contains("exactly one of"));
    Ok(())
}

#[test]
fn cli_lists_scenarios_faults_validates_plan_and_emits_json()
-> Result<(), Box<dyn std::error::Error>> {
    let scenarios = run_cli(&["list-scenarios"])?;
    assert!(scenarios.status.success());
    assert_eq!(
        stdout(&scenarios)?,
        "protocol_pipeline\napp_service\nreplay_worker\nacquisition_recording\nsupervisor_process\nstorage_lifecycle\n"
    );
    let faults = run_cli(&["list-faults"])?;
    assert!(faults.status.success());
    assert_eq!(
        stdout(&faults)?,
        FAULT_KIND_NAMES
            .iter()
            .map(|name| format!("{name}\n"))
            .collect::<String>()
    );

    let plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
    let plan_json = plan.canonical_json()?;
    let config_hash = plan.config_hash()?.to_hex();
    let validate = run_cli(&["validate-plan", "--plan-json", &plan_json])?;
    assert!(validate.status.success());
    let validate_stdout = stdout(&validate)?;
    assert_eq!(field(&validate_stdout, "status")?, "valid");
    assert_eq!(field(&validate_stdout, "scenario")?, "protocol_pipeline");
    assert_eq!(field(&validate_stdout, "config_sha256")?, config_hash);
    assert_eq!(field(&validate_stdout, "faults")?, "");

    let json_run = run_cli(&[
        "run",
        "--seed",
        "3",
        "--scenario",
        "protocol_pipeline",
        "--json",
    ])?;
    assert!(json_run.status.success(), "{}", stderr(&json_run)?);
    let json_stdout = stdout(&json_run)?;
    assert!(json_stdout.contains("\"status\":\"passed\""));
    assert!(json_stdout.contains("\"seed\":3"));
    assert!(json_stdout.contains("\"scenario\":\"protocol_pipeline\""));
    assert!(json_stdout.contains("\"replay_command\":\"capture-sim replay --seed 3"));
    assert!(json_stdout.contains(&format!("\"config_sha256\":\"{config_hash}\"")));

    for scenario in [
        ScenarioId::AcquisitionRecording,
        ScenarioId::SupervisorProcess,
        ScenarioId::StorageLifecycle,
    ] {
        let name = scenario.name();
        let validate = run_cli(&["validate-plan", "--scenario", name])?;
        assert!(validate.status.success(), "{}", stderr(&validate)?);
        assert_eq!(field(&stdout(&validate)?, "scenario")?, name);
        let run = run_cli(&["run", "--seed", "3", "--scenario", name, "--json"])?;
        assert!(run.status.success(), "{}", stderr(&run)?);
        let run_stdout = stdout(&run)?;
        assert!(run_stdout.contains("\"status\":\"passed\""));
        assert!(run_stdout.contains(&format!("\"scenario\":\"{name}\"")));
    }

    let mut storage_fault_plan = ScenarioPlan::default_for(ScenarioId::StorageLifecycle);
    storage_fault_plan.faults.push(FaultSpec::Storage {
        ordinal: StorageFault::MarkerCleanupFailure.ordinal(),
        fault: StorageFault::MarkerCleanupFailure,
    });
    let storage_fault_json = storage_fault_plan.canonical_json()?;
    let validate_fault = run_cli(&["validate-plan", "--plan-json", &storage_fault_json])?;
    assert!(
        validate_fault.status.success(),
        "{}",
        stderr(&validate_fault)?
    );
    let validate_stdout = stdout(&validate_fault)?;
    assert_eq!(field(&validate_stdout, "scenario")?, "storage_lifecycle");
    assert_eq!(field(&validate_stdout, "faults")?, "storage_fault");
    let run_fault = run_cli(&[
        "run",
        "--seed",
        "3",
        "--plan-json",
        &storage_fault_json,
        "--json",
    ])?;
    assert!(run_fault.status.success(), "{}", stderr(&run_fault)?);
    let run_fault_stdout = stdout(&run_fault)?;
    assert!(run_fault_stdout.contains("\"status\":\"passed\""));
    assert!(run_fault_stdout.contains("\"scenario\":\"storage_lifecycle\""));
    Ok(())
}
