import AppKit
import Foundation
import PropheseeAppKitContract

enum SystemAppearance: Equatable, Sendable {
    case unknown
    case light
    case dark
    case highContrastLight
    case highContrastDark

    var code: Int32 {
        switch self {
        case .unknown:
            PROPHESEE_APPKIT_APPEARANCE_UNKNOWN
        case .light:
            PROPHESEE_APPKIT_APPEARANCE_LIGHT
        case .dark:
            PROPHESEE_APPKIT_APPEARANCE_DARK
        case .highContrastLight:
            PROPHESEE_APPKIT_APPEARANCE_HIGH_CONTRAST_LIGHT
        case .highContrastDark:
            PROPHESEE_APPKIT_APPEARANCE_HIGH_CONTRAST_DARK
        }
    }

    static func classify(isDark: Bool, highContrast: Bool) -> SystemAppearance {
        switch (isDark, highContrast) {
        case (false, false):
            .light
        case (true, false):
            .dark
        case (false, true):
            .highContrastLight
        case (true, true):
            .highContrastDark
        }
    }

    static func resolve(_ appearance: NSAppearance?) -> SystemAppearance {
        guard let appearance else {
            return .unknown
        }
        let names: [NSAppearance.Name] = [
            .accessibilityHighContrastDarkAqua,
            .accessibilityHighContrastAqua,
            .darkAqua,
            .aqua
        ]
        guard let best = appearance.bestMatch(from: names) else {
            return .unknown
        }
        switch best {
        case .accessibilityHighContrastDarkAqua:
            return .highContrastDark
        case .accessibilityHighContrastAqua:
            return .highContrastLight
        case .darkAqua:
            return .dark
        case .aqua:
            return .light
        default:
            return .unknown
        }
    }
}

struct SystemPreferencesCallbacks: Sendable {
    let callback: @convention(c) (UInt32) -> Void
}

struct SystemPreferencesSnapshot: Equatable, Sendable {
    let increaseContrast: Bool
    let reduceMotion: Bool
    let reduceTransparency: Bool
    let appearance: SystemAppearance
}

struct SystemPreferencesChange: OptionSet, Equatable, Sendable {
    let rawValue: UInt32

    static let appearance = SystemPreferencesChange(
        rawValue: UInt32(PROPHESEE_APPKIT_PREFERENCES_APPEARANCE_CHANGED)
    )
    static let accessibility = SystemPreferencesChange(
        rawValue: UInt32(PROPHESEE_APPKIT_PREFERENCES_ACCESSIBILITY_CHANGED)
    )
}

@MainActor
enum SystemPreferencesQuery {
    static func snapshot() -> SystemPreferencesSnapshot {
        let workspace = NSWorkspace.shared
        let appearance = SystemAppearance.resolve(NSApp?.effectiveAppearance)
        return SystemPreferencesSnapshot(
            increaseContrast: workspace.accessibilityDisplayShouldIncreaseContrast,
            reduceMotion: workspace.accessibilityDisplayShouldReduceMotion,
            reduceTransparency: workspace.accessibilityDisplayShouldReduceTransparency,
            appearance: appearance
        )
    }
}

@MainActor
final class SystemPreferencesObserver {
    private enum Lifecycle: Equatable {
        case active
        case stopped
    }

    private enum Observation {
        case distributed(NSObjectProtocol)
        case workspace(NSObjectProtocol)
    }

    private let emitChange: @MainActor (UInt32) -> Void
    private var observations: [Observation] = []
    private var lifecycle: Lifecycle = .active

    init(callbacks: SystemPreferencesCallbacks) {
        let callback = callbacks.callback
        self.emitChange = { code in
            callback(code)
        }
        installObservers()
    }

    init(changeHandler: @escaping @MainActor (UInt32) -> Void) {
        self.emitChange = changeHandler
        installObservers()
    }

    isolated deinit {
        stop()
    }

    private func installObservers() {
        let themeToken = DistributedNotificationCenter.default().addObserver(
            forName: Notification.Name("AppleInterfaceThemeChangedNotification"),
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else {
                    return
                }
                self.emit(.appearance)
            }
        }
        let accessibilityToken = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else {
                    return
                }
                self.emit(.accessibility)
            }
        }
        observations = [
            .distributed(themeToken),
            .workspace(accessibilityToken)
        ]
    }

    func stop() {
        guard lifecycle == .active else {
            return
        }
        lifecycle = .stopped
        for observation in observations {
            switch observation {
            case .distributed(let token):
                DistributedNotificationCenter.default().removeObserver(token)
            case .workspace(let token):
                NSWorkspace.shared.notificationCenter.removeObserver(token)
            }
        }
        observations.removeAll()
    }

    private func emit(_ change: SystemPreferencesChange) {
        guard lifecycle == .active else {
            return
        }
        emitChange(change.rawValue)
    }
}
