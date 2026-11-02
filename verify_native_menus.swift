// Bounded read-only native Accessibility probe for verify_nix_application.py.
// It inspects the running app's real AX menu bar, invokes the app Settings item,
// sends Cmd-comma, and reports the Settings window tree. It does not alter values.
import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(2)
}

func attr(_ element: AXUIElement, _ name: String) -> Any? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success else { return nil }
    return value
}

func elementAttr(_ element: AXUIElement, _ name: String) -> AXUIElement? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success,
          let value,
          CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
    return (value as! AXUIElement)
}

func describe(_ element: AXUIElement, depth: Int = 0, budget: inout Int) -> [[String: Any]] {
    guard depth <= 7, budget > 0 else { return [] }
    budget -= 1
    let role = attr(element, kAXRoleAttribute) as? String ?? ""
    let title = attr(element, kAXTitleAttribute) as? String ?? ""
    let label = attr(element, kAXDescriptionAttribute) as? String ?? ""
    let value = attr(element, kAXValueAttribute).map { String(describing: $0) } ?? ""
    let entry: [String: Any] = ["role": role, "title": title, "label": label, "value": value]
    var result = [entry]
    if let children = attr(element, kAXChildrenAttribute) as? [AXUIElement] {
        for child in children { result += describe(child, depth: depth + 1, budget: &budget) }
    }
    return result
}

func matching(_ element: AXUIElement, title wanted: String, budget: inout Int, depth: Int = 0) -> AXUIElement? {
    // AX applications and menus can expose cyclic/shared child graphs. Search only
    // actual menu nodes and bound depth so unrelated application nodes cannot
    // consume the budget before native menu items are reached.
    guard budget > 0, depth <= 8 else { return nil }
    budget -= 1
    let role = attr(element, kAXRoleAttribute) as? String ?? ""
    guard role == (kAXMenuRole as String) || role == (kAXMenuItemRole as String) || role == (kAXMenuBarItemRole as String) else { return nil }
    let title = attr(element, kAXTitleAttribute) as? String ?? ""
    let label = attr(element, kAXDescriptionAttribute) as? String ?? ""
    if title.localizedCaseInsensitiveCompare(wanted) == .orderedSame || label.localizedCaseInsensitiveCompare(wanted) == .orderedSame { return element }
    guard let children = attr(element, kAXChildrenAttribute) as? [AXUIElement] else { return nil }
    for child in children {
        if let found = matching(child, title: wanted, budget: &budget, depth: depth + 1) { return found }
    }
    return nil
}

func press(_ element: AXUIElement) -> AXError {
    AXUIElementPerformAction(element, kAXPressAction as CFString)
}

func windows(_ app: AXUIElement) -> [AXUIElement] {
    attr(app, kAXWindowsAttribute) as? [AXUIElement] ?? []
}

let args = Array(CommandLine.arguments.dropFirst())
guard (1...2).contains(args.count), let rawPID = pid_t(args[0]) else { fail("Usage: verify_native_menus.swift PID [quit]") }
if let session = CGSessionCopyCurrentDictionary() as? [String: Any], session["CGSSessionScreenIsLocked"] as? Bool == true {
    fail("BLOCKED: macOS screen is locked; no GUI actions attempted")
}
guard AXIsProcessTrusted() else { fail("BLOCKED: Accessibility permission is not granted; no UI actions attempted") }
let running = NSRunningApplication(processIdentifier: rawPID)
guard let running else { fail("FAILED: target PID is not a running application") }
running.activate(options: [.activateIgnoringOtherApps])
RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.5))
let app = AXUIElementCreateApplication(rawPID)
var menuBudget = 500
let menuBar = elementAttr(app, kAXMenuBarAttribute)
guard let menuBar else { fail("BLOCKED: target has no readable native Accessibility menu bar") }
let menuChildren = attr(menuBar, kAXChildrenAttribute) as? [AXUIElement] ?? []
let menuNames = menuChildren.compactMap { attr($0, kAXTitleAttribute) as? String }.filter { !$0.isEmpty }
let requiredMenus = ["Prophesee Capture", "File", "Edit", "View"]
let menusPresent = requiredMenus.allSatisfy { required in menuNames.contains { $0.localizedCaseInsensitiveCompare(required) == .orderedSame } }

var searchBudget = 500
let appMenu = menuChildren.first { (attr($0, kAXTitleAttribute) as? String) == "Prophesee Capture" }
if args.count == 2 {
    guard args[1] == "quit", let appMenu else { fail("FAILED: invalid native action or missing app menu") }
    let quitItem = matching(appMenu, title: "Quit Prophesee Capture", budget: &searchBudget)
    guard let quitItem, press(quitItem) == .success else { fail("FAILED: native Quit action could not be pressed") }
    print("{\"state\":\"PASS\",\"action\":\"native Quit\"}")
    exit(0)
}
let settingsItem = appMenu.flatMap { matching($0, title: "Settings…", budget: &searchBudget) }
let settingsMenuResult: String
if let settingsItem {
    let result = press(settingsItem)
    settingsMenuResult = result == .success ? "pressed" : "AXPress error \(result.rawValue)"
} else {
    settingsMenuResult = "not found in native app menu"
}
RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.35))
let settingsWindows = windows(app)
let settingsWindowTitles = settingsWindows.compactMap { attr($0, kAXTitleAttribute) as? String }
let settingsWindowRead = settingsWindowTitles.contains { title in
    title.localizedCaseInsensitiveContains("settings") || title.localizedCaseInsensitiveContains("preferences")
}

// Close the menu-opened Settings window so Cmd-comma must actually reopen it.
if let settingsWindow = settingsWindows.first(where: { (attr($0, kAXTitleAttribute) as? String) == "Settings" }),
   let closeButton = elementAttr(settingsWindow, kAXCloseButtonAttribute) {
    guard press(closeButton) == .success else { fail("FAILED: could not close Settings before keyboard test") }
    RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.35))
}
guard !windows(app).contains(where: { (attr($0, kAXTitleAttribute) as? String) == "Settings" }) else {
    fail("FAILED: Settings remained open, Cmd-comma reopening cannot be tested")
}
// Exercise the actual application keyboard event. Do not use screenshots or modify system settings.
running.activate(options: [.activateIgnoringOtherApps])
RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.25))
let source = CGEventSource(stateID: .hidSystemState)
guard let down = CGEvent(keyboardEventSource: source, virtualKey: 43, keyDown: true),
      let up = CGEvent(keyboardEventSource: source, virtualKey: 43, keyDown: false) else { fail("FAILED: could not construct Cmd-comma keyboard event") }
down.flags = .maskCommand
up.flags = .maskCommand
down.post(tap: .cghidEventTap)
up.post(tap: .cghidEventTap)
RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.5))
let hotkeyWindows = windows(app)
let hotkeyWindowTitles = hotkeyWindows.compactMap { attr($0, kAXTitleAttribute) as? String }
let hotkeySettingsRead = hotkeyWindowTitles.contains { title in
    title.localizedCaseInsensitiveContains("settings") || title.localizedCaseInsensitiveContains("preferences")
}
let payload: [String: Any] = [
    "state": menusPresent && settingsMenuResult == "pressed" && settingsWindowRead && hotkeySettingsRead ? "PASS" : "FAILED",
    "menus": menuNames,
    "required_menus_present": menusPresent,
    "settings_menu_action": settingsMenuResult,
    "settings_window_after_menu": settingsWindowRead,
    "settings_window_titles_after_menu": settingsWindowTitles,
    "settings_window_after_cmd_comma": hotkeySettingsRead,
    "settings_window_titles_after_cmd_comma": hotkeyWindowTitles
]
let data = try JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys])
print(String(data: data, encoding: .utf8)!)
if payload["state"] as? String != "PASS" { exit(1) }
