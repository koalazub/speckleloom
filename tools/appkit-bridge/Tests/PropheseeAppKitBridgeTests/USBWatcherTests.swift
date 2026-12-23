import PropheseeAppKitContract
import Synchronization
import Testing
@testable import PropheseeAppKitBridge

private let usbTestEvents = Mutex<[Int32]>([])
private let usbTestCallback: @convention(c) (Int32) -> Void = { code in
    usbTestEvents.withLock { $0.append(code) }
}

@MainActor
@Test
func usbWatcherInstallAndRemoveAreIdempotent() {
    let callback: @convention(c) (Int32) -> Void = { _ in }
    _ = prophesee_appkit_remove_usb_watcher()
    #expect(prophesee_appkit_install_usb_watcher(callback) == PROPHESEE_APPKIT_USB_INSTALL_INSTALLED)
    #expect(prophesee_appkit_install_usb_watcher(callback) == PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED)
    #expect(prophesee_appkit_remove_usb_watcher() == PROPHESEE_APPKIT_USB_REMOVE_REMOVED)
    #expect(prophesee_appkit_remove_usb_watcher() == PROPHESEE_APPKIT_USB_REMOVE_NO_WATCHER)
}

@MainActor
private func waitForUsbEvents(_ expected: [Int32]) async {
    for _ in 0..<100 {
        if usbTestEvents.withLock({ $0 }) == expected {
            return
        }
        await Task.yield()
    }
    #expect(usbTestEvents.withLock { $0 } == expected)
}

@MainActor
@Test
func existingAttachedDevicesAnnounceAsynchronouslyAndRespectLifecycle() async {
    usbTestEvents.withLock { $0.removeAll() }
    let active = UsbNotificationContext(event: .attached, callback: usbTestCallback)
    active.announceExistingDevices(count: 1)
    #expect(usbTestEvents.withLock { $0 }.isEmpty)
    await waitForUsbEvents([PROPHESEE_APPKIT_USB_EVENT_ATTACHED])

    let absent = UsbNotificationContext(event: .attached, callback: usbTestCallback)
    absent.announceExistingDevices(count: 0)
    await Task.yield()
    #expect(usbTestEvents.withLock { $0 } == [PROPHESEE_APPKIT_USB_EVENT_ATTACHED])

    usbTestEvents.withLock { $0.removeAll() }
    let stopped = UsbNotificationContext(event: .detached, callback: usbTestCallback)
    stopped.stop()
    stopped.announceExistingDevices(count: 1)
    await Task.yield()
    #expect(usbTestEvents.withLock { $0 }.isEmpty)

    let stoppedBeforeDelivery = UsbNotificationContext(
        event: .detached,
        callback: usbTestCallback
    )
    stoppedBeforeDelivery.announceExistingDevices(count: 1)
    stoppedBeforeDelivery.stop()
    await Task.yield()
    #expect(usbTestEvents.withLock { $0 }.isEmpty)
}

private let usbCoalesceEvents = Mutex<[Int32]>([])
private let usbCoalesceCallback: @convention(c) (Int32) -> Void = { code in
    usbCoalesceEvents.withLock { $0.append(code) }
}

@MainActor
@Test
func usbWatcherInstallsBothDeviceClassesForAttachAndDetachAndStopsCleanly() throws {
    #expect(UsbDeviceClass.allCases.map(\.rawValue) == ["IOUSBHostDevice", "IOUSBDevice"])
    let watcher = try UsbWatcher(callbacks: UsbWatcherCallbacks(event: { _ in }))
    #expect(watcher.installedSubscriptionCount == 4)
    watcher.stop()
    #expect(watcher.installedSubscriptionCount == 0)
    watcher.stop()
    #expect(watcher.installedSubscriptionCount == 0)
}

@MainActor
@Test
func usbNotificationBurstsCoalesceIntoOnePendingDelivery() async {
    let context = UsbNotificationContext(event: .attached, callback: usbCoalesceCallback)
    context.announceExistingDevices(count: 1)
    context.announceExistingDevices(count: 2)
    context.announceExistingDevices(count: 3)
    await Task.yield()
    await Task.yield()
    #expect(usbCoalesceEvents.withLock { $0 } == [PROPHESEE_APPKIT_USB_EVENT_ATTACHED])
}
