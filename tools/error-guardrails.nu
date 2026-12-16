const repository = (path self | path dirname | path dirname)
const config_path = "sgconfig.yml"
const baseline_path = "tools/ast-grep/baseline.yml"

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
        $output | lines | where {|line| not ($line | str trim | is-empty) } | each {|line| $line | from json } | each {|matched|
            let rule = $matched.ruleId
            let key = if $rule == "lossy-map-err" {
                ($matched.text | hash sha256 | str substring 0..16)
            } else {
                let parsed = ($matched.text | parse -r 'fn\s+(?<name>[A-Za-z_][A-Za-z0-9_]*)')
                if ($parsed | is-empty) {
                    error make { msg: $"cannot read function name from ($matched.file):($matched.range.start.line + 1)" }
                }
                ($parsed | first | get name)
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
    let rules = [library-result-string library-anyhow-error library-unqualified-result-alias library-trait-error lossy-map-err]
    let body = ($rules | each {|rule|
        let matches = ($rows | where rule == $rule)
        let files = ($matches | group-by file | transpose file items | sort-by file | each {|group|
            let entries = ($group.items | get key | each {|key| $key | split row "|" | last } | sort)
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

def main [action: string = "check"] {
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
    print $"error guardrails: ($rows | length) findings matched ($actual | length) baseline groups"
}
