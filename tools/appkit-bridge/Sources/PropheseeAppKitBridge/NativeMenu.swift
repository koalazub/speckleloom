import AppKit
import Foundation
import PropheseeAppKitContract

enum MenuModelError: Error, Equatable, Sendable {
    case invalidTitle
    case invalidKeyEquivalent
    case invalidActionCode
    case invalidModifiers
}

struct MenuItemModel: Equatable, Sendable {
    enum Kind: Equatable, Sendable {
        case separator
        case action(
            title: String,
            keyEquivalent: String,
            modifiers: UInt32,
            actionCode: Int32
        )
    }

    let kind: Kind
}

struct MenuCallbacks: Sendable {
    let callback: @convention(c) (Int32) -> Void
}

struct MenuRootModel: Equatable, Sendable {
    let title: String
    var items: [MenuItemModel]
}

enum NativeMenuModel {
    static let allowedModifiers: UInt32 =
        PROPHESEE_APPKIT_MENU_MODIFIER_COMMAND |
        PROPHESEE_APPKIT_MENU_MODIFIER_SHIFT |
        PROPHESEE_APPKIT_MENU_MODIFIER_OPTION |
        PROPHESEE_APPKIT_MENU_MODIFIER_CONTROL

    static func validatedTitle(_ raw: String) -> Result<String, MenuModelError> {
        let title = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty,
              title.utf8.count <= 128,
              title.rangeOfCharacter(from: .controlCharacters) == nil else {
            return .failure(.invalidTitle)
        }
        return .success(title)
    }

    static func validatedKeyEquivalent(
        _ raw: String
    ) -> Result<String, MenuModelError> {
        if raw.isEmpty {
            return .success("")
        }
        guard raw.count == 1,
              raw.rangeOfCharacter(from: .controlCharacters) == nil else {
            return .failure(.invalidKeyEquivalent)
        }
        return .success(raw)
    }

    static func validatedModifiers(
        _ mask: UInt32
    ) -> Result<UInt32, MenuModelError> {
        guard mask & ~allowedModifiers == 0 else {
            return .failure(.invalidModifiers)
        }
        return .success(mask)
    }

    static func modifierFlags(_ mask: UInt32) -> NSEvent.ModifierFlags {
        var flags: NSEvent.ModifierFlags = []
        if mask & PROPHESEE_APPKIT_MENU_MODIFIER_COMMAND != 0 {
            flags.insert(.command)
        }
        if mask & PROPHESEE_APPKIT_MENU_MODIFIER_SHIFT != 0 {
            flags.insert(.shift)
        }
        if mask & PROPHESEE_APPKIT_MENU_MODIFIER_OPTION != 0 {
            flags.insert(.option)
        }
        if mask & PROPHESEE_APPKIT_MENU_MODIFIER_CONTROL != 0 {
            flags.insert(.control)
        }
        return flags
    }
}

struct MenuRootResult: Equatable, Sendable {
    let status: MenuStatus
    let index: Int?
}

@MainActor
final class NativeMenuController {
    private struct Builder {
        let callback: @convention(c) (Int32) -> Void
        var roots: [Int: MenuRootModel]
        var nextRootIndex: Int
    }

    private var builder: Builder?
    private var committedRouter: MenuActionRouter?

    func begin(callbacks: MenuCallbacks) -> MenuStatus {
        begin(callback: callbacks.callback)
    }

    func begin(callback: @escaping @convention(c) (Int32) -> Void) -> MenuStatus {
        guard builder == nil else {
            return .alreadyActive
        }
        builder = Builder(callback: callback, roots: [:], nextRootIndex: 0)
        return .ok
    }

    func addRoot(title: String) -> MenuRootResult {
        guard var state = builder else {
            return MenuRootResult(status: .notActive, index: nil)
        }
        let validatedTitle: String
        switch NativeMenuModel.validatedTitle(title) {
        case .success(let value):
            validatedTitle = value
        case .failure:
            return MenuRootResult(status: .invalidArgument, index: nil)
        }
        let index = state.nextRootIndex
        state.roots[index] = MenuRootModel(title: validatedTitle, items: [])
        state.nextRootIndex += 1
        builder = state
        return MenuRootResult(status: .ok, index: index)
    }

    func addItem(
        rootIndex: Int32,
        title: String?,
        keyEquivalent: String,
        modifiers: UInt32,
        actionCode: Int32
    ) -> MenuStatus {
        guard var state = builder else {
            return .notActive
        }
        guard actionCode >= 0 else {
            return .invalidArgument
        }
        let index = Int(rootIndex)
        guard var root = state.roots[index] else {
            return .invalidRoot
        }
        if actionCode == 0 {
            root.items.append(MenuItemModel(kind: .separator))
            state.roots[index] = root
            builder = state
            return .ok
        }
        guard let rawTitle = title else {
            return .invalidArgument
        }
        let validatedTitle: String
        switch NativeMenuModel.validatedTitle(rawTitle) {
        case .success(let value):
            validatedTitle = value
        case .failure:
            return .invalidArgument
        }
        let validatedKey: String
        switch NativeMenuModel.validatedKeyEquivalent(keyEquivalent) {
        case .success(let value):
            validatedKey = value
        case .failure:
            return .invalidArgument
        }
        let validatedModifiers: UInt32
        switch NativeMenuModel.validatedModifiers(modifiers) {
        case .success(let value):
            validatedModifiers = value
        case .failure:
            return .invalidArgument
        }
        root.items.append(
            MenuItemModel(
                kind: .action(
                    title: validatedTitle,
                    keyEquivalent: validatedKey,
                    modifiers: validatedModifiers,
                    actionCode: actionCode
                )
            )
        )
        state.roots[index] = root
        builder = state
        return .ok
    }

    func commit() -> MenuStatus {
        guard let state = builder else {
            return .notActive
        }
        guard let application = NSApp else {
            return .actionFailure
        }
        let orderedRoots = (0..<state.nextRootIndex).compactMap { index in
            state.roots[index]
        }
        let built = NativeMenuController.buildMainMenu(
            application: application,
            roots: orderedRoots,
            callback: state.callback
        )
        committedRouter = built.router
        builder = nil
        application.mainMenu = built.menu
        return .ok
    }

    func discard() -> MenuStatus {
        guard builder != nil else {
            return .notActive
        }
        builder = nil
        return .ok
    }

    private static func buildMainMenu(
        application: NSApplication,
        roots: [MenuRootModel],
        callback: @escaping @convention(c) (Int32) -> Void
    ) -> (menu: NSMenu, router: MenuActionRouter) {
        let router = MenuActionRouter(callback: callback)
        let mainMenu = NSMenu()
        let applicationItem = NSMenuItem()
        mainMenu.addItem(applicationItem)
        let applicationMenu = NSMenu()
        applicationItem.submenu = applicationMenu
        let applicationName = ProcessInfo.processInfo.processName
        let aboutItem = NSMenuItem(
            title: "About \(applicationName)",
            action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)),
            keyEquivalent: ""
        )
        aboutItem.target = application
        applicationMenu.addItem(aboutItem)
        applicationMenu.addItem(NSMenuItem.separator())
        let hideItem = NSMenuItem(
            title: "Hide \(applicationName)",
            action: #selector(NSApplication.hide(_:)),
            keyEquivalent: "h"
        )
        hideItem.target = application
        applicationMenu.addItem(hideItem)
        applicationMenu.addItem(NSMenuItem.separator())
        let quitItem = NSMenuItem(
            title: "Quit \(applicationName)",
            action: #selector(NSApplication.terminate(_:)),
            keyEquivalent: "q"
        )
        quitItem.target = application
        applicationMenu.addItem(quitItem)
        for root in roots {
            let rootItem = NSMenuItem(title: root.title, action: nil, keyEquivalent: "")
            let submenu = NSMenu(title: root.title)
            rootItem.submenu = submenu
            for item in root.items {
                switch item.kind {
                case .separator:
                    submenu.addItem(NSMenuItem.separator())
                case .action(let title, let keyEquivalent, let modifiers, let actionCode):
                    let menuItem = NSMenuItem(
                        title: title,
                        action: #selector(MenuActionRouter.performAction(_:)),
                        keyEquivalent: keyEquivalent
                    )
                    menuItem.keyEquivalentModifierMask = NativeMenuModel.modifierFlags(modifiers)
                    menuItem.target = router
                    menuItem.tag = Int(actionCode)
                    submenu.addItem(menuItem)
                }
            }
            mainMenu.addItem(rootItem)
        }
        return (mainMenu, router)
    }
}

@MainActor
final class MenuActionRouter: NSObject {
    private let callback: @convention(c) (Int32) -> Void

    init(callback: @escaping @convention(c) (Int32) -> Void) {
        self.callback = callback
        super.init()
    }

    @objc func performAction(_ sender: NSMenuItem) {
        callback(Int32(clamping: sender.tag))
    }
}
