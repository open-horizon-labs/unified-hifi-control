#if targetEnvironment(simulator)
import Network
import XCTest

/// Native control documents from the HQPlayer 6 corpus. A successful write has to
/// survive the adapter's next State read, not just produce an OK reply.
nonisolated final class LoopbackHQPlayer: @unchecked Sendable {
    let listener: NWListener
    private let queue = DispatchQueue(label: "test.hqplayer")
    private var convolution = 0
    private var requests: [String] = []
    var commands: [String] { queue.sync { requests } }
    let changed: XCTestExpectation

    init(changed: XCTestExpectation) throws {
        self.changed = changed
        let parameters = NWParameters.tcp
        parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        listener = try NWListener(using: parameters)
    }

    func start(ready: XCTestExpectation) {
        listener.stateUpdateHandler = { if case .ready = $0 { ready.fulfill() } }
        listener.newConnectionHandler = { [weak self] connection in
            guard let self else { connection.cancel(); return }
            connection.start(queue: queue)
            receive(connection, pending: Data())
        }
        listener.start(queue: queue)
    }

    private func receive(_ connection: NWConnection, pending: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 8192) { [weak self] data, _, done, error in
            guard let self, let data, error == nil else { connection.cancel(); return }
            var bytes = pending
            bytes.append(data)
            while let newline = bytes.firstIndex(of: 10) {
                let request = String(decoding: bytes[..<newline], as: UTF8.self)
                bytes.removeSubrange(...newline)
                let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>" + reply(request) + "\n"
                connection.send(content: Data(xml.utf8), completion: .contentProcessed { _ in })
            }
            if !done { receive(connection, pending: bytes) }
        }
    }

    private func reply(_ request: String) -> String {
        let name = request.split(separator: "<").last?.prefix { $0.isLetter } ?? ""
        requests.append(String(name))
        switch name {
        case "GetInfo": return #"<GetInfo engine="6.0.4" name="Opal" platform="Linux" product="Signalyst HQPlayer Embedded" version="6"/>"#
        case "ConfigurationGet": return #"<ConfigurationGet value="Studio"/>"#
        case "State": return #"<State state="2" mode="1" filter="1" filter1x="0" filterNx="1" shaper="1" rate="1" volume="-23.5" active_mode="1" active_rate="352800" convolution="\#(convolution)" invert="0" repeat="0" random="0" adaptive="0" filter_junk="0" matrix_profile="Speakers"/>"#
        case "Status": return #"<Status state="2" track="3" track_id="t-3" position="42" length="215" volume="-23.5" active_mode="PCM" active_filter="poly-sinc-lp" active_shaper="NS9" active_rate="352800" active_bits="24" active_channels="2" samplerate="44100" bitrate="1411" filter_junk="0" random="0" repeat="0"><metadata artist="The Studio Trio" album="Seasons" song="Spring"/></Status>"#
        case "VolumeRange": return #"<VolumeRange min="-60" max="-3" step="0.5" enabled="1" adaptive="0"/>"#
        case "GetModes": return #"<GetModes><ModesItem index="0" name="[source]" value="-1"/><ModesItem index="1" name="PCM" value="0"/><ModesItem index="2" name="SDM (DSD)" value="1"/></GetModes>"#
        case "GetRates": return #"<GetRates><RatesItem index="0" rate="0"/><RatesItem index="1" rate="352800"/></GetRates>"#
        case "GetFilters": return #"<GetFilters><FiltersItem index="0" name="none" value="0"/><FiltersItem index="1" name="poly-sinc-lp" value="1"/></GetFilters>"#
        case "GetShapers": return #"<GetShapers><ShapersItem index="0" name="none" value="0"/><ShapersItem index="1" name="NS9" value="5"/></GetShapers>"#
        case "GetJunkFilters": return #"<GetJunkFilters><JunkFiltersItem index="0" name="none" value="0"/><JunkFiltersItem index="1" name="20 kHz" value="1"/></GetJunkFilters>"#
        case "MatrixListProfiles": return #"<MatrixListProfiles><MatrixProfile index="0" name="Default"/><MatrixProfile index="1" name="Speakers"/></MatrixListProfiles>"#
        case "MatrixGetProfile": return #"<MatrixGetProfile index="1" value="Speakers"/>"#
        case "SetConvolution":
            convolution = request.contains(#"value="1""#) ? 1 : 0
            if convolution == 1 { changed.fulfill() }
            return #"<SetConvolution result="OK"/>"#
        default: return #"<\#(name) result="Error"/>"#
        }
    }
}
#endif
