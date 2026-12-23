{
  description = "Private macOS Prophesee event-camera pure Blood application";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    {
      self,
      nixpkgs,
    }:
    let
      system = "aarch64-darwin";
      pkgs = nixpkgs.legacyPackages.${system};
      lib = pkgs.lib;
      version = "0.1.0";
      source = lib.cleanSourceWith {
        src = lib.cleanSource self.outPath;
        filter =
          path: type:
          let
            base = builtins.baseNameOf (toString path);
            excludedDirectory = builtins.elem base [
              ".beads"
              ".blood"
              ".build"
              ".direnv"
              ".git"
              ".jj"
              ".swiftpm"
              "dist"
              "snapshots"
              "target"
            ];
          in
          !(base == "result") && !((type == "directory" || type == "symlink") && excludedDirectory);
      };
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
      bloodUrl = "https://github.com/anomalyco/blood.git";
      bloodSource = pkgs.fetchurl {
        name = "blood-${bloodPin.version}-source.tar.gz";
        url = "https://github.com/anomalyco/blood/archive/${bloodPin.commit}.tar.gz";
        hash = "sha256-qsPwCVj8aIVIueembN+iH07uM5sEiReV3VyWDY5kmz0=";
      };
      bloodPackages = [
        {
          name = "abi";
          path = "pkg/abi";
          hash = "blake3:822d120dcbceec703ec52f949cf866719ab88d403ab1f4047490e943cce72209";
        }
        {
          name = "ui";
          path = "pkg/ui";
          hash = "blake3:84fe0229f1c499e7d82c6bcb2eace217255bcaef76dc6e74a8d611dbf3e2dd1f";
          tagRef = "refs/tags/v${bloodPin.version}";
        }
        {
          name = "ui.authority";
          path = "pkg/ui/authority";
          hash = "blake3:1a0e489c9c76f159493e8be3a3b6ae64473d6d726adfe9a51a862c1f5b7ffb60";
        }
        {
          name = "ui.doc";
          path = "pkg/ui/doc";
          hash = "blake3:fab43faff6aaff0b179bf067e577221aa7106fbc11c813096468216738021ee1";
        }
        {
          name = "ui.handoff";
          path = "pkg/ui/handoff";
          hash = "blake3:0273c0c0795cc48e6eaf71da30a9bee37d21a2835ca9a01e35f1a883de5f0167";
        }
        {
          name = "ui.render_plan";
          path = "pkg/ui/render_plan";
          hash = "blake3:21916f81819272dc1c5e6d8104d188da6145db6fe1bf7ae41e3cde6afbac4f9b";
        }
        {
          name = "ui.tokens";
          path = "pkg/ui/tokens";
          hash = "blake3:db5ea6549ef6ee23afd65321f0324c072e05348af920ddf2c9ce1329601d0f77";
        }
      ];
      bloodPackageTreeSetup = lib.concatMapStringsSep "\n" (dep: ''
        package_dir="$out/${lib.removePrefix "blake3:" dep.hash}"
        cp -R "$TMPDIR/blood-source/${dep.path}" "$package_dir"
        find "$package_dir" -depth -mindepth 1 -type d -exec sh -c 'for dir do if [ -f "$dir/package.blood" ]; then rm -rf "$dir"; fi; done' _ {} +
        find "$package_dir" -type d -exec chmod 0755 {} +
        find "$package_dir" -type f -exec sh -c 'for file do if [ -x "$file" ]; then chmod 0555 "$file"; else chmod 0444 "$file"; fi; done' _ {} +
      '') bloodPackages;
      bloodPackageReceiptSetup = lib.concatMapStringsSep "\n" (dep: ''
        git_id=$(receipt_id "blood.pkg.git.v1" "${bloodUrl}" "${bloodPin.commit}" "${dep.path}" "${dep.hash}")
        printf '%s' "$git_id" > "$out/.git-$git_id"
        ws_id=$(receipt_id "blood.pkg.ws-member.v1" "${bloodUrl}" "${bloodPin.commit}" "${dep.name}")
        printf '%s\n%s\n' "$ws_id" "${dep.path}" > "$out/.ws-$ws_id"
        ${lib.optionalString (dep ? tagRef) ''
          tag_id=$(receipt_id "blood.pkg.tag.v1" "${bloodUrl}" "${dep.tagRef}" "${bloodPin.commit}")
          printf '%s' "$tag_id" > "$out/.tag-$tag_id"
        ''}
      '') bloodPackages;
      bloodPackageCache =
        pkgs.runCommand "prophesee-blood-package-cache-${bloodPin.version}"
          {
            nativeBuildInputs = [
              pkgs.b3sum
              pkgs.coreutils
              pkgs.findutils
              pkgs.gnutar
              pkgs.gzip
            ];
          }
          ''
            mkdir -p "$out" "$TMPDIR/blood-source"
            tar -xzf ${bloodSource} -C "$TMPDIR/blood-source" --strip-components=1
            receipt_id() {
              context="$1"
              shift
              {
                printf "\\$(printf '%03o' "$#")"
                for part in "$@"; do
                  len=''${#part}
                  while [ "$len" -ge 128 ]; do
                    printf "\\$(printf '%03o' $(( (len & 127) | 128 )))"
                    len=$(( len >> 7 ))
                  done
                  printf "\\$(printf '%03o' "$len")"
                  printf '%s' "$part"
                done
              } | b3sum --derive-key "$context" --no-names | tr -d '\n'
            }
            ${bloodPackageTreeSetup}
            ${bloodPackageReceiptSetup}
          '';
      bloodSourceTree = lib.cleanSourceWith {
        name = "prophesee-blood-source";
        src = source + "/blood";
        filter =
          path: type:
          !(
            type == "directory"
            && builtins.elem (builtins.baseNameOf (toString path)) [
              ".blood"
              "generated"
            ]
          );
      };
      bloodApplication = pkgs.stdenvNoCC.mkDerivation {
        pname = "prophesee-capture-binary";
        inherit version;
        src = bloodSourceTree;
        dontConfigure = true;
        nativeBuildInputs = [ blood ];
        buildPhase = ''
          runHook preBuild
          chmod -R u+w .
          mkdir -p benchmarks
          cp -R ${source}/benchmarks/evidence benchmarks/evidence
          chmod -R u+w benchmarks
          work="$TMPDIR/prophesee-capture-build"
          mkdir -p "$work/home"
          cp -R ${bloodPackageCache} "$work/blood-cache"
          chmod -R u+w "$work/blood-cache"
          export HOME="$work/home"
          export BLOOD_DB="$work/blood-db"
          export BLOOD_PKG_CACHE="$work/blood-cache"
          export BLOOD_OFFLINE=1
          unset BLOOD_PKG_OFFICIAL_REPO BLOOD_TOOLCHAIN_REPO
          blood build prophesee_capture.main -o "$work/prophesee-capture"
          runHook postBuild
        '';
        doCheck = true;
        checkPhase = ''
          runHook preCheck
          work="$TMPDIR/prophesee-capture-build"
          export HOME="$work/home"
          export BLOOD_DB="$work/blood-db"
          export BLOOD_PKG_CACHE="$work/blood-cache"
          export BLOOD_OFFLINE=1
          unset BLOOD_PKG_OFFICIAL_REPO BLOOD_TOOLCHAIN_REPO
          blood check
          blood test
          runHook postCheck
        '';
        installPhase = ''
          runHook preInstall
          install -Dm755 "$TMPDIR/prophesee-capture-build/prophesee-capture" "$out/bin/prophesee-capture"
          runHook postInstall
        '';
        meta = {
          description = "Prophesee Capture built with the pinned pure Blood compiler";
          mainProgram = "prophesee-capture";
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
      appkitBridge = pkgs.stdenvNoCC.mkDerivation {
        pname = "prophesee-appkit-bridge";
        inherit version;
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
      bloodPinCheck =
        pkgs.runCommand "prophesee-blood-pin-check"
          {
            nativeBuildInputs = [ pkgs.nushell ];
          }
          ''
            nu --no-config-file ${source}/tools/blood-pin-check.nu
            touch $out
          '';
      delivery = import ./nix/application.nix {
        inherit
          pkgs
          source
          rerunApplication
          appkitBridge
          version
          ;
        bloodApplication = bloodApplication;
      };
    in
    {
      devShells.${system}.default = pkgs.mkShell {
        PROPHESEE_RERUN_CLI = "${rerunApplication}/Rerun.app/Contents/MacOS/Rerun";
        PROPHESEE_RERUN_APP = "${rerunApplication}/Rerun.app";
        packages = [
          pkgs.git
          pkgs.just
          pkgs.nixfmt
          pkgs.nushell
          rerunApplication
          blood
        ];
      };
      packages.${system} = {
        default = delivery.application;
        prophesee-capture = delivery.application;
        prophesee-capture-binary = bloodApplication;
        blood = blood;
        appkit-bridge = appkitBridge;
        application-control = delivery.applicationControl;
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
        bundle = delivery.bundleCheck;
        installer = delivery.installerCheck;
        appkit-bridge = appkitBridge;
        application-control = delivery.applicationControl;
        blood-pin = bloodPinCheck;
        blood-binary = bloodApplication;
      };
    };
}
