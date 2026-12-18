const repository = (path self | path dirname | path dirname)
const config_path = "sgconfig.yml"
const baseline_path = "tools/ast-grep/baseline.yml"
const changed_test_base = "qxtmmzqr"
const function_rules = [
    "library-result-string"
    "library-anyhow-error"
    "library-unqualified-result-alias"
    "library-trait-error"
    "library-erased-error"
]
const all_rules = [
    "library-result-string"
    "library-anyhow-error"
    "library-unqualified-result-alias"
    "library-trait-error"
    "library-erased-error"
    "ok-or-erasure"
    "meaningful-ok"
    "map-err-stringification"
    "lossy-map-err"
    "ignored-result-let"
    "panic-primitive"
    "stringly-error-variant"
    "stringly-error-conversion"
    "missing-error-source"
]
const forbidden_test_pattern = '\.unwrap(?:_err|_unchecked)?(?:\s*::\s*<[^>]*>)?\s*\(|(?:panic|todo|unimplemented|unreachable)!\s*[\(\{\[]'
const test_scope_rule = 'id: test-scope
language: Rust
severity: info
message: test scope
rule:
  any:
    - kind: mod_item
      follows:
        kind: attribute_item
        regex: "^#\\[cfg\\(.*\\btest\\b.*\\)\\]$"
    - kind: function_item
      follows:
        kind: attribute_item
        regex: "^#\\[test\\]$"
    - kind: function_item
      follows:
        kind: attribute_item
        regex: "^#\\[cfg\\(.*\\btest\\b.*\\)\\]$"
    - kind: impl_item
      follows:
        kind: attribute_item
        regex: "^#\\[cfg\\(.*\\btest\\b.*\\)\\]$"
    - kind: block
      follows:
        kind: attribute_item
        regex: "^#\\[cfg\\(.*\\btest\\b.*\\)\\]$"'

def is_test_file [file: string] {
    let name = ($file | path basename)
    ($file | str starts-with "tests/") or ($file | str contains "/tests/") or ($name == "tests.rs") or ($name | str starts-with "tests_part") or ($name | str ends-with "_tests.rs")
}

def finding_rows [] {
    let scan = (do {
        cd $repository
        ^ast-grep scan --config $config_path --json=stream
    } | complete)
    if ($scan.exit_code != 0 and $scan.exit_code != 1) {
        print -e $scan.stderr
        error make { msg: $"ast-grep scan failed with exit code ($scan.exit_code)" }
    }
    let output = ($scan.stdout | str trim)
    if ($output | is-empty) {
        []
    } else {
        $output | lines | where {|line| not ($line | str trim | is-empty) } | each {|line| $line | from json } | where {|matched| not (is_test_file $matched.file) } | each {|matched|
            let rule = $matched.ruleId
            let key = if $rule in $function_rules {
                let parsed = ($matched.text | parse -r 'fn\s+(?<name>[A-Za-z_][A-Za-z0-9_]*)')
                if ($parsed | is-empty) {
                    error make { msg: $"cannot read function name from ($matched.file):($matched.range.start.line + 1) for rule ($rule)" }
                }
                ($parsed | first | get name)
            } else {
                ($matched.text | hash sha256 | str substring 0..16)
            }
            {
                rule: $rule
                file: $matched.file
                line: ($matched.range.start.line + 1)
                key: $"($rule)|($matched.file)|($key)"
                message: $matched.message
                snippet: ($matched.text | str trim)
            }
        }
    }
}

def grouped [rows: list] {
    $rows | group-by key | transpose key items | each {|group|
        let first = ($group.items | first)
        {
            key: $group.key
            rule: $first.rule
            file: $first.file
            line: $first.line
            message: $first.message
            snippet: $first.snippet
            count: ($group.items | length)
        }
    }
}

def count_groups [rows: list] {
    $rows | group-by key | transpose key items | each {|group|
        {
            key: $group.key
            count: ($group.items | length)
        }
    }
}

def allowed_entries [baseline] {
    let rules = ($baseline.rules | default {})
    $rules | columns | each {|rule|
        let files = ($rules | get $rule | default {})
        $files | columns | each {|file|
            let entries = ($files | get $file | default [])
            $entries | each {|entry| $"($rule)|($file)|($entry)" }
        } | flatten
    } | flatten
}

def render_baseline [rows: list] {
    let rules = $all_rules
    let body = ($rules | each {|rule|
        let matches = ($rows | where rule == $rule)
        let files = ($matches | group-by file | transpose file items | sort-by file | each {|group|
            let entries = ($group.items | get key | each {|key| $key | split row "|" | last } | sort | each {|entry| $entry | to json -r })
            $"    ($group.file): [($entries | str join ', ')]"
        } | str join "\n")
        if ($files | is-empty) {
            $"  ($rule): {}"
        } else {
            $"  ($rule):\n($files)"
        }
    } | str join "\n")
    $"version: 1\nrules:\n($body)"
}

def git_diff [] {
    let diff = (do {
        cd $repository
        ^jj diff --git --from $changed_test_base --no-pager
    } | complete)
    if ($diff.exit_code != 0) {
        print -e $diff.stderr
        error make { msg: $"jj diff failed with exit code ($diff.exit_code)" }
    }
    $diff.stdout
}

def parse_git_diff [diff_text: string] {
    mut entries = []
    mut current_file = ""
    mut in_hunk = false
    mut new_line = 0
    for raw in ($diff_text | lines) {
        if ($raw | str starts-with "diff --git ") {
            $current_file = ""
            $in_hunk = false
        } else if ($raw | str starts-with "@@ ") {
            let parsed = ($raw | parse -r '^@@ -\d+(?:,\d+)? \+(?<start>\d+)(?:,\d+)? @@')
            if ($parsed | is-empty) {
                error make { msg: $"cannot parse diff hunk header: ($raw)" }
            }
            $new_line = ($parsed | first | get start | into int)
            $in_hunk = true
        } else if $in_hunk {
            if ($raw | str starts-with "+") {
                let text = ($raw | str substring 1..)
                if ($text =~ $forbidden_test_pattern) and ($current_file | str ends-with ".rs") {
                    $entries = ($entries | append {
                        file: $current_file
                        line: $new_line
                        text: $text
                    })
                }
                $new_line = ($new_line + 1)
            } else if ($raw | str starts-with "-") {
            } else if ($raw | str starts-with " ") {
                $new_line = ($new_line + 1)
            }
        } else if ($raw | str starts-with "+++ b/") {
            $current_file = ($raw | str substring 6..)
        } else if ($raw | str starts-with "+++ ") {
            $current_file = ""
        }
    }
    $entries
}

def test_scope_ranges [] {
    let scan = (do {
        cd $repository
        ^ast-grep scan --inline-rules $test_scope_rule --json=stream
    } | complete)
    if ($scan.exit_code != 0 and $scan.exit_code != 1) {
        print -e $scan.stderr
        error make { msg: $"test scope scan failed with exit code ($scan.exit_code)" }
    }
    let output = ($scan.stdout | str trim)
    if ($output | is-empty) {
        []
    } else {
        $output | lines | where {|line| not ($line | str trim | is-empty) } | each {|line|
            let matched = ($line | from json)
            {
                file: $matched.file
                start: ($matched.range.start.line + 1)
                end: ($matched.range.end.line + 1)
            }
        }
    }
}

def line_in_test_scope [entry: record, ranges: list] {
    if (is_test_file $entry.file) {
        true
    } else {
        let matches = ($ranges | where {|range|
            $range.file == $entry.file and $entry.line >= $range.start and $entry.line <= $range.end
        })
        not ($matches | is-empty)
    }
}

def check_changed_tests [] {
    let candidates = (parse_git_diff (git_diff))
    let ranges = (test_scope_ranges)
    let violations = ($candidates | where {|entry| line_in_test_scope $entry $ranges })
    if not ($violations | is-empty) {
        for violation in $violations {
            print -e "error[changed-test-unwrap]: changed test line requires Result propagation with ? or a contextual expectation"
            print -e $"  --> ($violation.file):($violation.line)"
            print -e ($violation.text | str trim)
        }
        error make { msg: $"($violations | length) changed test lines require Result propagation or contextual expectations" }
    }
    print $"changed-line test gate: ($candidates | length) changed failure-primitive lines checked for Result propagation or contextual expectations"
}

def main [action: string = "check"] {
    if $action == "changed-tests" {
        check_changed_tests
        return
    }
    let rows = (finding_rows)
    if $action == "baseline" {
        print (render_baseline $rows)
        return
    }
    if $action != "check" {
        error make { msg: $"unknown action '($action)'" }
    }
    let actual = (grouped $rows)
    let baseline = (open --raw ($repository | path join $baseline_path) | from yaml)
    let allowed_rows = (allowed_entries $baseline | each {|key| { key: $key } })
    let limits = (count_groups $allowed_rows)
    let violations = ($actual | each {|row|
        let matches = ($limits | where key == $row.key)
        let allowed = if ($matches | is-empty) { 0 } else { $matches | first | get count }
        if $row.count > $allowed {
            $row | merge { allowed: $allowed }
        } else {
            null
        }
    } | compact)
    if not ($violations | is-empty) {
        for violation in $violations {
            print -e $"error[($violation.rule)]: ($violation.message)"
            print -e $"  --> ($violation.file):($violation.line)"
            print -e $"  occurrences: ($violation.count), baseline allows: ($violation.allowed)"
            print -e $violation.snippet
        }
        error make { msg: $"($violations | length) error handling guardrail violations exceed the baseline" }
    }
    check_changed_tests
    print $"error guardrails: ($rows | length) findings matched ($actual | length) baseline groups"
}
