def fail [message: string] {
    error make { msg: $message }
}

def require [condition: bool, message: string] {
    if not $condition {
        fail $message
    }
}

def entry-type [path: path] {
    ^/usr/bin/stat -f '%HT' $path | str trim
}

def is-file [path: path] {
    (entry-type $path) == "Regular File"
}

def is-dir [path: path] {
    (entry-type $path) == "Directory"
}

def is-symlink [path: path] {
    (entry-type $path) == "Symbolic Link"
}

def is-executable [path: path] {
    ^/usr/bin/stat -f '%Sp' $path | str trim | str contains 'x'
}

def plist-valid [plist: path] {
    (^/usr/bin/plutil -lint $plist | complete).exit_code == 0
}

def plist-value [plist: path, key: string] {
    let result = (^/usr/bin/plutil -extract $key raw $plist | complete)
    require ($result.exit_code == 0) $"Cannot read ($key) from ($plist)"
    $result.stdout | str trim
}

def codesign-valid [application: path] {
    (^/usr/bin/codesign --verify --deep --strict $application | complete).exit_code == 0
}

def is-macho [binary: path] {
    (^/usr/bin/otool -l $binary | complete).exit_code == 0
}

def has-lc-uuid [binary: path] {
    ^/usr/bin/otool -l $binary | lines | any {|line| $line | str contains 'LC_UUID' }
}

def rpaths [binary: path] {
    ^/usr/bin/otool -l $binary
    | lines
    | each {|line| $line | parse --regex '^\s*path (?P<rpath>\S+)' }
    | flatten
    | where {|entry| ($entry | columns | length) > 0 }
    | each {|entry| $entry.rpath }
}

def install-name [binary: path] {
    ^/usr/bin/otool -D $binary | lines | get -o 1 | default ""
}

def main [...args: string] {
    mut application = ""
    mut identifier = ""
    mut version = ""
    mut bundle_executable = ""
    mut icon = ""
    mut rerun_bundle = ""
    mut rerun_executable = ""
    mut bridge_library = ""
    mut bridge_install_name = ""
    mut executables: list<string> = []
    mut resources: list<string> = []
    mut index = 0

    while $index < ($args | length) {
        let flag = ($args | get $index)
        if ($index + 1) >= ($args | length) {
            fail $"Missing value for ($flag)"
        }
        let value = ($args | get ($index + 1))
        match $flag {
            "--application" => { $application = $value }
            "--identifier" => { $identifier = $value }
            "--version" => { $version = $value }
            "--bundle-executable" => { $bundle_executable = $value }
            "--icon" => { $icon = $value }
            "--rerun-bundle" => { $rerun_bundle = $value }
            "--rerun-executable" => { $rerun_executable = $value }
            "--bridge-library" => { $bridge_library = $value }
            "--bridge-install-name" => { $bridge_install_name = $value }
            "--executable" => { $executables = ($executables | append $value) }
            "--resource" => { $resources = ($resources | append $value) }
            _ => { fail $"Unknown argument: ($flag)" }
        }
        $index = $index + 2
    }

    require ($application | is-not-empty) "Missing --application"
    require ($identifier | is-not-empty) "Missing --identifier"
    require ($version | is-not-empty) "Missing --version"
    require ($bundle_executable | is-not-empty) "Missing --bundle-executable"
    require ($icon | is-not-empty) "Missing --icon"
    require ($rerun_bundle | is-not-empty) "Missing --rerun-bundle"
    require ($rerun_executable | is-not-empty) "Missing --rerun-executable"
    require ($bridge_library | is-not-empty) "Missing --bridge-library"
    require ($bridge_install_name | is-not-empty) "Missing --bridge-install-name"
    require (not ($executables | is-empty)) "Missing --executable"
    require (not ($resources | is-empty)) "Missing --resource"
    require ($application | str starts-with "/") $"--application must be an absolute path: ($application)"
    require (not ($application | str contains "/result/")) $"Verify the Nix application output, not a source-root result path: ($application)"
    require ($bridge_install_name | str starts-with "@rpath/") $"Bridge install name is not relocatable: ($bridge_install_name)"

    let info_plist = ($application | path join "Contents" "Info.plist")
    let rerun_root = ($application | path join $rerun_bundle)
    let bridge_path = ($application | path join $bridge_library)
    let main_executable = ($application | path join "Contents" "MacOS" $bundle_executable)
    let manifest_path = ($application | path join "Contents" "Resources" "build.json")

    require (is-dir $application) $"Application bundle not found: ($application)"
    require (not (is-symlink $application)) $"Application bundle is a symlink: ($application)"
    require (is-file $info_plist) $"Application Info.plist not found: ($info_plist)"
    require (plist-valid $info_plist) $"Application Info.plist is malformed: ($info_plist)"
    require ((plist-value $info_plist "CFBundleIdentifier") == $identifier) $"Application CFBundleIdentifier does not match ($identifier)"
    require ((plist-value $info_plist "CFBundleShortVersionString") == $version) $"Application CFBundleShortVersionString does not match ($version)"
    require ((plist-value $info_plist "CFBundleVersion") == $version) $"Application CFBundleVersion does not match ($version)"
    require ((plist-value $info_plist "CFBundleExecutable") == $bundle_executable) $"Application CFBundleExecutable does not match ($bundle_executable)"
    require ((plist-value $info_plist "CFBundleIconFile") == $icon) $"Application CFBundleIconFile does not match ($icon)"
    require (codesign-valid $application) "Application signature verification failed"

    for legacy in ["capture_native" "capture_replay" "prophesee-events" "rerun-importer-prophesee"] {
        let legacy_path = ($application | path join "Contents" "MacOS" $legacy)
        require (not ($legacy_path | path exists)) $"Legacy bundled executable present: ($legacy)"
    }

    for executable in $executables {
        let path = ($application | path join "Contents" "MacOS" $executable)
        require (is-file $path) $"Missing bundled executable: ($executable)"
        require (is-executable $path) $"Bundled executable is not executable: ($executable)"
        require (not (is-symlink $path)) $"Bundled executable is a symlink: ($executable)"
        require (is-macho $path) $"Bundled executable is not a Mach-O binary: ($executable)"
        require (has-lc-uuid $path) $"Bundled executable has no LC_UUID: ($executable)"
        for rpath in (rpaths $path) {
            require (($rpath | str starts-with "@executable_path/") or ($rpath | str starts-with "@loader_path/")) $"Bundled executable has a non-relocatable rpath: ($executable): ($rpath)"
        }
    }

    require (is-file $bridge_path) $"Missing bridge library: ($bridge_library)"
    require (not (is-symlink $bridge_path)) $"Bridge library is a symlink: ($bridge_library)"
    require (is-macho $bridge_path) $"Bridge library is not a Mach-O binary: ($bridge_library)"
    require ((install-name $bridge_path) == $bridge_install_name) $"Bridge install name does not match ($bridge_install_name)"

    require (is-dir $rerun_root) $"Missing Rerun bundle: ($rerun_bundle)"
    require (not (is-symlink $rerun_root)) $"Rerun bundle is a symlink: ($rerun_bundle)"
    let rerun_plist = ($rerun_root | path join "Contents" "Info.plist")
    require (is-file $rerun_plist) "Rerun Info.plist not found"
    require (plist-valid $rerun_plist) "Rerun Info.plist is malformed"
    require ((plist-value $rerun_plist "CFBundleExecutable") == $rerun_executable) $"Rerun CFBundleExecutable does not match ($rerun_executable)"
    let rerun_path = ($rerun_root | path join "Contents" "MacOS" $rerun_executable)
    require (is-file $rerun_path) $"Missing Rerun executable: ($rerun_executable)"
    require (is-executable $rerun_path) $"Rerun executable is not executable: ($rerun_executable)"
    require (not (is-symlink $rerun_path)) $"Rerun executable is a symlink: ($rerun_executable)"
    require (is-macho $rerun_path) "Rerun executable is not a Mach-O binary"
    require (has-lc-uuid $rerun_path) "Rerun executable has no LC_UUID"

    for resource in $resources {
        let path = ($application | path join $resource)
        require (is-file $path) $"Missing required resource: ($resource)"
        require (not (is-symlink $path)) $"Required resource is a symlink: ($resource)"
    }

    require (is-file ($application | path join "Contents" "Resources" "neuromorphic_drivers.LICENSE")) "Missing neuromorphic_drivers.LICENSE"
    require (is-file ($application | path join "Contents" "Resources" "THIRD_PARTY_NOTICES.md")) "Missing THIRD_PARTY_NOTICES.md"
    require (is-file ($application | path join "Contents" "Resources" $"($icon).icns")) $"Missing icon resource: ($icon).icns"

    require (is-file $manifest_path) "Missing build.json manifest"
    let manifest = (open --raw $manifest_path | from json)
    require (($manifest | get -o format) == "nix-managed-application-v1") "Manifest format is not nix-managed-application-v1"
    require (($manifest | get -o runtime) == "blood") "Manifest runtime is not blood"
    require (($manifest | get -o version) == $version) "Manifest version does not match"
    require (($manifest | get -o executable) == $bundle_executable) "Manifest executable does not match"
    require (($manifest | get -o bundleIdentifier) == $identifier) "Manifest bundleIdentifier does not match"

    require (codesign-valid $application) "Application signature verification failed after inspection"
}
