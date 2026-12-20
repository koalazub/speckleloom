def write-script [directory: string, name: string, events: list] {
    if not ($directory | path exists) {
        mkdir $directory
    }
    let path = ($directory | path join $"($name).json")
    $events | to json | save --force $path
    $path
}

def capture-args [spec: record, output: string] {
    mut args = [
        "--snap"
        $output
        "--settle"
        "--size"
        $spec.size
        "--theme"
        $spec.theme
    ]
    if ($spec.scene | is-not-empty) {
        $args = ($args | append ["--scene", $spec.scene])
    }
    if ($spec.window | is-not-empty) {
        $args = ($args | append ["--window", $spec.window])
    }
    if ($spec.script | is-not-empty) {
        $args = ($args | append ["--script", $spec.script])
    }
    if ($spec.at | is-not-empty) {
        $args = ($args | append ["--at", $spec.at])
    }
    $args
}

def main [] {
    let root = ($env.PWD | path expand)
    let snapshots = ($root | path join "snapshots")
    let scripts = ($snapshots | path join "scripts")
    let home = "/private/tmp/prophesee-gallery-home"
    let configured = ($env | get -o PROPHESEE_CAPTURE_BIN | default "")
    let debug_bin = ($root | path join "target/debug/prophesee-capture")
    let installed_bin = "/Applications/Prophesee Capture.app/Contents/MacOS/prophesee-capture"
    let bin = if ($configured | is-not-empty) {
        $configured
    } else if ($installed_bin | path exists) {
        $installed_bin
    } else {
        $debug_bin
    }
    if not ($bin | path exists) {
        error make { msg: $"capture binary not found: ($bin); run just build first" }
    }
    if ($snapshots | path exists) {
        rm --recursive --force $snapshots
    }
    if ($home | path exists) {
        rm --recursive --force $home
    }
    mkdir $snapshots
    mkdir $home

    let needle = (write-script $scripts "needle-view" [
        { t: 0.1, type: "tap", key: "centre-view-needle" }
    ])
    let split = (write-script $scripts "split-view" [
        { t: 0.1, type: "tap", key: "centre-view-split" }
    ])
    let contact = (write-script $scripts "contact-view" [
        { t: 0.1, type: "tap", key: "centre-view-piezo" }
    ])
    let bench = (write-script $scripts "bench-tab" [
        { t: 0.1, type: "tap", key: "left-rail-tab-bench" }
    ])
    let setup = (write-script $scripts "setup-tab" [
        { t: 0.1, type: "tap", key: "left-rail-tab-setup" }
    ])
    let palette_script = (write-script $scripts "command-palette" [
        { t: 0.05, focus_key: "capture-shell-root" }
        { t: 0.1, type: "key", name: "/" }
        { t: 0.25, type: "type", text: "bench" }
    ])
    let settings_light = (write-script $scripts "settings-light-theme" [
        { t: 0.1, type: "tap", key: "theme-light" }
    ])

    let specs = [
        {
            slug: "01-capture-idle-dark-wide"
            title: "Capture idle — dark, 1440×900"
            section: "Primary capture"
            note: "Default idle Rune shell with docked rails, toolbar and inspection rail."
            size: "1440x900"
            theme: "dark"
            scene: ""
            window: ""
            script: ""
            at: ""
        }
        {
            slug: "02-capture-idle-light-wide"
            title: "Capture idle — light, 1440×900"
            section: "Primary capture"
            note: "Same idle shell under the light system appearance."
            size: "1440x900"
            theme: "light"
            scene: ""
            window: ""
            script: ""
            at: ""
        }
        {
            slug: "03-capture-stacked-900x700"
            title: "Capture stacked — 900×700"
            section: "Responsive"
            note: "Below the docked-rail centre budget the rails stack and scroll."
            size: "900x700"
            theme: "dark"
            scene: ""
            window: ""
            script: ""
            at: ""
        }
        {
            slug: "04-capture-compact-640x480"
            title: "Capture idle — compact, 640×480"
            section: "Responsive"
            note: "Minimum supported viewport with stacked rails and no horizontal overflow."
            size: "640x480"
            theme: "dark"
            scene: ""
            window: ""
            script: ""
            at: ""
        }
        {
            slug: "05-capture-synthetic-running"
            title: "Running synthetic capture — 1440×900"
            section: "Primary capture"
            note: "Headless capture scene with a deterministic synthetic preview frame."
            size: "1440x900"
            theme: "dark"
            scene: "capture"
            window: ""
            script: ""
            at: ""
        }
        {
            slug: "06-capture-synthetic-compact"
            title: "Running synthetic capture — 640×480"
            section: "Responsive"
            note: "Running session at the minimum viewport with stacked rails."
            size: "640x480"
            theme: "dark"
            scene: "capture"
            window: ""
            script: ""
            at: ""
        }
        {
            slug: "07-capture-split-view"
            title: "Split centre view — events + contact + needle"
            section: "Centre views"
            note: "Tapping the Split view tab exposes pane tabs, remove controls and embedded plots."
            size: "1440x900"
            theme: "dark"
            scene: "capture"
            window: ""
            script: $split
            at: "0.5"
        }
        {
            slug: "08-capture-needle-view"
            title: "Needle and LVDT bench view"
            section: "Centre views"
            note: "Measured LVDT replay/live surface, calibration graph and drive waveform pane."
            size: "1440x900"
            theme: "dark"
            scene: "capture"
            window: ""
            script: $needle
            at: "0.5"
        }
        {
            slug: "09-capture-contact-view"
            title: "Piezo contact graph view"
            section: "Centre views"
            note: "Contact quantile graph and timeline pane without the event preview."
            size: "1440x900"
            theme: "dark"
            scene: "capture"
            window: ""
            script: $contact
            at: "0.5"
        }
        {
            slug: "10-capture-bench-tab"
            title: "Bench instruments rail"
            section: "Rails"
            note: "Bench and Piezo rail with wavegen/scope cards, scope channel and needle calibration."
            size: "1440x900"
            theme: "dark"
            scene: "capture"
            window: ""
            script: $bench
            at: "0.5"
        }
        {
            slug: "11-capture-setup-tab"
            title: "Setup rail"
            section: "Rails"
            note: "Setup tab showing camera discovery, configuration and recording-context entry points."
            size: "1440x900"
            theme: "dark"
            scene: "capture"
            window: ""
            script: $setup
            at: "0.5"
        }
        {
            slug: "12-capture-command-palette"
            title: "Command palette — filtered"
            section: "Overlays"
            note: "Keyboard-opened command palette filtered to bench commands."
            size: "1440x900"
            theme: "dark"
            scene: "capture"
            window: ""
            script: $palette_script
            at: "0.7"
        }
        {
            slug: "13-settings-full-dark"
            title: "Settings — full page, dark"
            section: "Secondary windows"
            note: "Startup, recordings, preview, playback shortcuts, bench instruments and developer groups."
            size: "900x2400"
            theme: "dark"
            scene: "settings"
            window: "settings"
            script: ""
            at: ""
        }
        {
            slug: "14-settings-full-light"
            title: "Settings — full page, light"
            section: "Secondary windows"
            note: "Settings page under the light appearance."
            size: "900x2400"
            theme: "light"
            scene: "settings"
            window: "settings"
            script: $settings_light
            at: "0.5"
        }
        {
            slug: "15-camera-controls-full"
            title: "Camera Controls — full page"
            section: "Secondary windows"
            note: "Expert raw thresholds, configuration provenance and hot-pixel controls."
            size: "1200x4400"
            theme: "dark"
            scene: "camera-controls"
            window: "camera-controls"
            script: ""
            at: ""
        }
        {
            slug: "16-recording-context-editor"
            title: "Recording Context — editor"
            section: "Secondary windows"
            note: "Persisted context editor with research intent, pressure loading and bench fields."
            size: "900x1700"
            theme: "dark"
            scene: "recording-context"
            window: "recording-context"
            script: ""
            at: ""
        }
        {
            slug: "17-provenance-inspector"
            title: "Recording provenance inspector"
            section: "Secondary windows"
            note: "Requested, applied, shadow and readback provenance with explicit unverified evidence."
            size: "900x3000"
            theme: "dark"
            scene: "provenance"
            window: "recording-context"
            script: ""
            at: ""
        }
        {
            slug: "18-about"
            title: "About Prophesee Capture"
            section: "Secondary windows"
            note: "Application identity, version and attribution."
            size: "600x620"
            theme: "dark"
            scene: "about"
            window: "about"
            script: ""
            at: ""
        }
    ]

    let manifest = ($specs | each {|spec|
        let output = ($snapshots | path join ($spec.slug + ".png"))
        let args = (capture-args $spec $output)
        let result = (with-env { HOME: $home } { ^$bin ...$args } | complete)
        if $result.exit_code != 0 {
            error make { msg: $"snapshot ($spec.slug) failed with exit ($result.exit_code): ($result.stderr)" }
        }
        if not ($output | path exists) {
            error make { msg: $"snapshot ($spec.slug) did not write ($output)" }
        }
        print $"captured ($spec.slug)"
        {
            slug: $spec.slug
            title: $spec.title
            section: $spec.section
            note: $spec.note
            file: ($spec.slug + ".png")
            size: $spec.size
            theme: $spec.theme
        }
    })

    $manifest | to json | save --force ($snapshots | path join "manifest.json")

    let cards = ($manifest | each {|shot|
        $"<article class=\"card\" id=\"($shot.slug)\"><a href=\"($shot.file)\"><img loading=\"lazy\" src=\"($shot.file)\" alt=\"($shot.title)\"></a><div class=\"meta\"><span class=\"tag\">($shot.section)</span><h2>($shot.title)</h2><p>($shot.note)</p><p class=\"specs\">($shot.size) · ($shot.theme)</p></div></article>"
    } | str join "\n")

    let css = '
:root { color-scheme: dark; font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif; }
body { margin: 0; background: #0e1116; color: #e6edf3; }
header { padding: 28px 32px 8px; max-width: 1440px; margin: 0 auto; }
header h1 { margin: 0 0 8px; font-size: 28px; }
header p { margin: 0; color: #9aa7b4; max-width: 900px; line-height: 1.45; }
main { max-width: 1440px; margin: 0 auto; padding: 20px 32px 48px; display: grid; grid-template-columns: repeat(auto-fit, minmax(380px, 1fr)); gap: 24px; align-items: start; }
.card { background: #161b22; border: 1px solid #30363d; border-radius: 12px; overflow: hidden; box-shadow: 0 8px 24px rgba(0,0,0,0.25); }
.card a { display: block; background: #010409; border-bottom: 1px solid #30363d; }
.card img { display: block; width: 100%; height: auto; }
.meta { padding: 14px 16px 16px; }
.tag { display: inline-block; font-size: 11px; text-transform: uppercase; letter-spacing: 0.06em; color: #8b949e; background: #21262d; padding: 2px 8px; border-radius: 999px; }
.meta h2 { margin: 10px 0 6px; font-size: 16px; }
.meta p { margin: 0 0 8px; color: #9aa7b4; font-size: 13px; line-height: 1.4; }
.meta .specs { color: #6e7681; font-size: 12px; margin: 0; }
footer { max-width: 1440px; margin: 0 auto; padding: 0 32px 32px; color: #6e7681; font-size: 12px; }
'
    let html = ([
        '<!doctype html>'
        '<html lang="en">'
        '<head>'
        '<meta charset="utf-8">'
        '<meta name="viewport" content="width=device-width, initial-scale=1">'
        '<title>Prophesee Capture — Rune visual snapshot gallery</title>'
        '<style>'
        $css
        '</style>'
        '</head>'
        '<body>'
        '<header>'
        '<h1>Prophesee Capture — Rune visual snapshot gallery</h1>'
        '<p>Deterministic headless Rune screenshots of every application page and interaction state. Synthetic preview frames and fixture data only; no live EVK4, piezo, wavegen or oscilloscope qualification is claimed.</p>'
        '</header>'
        '<main>'
        $cards
        '</main>'
        '<footer>18 snapshots · generated from the local Rune application binary · open any image for full resolution.</footer>'
        '</body>'
        '</html>'
    ] | str join (char nl))
    $html | save --force ($snapshots | path join "index.html")
    rm --recursive --force $home
    print $"gallery ready: ($snapshots | path join index.html)"
}
