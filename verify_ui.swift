import AppKit
import ApplicationServices
import Carbon
import CoreGraphics
import CryptoKit
import Foundation
import ImageIO
import ScreenCaptureKit


struct HelperFailure: Error {
    let code: String
    let message: String
}

private enum ConsoleSessionState: String {
    case unavailable
    case locked
    case unlocked
}

private func classifyConsoleSession(_ session: [String: Any]?) -> ConsoleSessionState {
    guard let session else { return .unavailable }
    if let locked = (session["CGSSessionScreenIsLocked"] as? NSNumber)?.boolValue,
       locked { return .locked }
    let onConsole = (session[kCGSessionOnConsoleKey as String] as? NSNumber)?.boolValue
    let loginDone = (session[kCGSessionLoginDoneKey as String] as? NSNumber)?.boolValue
    guard onConsole == true, loginDone == true else { return .unavailable }
    return .unlocked
}

private func windowObserverCallback(
    _ observer: AXObserver,
    _ element: AXUIElement,
    _ notification: CFString,
    _ reference: UnsafeMutableRawPointer?
) {
    guard let reference else { return }
    reference.assumingMemoryBound(to: Bool.self).pointee = true
}

@MainActor
final class NativeUIService {
    private var heldDrag: (pid: pid_t, point: CGPoint)?
    #if NATIVE_DESKTOP_SESSION
    private var desktopSession: DesktopSession?
    #endif

    func printPreflight() -> Int32 {
        NSApplication.shared.setActivationPolicy(.prohibited)
        let result = preflight()
        write(["protocol_version": 1, "ocr_enabled": false, "result": result])
        return result["status"] as? String == "ready" ? 0 : 2
    }

    func serve() async {
        NSApplication.shared.setActivationPolicy(.prohibited)
        while let line = readLine() {
            let response: [String: Any]
            do {
                guard let data = line.data(using: .utf8),
                      let request = try JSONSerialization.jsonObject(with: data) as? [String: Any],
                      let identifier = request["id"] as? String,
                      let action = request["action"] as? String,
                      let arguments = request["arguments"] as? [String: Any] else {
                    throw HelperFailure(code: "invalid_request", message: "Expected an id, action, and arguments object")
                }
                response = ["id": identifier, "ok": true, "result": try await handle(action, arguments)]
            } catch let failure as HelperFailure {
                let identifier = requestIdentifier(line)
                response = ["id": identifier, "ok": false, "error": ["code": failure.code, "message": failure.message]]
            } catch {
                let identifier = requestIdentifier(line)
                response = ["id": identifier, "ok": false, "error": ["code": "native_error", "message": String(describing: error)]]
            }
            write(response)
        }
        releaseDrag()
    }

    private func requestIdentifier(_ line: String) -> String {
        guard let data = line.data(using: .utf8),
              let request = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let identifier = request["id"] as? String else { return "invalid" }
        return identifier
    }

    private func write(_ response: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: response, options: [.sortedKeys]) else {
            FileHandle.standardError.write(Data("Could not encode native helper response\n".utf8))
            return
        }
        FileHandle.standardOutput.write(data)
        FileHandle.standardOutput.write(Data([0x0a]))
    }

    func handle(_ action: String, _ arguments: [String: Any]) async throws -> [String: Any] {
        switch action {
        case "preflight":
            return preflight()
        #if NATIVE_DESKTOP_SESSION
        case "launch_test_app":
            guard desktopSession == nil,
                  let appPath = arguments["app"] as? String,
                  let evidencePath = arguments["evidence"] as? String else {
                throw HelperFailure(code: "invalid_launch", message: "A staged app, fresh scratch evidence path and no existing owned session are required")
            }
            let session = try DesktopSession(appPath: appPath, evidencePath: evidencePath)
            desktopSession = session
            return ["pid": Int(session.application.processIdentifier), "evidence": session.directory.path]
        case "await_state":
            guard let session = desktopSession else {
                throw HelperFailure(code: "missing_session", message: "No test-owned application is running")
            }
            return try session.awaitState(
                expected: arguments["expected"] as? [String: String] ?? [:],
                different: arguments["different_from"] as? [String: String] ?? [:],
                timeout: number(arguments["timeout"]) ?? 12
            )
        case "request_state":
            guard let session = desktopSession else {
                throw HelperFailure(code: "missing_session", message: "No test-owned application is running")
            }
            return try session.request(arguments)
        case "close_test_app":
            guard let session = desktopSession else {
                throw HelperFailure(code: "missing_session", message: "No test-owned application is running")
            }
            let result = try session.closeApplication()
            desktopSession = nil
            return result
        #endif
        case "classify_session_state":
            return [
                "state": classifyConsoleSession(arguments["session"] as? [String: Any]).rawValue
            ]
        case "windows":
            let pid = arguments["pid"].flatMap(int32)
            return ["windows": visibleWindows(pid)]
        case "await_window":
            guard let pid = arguments["pid"].flatMap(int32) else {
                throw HelperFailure(code: "invalid_pid", message: "A target application PID is required")
            }
            return ["window": try awaitWindow(
                pid: pid,
                title: arguments["title"] as? String,
                excluding: arguments["excluding"] as? [UInt32] ?? [],
                timeout: number(arguments["timeout"]) ?? 8
            )]
        case "activate":
            guard let pid = arguments["pid"].flatMap(int32) else {
                throw HelperFailure(code: "invalid_pid", message: "A target application PID is required")
            }
            try activate(pid)
            return ["pid": Int(pid), "frontmost": true]
        case "resize":
            guard let pid = arguments["pid"].flatMap(int32),
                  let width = number(arguments["width"]),
                  let height = number(arguments["height"]) else {
                throw HelperFailure(code: "invalid_resize", message: "Resize requires PID, width, and height")
            }
            let title = arguments["title"] as? String
            let actual = try resizeWindow(pid: pid, width: width, height: height, title: title)
            return ["window": actual]
        case "capture":
            guard let windowID = arguments["window_id"].flatMap(uint32),
                  let path = arguments["path"] as? String else {
                throw HelperFailure(code: "invalid_capture", message: "Capture requires a window ID and output path")
            }
            return try await capture(windowID: windowID, path: path)
        case "inspect":
            guard let path = arguments["path"] as? String else {
                throw HelperFailure(code: "invalid_image", message: "Image inspection requires a path")
            }
            let recognizeText = arguments["recognize_text"] as? Bool ?? false
            let observation = try await Task.detached(priority: .userInitiated) {
                try Self.inspect(path: path, recognizeText: recognizeText)
            }.value
            guard let result = try JSONSerialization.jsonObject(with: observation) as? [String: Any] else {
                throw HelperFailure(code: "inspection_result_invalid", message: "Image inspection did not produce a valid observation")
            }
            return result
        case "activate_control":
            return try activateControl(arguments)
        case "activate_jev_control":
            return try activateControl(arguments, requireJev: true)
        case "click":
            return try click(arguments)
        case "key":
            return try key(arguments)
        case "scroll":
            return try scroll(arguments)
        case "drag_start":
            return try dragStart(arguments)
        case "drag_move":
            return try dragMove(arguments)
        case "drag_end":
            releaseDrag()
            return ["action": "up", "released": heldDrag == nil]
        case "shutdown":
            releaseDrag()
            return ["shutdown": true]
        default:
            throw HelperFailure(code: "unknown_action", message: "Unsupported native helper action: \(action)")
        }
    }

    private func preflight() -> [String: Any] {
        var blockers: [[String: String]] = []
        let session = CGSessionCopyCurrentDictionary() as? [String: Any]
        let sessionState = classifyConsoleSession(session)
        if sessionState == .locked {
            blockers.append(["code": "screen_locked", "message": "The current Quartz GUI session reports an explicit locked-screen state."])
        } else if sessionState == .unavailable {
            let message = session == nil
                ? "CGSessionCopyCurrentDictionary returned no Quartz GUI session dictionary."
                : "The Quartz GUI session did not report both an on-console session and a completed login."
            blockers.append(["code": "screen_state_unavailable", "message": message])
        }
        if !AXIsProcessTrusted() {
            blockers.append(["code": "accessibility_denied", "message": "Grant Accessibility to this native UI helper in System Settings → Privacy & Security → Accessibility, then rerun."])
        }
        if !CGPreflightScreenCaptureAccess() {
            blockers.append(["code": "screen_capture_denied", "message": "Grant Screen Recording to this native UI helper in System Settings → Privacy & Security → Screen Recording, then rerun."])
        }
        return [
            "status": blockers.isEmpty ? "ready" : "blocked",
            "executable": Bundle.main.executablePath ?? CommandLine.arguments[0],
            "pid": Int(ProcessInfo.processInfo.processIdentifier),
            "accessibility_authorized": AXIsProcessTrusted(),
            "screen_capture_authorized": CGPreflightScreenCaptureAccess(),
            "blockers": blockers,
            "console_session_state": sessionState.rawValue,
            "session_dictionary_present": session != nil,
            "screen_lock_flag_present": session?["CGSSessionScreenIsLocked"] != nil
        ]
    }

    private func visibleWindows(_ pid: pid_t?) -> [[String: Any]] {
        guard let entries = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], 0) as? [[String: Any]] else {
            return []
        }
        return entries.compactMap { entry in
            guard let owner = (entry[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
                  pid == nil || pid == owner,
                  (entry[kCGWindowLayer as String] as? NSNumber)?.intValue == 0,
                  let identifier = (entry[kCGWindowNumber as String] as? NSNumber)?.uint32Value,
                  let bounds = entry[kCGWindowBounds as String] as? [String: CGFloat] else { return nil }
            var result: [String: Any] = [
                "kCGWindowNumber": identifier,
                "kCGWindowOwnerPID": Int(owner),
                "kCGWindowLayer": 0,
                "kCGWindowBounds": bounds
            ]
            if let title = entry[kCGWindowName as String] as? String { result["kCGWindowName"] = title }
            return result
        }
    }

    private func awaitWindow(
        pid: pid_t,
        title: String?,
        excluding: [UInt32],
        timeout: Double
    ) throws -> [String: Any] {
        guard timeout.isFinite, timeout > 0, timeout <= 60 else {
            throw HelperFailure(code: "invalid_timeout", message: "Window readiness timeout must be between 0 and 60 seconds")
        }
        if let window = matchingWindow(pid: pid, title: title, excluding: excluding) { return window }
        guard AXIsProcessTrusted() else {
            throw HelperFailure(code: "accessibility_denied", message: "Accessibility is required to observe target-window creation")
        }
        var observer: AXObserver?
        guard AXObserverCreate(pid, windowObserverCallback, &observer) == .success,
              let observer else {
            throw HelperFailure(code: "window_observer_failed", message: "Could not subscribe to accessibility window notifications for PID \(pid)")
        }
        let application = AXUIElementCreateApplication(pid)
        let signal = UnsafeMutablePointer<Bool>.allocate(capacity: 1)
        signal.initialize(to: false)
        defer { signal.deallocate() }
        let reference = UnsafeMutableRawPointer(signal)
        AXObserverAddNotification(observer, application, kAXWindowCreatedNotification as CFString, reference)
        AXObserverAddNotification(observer, application, kAXMainWindowChangedNotification as CFString, reference)
        CFRunLoopAddSource(CFRunLoopGetCurrent(), AXObserverGetRunLoopSource(observer), .defaultMode)
        defer { CFRunLoopRemoveSource(CFRunLoopGetCurrent(), AXObserverGetRunLoopSource(observer), .defaultMode) }
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if let window = matchingWindow(pid: pid, title: title, excluding: excluding) { return window }
            signal.pointee = false
            let remaining = deadline.timeIntervalSinceNow
            guard remaining > 0 else { break }
            CFRunLoopRunInMode(.defaultMode, remaining, true)
            if signal.pointee, let window = matchingWindow(pid: pid, title: title, excluding: excluding) { return window }
        }
        throw HelperFailure(code: "window_timeout", message: "No matching on-screen window appeared for PID \(pid) before the bounded readiness deadline")
    }

    private func matchingWindow(pid: pid_t, title: String?, excluding: [UInt32]) -> [String: Any]? {
        visibleWindows(pid).first { window in
            guard let identifier = window["kCGWindowNumber"] as? UInt32,
                  !excluding.contains(identifier) else { return false }
            return title == nil || (window["kCGWindowName"] as? String) == title
        }
    }

    private func activate(_ pid: pid_t) throws {
        guard let application = NSRunningApplication(processIdentifier: pid),
              application.activate(options: []) else {
            throw HelperFailure(code: "activation_failed", message: "Could not activate verifier-owned application PID \(pid)")
        }
        guard NSWorkspace.shared.frontmostApplication?.processIdentifier == pid else {
            throw HelperFailure(code: "focus_not_acquired", message: "The verifier-owned application PID \(pid) did not become frontmost; no input was sent")
        }
    }

    private func resizeWindow(pid: pid_t, width: Double, height: Double, title: String?) throws -> [String: Any] {
        guard AXIsProcessTrusted() else {
            throw HelperFailure(code: "accessibility_denied", message: "Accessibility permission is required for window resizing")
        }
        guard width.isFinite, height.isFinite, width >= 320, height >= 240, width <= 8192, height <= 8192 else {
            throw HelperFailure(code: "invalid_resize", message: "Window dimensions must be finite and within 320×240 to 8192×8192")
        }
        try activate(pid)
        let application = AXUIElementCreateApplication(pid)
        guard let items = attribute(application, kAXWindowsAttribute as CFString) as? [AXUIElement] else {
            throw HelperFailure(code: "ax_window_unavailable", message: "No accessible windows exist for PID \(pid)")
        }
        guard let window = items.first(where: { item in
            guard let title else { return true }
            return (attribute(item, kAXTitleAttribute as CFString) as? String) == title
        }) else {
            throw HelperFailure(code: "ax_window_unavailable", message: "No accessible window matched the requested title")
        }
        var observer: AXObserver?
        guard AXObserverCreate(pid, windowObserverCallback, &observer) == .success,
              let observer else {
            throw HelperFailure(code: "window_observer_failed", message: "Could not observe the verifier-owned window resize")
        }
        let signal = UnsafeMutablePointer<Bool>.allocate(capacity: 1)
        signal.initialize(to: false)
        defer { signal.deallocate() }
        let reference = UnsafeMutableRawPointer(signal)
        AXObserverAddNotification(observer, window, kAXResizedNotification as CFString, reference)
        AXObserverAddNotification(observer, window, kAXMovedNotification as CFString, reference)
        CFRunLoopAddSource(CFRunLoopGetCurrent(), AXObserverGetRunLoopSource(observer), .defaultMode)
        defer { CFRunLoopRemoveSource(CFRunLoopGetCurrent(), AXObserverGetRunLoopSource(observer), .defaultMode) }
        var position = CGPoint(x: 100, y: 80)
        var size = CGSize(width: width, height: height)
        guard let positionValue = AXValueCreate(.cgPoint, &position),
              let sizeValue = AXValueCreate(.cgSize, &size),
              AXUIElementSetAttributeValue(window, kAXPositionAttribute as CFString, positionValue) == .success,
              AXUIElementSetAttributeValue(window, kAXSizeAttribute as CFString, sizeValue) == .success else {
            throw HelperFailure(code: "resize_rejected", message: "Accessibility rejected the verifier-owned window resize")
        }
        let deadline = Date().addingTimeInterval(5)
        var lastObserved: [String: Any] = [:]
        while Date() < deadline {
            if signal.pointee {
                signal.pointee = false
                guard AXUIElementSetAttributeValue(window, kAXSizeAttribute as CFString, sizeValue) == .success else {
                    throw HelperFailure(code: "resize_rejected", message: "Accessibility rejected the requested size after a target-window change")
                }
            }
            if let actual = matchingWindow(pid: pid, title: title, excluding: []),
               let bounds = actual["kCGWindowBounds"] as? [String: CGFloat],
               let actualWidth = bounds["Width"], let actualHeight = bounds["Height"] {
                lastObserved = actual
                if abs(actualWidth - width) <= 1, abs(actualHeight - height) <= 1 { return actual }
            }
            let remaining = deadline.timeIntervalSinceNow
            guard remaining > 0 else { break }
            CFRunLoopRunInMode(.defaultMode, remaining, true)
        }
        throw HelperFailure(code: "window_resize_unobserved", message: "Requested window size \(width)×\(height) was not observed; last window: \(lastObserved)")
    }

    private func capture(windowID: UInt32, path: String) async throws -> [String: Any] {
        guard CGPreflightScreenCaptureAccess() else {
            throw HelperFailure(code: "screen_capture_denied", message: "Screen Recording permission is required for the native target-window capture")
        }
        let content = try await SCShareableContent.current
        guard let window = content.windows.first(where: { $0.windowID == windowID }),
              let pid = window.owningApplication?.processID else {
            throw HelperFailure(code: "window_not_shareable", message: "Requested window \(windowID) is not a shareable verifier-owned window")
        }
        guard visibleWindows(pid).contains(where: { ($0["kCGWindowNumber"] as? UInt32) == windowID }) else {
            throw HelperFailure(code: "window_identity_changed", message: "Requested window \(windowID) is no longer visible under its owning PID")
        }
        let filter = SCContentFilter(desktopIndependentWindow: window)
        let configuration = SCStreamConfiguration()
        configuration.width = max(1, Int(window.frame.width * 2))
        configuration.height = max(1, Int(window.frame.height * 2))
        configuration.showsCursor = false
        configuration.ignoreShadowsSingleWindow = true
        let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: configuration)
        guard let data = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
            throw HelperFailure(code: "capture_encode_failed", message: "Could not encode captured target window as PNG")
        }
        let destination = URL(fileURLWithPath: path)
        try data.write(to: destination, options: .atomic)
        let bounds = ["X": window.frame.origin.x, "Y": window.frame.origin.y, "Width": window.frame.width, "Height": window.frame.height]
        return [
            "window_id": windowID,
            "pid": Int(pid),
            "title": window.title ?? "",
            "window_bounds": bounds,
            "width": image.width,
            "height": image.height,
            "bytes": data.count
        ]
    }

    nonisolated private static func inspect(path: String, recognizeText: Bool) throws -> Data {
        guard !recognizeText else {
            throw HelperFailure(code: "ocr_disabled", message: "Use Jev for screenshot interpretation and target localization")
        }
        guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
              let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
            throw HelperFailure(code: "image_unreadable", message: "Could not read screenshot image at \(path)")
        }

        guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) else {
            throw HelperFailure(code: "colorspace_unavailable", message: "Could not create the sRGB observation color space")
        }
        var pixels = [UInt8](repeating: 0, count: cgImage.width * cgImage.height * 4)
        pixels.withUnsafeMutableBytes { bytes in
            let context = CGContext(
                data: bytes.baseAddress,
                width: cgImage.width,
                height: cgImage.height,
                bitsPerComponent: 8,
                bytesPerRow: cgImage.width * 4,
                space: colorSpace,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
            )!
            context.draw(cgImage, in: CGRect(x: 0, y: 0, width: cgImage.width, height: cgImage.height))
        }
        var counts: [UInt32: Int] = [:]
        var positive = 0
        var negative = 0
        for index in stride(from: 0, to: pixels.count, by: 4) {
            let red = pixels[index]
            let green = pixels[index + 1]
            let blue = pixels[index + 2]
            let color = UInt32(red) << 16 | UInt32(green) << 8 | UInt32(blue)
            counts[color, default: 0] += 1
            if red >= 64 && blue <= 2 && abs(Int(green) * 255 - Int(red) * 184) <= 510 { positive += 1 }
            if blue >= 64 && red <= 2 && abs(Int(green) * 255 - Int(blue) * 205) <= 510 { negative += 1 }
        }
        let common = counts.sorted { $0.value > $1.value }.prefix(10).map {
            ["hex": String(format: "%06x", $0.key), "pixels": $0.value] as [String: Any]
        }
        let bytes = try Data(contentsOf: URL(fileURLWithPath: path))
        return try JSONSerialization.data(withJSONObject: [
            "width": cgImage.width,
            "height": cgImage.height,
            "sha256": SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined(),
            "text": [],
            "controls": [],
            "colors": common,
            "polarity_pixels": ["positive": positive, "negative": negative]
        ], options: [.sortedKeys])
    }

    private func activateControl(_ arguments: [String: Any], requireJev: Bool = false) throws -> [String: Any] {
        guard AXIsProcessTrusted(),
              let pid = arguments["pid"].flatMap(int32),
              let windowID = arguments["window_id"].flatMap(uint32),
              let label = arguments["label"] as? String else {
            throw HelperFailure(code: "accessibility_denied", message: "An exact target label, window ID, PID, and Accessibility permission are required")
        }
        try activate(pid)
        if requireJev {
            guard arguments["model"] as? String == "jev-1.14.0",
                  let presence = number(arguments["presence_probability"]), presence >= 0.8, presence <= 1 else {
                throw HelperFailure(code: "jev_target_unverified", message: "Jev model identity and confident target presence are required before input")
            }
        }
        if !requireJev, try accessibilityPress(pid: pid, windowID: windowID, label: label) {
            return ["action": "press", "method": "accessibility", "label": label, "pid": Int(pid), "window_id": windowID, "posted": true]
        }
        guard let imagePath = arguments["image_path"] as? String,
              let expectedHash = arguments["image_sha256"] as? String,
              let confidence = number(arguments["confidence"]), confidence >= 0.82,
              let observedLabel = arguments["observed_label"] as? String, observedLabel == label,
              let line = arguments["line"] as? String,
              let bounds = arguments["bounds"] as? [Double], bounds.count == 4,
              let observedWindowBounds = arguments["window_bounds"] as? [String: Double],
              let width = number(arguments["image_width"]), width.isFinite, width > 0,
              let height = number(arguments["image_height"]), height.isFinite, height > 0 else {
            throw HelperFailure(code: "control_not_accessible", message: "No exact Accessibility target was found, and the Vision fallback lacked a confident frame-bound exact target")
        }
        guard line.localizedCaseInsensitiveContains(label) else {
            throw HelperFailure(code: "control_frame_mismatch", message: "The observed OCR line does not contain the requested exact control label")
        }
        let imageData = try Data(contentsOf: URL(fileURLWithPath: imagePath))
        let actualHash = SHA256.hash(data: imageData).map { String(format: "%02x", $0) }.joined()
        guard actualHash == expectedHash,
              let current = visibleWindows(pid).first(where: { ($0["kCGWindowNumber"] as? UInt32) == windowID }),
              let currentBounds = current["kCGWindowBounds"] as? [String: CGFloat],
              sameBounds(observedWindowBounds, currentBounds) else {
            throw HelperFailure(code: "control_frame_stale", message: "The inspected screenshot or target window bounds changed before pointer input")
        }
        let windowX = Double(currentBounds["X", default: 0])
        let windowY = Double(currentBounds["Y", default: 0])
        let windowWidth = Double(currentBounds["Width", default: 0])
        let windowHeight = Double(currentBounds["Height", default: 0])
        let imageX = (bounds[0] + bounds[2] / 2) * width
        let imageY = (1 - bounds[1] - bounds[3] / 2) * height
        let scaleX = windowWidth / width
        let scaleY = windowHeight / height
        let pointX = windowX + imageX * scaleX
        let pointY = windowY + imageY * scaleY
        let point = CGPoint(
            x: CGFloat(pointX),
            y: CGFloat(pointY)
        )
        guard point.x >= currentBounds["X", default: 0], point.x < currentBounds["X", default: 0] + currentBounds["Width", default: 0],
              point.y >= currentBounds["Y", default: 0], point.y < currentBounds["Y", default: 0] + currentBounds["Height", default: 0] else {
            throw HelperFailure(code: "control_bounds_invalid", message: "The observed control bounds fall outside the exact target window")
        }
        postClick(at: point)
        return ["action": "click", "method": requireJev ? "jev_box_pointer" : "vision_pointer", "label": label, "confidence": confidence, "pid": Int(pid), "window_id": windowID, "image_sha256": actualHash, "posted": true]
    }

    private func accessibilityPress(pid: pid_t, windowID: UInt32, label: String) throws -> Bool {
        let application = AXUIElementCreateApplication(pid)
        guard let target = visibleWindows(pid).first(where: { ($0["kCGWindowNumber"] as? UInt32) == windowID }),
              let targetBounds = target["kCGWindowBounds"] as? [String: CGFloat],
              let windows = attribute(application, kAXWindowsAttribute as CFString) as? [AXUIElement] else { return false }
        let targetTitle = target["kCGWindowName"] as? String
        let targetFrame = CGRect(
            x: targetBounds["X", default: 0],
            y: targetBounds["Y", default: 0],
            width: targetBounds["Width", default: 0],
            height: targetBounds["Height", default: 0]
        )
        guard let window = windows.first(where: { element in
            if let targetTitle,
               (attribute(element, kAXTitleAttribute as CFString) as? String) != targetTitle { return false }
            guard let frame = accessibilityFrame(element) else { return false }
            return sameFrame(targetFrame, frame)
        }) else { return false }
        var stack: [(AXUIElement, Int)] = [(window, 0)]
        var visited = Set<CFHashCode>()
        var inspected = 0
        let actionRoles: Set<String> = ["AXButton", "AXRadioButton", "AXCheckBox", "AXPopUpButton", "AXDisclosureTriangle", "AXMenuItem", "AXMenuBarItem"]
        while let (element, depth) = stack.popLast(), depth <= 16, inspected < 1500 {
            inspected += 1
            let identity = CFHash(element)
            guard visited.insert(identity).inserted else { continue }
            let role = attribute(element, kAXRoleAttribute as CFString) as? String ?? ""
            let labels = [kAXTitleAttribute, kAXDescriptionAttribute, kAXIdentifierAttribute].compactMap {
                attribute(element, $0 as CFString) as? String
            }
            if actionRoles.contains(role), labels.contains(where: { $0.localizedCaseInsensitiveCompare(label) == .orderedSame }) {
                var actionNames: CFArray?
                if AXUIElementCopyActionNames(element, &actionNames) == .success,
                   (actionNames as? [String])?.contains(kAXPressAction as String) == true {
                    let result = AXUIElementPerformAction(element, kAXPressAction as CFString)
                    guard result == .success else {
                        throw HelperFailure(code: "ax_press_failed", message: "Accessibility found \(label) but could not activate it: \(result.rawValue)")
                    }
                    return true
                }
            }
            if depth < 16,
               let children = attribute(element, kAXChildrenAttribute as CFString) as? [AXUIElement] {
                stack.append(contentsOf: children.map { ($0, depth + 1) })
            }
        }
        return false
    }


    private func click(_ arguments: [String: Any]) throws -> [String: Any] {
        guard AXIsProcessTrusted(),
              let pid = arguments["pid"].flatMap(int32),
              let x = number(arguments["x"]),
              let y = number(arguments["y"]),
              x.isFinite, y.isFinite,
              NSWorkspace.shared.frontmostApplication?.processIdentifier == pid else {
            throw HelperFailure(code: "input_not_authorized_or_focused", message: "Accessibility permission and the verifier-owned frontmost PID are required for pointer input")
        }
        postClick(at: CGPoint(x: x, y: y))
        return ["action": "click", "pid": Int(pid), "x": x, "y": y, "posted": true]
    }

    private func key(_ arguments: [String: Any]) throws -> [String: Any] {
        guard AXIsProcessTrusted(),
              let pid = arguments["pid"].flatMap(int32),
              let name = arguments["key"] as? String,
              NSWorkspace.shared.frontmostApplication?.processIdentifier == pid else {
            throw HelperFailure(code: "input_not_authorized_or_focused", message: "Accessibility permission and the verifier-owned frontmost PID are required for keyboard input")
        }
        let keys: [String: CGKeyCode] = [
            "tab": CGKeyCode(kVK_Tab), "return": CGKeyCode(kVK_Return), "space": CGKeyCode(kVK_Space),
            "escape": CGKeyCode(kVK_Escape), "w": CGKeyCode(kVK_ANSI_W), "home": CGKeyCode(kVK_Home),
            "end": CGKeyCode(kVK_End), "left": CGKeyCode(kVK_LeftArrow), "right": CGKeyCode(kVK_RightArrow)
        ]
        guard let code = keys[name],
              let down = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true),
              let up = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: false) else {
            throw HelperFailure(code: "invalid_key", message: "Unsupported key or could not construct native keyboard input")
        }
        let flags: CGEventFlags = (arguments["command"] as? Bool) == true ? .maskCommand : []
        down.flags = flags
        up.flags = flags
        down.post(tap: .cghidEventTap)
        up.post(tap: .cghidEventTap)
        return ["action": "key", "key": name, "command": flags.contains(.maskCommand), "pid": Int(pid), "posted": true]
    }

    private func scroll(_ arguments: [String: Any]) throws -> [String: Any] {
        guard AXIsProcessTrusted(),
              let x = number(arguments["x"]), let y = number(arguments["y"]),
              let lines = arguments["lines"].flatMap(int32),
              let pid = arguments["pid"].flatMap(int32),
              NSWorkspace.shared.frontmostApplication?.processIdentifier == pid else {
            throw HelperFailure(code: "input_not_authorized_or_focused", message: "Accessibility permission and the verifier-owned frontmost PID are required for scrolling")
        }
        let point = CGPoint(x: x, y: y)
        guard let moved = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: point, mouseButton: .left),
              let event = CGEvent(scrollWheelEvent2Source: nil, units: .line, wheelCount: 1, wheel1: lines, wheel2: 0, wheel3: 0) else {
            throw HelperFailure(code: "scroll_input_failed", message: "Could not construct native scroll input")
        }
        moved.post(tap: .cghidEventTap)
        event.location = point
        event.post(tap: .cghidEventTap)
        return ["action": "scroll", "pid": Int(pid), "x": x, "y": y, "lines": Int(lines), "posted": true]
    }

    private func dragStart(_ arguments: [String: Any]) throws -> [String: Any] {
        guard heldDrag == nil,
              AXIsProcessTrusted(),
              let pid = arguments["pid"].flatMap(int32),
              let x = number(arguments["x"]), let y = number(arguments["y"]),
              x.isFinite, y.isFinite,
              NSWorkspace.shared.frontmostApplication?.processIdentifier == pid else {
            throw HelperFailure(code: "drag_not_authorized_or_focused", message: "A fresh drag requires Accessibility permission and the verifier-owned frontmost PID")
        }
        let point = CGPoint(x: x, y: y)
        postPointer(.mouseMoved, at: point)
        postPointer(.leftMouseDown, at: point)
        heldDrag = (pid, point)
        return ["action": "down", "pid": Int(pid), "x": x, "y": y, "held": true]
    }

    private func dragMove(_ arguments: [String: Any]) throws -> [String: Any] {
        guard let current = heldDrag,
              let pid = arguments["pid"].flatMap(int32), pid == current.pid,
              let x = number(arguments["x"]), let y = number(arguments["y"]),
              x.isFinite, y.isFinite,
              NSWorkspace.shared.frontmostApplication?.processIdentifier == pid else {
            releaseDrag()
            throw HelperFailure(code: "drag_focus_lost", message: "The held native drag lost its verifier-owned focus or PID and was released")
        }
        let point = CGPoint(x: x, y: y)
        postPointer(.leftMouseDragged, at: point)
        heldDrag = (pid, point)
        return ["action": "moved", "pid": Int(pid), "x": x, "y": y, "held": true]
    }

    private func postClick(at point: CGPoint) {
        postPointer(.mouseMoved, at: point)
        postPointer(.leftMouseDown, at: point)
        postPointer(.leftMouseUp, at: point)
    }

    private func postPointer(_ type: CGEventType, at point: CGPoint) {
        guard let event = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: point, mouseButton: .left) else { return }
        event.post(tap: .cghidEventTap)
    }

    private func releaseDrag() {
        guard let current = heldDrag else { return }
        postPointer(.leftMouseUp, at: current.point)
        heldDrag = nil
    }

    private func attribute(_ element: AXUIElement, _ name: CFString) -> Any? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, name, &value) == .success else { return nil }
        return value
    }

    private func accessibilityFrame(_ element: AXUIElement) -> CGRect? {
        guard let position = attribute(element, kAXPositionAttribute as CFString),
              let size = attribute(element, kAXSizeAttribute as CFString) else { return nil }
        let positionReference = position as CFTypeRef
        let sizeReference = size as CFTypeRef
        guard CFGetTypeID(positionReference) == AXValueGetTypeID(),
              CFGetTypeID(sizeReference) == AXValueGetTypeID() else { return nil }
        let positionValue = unsafeBitCast(positionReference, to: AXValue.self)
        let sizeValue = unsafeBitCast(sizeReference, to: AXValue.self)
        var origin = CGPoint.zero
        var dimensions = CGSize.zero
        guard AXValueGetValue(positionValue, .cgPoint, &origin),
              AXValueGetValue(sizeValue, .cgSize, &dimensions) else { return nil }
        return CGRect(origin: origin, size: dimensions)
    }

    private func sameFrame(_ first: CGRect, _ second: CGRect) -> Bool {
        abs(first.minX - second.minX) <= 0.25 &&
        abs(first.minY - second.minY) <= 0.25 &&
        abs(first.width - second.width) <= 0.25 &&
        abs(first.height - second.height) <= 0.25
    }

    private func sameBounds(_ observed: [String: Double], _ current: [String: CGFloat]) -> Bool {
        ["X", "Y", "Width", "Height"].allSatisfy { key in
            guard let left = observed[key], let right = current[key] else { return false }
            return abs(left - Double(right)) <= 0.25
        }
    }

    private func number(_ value: Any?) -> Double? { (value as? NSNumber)?.doubleValue }
    private func int32(_ value: Any?) -> Int32? { (value as? NSNumber)?.int32Value }
    private func uint32(_ value: Any?) -> UInt32? { (value as? NSNumber)?.uint32Value }
}

@main
struct NativeUIHelper {
    static func main() async {
        switch Array(CommandLine.arguments.dropFirst()) {
        case ["--help"]:
            print("Usage: verify-ui-helper [--help | --version | --preflight | --await-unlock | --serve-files DIRECTORY | --request DIRECTORY REQUEST.json]\nWithout arguments, read JSON-line requests from stdin and return JSON-line replies.\nRequest: {id: string, action: string, arguments: object}\nActions: preflight, launch_test_app, await_state, request_state, close_test_app, windows, await_window, capture, inspect, activate, activate_jev_control, resize, drag_start, drag_move, drag_end, click, key, scroll, shutdown.\nFile sessions use native directory notifications and unique response IDs.\nCapture and input use native macOS APIs. OCR is disabled. Use Jev for visual interpretation.")
            return
        case ["--version"]:
            print("prophesee-native-ui protocol=1 ocr=disabled")
            return
        case ["--preflight"]:
            exit(NativeUIService().printPreflight())
        #if NATIVE_DESKTOP_SESSION
        case ["--await-unlock"]:
            ConsoleUnlockObserver().wait()
            print("{\"console_session_state\":\"unlocked\",\"source\":\"native_distributed_notification_and_quartz_readback\"}")
            return
        case let arguments where arguments.count == 2 && arguments[0] == "--serve-files":
            do {
                try await NativeFileChannel.serve(NativeUIService(), directory: arguments[1])
            } catch {
                NativeFileChannel.recordFailure(directory: arguments[1], error: error)
                FileHandle.standardError.write(Data("Native file-session startup failed: \(error)\n".utf8))
                exit(2)
            }
            return
        case let arguments where arguments.count == 3 && arguments[0] == "--request":
            do {
                exit(try NativeFileChannel.request(directory: arguments[1], input: arguments[2]))
            } catch {
                FileHandle.standardError.write(Data("Native file request failed: \(error)\n".utf8))
                exit(2)
            }
        #endif
        case []:
            break
        default:
            FileHandle.standardError.write(Data("Invalid arguments. Use --help.\n".utf8))
            exit(2)
        }
        await NativeUIService().serve()
    }
}
