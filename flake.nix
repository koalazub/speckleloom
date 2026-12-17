{
  description = "Private macOS Prophesee event-camera GPUI application development environment";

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
      gpuiPackage = lib.findFirst (
        package: package.name == "gpui" && package ? source
      ) null cargoLockPackages;
      cargoVendor = rustPlatform.importCargoLock {
        lockFile = rustSource + "/Cargo.lock";
        allowBuiltinFetchGit = true;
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
          {
            name = "gpui";
            path = "${cargoVendor}/gpui-${gpuiPackage.version}";
          }
        ]
      );
      rustApplication = {
        pname = cargoProject.name;
        inherit (cargoProject) version;
        src = source;
        inherit cargoDeps;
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
            pkgs.just
            pkgs.nushell
            rustToolchain
          ];
          checkPhase = ''
            runHook preCheck
            just test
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
      runeSmokeCheck =
        pkgs.runCommand "prophesee-rune-smoke-check"
          {
            nativeBuildInputs = [ pkgs.nushell ];
          }
          ''
            test -x ${nativeBinaries}/bin/rune-smoke
            test -x ${nativeBinaries}/bin/rune-gpu-smoke
            RUNE_SMOKE_SELF_CHECK=1 ${nativeBinaries}/bin/rune-smoke
            RUNE_SMOKE_SELF_CHECK=1 ${nativeBinaries}/bin/rune-gpu-smoke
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
      };
    };
}
