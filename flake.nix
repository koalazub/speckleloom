{
  description = "Private macOS Prophesee event-camera GPUI application development environment";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      system = "aarch64-darwin";
      pkgs = import nixpkgs { inherit system; };
      appleSdk = pkgs.apple-sdk_27;
      lib = pkgs.lib;
      nextest = pkgs.stdenvNoCC.mkDerivation {
        pname = "cargo-nextest";
        version = "0.9.150";
        src = pkgs.fetchurl {
          url = "https://get.nexte.st/0.9.150/universal-apple-darwin.tar.gz";
          hash = "sha256-gqdZtNIY04NZQkGWqyRMRw6PfH0UnIFPu+701nw8MBo=";
        };
        sourceRoot = ".";
        dontStrip = true;
        installPhase = ''
          install -Dm555 cargo-nextest "$out/bin/cargo-nextest"
        '';
      };
      python = pkgs.python313;
      pythonTag = "cp${lib.replaceStrings [ "." ] [ "" ] python.pythonVersion}";
      source = lib.cleanSourceWith {
        src = lib.cleanSource self.outPath;
        filter =
          path: type:
          !(
            builtins.elem type [
              "directory"
              "symlink"
            ]
            && builtins.elem (builtins.baseNameOf (toString path)) [
              ".beads"
              ".venv"
              ".ruff_cache"
              ".mypy_cache"
              ".pytest_cache"
              ".build"
              ".swiftpm"
              "__pycache__"
              "target"
              "dist"
            ]
          );
      };
      uvLock = builtins.fromTOML (builtins.readFile (source + "/uv.lock"));
      cargoProject = (builtins.fromTOML (builtins.readFile (source + "/Cargo.toml"))).package;
      pythonProject = (builtins.fromTOML (builtins.readFile (source + "/pyproject.toml"))).project;
      pythonPackages = builtins.filter (package: package.name != pythonProject.name) uvLock.package;
      lockedWheel =
        package:
        let
          compatible =
            wheel:
            let
              name = builtins.baseNameOf wheel.url;
            in
            lib.hasSuffix "-py3-none-any.whl" name
            || lib.hasSuffix "-py2.py3-none-any.whl" name
            || (
              lib.hasInfix "macosx" name
              && lib.hasInfix "arm64" name
              && (
                lib.hasInfix "-${pythonTag}-${pythonTag}-" name
                || lib.hasInfix "-abi3-" name
                || lib.hasInfix "-py3-none-macosx_" name
              )
            );
          candidates = builtins.filter compatible (package.wheels or [ ]);
          selected =
            if package.source ? path then
              let
                matches = builtins.filter (
                  wheel: (wheel.filename or null) == builtins.baseNameOf package.source.path
                ) (package.wheels or [ ]);
              in
              if builtins.length matches == 1 then
                builtins.head matches
              else
                throw "Expected one locked local wheel for ${package.name}"
            else if candidates == [ ] then
              throw "No locked CPython ${python.pythonVersion} ARM64 macOS wheel for ${package.name}"
            else
              builtins.head candidates;
          filename =
            if package.source ? path then
              builtins.baseNameOf package.source.path
            else
              builtins.baseNameOf selected.url;
          artifact =
            if package.source ? path then
              let
                localArtifact = source + "/${package.source.path}";
                expectedHash = builtins.convertHash {
                  hash = selected.hash;
                  hashAlgo = "sha256";
                  toHashFormat = "base16";
                };
              in
              if builtins.hashFile "sha256" localArtifact == expectedHash then
                localArtifact
              else
                throw "Local wheel ${filename} does not match uv.lock"
            else
              pkgs.fetchurl {
                name = filename;
                url = selected.url;
                hash = builtins.convertHash {
                  hash = selected.hash;
                  hashAlgo = "sha256";
                  toHashFormat = "sri";
                };
              };
        in
        {
          inherit filename artifact;
          pin = "${package.name}==${package.version}";
        };
      pythonWheels = map lockedWheel pythonPackages;
      wheelhouse = pkgs.runCommand "prophesee-capture-locked-wheelhouse" { } ''
        mkdir -p "$out"
        ${lib.concatMapStringsSep "\n" (
          wheel: "cp -- ${lib.escapeShellArg (toString wheel.artifact)} \"$out/${wheel.filename}\""
        ) pythonWheels}
      '';
      pythonEnvironment =
        pkgs.runCommand "prophesee-capture-test-python"
          {
            nativeBuildInputs = [
              python
              pkgs.uv
            ];
          }
          ''
            export HOME="$TMPDIR/home"
            export UV_CACHE_DIR="$TMPDIR/uv-cache"
            mkdir -p "$HOME" "$UV_CACHE_DIR"
            uv venv --python "${python}/bin/python3" "$out"
            uv pip install --offline --no-index --find-links "${wheelhouse}" \
              --python "$out/bin/python" \
              ${lib.escapeShellArgs (map (wheel: wheel.pin) pythonWheels)}
          '';
      rerunApplication = "${pythonEnvironment}/${python.sitePackages}/rerun_sdk/rerun_cli/Rerun.app";
      rustSource = lib.cleanSourceWith {
        name = "prophesee-capture-rust-source";
        src = source;
        filter =
          path: type:
          type == "directory"
          || builtins.elem (builtins.baseNameOf (toString path)) [
            "Cargo.toml"
            "Cargo.lock"
          ]
          || builtins.any (suffix: lib.hasSuffix suffix (toString path)) [
            ".rs"
            ".fbs"
            ".conf"
          ];
      };
      rustApplication = {
        pname = cargoProject.name;
        inherit (cargoProject) version;
        src = source;
        cargoLock = {
          lockFile = rustSource + "/Cargo.lock";
          allowBuiltinFetchGit = true;
        };
        cargoBuildFlags = [ "--workspace" ];
        buildInputs = [ appleSdk ];
        nativeBuildInputs = with pkgs; [
          flatbuffers
          pkg-config
        ];
        FLATC = "${pkgs.flatbuffers}/bin/flatc";
      };
      nativeBinaries = pkgs.rustPlatform.buildRustPackage (
        rustApplication
        // {
          src = rustSource;
          PROPHESEE_SOURCE_ROOT = toString rustSource;
          PROPHESEE_RERUN_APP = rerunApplication;
          doCheck = false;
        }
      );
      applicationChecks = pkgs.rustPlatform.buildRustPackage (
        rustApplication
        // {
          pname = "${cargoProject.name}-checks";
          buildType = "debug";
          nativeCheckInputs = with pkgs; [
            nextest
            just
            nushell
            rustfmt
            swift
            swiftpm
            uv
            pythonEnvironment
          ];
          PROPHESEE_PYTHON = "${pythonEnvironment}/bin/python";
          PROPHESEE_NEXTEST = "${nextest}/bin/cargo-nextest";
          PROPHESEE_CARGO_FMT = "${pkgs.rustfmt}/bin/cargo-fmt";
          PROPHESEE_CARGO_CLIPPY = "${pkgs.clippy}/bin/cargo-clippy";
          UV_PYTHON = "${pythonEnvironment}/bin/python";
          PROPHESEE_PYTHON_SETUP = "uv pip check --python ${pythonEnvironment}/bin/python";
          preCheck = ''
            ln -s "${pythonEnvironment}" .venv
          '';
          checkPhase = ''
            runHook preCheck
            export HOME="$TMPDIR/home"
            export UV_CACHE_DIR="$TMPDIR/uv-cache"
            export UV_OFFLINE=1
            mkdir -p "$HOME" "$UV_CACHE_DIR"
            just test
            runHook postCheck
          '';
        }
      );
      delivery = import ./nix/application.nix {
        inherit
          pkgs
          appleSdk
          source
          pythonEnvironment
          rerunApplication
          ;
        binaries = nativeBinaries;
        version = cargoProject.version;
      };
    in
    {
      devShells.${system}.default = pkgs.mkShell {
        FLATC = "${pkgs.flatbuffers}/bin/flatc";
        PROPHESEE_NEXTEST = "${nextest}/bin/cargo-nextest";
        PROPHESEE_CARGO_FMT = "${pkgs.rustfmt}/bin/cargo-fmt";
        PROPHESEE_CARGO_CLIPPY = "${pkgs.clippy}/bin/cargo-clippy";
        buildInputs = [ appleSdk ];
        packages = with pkgs; [
          flatbuffers
          rustc
          cargo
          nextest
          rustfmt
          clippy
          swift
          swiftpm
          pkg-config
          python
          uv
          git
          just
          nushell
          nixfmt
        ];
      };
      packages.${system} = {
        default = delivery.application;
        prophesee-capture = delivery.application;
        binaries = nativeBinaries;
        application-control = delivery.applicationControl;
      };
      apps.${system} = {
        default = {
          type = "app";
          program = "${delivery.application}/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-gpui";
        };
        install = {
          type = "app";
          program = "${delivery.installer}/bin/prophesee-capture-install";
        };
      };
      checks.${system} = {
        application = applicationChecks;
        bundle = delivery.bundleCheck;
        installer = delivery.installerCheck;
        appkit = delivery.applicationControl;
      };
    };
}
