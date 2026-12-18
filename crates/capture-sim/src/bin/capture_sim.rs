use std::env;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use capture_sim::{
    FAULT_KIND_NAMES, HashError, MAX_PLAN_INPUT_BYTES, OutputHash, PlanError, RunError, RunOutcome,
    RunReport, ScenarioId, ScenarioPlan, SimSeed, TraceHash, run_scenario,
};
use serde_json::{Map, Value};

const EXIT_OK: u8 = 0;
const EXIT_RUN_FAILED: u8 = 1;
const EXIT_USAGE: u8 = 2;

#[derive(Debug)]
enum CliError {
    Usage(String),
    Plan(PlanError),
    Run(RunError),
    Io {
        action: &'static str,
        error: std::io::Error,
    },
    Hash {
        kind: &'static str,
        error: HashError,
    },
    Json(serde_json::Error),
}

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) => write!(formatter, "{message}"),
            Self::Plan(error) => write!(formatter, "{error}"),
            Self::Run(error) => write!(formatter, "{error}"),
            Self::Io { action, error } => write!(formatter, "failed to {action}: {error}"),
            Self::Hash { kind, error } => write!(formatter, "invalid {kind} hash: {error}"),
            Self::Json(error) => write!(formatter, "JSON error: {error}"),
        }
    }
}

impl std::error::Error for CliError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Plan(error) => Some(error),
            Self::Run(error) => Some(error),
            Self::Io { error, .. } => Some(error),
            Self::Hash { error, .. } => Some(error),
            Self::Json(error) => Some(error),
            Self::Usage(_) => None,
        }
    }
}

fn usage() -> &'static str {
    "capture-sim commands:\n  run --seed <u64> (--scenario <name> | --plan <path> | --plan-json <json>) [--trace <path>] [--json]\n  replay --seed <u64> (--scenario <name> | --plan <path> | --plan-json <json>) [--trace <path>] [--expected-trace-hash <hex>] [--expected-output-hash <hex>] [--json]\n  validate-plan (--scenario <name> | --plan <path> | --plan-json <json>)\n  list-scenarios\n  list-faults\n"
}

fn main() -> ExitCode {
    match run_cli() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn run_cli() -> Result<u8, CliError> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let Some((command, command_arguments)) = arguments.split_first() else {
        return Err(CliError::Usage(usage().to_owned()));
    };
    match command.as_str() {
        "run" => run_command(command_arguments, false),
        "replay" => run_command(command_arguments, true),
        "validate-plan" => validate_plan_command(command_arguments),
        "list-scenarios" => {
            if !command_arguments.is_empty() {
                return Err(CliError::Usage(usage().to_owned()));
            }
            for scenario in ScenarioId::ALL {
                println!("{}", scenario.name());
            }
            Ok(EXIT_OK)
        }
        "list-faults" => {
            if !command_arguments.is_empty() {
                return Err(CliError::Usage(usage().to_owned()));
            }
            for name in FAULT_KIND_NAMES {
                println!("{name}");
            }
            Ok(EXIT_OK)
        }
        "--help" | "-h" | "help" => {
            println!("{}", usage());
            Ok(EXIT_OK)
        }
        _ => Err(CliError::Usage(format!(
            "unknown command '{command}'\n{}",
            usage()
        ))),
    }
}

fn next_arg<'a>(
    arguments: &'a [String],
    index: &mut usize,
    flag: &str,
) -> Result<&'a str, CliError> {
    *index += 1;
    arguments
        .get(*index)
        .map(String::as_str)
        .ok_or_else(|| CliError::Usage(format!("{flag} requires a value")))
}

fn set_once<T>(slot: &mut Option<T>, value: T, flag: &str) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(CliError::Usage(format!("{flag} specified more than once")));
    }
    *slot = Some(value);
    Ok(())
}

fn read_plan_file(path: &Path) -> Result<Vec<u8>, CliError> {
    let file = File::open(path).map_err(|error| CliError::Io {
        action: "open plan",
        error,
    })?;
    let mut bytes = Vec::new();
    file.take((MAX_PLAN_INPUT_BYTES as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| CliError::Io {
            action: "read plan",
            error,
        })?;
    if bytes.len() > MAX_PLAN_INPUT_BYTES {
        return Err(CliError::Plan(PlanError::InputTooLarge {
            limit: MAX_PLAN_INPUT_BYTES,
            actual: bytes.len(),
        }));
    }
    Ok(bytes)
}

fn load_plan(
    scenario: Option<ScenarioId>,
    plan_path: Option<PathBuf>,
    plan_json: Option<String>,
) -> Result<ScenarioPlan, CliError> {
    let source_count = usize::from(scenario.is_some())
        + usize::from(plan_path.is_some())
        + usize::from(plan_json.is_some());
    if source_count != 1 {
        return Err(CliError::Usage(
            "exactly one of --scenario, --plan or --plan-json is required".to_owned(),
        ));
    }
    if let Some(scenario) = scenario {
        let plan = ScenarioPlan::default_for(scenario);
        plan.validate().map_err(CliError::Plan)?;
        return Ok(plan);
    }
    if let Some(plan_json) = plan_json {
        if plan_json.len() > MAX_PLAN_INPUT_BYTES {
            return Err(CliError::Plan(PlanError::InputTooLarge {
                limit: MAX_PLAN_INPUT_BYTES,
                actual: plan_json.len(),
            }));
        }
        return ScenarioPlan::from_json_str(&plan_json).map_err(CliError::Plan);
    }
    if let Some(plan_path) = plan_path {
        let bytes = read_plan_file(&plan_path)?;
        return ScenarioPlan::from_json_slice(&bytes).map_err(CliError::Plan);
    }
    Err(CliError::Usage("plan input is required".to_owned()))
}

struct RunArguments {
    seed: Option<u64>,
    scenario: Option<ScenarioId>,
    plan_path: Option<PathBuf>,
    plan_json: Option<String>,
    trace_path: Option<PathBuf>,
    expected_trace: Option<TraceHash>,
    expected_output: Option<OutputHash>,
    json: bool,
}

fn parse_u64(raw: &str, flag: &str) -> Result<u64, CliError> {
    raw.parse::<u64>()
        .map_err(|error| CliError::Usage(format!("invalid {flag} value '{raw}': {error}")))
}

fn parse_run_arguments(arguments: &[String], replay: bool) -> Result<RunArguments, CliError> {
    let mut parsed = RunArguments {
        seed: None,
        scenario: None,
        plan_path: None,
        plan_json: None,
        trace_path: None,
        expected_trace: None,
        expected_output: None,
        json: false,
    };
    let mut index = 0;
    while index < arguments.len() {
        let flag = arguments
            .get(index)
            .map(String::as_str)
            .ok_or_else(|| CliError::Usage("argument index out of range".to_owned()))?;
        match flag {
            "--seed" => {
                let raw = next_arg(arguments, &mut index, flag)?;
                let value = parse_u64(raw, flag)?;
                set_once(&mut parsed.seed, value, flag)?;
            }
            "--scenario" => {
                let raw = next_arg(arguments, &mut index, flag)?;
                let scenario = ScenarioId::parse(raw).map_err(CliError::Plan)?;
                set_once(&mut parsed.scenario, scenario, flag)?;
            }
            "--plan" => {
                let raw = next_arg(arguments, &mut index, flag)?;
                set_once(&mut parsed.plan_path, PathBuf::from(raw), flag)?;
            }
            "--plan-json" => {
                let raw = next_arg(arguments, &mut index, flag)?;
                set_once(&mut parsed.plan_json, raw.to_owned(), flag)?;
            }
            "--trace" => {
                let raw = next_arg(arguments, &mut index, flag)?;
                set_once(&mut parsed.trace_path, PathBuf::from(raw), flag)?;
            }
            "--expected-trace-hash" if replay => {
                let raw = next_arg(arguments, &mut index, flag)?;
                let hash = TraceHash::from_hex(raw).map_err(|error| CliError::Hash {
                    kind: "trace",
                    error,
                })?;
                set_once(&mut parsed.expected_trace, hash, flag)?;
            }
            "--expected-output-hash" if replay => {
                let raw = next_arg(arguments, &mut index, flag)?;
                let hash = OutputHash::from_hex(raw).map_err(|error| CliError::Hash {
                    kind: "output",
                    error,
                })?;
                set_once(&mut parsed.expected_output, hash, flag)?;
            }
            "--json" => {
                parsed.json = true;
            }
            _ => {
                return Err(CliError::Usage(format!(
                    "unknown argument '{flag}'\n{}",
                    usage()
                )));
            }
        }
        index += 1;
    }
    Ok(parsed)
}

fn render_json(
    report: &RunReport,
    replay_match: Option<bool>,
    expected_trace: Option<TraceHash>,
    expected_output: Option<OutputHash>,
) -> Result<String, CliError> {
    let mut object = Map::new();
    object.insert(
        "status".to_owned(),
        Value::String(if report.passed() { "passed" } else { "failed" }.to_owned()),
    );
    object.insert("seed".to_owned(), Value::from(report.metadata.seed.value()));
    object.insert(
        "scenario".to_owned(),
        Value::String(report.metadata.scenario.name().to_owned()),
    );
    object.insert(
        "config_sha256".to_owned(),
        Value::String(report.metadata.config_hash.to_hex()),
    );
    object.insert(
        "build".to_owned(),
        Value::String(report.metadata.build_revision.as_str().to_owned()),
    );
    object.insert(
        "trace_schema".to_owned(),
        Value::from(report.metadata.trace_schema_version),
    );
    object.insert(
        "protocol_schema".to_owned(),
        Value::from(report.metadata.protocol_schema_version),
    );
    object.insert(
        "trace_sha256".to_owned(),
        Value::String(report.trace.hash.to_hex()),
    );
    object.insert(
        "output_sha256".to_owned(),
        Value::String(report.output_hash.to_hex()),
    );
    object.insert("steps".to_owned(), Value::from(report.steps));
    object.insert(
        "virtual_time_ns".to_owned(),
        Value::from(report.final_time.nanoseconds()),
    );
    object.insert(
        "trace_records_total".to_owned(),
        Value::from(report.trace.stats.total_records),
    );
    object.insert(
        "trace_records_stored".to_owned(),
        Value::from(report.trace.stats.stored_records),
    );
    object.insert(
        "trace_records_dropped".to_owned(),
        Value::from(report.trace.stats.dropped_records),
    );
    object.insert(
        "trace_bytes_stored".to_owned(),
        Value::from(report.trace.stats.stored_bytes),
    );
    object.insert(
        "trace_bytes_dropped".to_owned(),
        Value::from(report.trace.stats.dropped_bytes),
    );
    if let RunOutcome::Failed(failure) = &report.outcome {
        object.insert(
            "failure".to_owned(),
            Value::String(failure.code().to_owned()),
        );
        object.insert("detail".to_owned(), Value::String(failure.to_string()));
    }
    if let Some(matches) = replay_match {
        object.insert("replay_match".to_owned(), Value::from(matches));
        if !matches {
            if let Some(expected) = expected_trace {
                object.insert(
                    "expected_trace_sha256".to_owned(),
                    Value::String(expected.to_hex()),
                );
            }
            if let Some(expected) = expected_output {
                object.insert(
                    "expected_output_sha256".to_owned(),
                    Value::String(expected.to_hex()),
                );
            }
        }
    }
    object.insert(
        "replay_command".to_owned(),
        Value::String(report.replay_command.clone()),
    );
    serde_json::to_string(&Value::Object(object)).map_err(CliError::Json)
}

fn run_command(arguments: &[String], replay: bool) -> Result<u8, CliError> {
    let parsed = parse_run_arguments(arguments, replay)?;
    let Some(seed) = parsed.seed else {
        return Err(CliError::Usage("--seed is required".to_owned()));
    };
    let plan = load_plan(parsed.scenario, parsed.plan_path, parsed.plan_json)?;
    let report = run_scenario(SimSeed::new(seed), &plan).map_err(CliError::Run)?;
    if let Some(path) = parsed.trace_path {
        std::fs::write(&path, &report.trace.bytes).map_err(|error| CliError::Io {
            action: "write trace",
            error,
        })?;
    }
    let replay_match =
        if replay && (parsed.expected_trace.is_some() || parsed.expected_output.is_some()) {
            let trace_matches = parsed
                .expected_trace
                .is_none_or(|expected| expected == report.trace.hash);
            let output_matches = parsed
                .expected_output
                .is_none_or(|expected| expected == report.output_hash);
            Some(trace_matches && output_matches)
        } else {
            None
        };
    if parsed.json {
        let rendered = render_json(
            &report,
            replay_match,
            parsed.expected_trace,
            parsed.expected_output,
        )?;
        println!("{rendered}");
    } else {
        print!("{}", report.render_report());
        if let Some(matches) = replay_match {
            println!("replay_match={matches}");
            if !matches {
                if let Some(expected) = parsed.expected_trace {
                    println!("expected_trace_sha256={}", expected.to_hex());
                }
                if let Some(expected) = parsed.expected_output {
                    println!("expected_output_sha256={}", expected.to_hex());
                }
            }
        }
    }
    if replay_match == Some(false) {
        return Ok(EXIT_RUN_FAILED);
    }
    if report.passed() {
        Ok(EXIT_OK)
    } else {
        Ok(EXIT_RUN_FAILED)
    }
}

fn validate_plan_command(arguments: &[String]) -> Result<u8, CliError> {
    let mut scenario: Option<ScenarioId> = None;
    let mut plan_path: Option<PathBuf> = None;
    let mut plan_json: Option<String> = None;
    let mut index = 0;
    while index < arguments.len() {
        let flag = arguments
            .get(index)
            .map(String::as_str)
            .ok_or_else(|| CliError::Usage("argument index out of range".to_owned()))?;
        match flag {
            "--scenario" => {
                let raw = next_arg(arguments, &mut index, flag)?;
                let parsed = ScenarioId::parse(raw).map_err(CliError::Plan)?;
                set_once(&mut scenario, parsed, flag)?;
            }
            "--plan" => {
                let raw = next_arg(arguments, &mut index, flag)?;
                set_once(&mut plan_path, PathBuf::from(raw), flag)?;
            }
            "--plan-json" => {
                let raw = next_arg(arguments, &mut index, flag)?;
                set_once(&mut plan_json, raw.to_owned(), flag)?;
            }
            _ => {
                return Err(CliError::Usage(format!(
                    "unknown argument '{flag}'\n{}",
                    usage()
                )));
            }
        }
        index += 1;
    }
    let plan = load_plan(scenario, plan_path, plan_json)?;
    let config_hash = plan.config_hash().map_err(CliError::Plan)?;
    println!("status=valid");
    println!("scenario={}", plan.scenario.name());
    println!("config_sha256={}", config_hash.to_hex());
    let fault_names = plan
        .faults
        .iter()
        .map(|fault| (*fault).kind_name())
        .collect::<Vec<_>>()
        .join(",");
    println!("faults={fault_names}");
    Ok(EXIT_OK)
}
