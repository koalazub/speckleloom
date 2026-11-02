#!/usr/bin/env nu
# Generalised Nushell (0.116+) launcher for the native Rust speckle-analysis Research Workbench.
#
# Usage:
#   nu --no-config-file tools/workbench.nu build [--open] [--out <path>] [--title <text>] [--edge <edge>] [--offset-ms <ms>] [...targets]
#   nu --no-config-file tools/workbench.nu inspect <file.mcap> [--open] [--out-dir <dir>] [--edge <edge>] [--offset-ms <ms>]
#   nu --no-config-file tools/workbench.nu sweep <manifest.json> [--open] [--out-dir <dir>]
#   nu --no-config-file tools/workbench.nu sweep-template [out.json]
#
# Targets passed to `build` may be:
#   - omitted              -> scans default captures dir (~/Movies/Prophesee Capture)
#   - one directory        -> scans every *.mcap inside that directory
#   - one .json file       -> runs `speckle-analysis sweep` into a unified HTML workbench
#   - one or more *.mcap   -> aggregates those captures (optional `@edge[:offset_ms]` suffix)
#
# Optional per-directory alignment metadata may live in `<dir>/workbench.json`:
#   { "title": "...", "align": { "file.mcap": { "edge": "falling", "offset_ms": 185 } } }

const RESEARCH_DIR = (path self | path dirname | path dirname)
const REC = ($RESEARCH_DIR | path join "target" "release" "speckle-analysis")

def default-captures-dir []: nothing -> path {
  $nu.home-dir | path join "Movies" "Prophesee Capture"
}

def resolve-out-dir [base_dir: path, explicit?: path]: nothing -> path {
  let chosen = if ($explicit | is-not-empty) {
    $explicit | path expand
  } else {
    let rerun_dir = ($base_dir | path join "Rerun Analysis")
    if ($rerun_dir | path exists) and (($rerun_dir | path type) == "dir") {
      $rerun_dir
    } else {
      $base_dir
    }
  }
  mkdir $chosen
  $chosen
}

def open-in-browser [target: path]: nothing -> nothing {
  match $nu.os-info.name {
    "macos" => { ^open $target }
    "linux" => { ^xdg-open $target }
    _ => { print $"open in browser: ($target)" }
  }
}

def load-dir-config [dir: path]: nothing -> record {
  let cfg_path = ($dir | path join "workbench.json")
  if ($cfg_path | path exists) and (($cfg_path | path type) == "file") {
    open $cfg_path
  } else {
    {}
  }
}

def collect-dir-mcaps [dir: path]: nothing -> list<path> {
  if not ($dir | path exists) or (($dir | path type) != "dir") {
    error make { msg: $"capture directory does not exist: ($dir)" }
  }
  ls $dir
  | where type == "file"
  | where {|entry| ($entry.name | path parse | get extension) == "mcap" }
  | get name
  | sort
}

def format-capture-spec [file: path, align_map: record]: nothing -> string {
  let base = ($file | path basename)
  let entry = ($align_map | get --optional $base)
  if ($entry | is-empty) {
    $file
  } else {
    let edge = ($entry | get --optional edge | default "rising")
    let offset = ($entry | get --optional offset_ms | default 0)
    $"($file)@($edge):($offset)"
  }
}

def strip-spec-path [spec: string]: nothing -> path {
  let parts = ($spec | split row "@")
  if ($parts | length) > 1 {
    $parts | drop 1 | str join "@" | path expand
  } else {
    $spec | path expand
  }
}

def run-sweep-target [manifest: path, out_dir?: path, do_open: bool = false]: nothing -> nothing {
  let expanded = ($manifest | path expand)
  if not ($expanded | path exists) {
    error make { msg: $"sweep manifest not found: ($expanded)" }
  }
  let stem = ($expanded | path parse | get stem)
  let dir = (resolve-out-dir ($expanded | path dirname) $out_dir)
  let out_html = ($dir | path join $"($stem)-workbench.html")
  let out_json = ($dir | path join $"($stem)-report.json")
  ^$REC sweep $expanded --html $out_html --json-out $out_json
  if $do_open {
    open-in-browser $out_html
  }
}

# Build a unified single-file HTML Research Workbench from a folder, sweep manifest, or 1+ MCAP files.
def "main build" [
  --open                         # Open the generated HTML workbench in the system browser
  --out: path                    # Explicit output HTML path
  --rrd: path                    # Optional combined Rerun .rrd recording of every capture
  --title: string                # Explicit workbench title
  --edge: string = "rising"      # Default trigger edge (rising | falling | both)
  --offset-ms: float = 0.0       # Default trigger alignment offset in milliseconds
  ...targets: string             # Optional directory, .json sweep manifest, or 1+ .mcap capture specs
]: nothing -> nothing {
  # Single .json manifest target routes directly into the research-aligned sweep workbench.
  if ($targets | length) == 1 {
    let single = ($targets | first | path expand)
    if ($single | path exists) and (($single | path type) == "file") and (($single | path parse | get extension) == "json") {
      let explicit_dir = if ($out | is-not-empty) { $out | path dirname } else { null }
      run-sweep-target $single $explicit_dir $open
      return
    }
  }

  let resolved = if ($targets | is-empty) {
    let dir = (default-captures-dir)
    let cfg = (load-dir-config $dir)
    let align = ($cfg | get --optional align | default {})
    let specs = (collect-dir-mcaps $dir | each {|f| format-capture-spec $f $align })
    { base_dir: $dir, cfg: $cfg, specs: $specs }
  } else if (($targets | length) == 1) and (($targets | first | path expand | path exists) and (($targets | first | path expand | path type) == "dir")) {
    let dir = ($targets | first | path expand)
    let cfg = (load-dir-config $dir)
    let align = ($cfg | get --optional align | default {})
    let specs = (collect-dir-mcaps $dir | each {|f| format-capture-spec $f $align })
    { base_dir: $dir, cfg: $cfg, specs: $specs }
  } else {
    let first_dir = (strip-spec-path ($targets | first) | path dirname)
    let cfg = (load-dir-config $first_dir)
    let align = ($cfg | get --optional align | default {})
    let specs = ($targets | each {|spec|
      if ($spec | str contains "@") {
        let p = (strip-spec-path $spec)
        let suffix = ($spec | split row "@" | last)
        $"($p)@($suffix)"
      } else {
        format-capture-spec ($spec | path expand) $align
      }
    })
    { base_dir: $first_dir, cfg: $cfg, specs: $specs }
  }

  if ($resolved.specs | is-empty) {
    error make { msg: $"no .mcap captures found in ($resolved.base_dir)" }
  }

  let out_html = if ($out | is-not-empty) {
    let expanded = ($out | path expand)
    mkdir ($expanded | path dirname)
    $expanded
  } else {
    (resolve-out-dir $resolved.base_dir) | path join "speckle-workbench.html"
  }

  let wb_title = if ($title | is-not-empty) {
    $title
  } else {
    $resolved.cfg | get --optional title | default "EVK4 Laser Speckle — Pattern Research Workbench"
  }

  let rrd_args = if ($rrd | is-not-empty) { [--rrd ($rrd | path expand)] } else { [] }
  ^$REC workbench --out $out_html --title $wb_title --edge $edge --offset-ms ($offset_ms | into string) ...$rrd_args ...$resolved.specs
  if $open {
    open-in-browser $out_html
  }
}

# Deep-dive one MCAP capture into a unified HTML workbench and live 2D Rerun .rrd recording.
def "main inspect" [
  file: path                     # Path to an MCAP capture
  --open                         # Open the generated HTML workbench in the system browser
  --out-dir: path                # Output directory (defaults to Rerun Analysis/ next to capture)
  --edge: string = "rising"      # Trigger edge (rising | falling | both)
  --offset-ms: float = 0.0       # Trigger alignment offset in milliseconds
]: nothing -> nothing {
  let expanded = ($file | path expand)
  if not ($expanded | path exists) {
    error make { msg: $"capture file not found: ($expanded)" }
  }
  let stem = ($expanded | path parse | get stem)
  let dir = (resolve-out-dir ($expanded | path dirname) $out_dir)
  let out_html = ($dir | path join $"($stem)-workbench.html")
  let out_rrd = ($dir | path join $"($stem)-patterns.rrd")
  ^$REC analyze $expanded --edge $edge --offset-ms ($offset_ms | into string) --html $out_html --rrd $out_rrd
  if $open {
    open-in-browser $out_html
  }
}

# Run a calibration / piezo / drift-tolerance sweep JSON manifest into one HTML workbench + JSON summary.
def "main sweep" [
  manifest: path                 # Path to sweep JSON manifest
  --open                         # Open the generated HTML workbench in the system browser
  --out-dir: path                # Output directory (defaults to Rerun Analysis/ or manifest directory)
]: nothing -> nothing {
  run-sweep-target $manifest $out_dir $open
}

# Write a starter JSON sweep manifest template.
def "main sweep-template" [
  out: path = "sweep.json"       # Output path for the template JSON file
]: nothing -> nothing {
  let expanded = ($out | path expand)
  mkdir ($expanded | path dirname)
  ^$REC sweep --print-template | save --force $expanded
  print $"wrote template manifest to ($expanded)"
}

def main []: nothing -> nothing {
  print "usage: nu --no-config-file tools/workbench.nu <build|inspect|sweep|sweep-template> [args...]"
}
