{
  pkgs,
  source,
  binaries,
  rerunApplication,
  appkitBridge,
  version,
}:
let
  lib = pkgs.lib;

  applicationName = "Prophesee Capture";
  bundleIdentifier = "me.cokoala.prophesee-capture";
  bundleName = "${applicationName}.app";
  applicationRoot = "Applications/${bundleName}";

  info = pkgs.replaceVarsWith {
    src = ./Info.plist;
    name = "prophesee-capture-Info.plist";
    replacements = {
      inherit version;
    };
    nativeBuildInputs = [ pkgs.gnugrep ];
  };

  manifest = pkgs.writeText "prophesee-capture-build.json" (
    builtins.toJSON {
      inherit version;
      format = "nix-managed-application-v1";
      source = toString source;
      binaries = toString binaries;
      rerunViewer = "Contents/Resources/Rerun.app";
      inherit bundleIdentifier;
    }
  );

  bundle = {
    name = applicationName;
    identifier = bundleIdentifier;
    version = version;
    executable = "prophesee-capture";
    executables = [
      "prophesee-capture"
      "capture_native"
      "capture_replay"
      "prophesee-events"
      "rerun-importer-prophesee"
    ];
    icon = "AppIcon";
    rerun = {
      bundle = "Rerun.app";
      executable = "Rerun";
    };
    library = {
      file = "libPropheseeAppKitBridge.dylib";
      installName = "@rpath/libPropheseeAppKitBridge.dylib";
    };
    resources = {
      "AppIcon.icns" = source + "/nix/AppIcon.icns";
      "THIRD_PARTY_NOTICES.md" = source + "/THIRD_PARTY_NOTICES.md";
      "build.json" = manifest;
      "neuromorphic_drivers.LICENSE" = source + "/neuromorphic_drivers.LICENSE";
    };
  };

  rerunBundlePath = "Contents/Resources/${bundle.rerun.bundle}";
  bridgeLibraryPath = "Contents/Frameworks/${bundle.library.file}";
  resourcePath = name: "Contents/Resources/${name}";

  checkArguments = [
    "--identifier"
    bundle.identifier
    "--version"
    bundle.version
    "--bundle-executable"
    bundle.executable
    "--icon"
    bundle.icon
    "--rerun-bundle"
    rerunBundlePath
    "--rerun-executable"
    bundle.rerun.executable
    "--bridge-library"
    bridgeLibraryPath
    "--bridge-install-name"
    bundle.library.installName
  ]
  ++ lib.concatMap (name: [
    "--executable"
    name
  ]) bundle.executables
  ++ lib.concatMap (name: [
    "--resource"
    (resourcePath name)
  ]) (builtins.attrNames bundle.resources);

  runBundleCheck =
    applicationArgument:
    "nu ${./check-bundle.nu} -- --application ${applicationArgument} ${lib.escapeShellArgs checkArguments}";

  applicationControl = pkgs.stdenv.mkDerivation {
    pname = "prophesee-application-control";
    inherit version;
    src = source;
    nativeBuildInputs = [
      pkgs.just
      pkgs.nushell
    ];
    buildPhase = ''
      runHook preBuild
      test -x /usr/bin/xcrun
      nu ./tools/system-exec.nu -- /usr/bin/xcrun swift --version
      just swift-application-control-build
      runHook postBuild
    '';
    doCheck = true;
    checkPhase = ''
      runHook preCheck
      just swift-application-control-test
      runHook postCheck
    '';
    installPhase = ''
      runHook preInstall
      install -Dm555 tools/application-control/.build/release/application-control "$out/bin/application-control"
      runHook postInstall
    '';
  };

  application = pkgs.stdenv.mkDerivation {
    pname = "prophesee-capture";
    inherit version;

    dontUnpack = true;
    dontConfigure = true;
    dontBuild = true;
    dontStrip = true;
    dontPatchShebangs = true;

    nativeBuildInputs = [ pkgs.nushell ];

    installPhase = ''
      runHook preInstall
      app="$out/${applicationRoot}"
      install -d "$app/Contents/MacOS" "$app/Contents/Frameworks" "$app/Contents/Resources"
      ${lib.concatMapStringsSep "\n" (name: ''
        install -m755 ${lib.escapeShellArg "${binaries}/bin/${name}"} "$app/Contents/MacOS/${name}"
        for rpath in $(/usr/bin/otool -l "$app/Contents/MacOS/${name}" | /usr/bin/sed -n 's/^ *path \([^ ]*\).*/\1/p'); do
          case "$rpath" in
            @executable_path/*|@loader_path/*) ;;
            *) /usr/bin/install_name_tool -delete_rpath "$rpath" "$app/Contents/MacOS/${name}" ;;
          esac
        done
      '') bundle.executables}
      install -m755 ${lib.escapeShellArg "${appkitBridge}/lib/${bundle.library.file}"} "$app/${bridgeLibraryPath}"
      cp -R ${lib.escapeShellArg "${rerunApplication}/Rerun.app"} "$app/${rerunBundlePath}"
      chmod -R u+w "$app/${rerunBundlePath}"
      install -m444 ${lib.escapeShellArg (toString info)} "$app/Contents/Info.plist"
      ${lib.concatMapStringsSep "\n" (name: ''
        install -m444 ${lib.escapeShellArg (toString bundle.resources.${name})} "$app/${resourcePath name}"
      '') (builtins.attrNames bundle.resources)}
      runHook postInstall
    '';

    postFixup = ''
      ${lib.concatMapStringsSep "\n" (name: ''
        /usr/bin/codesign --force --sign - --timestamp=none "$out/${applicationRoot}/Contents/MacOS/${name}"
      '') bundle.executables}
      /usr/bin/codesign --force --sign - --timestamp=none "$out/${applicationRoot}/${bridgeLibraryPath}"
      /usr/bin/codesign --force --sign - --timestamp=none --deep "$out/${applicationRoot}/${rerunBundlePath}"
      /usr/bin/codesign --force --sign - --timestamp=none "$out/${applicationRoot}"
      ${runBundleCheck "\"$out/${applicationRoot}\""}
    '';
  };

  installer = pkgs.replaceVarsWith {
    src = ./install.nu;
    name = "prophesee-capture-install";
    dir = "bin";
    isExecutable = true;
    nativeBuildInputs = [ pkgs.gnugrep ];
    replacements = {
      nushell = "${pkgs.nushell}";
      coreutils = "${pkgs.coreutils}";
      nix = "${pkgs.nix}";
      artifact = "${application}";
      control = "${applicationControl}";
      installedProcesses = "${source}/tools/installed_processes.nu";
      inherit bundleName bundleIdentifier;
    };
  };

  bundleCheck =
    pkgs.runCommand "prophesee-capture-bundle-check"
      {
        nativeBuildInputs = [ pkgs.nushell ];
      }
      ''
        ${runBundleCheck "\"${application}/${applicationRoot}\""}
        touch "$out"
      '';

  installerCheck =
    pkgs.runCommand "prophesee-capture-installer-check"
      {
        nativeBuildInputs = [ pkgs.nushell ];
      }
      ''
        nu --no-config-file -c '
          let result = (do { nu --ide-check 100 "${installer}/bin/prophesee-capture-install" } | complete)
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
  applicationExecutable = "${application}/${applicationRoot}/Contents/MacOS/${bundle.executable}";
}
