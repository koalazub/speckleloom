const repository = (path self | path dirname | path dirname)

const artifact_paths = [
    "target"
    "tools/appkit-bridge/.build"
    "tools/appkit-bridge/.swiftpm"
    "tools/application-control/.build"
    "tools/application-control/.swiftpm"
]

def artifact-records [] {
    $artifact_paths
    | each {|relative| $repository | path join $relative }
    | where {|path| $path | path exists }
    | each {|path|
        let usage = (du $path | get physical? | default 0B)
        {
            path: $path
            size: ($usage | math sum)
        }
    }
}

def setting [name: string, fallback: string] {
    $env | get -o $name | default $fallback | into filesize
}

def available-space [] {
    try {
        let candidates = (sys disks | where {|disk| $repository | str starts-with $disk.mount })
        if ($candidates | is-empty) {
            null
        } else {
            let disk = ($candidates | sort-by {|candidate| $candidate.mount | str length } | last)
            $disk.free | into filesize
        }
    } catch {
        null
    }
}

def show-status [] {
    let records = (artifact-records)
    if ($records | is-empty) {
        print "No build artifacts."
    } else {
        for record in $records {
            print $"($record.size)  ($record.path | path relative-to $repository)"
        }
        print $"Total: ($records | get size | math sum)"
    }
}

def remove-artifacts [] {
    let records = (artifact-records)
    if ($records | is-empty) {
        print "No build artifacts to remove."
        return
    }
    let total = ($records | get size | math sum)
    for record in $records {
        rm --recursive --force $record.path
    }
    print $"Removed ($records | length) artifact paths, freeing ($total)."
}

def clean-if-needed [] {
    let records = (artifact-records)
    if ($records | is-empty) {
        return
    }
    let maximum = (setting "PROPHESEE_ARTIFACT_LIMIT" "24GiB")
    let minimum_free = (setting "PROPHESEE_ARTIFACT_MIN_FREE" "16GiB")
    let total = ($records | get size | math sum)
    let free = (available-space)
    let over_limit = ($total > $maximum)
    let low_space = (if $free == null { false } else { $free < $minimum_free })
    if not ($over_limit or $low_space) {
        return
    }
    let reason = (if $over_limit {
        $"artifacts total ($total), above the ($maximum) limit"
    } else {
        $"free space ($free) is below ($minimum_free)"
    })
    print $"Cleaning because ($reason)."
    remove-artifacts
}

def main [command: string = "status"] {
    match $command {
        "status" => { show-status }
        "clean" => { remove-artifacts }
        "clean-if-needed" => { clean-if-needed }
        _ => { error make { msg: $"Unknown command '($command)'" } }
    }
}
