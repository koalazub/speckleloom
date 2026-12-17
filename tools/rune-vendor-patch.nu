def main [root: string, versions_json: string] {
    let versions = ($versions_json | from json)
    let rows = ($versions | transpose name version)
    let manifests = (glob ($root | path join "*" "Cargo.toml"))
    for manifest in $manifests {
        let original = (open --raw $manifest)
        mut updated = $original
        for row in $rows {
            let dependency_path = if $row.name == "rune-theme-opencode" {
                "themes/opencode"
            } else {
                $"crates/($row.name)"
            }
            let path_line = $"path = \"($dependency_path)\"\n"
            if (($updated | str contains $path_line) and (not ($updated | str contains $"($path_line)version = "))) {
                let replacement = $"($path_line)version = \"($row.version)\"\n"
                $updated = ($updated | str replace --all $path_line $replacement)
            }
        }
        if $updated != $original {
            $updated | save --force --raw $manifest
        }
    }
}
