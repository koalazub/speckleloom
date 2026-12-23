{
  description = "Private macOS Prophesee event-camera Rune application development environment";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.fenix = {
    url = "github:nix-community/fenix";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    {
      self,
      nixpkgs,
      fenix,
    }:
    let
      system = "aarch64-darwin";
      pkgs = nixpkgs.legacyPackages.${system};
      appleSdk = pkgs.apple-sdk_27;
      rustToolchain = fenix.packages.${system}.latest.withComponents [
        "rustc"
        "cargo"
        "rustfmt"
        "clippy"
      ];
      rustPlatform = pkgs.makeRustPlatform {
        rustc = rustToolchain;
        cargo = rustToolchain;
      };
      lib = pkgs.lib;
      binaryUuid = "50524341-5050-4341-5050-434150545552";
      nextest = pkgs.cargo-nextest;
      checkJjStub = pkgs.writeShellScriptBin "jj" ''
        if [ "$1" = "diff" ]; then
          exit 0
        fi
        echo "jj history is unavailable in the Nix check sandbox" >&2
        exit 1
      '';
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
              ".direnv"
              ".build"
              ".swiftpm"
              "target"
              "dist"
            ]
          );
      };
      cargoProject = (builtins.fromTOML (builtins.readFile (source + "/Cargo.toml"))).package;
      runePin = builtins.fromTOML (builtins.readFile ./tools/rune-pin.toml);
      bloodPin = builtins.fromTOML (builtins.readFile ./tools/blood-pin.toml);
      blood = pkgs.stdenvNoCC.mkDerivation {
        pname = "blood";
        version = bloodPin.version;
        src = pkgs.fetchurl {
          name = bloodPin.archive;
          url = bloodPin.url;
          hash = bloodPin.sha256;
        };
        dontConfigure = true;
        dontBuild = true;
        dontStrip = true;
        unpackPhase = "tar -xzf $src";
        installPhase = ''
                    mkdir -p "$out/libexec/blood" "$out/bin"
                    cp -R blood share std-store "$out/libexec/blood/"
                    chmod +x "$out/libexec/blood/blood"
                    cat > "$out/bin/blood" <<EOF
          #!/bin/sh
          unset SDKROOT DEVELOPER_DIR
          export BLOOD_CC=/usr/bin/clang
          exec "$out/libexec/blood/blood" "\$@"
          EOF
                    chmod +x "$out/bin/blood"
        '';
        meta = {
          description = "Blood compiler pinned to the release archive";
          license = lib.licenses.mit;
          mainProgram = "blood";
        };
      };
      rerunArchive = pkgs.fetchurl {
        name = "rerun-cli-0.43.2-aarch64-apple-darwin";
        url = "https://github.com/rerun-io/rerun/releases/download/0.43.2/rerun-cli-0.43.2-aarch64-apple-darwin";
        hash = "sha256-JKKfpnwl5o3dnJwgxK2NhOCNEKZoYy6MnaNeFmFYjms=";
      };
      rerunApplication =
        pkgs.runCommand "prophesee-rerun-viewer"
          {
            nativeBuildInputs = [ pkgs.coreutils ];
          }
          ''
            mkdir -p "$out/Rerun.app/Contents/MacOS"
            install -m755 ${rerunArchive} "$out/Rerun.app/Contents/MacOS/Rerun"
            cat > "$out/Rerun.app/Contents/Info.plist" <<'PLIST'
            <?xml version="1.0" encoding="UTF-8"?>
            <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
            <plist version="1.0">
            <dict>
              <key>CFBundleDisplayName</key>
              <string>Rerun</string>
              <key>CFBundleExecutable</key>
              <string>Rerun</string>
              <key>CFBundleIdentifier</key>
              <string>io.rerun.viewer</string>
              <key>CFBundleName</key>
              <string>Rerun</string>
              <key>CFBundlePackageType</key>
              <string>APPL</string>
              <key>CFBundleShortVersionString</key>
              <string>0.43.2</string>
              <key>CFBundleVersion</key>
              <string>0.43.2</string>
              <key>LSMinimumSystemVersion</key>
              <string>11.0</string>
            </dict>
            </plist>
            PLIST
          '';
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
            ".h"
            ".fbs"
            ".conf"
            ".nu"
          ];
      };
      cargoLockPackages = (builtins.fromTOML (builtins.readFile (rustSource + "/Cargo.lock"))).package;
      cargoVendorPackages = builtins.filter (package: package ? source) cargoLockPackages;
      runeSourcePrefix = "git+${runePin.url}?rev=${runePin.rev}#${runePin.rev}";
      runePackages = builtins.filter (
        package: (package ? source) && package.source == runeSourcePrefix
      ) cargoLockPackages;
      runeVersions = lib.listToAttrs (
        map (package: {
          name = package.name;
          value = package.version;
        }) runePackages
      );
      runeVendorFor = package: if package.source == runeSourcePrefix then runeVendor else cargoVendor;
      cargoVendor = rustPlatform.importCargoLock {
        lockFile = rustSource + "/Cargo.lock";
        outputHashes = {
          "rune-0.0.1" = "sha256-Xab0LSaWAZ4D5qOzCEQS8pCT3pBWzPNAzIHodwH5Qn0=";
        };
      };
      runeVendor =
        pkgs.runCommand "prophesee-rune-vendor"
          {
            nativeBuildInputs = [ pkgs.nushell ];
          }
          ''
            mkdir -p "$out"
            ${lib.concatMapStringsSep "\n" (package: ''
              cp -RL ${cargoVendor}/${package.name}-${package.version} "$out/${package.name}-${package.version}"
              chmod -R u+w "$out/${package.name}-${package.version}"
            '') runePackages}
            nu --no-config-file ${./tools/rune-vendor-patch.nu} "$out" ${lib.escapeShellArg (builtins.toJSON runeVersions)}
          '';
      cargoDeps = pkgs.linkFarm "cargo-vendor-dir" (
        map (package: {
          name = "${package.name}-${package.version}";
          path = "${runeVendorFor package}/${package.name}-${package.version}";
        }) cargoVendorPackages
        ++ [
          {
            name = ".cargo";
            path = "${cargoVendor}/.cargo";
          }
          {
            name = "Cargo.lock";
            path = "${cargoVendor}/Cargo.lock";
          }
        ]
      );
      rustApplication = {
        pname = cargoProject.name;
        inherit (cargoProject) version;
        src = source;
        inherit cargoDeps;
        RUNE_REQUIRE_PRECOMPILED_SHADERS = "1";
        preBuild = ''
          export RUSTFLAGS="--remap-path-prefix=$NIX_BUILD_TOP=/build --remap-path-prefix=${rustSource}=/source"
          export RUNE_REQUIRE_PRECOMPILED_SHADERS=1
        '';
        cargoBuildFlags = [ "--workspace" ];
        buildInputs = [
          appleSdk
          pkgs.zstd
        ];
        nativeBuildInputs = [
          pkgs.flatbuffers
          pkgs.pkg-config
        ];
      };
      appkitBridge = pkgs.stdenv.mkDerivation {
        pname = "prophesee-appkit-bridge";
        inherit (cargoProject) version;
        src = source;
        nativeBuildInputs = [
          pkgs.just
          pkgs.nushell
        ];
        dontFixup = true;
        buildPhase = ''
          runHook preBuild
          test -x /usr/bin/xcrun
          just swift-appkit-build
          runHook postBuild
        '';
        doCheck = true;
        checkPhase = ''
          runHook preCheck
          just swift-appkit-test
          runHook postCheck
        '';
        installPhase = ''
          runHook preInstall
          install -Dm755 tools/appkit-bridge/.build/release/libPropheseeAppKitBridge.dylib "$out/lib/libPropheseeAppKitBridge.dylib"
          runHook postInstall
        '';
      };
      nativeBinaries = rustPlatform.buildRustPackage (
        rustApplication
        // {
          src = rustSource;
          PROPHESEE_APPKIT_BRIDGE_LIBRARY = "${appkitBridge}/lib";
          doCheck = false;
          postFixup = ''
            for binary in "$out"/bin/*; do
              "$out/bin/patch_lc_uuid" "$binary" ${binaryUuid}
              /usr/bin/codesign --force --sign - --timestamp=none "$binary"
            done
          '';
        }
      );
      applicationChecks = rustPlatform.buildRustPackage (
        rustApplication
        // {
          pname = "${cargoProject.name}-checks";
          buildType = "debug";
          PROPHESEE_APPKIT_BRIDGE_LIBRARY = "${appkitBridge}/lib";
          PROPHESEE_RERUN_CLI = "${rerunApplication}/Rerun.app/Contents/MacOS/Rerun";
          PROPHESEE_RERUN_APP = "${rerunApplication}/Rerun.app";
          nativeCheckInputs = [
            nextest
            pkgs.ast-grep
            pkgs.just
            pkgs.nix
            pkgs.nixfmt
            pkgs.nushell
            rustToolchain
          ];
          checkPhase = ''
            runHook preCheck
            just test
            PATH="${checkJjStub}/bin:$PATH" just check-fast
            runHook postCheck
          '';
        }
      );
      runePinCheck =
        pkgs.runCommand "prophesee-rune-pin-check"
          {
            nativeBuildInputs = [ pkgs.nushell ];
          }
          ''
            nu --no-config-file ${source}/tools/rune-pin-check.nu
            touch $out
          '';
      bloodPinCheck =
        pkgs.runCommand "prophesee-blood-pin-check"
          {
            nativeBuildInputs = [ pkgs.nushell ];
          }
          ''
            nu --no-config-file ${source}/tools/blood-pin-check.nu
            touch $out
          '';
      runeSmokeCheck =
        pkgs.runCommand "prophesee-rune-smoke-check"
          {
            nativeBuildInputs = [
              pkgs.coreutils
              pkgs.jq
            ];
          }
          ''
            work="$NIX_BUILD_TOP/rune-smoke"
            mkdir -p "$work"
            test -x ${nativeBinaries}/bin/rune-smoke
            test -x ${nativeBinaries}/bin/rune-gpu-smoke
            RUNE_SMOKE_SELF_CHECK=1 RUNE_REQUIRE_PRECOMPILED_SHADERS=1 ${nativeBinaries}/bin/rune-smoke
            RUNE_SMOKE_SELF_CHECK=1 RUNE_REQUIRE_PRECOMPILED_SHADERS=1 ${nativeBinaries}/bin/rune-gpu-smoke
            RUNE_REQUIRE_PRECOMPILED_SHADERS=1 ${nativeBinaries}/bin/rune-smoke \
              --snap "$work/rune-smoke.png" --tree "$work/rune-smoke.json" --scene on --settle
            RUNE_REQUIRE_PRECOMPILED_SHADERS=1 ${nativeBinaries}/bin/rune-gpu-smoke \
              --snap "$work/rune-gpu-smoke.png" --tree "$work/rune-gpu-smoke.json" --scene on --settle
            png_dimensions() {
              file="$1"
              test -s "$file"
              test "$(od -An -tx1 -N8 "$file" | tr -d ' \n')" = "89504e470d0a1a0a"
              read w1 w2 w3 w4 h1 h2 h3 h4 < <(od -An -tu1 -j16 -N8 "$file")
              printf '%s %s\n' \
                "$((w1 * 16777216 + w2 * 65536 + w3 * 256 + w4))" \
                "$((h1 * 16777216 + h2 * 65536 + h3 * 256 + h4))"
            }
            test "$(png_dimensions "$work/rune-smoke.png")" = "640 400"
            test "$(png_dimensions "$work/rune-gpu-smoke.png")" = "800 600"
            test "$(wc -c < "$work/rune-smoke.png" | tr -d ' ')" -gt 512
            test "$(wc -c < "$work/rune-gpu-smoke.png" | tr -d ' ')" -gt 512
            jq -e '
              (.elements | type) == "array"
              and (.elements | length) > 0
              and (.elements | any(.key == "switch" and .role == "switch" and .label == "Rune smoke"))
              and (.elements | any((.text // "") == "Rune smoke on"))
              and (.viewport[0] == 320 and .viewport[1] == 200)
            ' "$work/rune-smoke.json" > /dev/null
            jq -e '
              (.elements | type) == "array"
              and (.elements | length) > 0
              and (.elements | any(.key == "pattern" and .rect[2] > 0 and .rect[3] > 0))
              and (.elements | any((.text // "") == "Rune GPU smoke"))
              and (.viewport[0] == 400 and .viewport[1] == 300)
            ' "$work/rune-gpu-smoke.json" > /dev/null
            touch $out
          '';
      delivery = import ./nix/application.nix {
        inherit
          pkgs
          source
          rerunApplication
          appkitBridge
          ;
        binaries = nativeBinaries;
        version = cargoProject.version;
      };
    in
    {
      devShells.${system}.default = pkgs.mkShell {
        buildInputs = [ appleSdk ];
        PROPHESEE_RERUN_CLI = "${rerunApplication}/Rerun.app/Contents/MacOS/Rerun";
        PROPHESEE_RERUN_APP = "${rerunApplication}/Rerun.app";
        packages = [
          pkgs.flatbuffers
          rustToolchain
          nextest
          pkgs.pkg-config
          pkgs.git
          pkgs.just
          pkgs.nushell
          pkgs.nixfmt
          rerunApplication
          blood
        ];
      };
      packages.${system} = {
        default = delivery.application;
        prophesee-capture = delivery.application;
        binaries = nativeBinaries;
        rust-toolchain = rustToolchain;
        application-control = delivery.applicationControl;
        appkit-bridge = appkitBridge;
        rerun-viewer = rerunApplication;
        blood = blood;
      };
      apps.${system} = {
        default = {
          type = "app";
          program = delivery.applicationExecutable;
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
        appkit-bridge = appkitBridge;
        rune-pin = runePinCheck;
        rune-smoke = runeSmokeCheck;
        blood-pin = bloodPinCheck;
      };
    };
}
