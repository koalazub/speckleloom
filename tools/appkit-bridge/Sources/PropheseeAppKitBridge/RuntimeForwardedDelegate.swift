import AppKit

final class RuntimeForwardedDelegate: @unchecked Sendable {
    let target: any NSApplicationDelegate

    init(_ target: any NSApplicationDelegate) {
        self.target = target
    }

    func responds(to selector: Selector?) -> Bool {
        guard let selector else {
            return false
        }
        return target.responds(to: selector)
    }
}
