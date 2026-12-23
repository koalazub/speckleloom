import AppKit
import Foundation

struct OpenPanelRequest: Equatable, Sendable {
    let canChooseFiles: Bool
    let canChooseDirectories: Bool

    static func make(canChooseFiles: UInt32, canChooseDirectories: UInt32) -> OpenPanelRequest? {
        let files = canChooseFiles != 0
        let directories = canChooseDirectories != 0
        guard files || directories else {
            return nil
        }
        return OpenPanelRequest(canChooseFiles: files, canChooseDirectories: directories)
    }

    private init(canChooseFiles: Bool, canChooseDirectories: Bool) {
        self.canChooseFiles = canChooseFiles
        self.canChooseDirectories = canChooseDirectories
    }
}

struct SavePanelRequest: Equatable, Sendable {
    let suggestedFilename: String?

    static func make(suggestedFilename: String?) -> SavePanelRequest? {
        guard let raw = suggestedFilename, !raw.isEmpty else {
            return SavePanelRequest(suggestedFilename: nil)
        }
        guard !raw.contains("/"),
              raw.rangeOfCharacter(from: .controlCharacters) == nil,
              raw.utf8.count <= 255 else {
            return nil
        }
        return SavePanelRequest(suggestedFilename: raw)
    }

    private init(suggestedFilename: String?) {
        self.suggestedFilename = suggestedFilename
    }
}

enum PanelCompletion: Equatable, Sendable {
    case selected(path: String)
    case cancelled
    case selectionMissing

    var status: PanelCompletionStatus {
        switch self {
        case .selected:
            .selected
        case .cancelled:
            .cancelled
        case .selectionMissing:
            .selectionMissing
        }
    }
}

enum PanelPolicy {
    static func completion(accepted: Bool, selectedPath: String?) -> PanelCompletion {
        guard accepted else {
            return .cancelled
        }
        guard let path = selectedPath, !path.isEmpty, !path.contains("\0") else {
            return .selectionMissing
        }
        return .selected(path: path)
    }
}

struct PanelCallbacks: Sendable {
    let completion: @convention(c) (Int32, UnsafePointer<CChar>?) -> Void

    init(callback: @escaping @convention(c) (Int32, UnsafePointer<CChar>?) -> Void) {
        self.completion = callback
    }
}

@MainActor
enum NativePanels {
    private enum WindowResolution {
        case appModal
        case window(NSWindow)
        case failure(PanelPresentationStatus)
    }

    static func presentOpenPanel(
        windowNumber: Int64,
        request: OpenPanelRequest,
        callbacks: PanelCallbacks
    ) -> PanelPresentationStatus {
        guard let application = NSApp else {
            return .presentationFailure
        }
        let target: NSWindow?
        switch resolveWindow(windowNumber: windowNumber, application: application) {
        case .appModal:
            target = nil
        case .window(let window):
            target = window
        case .failure(let status):
            return status
        }
        let panel = NSOpenPanel()
        panel.canChooseFiles = request.canChooseFiles
        panel.canChooseDirectories = request.canChooseDirectories
        panel.allowsMultipleSelection = false
        if let target {
            panel.beginSheetModal(for: target) { response in
                MainActor.assumeIsolated {
                    finishOpen(panel: panel, response: response, callbacks: callbacks)
                }
            }
        } else {
            panel.begin { response in
                MainActor.assumeIsolated {
                    finishOpen(panel: panel, response: response, callbacks: callbacks)
                }
            }
        }
        return .presented
    }

    static func presentSavePanel(
        windowNumber: Int64,
        request: SavePanelRequest,
        callbacks: PanelCallbacks
    ) -> PanelPresentationStatus {
        guard let application = NSApp else {
            return .presentationFailure
        }
        let target: NSWindow?
        switch resolveWindow(windowNumber: windowNumber, application: application) {
        case .appModal:
            target = nil
        case .window(let window):
            target = window
        case .failure(let status):
            return status
        }
        let panel = NSSavePanel()
        if let filename = request.suggestedFilename {
            panel.nameFieldStringValue = filename
        }
        if let target {
            panel.beginSheetModal(for: target) { response in
                MainActor.assumeIsolated {
                    finishSave(panel: panel, response: response, callbacks: callbacks)
                }
            }
        } else {
            panel.begin { response in
                MainActor.assumeIsolated {
                    finishSave(panel: panel, response: response, callbacks: callbacks)
                }
            }
        }
        return .presented
    }

    private static func resolveWindow(
        windowNumber: Int64,
        application: NSApplication
    ) -> WindowResolution {
        if windowNumber == 0 {
            return .appModal
        }
        guard windowNumber > 0,
              let number = Int(exactly: windowNumber) else {
            return .failure(.invalidRequest)
        }
        guard let window = application.window(withWindowNumber: number) else {
            return .failure(.noWindow)
        }
        return .window(window)
    }

    private static func finishOpen(
        panel: NSOpenPanel,
        response: NSApplication.ModalResponse,
        callbacks: PanelCallbacks
    ) {
        let accepted = response == .OK
        let path = accepted ? panel.url?.path : nil
        deliver(PanelPolicy.completion(accepted: accepted, selectedPath: path), callbacks: callbacks)
    }

    private static func finishSave(
        panel: NSSavePanel,
        response: NSApplication.ModalResponse,
        callbacks: PanelCallbacks
    ) {
        let accepted = response == .OK
        let path = accepted ? panel.url?.path : nil
        deliver(PanelPolicy.completion(accepted: accepted, selectedPath: path), callbacks: callbacks)
    }

    private static func deliver(_ completion: PanelCompletion, callbacks: PanelCallbacks) {
        switch completion {
        case .selected(let path):
            path.withCString { pathPointer in
                callbacks.completion(completion.status.code, pathPointer)
            }
        case .cancelled, .selectionMissing:
            callbacks.completion(completion.status.code, nil)
        }
    }
}
