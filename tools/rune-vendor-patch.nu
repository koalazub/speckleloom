def record-keys [value: any] {
    try { $value | columns } catch { [] }
}

def is-record [value: any] {
    (($value | describe) | str starts-with "record")
}

def load-vendored-versions [root: string, versions: record] {
    let manifests = (glob ($root | path join "*" "Cargo.toml") | sort)
    if ($manifests | is-empty) {
        error make { msg: $"no vendored Rune manifests under ($root)" }
    }
    mut known = $versions
    for manifest in $manifests {
        let parsed = (open --raw $manifest | from toml)
        let package = ($parsed | get -o package | default {})
        let package_keys = (record-keys $package)
        if ("name" in $package_keys) and ("version" in $package_keys) {
            let name = ($package.name | into string)
            let version = ($package.version | into string)
            let known_keys = ($known | columns)
            if $name in $known_keys {
                let locked = ($known | get $name | into string)
                if $locked != $version {
                    error make {
                        msg: $"($manifest): package ($name) version ($version) differs from lock mapping ($locked)"
                    }
                }
            } else {
                $known = ($known | upsert $name $version)
            }
        }
    }
    $known
}

def add-versions-to-dependency-table [
    table: any,
    versions: record,
    fallback: string,
    label: string,
] {
    mut updated = $table
    let keys = (record-keys $table)
    if ($keys | is-empty) {
        return $updated
    }
    let version_keys = ($versions | columns)
    for key in $keys {
        let spec = ($updated | get $key)
        let spec_keys = (record-keys $spec)
        if "path" in $spec_keys {
            let path = ($spec.path | into string)
            let rune_path = (($path =~ '^crates/[^/]+$') or ($path =~ '^themes/[^/]+$'))
            if $rune_path and not ("version" in $spec_keys) {
                let crate_name = if "package" in $spec_keys {
                    ($spec.package | into string)
                } else {
                    $key
                }
                let version = if $crate_name in $version_keys {
                    ($versions | get $crate_name | into string)
                } else if not ($fallback | is-empty) {
                    $fallback
                } else {
                    error make {
                        msg: $"($label): no version for Rune path dependency ($crate_name) at ($path)"
                    }
                }
                $updated = ($updated | upsert $key ($spec | insert version $version))
            }
        }
    }
    $updated
}

def patch-dependency-sections [
    manifest: record,
    versions: record,
    fallback: string,
    label: string,
] {
    let table_names = ["dependencies" "dev-dependencies" "build-dependencies"]
    mut result = $manifest
    for table_name in $table_names {
        if $table_name in ($result | columns) {
            let table = ($result | get $table_name)
            let patched = (add-versions-to-dependency-table $table $versions $fallback $"($label):($table_name)")
            $result = ($result | upsert $table_name $patched)
        }
    }
    if "target" in ($result | columns) {
        let targets = ($result | get target)
        mut updated_targets = $targets
        for configuration in (record-keys $targets) {
            mut target = ($targets | get $configuration)
            for table_name in $table_names {
                if $table_name in (record-keys $target) {
                    let table = ($target | get $table_name)
                    let patched = (add-versions-to-dependency-table $table $versions $fallback $"($label):target.($configuration).($table_name)")
                    $target = ($target | upsert $table_name $patched)
                }
            }
            $updated_targets = ($updated_targets | upsert $configuration $target)
        }
        $result = ($result | upsert target $updated_targets)
    }
    if "workspace" in ($result | columns) {
        let workspace = ($result | get workspace)
        if (is-record $workspace) and ("dependencies" in (record-keys $workspace)) {
            let table = ($workspace | get dependencies)
            let patched = (add-versions-to-dependency-table $table $versions $fallback $"($label):workspace.dependencies")
            $result = ($result | upsert workspace ($workspace | upsert dependencies $patched))
        }
    }
    $result
}

def main [root: string, versions_json: string] {
    let locked = ($versions_json | from json)
    if not (is-record $locked) {
        error make { msg: "versions JSON must map package names to versions" }
    }
    let versions = (load-vendored-versions $root $locked)
    let version_keys = ($versions | columns)
    let fallback = if "rune" in $version_keys {
        ($versions | get rune | into string)
    } else {
        ""
    }
    let manifests = (glob ($root | path join "*" "Cargo.toml") | sort)
    for manifest in $manifests {
        let original = (open --raw $manifest)
        let parsed = ($original | from toml)
        let patched = (patch-dependency-sections $parsed $versions $fallback ($manifest | path basename))
        if ($patched | to json -r) != ($parsed | to json -r) {
            let updated = ($patched | to toml)
            let verified = ($updated | from toml)
            if ($verified | to json -r) != ($patched | to json -r) {
                error make { msg: $"($manifest): TOML round trip changed the patched manifest" }
            }
            $updated | save --force --raw $manifest
        }
    }
}
