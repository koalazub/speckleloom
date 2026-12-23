const root = (path self | path dirname | path dirname)

let pin_path = ($root | path join "tools" "blood-pin.toml")
if not ($pin_path | path exists) {
    print -e "error: tools/blood-pin.toml is missing"
    exit 1
}
let pin = (open --raw $pin_path | from toml)
mut problems = []
let keys = ($pin | columns)
for field in ["version" "url" "archive" "sha256" "commit" "license" "resolved_at"] {
    if not ($field in $keys) {
        $problems = ($problems | append $"tools/blood-pin.toml: missing required field ($field)")
    } else if (($pin | get $field | describe) != "string") {
        $problems = ($problems | append $"tools/blood-pin.toml: ($field) must be a string")
    }
}
let required = ["version" "url" "archive" "sha256" "commit" "license" "resolved_at"]
if ($required | all {|field| $field in $keys }) {
    let version = ($pin.version | into string)
    let url = ($pin.url | into string)
    let archive = ($pin.archive | into string)
    let sha256 = ($pin.sha256 | into string)
    let commit = ($pin.commit | into string)
    if not ($version =~ '^\d+\.\d+\.\d+$') {
        $problems = ($problems | append "tools/blood-pin.toml: version must be a semantic version")
    }
    if not ($url =~ '^https://github\.com/anomalyco/blood/releases/download/v[0-9]+\.[0-9]+\.[0-9]+/') {
        $problems = ($problems | append "tools/blood-pin.toml: url must be a pinned GitHub release archive")
    }
    if not ($archive =~ '^blood-[0-9]+\.[0-9]+\.[0-9]+-macos-arm64\.tar\.gz$') {
        $problems = ($problems | append "tools/blood-pin.toml: archive must name the macOS arm64 tarball")
    }
    if not ($sha256 | str starts-with "sha256-") {
        $problems = ($problems | append "tools/blood-pin.toml: sha256 must be an SRI sha256 hash")
    }
    if not ($commit =~ '^[0-9a-f]{40}$') {
        $problems = ($problems | append "tools/blood-pin.toml: commit must be a 40-character lowercase hex commit")
    }
    if not (($url | str ends-with $archive) or ($url | str ends-with $"/v($version)/($archive)")) {
        $problems = ($problems | append "tools/blood-pin.toml: url and archive disagree")
    }

    let flake_path = ($root | path join "flake.nix")
    if not ($flake_path | path exists) {
        $problems = ($problems | append "flake.nix is missing")
    } else {
        let flake = (open --raw $flake_path)
        let compact = ($flake | str replace --regex '\s+' ' ')
        if not ($flake | str contains "tools/blood-pin.toml") {
            $problems = ($problems | append "flake.nix does not consume tools/blood-pin.toml")
        }
        if not ($compact | str contains "bloodPin = builtins.fromTOML (builtins.readFile ./tools/blood-pin.toml)") {
            $problems = ($problems | append "flake.nix does not load bloodPin from tools/blood-pin.toml")
        }
        for marker in ["bloodPin.version" "bloodPin.url" "bloodPin.sha256" "bloodPin.archive" "/usr/bin/clang"] {
            if not ($flake | str contains $marker) {
                $problems = ($problems | append $"flake.nix is missing pinned Blood reference ($marker)")
            }
        }
    }

    let blood_root = ($root | path join "blood")
    let manifest_path = ($blood_root | path join "package.blood")
    let lock_path = ($blood_root | path join "package.lock")
    if not ($manifest_path | path exists) {
        $problems = ($problems | append "blood/package.blood is missing")
    } else {
        let manifest = (open --raw $manifest_path)
        if not ($manifest | str contains 'name: "prophesee_capture"') {
            $problems = ($problems | append "blood/package.blood does not declare prophesee_capture")
        }
        if not (($manifest | str contains 'name: "ui"') and ($manifest | str contains "allow_ffi: true") and ($manifest | str contains 'blood_ui_live_relayout_cb')) {
            $problems = ($problems | append "blood/package.blood must declare ui with allow_ffi and the live-relayout callback")
        }
    }
    if not ($lock_path | path exists) {
        $problems = ($problems | append "blood/package.lock is missing; run blood pkg lock")
    } else {
        let lock = (open --raw $lock_path)
        if not ($lock | str contains $commit) {
            $problems = ($problems | append $"blood/package.lock does not pin Blood commit ($commit)")
        }
        if not ($lock | str contains "https://github.com/anomalyco/blood.git") {
            $problems = ($problems | append "blood/package.lock does not use the official Blood repository URL")
        }
        if not ($lock | str contains 'name: "ui"') {
            $problems = ($problems | append "blood/package.lock does not pin ui")
        }
    }
}

if ($problems | is-empty) {
    print $"Blood pins agree: ($pin.version) ($pin.commit)"
} else {
    for problem in $problems {
        print -e $"error: ($problem)"
    }
    exit 1
}
