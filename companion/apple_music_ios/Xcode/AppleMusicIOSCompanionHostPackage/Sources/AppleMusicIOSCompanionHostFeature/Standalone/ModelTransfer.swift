import CryptoKit
import Foundation
import HiPhiDJ

/// Downloads one published file over HTTPS into `file`, hashing as it writes.
/// A partial file left by an interrupted download is hashed and resumed.
/// The owner decides whether to keep a stopped transfer's partial file.
final class ModelTransfer: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    enum Event: Sendable {
        case checking
        case waitingForWiFi
        case received(Int64)
    }

    private let source: URL
    private let file: URL
    private let expected: Int64
    private let protocolClasses: [AnyClass]?
    private let report: @Sendable (Event) -> Void
    private let queue: OperationQueue = {
        let queue = OperationQueue()
        queue.name = "com.openhorizon.uhc.dj.model-download"
        queue.maxConcurrentOperationCount = 1
        queue.qualityOfService = .utility
        return queue
    }()

    private var continuation: CheckedContinuation<String, Error>?
    private var session: URLSession?
    private var handle: FileHandle?
    private var hasher = SHA256()
    private var received: Int64 = 0
    private var offset: Int64 = 0
    private var replacingPartial = false
    private var reported: Int64 = 0
    /// The only field read off `queue`: a check of a partial file stops without waiting for its end.
    private let lock = NSLock()
    private var stopped = false
    private var cancelled: Bool { lock.withLock { stopped } }

    /// Progress is reported in steps, not for every network chunk.
    private static let reportStep: Int64 = 4 << 20

    init(source: URL, file: URL, expected: Int64, protocolClasses: [AnyClass]? = nil,
         report: @escaping @Sendable (Event) -> Void) {
        self.source = source
        self.file = file
        self.expected = expected
        self.protocolClasses = protocolClasses
        self.report = report
    }

    /// Returns the lowercase hex SHA-256 of the complete file.
    func run() async throws -> String {
        let digest = try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<String, Error>) in
                queue.addOperation { self.begin(continuation) }
            }
        } onCancel: {
            lock.withLock { stopped = true }
            queue.addOperation { self.finish(.failure(CancellationError())) }
        }
        try Task.checkCancellation()
        return digest
    }

    private func begin(_ continuation: CheckedContinuation<String, Error>) {
        self.continuation = continuation
        guard !cancelled else { return finish(.failure(CancellationError())) }
        guard Self.isHTTPS(source) else { return fail("The model download requires a secure connection.") }
        do {
            let manager = FileManager.default
            let attributes: [FileAttributeKey: Any]?
            do {
                attributes = try manager.attributesOfItem(atPath: file.path)
            } catch let error as CocoaError where error.code == .fileNoSuchFile || error.code == .fileReadNoSuchFile {
                attributes = nil
            }
            let size: Int64
            if let attributes {
                guard attributes[.type] as? FileAttributeType == .typeRegular,
                      let length = (attributes[.size] as? NSNumber)?.int64Value, length <= expected else {
                    return fail("The partial download is invalid. Delete it and try again.")
                }
                size = length
            } else {
                size = 0
            }
            if size < expected {
                let values = try file.deletingLastPathComponent().resourceValues(forKeys: [
                    .volumeAvailableCapacityForImportantUsageKey, .volumeAvailableCapacityKey
                ])
                let available = values.volumeAvailableCapacityForImportantUsage
                    ?? values.volumeAvailableCapacity.map(Int64.init)
                if let available, available < expected - size {
                    let needed = ByteCountFormatter.string(fromByteCount: expected - size, countStyle: .file)
                    return fail("Gemma 4 needs \(needed) of free space. Free up space and try again.")
                }
            }
            if size > 0 {
                report(.checking)
                let handle = try FileHandle(forUpdating: file)
                self.handle = handle
                var read: Int64 = 0
                while read < size {
                    guard !cancelled else { throw CancellationError() }
                    let count = Int(min(size - read, 8 << 20))
                    let bytes = try autoreleasepool {
                        guard let chunk = try handle.read(upToCount: count) else { return 0 }
                        hasher.update(data: chunk)
                        return chunk.count
                    }
                    guard bytes > 0 else {
                        return fail("Couldn’t read the partial download. Delete it and try again.")
                    }
                    read += Int64(bytes)
                }
            }
            offset = size
            received = size
            reported = size
            guard size < expected else { return complete() }
            guard !cancelled else { throw CancellationError() }
            let configuration = URLSessionConfiguration.ephemeral
            configuration.waitsForConnectivity = true
            configuration.allowsCellularAccess = false
            configuration.allowsExpensiveNetworkAccess = false
            configuration.allowsConstrainedNetworkAccess = false
            configuration.timeoutIntervalForRequest = 60
            configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
            configuration.urlCache = nil
            configuration.urlCredentialStorage = nil
            configuration.httpCookieStorage = nil
            configuration.httpShouldSetCookies = false
            if let protocolClasses { configuration.protocolClasses = protocolClasses }
            let session = URLSession(configuration: configuration, delegate: self, delegateQueue: queue)
            self.session = session
            session.dataTask(with: request(to: source)).resume()
        } catch {
            finish(.failure(error))
        }
    }

    private static func isHTTPS(_ url: URL) -> Bool {
        url.scheme?.lowercased() == "https" && url.host != nil && url.user == nil && url.password == nil
    }

    private func request(to url: URL) -> URLRequest {
        var request = URLRequest(url: url)
        request.httpShouldHandleCookies = false
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        if offset > 0 { request.setValue("bytes=\(offset)-", forHTTPHeaderField: "Range") }
        return request
    }

    private func complete() {
        guard received == expected else {
            return finish(.failure(DJError("The download ended early. Tap Resume to continue.")))
        }
        guard !cancelled else { return finish(.failure(CancellationError())) }
        do {
            try handle?.synchronize()
            try handle?.close()
            handle = nil
        } catch {
            return fail("Couldn’t save the model on this device. Check available storage and try again.")
        }
        let digest = hasher.finalize().map { String(format: "%02x", $0) }.joined()
        finish(.success(digest))
    }

    private func finish(_ result: Result<String, Error>) {
        guard let continuation else { return }
        self.continuation = nil
        try? handle?.close()
        handle = nil
        // Invalidating releases the session's strong reference to this delegate.
        session?.invalidateAndCancel()
        session = nil
        continuation.resume(with: cancelled ? .failure(CancellationError()) : result)
    }

    private func fail(_ message: String) {
        finish(.failure(DJError(message)))
    }

    // MARK: URLSessionDataDelegate (on `queue`)

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void) {
        guard let url = request.url, Self.isHTTPS(url), !cancelled else {
            completionHandler(nil)
            return
        }
        completionHandler(self.request(to: url))
    }

    func urlSession(_ session: URLSession, taskIsWaitingForConnectivity task: URLSessionTask) {
        guard continuation != nil, !cancelled else { return }
        report(.waitingForWiFi)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
                    completionHandler: @escaping @Sendable (URLSession.ResponseDisposition) -> Void) {
        guard continuation != nil, !cancelled else { return completionHandler(.cancel) }
        guard let http = response as? HTTPURLResponse, let url = http.url, Self.isHTTPS(url) else {
            completionHandler(.cancel)
            return fail("The model server didn’t answer over a secure connection. Try again later.")
        }
        let length: Int64
        switch http.statusCode {
        case 200 where http.value(forHTTPHeaderField: "Content-Range") == nil:
            length = expected
        case 206 where offset > 0 &&
            http.value(forHTTPHeaderField: "Content-Range")?.lowercased() == "bytes \(offset)-\(expected - 1)/\(expected)":
            length = expected - offset
        default:
            completionHandler(.cancel)
            return fail("The model server couldn’t provide the requested file (HTTP \(http.statusCode)). Try again later.")
        }
        guard http.expectedContentLength < 0 || http.expectedContentLength == length,
              (http.value(forHTTPHeaderField: "Content-Encoding")?.lowercased() ?? "identity") == "identity" else {
            completionHandler(.cancel)
            return fail("The model server offered a different file. Try again later.")
        }
        do {
            if handle == nil {
                let manager = FileManager.default
                if !manager.fileExists(atPath: file.path) {
                    guard manager.createFile(atPath: file.path, contents: nil,
                                             attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]) else {
                        throw DJError("Couldn’t create the model file.")
                    }
                }
                handle = try FileHandle(forUpdating: file)
            }
            replacingPartial = http.statusCode == 200 && offset > 0
        } catch {
            completionHandler(.cancel)
            return fail("Couldn’t save the model on this device. Check available storage and try again.")
        }
        report(.received(received))
        completionHandler(.allow)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        guard continuation != nil, !cancelled, let handle, !data.isEmpty else { return }
        let replacing = replacingPartial
        guard Int64(data.count) <= expected - (replacing ? 0 : received) else {
            return fail("The model server sent more than the published file. Try again later.")
        }
        do {
            // A server can ignore Range and then disconnect before sending any bytes.
            // Keep the resumable prefix until there are actual replacement bytes.
            if replacing {
                try handle.truncate(atOffset: 0)
                try handle.seek(toOffset: 0)
                hasher = SHA256()
                received = 0
                replacingPartial = false
            }
            try handle.write(contentsOf: data)
        } catch {
            return fail("Couldn’t save the model. Check available storage and try again.")
        }
        hasher.update(data: data)
        received += Int64(data.count)
        if replacing || received - reported >= Self.reportStep || received == expected {
            reported = received
            report(.received(received))
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard continuation != nil else { return }
        if error != nil {
            // Keep the partial file: Resume continues from it after a check.
            return finish(.failure(DJError("The download stopped. Check your Wi‑Fi and tap Resume.")))
        }
        complete()
    }
}
