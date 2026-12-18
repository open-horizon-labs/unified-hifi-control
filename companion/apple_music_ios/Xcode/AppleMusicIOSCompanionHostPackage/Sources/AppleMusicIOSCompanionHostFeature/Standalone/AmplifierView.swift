import SwiftUI

struct AmplifierView: View {
    @ObservedObject var session: DJSession
    @State private var pending: Amplifiers.Device?

    var body: some View {
        List {
            if let room = session.room {
                let inventory = session.amplifiers
                let linked = inventory?.links.first { $0.zone_id == room.id }?.device_id
                Section {
                    ForEach(inventory?.devices ?? []) { device in
                        Button { pending = device } label: {
                            HStack {
                                VStack(alignment: .leading) {
                                    Text(device.name)
                                    Text(device.model).foregroundStyle(.secondary)
                                }
                                Spacer()
                                if linked == device.id { Image(systemName: "checkmark") }
                            }
                        }
                        .disabled(linked == device.id)
                    }
                    if inventory?.devices.isEmpty == true { Text("No amplifiers found. Pull to refresh.") }
                    if linked != nil {
                        Button("Unlink amplifier", role: .destructive) { Task { await session.link(nil) } }
                    }
                } header: { Text(room.name) } footer: {
                    Text("Link an amplifier to control its volume from this room. The input won’t change. Amplifier support is experimental.")
                }
                if let error = session.message { Text(error) }
                if session.busy { ProgressView() }
            } else { Text("The pinned room is unavailable.") }
        }
        .disabled(session.busy)
        .hiPhiSurface()
        .navigationTitle("Amplifier")
        .task { await session.loadAmplifiers() }
        .refreshable { await session.loadAmplifiers() }
        .confirmationDialog("Control amplifier volume from this room?", isPresented: Binding(
            get: { pending != nil }, set: { if !$0 { pending = nil } }), titleVisibility: .visible, presenting: pending) { device in
                Button("Link \(device.name)") { Task { await session.link(device.id) } }
            }
    }
}
