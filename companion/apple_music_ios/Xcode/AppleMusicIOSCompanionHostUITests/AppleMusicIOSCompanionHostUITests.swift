import XCTest
#if targetEnvironment(simulator)
import Network
import UIKit

/// The first add is acknowledged but ignored. Only an observed favorite may fill the heart.
private nonisolated final class FavoriteServer: @unchecked Sendable {
    let listener: NWListener
    private let queue = DispatchQueue(label: "test.lyrion")
    private let file = "file:///music/Seasons.flac"
    private var saved = false
    private var ignoreFirstAdd = true

    init(ready: XCTestExpectation) throws {
        let params = NWParameters.tcp
        params.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        listener = try NWListener(using: params)
        listener.stateUpdateHandler = { if case .ready = $0 { ready.fulfill() } }
        listener.newConnectionHandler = { [weak self] connection in
            guard let self else { connection.cancel(); return }
            connection.start(queue: queue)
            receive(connection, Data())
        }
        listener.start(queue: queue)
    }

    private func receive(_ connection: NWConnection, _ prior: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 8192) { [weak self] chunk, _, _, error in
            guard let self, error == nil, let chunk else { connection.cancel(); return }
            let data = prior + chunk
            guard let start = data.range(of: Data("\r\n\r\n".utf8))?.upperBound,
                  let body = try? JSONSerialization.jsonObject(with: data[start...]) as? [String: Any],
                  let params = body["params"] as? [Any], let cmd = params.last as? [Any] else {
                self.receive(connection, data)
                return
            }
            let response = self.answer(cmd)
            let payload = try! JSONSerialization.data(withJSONObject: ["id": body["id"] ?? 1, "result": response])
            let headers = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \(payload.count)\r\nConnection: close\r\n\r\n"
            connection.send(content: Data(headers.utf8) + payload, completion: .contentProcessed { _ in connection.cancel() })
        }
    }

    private func answer(_ cmd: [Any]) -> [String: Any] {
        switch cmd.first as? String {
        case "players":
            return ["count": 1, "players_loop": [["playerid": "02:00:00:00:00:01", "name": "Studio", "power": 1, "connected": 1]]]
        case "status":
            let track: [String: Any] = ["title": "Spring", "artist": "Trio", "album": "Seasons", "id": 17,
                                        "playlist index": 0, "duration": 96, "url": file]
            return ["mode": "play", "power": 1, "player_connected": 1, "playlist_tracks": 1,
                    "playlist_cur_index": 0, "playlist_loop": [track], "mixer volume": 28]
        case "songinfo":
            return ["songinfo_loop": [["id": 17], ["title": "Spring"], ["url": file]]]
        case "favorites":
            let args = cmd.compactMap { $0 as? String }
            if args == ["favorites", "exists", file] { return ["exists": saved ? 1 : 0] }
            if args == ["favorites", "add", "url:\(file)", "title:Spring"] {
                saved = !ignoreFirstAdd
                ignoreFirstAdd = false
            }
            if args == ["favorites", "delete", "url:\(file)"] { saved = false }
            return ["exists": 0]
        default: return [:]
        }
    }
}

/// Loopback only. Hold the first registration open like a Roon Server waiting
/// for Enable, then approve the new connection when the user requests it again.
private nonisolated final class ApprovalServer: @unchecked Sendable {
    let listener: NWListener
    private let queue = DispatchQueue(label: "test.approval")
    private var registrations = 0
    var hasRegistration: Bool { queue.sync { registrations > 0 } }
    private var browseLevel = 0
    private var subscription: String?
    private var volume = 32.0
    private var paused = false
    private var songs = ["Spring", "Winter"]

    private let coreID: String
    private let cover: Data?
    private let pause: XCTestExpectation?
    private let startPlayback: Bool

    init(coreID: String = "studio", cover: Data? = nil, pause: XCTestExpectation? = nil,
         startPlayback: Bool = true) throws {
        self.coreID = coreID
        self.startPlayback = startPlayback
        self.cover = cover
        self.pause = pause
        let params = NWParameters.tcp
        params.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        let ws = NWProtocolWebSocket.Options()
        ws.autoReplyPing = true
        params.defaultProtocolStack.applicationProtocols.insert(ws, at: 0)
        listener = try NWListener(using: params)
    }

    func start(ready: XCTestExpectation) {
        listener.stateUpdateHandler = { if case .ready = $0 { ready.fulfill() } }
        listener.newConnectionHandler = { [weak self] connection in
            guard let self else { connection.cancel(); return }
            connection.start(queue: queue)
            receive(connection)
            keepAlive(connection)
        }
        listener.start(queue: queue)
    }

    // As in tests/mock_servers/roon_core.rs, the Core sends a MOO request
    // before the extension's ten-second silence timeout, not a WebSocket ping.
    private func keepAlive(_ connection: NWConnection, id: Int = 1_000_000) {
        queue.asyncAfter(deadline: .now() + 3) { [weak self, weak connection] in
            guard let self, let connection, case .ready = connection.state else { return }
            let frame = "MOO/1 REQUEST com.roonlabs.ping:1/ping\nRequest-Id: \(id)\n\n"
            let context = NWConnection.ContentContext(identifier: "ping", metadata: [NWProtocolWebSocket.Metadata(opcode: .binary)])
            connection.send(content: Data(frame.utf8), contentContext: context, isComplete: true, completion: .contentProcessed { _ in })
            self.keepAlive(connection, id: id + 1)
        }
    }

    private var snapshot: String {
        guard cover != nil else { return #"{"zones":[]}"# }
        return #"""
        {"zones":[{"zone_id":"studio-1","display_name":"Study","state":"\#(paused ? "paused" : "playing")",
         "is_next_allowed":true,"is_previous_allowed":true,"is_pause_allowed":\#(!paused),
         "is_play_allowed":\#(paused),"is_seek_allowed":true,"queue_items_remaining":\#(songs.count),"queue_time_remaining":250,
         "now_playing":{"image_key":"seasons","length":231,"seek_position":71,
           "one_line":{"line1":"\#(songs[0])"},"two_line":{"line1":"\#(songs[0])","line2":"The Studio Trio"},
           "three_line":{"line1":"\#(songs[0])","line2":"The Studio Trio","line3":"Seasons"}},
         "settings":{"loop":"disabled","shuffle":false,"auto_radio":false},
         "outputs":[{"output_id":"a","zone_id":"studio-1","can_group_with_output_ids":[],
          "display_name":"Study","source_controls":null,
          "volume":{"type":"number","min":0.0,"max":100.0,"value":\#(volume),"step":1.0,"is_muted":false}}]}]}
        """#
    }

    private func publish(_ connection: NWConnection) {
        guard let subscription else { return }
        let update = snapshot.replacingOccurrences(of: "\"zones\":", with: "\"zones_changed\":")
        let frame = "MOO/1 CONTINUE Changed\n\(subscription)\nContent-Length: \(update.utf8.count)\nContent-Type: application/json\n\n\(update)"
        let context = NWConnection.ContentContext(identifier: "update", metadata: [NWProtocolWebSocket.Metadata(opcode: .binary)])
        connection.send(content: Data(frame.utf8), contentContext: context, isComplete: true, completion: .contentProcessed { _ in })
    }

    // The listener and all connections deliver callbacks on the same serial queue.
    private func receive(_ connection: NWConnection) {
        connection.receiveMessage { [weak self] data, _, _, error in
            guard let self, error == nil, let data, !data.isEmpty else { connection.cancel(); return }
            let header = String(decoding: data, as: UTF8.self).components(separatedBy: "\n")
            guard let id = header.first(where: { $0.hasPrefix("Request-Id:") }) else { connection.cancel(); return }
            let response: (String, String)?
            switch header[0] {
            case "MOO/1 REQUEST com.roonlabs.registry:1/info":
                response = ("COMPLETE Success", #"{"core_id":"\#(coreID)","display_name":"Studio Server","display_version":"2.0"}"#)
            case "MOO/1 REQUEST com.roonlabs.registry:1/register":
                registrations += 1
                response = cover != nil || registrations > 1 ? ("COMPLETE Registered", #"{"token":"test-approval"}"#) : nil
            case "MOO/1 REQUEST com.roonlabs.ping:1/ping":
                response = ("COMPLETE Success", "{}")
            case "MOO/1 REQUEST com.roonlabs.transport:2/get_zones":
                response = ("COMPLETE Success", snapshot)
            case "MOO/1 REQUEST com.roonlabs.transport:2/subscribe_zones":
                subscription = id
                response = ("CONTINUE Subscribed", snapshot)
            case "MOO/1 REQUEST com.roonlabs.transport:2/subscribe_queue":
                let items = songs.enumerated().map { index, title in
                    #"""
                    {"queue_item_id":\#(index + 1),"length":\#(index == 0 ? 231 : 210),"one_line":{"line1":"\#(title)"},
                     "two_line":{"line1":"\#(title)","line2":"The Studio Trio"},
                     "three_line":{"line1":"\#(title)","line2":"The Studio Trio","line3":"Seasons"}}
                    """#
                }
                response = ("CONTINUE Subscribed", #"{"items":[\#(items.joined(separator: ","))]}"#)
            case "MOO/1 REQUEST com.roonlabs.transport:2/unsubscribe_queue":
                response = ("COMPLETE Unsubscribed", "{}")
            case "MOO/1 REQUEST com.roonlabs.browse:1/browse":
                let body = header.last ?? ""
                if body.contains("play-key"), body.contains("studio-1") {
                    if startPlayback {
                        songs = ["Autumn"]
                        paused = false
                        publish(connection)
                    }
                    // A room update can prove playback even if browse returns another list.
                    response = ("COMPLETE Success", #"{"action":"list","list":{"level":3,"count":1,"title":"Music"}}"#)
                } else {
                    browseLevel = body.contains("song-key") ? 3 : body.contains("tracks-key") ? 2 : body.contains("library-key") ? 1 : 0
                    response = ("COMPLETE Success", #"{"action":"list","list":{"level":\#(browseLevel),"count":1,"title":"Music"}}"#)
                }
            case "MOO/1 REQUEST com.roonlabs.browse:1/load":
                let item = [
                    #"{"title":"Library","item_key":"library-key","hint":"list"}"#,
                    #"{"title":"Tracks","item_key":"tracks-key","hint":"list"}"#,
                    #"{"title":"Autumn","subtitle":"The Studio Trio, Composer","item_key":"song-key","hint":"action_list"}"#,
                    #"{"title":"Play Now","item_key":"play-key","hint":"action"}"#
                ][browseLevel]
                response = ("COMPLETE Success", #"{"offset":0,"list":{"level":\#(browseLevel),"count":1,"title":"Music"},"items":[\#(item)]}"#)
            case "MOO/1 REQUEST com.roonlabs.transport:2/control":
                if let body = header.last?.data(using: .utf8),
                   let command = try? JSONDecoder().decode([String: String].self, from: body),
                   command["control"] == "pause", command["zone_or_output_id"] == "studio-1" {
                    pause?.fulfill()
                    paused = true
                    publish(connection)
                }
                response = ("COMPLETE Success", "{}")
            case "MOO/1 REQUEST com.roonlabs.transport:2/change_volume":
                if let body = header.last?.data(using: .utf8),
                   let command = try? JSONSerialization.jsonObject(with: body) as? [String: Any],
                   command["output_id"] as? String == "a", let value = command["value"] as? Double {
                    volume = command["how"] as? String == "absolute" ? value : volume + value
                    publish(connection)
                }
                response = ("COMPLETE Success", "{}")
            case "MOO/1 REQUEST com.roonlabs.image:1/get_image":
                if let cover {
                    var frame = Data("MOO/1 COMPLETE Success\n\(id)\nContent-Length: \(cover.count)\nContent-Type: image/png\n\n".utf8)
                    frame.append(cover)
                    let context = NWConnection.ContentContext(identifier: "art", metadata: [NWProtocolWebSocket.Metadata(opcode: .binary)])
                    connection.send(content: frame, contentContext: context, isComplete: true, completion: .contentProcessed { _ in })
                }
                response = nil
            default:
                response = nil
            }
            if let (status, body) = response {
                let frame = "MOO/1 \(status)\n\(id)\nContent-Length: \(body.utf8.count)\nContent-Type: application/json\n\n\(body)"
                let context = NWConnection.ContentContext(identifier: "moo", metadata: [NWProtocolWebSocket.Metadata(opcode: .binary)])
                connection.send(content: Data(frame.utf8), contentContext: context, isComplete: true, completion: .contentProcessed { _ in })
            }
            receive(connection)
        }
    }
}
#endif

final class AppleMusicIOSCompanionHostUITests: XCTestCase {
    override func setUpWithError() throws {
        // Put setup code here. This method is called before the invocation of each test method in the class.

        // In UI tests it is usually best to stop immediately when a failure occurs.
        continueAfterFailure = false

        // In UI tests it’s important to set the initial state - such as interface orientation - required for your tests before they run. The setUp method is a good place to do this.
    }

    override func tearDownWithError() throws {
        // Put teardown code here. This method is called after the invocation of each test method in the class.
    }

    @MainActor
    func testDirectConnectionDoesNotRequirePairingOrMusicAuthorization() throws {
        #if targetEnvironment(simulator)
        let core = try ApprovalServer()
        defer { core.listener.cancel() }
        let ready = expectation(description: "Loopback Roon listening")
        core.start(ready: ready)
        wait(for: [ready], timeout: 5)
        let app = XCUIApplication()
        app.launch()
        let connect = app.buttons["Connect local players"]
        try XCTSkipUnless(connect.waitForExistence(timeout: 6), "Requires an unconfigured simulator")
        connect.tap()
        app.switches["Enter address manually"].firstMatch.switches.firstMatch.tap()
        app.switches["Roon"].firstMatch.switches.firstMatch.tap()
        let server = app.textFields["Server"]
        XCTAssertTrue(server.waitForExistence(timeout: 5))
        let port = app.textFields["Port"]
        port.doubleTap()
        port.typeText(String(try XCTUnwrap(core.listener.port).rawValue))
        server.tap()
        server.typeText("127.0.0.1")
        let form = app.navigationBars["Local network"]
        let registered = NSPredicate { _, _ in core.hasRegistration }
        let typing = XCTNSPredicateExpectation(predicate: registered, object: nil)
        typing.isInverted = true
        wait(for: [typing], timeout: 1)
        server.typeText("\n")
        wait(for: [XCTNSPredicateExpectation(predicate: registered, object: nil)], timeout: 8)
        let disconnect = app.buttons["Disconnect local players"]
        XCTAssertTrue(form.exists, "Autosave must leave the form open.")
        let done = form.buttons["Done"]
        wait(for: [XCTNSPredicateExpectation(predicate: NSPredicate(format: "enabled == true"), object: done)], timeout: 5)
        let saved = XCTAttachment(screenshot: app.screenshot())
        saved.name = "Local players after autosave"
        saved.lifetime = .keepAlways
        add(saved)
        done.tap()
        XCTAssertTrue(app.buttons["Request approval again"].waitForExistence(timeout: 8))
        XCTAssertFalse(app.buttons["Connect Apple Music"].exists)
        XCTAssertFalse(app.buttons["Apple Music"].exists)
        app.navigationBars.buttons["Local network settings"].firstMatch.tap()
        XCTAssertEqual(server.value as? String, "127.0.0.1")
        app.swipeUp()
        disconnect.tap()
        app.alerts.buttons["Cancel"].tap()
        XCTAssertTrue(form.exists)
        disconnect.tap()
        app.alerts.buttons["Disconnect"].tap()
        XCTAssertTrue(connect.waitForExistence(timeout: 5))
        #else
        throw XCTSkip("Does not modify settings on a physical device")
        #endif
    }

    #if targetEnvironment(simulator)
    @MainActor
    private func connectToLoopback(_ app: XCUIApplication, port: UInt16, hqpPort: UInt16? = nil) {
        app.buttons["Connect local players"].tap()
        app.switches["Enter address manually"].firstMatch.switches.firstMatch.tap()
        app.switches["Roon"].firstMatch.switches.firstMatch.tap()
        let field = app.textFields["Port"]
        // Enter the fixture port before the host becomes valid.
        field.doubleTap()
        field.typeText(String(port))
        XCTAssertEqual(field.value as? String, String(port))
        let server = app.textFields["Server"]
        server.tap()
        server.typeText("127.0.0.1")
        if let hqpPort {
            server.typeText("\n")
            XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 5))
            let done = app.navigationBars["Local network"].buttons["Done"]
            wait(for: [XCTNSPredicateExpectation(predicate: NSPredicate(format: "enabled == true"), object: done)], timeout: 5)
            app.swipeUp()
            app.switches["HQPlayer"].firstMatch.switches.firstMatch.tap()
            let portField = app.textFields["HQPlayer port"]
            if !portField.isHittable { app.swipeUp() }
            portField.doubleTap()
            portField.typeText(String(hqpPort))
            XCTAssertEqual(portField.value as? String, String(hqpPort))
            let host = app.textFields["HQPlayer host"]
            host.tap()
            host.typeText("127.0.0.1")
        }
        app.navigationBars["Local network"].buttons["Done"].tap()
    }

    @MainActor
    func testLikeChangesTheLMSFavoriteOnlyAfterReadback() throws {
        let ready = expectation(description: "LMS listening")
        let server = try FavoriteServer(ready: ready)
        defer { server.listener.cancel() }
        wait(for: [ready], timeout: 5)
        let app = XCUIApplication()
        app.launch()
        app.buttons["Connect local players"].tap()
        app.switches["Lyrion Music Server (LMS)"].firstMatch.switches.firstMatch.tap()
        app.textFields["Port"].doubleTap()
        app.textFields["Port"].typeText(String(try XCTUnwrap(server.listener.port).rawValue))
        app.textFields["Server"].tap()
        app.textFields["Server"].typeText("127.0.0.1")
        app.navigationBars["Local network"].buttons["Done"].tap()
        let room = app.buttons.containing(NSPredicate(format: "label BEGINSWITH 'Studio'")).firstMatch
        XCTAssertTrue(room.waitForExistence(timeout: 12))
        room.tap()
        let like = app.buttons["Add to LMS Favorites"]
        let unlike = app.buttons["Remove from LMS Favorites"]
        XCTAssertTrue(like.waitForExistence(timeout: 8))
        like.tap()
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'Check LMS Favorites'")).firstMatch.waitForExistence(timeout: 8))
        XCTAssertFalse(unlike.exists)
        XCTAssertTrue(like.waitForExistence(timeout: 5))
        like.tap()
        XCTAssertTrue(unlike.waitForExistence(timeout: 8))
        let snap = XCTAttachment(screenshot: app.screenshot())
        snap.name = "Confirmed LMS favorite"
        snap.lifetime = .keepAlways
        add(snap)
        app.buttons["Controls"].firstMatch.tap()
        XCTAssertTrue(unlike.waitForExistence(timeout: 5))
        unlike.tap()
        XCTAssertTrue(like.waitForExistence(timeout: 8))
        app.navigationBars.buttons["Local network settings"].firstMatch.tap()
        app.swipeUp()
        app.buttons["Disconnect local players"].tap()
        app.alerts.buttons["Disconnect"].tap()
    }

    @MainActor
    func testDJListeningControlsAndDetails() throws {
        let art = UIGraphicsImageRenderer(size: CGSize(width: 180, height: 180)).pngData { canvas in
            UIColor(red: 0.06, green: 0.23, blue: 0.27, alpha: 1).setFill()
            canvas.fill(CGRect(x: 0, y: 0, width: 180, height: 180))
            UIColor.systemOrange.setFill()
            canvas.cgContext.fillEllipse(in: CGRect(x: 40, y: 35, width: 118, height: 118))
            UIColor.systemIndigo.setFill()
            canvas.fill(CGRect(x: 0, y: 118, width: 180, height: 62))
            ("SEASONS" as NSString).draw(at: CGPoint(x: 12, y: 12), withAttributes: [.foregroundColor: UIColor.white, .font: UIFont.boldSystemFont(ofSize: 16)])
        }
        let pause = expectation(description: "Embedded Controls pauses the pinned Roon room")
        let core = try ApprovalServer(cover: art, pause: pause)
        defer { core.listener.cancel() }
        let ready = expectation(description: "Studio is playing")
        core.start(ready: ready)
        wait(for: [ready], timeout: 5)
        let app = XCUIApplication()
        app.launch()
        XCTAssertTrue(app.buttons["Connect local players"].waitForExistence(timeout: 10))
        connectToLoopback(app, port: try XCTUnwrap(core.listener.port).rawValue)
        let study = app.buttons.containing(NSPredicate(format: "label BEGINSWITH 'Study'")).firstMatch
        XCTAssertTrue(study.waitForExistence(timeout: 12))
        study.tap()
        let detail = app.buttons["Track details"]
        XCTAssertTrue(detail.waitForExistence(timeout: 6))
        let loaded = XCTNSPredicateExpectation(predicate: NSPredicate(format: "value == 'Album artwork'"), object: detail)
        wait(for: [loaded], timeout: 8)
        func capture(_ name: String) {
            let snap = XCTAttachment(screenshot: app.screenshot())
            snap.name = name
            snap.lifetime = .keepAlways
            add(snap)
        }
        XCTAssertFalse(app.segmentedControls.buttons["Mix"].exists)
        let field = app.descendants(matching: .any).matching(identifier: "Music request").firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        if app.buttons["More like this"].exists {
            XCTAssertTrue(app.buttons["Surprise me"].isEnabled)
            XCTAssertTrue(app.buttons["Not this"].isEnabled)
        }
        capture("DJ now playing")
        XCTAssertTrue(app.buttons["Queue"].exists)
        app.buttons["DJ feedback"].tap()
        XCTAssertTrue(app.buttons["Like in DJ"].waitForExistence(timeout: 4))
        XCTAssertFalse(app.buttons["Add to Roon Favorites"].exists)
        capture("Local feedback without Roon library")
        app.buttons["Like in DJ"].tap()
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'Liked in DJ'")).firstMatch.waitForExistence(timeout: 4))
        app.buttons["Volume up"].tap()
        XCTAssertTrue(app.buttons["Volume up"].isEnabled)
        XCTAssertTrue(app.buttons["Volume down"].isEnabled)
        detail.tap()
        XCTAssertTrue(app.navigationBars["Track details"].waitForExistence(timeout: 5))
        capture("DJ recording details")
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'Duration'")).firstMatch.exists)
        app.buttons["Done"].firstMatch.tap()
        app.buttons["Lyrics"].tap()
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'Turn on Roon library'")).firstMatch.waitForExistence(timeout: 6))
        app.buttons["Done"].firstMatch.tap()
        app.buttons["Library"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'Listen Later'")).firstMatch.waitForExistence(timeout: 5))
        XCTAssertFalse(app.buttons["Connect Apple Music"].exists)
        XCTAssertFalse(app.buttons["Apple Music"].exists)
        capture("Roon collections")
        app.buttons["Controls"].firstMatch.tap()
        XCTAssertTrue(app.buttons["Pause"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.staticTexts["No UHC server yet"].exists)
        XCTAssertFalse(app.webViews.firstMatch.exists)
        XCTAssertTrue(app.buttons["Queue"].exists)
        capture("Embedded controls")
        app.buttons["Volume up"].tap()
        XCTAssertTrue(app.buttons["Volume up"].isEnabled)
        app.buttons["Pause"].tap()
        wait(for: [pause], timeout: 6)
        XCTAssertTrue(app.buttons["Play"].waitForExistence(timeout: 8))
        app.buttons["DJ"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'Listen Later'")).firstMatch.waitForExistence(timeout: 5))
        app.navigationBars.buttons.firstMatch.tap()
        XCTAssertTrue(app.buttons["Track details"].waitForExistence(timeout: 5))
        field.tap()
        field.typeText("Something more lively than this EDM stuff. Rock maybe")
        XCTAssertTrue(app.buttons["Send request"].isEnabled)
        capture("DJ steering")
        let play = app.buttons["Play"]
        XCTAssertTrue(play.isEnabled && play.isHittable)
        XCTAssertLessThan(play.frame.maxY, field.frame.minY)
        app.buttons["Clear request"].tap()
        XCTAssertTrue(app.buttons["Dictate request"].waitForExistence(timeout: 5))
        app.buttons["Surprise me"].firstMatch.tap()
        XCTAssertTrue(app.buttons["Pause"].waitForExistence(timeout: 12))
        XCTAssertFalse(app.buttons["Continue"].exists)
        XCTAssertFalse(app.buttons["Add to end"].exists)
        XCTAssertTrue(app.staticTexts["Autumn"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'another menu'")).firstMatch.exists)
        capture("DJ surprise playback")
        app.buttons["Settings"].firstMatch.tap()
        app.buttons["DJ diagnostics"].firstMatch.tap()
        XCTAssertTrue(app.navigationBars["DJ diagnostics"].waitForExistence(timeout: 5))
        // The reply and its readback can fall below the first screen of the trace.
        app.swipeUp()
        XCTAssertTrue(app.staticTexts["Playback confirmed"].waitForExistence(timeout: 6))
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'another menu'")).firstMatch.exists)
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'Autumn is playing in Study'")).firstMatch.exists)
        capture("DJ diagnostics")
        app.buttons["Clear diagnostics"].tap()
        XCTAssertTrue(app.staticTexts["No DJ request yet"].waitForExistence(timeout: 5))
        app.buttons["DJ"].firstMatch.tap()
        app.buttons["Search music"].firstMatch.tap()
        XCTAssertTrue(app.textFields["Search catalog"].waitForExistence(timeout: 4))
        app.navigationBars.buttons.firstMatch.tap()
        app.navigationBars.buttons["Local network settings"].firstMatch.tap()
        XCTAssertTrue(app.textFields["Server"].waitForExistence(timeout: 5))
        app.swipeUp()
        app.buttons["Disconnect local players"].tap()
        app.alerts.buttons["Disconnect"].tap()
    }

    @MainActor
    func testDJWhenRoonReturnsAMenuAndPlaybackDoesNotChange() throws {
        let cover = UIGraphicsImageRenderer(size: CGSize(width: 20, height: 20)).pngData { _ in }
        let core = try ApprovalServer(cover: cover, startPlayback: false)
        defer { core.listener.cancel() }
        let ready = expectation(description: "Study is playing")
        core.start(ready: ready)
        wait(for: [ready], timeout: 5)
        let app = XCUIApplication()
        app.launch()
        XCTAssertTrue(app.buttons["Connect local players"].waitForExistence(timeout: 10))
        connectToLoopback(app, port: try XCTUnwrap(core.listener.port).rawValue)
        let study = app.buttons.containing(NSPredicate(format: "label BEGINSWITH 'Study'")).firstMatch
        XCTAssertTrue(study.waitForExistence(timeout: 12))
        study.tap()
        let surprise = app.buttons["Surprise me"].firstMatch
        XCTAssertTrue(surprise.waitForExistence(timeout: 5))
        surprise.tap()
        let notice = app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'Autumn' AND label CONTAINS 'Now Playing'")).firstMatch
        XCTAssertTrue(notice.waitForExistence(timeout: 18))
        XCTAssertFalse(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'another menu'")).firstMatch.exists)
        let diagnostics = app.buttons["DJ diagnostics"].firstMatch
        XCTAssertTrue(diagnostics.isHittable)
        XCTAssertLessThanOrEqual(diagnostics.frame.maxY, surprise.frame.minY)
        let snap = XCTAttachment(screenshot: app.screenshot())
        snap.name = "Unconfirmed playback"
        snap.lifetime = .keepAlways
        add(snap)
        app.buttons["Dismiss"].firstMatch.tap()
        XCTAssertFalse(notice.exists)
        app.navigationBars.buttons["Local network settings"].firstMatch.tap()
        app.swipeUp()
        app.buttons["Disconnect local players"].tap()
        app.alerts.buttons["Disconnect"].tap()
    }

    @MainActor
    func testHQPlayerPairingAndVerifiedControl() throws {
        let core = try ApprovalServer(cover: UIGraphicsImageRenderer(size: CGSize(width: 20, height: 20)).pngData { _ in })
        let changed = expectation(description: "HQPlayer received SetConvolution")
        let hqp = try LoopbackHQPlayer(changed: changed)
        defer { core.listener.cancel(); hqp.listener.cancel() }
        let roonReady = expectation(description: "Roon listening")
        let hqpReady = expectation(description: "HQPlayer listening")
        core.start(ready: roonReady)
        hqp.start(ready: hqpReady)
        wait(for: [roonReady, hqpReady], timeout: 5)
        let app = XCUIApplication()
        app.launch()
        connectToLoopback(app, port: try XCTUnwrap(core.listener.port).rawValue,
                          hqpPort: try XCTUnwrap(hqp.listener.port).rawValue)
        let study = app.buttons.containing(NSPredicate(format: "label BEGINSWITH 'Study'")).firstMatch
        XCTAssertTrue(study.waitForExistence(timeout: 12))
        study.tap()
        app.buttons["Controls"].firstMatch.tap()
        let pair = app.buttons["Pair HQPlayer"]
        XCTAssertTrue(pair.waitForExistence(timeout: 10), "HQPlayer commands received: \(hqp.commands)")
        XCTAssertFalse(app.buttons["HQPlayer"].exists)
        pair.tap()
        let pane = app.buttons["HQPlayer"].firstMatch
        XCTAssertTrue(pane.waitForExistence(timeout: 8))
        app.buttons["DJ"].firstMatch.tap()
        XCTAssertTrue(app.navigationBars.buttons["HQPlayer"].firstMatch.waitForExistence(timeout: 5))
        let request = app.descendants(matching: .any).matching(identifier: "Music request").firstMatch
        request.tap()
        request.typeText("Which HQPlayer filter is active?")
        app.buttons["Send request"].firstMatch.tap()
        XCTAssertTrue(app.navigationBars["HQPlayer"].waitForExistence(timeout: 8))
        app.buttons["Controls"].firstMatch.tap()
        pane.tap()
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'poly-sinc-lp'")).firstMatch.waitForExistence(timeout: 12))
        func capture(_ name: String) {
            let attachment = XCTAttachment(screenshot: app.screenshot())
            attachment.name = name
            attachment.lifetime = .keepAlways
            add(attachment)
        }
        capture("HQPlayer pipeline")
        app.buttons["Ask another model"].firstMatch.tap()
        XCTAssertTrue(app.buttons["Share settings"].firstMatch.waitForExistence(timeout: 5))
        capture("HQPlayer external model")
        app.buttons["Done"].firstMatch.tap()
        let convolution = app.switches["Convolution"].firstMatch
        if !convolution.isHittable { app.swipeUp() }
        convolution.switches.firstMatch.tap()
        wait(for: [changed], timeout: 10)
        let confirmed = XCTNSPredicateExpectation(predicate: NSPredicate(format: "value == '1'"), object: convolution)
        wait(for: [confirmed], timeout: 10)
        capture("HQPlayer processing")
        app.swipeUp()
        app.buttons["Unpair HQPlayer"].tap()
        XCTAssertTrue(pair.waitForExistence(timeout: 6))
        XCTAssertFalse(pane.exists)
        app.navigationBars.buttons["Local network settings"].firstMatch.tap()
        app.swipeUp()
        app.buttons["Disconnect local players"].tap()
        app.alerts.buttons["Disconnect"].tap()
    }

    @MainActor
    func testRoonDirectRequiresConsentAndStopsWithoutRestartingApproval() throws {
        // This Core can offer direct, but only the extension socket is listening.
        let core = try ApprovalServer(coreID: UUID().uuidString.lowercased())
        defer { core.listener.cancel() }
        let ready = expectation(description: "Loopback Roon Server")
        core.start(ready: ready)
        wait(for: [ready], timeout: 5)
        let app = XCUIApplication()
        app.launch()
        let connect = app.buttons["Connect local players"]
        try XCTSkipUnless(connect.waitForExistence(timeout: 6), "Requires an unconfigured simulator")
        connectToLoopback(app, port: try XCTUnwrap(core.listener.port).rawValue)
        let use = app.buttons["Use direct while waiting for approval"]
        let stop = app.buttons["Stop direct connection"]
        let retry = app.buttons["Request approval again"]
        XCTAssertTrue(use.waitForExistence(timeout: 10))
        XCTAssertTrue(retry.exists)
        XCTAssertFalse(stop.exists)
        use.tap()
        XCTAssertTrue(stop.waitForExistence(timeout: 8))
        XCTAssertFalse(retry.exists)
        XCTAssertFalse(use.exists)
        XCTAssertFalse(app.alerts.firstMatch.exists)

        app.navigationBars.buttons["Local network settings"].firstMatch.tap()
        let form = app.navigationBars["Local network"]
        XCTAssertTrue(form.waitForExistence(timeout: 5))
        // The Listening list underneath the modal also has a Stop button.
        func visibleStop() -> XCUIElement? {
            app.buttons.matching(identifier: "Stop direct connection")
                .allElementsBoundByIndex.first(where: \.isHittable)
        }
        if visibleStop() == nil { app.swipeUp() }
        let settingsStop = try XCTUnwrap(visibleStop())
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "We recommend enabling HiPhi DJ (iOS)")).firstMatch.exists)
        let screenshot = XCTAttachment(screenshot: app.screenshot())
        screenshot.name = "Direct Roon in Local network"
        screenshot.lifetime = .keepAlways
        add(screenshot)
        settingsStop.tap()
        XCTAssertTrue(use.waitForExistence(timeout: 8))
        XCTAssertFalse(stop.exists)
        XCTAssertTrue(retry.exists)
        XCTAssertFalse(app.alerts.firstMatch.exists)
        form.buttons["Done"].tap()

        // Only the explicit approval retry makes this Core approve a registration.
        XCTAssertTrue(retry.waitForExistence(timeout: 5))
        retry.tap()
        let approved = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "Roon is authorized")).firstMatch
        XCTAssertTrue(approved.waitForExistence(timeout: 12))
        XCTAssertFalse(use.exists)
        XCTAssertFalse(stop.exists)
        app.navigationBars.buttons["Local network settings"].firstMatch.tap()
        XCTAssertTrue(form.waitForExistence(timeout: 5))
        XCTAssertFalse(use.exists)
        XCTAssertFalse(stop.exists)
        app.swipeUp()
        app.buttons["Disconnect local players"].tap()
        app.alerts.buttons["Disconnect"].tap()
        XCTAssertTrue(connect.waitForExistence(timeout: 5))
    }

    @MainActor
    func testRoonApprovalDisappearsWhenAuthorizedWithoutRooms() throws {
        let core = try ApprovalServer()
        defer { core.listener.cancel() }
        let ready = expectation(description: "Loopback Roon Server")
        core.start(ready: ready)
        wait(for: [ready], timeout: 5)
        let port = try XCTUnwrap(core.listener.port)
        let app = XCUIApplication()
        app.launch()
        let connect = app.buttons["Connect local players"]
        try XCTSkipUnless(connect.waitForExistence(timeout: 6), "Requires an unconfigured simulator")
        connectToLoopback(app, port: port.rawValue)
        let retry = app.buttons["Request approval again"]
        XCTAssertTrue(retry.waitForExistence(timeout: 10))
        XCTAssertFalse(app.buttons["Use direct while waiting for approval"].exists)
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@ AND label CONTAINS %@ AND label CONTAINS %@",
            "Studio Server", "Settings → Extensions", "HiPhi DJ (iOS)")).firstMatch.exists)
        let result = XCTAttachment(screenshot: app.screenshot())
        result.name = "Authorize in Roon"
        result.lifetime = .keepAlways
        add(result)
        XCUIDevice.shared.press(.home)
        app.activate()
        XCTAssertTrue(retry.waitForExistence(timeout: 5))
        retry.tap()
        let approved = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "Roon is authorized")).firstMatch
        XCTAssertTrue(approved.waitForExistence(timeout: 12))
        XCTAssertFalse(retry.exists)
        app.navigationBars.buttons["Local network settings"].firstMatch.tap()
        XCTAssertTrue(app.textFields["Server"].waitForExistence(timeout: 4))
        app.swipeUp()
        app.buttons["Disconnect local players"].tap()
        app.alerts.buttons["Disconnect"].tap()
        XCTAssertTrue(connect.waitForExistence(timeout: 5))
    }
    #endif

    @MainActor
    func testRefreshAfterForceQuitWithUnavailableRoon() throws {
        #if targetEnvironment(simulator)
        let app = XCUIApplication()
        app.launch()
        let connect = app.buttons["Connect local players"]
        try XCTSkipUnless(connect.waitForExistence(timeout: 6), "Requires an unconfigured simulator")
        connectToLoopback(app, port: 1)
        let refresh = app.buttons["Refresh rooms"]
        XCTAssertTrue(refresh.waitForExistence(timeout: 8))
        app.terminate()
        app.launch()
        XCTAssertTrue(refresh.waitForExistence(timeout: 8))
        refresh.tap()
        let offline = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "Couldn’t reach Roon Server")).firstMatch
        XCTAssertTrue(offline.waitForExistence(timeout: 10))
        XCTAssertFalse(app.buttons["Request approval again"].exists)
        XCTAssertTrue(refresh.isEnabled)
        let result = XCTAttachment(screenshot: app.screenshot())
        result.name = "Roon unavailable after relaunch"
        result.lifetime = .keepAlways
        add(result)
        app.navigationBars.buttons["Local network settings"].firstMatch.tap()
        XCTAssertTrue(app.textFields["Server"].waitForExistence(timeout: 4))
        XCTAssertEqual(app.textFields["Server"].value as? String, "127.0.0.1")
        app.swipeUp()
        app.buttons["Disconnect local players"].tap()
        app.alerts.buttons["Disconnect"].tap()
        XCTAssertTrue(connect.waitForExistence(timeout: 5))
        #else
        throw XCTSkip("Does not modify settings on a physical device")
        #endif
    }

    @MainActor
    func testSelectingGemmaDoesNotStartADownload() throws {
        #if targetEnvironment(simulator)
        let app = XCUIApplication()
        app.launch()
        let settings = app.buttons["Settings"].firstMatch
        XCTAssertTrue(settings.waitForExistence(timeout: 10))
        settings.tap()
        app.buttons["Language model"].firstMatch.tap()
        let choose = app.descendants(matching: .any)["Gemma 4 on this device"].firstMatch
        XCTAssertTrue(choose.waitForExistence(timeout: 5))
        choose.tap()
        let download = app.buttons["Download Gemma 4"].firstMatch
        XCTAssertTrue(download.waitForExistence(timeout: 5))
        XCTAssertTrue(download.isEnabled)
        XCTAssertFalse(app.buttons["Cancel and discard download"].exists)
        let snap = XCTAttachment(screenshot: app.screenshot())
        snap.name = "Gemma selection"
        snap.lifetime = .keepAlways
        add(snap)
        app.descendants(matching: .any)["Apple Intelligence"].firstMatch.tap()
        #else
        throw XCTSkip("Does not modify model settings on a physical device")
        #endif
    }

    @MainActor
    func testAirPlayRoutePickerIsAvailable() throws {
        let app = XCUIApplication()
        app.launch()

        let settings = app.buttons["Settings"].firstMatch
        XCTAssertTrue(settings.waitForExistence(timeout: 10))
        settings.tap()
        XCTAssertTrue(app.descendants(matching: .any)["airPlayRoutePicker"].waitForExistence(timeout: 5))
        let snap = XCTAttachment(screenshot: app.screenshot())
        snap.name = "Player settings"
        snap.lifetime = .keepAlways
        add(snap)
        app.buttons["Music on this device"].firstMatch.tap()
        XCTAssertTrue(app.buttons["Enable Apple Music"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.buttons["Find UHC"].exists)
    }
}
