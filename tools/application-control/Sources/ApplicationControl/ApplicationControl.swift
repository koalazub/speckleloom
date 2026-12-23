import Darwin
import Foundation

@main
struct ApplicationControl {
    @MainActor
    static func main() {
        do {
            let command = try ApplicationCommand(arguments: Array(CommandLine.arguments.dropFirst()))
            switch command {
            case .lookup(let identifier):
                print(try ApplicationWorkspace.registeredApplication(identifier: identifier).path)
            case .quit(let identifier):
                print(try ApplicationWorkspace.terminateRunningApplications(identifier: identifier))
            case .waitExit(let pids):
                print(try ApplicationWorkspace.waitForProcessExits(pids: pids))
            }
        } catch {
            FileHandle.standardError.write(Data("application-control: \(error)\n".utf8))
            exit(EXIT_FAILURE)
        }
    }
}
