import Foundation

enum BridgeCString {
    static func string(_ pointer: UnsafePointer<CChar>?) -> String? {
        guard let pointer else {
            return nil
        }
        return String(validatingCString: pointer)
    }
}
