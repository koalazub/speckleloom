const root = (path self | path dirname | path dirname)

def normalize-url [url: string] {
    ($url | str trim | str replace --regex '\.git$' '' | str trim --right --char '/')
}

def is-rune-crate [name: string] {
    $name == "rune" or $name == "rune-ui" or ($name | str starts-with "rune-") or ($name | str starts-with "rune_")
}

def record-keys [value: any] {
    try { $value | columns } catch { [] }
}

def is-record [value: any] {
    (($value | describe) | str starts-with "record")
}

def is-list [value: any] {
    (($value | describe) | str starts-with "list")
}

def is-string [value: any] {
    ($value | describe) == "string"
}

def pin-field [pin: record, key: string] {
    if $key in (record-keys $pin) {
        $pin | get $key
    } else {
        null
    }
}

def dependency-tables [manifest: record, label: string] {
    mut rows = []
    let table_names = ["dependencies", "dev-dependencies", "build-dependencies"]
    for table_name in $table_names {
        let table = ($manifest | get -o $table_name | default {})
        for key in (record-keys $table) {
            $rows = ($rows | append { where: $"($label):($table_name)", key: $key, spec: ($table | get $key) })
        }
    }
    let workspace = ($manifest | get -o workspace | default {})
    let workspace_dependencies = ($workspace | get -o dependencies | default {})
    for key in (record-keys $workspace_dependencies) {
        $rows = ($rows | append { where: $"($label):workspace.dependencies", key: $key, spec: ($workspace_dependencies | get $key) })
    }
    let targets = ($manifest | get -o target | default {})
    for configuration in (record-keys $targets) {
        let target = ($targets | get $configuration)
        for table_name in $table_names {
            let table = ($target | get -o $table_name | default {})
            for key in (record-keys $table) {
                $rows = ($rows | append { where: $"($label):target.($configuration).($table_name)", key: $key, spec: ($table | get $key) })
            }
        }
    }
    let patch = ($manifest | get -o patch | default {})
    for table_name in (record-keys $patch) {
        let table = ($patch | get $table_name)
        for key in (record-keys $table) {
            $rows = ($rows | append { where: $"($label):patch.($table_name)", key: $key, spec: ($table | get $key) })
        }
    }
    $rows
}

let pin_path = ($root | path join "tools" "rune-pin.toml")
if not ($pin_path | path exists) {
    print -e "error: tools/rune-pin.toml is missing"
    exit 1
}
let pin = (open --raw $pin_path | from toml)
let pin_keys = (record-keys $pin)
let expected_url = if (is-string (pin-field $pin "url")) {
    normalize-url (pin-field $pin "url")
} else {
    ""
}
let expected_rev = if (is-string (pin-field $pin "rev")) {
    pin-field $pin "rev"
} else {
    ""
}
let expected_tree = if (is-string (pin-field $pin "tree")) {
    pin-field $pin "tree"
} else {
    ""
}
let expected_version = if (is-string (pin-field $pin "version")) {
    pin-field $pin "version"
} else {
    ""
}
let commit_date = if (is-string (pin-field $pin "commit_date")) {
    pin-field $pin "commit_date"
} else {
    ""
}
let resolved_at = if (is-string (pin-field $pin "resolved_at")) {
    pin-field $pin "resolved_at"
} else {
    ""
}
let pin_license = if (is-string (pin-field $pin "license")) {
    pin-field $pin "license"
} else {
    ""
}
let snapshot_package = if (is-string (pin-field $pin "snapshot_package")) {
    pin-field $pin "snapshot_package"
} else {
    ""
}
let snapshot_version = if (is-string (pin-field $pin "snapshot_version")) {
    pin-field $pin "snapshot_version"
} else {
    ""
}

mut problems = []
let required_string_fields = [
    "url"
    "rev"
    "tree"
    "version"
    "commit_date"
    "resolved_at"
    "license"
    "snapshot_package"
    "snapshot_version"
]
for field in $required_string_fields {
    if not ($field in $pin_keys) {
        $problems = ($problems | append $"tools/rune-pin.toml: missing required field ($field)")
    } else if not (is-string (pin-field $pin $field)) {
        $problems = ($problems | append $"tools/rune-pin.toml: ($field) must be a string")
    }
}
if not ("patches" in $pin_keys) {
    $problems = ($problems | append "tools/rune-pin.toml: missing required field patches")
} else if not (is-list (pin-field $pin "patches")) {
    $problems = ($problems | append "tools/rune-pin.toml: patches must be a list of package names")
} else {
    for entry in (pin-field $pin "patches") {
        if not (is-string $entry) {
            $problems = ($problems | append "tools/rune-pin.toml: patches entries must be strings")
        }
    }
}
let wanted_patches = if ("patches" in $pin_keys) and (is-list (pin-field $pin "patches")) {
    ((pin-field $pin "patches") | where {|entry| is-string $entry })
} else {
    []
}
let hex40 = '^[0-9a-f]{40}$'
let timestamps = '^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$'
let version_pattern = '^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$'
if not ($expected_url =~ '^https://') {
    $problems = ($problems | append "tools/rune-pin.toml: url must be an https URL")
}
if not ($expected_rev =~ $hex40) {
    $problems = ($problems | append "tools/rune-pin.toml: rev must be a 40-character lowercase hex commit")
}
if not ($expected_tree =~ $hex40) {
    $problems = ($problems | append "tools/rune-pin.toml: tree must be a 40-character lowercase hex tree")
}
if not ($expected_version =~ $version_pattern) {
    $problems = ($problems | append "tools/rune-pin.toml: version must be a semantic version")
}
if not ($commit_date =~ $timestamps) {
    $problems = ($problems | append "tools/rune-pin.toml: commit_date must be an ISO-8601 UTC timestamp")
}
if not ($resolved_at =~ $timestamps) {
    $problems = ($problems | append "tools/rune-pin.toml: resolved_at must be an ISO-8601 UTC timestamp")
}
if ($commit_date =~ $timestamps) and ($resolved_at =~ $timestamps) and ($resolved_at < $commit_date) {
    $problems = ($problems | append "tools/rune-pin.toml: resolved_at precedes commit_date")
}
if ($pin_license | str trim | is-empty) {
    $problems = ($problems | append "tools/rune-pin.toml: license must not be empty")
}
if ($snapshot_package | str trim | is-empty) {
    $problems = ($problems | append "tools/rune-pin.toml: snapshot_package must not be empty")
}
if not ($snapshot_version =~ $version_pattern) {
    $problems = ($problems | append "tools/rune-pin.toml: snapshot_version must be a semantic version")
}

let manifest_paths = (
    glob --exclude [
        ($root | path join "target")
        ($root | path join ".beads")
        ($root | path join ".git")
        ($root | path join ".jj")
        ($root | path join ".direnv")
    ] ($root | path join "**" "Cargo.toml")
    | sort
    | uniq
)
if ($manifest_paths | is-empty) {
    $problems = ($problems | append "no Cargo.toml manifests found outside target/.beads")
}
mut manifests = []
for manifest_path in $manifest_paths {
    let relative = ($manifest_path | path relative-to $root)
    let table = (open --raw $manifest_path | from toml)
    $manifests = ($manifests | append { label: $relative, table: $table })
}
for manifest in $manifests {
    let workspace = ($manifest.table | get -o workspace | default {})
    let members = ($workspace | get -o members | default [])
    if (is-list $members) {
        let base = ($root | path join $manifest.label | path dirname)
        for member in $members {
            if not (is-string $member) {
                $problems = ($problems | append $"($manifest.label): workspace member entry must be a string")
            } else {
                let member_path = if $member == "." {
                    ($base | path join "Cargo.toml")
                } else {
                    ($base | path join $member | path join "Cargo.toml")
                }
                let scanned = ($manifest_paths | any {|path| $path == $member_path })
                if not $scanned {
                    $problems = ($problems | append $"($manifest.label): workspace member ($member) Cargo.toml is missing from the scanned manifests")
                }
            }
        }
    }
}

mut rune_lines = []
mut patched = []

for manifest in $manifests {
    for row in (dependency-tables $manifest.table $manifest.label) {
        let keys = (record-keys $row.spec)
        let name = if "package" in $keys {
            ($row.spec.package | into string)
        } else {
            $row.key
        }
        let is_patch = ($row.where | str contains ":patch.")
        let inherited = ("workspace" in $keys) and (is-record $row.spec) and ($row.spec.workspace == true)
        if $inherited {
            continue
        } else if "git" in $keys {
            let url = (normalize-url ($row.spec.git | into string))
            let rev = if "rev" in $keys {
                ($row.spec.rev | into string)
            } else {
                ""
            }
            let rune_crate = (is-rune-crate $name)
            let rune_url = ($url == $expected_url)
            if $rune_crate or $rune_url {
                $rune_lines = ($rune_lines | append { where: $row.where, name: $name, url: $url, rev: $rev })
                if ($rev | is-empty) {
                    $problems = ($problems | append $"($row.where).($row.key): no rev; pin the exact Rune revision")
                }
                if $url != $expected_url {
                    $problems = ($problems | append $"($row.where).($row.key): git URL ($url) differs from ($expected_url)")
                }
                if $rev != $expected_rev {
                    $problems = ($problems | append $"($row.where).($row.key): rev ($rev) differs from ($expected_rev)")
                }
                if $is_patch {
                    $patched = ($patched | append $name)
                }
            }
        } else if (is-rune-crate $name) and (not $is_patch) {
            $problems = ($problems | append $"($row.where).($row.key): Rune dependency must be pinned by git URL and rev")
        } else if (is-rune-crate $name) and $is_patch {
            $problems = ($problems | append $"($row.where).($row.key): Rune patch uses pinned git URL and rev")
        }
    }
}

if ($rune_lines | is-empty) {
    $problems = ($problems | append "no Rune git dependency found in workspace manifests")
}

for name in ($wanted_patches | sort) {
    if not ($name in $patched) {
        $problems = ($problems | append $"patch.crates-io.($name): missing; pinned Rune patches it")
    }
}
for name in ($patched | uniq | sort) {
    if not ($name in $wanted_patches) {
        $problems = ($problems | append $"patch.crates-io.($name): Rune no longer patches it at this rev; remove it")
    }
}

mut rune_sources = []
let lock_path = ($root | path join "Cargo.lock")
if not ($lock_path | path exists) {
    $problems = ($problems | append "Cargo.lock is missing")
} else {
    let lock = (open --raw $lock_path | from toml)
    let packages = ($lock | get -o package | default [])
    for package in $packages {
        let name = ($package | get -o name | default "")
        let version = ($package | get -o version | default "")
        let source = ($package | get -o source | default "")
        let rune_crate = (is-rune-crate $name)
        if ($source | str starts-with "git+") {
            let without_prefix = ($source | str replace --regex '^git\+' '')
            let hash_parts = ($without_prefix | split row "#")
            let before_hash = ($hash_parts | first)
            let commit = if (($hash_parts | length) > 1) { ($hash_parts | last) } else { "" }
            let query_parts = ($before_hash | split row "?")
            let url = (normalize-url ($query_parts | first))
            let query = if (($query_parts | length) > 1) { ($query_parts | skip 1 | str join "?") } else { "" }
            if $url == $expected_url {
                $rune_sources = ($rune_sources | append { name: $name, version: $version, commit: $commit, query: $query })
                if $query != $"rev=($expected_rev)" {
                    $problems = ($problems | append $"Cargo.lock: ($name) source query '($query)' does not pin rev=($expected_rev)")
                }
                if $commit != $expected_rev {
                    $problems = ($problems | append $"Cargo.lock: ($name) resolves to ($commit), not ($expected_rev)")
                }
            } else {
                $problems = ($problems | append $"Cargo.lock: ($name) resolves from non-Rune git source ($url)")
            }
        } else if $rune_crate and ($source | is-not-empty) {
            $problems = ($problems | append $"Cargo.lock: ($name) resolves from ($source), not the pinned Rune git source")
        }
    }
    if ($rune_sources | is-empty) {
        $problems = ($problems | append "Cargo.lock: no package from the Rune git URL; refresh the lockfile")
    } else {
        let commits = ($rune_sources | get commit | uniq)
        if ($commits | length) > 1 {
            $problems = ($problems | append $"Cargo.lock: Rune crates resolve to multiple commits: ($commits | str join ', ')")
        }
        let primary = ($rune_sources | where name == "rune")
        if ($primary | is-empty) {
            $problems = ($problems | append "Cargo.lock: rune package is missing from the Rune git source")
        } else {
            let version = ($primary | first | get version)
            if $version != $expected_version {
                $problems = ($problems | append $"Cargo.lock: rune version ($version) differs from pinned ($expected_version)")
            }
            if ($snapshot_package | is-not-empty) and $snapshot_package != "rune" {
                $problems = ($problems | append $"tools/rune-pin.toml: snapshot_package ($snapshot_package) differs from Rune package (rune)")
            }
            if ($snapshot_version | is-not-empty) and $snapshot_version != $version {
                $problems = ($problems | append $"tools/rune-pin.toml: snapshot_version ($snapshot_version) differs from Rune package version ($version)")
            }
        }
    }
    if ($snapshot_version | is-not-empty) and ($snapshot_version != $expected_version) {
        if not ($problems | any {|problem| $problem | str contains "snapshot_version" }) {
            $problems = ($problems | append $"tools/rune-pin.toml: snapshot_version ($snapshot_version) differs from pinned version ($expected_version)")
        }
    }
    if ($snapshot_package | is-not-empty) and ($snapshot_package != "rune") {
        if not ($problems | any {|problem| $problem | str contains "snapshot_package" }) {
            $problems = ($problems | append $"tools/rune-pin.toml: snapshot_package ($snapshot_package) differs from Rune package (rune)")
        }
    }
    let patch_table = ($lock | get -o patch | default {})
    let unused = ($patch_table | get -o unused | default [])
    for entry in $unused {
        let name = ($entry | get -o name | default "<unknown>")
        $problems = ($problems | append $"Cargo.lock: unused patch entry for ($name)")
    }
}

let flake_path = ($root | path join "flake.nix")
if not ($flake_path | path exists) {
    $problems = ($problems | append "flake.nix is missing")
} else {
    let flake = (open --raw $flake_path)
    let compact = ($flake | str replace --regex '\s+' ' ')
    if not ($flake | str contains "tools/rune-pin.toml") {
        $problems = ($problems | append "flake.nix does not consume tools/rune-pin.toml")
    }
    if not ($compact | str contains "runePin = builtins.fromTOML (builtins.readFile ./tools/rune-pin.toml)") {
        $problems = ($problems | append "flake.nix does not load runePin from tools/rune-pin.toml")
    }
    if not ($flake | str contains '${runePin.url}') {
        $problems = ($problems | append "flake.nix does not interpolate runePin.url")
    }
    if not ($flake | str contains '${runePin.rev}') {
        $problems = ($problems | append "flake.nix does not interpolate runePin.rev")
    }
    if not ($compact | str contains 'runeSourcePrefix = "git+${runePin.url}?rev=${runePin.rev}#${runePin.rev}"') {
        $problems = ($problems | append "flake.nix does not derive runeSourcePrefix from runePin.url and runePin.rev")
    }
    if $compact =~ 'allowBuiltinFetchGit\s*=\s*true' {
        $problems = ($problems | append "flake.nix must not set allowBuiltinFetchGit = true; pin git dependencies with outputHashes")
    }
    let has_output_hashes = (($compact =~ 'outputHashes\s*=') or ($compact =~ 'rune(?:Output)?Hashes\s*='))
    if not $has_output_hashes {
        $problems = ($problems | append "flake.nix must pass outputHashes (or a Rune hash mapping) to importCargoLock for offline builds")
    } else if not ($rune_sources | is-empty) {
        if ($compact =~ 'lib\.fake(?:Hash|Sha256)') {
            $problems = ($problems | append "flake.nix must not use lib.fakeHash/lib.fakeSha256; provide actual outputHashes")
        }
        let candidates = ($rune_sources | each {|source| $"($source.name)-($source.version)" } | uniq)
        let has_rune_hash_key = ($candidates | any {|candidate|
            let key = ('"' + $candidate + '" = ')
            ($compact | str contains $key)
        })
        if not $has_rune_hash_key {
            let example = ($candidates | first)
            $problems = ($problems | append $"flake.nix outputHashes has no entry for a pinned Rune package, for example ($example)")
        }
        let has_empty_rune_hash = ($candidates | any {|candidate|
            let empty = ('"' + $candidate + '" = ""')
            ($compact | str contains $empty)
        })
        if $has_empty_rune_hash {
            $problems = ($problems | append "flake.nix outputHashes has an empty hash for a pinned Rune package")
        }
    }
    if not ($compact =~ 'RUNE_REQUIRE_PRECOMPILED_SHADERS\s*=\s*"?1"?') {
        $problems = ($problems | append "flake.nix does not set RUNE_REQUIRE_PRECOMPILED_SHADERS=1 for the Rust build")
    }
}

if ($problems | is-empty) {
    print $"Rune pins agree: ($expected_rev)"
} else {
    for problem in $problems {
        print -e $"error: ($problem)"
    }
    exit 1
}
