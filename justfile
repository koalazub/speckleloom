set shell := ["nu", "-c"]
set export

python_setup := env("PROPHESEE_PYTHON_SETUP", "uv sync --locked")
python := env("PROPHESEE_PYTHON", "uv run --locked python")
runtime_export := env("PROPHESEE_RUNTIME_EXPORT", env("TMPDIR", ".") + "/prophesee-capture-requirements.txt")
nextest := env("PROPHESEE_NEXTEST", "cargo-nextest")
cargo_fmt := env("PROPHESEE_CARGO_FMT", "cargo-fmt")
cargo_clippy := env("PROPHESEE_CARGO_CLIPPY", "cargo-clippy")

default:
    just --list

changes target=".":
    jj diff $env.target

analysis-state:
    ps --long | where name =~ '(?i)prophesee|rerun' | select pid ppid name cpu mem

build:
    cargo build --workspace --locked

swift-build:
    env -u SDKROOT -u DEVELOPER_DIR -u SWIFT_EXEC -u SWIFT_DRIVER_SWIFT_FRONTEND_EXEC -u MACOSX_DEPLOYMENT_TARGET /usr/bin/swift build --package-path tools/application-control --configuration release --disable-sandbox

swift-test:
    env -u SDKROOT -u DEVELOPER_DIR -u SWIFT_EXEC -u SWIFT_DRIVER_SWIFT_FRONTEND_EXEC -u MACOSX_DEPLOYMENT_TARGET /usr/bin/swift test --package-path tools/application-control --disable-sandbox

rust-lock:
    cargo update --offline --package prophesee-gpui --package prophesee-events

rerun-control-test:
    just rust-test 'test(viewer_control) | test(importer) | test(rerun_link)'

rust-clippy:
    {{ cargo_clippy }} clippy --workspace --all-targets --locked

toolchain-versions:
    rustc --version
    cargo --version
    {{ nextest }} nextest --version
    {{ cargo_fmt }} fmt --version
    {{ cargo_clippy }} clippy --version

run:
    nix run .#default

check-fast: nix-parse nix-format-check rust-format-check python-check

check: check-fast test package
    nix build --no-link .#checks.aarch64-darwin.bundle .#checks.aarch64-darwin.installer
    nix build --no-link --rebuild --option keep-failed true .#binaries .#prophesee-capture

nu-check target:
    nu-check --debug $env.target

nix-parse:
    nix-instantiate --parse flake.nix
    nix-instantiate --parse nix/application.nix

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
    nix build .#prophesee-capture

analyze input output:
    nix shell .#binaries --command prophesee-events analyze $env.input --output $env.output

rerun-view input mode="window" executable="result/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-events":
    let manifest = (open 'result/Applications/Prophesee Capture.app/Contents/Resources/build.json'); let flags = (if $env.mode == "headless" { [--headless] } else { [] }); ^$env.executable view $env.input --viewer-app $manifest.rerunViewer ...$flags

rerun-observe input output start_us end_us stride="1" executable="result/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-events":
    ^$env.executable observe $env.input --output $env.output --start-us $env.start_us --end-us $env.end_us --stride $env.stride

rerun-viewer-state input endpoint executable="result/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-events":
    ^$env.executable viewer-state $env.input --endpoint $env.endpoint

rerun-viewer-seek input endpoint micros playing="false" executable="result/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-events":
    ^$env.executable viewer-state $env.input --endpoint $env.endpoint --seek-us $env.micros --play $env.playing

verify-application app="result/Applications/Prophesee Capture.app":
    {{ python }} -B verify_nix_application.py --app '{{ app }}' --headless

install:
    nix run .#install

python-test: python-environment python-check flatbuffers-check flatbuffers-reproducible
    just python-unit-tests 'test_*.py'
    just python-package-tests

test: build swift-test python-test rust-format-check rust-test

python-check: python-lint python-format

flatbuffers-generate:
    {{ python }} -B tools/flatbuffers_codegen.py generate

flatbuffers-check:
    {{ python }} -B tools/flatbuffers_codegen.py check

flatbuffers-reproducible:
    {{ python }} -B tools/flatbuffers_codegen.py reproducible

python-environment:
    {{ python_setup }}
    uv export --locked --format requirements.txt --no-hashes --no-annotate --no-header --no-dev --no-emit-project --output-file '{{ runtime_export }}'
    cmp requirements-capture.txt '{{ runtime_export }}'

python-fix target=".":
    {{ python }} -m ruff check --fix --config pyproject.toml '{{ target }}'
    {{ python }} -m ruff format --config pyproject.toml '{{ target }}'
    {{ python }} -m ruff check --config pyproject.toml '{{ target }}'
    {{ python }} -m ruff format --check --config pyproject.toml '{{ target }}'

python-lint:
    {{ python }} -m ruff check --config pyproject.toml --output-format concise .

python-format:
    {{ python }} -m ruff format --check --config pyproject.toml --output-format concise .

python-unit-tests pattern="test_*.py":
    {{ python }} -B -m unittest discover -s src -p '{{ pattern }}' -v

python-package-tests pattern="test_*.py":
    {{ python }} -I -B -m unittest discover -s . -p '{{ pattern }}' -v

events-cli-build: python-environment
    cargo build -p prophesee-events --locked

events-cli-test: events-cli-build
    {{ nextest }} nextest run -p prophesee-events --locked --no-fail-fast

native-event-job-test: events-cli-build
    {{ nextest }} nextest run -p prophesee-gpui --locked --no-fail-fast -E 'test(native_event_job)'

rust-replay-test:
    {{ nextest }} nextest run --workspace --all-targets --locked -E 'test(replay) | test(drop)'

rust-format:
    {{ cargo_fmt }} fmt --all

rust-format-check:
    {{ cargo_fmt }} fmt --all -- --check

rust-test filter="all()":
    {{ nextest }} nextest run --workspace --all-targets --locked --no-fail-fast -E '{{ filter }}'

camera-test:
    cargo test --locked --features hardware-tests --test native_camera_live -- --nocapture

ui-test app="result/Applications/Prophesee Capture.app" scenario="all": python-environment python-check
    /usr/bin/caffeinate -d -i -t 600 {{ python }} -B verify_ui_interaction.py --app '{{ app }}' --scenario '{{ scenario }}'

jev-visual-judge manifest output timeout="30":
    {{ python }} -I -B tools/jev_visual_judge.py --manifest '{{ manifest }}' --output '{{ output }}' --timeout-seconds '{{ timeout }}'

native-ui-build sdk:
    /usr/bin/xcrun swiftc -parse-as-library -O -swift-version 6 -strict-concurrency=complete -D NATIVE_DESKTOP_SESSION -sdk '{{ sdk }}' verify_ui.swift tools/desktop_session.swift -o target/verify-ui-helper
    /usr/bin/xcrun swiftc -parse-as-library -O -swift-version 6 -strict-concurrency=complete -sdk '{{ sdk }}' tools/jev_image_client.swift -o target/jev-image-client

native-ui-preflight:
    target/verify-ui-helper --preflight

native-ui-await-unlock:
    target/verify-ui-helper --await-unlock

native-ui-session:
    target/verify-ui-helper

native-ui-file-session directory:
    target/verify-ui-helper --serve-files '{{ directory }}'

native-ui-request directory request:
    target/verify-ui-helper --request '{{ directory }}' '{{ request }}'

jev-image image questions output:
    target/jev-image-client --image '{{ image }}' --questions '{{ questions }}' --output '{{ output }}'
