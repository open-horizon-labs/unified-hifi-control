import CryptoKit
import Foundation
import Testing
@testable import AppleMusicIOSCompanionHostFeature

struct ModelTransferTests {
    @Test func resumesAtTheEndOfTheExistingFile() async throws {
        try await withPartial { file in
            let digest = try await transfer("resume", file).run()
            #expect(digest == Self.digest)
            let contents = try Data(contentsOf: file)
            #expect(contents == ModelServer.model)
        }
    }

    @Test func aValidFullResponseReplacesThePrefixWhenRangeIsIgnored() async throws {
        try await withPartial { file in
            let digest = try await transfer("full", file).run()
            #expect(digest == Self.digest)
            let contents = try Data(contentsOf: file)
            #expect(contents == ModelServer.model)
        }
    }

    @Test(arguments: ["wrong-range", "wrong-full", "encoded-full"])
    func rejectsAnIncompatibleResponseWithoutDestroyingResumeData(reply: String) async throws {
        try await withPartial { file in
            await #expect(throws: (any Error).self) { try await transfer(reply, file).run() }
            let contents = try Data(contentsOf: file)
            #expect(contents == ModelServer.prefix)
        }
    }

    @Test func cancellingBeforeTheTransferStartsDoesNotTouchTheExistingFile() async throws {
        try await withPartial { file in
            let job = transfer("resume", file)
            let task = Task {
                withUnsafeCurrentTask { $0?.cancel() }
                return try await job.run()
            }
            await #expect(throws: CancellationError.self) { try await task.value }
            let contents = try Data(contentsOf: file)
            #expect(contents == ModelServer.prefix)
        }
    }

    @Test(arguments: ["hold", "full-hold"])
    func cancellingWhileWaitingForTheBodyLeavesThePrefixForTheOwner(reply: String) async throws {
        try await withPartial { file in
            let (events, report) = AsyncStream<ModelTransfer.Event>.makeStream(bufferingPolicy: .bufferingNewest(1))
            let job = transfer(reply, file) { _ = report.yield($0) }
            let running = Task { try await job.run() }
            defer {
                running.cancel()
                report.finish()
            }
            try await withThrowingTaskGroup(of: Void.self) { group in
                group.addTask {
                    for await event in events {
                        if case .received = event { return }
                    }
                    throw URLError(.cannotDecodeContentData)
                }
                group.addTask {
                    try await Task.sleep(for: .seconds(5))
                    throw URLError(.timedOut)
                }
                defer { group.cancelAll() }
                _ = try await group.next()
            }
            running.cancel()
            await #expect(throws: CancellationError.self) { try await running.value }
            let contents = try Data(contentsOf: file)
            #expect(contents == ModelServer.prefix)
        }
    }

    @Test func aPartialSymlinkCannotOverwriteAnotherFile() async throws {
        try await withPartial { file in
            let link = file.appendingPathExtension("link")
            try FileManager.default.createSymbolicLink(at: link, withDestinationURL: file)
            await #expect(throws: (any Error).self) { try await transfer("full", link).run() }
            let contents = try Data(contentsOf: file)
            #expect(contents == ModelServer.prefix)
        }
    }

    private func transfer(_ reply: String, _ file: URL,
                          report: @escaping @Sendable (ModelTransfer.Event) -> Void = { _ in }) -> ModelTransfer {
        ModelTransfer(source: URL(string: "https://model.example.test/\(reply)")!, file: file,
                      expected: Int64(ModelServer.model.count), protocolClasses: [ModelServer.self], report: report)
    }

    private func withPartial(_ exercise: (URL) async throws -> Void) async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: directory) }
        let file = directory.appendingPathComponent("model.part")
        try ModelServer.prefix.write(to: file)
        try await exercise(file)
    }

    private static let digest = SHA256.hash(data: ModelServer.model).map { String(format: "%02x", $0) }.joined()
}

private final class ModelServer: URLProtocol, @unchecked Sendable {
    static let model = Data("published-model".utf8)
    static let prefix = Data(model.prefix(4))

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        guard let client, let url = request.url else { return }
        var status = 200
        var body = Self.model
        // Deliver headers immediately, even when the test withholds the body.
        // Without a MIME type URLSession waits for bytes to identify the response.
        var headers = ["Content-Type": "application/octet-stream", "X-Content-Type-Options": "nosniff"]
        switch url.lastPathComponent {
        case "resume", "wrong-range", "hold":
            guard request.value(forHTTPHeaderField: "Range") == "bytes=\(Self.prefix.count)-" else {
                client.urlProtocol(self, didFailWithError: URLError(.badServerResponse))
                return
            }
            status = 206
            let total = url.lastPathComponent == "wrong-range" ? Self.model.count + 1 : Self.model.count
            headers["Content-Range"] = "bytes \(Self.prefix.count)-\(Self.model.count - 1)/\(total)"
            body = Data(Self.model.dropFirst(Self.prefix.count))
        case "wrong-full": body.append(0)
        case "encoded-full": headers["Content-Encoding"] = "gzip"
        default: break
        }
        headers["Content-Length"] = String(body.count)
        let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: "HTTP/1.1", headerFields: headers)!
        client.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        if !url.lastPathComponent.hasSuffix("hold") {
            client.urlProtocol(self, didLoad: body)
            client.urlProtocolDidFinishLoading(self)
        }
    }

    override func stopLoading() {}
}
