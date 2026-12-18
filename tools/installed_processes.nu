export def installed-processes [ps_output: string] {
    $ps_output
    | lines
    | each {|line|
        let trimmed = ($line | str trim)
        if ($trimmed | is-empty) {
            null
        } else {
            let parts = ($trimmed | split row --number 2 ' ')
            if ($parts | length) < 2 {
                null
            } else {
                let pid = ($parts | get 0)
                let command = ($parts | get 1 | str trim)
                if ($command =~ '/Applications/Prophesee Capture[.]app/Contents/MacOS/') {
                    let parsed = ($command | parse --regex '/Applications/Prophesee Capture[.]app/Contents/MacOS/([^ ]+)')
                    let binary = if ($parsed | is-empty) { "unknown" } else { $parsed | get 0.capture0 }
                    { pid: $pid, binary: $binary, command: $command }
                } else {
                    null
                }
            }
        }
    }
    | compact
}

export def blocking-processes [processes: list<record<pid: string, binary: string, command: string>>] {
    $processes | where {|proc| $proc.binary != "prophesee-capture" and $proc.binary != "capture_replay" }
}

export def format-processes [processes: list<record<pid: string, binary: string, command: string>>] {
    $processes | each {|proc| $"($proc.binary) \(PID ($proc.pid)\)" } | str join ", "
}
