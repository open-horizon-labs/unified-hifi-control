import Foundation
import HiPhiDJ
import Observation
import UIKit

enum DJModelChoice: String, CaseIterable, Identifiable {
    case apple, gemma
    var id: Self { self }
}

/// The published Gemma 4 E2B LiteRT-LM file, pinned to one Hugging Face revision.
enum GemmaRelease {
    static let name = "Gemma 4"
    static let source = URL(string: "https://huggingface.co/litert-community/gemma-4-E2B-it-litert-lm/resolve/c6a1202a829ddd234650c1adaebfa7215c935c8b/gemma-4-E2B-it.litertlm")!
    static let size: Int64 = 2_481_831_936
    static let sha256 = "3bbd6af6e175fec302cf1a0ebbbf13a0dd15a446215e20abec980042d9f27415"
    static let fileName = "gemma-4-E2B-it.litertlm"
    /// Guidance only: Google AI Edge Gallery lists E2B-class models for iPhones with 6 GB of
    /// memory. Loading is never refused; a failed load or memory pressure is reported instead.
    static let recommendedGigabytes = 6
}

/// The listener's model choice and the downloaded Gemma file. Nothing downloads,
/// loads or switches provider without a tap here.
@MainActor @Observable
final class DJModels {
    enum Phase: Equatable {
        case absent
        case checking
        case waitingForWiFi
        case downloading(Int64)
        case deleting
        case ready
        case failed(String)
    }

    private(set) var choice: DJModelChoice
    private(set) var phase = Phase.absent
    private(set) var stopping = false
    private(set) var deleteFailed = false
    /// A partial download can be resumed or deleted.
    private(set) var hasPartial = false
    /// Shown before downloading on devices below the recommended memory.
    let memoryNote: String? = {
        // iPhones report slightly less than their nominal memory.
        let gigabytes = Int((Double(ProcessInfo.processInfo.physicalMemory) / 1_073_741_824).rounded())
        guard gigabytes < GemmaRelease.recommendedGigabytes else { return nil }
        return "This device has \(gigabytes) GB of memory. \(GemmaRelease.name) is recommended for \(GemmaRelease.recommendedGigabytes) GB or more, so it may be slow or stop to free memory."
    }()
    @ObservationIgnored private var generator: GemmaGenerator?
    @ObservationIgnored private var transfer: Task<Void, Never>?
    @ObservationIgnored private var transferID = UUID()
    @ObservationIgnored private var memoryWarnings: MemoryWarningObserver?
    /// `true` when work that used the previous source must stop.
    @ObservationIgnored var onChange: @MainActor (_ interrupt: Bool) -> Void = { _ in }

    init() {
        choice = DJModelChoice(rawValue: UserDefaults.standard.string(forKey: Self.choiceKey) ?? "") ?? .apple
        if let directory = try? Self.directory() {
            let model = directory.appendingPathComponent(GemmaRelease.fileName)
            if let identity = Self.identity(of: model),
               identity == UserDefaults.standard.string(forKey: Self.verifiedKey) {
                generator = GemmaGenerator(model: model, cache: Self.cache, name: GemmaRelease.name)
                phase = .ready
            }
            hasPartial = phase != .ready && Self.hasDownload(in: directory)
        }
        memoryWarnings = MemoryWarningObserver { [weak self] in self?.releaseMemory() }
    }

    var source: DJModelSource {
        switch choice {
        case .apple:
            return .apple
        case .gemma:
            if phase == .ready, let generator {
                return .onDevice(name: GemmaRelease.name, generator: generator)
            }
            return .unavailable(name: GemmaRelease.name,
                                reason: "Download Gemma 4 in Settings → Language model for music requests, or use Search.")
        }
    }

    func select(_ new: DJModelChoice) {
        guard new != choice else { return }
        let previous = choice
        choice = new
        UserDefaults.standard.set(new.rawValue, forKey: Self.choiceKey)
        onChange(true)
        // A model nobody uses shouldn't hold gigabytes of memory.
        if previous == .gemma { releaseMemory() }
    }

    /// Frees Gemma's memory. It loads again on the next request.
    func releaseMemory() {
        guard let generator else { return }
        Task { await generator.unload() }
    }

    func download() {
        guard transfer == nil, phase != .ready, phase != .deleting else { return }
        let id = UUID()
        transferID = id
        stopping = false
        deleteFailed = false
        phase = hasPartial ? .checking : .downloading(0)
        transfer = Task { [weak self] in await self?.fetch(id) }
    }

    func cancelDownload() {
        guard let transfer, !stopping else { return }
        stopping = true
        transfer.cancel()
    }

    func delete() {
        guard transfer == nil, phase != .deleting else { return }
        let retired = generator
        generator = nil
        phase = .deleting
        if retired != nil, choice == .gemma { onChange(true) }
        UserDefaults.standard.removeObject(forKey: Self.verifiedKey)
        Task {
            // The native engine may still be reading the model or writing its cache.
            await retired?.retire()
            var directory: URL?
            do {
                let folder = try Self.directory()
                directory = folder
                try Self.removeIfPresent(folder.appendingPathComponent(GemmaRelease.fileName))
                try Self.removeIfPresent(Self.partial(in: folder))
                try Self.removeIfPresent(Self.cache)
                hasPartial = false
                deleteFailed = false
                phase = .absent
            } catch {
                hasPartial = directory.map { Self.hasDownload(in: $0) } ?? hasPartial
                deleteFailed = true
                phase = .failed("Couldn’t delete the model files. Try deleting them again.")
            }
        }
    }

    private func update(_ event: ModelTransfer.Event, id: UUID) {
        guard id == transferID, transfer != nil, !stopping else { return }
        switch event {
        case .checking: phase = .checking
        case .waitingForWiFi: phase = .waitingForWiFi
        case .received(let bytes): phase = .downloading(bytes)
        }
    }

    private func fetch(_ id: UUID) async {
        defer {
            transfer = nil
            stopping = false
        }
        var folder: URL?
        do {
            let directory = try Self.directory()
            folder = directory
            try Task.checkCancellation()
            let model = directory.appendingPathComponent(GemmaRelease.fileName)
            var partial = Self.partial(in: directory)
            let manager = FileManager.default
            // Recover an installed file without a receipt, but never replace a resumable partial with it.
            if Self.itemExists(model), !Self.itemExists(partial) {
                try manager.moveItem(at: model, to: partial)
            }
            let job = ModelTransfer(source: GemmaRelease.source, file: partial, expected: GemmaRelease.size) { [weak self] event in
                Task { @MainActor [weak self] in self?.update(event, id: id) }
            }
            let digest = try await job.run()
            try Task.checkCancellation()
            guard digest == GemmaRelease.sha256 else {
                do {
                    try Self.removeIfPresent(partial)
                } catch {
                    throw DJError("The download didn’t match the published Gemma 4 file. Delete it before trying again.")
                }
                throw DJError("The download didn’t match the published Gemma 4 file, so it was removed. Try again.")
            }
            try Self.excludeFromBackup(&partial)
            try Self.removeIfPresent(Self.cache)
            try Self.removeIfPresent(model)
            try manager.moveItem(at: partial, to: model)
            guard let identity = Self.identity(of: model) else {
                throw DJError("Couldn’t check the saved model. Delete it and try again.")
            }
            UserDefaults.standard.set(identity, forKey: Self.verifiedKey)
            hasPartial = false
            generator = GemmaGenerator(model: model, cache: Self.cache, name: GemmaRelease.name)
            phase = .ready
            if choice == .gemma { onChange(false) }
        } catch {
            if Task.isCancelled, let folder {
                do {
                    try Self.removeIfPresent(Self.partial(in: folder))
                    try Self.removeIfPresent(folder.appendingPathComponent(GemmaRelease.fileName))
                    hasPartial = false
                    phase = .absent
                    return
                } catch {
                    hasPartial = Self.hasDownload(in: folder)
                    deleteFailed = true
                    phase = .failed("Download cancelled, but the files couldn’t be deleted. Try deleting them again.")
                    return
                }
            }
            hasPartial = folder.map { Self.hasDownload(in: $0) } ?? hasPartial
            phase = .failed((error as? DJError)?.localizedDescription ?? "Couldn’t download Gemma 4. Try again.")
        }
    }

    // MARK: Files

    private static let choiceKey = "dj.model"
    private static let verifiedKey = "dj.gemma.verified"

    private static func directory() throws -> URL {
        let base = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                               appropriateFor: nil, create: true)
        var directory = base.appendingPathComponent("Models", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
            attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication])
        try excludeFromBackup(&directory)
        return directory
    }

    private static func excludeFromBackup(_ file: inout URL) throws {
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try file.setResourceValues(values)
    }

    private static func removeIfPresent(_ file: URL) throws {
        do {
            try FileManager.default.removeItem(at: file)
        } catch let error as CocoaError where error.code == .fileNoSuchFile || error.code == .fileReadNoSuchFile {
            // Nothing to remove.
        }
    }

    private static func hasDownload(in directory: URL) -> Bool {
        itemExists(partial(in: directory)) || itemExists(directory.appendingPathComponent(GemmaRelease.fileName))
    }

    private static func itemExists(_ file: URL) -> Bool {
        (try? FileManager.default.attributesOfItem(atPath: file.path)) != nil
    }

    private static func partial(in directory: URL) -> URL {
        directory.appendingPathComponent(GemmaRelease.fileName + ".part")
    }

    /// Engine cache files belong to the downloaded model and go with it.
    private static var cache: URL {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Gemma", isDirectory: true)
    }

    /// Binds the hash check to this exact file without hashing it again on every launch.
    private static func identity(of file: URL) -> String? {
        guard let attributes = try? FileManager.default.attributesOfItem(atPath: file.path),
              attributes[.type] as? FileAttributeType == .typeRegular,
              let size = (attributes[.size] as? NSNumber)?.int64Value, size == GemmaRelease.size,
              let number = (attributes[.systemFileNumber] as? NSNumber)?.uint64Value,
              let modified = attributes[.modificationDate] as? Date else { return nil }
        return "\(GemmaRelease.sha256)|\(size)|\(number)|\(modified.timeIntervalSince1970)"
    }
}

private final class MemoryWarningObserver {
    private let token: any NSObjectProtocol

    @MainActor init(_ action: @escaping @MainActor @Sendable () -> Void) {
        token = NotificationCenter.default.addObserver(
            forName: UIApplication.didReceiveMemoryWarningNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { action() }
        }
    }

    deinit { NotificationCenter.default.removeObserver(token) }
}
