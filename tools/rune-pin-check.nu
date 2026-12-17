const root = (path self | path dirname | path dirname)

def normalize-url [url: string] {
    ($url | str trim | str replace --regex '\.git$' '' | str trim --right --char '/')
}

def is-rune-crate [name: string] {
    $name == "rune" or $name == "rune-ui" or ($name | str starts-with "rune-") or ($name | str starts-with "rune_")
}

def dependency-tables [manifest: record, label: string] {
    mut rows = []
    let table_names = ["dependencies", "dev-dependencies", "build-dependencies"]
    for table_name in $table_names {
        let table = ($manifest | get -o $table_name | default {})
        for key in ($table | columns) {
            $rows = ($rows | append { where: $"($label):($table_name)", key: $key, spec: ($table | get $key) })
        }
    }
    let workspace = ($manifest | get -o workspace | default {})
    let workspace_dependencies = ($workspace | get -o dependencies | default {})
    for key in ($workspace_dependencies | columns) {
        $rows = ($rows | append { where: "workspace.dependencies", key: $key, spec: ($workspace_dependencies | get $key) })
    }
    let targets = ($manifest | get -o target | default {})
    for configuration in ($targets | columns) {
        let target = ($targets | get $configuration)
        for table_name in $table_names {
            let table = ($target | get -o $table_name | default {})
            for key in ($table | columns) {
                $rows = ($rows | append { where: $"target.($configuration).($table_name)", key: $key, spec: ($table | get $key) })
            }
        }
    }
    let patch = ($manifest | get -o patch | default {})
    for table_name in ($patch | columns) {
        let table = ($patch | get $table_name)
        for key in ($table | columns) {
            $rows = ($rows | append { where: $"patch.($table_name)", key: $key, spec: ($table | get $key) })
        }
    }
    $rows
}

def record-keys [value: any] {
    try { $value | columns } catch { [] }
}

let pin = (open --raw ($root | path join "tools" "rune-pin.toml") | from toml)
let expected_url = (normalize-url $pin.url)
let expected_rev = ($pin.rev | into string)
let expected_version = ($pin.version | into string)
let wanted_patches = ($pin.patches | default [])

mut problems = []
mut rune_lines = []
mut patched = []

let manifest_path = ($root | path join "Cargo.toml")
let root_manifest = (open --raw $manifest_path | from toml)
mut manifests = [{ label: "Cargo.toml", table: $root_manifest }]
let members = (($root_manifest | get -o workspace | default {}) | get -o members | default [])
for member in $members {
    if $member == "." {
        continue
    }
    let member_path = ($root | path join $member | path join "Cargo.toml")
    if ($member_path | path exists) {
        let relative = ($member_path | path relative-to $root)
        $manifests = ($manifests | append { label: $relative, table: (open --raw $member_path | from toml) })
    }
}

for manifest in $manifests {
    for row in (dependency-tables $manifest.table $manifest.label) {
        let keys = (record-keys $row.spec)
        let name = if ("package" in $keys) { $row.spec.package } else { $row.key }
        let is_patch = ($row.where | str starts-with "patch.")
        let inherited = ("workspace" in $keys) and ($row.spec.workspace == true)
        if $inherited {
            continue
        } else if ("git" in $keys) {
            let url = (normalize-url $row.spec.git)
            let rev = ($row.spec | get -o rev | default "")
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

let flake_path = ($root | path join "flake.nix")
if ($flake_path | path exists) {
    let flake = (open --raw $flake_path)
    if not ($flake | str contains "tools/rune-pin.toml") {
        $problems = ($problems | append "flake.nix does not consume tools/rune-pin.toml")
    }
}

let lock_path = ($root | path join "Cargo.lock")
if not ($lock_path | path exists) {
    $problems = ($problems | append "Cargo.lock is missing")
} else {
    let lock = (open --raw $lock_path | from toml)
    let packages = ($lock | get -o package | default [])
    mut rune_sources = []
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
            } else if $rune_crate {
                $problems = ($problems | append $"Cargo.lock: ($name) resolves from foreign Rune git source ($url)")
            }
        } else if $rune_crate {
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
        }
    }
    let patch_table = ($lock | get -o patch | default {})
    let unused = ($patch_table | get -o unused | default [])
    for entry in $unused {
        let name = ($entry | get -o name | default "<unknown>")
        $problems = ($problems | append $"Cargo.lock: unused patch entry for ($name)")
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
