set shell := ["nu", "-c"]
set export

default:
    just --list

changes target=".":
    jj diff $env.target

analysis-state:
    ps --long | where name =~ '(?i)prophesee|rerun' | select pid ppid name cpu mem

build: clean-if-needed swift-appkit-build
    cargo build --workspace --locked

clean:
    nu tools/artifacts.nu clean

clean-if-needed:
    nu tools/artifacts.nu clean-if-needed

artifacts:
    nu tools/artifacts.nu status

swift-application-control-build:
    nu --no-config-file tools/system-exec.nu -- /usr/bin/xcrun swift build --package-path tools/application-control --configuration release --disable-sandbox

swift-application-control-test:
    nu --no-config-file tools/system-exec.nu -- /usr/bin/xcrun swift test --package-path tools/application-control --disable-sandbox

swift-appkit-build:
    nu --no-config-file tools/system-exec.nu -- /usr/bin/xcrun swift build --package-path tools/appkit-bridge --configuration release --disable-sandbox

swift-appkit-test:
    nu --no-config-file tools/system-exec.nu -- /usr/bin/xcrun swift test --package-path tools/appkit-bridge --disable-sandbox

swift-build: swift-application-control-build swift-appkit-build

swift-test: swift-application-control-test swift-appkit-test

sim-test:
    cargo nextest run -p capture-sim --locked --no-fail-fast

sim-corpus:
    cargo nextest run -p capture-sim --locked --no-fail-fast

sim-sweep seeds="16":
    with-env { CAPTURE_SIM_SWEEP_COUNT: "{{seeds}}" } { cargo nextest run -p capture-sim --locked --no-fail-fast --test seed_corpus -E 'test(bounded_seed_sweep_replays_all_scenarios_within_bounds)' }

sim-run seed="1" scenario="protocol_pipeline":
    cargo run -p capture-sim --locked --bin capture-sim -- run --seed {{seed}} --scenario {{scenario}}

sim-replay seed="1" scenario="protocol_pipeline" expected_trace_hash="" expected_output_hash="":
    let trace = (if ($env.expected_trace_hash | is-empty) { [] } else { [--expected-trace-hash $env.expected_trace_hash] }); let output = (if ($env.expected_output_hash | is-empty) { [] } else { [--expected-output-hash $env.expected_output_hash] }); cargo run -p capture-sim --locked --bin capture-sim -- replay --seed $env.seed --scenario $env.scenario ...$trace ...$output

rust-lock:
    cargo update --offline --workspace
    cargo update --package anyhow --precise 1.0.104
    cargo update --manifest-path research/Cargo.toml --package anyhow --precise 1.0.104

rust-lock-refresh:
    cargo update --package prophesee-capture --package prophesee-events --package native-piezo

rust-clippy: clean-if-needed swift-appkit-build
    cargo clippy --workspace --all-targets --locked -- -D elided_lifetimes_in_paths

rust-clippy-package package:
    cargo clippy -p {{ package }} --all-targets --locked -- -D elided_lifetimes_in_paths -D dead_code -D unused -A unused_extern_crates

rust-test-package package:
    cargo nextest run -p {{ package }} {{ if package == "prophesee-capture" { "--features prophesee-capture/test-support" } else { "" } }} --locked --no-fail-fast

piezo-probe seconds="5":
    cargo run -p native-piezo --example probe --locked -- {{ seconds }}

bench-probe:
    cargo run -p prophesee-capture --bin prophesee-capture --locked -- --bench-probe

rust-test-target package target:
    cargo nextest run -p {{ package }} {{ if package == "prophesee-capture" { "--features prophesee-capture/test-support" } else { "" } }} --locked --no-fail-fast --test {{ target }}

rust-test-bin package bin:
    cargo nextest run -p {{ package }} {{ if package == "prophesee-capture" { "--features prophesee-capture/test-support" } else { "" } }} --locked --no-fail-fast --bin {{ bin }}

toolchain-versions:
    rustc --version
    cargo --version
    cargo nextest --version
    cargo fmt --version
    cargo clippy --version
    nu --no-config-file tools/system-exec.nu -- /usr/bin/xcrun swift --version

run:
    nix run 'path:{{justfile_directory()}}#default'

error-guardrails:
    ast-grep test --config sgconfig.yml --skip-snapshot-tests
    nu --no-config-file tools/error-guardrails.nu check

rune-pin-check:
    nu --no-config-file tools/rune-pin-check.nu

blood-pin-check:
    nu --no-config-file tools/blood-pin-check.nu

blood-backend-build:
    cargo build -p blood-backend --locked
    mkdir blood/generated
    cp target/debug/libblood_backend.a blood/generated/libblood_backend.a

blood-check: blood-pin-check blood-backend-build
    cd blood; nix run 'path:{{justfile_directory()}}#blood' -- check

blood-test: blood-pin-check blood-backend-build
    cd blood; nix run 'path:{{justfile_directory()}}#blood' -- test

blood-build: blood-pin-check blood-backend-build
    cd blood; nix run 'path:{{justfile_directory()}}#blood' -- build prophesee_capture.main -o ../target/blood-prophesee-capture

rune-headless:
    cargo nextest run -p prophesee-capture --lib --locked --no-fail-fast -E 'test(rune_app::headless) | test(rune_app::entry)'

rune-a11y-golden:
    cargo nextest run -p prophesee-capture --locked --no-fail-fast --test rune_a11y_golden

rune-a11y-bless:
    with-env { RUNE_BLESS: "1" } { cargo nextest run -p prophesee-capture --locked --no-fail-fast --test rune_a11y_golden }

snapshots:
    nu --no-config-file tools/gallery.nu

headless-perf-gate:
    cargo nextest run -p prophesee-capture --locked --test rune_headless_perf_gate --no-capture

rune-event-render-fidelity:
    cargo nextest run -p prophesee-capture --locked --no-fail-fast --test rune_event_render_fidelity

rune-event-render-bench:
    with-env { RUNE_EVENT_BENCH_OUT: "target/bench-evidence/event-render.json" } { cargo test --locked --test rune_event_render_bench -- --ignored --nocapture --test-threads=1 }

rune-smoke-headless: rune-pin-check
    cargo run -p rune-smoke --locked --bin rune-smoke -- --snap target/rune-smoke-hello.png --scene on --settle
    cargo run -p rune-smoke --locked --bin rune-smoke -- --tree target/rune-smoke-hello.json --scene on --settle
    cargo run -p rune-smoke --locked --bin rune-gpu-smoke -- --snap target/rune-smoke-gpu.png --scene on --settle
    cargo run -p rune-smoke --locked --bin rune-gpu-smoke -- --tree target/rune-smoke-gpu.json --scene on --settle

rune-smoke-window: rune-pin-check
    with-env { RUNE_SMOKE_NATIVE_WINDOW: "1", RUNE_SMOKE_QUIT_MS: "5000" } { cargo run -p rune-smoke --locked --bin rune-smoke -- }
    with-env { RUNE_SMOKE_NATIVE_WINDOW: "1", RUNE_SMOKE_QUIT_MS: "5000" } { cargo run -p rune-smoke --locked --bin rune-gpu-smoke -- }

rune-smoke-self-check: rune-pin-check
    with-env { RUNE_SMOKE_SELF_CHECK: "1" } { cargo run -p rune-smoke --locked --bin rune-smoke -- }
    with-env { RUNE_SMOKE_SELF_CHECK: "1" } { cargo run -p rune-smoke --locked --bin rune-gpu-smoke -- }

rune-lock:
    cargo update --workspace

rune-nix-check:
    nix build --no-link 'path:{{justfile_directory()}}#checks.aarch64-darwin.rune-pin' 'path:{{justfile_directory()}}#checks.aarch64-darwin.rune-smoke'

check-fast: nix-parse nix-format-check rust-format-check research-fmt-check error-guardrails style-guardrail sim-corpus (sim-sweep "16") rune-pin-check blood-pin-check

style-guardrail: swift-appkit-build (rust-test-target "prophesee-capture" "style_guardrail")

check: check-fast rust-clippy research-clippy test research-test package
    nix build --no-link 'path:{{justfile_directory()}}#checks.aarch64-darwin.bundle' 'path:{{justfile_directory()}}#checks.aarch64-darwin.installer'
    nix build --no-link --rebuild --option keep-failed true 'path:{{justfile_directory()}}#binaries' 'path:{{justfile_directory()}}#prophesee-capture'

nix-parse:
    nix-instantiate --parse flake.nix | ignore
    nix-instantiate --parse nix/application.nix | ignore

nix-format:
    nixfmt flake.nix nix/application.nix

nix-format-check:
    nixfmt --check flake.nix nix/application.nix

binary-diff expected candidate:
    let result = (do { cmp -l $env.expected $env.candidate } | complete); print $result.stdout; print $result.stderr; exit $result.exit_code

binary-inspect target:
    /usr/bin/otool -l $env.target

nix-log derivation:
    nix log $env.derivation

package:
    nix build 'path:{{justfile_directory()}}#prophesee-capture'

package-check:
    nix build --no-link 'path:{{justfile_directory()}}#checks.aarch64-darwin.bundle' 'path:{{justfile_directory()}}#checks.aarch64-darwin.installer'

analyze input output:
    nix shell 'path:{{justfile_directory()}}#binaries' --command prophesee-events analyze $env.input --output $env.output

analyze-local input output:
    cargo run -p prophesee-events --locked --bin prophesee-events -- analyze $env.input --output $env.output

analyze-local-window input output window_us:
    cargo run -p prophesee-events --locked --bin prophesee-events -- analyze $env.input --output $env.output --window-us $env.window_us

rerun-open input:
    ^$env.PROPHESEE_RERUN_CLI $env.input

rerun-verify input:
    ^$env.PROPHESEE_RERUN_CLI rrd verify $env.input

rerun-stats input:
    ^$env.PROPHESEE_RERUN_CLI rrd stats $env.input

rerun-print input verbosity="":
    let flags = (if ($env.verbosity | is-empty) { [] } else { [$env.verbosity] }); ^$env.PROPHESEE_RERUN_CLI rrd print ...$flags $env.input

events-triggers input:
    cargo run -p prophesee-events --locked --bin prophesee-events -- triggers $env.input

derive-raw input output:
    cargo run -p prophesee-events --locked --bin prophesee-events -- derive-raw $env.input --output $env.output

rerun-view input mode="window" executable="result/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-events":
    let app = 'result/Applications/Prophesee Capture.app'; let manifest = (open ($app | path join 'Contents/Resources/build.json')); let viewer = ($app | path join $manifest.rerunViewer); let flags = (if $env.mode == "headless" { [--headless] } else { [] }); ^$env.executable view $env.input --viewer-app $viewer ...$flags

rerun-observe input output start_us end_us stride="1" executable="result/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-events":
    ^$env.executable observe $env.input --output $env.output --start-us $env.start_us --end-us $env.end_us --stride $env.stride

rerun-observe-full input output roi="" compare_roi="":
    let roi_args = (if ($env.roi | is-empty) { [] } else { [--roi $env.roi] }); let compare = (if ($env.compare_roi | is-empty) { [] } else { [--compare-roi $env.compare_roi] }); cargo run -p prophesee-events --locked --bin prophesee-events -- observe $env.input --output $env.output ...$roi_args ...$compare

rerun-observe-roi input output roi start_us end_us stride="1" compare_roi="":
    let compare = (if ($env.compare_roi | is-empty) { [] } else { [--compare-roi $env.compare_roi] }); cargo run -p prophesee-events --locked --bin prophesee-events -- observe $env.input --output $env.output --start-us $env.start_us --end-us $env.end_us --roi $env.roi --stride $env.stride ...$compare

rerun-observe-trigger-roi input output roi trigger_index="0" trigger_edge="any" pre_ms="50" post_ms="450" stride="1" compare_roi="":
    let compare = (if ($env.compare_roi | is-empty) { [] } else { [--compare-roi $env.compare_roi] }); cargo run -p prophesee-events --locked --bin prophesee-events -- observe $env.input --output $env.output --trigger-index $env.trigger_index --trigger-edge $env.trigger_edge --pre-ms $env.pre_ms --post-ms $env.post_ms --roi $env.roi --stride $env.stride ...$compare

rerun-view-trigger-roi input roi trigger_index="0" trigger_edge="any" pre_ms="50" post_ms="450" stride="1" compare_roi="" mode="window" executable="result/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-events":
    let app = 'result/Applications/Prophesee Capture.app'; let manifest = (open ($app | path join 'Contents/Resources/build.json')); let viewer = ($app | path join $manifest.rerunViewer); let flags = (if $env.mode == "headless" { [--headless] } else { [] }); let compare = (if ($env.compare_roi | is-empty) { [] } else { [--compare-roi $env.compare_roi] }); ^$env.executable view $env.input --viewer-app $viewer --trigger-index $env.trigger_index --trigger-edge $env.trigger_edge --pre-ms $env.pre_ms --post-ms $env.post_ms --roi $env.roi --stride $env.stride ...$compare ...$flags

rerun-viewer-state input endpoint executable="result/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-events":
    ^$env.executable viewer-state $env.input --endpoint $env.endpoint

rerun-viewer-seek input endpoint micros playing="false" executable="result/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-events":
    ^$env.executable viewer-state $env.input --endpoint $env.endpoint --seek-us $env.micros --play $env.playing

install:
    nix run 'path:{{justfile_directory()}}#install'

test: build swift-test rust-format-check rust-test

events-cli-build:
    cargo build -p prophesee-events --locked

events-cli-test: events-cli-build
    cargo nextest run -p prophesee-events --locked --no-fail-fast

mcp-build:
    cargo build -p prophesee-capture --locked

mcp-test: mcp-build
    cargo nextest run -p prophesee-capture --locked --no-fail-fast -E 'test(mcp_server)'

research-build:
    cargo build --manifest-path research/Cargo.toml --release --locked

research-test:
    cargo nextest run --manifest-path research/Cargo.toml --locked --no-fail-fast

research-fmt:
    cargo fmt --manifest-path research/Cargo.toml --all

research-fmt-check:
    cargo fmt --manifest-path research/Cargo.toml --all -- --check

research-clippy:
    cargo clippy --manifest-path research/Cargo.toml --all-targets --locked -- -D dead_code -D unused

[positional-arguments]
research-workbench-rrd RRD *TARGETS: research-build
    #!/usr/bin/env -S nu --no-config-file
    def main [rrd: string, ...targets: string] {
        let rrd_path = ($rrd | path expand)
        let out = ($rrd_path | path dirname | path join "speckle-workbench-preview.html")
        ^nu --no-config-file research/tools/workbench.nu build --rrd $rrd_path --out $out ...$targets
    }

rust-format:
    cargo fmt --all

rust-format-package package:
    cargo fmt --package {{ package }}

rust-format-check:
    cargo fmt --all -- --check

rust-test filter="all()": build
    with-env { RUST_MIN_STACK: "16777216" } { cargo nextest run --workspace --all-targets --locked --features prophesee-capture/test-support --no-fail-fast -E '{{ filter }}' }

replay-benchmark events="10000000" seeks="200":
    let fixture = ($env.TMPDIR | path join "native-replay-bench.mcap"); cargo run -p native-replay --example replay_bench --release --locked -- --fixture-events {{events}} --fixture-path $fixture --seek-samples {{seeks}}

replay-benchmark-input input seeks="200":
    cargo run -p native-replay --example replay_bench --release --locked -- --input {{input}} --seek-samples {{seeks}}

replay-benchmark-wait input seeks="3":
    cargo run -p native-replay --example replay_bench --release --locked -- --input {{input}} --seek-samples {{seeks}} --wait-index

replay-protocol-benchmark events="1000000" seeks="64" window_ms="2000" fps="120":
    with-env { REPLAY_BENCH_EVENTS: "{{events}}", REPLAY_BENCH_SEEKS: "{{seeks}}", REPLAY_BENCH_WINDOW_MS: "{{window_ms}}", REPLAY_BENCH_FPS: "{{fps}}" } { cargo test --release --locked --test capture_replay_bench -- --ignored --nocapture --test-threads=1 }

camera-test:
    cargo test --locked --test native_camera_live -- --ignored --nocapture

camera-discover:
    cargo nextest run -p prophesee-capture --locked --run-ignored only -E 'test(live_catalog_discovers_the_connected_camera)' --no-fail-fast --no-capture

camera-calibrate:
    cargo nextest run -p prophesee-capture --locked --run-ignored only -E 'test(live_calibration_only_reaches_completed_with_real_camera)' --no-fail-fast --no-capture
