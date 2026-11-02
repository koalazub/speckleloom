{
  pkgs,
  appleSdk,
  source,
  binaries,
  pythonEnvironment,
  rerunApplication,
  version,
}:
let
  lib = pkgs.lib;
  applicationName = "Prophesee Capture";
  bundleName = "${applicationName}.app";
  bundleIdentifier = "me.cokoala.prophesee-capture";
  executableNames = [
    "prophesee-gpui"
    "capture_native"
    "prophesee-events"
    "rerun-importer-prophesee"
  ];
  pythonSources = builtins.filter (
    path:
    lib.hasSuffix ".py" (toString path)
    && !(lib.hasPrefix "test_" (builtins.baseNameOf path))
    && !(lib.hasInfix "/__pycache__/" (toString path))
  ) (lib.filesystem.listFilesRecursive (source + "/src"));
  info = pkgs.writeText "prophesee-capture-Info.plist" (
    builtins.replaceStrings [ "@version@" ] [ version ] (builtins.readFile ./Info.plist)
  );
  manifest = pkgs.writeText "prophesee-capture-build.json" (
    builtins.toJSON {
      inherit version;
      format = "nix-managed-application-v1";
      source = toString source;
      binaries = toString binaries;
      pythonRuntime = toString pythonEnvironment;
      rerunViewer = rerunApplication;
      inherit bundleIdentifier;
    }
  );
  applicationControl = pkgs.stdenv.mkDerivation {
    pname = "prophesee-application-control";
    inherit version;
    src = source;
    nativeBuildInputs = [
      pkgs.swift
      pkgs.swiftpm
      pkgs.just
      pkgs.nushell
    ];
    buildInputs = [ appleSdk ];
    buildPhase = ''
      runHook preBuild
      just swift-build
      runHook postBuild
    '';
    doCheck = true;
    checkPhase = ''
      runHook preCheck
      just swift-test
      runHook postCheck
    '';
    installPhase = ''
      runHook preInstall
      install -Dm555 tools/application-control/.build/release/application-control "$out/bin/application-control"
      runHook postInstall
    '';
  };
  application =
    pkgs.runCommand "prophesee-capture-${version}"
      {
        nativeBuildInputs = [ pkgs.makeBinaryWrapper ];
        buildInputs = [ appleSdk ];
      }
      ''
        app="$out/Applications/${bundleName}"
        macos="$app/Contents/MacOS"
        resources="$app/Contents/Resources"
        mkdir -p "$macos" "$resources"
        ${lib.concatMapStringsSep "\n" (name: ''
          cp "${binaries}/bin/${name}" "$macos/${name}"
          /usr/bin/codesign --force --sign - --timestamp=none "$macos/${name}"
        '') executableNames}
        ${lib.concatMapStringsSep "\n" (path: ''
          install -Dm444 ${lib.escapeShellArg (toString path)} "$resources/${lib.removePrefix "${source}/src/" (toString path)}"
        '') pythonSources}
        makeBinaryWrapper "${pythonEnvironment}/bin/python" "$resources/python/bin/python3"
        /usr/bin/codesign --force --sign - --timestamp=none "$resources/python/bin/python3"
        cp "${source}/requirements-capture.txt" "$resources/requirements-capture.txt"
        cp "${source}/neuromorphic_drivers.LICENSE" "$resources/neuromorphic_drivers.LICENSE"
        cp "${source}/protocol/capture.fbs" "$resources/capture.fbs"
        cp "${source}/README.md" "$resources/README.md"
        cp "${manifest}" "$resources/build.json"
        cp "${info}" "$app/Contents/Info.plist"
        /usr/bin/codesign --force --sign - --timestamp=none "$app"
        /usr/bin/codesign --verify --deep --strict "$app"
      '';
  installer = pkgs.writeTextFile {
    name = "prophesee-capture-install";
    destination = "/bin/prophesee-capture-install";
    executable = true;
    text = ''
      #!${pkgs.nushell}/bin/nu --no-config-file

      def checked [label: string, operation: closure] {
        let result = (do $operation | complete)
        if $result.exit_code != 0 {
          error make {msg: $"($label) failed with exit ($result.exit_code): ($result.stderr)($result.stdout)"}
        }
        $result.stdout | str trim
      }

      def require-stopped [] {
        let commands = (checked "Read running applications" { /bin/ps -axo command= })
        let running = ($commands | lines | where {|command|
          $command =~ '^/Applications/Prophesee Capture[.]app/Contents/MacOS/prophesee-gpui( |$)'
        })
        if ($running | length) > 0 {
          error make {msg: "Quit Prophesee Capture before installing. Recording processes will not be terminated."}
        }
      }


      let artifact = '${application}'
      let source = $"($artifact)/Applications/${bundleName}"
      let destination = '/Applications/${bundleName}'
      checked "Verify Nix bundle signature" { /usr/bin/codesign --verify --deep --strict $source }
      if ($destination | path exists --no-symlink) {
        checked "Verify previous bundle signature" { /usr/bin/codesign --verify --deep --strict $destination }
        checked "Request normal application quit" { ${applicationControl}/bin/application-control quit $destination }
      }
      require-stopped
      let staging = (mktemp --directory --tmpdir-path /Applications '.prophesee-install.XXXXXXXX')
      let staged = $"($staging)/${bundleName}"
      let backup = $"($staging)/previous.app"
      try {
        checked "Stage Nix application" { /usr/bin/ditto $source $staged }
        checked "Prepare staged bundle for relocation" { ${pkgs.coreutils}/bin/chmod u+w $staged }
        checked "Verify staged bundle signature" { /usr/bin/codesign --verify --deep --strict $staged }
        checked "Compare staged application with Nix artifact" { /usr/bin/diff -qr $source $staged }
        require-stopped
        if ($destination | path exists --no-symlink) {
          checked "Preserve previous application" { /bin/mv $destination $backup }
        }
        try {
          checked "Install staged application" { /bin/mv $staged $destination }
          checked "Verify installed bundle signature" { /usr/bin/codesign --verify --deep --strict $destination }
          checked "Compare installed application with Nix artifact" { /usr/bin/diff -qr $source $destination }
        } catch {|failure|
          if ($destination | path exists --no-symlink) {
            checked "Prepare rejected copy for cleanup" { ${pkgs.coreutils}/bin/chmod -R u+w $destination }
            rm --recursive --force --permanent $destination
          }
          if ($backup | path exists --no-symlink) {
            checked "Restore previous application" { /bin/mv $backup $destination }
          }
          error make $failure
        }
      } catch {|failure|
        if ($backup | path exists --no-symlink) {
          error make {msg: $"($failure.msg) Previous application preserved at ($backup)."}
        }
        if ($staging | path exists) {
          checked "Prepare staging cleanup" { ${pkgs.coreutils}/bin/chmod -R u+w $staging }
          rm --recursive --force --permanent $staging
        }
        error make $failure
      }
      let root = $"($env.HOME)/.local/state/prophesee-capture"
      mkdir $root
      checked $"Retain the installed Nix closure; previous bundle remains in ($staging) on failure" {
        ${pkgs.nix}/bin/nix build --out-link $"($root)/package" $artifact
      }
      checked "Prepare completed staging cleanup" { ${pkgs.coreutils}/bin/chmod -R u+w $staging }
      rm --recursive --force --permanent $staging
      checked "Register installed application" {
        /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f $destination
      }
      checked "Import installed application metadata" { /usr/bin/mdimport -i $destination }
      let lookup = (checked "Resolve installed bundle" {
        ${applicationControl}/bin/application-control lookup '${bundleIdentifier}'
      })
      if $lookup != $destination {
        error make {msg: $"Installed bytes are verified, but macOS resolves this bundle to ($lookup), not ($destination)."}
      }
      let spotlight = (checked "Read Spotlight application discovery" {
        /usr/bin/mdfind -onlyin /Applications 'kMDItemCFBundleIdentifier == "${bundleIdentifier}"'
      })
      {
        installed: $destination
        nix_artifact: $artifact
        dependency_root: $"($root)/package"
        launch_services: $lookup
        spotlight_matches: ($spotlight | lines)
      } | to json
    '';
  };
  bundleCheck = pkgs.runCommand "prophesee-capture-bundle-check" { } ''
    app="${application}/Applications/${bundleName}"
    /usr/bin/codesign --verify --deep --strict "$app"
    ${lib.concatMapStringsSep "\n" (name: ''
      test -x "$app/Contents/MacOS/${name}"
    '') executableNames}
    test -e "$app/Contents/Resources/python/bin/python3"
    test -e "$app/Contents/Resources/build.json"
    test -x "${rerunApplication}/Contents/MacOS/Rerun"
    "$app/Contents/Resources/python/bin/python3" -I -B -c 'import sys; from pathlib import Path; assert Path(sys.prefix) == Path(sys.argv[2]); sys.path.insert(0, sys.argv[1]); import capture_protocol, capture_replay, numpy, mcap, rerun, neuromorphic_drivers' "$app/Contents/Resources" "${pythonEnvironment}"
    /usr/bin/codesign --verify --deep --strict "$app"
    touch "$out"
  '';
  installerCheck = pkgs.runCommand "prophesee-capture-installer-check" { } ''
    ${pkgs.nushell}/bin/nu --no-config-file -c '
      let result = (do { ${pkgs.nushell}/bin/nu --ide-check 100 "${installer}/bin/prophesee-capture-install" } | complete)
      if $result.exit_code != 0 { error make {msg: $result.stderr} }
      let errors = ($result.stdout | lines | each { from json } | where type == "diagnostic" | where severity == "Error")
      if ($errors | length) > 0 { error make {msg: ($errors | to json)} }
    '
    touch "$out"
  '';
in
{
  inherit
    application
    applicationControl
    installer
    bundleCheck
    installerCheck
    ;
}
