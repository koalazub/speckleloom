#!@nushell@/bin/nu --no-config-file

use '@installedProcesses@' [installed-processes, format-processes]

def checked [label: string, operation: closure] {
    let result = (do $operation | complete)
    if $result.exit_code != 0 {
        error make {msg: $"($label) failed with exit ($result.exit_code): ($result.stderr)($result.stdout)"}
    }
    $result.stdout | str trim
}

def read-installed [] {
    let output = (checked "Read running applications" { /bin/ps -axo pid=,command= })
    installed-processes $output
}

def stop-for-install [] {
    let running = (read-installed)
    if ($running | is-empty) {
        return false
    }
    let quit_count = (checked "Quit running Prophesee Capture gracefully" {
        @control@/bin/application-control quit '@bundleIdentifier@'
    } | into int)
    let pids = ($running | each {|proc| $proc.pid })
    if not ($pids | is-empty) {
        checked "Wait for Prophesee Capture workers to exit" {
            @control@/bin/application-control wait-exit ...$pids
        }
    }
    let remaining = (read-installed)
    if not ($remaining | is-empty) {
        error make {msg: $"Prophesee Capture processes remain after graceful quit: (format-processes $remaining)"}
    }
    return ($quit_count > 0)
}

let artifact = '@artifact@'
let source = $"($artifact)/Applications/@bundleName@"
let destination = '/Applications/@bundleName@'
let staging = (mktemp --directory --tmpdir-path /Applications '.prophesee-install.XXXXXXXX')
let token = ($staging | path basename)
let staged = (['/Applications' $"($token)-new.app"] | path join)
let backup = (['/Applications' $"($token)-previous.app"] | path join)
mut relaunch = false
try {
    checked "Stage Nix application" { /usr/bin/ditto $source $staged }
    checked "Prepare staged bundle for relocation" { @coreutils@/bin/chmod u+w $staged }
    checked "Verify staged bundle signature" { /usr/bin/codesign --verify --deep --strict $staged }
    $relaunch = (stop-for-install)
    if ($destination | path exists --no-symlink) {
        checked "Preserve previous application" { /bin/mv $destination $backup }
    }
    try {
        checked "Install staged application" { /bin/mv $staged $destination }
        checked "Verify installed bundle signature" { /usr/bin/codesign --verify --deep --strict $destination }
    } catch {|failure|
        if ($destination | path exists --no-symlink) {
            checked "Prepare rejected copy for cleanup" { @coreutils@/bin/chmod -R u+w $destination }
            rm --recursive --force --permanent $destination
        }
        if ($backup | path exists --no-symlink) {
            checked "Restore previous application" { /bin/mv $backup $destination }
        }
        error make $failure
    }
} catch {|failure|
    if ($backup | path exists --no-symlink) {
        error make {msg: $"($failure.msg) Previous application preserved at ($backup)."}
    }
    if ($staged | path exists --no-symlink) {
        checked "Prepare rejected staged copy for cleanup" { @coreutils@/bin/chmod -R u+w $staged }
        rm --recursive --force --permanent $staged
    }
    if ($staging | path exists) {
        checked "Prepare staging cleanup" { @coreutils@/bin/chmod -R u+w $staging }
        rm --recursive --force --permanent $staging
    }
    error make $failure
}
if ($backup | path exists --no-symlink) {
    checked "Prepare previous application cleanup" { @coreutils@/bin/chmod -R u+w $backup }
    rm --recursive --force --permanent $backup
}
let root = $"($env.HOME)/.local/state/prophesee-capture"
mkdir $root
checked "Retain the installed Nix closure" {
    @nix@/bin/nix build --out-link $"($root)/package" $artifact
}
checked "Prepare completed staging cleanup" { @coreutils@/bin/chmod -R u+w $staging }
rm --recursive --force --permanent $staging
checked "Register installed application" {
    /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f $destination
}
checked "Import installed application metadata" { /usr/bin/mdimport -i $destination }
let lookup = (checked "Resolve installed bundle" {
    @control@/bin/application-control lookup '@bundleIdentifier@'
})
if $lookup != $destination {
    error make {msg: $"Installed bytes are verified, but macOS resolves this bundle to ($lookup), not ($destination)."}
}
if $relaunch {
    checked "Relaunch Prophesee Capture" { /usr/bin/open -a $destination }
}
print "Prophesee Capture installed successfully."
print $"  Application:    ($destination)"
print $"  Nix artifact:   ($artifact)"
print $"  Nix closure:    ($root)/package"
print $"  LaunchServices: ($lookup)"
if $relaunch {
    print $"  Relaunched:     ($destination)"
}
