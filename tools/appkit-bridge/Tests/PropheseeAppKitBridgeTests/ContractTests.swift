import PropheseeAppKitContract
import Testing
@testable import PropheseeAppKitBridge

@Test
func contractValuesMatchTheRustBridge() {
    #expect(PROPHESEE_APPKIT_TERMINATION_CANCEL == 0)
    #expect(PROPHESEE_APPKIT_TERMINATION_APPROVE == 1)
    #expect(PROPHESEE_APPKIT_TERMINATION_DEFER == 2)

    #expect(PROPHESEE_APPKIT_INSTALL_INSTALLED == 0)
    #expect(PROPHESEE_APPKIT_INSTALL_ALREADY_INSTALLED == 1)
    #expect(PROPHESEE_APPKIT_INSTALL_NOT_MAIN_THREAD == 2)
    #expect(PROPHESEE_APPKIT_INSTALL_MISSING_DELEGATE == 3)
    #expect(PROPHESEE_APPKIT_INSTALL_UNEXPECTED_FAILURE == 4)
    #expect(PROPHESEE_APPKIT_INSTALL_DELEGATE_CONFLICT == 5)

    #expect(PROPHESEE_APPKIT_REPLY_REPLIED == 0)
    #expect(PROPHESEE_APPKIT_REPLY_NO_BRIDGE == 1)
    #expect(PROPHESEE_APPKIT_REPLY_NOT_MAIN_THREAD == 2)
    #expect(PROPHESEE_APPKIT_REPLY_NO_DEFERRED_REQUEST == 3)

    #expect(PROPHESEE_APPKIT_WAKE_SCHEDULED == 0)
    #expect(PROPHESEE_APPKIT_WAKE_NO_BRIDGE == 1)

    #expect(PROPHESEE_APPKIT_USB_INSTALL_INSTALLED == 0)
    #expect(PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED == 1)
    #expect(PROPHESEE_APPKIT_USB_INSTALL_NOT_MAIN_THREAD == 2)
    #expect(PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_PORT_FAILURE == 3)
    #expect(PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_FAILURE == 4)

    #expect(PROPHESEE_APPKIT_USB_REMOVE_REMOVED == 0)
    #expect(PROPHESEE_APPKIT_USB_REMOVE_NO_WATCHER == 1)
    #expect(PROPHESEE_APPKIT_USB_REMOVE_NOT_MAIN_THREAD == 2)

    #expect(PROPHESEE_APPKIT_USB_EVENT_ATTACHED == 1)
    #expect(PROPHESEE_APPKIT_USB_EVENT_DETACHED == 2)

    #expect(PROPHESEE_APPKIT_DISPLAY_OK == 0)
    #expect(PROPHESEE_APPKIT_DISPLAY_UNAVAILABLE == 1)
    #expect(PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD == 2)
}

@Test
func bridgeStatusCodesUseTheContractConstants() {
    #expect(TerminationInstallStatus.installed.code == PROPHESEE_APPKIT_INSTALL_INSTALLED)
    #expect(TerminationInstallStatus.alreadyInstalled.code == PROPHESEE_APPKIT_INSTALL_ALREADY_INSTALLED)
    #expect(TerminationInstallStatus.notMainThread.code == PROPHESEE_APPKIT_INSTALL_NOT_MAIN_THREAD)
    #expect(TerminationInstallStatus.missingDelegate.code == PROPHESEE_APPKIT_INSTALL_MISSING_DELEGATE)
    #expect(TerminationInstallStatus.unexpectedFailure.code == PROPHESEE_APPKIT_INSTALL_UNEXPECTED_FAILURE)
    #expect(TerminationInstallStatus.delegateConflict.code == PROPHESEE_APPKIT_INSTALL_DELEGATE_CONFLICT)

    #expect(TerminationReplyStatus.replied.code == PROPHESEE_APPKIT_REPLY_REPLIED)
    #expect(TerminationReplyStatus.noBridge.code == PROPHESEE_APPKIT_REPLY_NO_BRIDGE)
    #expect(TerminationReplyStatus.notMainThread.code == PROPHESEE_APPKIT_REPLY_NOT_MAIN_THREAD)
    #expect(TerminationReplyStatus.noDeferredRequest.code == PROPHESEE_APPKIT_REPLY_NO_DEFERRED_REQUEST)

    #expect(TerminationWakeStatus.scheduled.code == PROPHESEE_APPKIT_WAKE_SCHEDULED)
    #expect(TerminationWakeStatus.noBridge.code == PROPHESEE_APPKIT_WAKE_NO_BRIDGE)

    #expect(UsbInstallStatus.installed.code == PROPHESEE_APPKIT_USB_INSTALL_INSTALLED)
    #expect(UsbInstallStatus.alreadyInstalled.code == PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED)
    #expect(UsbInstallStatus.notMainThread.code == PROPHESEE_APPKIT_USB_INSTALL_NOT_MAIN_THREAD)
    #expect(UsbInstallStatus.notificationPortFailure.code == PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_PORT_FAILURE)
    #expect(UsbInstallStatus.notificationFailure.code == PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_FAILURE)

    #expect(UsbRemoveStatus.removed.code == PROPHESEE_APPKIT_USB_REMOVE_REMOVED)
    #expect(UsbRemoveStatus.noWatcher.code == PROPHESEE_APPKIT_USB_REMOVE_NO_WATCHER)
    #expect(UsbRemoveStatus.notMainThread.code == PROPHESEE_APPKIT_USB_REMOVE_NOT_MAIN_THREAD)

    #expect(DisplayQueryStatus.ok.code == PROPHESEE_APPKIT_DISPLAY_OK)
    #expect(DisplayQueryStatus.unavailable.code == PROPHESEE_APPKIT_DISPLAY_UNAVAILABLE)
    #expect(DisplayQueryStatus.notMainThread.code == PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD)
}

@Test
func terminationDecisionCodesUseTheContractConstants() {
    #expect(TerminationDecision.cancel.code == PROPHESEE_APPKIT_TERMINATION_CANCEL)
    #expect(TerminationDecision.approve.code == PROPHESEE_APPKIT_TERMINATION_APPROVE)
    #expect(TerminationDecision.deferred.code == PROPHESEE_APPKIT_TERMINATION_DEFER)
    #expect(TerminationDecision(reply: PROPHESEE_APPKIT_TERMINATION_CANCEL) == .cancel)
    #expect(TerminationDecision(reply: PROPHESEE_APPKIT_TERMINATION_APPROVE) == .approve)
    #expect(TerminationDecision(reply: PROPHESEE_APPKIT_TERMINATION_DEFER) == .deferred)
    #expect(TerminationDecision(reply: PROPHESEE_APPKIT_TERMINATION_DEFER + 1) == nil)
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
