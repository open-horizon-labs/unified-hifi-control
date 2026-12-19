import HiPhiDJ
import SwiftUI

/// Chooses the model for music requests, follow-ups, track questions and HQPlayer
/// suggestions, and manages the downloaded Gemma file.
@MainActor
struct ModelSettingsView: View {
    @ObservedObject var session: DJSession
    @State private var confirmingDelete = false

    private var models: DJModels { session.models }

    var body: some View {
        Form {
            Section {
                Picker("Model", selection: Binding(get: { models.choice }, set: { session.chooseModel($0) })) {
                    Text(DJModelSource.appleName).tag(DJModelChoice.apple)
                    Text("\(GemmaRelease.name) on this device").tag(DJModelChoice.gemma)
                }
                .pickerStyle(.inline)
                .labelsHidden()
                if models.choice == .apple, let issue = session.dj.unavailableReason {
                    Label(issue, systemImage: "info.circle").foregroundStyle(.secondary)
                }
            } header: {
                Text("Music requests")
            } footer: {
                Text("Use this model for music requests, track questions and HQPlayer suggestions. Search, Mix and playback work without a model.")
            }

            Section {
                if let note = models.memoryNote {
                    Label(note, systemImage: "exclamationmark.triangle").foregroundStyle(.secondary)
                }
                gemma
            } header: {
                Text(GemmaRelease.name)
            } footer: {
                if models.phase == .ready {
                    Text("Gemma uses \(size(GemmaRelease.size)) of storage. Requests stay on this device.")
                } else {
                    Text("Download \(size(GemmaRelease.size)) from Hugging Face over Wi‑Fi. Keep HiPhi open until the download finishes. Gemma runs on this device.")
                }
            }
        }
        .hiPhiSurface()
        .navigationTitle("Language model")
        .navigationBarTitleDisplayMode(.inline)
        .confirmationDialog(deleteTitle + "?", isPresented: $confirmingDelete, titleVisibility: .visible) {
            Button(deleteTitle, role: .destructive) { models.delete() }
        } message: {
            Text(models.choice == .gemma && models.phase == .ready
                 ? "Music requests stop until you download it again or choose \(DJModelSource.appleName)."
                 : "You can download it again later.")
        }
    }

    @ViewBuilder private var gemma: some View {
        switch models.phase {
        case .absent:
            Button(models.hasPartial ? "Resume download" : "Download \(GemmaRelease.name)",
                   systemImage: "arrow.down.circle") { models.download() }
            if models.hasPartial { deleteButton() }
        case .checking:
            progress("Checking the file…", value: nil)
        case .waitingForWiFi:
            progress("Waiting for Wi‑Fi…", value: nil)
        case .downloading(let bytes):
            progress("\(size(bytes)) of \(size(GemmaRelease.size))",
                     value: Double(bytes) / Double(GemmaRelease.size))
        case .deleting:
            ProgressView("Deleting \(GemmaRelease.name)…")
        case .ready:
            Label("Downloaded and checked", systemImage: "checkmark.circle")
            deleteButton()
        case .failed(let message):
            Label(message, systemImage: "exclamationmark.triangle").foregroundStyle(.secondary)
            if !models.deleteFailed {
                Button(models.hasPartial ? "Resume download" : "Try again",
                       systemImage: "arrow.clockwise") { models.download() }
            }
            if models.hasPartial || models.deleteFailed { deleteButton() }
        }
    }

    private func progress(_ label: String, value: Double?) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            if let value {
                ProgressView(value: value) { Text(label).monospacedDigit() }
            } else {
                ProgressView { Text(label) }
            }
            Button(models.stopping ? "Cancelling…" : "Cancel and discard download", role: .cancel) { models.cancelDownload() }
                .disabled(models.stopping)
        }
        .accessibilityElement(children: .contain)
    }

    private var deleteTitle: String {
        models.hasPartial && !models.deleteFailed ? "Delete partial download" : "Delete \(GemmaRelease.name)"
    }

    private func deleteButton() -> some View {
        Button(role: .destructive) { confirmingDelete = true } label: { Label(deleteTitle, systemImage: "trash") }
    }

    private func size(_ bytes: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file)
    }
}
