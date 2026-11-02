#!@nushell@/bin/nu --no-config-file

use '@installedProcesses@' installed-processes

def checked [label: string, operation: closure] {
    let result = (do $operation | complete)
    if $result.exit_code != 0 {
        error make {msg: $"($label) failed with exit ($result.exit_code): ($result.stderr)($result.stdout)"}
    }
    $result.stdout | str trim
}

def require-stopped [] {
    let commands = (checked "Read running applications" { /bin/ps -axo command= })
    let running = (installed-processes $commands)
    if ($running | length) > 0 {
        error make {msg: "Quit Prophesee Capture with its application menu and wait for all capture/export workers to exit before installing. Running processes will not be terminated."}
    }
}

let artifact = '@artifact@'
let source = $"($artifact)/Applications/@bundleName@"
let destination = '/Applications/@bundleName@'
checked "Verify Nix bundle signature" { /usr/bin/codesign --verify --deep --strict $source }
if ($destination | path exists --no-symlink) {
    checked "Verify previous bundle signature" { /usr/bin/codesign --verify --deep --strict $destination }
}
require-stopped
let staging = (mktemp --directory --tmpdir-path /Applications '.prophesee-install.XXXXXXXX')
let token = ($staging | path basename)
let staged = (['/Applications' $"($token)-new.app"] | path join)
let backup = (['/Applications' $"($token)-previous.app"] | path join)
try {
    checked "Stage Nix application" { /usr/bin/ditto $source $staged }
    checked "Prepare staged bundle for relocation" { @coreutils@/bin/chmod u+w $staged }
    checked "Verify staged bundle signature" { /usr/bin/codesign --verify --deep --strict $staged }
    checked "Compare staged application with Nix artifact" { /usr/bin/diff -qr $source $staged }
    require-stopped
    if ($destination | path exists --no-symlink) {
        checked "Preserve previous application" { /bin/mv $destination $backup }
    }
    try {
        checked "Install staged application" { /bin/mv $staged $destination }
        checked "Verify installed bundle signature" { /usr/bin/codesign --verify --deep --strict $destination }
        checked "Compare installed application with Nix artifact" { /usr/bin/diff -qr $source $destination }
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
let spotlight = (checked "Read Spotlight application discovery" {
    /usr/bin/mdfind -onlyin /Applications 'kMDItemCFBundleIdentifier == "@bundleIdentifier@"'
})
print "Prophesee Capture installed successfully."
print $"  Application:    ($destination)"
print $"  Nix artifact:   ($artifact)"
print $"  Nix closure:    ($root)/package"
print $"  LaunchServices: ($lookup)"
for match in ($spotlight | lines) {
    print $"  Spotlight:      ($match)"
}
