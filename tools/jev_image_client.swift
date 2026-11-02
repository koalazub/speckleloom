import CoreGraphics
import CryptoKit
import Darwin
import Foundation
import ImageIO

private struct ClientFailure: Error {
    let message: String
}

@main
private struct JevImageClient {
    static let model = "jev-1.14.0"
    static let endpoint = "https://api.typesafe.ai/v1/systemone"
    static let help = """
    Usage: jev-image-client --image PATH --questions FILE.json --output RECEIPT.json
           jev-image-client --identity
           jev-image-client --help
    Questions: {"schema_version":1,"questions":[{"id":"present","type":"noul","instructions":"Is the control visible?"},{"id":"target","type":"box","instructions":"Locate the control.","presence_question":"present"}]}
    Only the explicit image is uploaded. Credentials come from TYPESAFE_API_KEY.
    Receipts preserve raw answers and confidence. No pass/fail is inferred.
    """

    static func main() async {
        let arguments = Array(CommandLine.arguments.dropFirst())
        if arguments == ["--help"] {
            print(help)
            return
        }
        if arguments == ["--identity"] || arguments == ["--version"] {
            print("{\"adapter\":\"jev-native-image-client\",\"protocol_version\":1,\"model\":\"jev-1.14.0\",\"ocr\":false}")
            return
        }
        do {
            try await run(arguments)
        } catch let failure as ClientFailure {
            FileHandle.standardError.write(Data((failure.message + "\n").utf8))
            exit(2)
        } catch {
            FileHandle.standardError.write(Data("Native Jev request failed. No acceptance result was produced.\n".utf8))
            exit(3)
        }
    }

    private static func run(_ arguments: [String]) async throws {
        guard arguments.count == 6 else { throw ClientFailure(message: help) }
        var options: [String: String] = [:]
        for index in stride(from: 0, to: arguments.count, by: 2) {
            let name = arguments[index]
            guard ["--image", "--questions", "--output"].contains(name), options[name] == nil else {
                throw ClientFailure(message: "Invalid arguments. Use --help.")
            }
            options[name] = arguments[index + 1]
        }
        guard let imagePath = options["--image"], let questionPath = options["--questions"],
              let outputPath = options["--output"],
              let credential = ProcessInfo.processInfo.environment["TYPESAFE_API_KEY"],
              !credential.isEmpty, !credential.contains("\r"), !credential.contains("\n") else {
            throw ClientFailure(message: "Required input or TYPESAFE_API_KEY is unavailable.")
        }
        let imageURL = URL(fileURLWithPath: imagePath).standardizedFileURL.resolvingSymlinksInPath()
        let questionURL = URL(fileURLWithPath: questionPath).standardizedFileURL.resolvingSymlinksInPath()
        let outputURL = URL(fileURLWithPath: outputPath).standardizedFileURL.resolvingSymlinksInPath()
        guard outputURL != imageURL, outputURL != questionURL else {
            throw ClientFailure(message: "Receipt must not overwrite an input.")
        }
        let questionData = try Data(contentsOf: questionURL)
        guard questionData.count <= 1_048_576,
              let root = try JSONSerialization.jsonObject(with: questionData) as? [String: Any],
              root["schema_version"] as? Int == 1,
              let questions = root["questions"] as? [[String: Any]],
              !questions.isEmpty, questions.count <= 64 else {
            throw ClientFailure(message: "Invalid question schema.")
        }
        var remoteQuestions: [String: Any] = [:]
        var mapping: [String: String] = [:]
        for (index, question) in questions.enumerated() {
            guard let identifier = question["id"] as? String,
                  identifier.range(of: "^[A-Za-z][A-Za-z0-9_-]{0,47}$", options: .regularExpression) != nil,
                  mapping[identifier] == nil,
                  let type = question["type"] as? String, ["noul", "box"].contains(type),
                  let instructions = question["instructions"] as? String,
                  !instructions.isEmpty, instructions.count <= 2048, !instructions.contains(credential) else {
                throw ClientFailure(message: "Invalid or duplicate question.")
            }
            if type == "box" {
                guard let presence = question["presence_question"] as? String,
                      questions.contains(where: { $0["id"] as? String == presence && $0["type"] as? String == "noul" }) else {
                    throw ClientFailure(message: "Box targeting requires a separate Noul presence question.")
                }
            }
            let remote = String(format: "q%04d", index)
            mapping[identifier] = remote
            remoteQuestions[remote] = ["type": type, "instructions": "\(instructions) Inspect only `screenshot`."]
        }
        let original = try Data(contentsOf: imageURL)
        guard original.count <= 16_777_216,
              let source = CGImageSourceCreateWithData(original as CFData, nil), CGImageSourceGetCount(source) == 1,
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceThumbnailMaxPixelSize: 1568,
                kCGImageSourceCreateThumbnailWithTransform: true
              ] as CFDictionary), image.width >= 280, image.height >= 280 else {
            throw ClientFailure(message: "Explicit image must be a bounded, single-frame image at least 280 pixels on each side.")
        }
        let encoded = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(encoded as CFMutableData, "public.jpeg" as CFString, 1, nil) else {
            throw ClientFailure(message: "Cannot prepare image.")
        }
        CGImageDestinationAddImage(destination, image, [kCGImageDestinationLossyCompressionQuality: 0.9] as CFDictionary)
        guard CGImageDestinationFinalize(destination) else { throw ClientFailure(message: "Cannot encode image.") }
        let prepared = encoded as Data
        let reference = "image-" + UUID().uuidString.lowercased()
        let requestObject: [String: Any] = [
            "model": model,
            "state": ["screenshot": reference],
            "assets": [reference: ["type": "image", "part": "control_image"]],
            "questions": remoteQuestions
        ]
        let boundary = "jev-" + UUID().uuidString.lowercased()
        var multipart = Data()
        multipart.append(Data("--\(boundary)\r\nContent-Disposition: form-data; name=\"request\"\r\nContent-Type: application/json\r\n\r\n".utf8))
        multipart.append(try JSONSerialization.data(withJSONObject: requestObject, options: [.sortedKeys]))
        multipart.append(Data("\r\n--\(boundary)\r\nContent-Disposition: form-data; name=\"control_image\"; filename=\"control.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n".utf8))
        multipart.append(prepared)
        multipart.append(Data("\r\n--\(boundary)--\r\n".utf8))
        var request = URLRequest(url: URL(string: endpoint)!, timeoutInterval: 25)
        request.httpMethod = "POST"
        request.httpBody = multipart
        request.setValue("Bearer " + credential, forHTTPHeaderField: "Authorization")
        request.setValue("multipart/form-data; boundary=" + boundary, forHTTPHeaderField: "Content-Type")
        request.setValue("true", forHTTPHeaderField: "TypeSafe-Danger-Zone-Images")
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpCookieStorage = nil
        configuration.urlCredentialStorage = nil
        let session = URLSession(configuration: configuration, delegate: NoRedirects(), delegateQueue: nil)
        defer { session.finishTasksAndInvalidate() }
        let started = ContinuousClock.now
        let (data, response) = try await session.data(for: request)
        guard data.count <= 1_048_576, data.range(of: Data(credential.utf8)) == nil,
              let http = response as? HTTPURLResponse else {
            throw ClientFailure(message: "Invalid or unsafe service response.")
        }
        let raw = try JSONSerialization.jsonObject(with: data)
        let object = raw as? [String: Any] ?? [:]
        let answers = object["answers"] as? [String: Any] ?? [:]
        var records: [[String: Any]] = []
        for question in questions {
            let identifier = question["id"] as! String
            var record = question
            record["raw"] = answers[mapping[identifier]!] ?? NSNull()
            records.append(record)
        }
        let received = http.statusCode == 200 && object["model"] as? String == model && answers.count == questions.count
        let receipt: [String: Any] = [
            "schema_version": 1, "adapter": "jev-native-image-client", "outcome": "not_scored",
            "status": received ? "received" : "unavailable", "requested_model": model,
            "http_status": http.statusCode, "question_sha256": digest(questionData),
            "image_sha256": digest(original), "prepared_sha256": digest(prepared),
            "prepared_dimensions": [image.width, image.height], "request_bytes": multipart.count,
            "response_bytes": data.count, "duration": String(describing: started.duration(to: .now)),
            "answers": records, "raw_response": raw
        ]
        try JSONSerialization.data(withJSONObject: receipt, options: [.prettyPrinted, .sortedKeys]).write(to: outputURL, options: .atomic)
        guard received else { throw ClientFailure(message: "Service result is unavailable. Inspect the saved receipt.") }
        print("Jev image response received. Receipt: " + outputURL.path)
    }

    private static func digest(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }
}

private final class NoRedirects: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}
