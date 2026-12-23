set shell := ["nu", "-c"]
set export

default:
    just --list

changes target=".":
    jj diff $env.target

build: blood-build

clean:
    nu tools/artifacts.nu clean
    if ("blood/.blood" | path exists) { rm --recursive --force --permanent "blood/.blood" }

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

blood-pin-check:
    nu --no-config-file tools/blood-pin-check.nu

blood-check:
    cd blood; nix run 'path:{{justfile_directory()}}#blood' -- check

blood-test:
    cd blood; nix run 'path:{{justfile_directory()}}#blood' -- test

blood-build:
    ^/bin/mkdir -p target; cd blood; nix run 'path:{{justfile_directory()}}#blood' -- build prophesee_capture.main -o ../target/prophesee-capture

blood-run args="":
    cd blood; nix run 'path:{{justfile_directory()}}#blood' -- run prophesee_capture.main -- {{args}}

blood-app:
    nix build 'path:{{justfile_directory()}}#prophesee-capture'

package: blood-app

package-check:
    nix build --no-link 'path:{{justfile_directory()}}#checks.aarch64-darwin.bundle' 'path:{{justfile_directory()}}#checks.aarch64-darwin.installer'

nix-parse:
    nix-instantiate --parse flake.nix | ignore
    nix-instantiate --parse nix/application.nix | ignore

nix-format:
    nixfmt flake.nix nix/application.nix

nix-format-check:
    nixfmt --check flake.nix nix/application.nix

run:
    nix run 'path:{{justfile_directory()}}#default'

install:
    nix run 'path:{{justfile_directory()}}#install'

test: blood-test swift-test

check-fast: nix-parse nix-format-check blood-pin-check blood-check blood-test swift-test

check: check-fast blood-build package package-check

bench-replay input output seeks="100":
    ^target/prophesee-capture --bench-replay $env.input $env.output $env.seeks

bench-event-render output_json screenshot_png frames="60":
    ^target/prophesee-capture --bench-event-render $env.output_json $env.screenshot_png $env.frames

benchmark-report input output_dir="target/bench-evidence" seeks="100" frames="60":
    ^/bin/mkdir -p $env.output_dir
    let replay = ($env.output_dir | path join "replay.json"); ^target/prophesee-capture --bench-replay $env.input $replay $env.seeks
    let event = ($env.output_dir | path join "event-render.json"); let shot = ($env.output_dir | path join "event-render.png"); ^target/prophesee-capture --bench-event-render $event $shot $env.frames
    let replay = ($env.output_dir | path join "replay.json"); print $"Replay report: ($replay)"
    let event = ($env.output_dir | path join "event-render.json"); let shot = ($env.output_dir | path join "event-render.png"); print $"Event render report: ($event)"; print $"Event render screenshot: ($shot)"

toolchain-versions:
    cd blood; nix run 'path:{{justfile_directory()}}#blood' -- --version
    nix --version
    nu --no-config-file tools/system-exec.nu -- /usr/bin/xcrun swift --version
