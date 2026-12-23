import PropheseeAppKitContract
import Testing
@testable import PropheseeAppKitBridge

@Test
func usbWatcherSubscribesToBothUsbDeviceClasses() {
    let classes = UsbDeviceClass.allCases.map(\.rawValue)
    #expect(classes == ["IOUSBHostDevice", "IOUSBDevice"])
    #expect(Set(classes).count == 2)
}

@Test
func usbHotplugPipeCoalescesWakeSignalsAndDrains() throws {
    let pipe = try UsbHotplugPipe()
    let descriptor = try pipe.descriptor().get()
    #expect(descriptor >= 0)
    pipe.signal()
    pipe.signal()
    let drained = try pipe.drain().get()
    #expect(drained == 1)
    #expect(try pipe.drain().get() == 0)
    pipe.signal()
    #expect(try pipe.drain().get() == 1)
    pipe.close()
    pipe.signal()
    #expect(throws: UsbHotplugPipeError.closed) {
        try pipe.descriptor().get()
    }
    #expect(throws: UsbHotplugPipeError.closed) {
        try pipe.drain().get()
    }
}

@MainActor
@Test
func usbNotificationContextSignalsTheHotplugPipe() throws {
    let pipe = try UsbHotplugPipe()
    let context = UsbNotificationContext(
        event: .attached,
        callback: { _ in },
        hotplugPipe: pipe
    )
    context.announceExistingDevices(count: 1)
    let signaled = try pipe.drain().get()
    #expect(signaled >= 1)
    context.stop()
    context.announceExistingDevices(count: 1)
    let quiet = try pipe.drain().get()
    #expect(quiet == 0)
}

@MainActor
@Test
func usbHotplugBridgeReportsMissingWatcherAndInvalidArguments() {
    _ = prophesee_appkit_remove_usb_watcher()
    var descriptor: Int32 = -1
    #expect(prophesee_appkit_usb_hotplug_descriptor(&descriptor) == PROPHESEE_APPKIT_USB_HOTPLUG_NO_WATCHER)
    #expect(descriptor == -1)
    #expect(prophesee_appkit_usb_hotplug_descriptor(nil) == PROPHESEE_APPKIT_USB_HOTPLUG_INVALID_ARGUMENT)
    var drained: UInt32 = 17
    #expect(prophesee_appkit_usb_hotplug_drain(&drained) == PROPHESEE_APPKIT_USB_HOTPLUG_NO_WATCHER)
    #expect(drained == 17)
    #expect(prophesee_appkit_usb_hotplug_drain(nil) == PROPHESEE_APPKIT_USB_HOTPLUG_INVALID_ARGUMENT)
}

@MainActor
@Test
func usbHotplugBridgeExposesReadDescriptorWhileInstalled() {
    _ = prophesee_appkit_remove_usb_watcher()
    let callback: @convention(c) (Int32) -> Void = { _ in }
    #expect(prophesee_appkit_install_usb_watcher(callback) == PROPHESEE_APPKIT_USB_INSTALL_INSTALLED)
    var descriptor: Int32 = -1
    #expect(prophesee_appkit_usb_hotplug_descriptor(&descriptor) == PROPHESEE_APPKIT_USB_HOTPLUG_OK)
    #expect(descriptor >= 0)
    var drained: UInt32 = 0
    #expect(prophesee_appkit_usb_hotplug_drain(&drained) == PROPHESEE_APPKIT_USB_HOTPLUG_OK)
    #expect(prophesee_appkit_remove_usb_watcher() == PROPHESEE_APPKIT_USB_REMOVE_REMOVED)
}

@Test
func usbHotplugStatusCodesUseTheContractConstants() {
    #expect(UsbHotplugStatus.ok.code == PROPHESEE_APPKIT_USB_HOTPLUG_OK)
    #expect(UsbHotplugStatus.noWatcher.code == PROPHESEE_APPKIT_USB_HOTPLUG_NO_WATCHER)
    #expect(UsbHotplugStatus.notMainThread.code == PROPHESEE_APPKIT_USB_HOTPLUG_NOT_MAIN_THREAD)
    #expect(UsbHotplugStatus.invalidArgument.code == PROPHESEE_APPKIT_USB_HOTPLUG_INVALID_ARGUMENT)
    #expect(UsbHotplugStatus.pipeFailure.code == PROPHESEE_APPKIT_USB_HOTPLUG_PIPE_FAILURE)
}
