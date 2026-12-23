import AppKit
import CoreGraphics
import Darwin
import Foundation

struct Sample: Codable {
    let label: String
    let bundle: String
    let executable: String
    let revision: String
    let trial: Int
    let launch_to_first_window_ms: Double?
    let window_width: Double?
    let window_height: Double?
    let idle_rss_kib: UInt64?
    let idle_cpu_percent: Double?
    let note: String?
}

struct Output: Codable {
    let timestamp: String
    let trials: Int
    let settle_seconds: Double
    let cpu_window_seconds: Double
    let samples: [Sample]
}

func parseCPUTime(_ text: String) -> Double? {
    let parts = text.trimmingCharacters(in: .whitespacesAndNewlines).split(separator: ":")
    if parts.count == 3, let h = Double(parts[0]), let m = Double(parts[1]), let s = Double(parts[2]) {
        return h * 3600 + m * 60 + s
    }
    if parts.count == 2, let m = Double(parts[0]), let s = Double(parts[1]) {
        return m * 60 + s
    }
    return nil
}

func runPS(_ args: [String]) -> String? {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/bin/ps")
    p.arguments = args
    let pipe = Pipe()
    p.standardOutput = pipe
    p.standardError = Pipe()
    do {
        try p.run()
        p.waitUntilExit()
    } catch {
        return nil
    }
    let data = pipe.fileHandleForReading.readDataToEndOfFile()
    return String(data: data, encoding: .utf8)
}

func sampleProcess(pid: pid_t) -> (rss: UInt64?, cpuTime: Double?) {
    guard let text = runPS(["-o", "rss=,time=", "-p", "\(pid)"]) else {
        return (nil, nil)
    }
    let tokens = text.split(whereSeparator: { $0 == " " || $0 == "\t" || $0 == "\n" }).map(String.init)
    guard tokens.count >= 2 else { return (nil, nil) }
    return (UInt64(tokens[0]), parseCPUTime(tokens[1]))
}

func onScreenWindow(pid: pid_t) -> (width: Double, height: Double)? {
    guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
        return nil
    }
    for entry in list {
        guard let owner = entry[kCGWindowOwnerPID as String] as? Int, pid_t(owner) == pid else { continue }
        guard let layer = entry[kCGWindowLayer as String] as? Int, layer == 0 else { continue }
        guard let bounds = entry[kCGWindowBounds as String] as? [String: Any],
              let width = bounds["Width"] as? Double,
              let height = bounds["Height"] as? Double else { continue }
        if width >= 600 && height >= 400 {
            return (width, height)
        }
    }
    return nil
}

func trial(bundlePath: String, label: String, revision: String, home: String, index: Int, settle: Double, window: Double) -> Sample {
    guard let bundle = Bundle(path: bundlePath),
          let executable = bundle.executableURL else {
        return Sample(label: label, bundle: bundlePath, executable: "", revision: revision, trial: index, launch_to_first_window_ms: nil, window_width: nil, window_height: nil, idle_rss_kib: nil, idle_cpu_percent: nil, note: "missing bundle")
    }
    var environment = ProcessInfo.processInfo.environment
    environment["HOME"] = home
    environment["CFFIXED_USER_HOME"] = home
    environment.removeValue(forKey: "PROPHESEE_UI_TEST_DIR")
    let configuration = NSWorkspace.OpenConfiguration()
    configuration.environment = environment
    configuration.createsNewApplicationInstance = true
    configuration.activates = true
    configuration.addsToRecentItems = false
    let semaphore = DispatchSemaphore(value: 0)
    var running: NSRunningApplication?
    var openError: Error?
    let started = DispatchTime.now().uptimeNanoseconds
    NSWorkspace.shared.openApplication(at: URL(fileURLWithPath: bundlePath), configuration: configuration) { app, error in
        running = app
        openError = error
        semaphore.signal()
    }
    _ = semaphore.wait(timeout: .now() + 15)
    guard let app = running, openError == nil else {
        return Sample(label: label, bundle: bundlePath, executable: executable.path, revision: revision, trial: index, launch_to_first_window_ms: nil, window_width: nil, window_height: nil, idle_rss_kib: nil, idle_cpu_percent: nil, note: "open failed: \(String(describing: openError))")
    }
    let pid = app.processIdentifier
    var found: (width: Double, height: Double)?
    let deadline = started + UInt64(20_000_000_000)
    while DispatchTime.now().uptimeNanoseconds < deadline {
        if app.isTerminated { break }
        if let bounds = onScreenWindow(pid: pid) {
            found = bounds
            break
        }
        usleep(1000)
    }
    let launchMs = Double(DispatchTime.now().uptimeNanoseconds - started) / 1_000_000.0
    var result: Sample
    if let bounds = found {
        usleep(UInt32(settle * 1_000_000.0))
        let first = sampleProcess(pid: pid)
        usleep(UInt32(window * 1_000_000.0))
        let second = sampleProcess(pid: pid)
        var cpuPercent: Double?
        if let c1 = first.cpuTime, let c2 = second.cpuTime {
            cpuPercent = max(0.0, (c2 - c1) / window * 100.0)
        }
        result = Sample(label: label, bundle: bundlePath, executable: executable.path, revision: revision, trial: index, launch_to_first_window_ms: launchMs, window_width: bounds.width, window_height: bounds.height, idle_rss_kib: second.rss ?? first.rss, idle_cpu_percent: cpuPercent, note: nil)
    } else {
        result = Sample(label: label, bundle: bundlePath, executable: executable.path, revision: revision, trial: index, launch_to_first_window_ms: nil, window_width: nil, window_height: nil, idle_rss_kib: nil, idle_cpu_percent: nil, note: "no on-screen window within 20s; terminated=\(app.isTerminated)")
    }
    if !app.isTerminated {
        app.terminate()
        let stopDeadline = DispatchTime.now().uptimeNanoseconds + 3_000_000_000
        while !app.isTerminated && DispatchTime.now().uptimeNanoseconds < stopDeadline {
            usleep(10000)
        }
        if !app.isTerminated {
            app.forceTerminate()
        }
    }
    usleep(500_000)
    return result
}

let args = CommandLine.arguments
if args.count != 9 {
    fputs("usage: measure_launch.swift <bundle> <output.json> <label> <revision> <home> <trials> <settle> <window>\n", stderr)
    exit(2)
}
let bundle = args[1]
let outputPath = args[2]
let label = args[3]
let revision = args[4]
let home = args[5]
let trials = Int(args[6]) ?? 1
let settle = Double(args[7]) ?? 3.0
let window = Double(args[8]) ?? 5.0
var samples: [Sample] = []
for i in 1...trials {
    samples.append(trial(bundlePath: bundle, label: label, revision: revision, home: home, index: i, settle: settle, window: window))
}
let formatter = ISO8601DateFormatter()
let output = Output(timestamp: formatter.string(from: Date()), trials: trials, settle_seconds: settle, cpu_window_seconds: window, samples: samples)
let encoder = JSONEncoder()
encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
do {
    let data = try encoder.encode(output)
    try data.write(to: URL(fileURLWithPath: outputPath), options: .atomic)
} catch {
    fputs("failed to write \(outputPath): \(error)\n", stderr)
    exit(1)
}
