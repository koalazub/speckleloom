set shell := ["nu", "-c"]
set export

default:
    just --list

changes target=".":
    jj diff $env.target

build: blood-build

clean:
    if ("target" | path exists) { rm --recursive --force --permanent "target" }
    if ("blood/.blood" | path exists) { rm --recursive --force --permanent "blood/.blood" }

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

blood-test-update:
    cd blood; nix run 'path:{{justfile_directory()}}#blood' -- test --update

blood-build:
    if not ("target" | path exists) { mkdir target }
    cd blood; nix run 'path:{{justfile_directory()}}#blood' -- build prophesee_capture.main -o ../target/prophesee-capture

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

check-fast: nix-parse nix-format-check blood-check blood-test swift-test

check: check-fast blood-build package package-check

bench-replay input output seeks="100":
    ./target/prophesee-capture --bench-replay $env.input $env.output $env.seeks

bench-replay-series input output_dir="target/bench-evidence" runs="15" seeks="64":
    if not ($env.output_dir | path exists) { mkdir $env.output_dir }
    ./target/prophesee-capture --bench-replay-series $env.input $env.output_dir $env.runs $env.seeks

bench-live bundle output label revision home trials="5" settle="2" window="4":
    if not ($env.home | path exists) { mkdir $env.home }
    nu --no-config-file tools/system-exec.nu -- /usr/bin/xcrun swift tools/measure_launch.swift $env.bundle $env.output $env.label $env.revision $env.home $env.trials $env.settle $env.window

bench-event-render output_json screenshot_png frames="60":
    ./target/prophesee-capture --bench-event-render $env.output_json $env.screenshot_png $env.frames

benchmark-report input output_dir="target/bench-evidence" seeks="100" frames="60":
    if not ($env.output_dir | path exists) { mkdir $env.output_dir }
    ./target/prophesee-capture --bench-replay $env.input ($env.output_dir | path join "replay.json") $env.seeks
    ./target/prophesee-capture --bench-event-render ($env.output_dir | path join "event-render.json") ($env.output_dir | path join "event-render.png") $env.frames

benchmark-comparison reference output_json output_svg output_png:
    ./target/prophesee-capture --benchmark-report $env.reference $env.output_json $env.output_svg
    ./target/prophesee-capture --benchmark-poster $env.reference $env.output_png

needle-approximation input output:
    ./target/prophesee-capture --needle-approximation $env.input $env.output

toolchain-versions:
    cd blood; nix run 'path:{{justfile_directory()}}#blood' -- --version
    nix --version
    nu --no-config-file tools/system-exec.nu -- /usr/bin/xcrun swift --version
