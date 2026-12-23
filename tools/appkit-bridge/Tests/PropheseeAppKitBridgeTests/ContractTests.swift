import PropheseeAppKitContract
import Testing
@testable import PropheseeAppKitBridge

@Test
func bridgeStatusCodesUseTheContractConstants() {
    #expect(UsbInstallStatus.installed.code == PROPHESEE_APPKIT_USB_INSTALL_INSTALLED)
    #expect(UsbInstallStatus.alreadyInstalled.code == PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED)
    #expect(UsbInstallStatus.notMainThread.code == PROPHESEE_APPKIT_USB_INSTALL_NOT_MAIN_THREAD)
    #expect(UsbInstallStatus.notificationPortFailure.code == PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_PORT_FAILURE)
    #expect(UsbInstallStatus.notificationFailure.code == PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_FAILURE)
    #expect(UsbInstallStatus.hotplugPipeFailure.code == PROPHESEE_APPKIT_USB_INSTALL_HOTPLUG_PIPE_FAILURE)

    #expect(UsbRemoveStatus.removed.code == PROPHESEE_APPKIT_USB_REMOVE_REMOVED)
    #expect(UsbRemoveStatus.noWatcher.code == PROPHESEE_APPKIT_USB_REMOVE_NO_WATCHER)
    #expect(UsbRemoveStatus.notMainThread.code == PROPHESEE_APPKIT_USB_REMOVE_NOT_MAIN_THREAD)

    #expect(DisplayQueryStatus.ok.code == PROPHESEE_APPKIT_DISPLAY_OK)
    #expect(DisplayQueryStatus.unavailable.code == PROPHESEE_APPKIT_DISPLAY_UNAVAILABLE)
    #expect(DisplayQueryStatus.notMainThread.code == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
    #expect(DisplayQueryStatus.invalidArgument.code == PROPHESEE_APPKIT_DISPLAY_INVALID_ARGUMENT)
    #expect(DisplayQueryStatus.noDisplayTarget.code == PROPHESEE_APPKIT_DISPLAY_NO_TARGET)
}

@Test
func usbEventCodesUseTheContractConstants() {
    #expect(UsbWatcherEvent.attached.code == PROPHESEE_APPKIT_USB_EVENT_ATTACHED)
    #expect(UsbWatcherEvent.detached.code == PROPHESEE_APPKIT_USB_EVENT_DETACHED)
}

@Test
func displayQueriesRejectNonMainThreads() async {
    let (status, fps, width, height) = await Task.detached {
        var width: UInt32 = 0
        var height: UInt32 = 0
        let status = prophesee_appkit_main_display_native_size(&width, &height)
        let fps = prophesee_appkit_main_display_max_fps()
        return (status, fps, width, height)
    }.value
    #expect(status == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
    #expect(fps == 0)
    #expect(width == 0)
    #expect(height == 0)
}

@Test
func displayNumericClampsWithoutTrapping() {
    #expect(DisplayNumeric.clampedFramesPerSecond(480) == 240)
    #expect(DisplayNumeric.clampedFramesPerSecond(120) == 120)
    #expect(DisplayNumeric.clampedFramesPerSecond(0) == nil)
    #expect(DisplayNumeric.clampedFramesPerSecond(-60) == nil)
    #expect(DisplayNumeric.clampedDimension(1.4) == 1)
    #expect(DisplayNumeric.clampedDimension(0) == nil)
    #expect(DisplayNumeric.clampedDimension(-1) == nil)
    #expect(DisplayNumeric.clampedDimension(.nan) == nil)
    #expect(DisplayNumeric.clampedDimension(.infinity) == nil)
    #expect(DisplayNumeric.clampedDimension(1e30) == UInt32.max)
    #expect(DisplayNumeric.scaledPixels(points: 1e30, scale: 2) == UInt32.max)
    #expect(DisplayNumeric.scaledPixels(points: 10, scale: 0) == nil)
}

@Test
func displayCapabilityResolutionClampsRefreshRateAndSizes() throws {
    let capabilities = try DisplayCapabilities.resolve(
        rawFramesPerSecond: 300,
        backingScale: 2,
        frameWidthPoints: 1728,
        frameHeightPoints: 1117,
        visibleWidthPoints: 1728,
        visibleHeightPoints: 1055
    ).get()
    #expect(capabilities.maximumFramesPerSecond == 240)
    #expect(capabilities.nativeSize == DisplaySize(width: 3456, height: 2234))
    #expect(capabilities.visiblePoints == DisplaySize(width: 1728, height: 1055))

    let capped = try DisplayCapabilities.resolve(
        rawFramesPerSecond: 120,
        backingScale: 2,
        frameWidthPoints: 100,
        frameHeightPoints: 100,
        visibleWidthPoints: 100,
        visibleHeightPoints: 100
    ).get()
    #expect(capped.maximumFramesPerSecond == 120)
    #expect(throws: DisplayQueryError.unavailable) {
        try DisplayCapabilities.resolve(
            rawFramesPerSecond: 0,
            backingScale: 2,
            frameWidthPoints: 100,
            frameHeightPoints: 100,
            visibleWidthPoints: 100,
            visibleHeightPoints: 100
        ).get()
    }
    #expect(throws: DisplayQueryError.unavailable) {
        try DisplayCapabilities.resolve(
            rawFramesPerSecond: 120,
            backingScale: .nan,
            frameWidthPoints: 100,
            frameHeightPoints: 100,
            visibleWidthPoints: 100,
            visibleHeightPoints: 100
        ).get()
    }
}

@Test
func typedDisplayQueriesReturnStatusesOffMainThread() async {
    let (status, sentinel) = await Task.detached {
        var fps: UInt32 = 7
        var width: UInt32 = 7
        var height: UInt32 = 7
        var visibleWidth: UInt32 = 7
        var visibleHeight: UInt32 = 7
        let status = prophesee_appkit_primary_display_capabilities(
            &fps,
            &width,
            &height,
            &visibleWidth,
            &visibleHeight
        )
        return (status, [fps, width, height, visibleWidth, visibleHeight])
    }.value
    #expect(status == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
    #expect(sentinel == [7, 7, 7, 7, 7])
}

@Test
func systemAppearanceClassificationAndCodes() {
    #expect(SystemAppearance.classify(isDark: false, highContrast: false) == .light)
    #expect(SystemAppearance.classify(isDark: true, highContrast: false) == .dark)
    #expect(SystemAppearance.classify(isDark: false, highContrast: true) == .highContrastLight)
    #expect(SystemAppearance.classify(isDark: true, highContrast: true) == .highContrastDark)
    #expect(SystemAppearance.unknown.code == PROPHESEE_APPKIT_APPEARANCE_UNKNOWN)
    #expect(SystemAppearance.light.code == PROPHESEE_APPKIT_APPEARANCE_LIGHT)
    #expect(SystemAppearance.dark.code == PROPHESEE_APPKIT_APPEARANCE_DARK)
    #expect(SystemAppearance.highContrastLight.code == PROPHESEE_APPKIT_APPEARANCE_HIGH_CONTRAST_LIGHT)
    #expect(SystemAppearance.highContrastDark.code == PROPHESEE_APPKIT_APPEARANCE_HIGH_CONTRAST_DARK)
    #expect(SystemPreferencesChange.appearance.rawValue == UInt32(PROPHESEE_APPKIT_PREFERENCES_APPEARANCE_CHANGED))
    #expect(SystemPreferencesChange.accessibility.rawValue == UInt32(PROPHESEE_APPKIT_PREFERENCES_ACCESSIBILITY_CHANGED))
}

@Test
func systemPreferencesQueryRejectsInvalidCalls() async {
    let offMain = await Task.detached {
        var contrast: UInt32 = 0
        var motion: UInt32 = 0
        var transparency: UInt32 = 0
        var appearance: Int32 = 0
        return prophesee_appkit_system_preferences(
            &contrast,
            &motion,
            &transparency,
            &appearance
        )
    }.value
    #expect(offMain == PROPHESEE_APPKIT_PREFERENCES_NOT_MAIN_THREAD)

    let status = await Task { @MainActor in
        prophesee_appkit_system_preferences(nil, nil, nil, nil)
    }.value
    #expect(status == PROPHESEE_APPKIT_PREFERENCES_INVALID_ARGUMENT)
}

@MainActor
@Test
func systemPreferencesObserverInstallAndRemoveAreIdempotent() {
    let callback: @convention(c) (UInt32) -> Void = { _ in }
    _ = prophesee_appkit_remove_system_preferences_observer()
    #expect(prophesee_appkit_install_system_preferences_observer(callback) == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_INSTALLED)
    #expect(prophesee_appkit_install_system_preferences_observer(callback) == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_ALREADY_INSTALLED)
    #expect(prophesee_appkit_remove_system_preferences_observer() == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_REMOVED)
    #expect(prophesee_appkit_remove_system_preferences_observer() == PROPHESEE_APPKIT_PREFERENCES_OBSERVER_NO_OBSERVER)
}

@MainActor
@Test
func keepAwakeReasonValidationRejectsEmptyAndControlInput() {
    #expect(KeepAwakeReason.validated("Bench capture in progress") == "Bench capture in progress")
    #expect(KeepAwakeReason.validated("  Bench capture  ") == "Bench capture")
    #expect(KeepAwakeReason.validated("") == nil)
    #expect(KeepAwakeReason.validated(" \n\t ") == nil)
    #expect(KeepAwakeReason.validated("line\nbreak") == nil)
    #expect(KeepAwakeReason.validated(String(repeating: "a", count: 256)) != nil)
    #expect(KeepAwakeReason.validated(String(repeating: "a", count: 257)) == nil)
    let keepAwake = KeepAwakeController()
    #expect(keepAwake.acquire(reason: "", preventsDisplaySleep: true) == .invalidReason)
    #expect(keepAwake.release() == .notHeld)
}

@Test
func keepAwakeBridgeRejectsInvalidReasonAndNonMainThread() async {
    let offMain = await Task.detached {
        prophesee_appkit_keep_awake_acquire("Bench capture", 1)
    }.value
    #expect(offMain == PROPHESEE_APPKIT_KEEP_AWAKE_NOT_MAIN_THREAD)

    let invalid = await Task { @MainActor in
        prophesee_appkit_keep_awake_acquire(nil, 1)
    }.value
    #expect(invalid == PROPHESEE_APPKIT_KEEP_AWAKE_INVALID_REASON)
}

@Test
func panelRequestsValidateAndMapOutcomes() {
    #expect(OpenPanelRequest.make(canChooseFiles: 0, canChooseDirectories: 0) == nil)
    #expect(OpenPanelRequest.make(canChooseFiles: 1, canChooseDirectories: 0)?.canChooseFiles == true)
    #expect(OpenPanelRequest.make(canChooseFiles: 0, canChooseDirectories: 1)?.canChooseDirectories == true)
    #expect(OpenPanelRequest.make(canChooseFiles: 1, canChooseDirectories: 1)?.canChooseFiles == true)

    #expect(SavePanelRequest.make(suggestedFilename: nil)?.suggestedFilename == nil)
    #expect(SavePanelRequest.make(suggestedFilename: "")?.suggestedFilename == nil)
    #expect(SavePanelRequest.make(suggestedFilename: "capture.mcap")?.suggestedFilename == "capture.mcap")
    #expect(SavePanelRequest.make(suggestedFilename: "folder/capture.mcap") == nil)
    #expect(SavePanelRequest.make(suggestedFilename: "capture\n.mcap") == nil)
    #expect(SavePanelRequest.make(suggestedFilename: String(repeating: "a", count: 256)) == nil)

    #expect(PanelPolicy.completion(accepted: false, selectedPath: "/tmp/a") == .cancelled)
    #expect(PanelPolicy.completion(accepted: true, selectedPath: "/tmp/a") == .selected(path: "/tmp/a"))
    #expect(PanelPolicy.completion(accepted: true, selectedPath: nil) == .selectionMissing)
    #expect(PanelPolicy.completion(accepted: true, selectedPath: "") == .selectionMissing)
    #expect(PanelCompletion.cancelled.status.code == PROPHESEE_APPKIT_PANEL_CANCELLED)
    #expect(PanelCompletion.selected(path: "/tmp/a").status.code == PROPHESEE_APPKIT_PANEL_SELECTED)
    #expect(PanelCompletion.selectionMissing.status.code == PROPHESEE_APPKIT_PANEL_SELECTION_MISSING)
    #expect(PanelPresentationStatus.presented.code == PROPHESEE_APPKIT_PANEL_PRESENTED)
    #expect(PanelPresentationStatus.notMainThread.code == PROPHESEE_APPKIT_PANEL_NOT_MAIN_THREAD)
    #expect(PanelPresentationStatus.noWindow.code == PROPHESEE_APPKIT_PANEL_NO_WINDOW)
    #expect(PanelPresentationStatus.invalidRequest.code == PROPHESEE_APPKIT_PANEL_INVALID_REQUEST)
    #expect(PanelPresentationStatus.presentationFailure.code == PROPHESEE_APPKIT_PANEL_PRESENTATION_FAILURE)
}

private let menuCallback: @convention(c) (Int32) -> Void = { _ in }

@Test
func menuModelValidationAndModifierMapping() throws {
    let title = try NativeMenuModel.validatedTitle(" File ").get()
    #expect(title == "File")
    #expect(throws: MenuModelError.invalidTitle) {
        try NativeMenuModel.validatedTitle("   ").get()
    }
    #expect(throws: MenuModelError.invalidTitle) {
        try NativeMenuModel.validatedTitle("File\nMenu").get()
    }
    let emptyKey = try NativeMenuModel.validatedKeyEquivalent("").get()
    #expect(emptyKey == "")
    let singleKey = try NativeMenuModel.validatedKeyEquivalent("s").get()
    #expect(singleKey == "s")
    #expect(throws: MenuModelError.invalidKeyEquivalent) {
        try NativeMenuModel.validatedKeyEquivalent("save").get()
    }
    let combined = PROPHESEE_APPKIT_MENU_MODIFIER_COMMAND | PROPHESEE_APPKIT_MENU_MODIFIER_SHIFT
    let modifiers = try NativeMenuModel.validatedModifiers(combined).get()
    #expect(modifiers == combined)
    #expect(throws: MenuModelError.invalidModifiers) {
        try NativeMenuModel.validatedModifiers(0x8000).get()
    }
    let flags = NativeMenuModel.modifierFlags(
        PROPHESEE_APPKIT_MENU_MODIFIER_COMMAND |
            PROPHESEE_APPKIT_MENU_MODIFIER_OPTION
    )
    #expect(flags == [.command, .option])
}

@MainActor
@Test
func menuControllerBuildsAndDiscardsTransactionally() {
    let controller = NativeMenuController()
    #expect(controller.discard() == .notActive)
    #expect(controller.begin(callback: menuCallback) == .ok)
    #expect(controller.begin(callback: menuCallback) == .alreadyActive)
    let root = controller.addRoot(title: " Capture ")
    #expect(root.status == .ok)
    #expect(root.index == 0)
    #expect(controller.addItem(rootIndex: 0, title: "Start", keyEquivalent: "r", modifiers: PROPHESEE_APPKIT_MENU_MODIFIER_COMMAND, actionCode: 7) == .ok)
    #expect(controller.addItem(rootIndex: 0, title: nil, keyEquivalent: "", modifiers: 0, actionCode: 0) == .ok)
    #expect(controller.addItem(rootIndex: 1, title: "Missing", keyEquivalent: "", modifiers: 0, actionCode: 1) == .invalidRoot)
    #expect(controller.addItem(rootIndex: 0, title: "Bad", keyEquivalent: "", modifiers: 0, actionCode: -1) == .invalidArgument)
    #expect(controller.addItem(rootIndex: 0, title: "Bad", keyEquivalent: "xx", modifiers: 0, actionCode: 1) == .invalidArgument)
    #expect(controller.discard() == .ok)
    #expect(controller.addItem(rootIndex: 0, title: "Start", keyEquivalent: "", modifiers: 0, actionCode: 1) == .notActive)
}

@MainActor
@Test
func menuStatusCodesUseTheContractConstants() {
    #expect(MenuStatus.ok.code == PROPHESEE_APPKIT_MENU_OK)
    #expect(MenuStatus.alreadyActive.code == PROPHESEE_APPKIT_MENU_ALREADY_ACTIVE)
    #expect(MenuStatus.notActive.code == PROPHESEE_APPKIT_MENU_NOT_ACTIVE)
    #expect(MenuStatus.notMainThread.code == PROPHESEE_APPKIT_MENU_NOT_MAIN_THREAD)
    #expect(MenuStatus.invalidArgument.code == PROPHESEE_APPKIT_MENU_INVALID_ARGUMENT)
    #expect(MenuStatus.invalidRoot.code == PROPHESEE_APPKIT_MENU_INVALID_ROOT)
    #expect(MenuStatus.actionFailure.code == PROPHESEE_APPKIT_MENU_ACTION_FAILURE)
}
