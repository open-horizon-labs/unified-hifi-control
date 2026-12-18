import XCTest
@testable import HiPhiDJ

@MainActor
final class DJPerformanceTests: XCTestCase {
    private let rock = DJRecording(title: "Lonely Boy", artist: "The Black Keys")
    private let cue = "Something more lively than this edm stuff. Rock maybe"

    func testOpenerPrecedesFollowupsAndReturnsToSameBriefAfterAdvancing() async {
        let player = PerformanceRig()
        let set = DJPerformance(director: player)
        await set.request(cue, in: player.room, history: [], preferences: "EDM", player: player).value
        XCTAssertEqual(player.log, ["play Lonely Boy", "choose more", "queue Tick Tick Boom"])
        XCTAssertEqual(set.direction, "Energetic rock")
        XCTAssertEqual(set.next?.title, "Tick Tick Boom")
        player.current = player.queue.removeFirst()
        set.observe(player.room, history: [], player: player)?.cancel()
        await set.observe(player.room, history: [], player: player, force: true)?.value
        XCTAssertEqual(player.queue.first?.title, "Have Love Will Travel")
        XCTAssertEqual(player.log.filter { $0.hasPrefix("play ") }.count, 1)
        player.queue.append(player.foreign)
        await set.observe(player.room, history: [], player: player, force: true)?.value
        XCTAssertFalse(set.active)
        XCTAssertEqual(player.queue.last?.artist, "Guest")
    }

    func testOpenerCanStartWithoutGivingDJControlOfTheRestOfTheQueue() async {
        let player = PerformanceRig()
        player.keepTail = true
        player.queue = [player.foreign]
        let set = DJPerformance(director: player)
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.log, ["play Lonely Boy"])
        XCTAssertEqual(player.queue, [player.foreign])
        XCTAssertFalse(set.active)
        XCTAssertTrue(set.trace.report.contains("Playback confirmed"))
        XCTAssertFalse(set.trace.report.contains("Stopped"))
        XCTAssertTrue(set.notice?.contains(player.foreign.title) == true)
    }

    func testTroubleChoosingNextDoesNotSoundLikeTheFirstSongFailed() async {
        let player = PerformanceRig()
        let set = DJPerformance(director: player)
        player.moreError = URLError(.cannotConnectToHost)
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.log, ["play Lonely Boy", "choose more"])
        XCTAssertEqual(player.current.title, rock.title)
        XCTAssertTrue(set.notice?.contains("next") == true)
        XCTAssertFalse(set.active)
        XCTAssertTrue(set.trace.report.contains("Playback confirmed"))
        XCTAssertTrue(set.trace.report.contains(player.moreError!.localizedDescription))
    }

    func testUnexpectedReplyAfterAddingNextDoesNotStopTheSetOrDuplicateTheSong() async {
        let player = PerformanceRig()
        let set = DJPerformance(director: player)
        player.uncertainQueue = true
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.log, ["play Lonely Boy", "choose more", "queue Tick Tick Boom"])
        XCTAssertEqual(player.queue.map(\.title), ["Tick Tick Boom"])
        XCTAssertEqual(set.next?.title, "Tick Tick Boom")
        XCTAssertTrue(set.trace.report.contains("Queue confirmed"))
        XCTAssertTrue(set.trace.report.contains("Unexpected menu"))
        XCTAssertNil(set.notice)
    }

    func testPlayNowTakesOverExistingQueueButQuestionsAndPreviewsNeverWrite() async {
        let player = PerformanceRig()
        let set = DJPerformance(director: player)
        player.queue = [player.foreign]
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertNil(set.confirmation)
        XCTAssertEqual(player.log, ["play Lonely Boy", "choose more", "queue Tick Tick Boom"])
        XCTAssertEqual(player.current.title, rock.title)
        let before = player.log
        await set.request("Who produced this?", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(set.notice, "A recording credit")
        XCTAssertEqual(player.log, before)
        await set.request("Show me something quieter", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(set.preview.first?.title, "Blue")
        XCTAssertEqual(player.log, before)
        await set.request("Actually, more bluesy.", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertNil(set.confirmation)
        XCTAssertEqual(player.receivedBrief, "Energetic rock")
        XCTAssertEqual(player.current.title, "Blue")
        XCTAssertEqual(player.queue.count, 0)
    }

    func testAfterThisRespectsCurrentRecordingAndExactCountThenStopsProgramming() async {
        let player = PerformanceRig()
        let anchor = player.current
        let model = LocalDJ(direct: { _ in DJChange(direction: "Rock", count: 2) }, suggest: { _, first in
            first ? [DJRecording(title: "Lonely Boy", artist: "The Black Keys")] :
                    [DJRecording(title: "Tick Tick Boom", artist: "The Hives"),
                     DJRecording(title: "Have Love Will Travel", artist: "The Sonics")]
        })
        player.catalog = [
            DJTrack(id: "bad", title: "Lonely Boy", artist: "The Black Keys", kind: "album"),
            DJTrack(id: "right", title: "Lonely Boy", artist: "The Black Keys", kind: "track"),
            DJTrack(id: "follow", title: "Tick Tick Boom", artist: "The Hives", kind: "track"),
            DJTrack(id: "over", title: "Have Love Will Travel", artist: "The Sonics", kind: "track")
        ]
        let set = DJPerformance(model: model)
        await set.request("After this, two rock songs", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.current, anchor)
        XCTAssertEqual(player.queue.map(\.id), ["right", "follow"])
        XCTAssertFalse(set.active)
        player.current = player.queue.removeLast()
        player.queue.removeAll()
        await set.observe(player.room, history: [], player: player, force: true)?.value
        XCTAssertEqual(player.log, ["queue Lonely Boy", "queue Tick Tick Boom"])
    }

    func testRoonCreditsResolveThePerformerAndConfirmAgainstPlayerDisplay() async {
        let player = PerformanceRig()
        let credits = "Patrick Carney, Danger Mouse, Dan Auerbach, The Black Keys"
        player.catalog = [
            DJTrack(id: "roon:den|wrong", title: rock.title, artist: "Iggy Pop, The Black Keys Tribute"),
            DJTrack(id: "roon:den|secret", title: rock.title, artist: credits, kind: "track")
        ]
        let model = LocalDJ(direct: { _ in DJChange(direction: "Rock", count: 1) },
                            suggest: { _, _ in [self.rock] })
        let set = DJPerformance(model: model)
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.log, ["play Lonely Boy"])
        XCTAssertEqual(player.current.id, "roon:den|secret")
        let report = set.trace.report
        XCTAssertTrue(report.contains("Different artist"))
        XCTAssertTrue(report.contains("Matched"))
        XCTAssertTrue(report.contains("Playback confirmed"))
        XCTAssertFalse(report.contains("secret"))
        set.clearTrace()
        XCTAssertTrue(set.trace.entries.isEmpty)
        XCTAssertTrue(DJLineup.matches(player.current, DJTrack(id: "", title: rock.title, artist: rock.artist)))
        XCTAssertFalse(DJLineup.matches(player.current, DJTrack(id: "", title: rock.title, artist: "Keys")))
        XCTAssertFalse(DJLineup.matches(DJTrack(id: "", title: rock.title, artist: credits),
                                       DJTrack(id: "", title: rock.title, artist: rock.artist)))
    }

    func testSurprisePicksRealTracksAcrossWrapAndExcludesDislikedSongsAndForeignQueue() async {
        let player = PerformanceRig()
        let hated = DJTrack(id: "", title: "Skip", artist: "Singer")
        let old = DJTrack(id: "", title: "Again", artist: "The Band")
        player.pages = [
            DJDiscoveryPage(offset: 3, total: 6, consumed: 3, tracks: [
                DJTrack(id: "roon:den|1", title: "Skip", artist: "Writer, Singer", kind: "track"),
                DJTrack(id: "roon:den|2", title: "Other", artist: "Guest", kind: "track"),
                DJTrack(id: "roon:den|3", title: "A collection", artist: "Many", kind: "album")
            ]),
            DJDiscoveryPage(offset: 0, total: 6, consumed: 3, tracks: [
                DJTrack(id: "roon:den|4", title: "Again", artist: "The Band", kind: "track"),
                DJTrack(id: "roon:den|5", title: "Fresh", artist: "Singer", kind: "track")
            ])
        ]
        let history = [
            DJEvent(date: Date(timeIntervalSince1970: 2), roomID: player.room.id, track: hated, feedback: .dislike),
            DJEvent(date: Date(timeIntervalSince1970: 1), roomID: player.room.id, track: old, observedSeconds: 80)
        ]
        let model = LocalDJ(direct: { _ in XCTFail("No guessed direction"); return DJChange() },
                            suggest: { _, _ in XCTFail("Never invent a title"); return [] })
        let set = DJPerformance(model: model)
        player.queue = [player.foreign]
        await set.request("Surprise me", in: player.room, history: history, preferences: "", player: player).value
        XCTAssertNil(set.confirmation)
        XCTAssertEqual(player.offsets, [nil, 0, nil, 0])
        XCTAssertEqual(player.log, ["play Fresh", "queue Again"])
        XCTAssertTrue(set.active)
        XCTAssertEqual(set.next?.title, "Again")
    }

    func testSurpriseUsesOnlyReturnedRowNumbersAndSurvivesBadModelOutput() async {
        let player = PerformanceRig()
        let pool = ["Blue", "Gold", "Silver"].map { DJTrack(id: "roon:den|opaque-\($0)", title: $0, artist: "Band", kind: "track") }
        player.pages = [DJDiscoveryPage(offset: 0, total: pool.count, consumed: pool.count, tracks: pool)]
        var expected: String?
        let model = LocalDJ(direct: { _ in DJChange() }, suggest: { _, _ in [] }, choose: { prompt in
            XCTAssertFalse(prompt.contains("opaque"))
            let rows = try JSONDecoder().decode([[String]].self, from: Data(prompt.utf8))
            if expected == nil {
                expected = rows.first { $0.first == "2" }?.last
                return 2
            }
            return -1
        })
        let set = DJPerformance(model: model)
        await set.request("Surprise me", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.current.title, expected)
        XCTAssertTrue(pool.contains(player.current))
        XCTAssertNotEqual(set.next, player.current)
        XCTAssertTrue(set.next.map(pool.contains) == true)
        XCTAssertTrue(set.trace.report.contains("Invalid choice"))
        XCTAssertFalse(set.trace.report.contains("opaque"))
    }

    func testModelContextOverflowThenUnavailabilityKeepsSurpriseGroundedAndPreviewReadOnly() async {
        let player = PerformanceRig()
        let pool = ["Blue", "Gold", "Silver", "Green", "Red"].map {
            DJTrack(id: "roon:den|\($0)", title: $0, artist: "Band", kind: "track")
        }
        player.pages = [DJDiscoveryPage(offset: 0, total: pool.count, consumed: pool.count, tracks: pool)]
        var sizes = [Int]()
        let model = LocalDJ(direct: { _ in DJChange() }, suggest: { _, _ in [] }, choose: { prompt in
            let rows = try JSONDecoder().decode([[String]].self, from: Data(prompt.utf8))
            sizes.append(rows.filter { Int($0[0]) != nil }.count)
            if sizes.count == 1 { throw DJContextOverflow() }
            throw DJError("Model unavailable")
        })
        let set = DJPerformance(model: model)
        await set.request("Surprise me", in: player.room, history: [], preferences: "", player: player, previewOnly: true).value
        XCTAssertTrue(player.log.isEmpty)
        XCTAssertEqual(Array(sizes.prefix(2)), [5, 2])
        XCTAssertTrue(set.trace.report.contains("Model unavailable"))
        XCTAssertEqual(Set(set.preview.map(\.id)).count, 2)
        XCTAssertTrue(set.preview.allSatisfy(pool.contains))
    }

    func testEmptyLibraryDoesNotLoopOrWriteAndTraceResetsOnNextRequest() async {
        let player = PerformanceRig()
        player.pages = [DJDiscoveryPage(offset: 0, total: 0, consumed: 0, tracks: [])]
        let model = LocalDJ(direct: { _ in DJChange() }, suggest: { _, _ in [] })
        let set = DJPerformance(model: model)
        await set.request("Surprise me", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertTrue(player.log.isEmpty)
        XCTAssertEqual(player.offsets, [nil])
        XCTAssertTrue(set.trace.report.contains("No other playable tracks"))
        await set.request("Preview some jazz", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertFalse(set.trace.report.contains("No other playable tracks"))
    }

    func testSurpriseStartsFromPausedWithExistingQueueWithoutRevealingThePickFirst() async {
        let player = PerformanceRig()
        player.playing = false
        player.queue = [player.foreign]
        let pick = DJTrack(id: "roon:den|Georgia", title: "Georgia Blues", artist: "Band", kind: "track")
        player.pages = [DJDiscoveryPage(offset: 0, total: 1, consumed: 1, tracks: [pick])]
        let set = DJPerformance(model: LocalDJ())
        await set.request("Surprise me", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertNil(set.confirmation)
        XCTAssertEqual(player.log, ["play Georgia Blues"])
        XCTAssertEqual(player.current, pick)
        XCTAssertTrue(player.playing)
        XCTAssertTrue(player.queue.isEmpty)
        XCTAssertTrue(set.trace.report.contains("Playback confirmed"))
    }

    func testQueueEditedDuringInterpretationIsNotTheQueueTheListenerReplaced() async {
        let player = PerformanceRig()
        let guest = DJTrack(id: "guest", title: "Late arrival", artist: "Friend")
        let model = LocalDJ(direct: { _ in
            player.queue.append(guest)
            return DJChange(direction: "Rock", count: 1)
        }, suggest: { _, _ in [self.rock] })
        player.catalog = [DJTrack(id: "real", title: rock.title, artist: rock.artist)]
        let set = DJPerformance(model: model)
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertTrue(player.log.isEmpty)
        XCTAssertEqual(player.queue, [guest])
        XCTAssertNil(set.confirmation)
        XCTAssertNotNil(set.notice)
    }

    func testMoreLikeThisKeepsPlayingAndAddsToTheQueueWithoutNegotiating() async {
        let player = PerformanceRig()
        let anchor = player.current
        player.queue = [player.foreign]
        let model = LocalDJ(direct: { _ in XCTFail("The button already specifies the action"); return DJChange() },
                            suggest: { _, _ in [self.rock] })
        player.catalog = [DJTrack(id: "real", title: rock.title, artist: rock.artist)]
        let set = DJPerformance(model: model)
        await set.request("More like this", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.current, anchor)
        XCTAssertEqual(player.queue.map(\.title), [player.foreign.title, rock.title])
        XCTAssertNil(set.confirmation)
        XCTAssertEqual(player.log, ["queue Lonely Boy"])
        XCTAssertFalse(set.active)
    }

    func testExplicitQueueAddsRequestedSongsWithoutTakingOverTheRoom() async {
        let player = PerformanceRig()
        let anchor = player.current
        let second = DJRecording(title: "Tick Tick Boom", artist: "The Hives")
        let model = LocalDJ(direct: { _ in DJChange(intent: .play, direction: "Rock", count: 2) },
                            suggest: { _, first in first ? [self.rock] : [second] })
        player.catalog = [DJTrack(id: "first", title: rock.title, artist: rock.artist),
                          DJTrack(id: "second", title: second.title, artist: second.artist)]
        player.queue = [player.foreign]
        let set = DJPerformance(model: model)
        await set.request("Queue two rock songs", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.current, anchor)
        XCTAssertEqual(player.queue.map(\.title), [player.foreign.title, rock.title, second.title])
        XCTAssertNil(set.confirmation)
        XCTAssertFalse(set.active)
    }

    func testAfterCurrentCannotSilentlyBecomeAppendBehindAnotherTrack() async {
        let player = PerformanceRig()
        let anchor = player.current
        let model = LocalDJ(direct: { _ in DJChange(direction: "Rock", count: 1) },
                            suggest: { _, _ in [self.rock] })
        player.catalog = [DJTrack(id: "real", title: rock.title, artist: rock.artist)]
        player.queue = [DJTrack(id: "trio", title: "Winter", artist: "The Studio Trio")]
        let set = DJPerformance(model: model)
        await set.request("After this, rock", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertTrue(player.log.isEmpty)
        XCTAssertTrue(set.confirmation?.contains("Winter") == true)
        XCTAssertTrue(set.confirmation?.contains(rock.title) == true)
        player.queue.removeAll()
        await set.accept()?.value
        XCTAssertTrue(player.log.isEmpty)
        XCTAssertNotNil(set.notice)
        player.queue = [player.foreign]
        await set.request("After this, rock", in: player.room, history: [], preferences: "", player: player).value
        await set.accept()?.value
        XCTAssertEqual(player.current, anchor)
        XCTAssertEqual(player.queue.map(\.title), [player.foreign.title, rock.title])
        XCTAssertFalse(set.active)
    }

    func testDirectPlayWithUnobservableQueueNeverGrantsAutomaticFollowups() async {
        let player = PerformanceRig()
        player.readable = false
        let set = DJPerformance(director: player)
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.log, ["play Lonely Boy"])
        XCTAssertNil(set.confirmation)
        XCTAssertFalse(set.active)
    }

    func testSeasonalStyleUsesActualRoomChoicesInsteadOfTheCurrentTrackOrAnInventedTitle() async throws {
        let player = PerformanceRig()
        let request = "Pink type music but seasonal"
        let song = DJTrack(id: "roon:den|private", title: "Underneath the Tree", artist: "Kelly Clarkson",
                           album: "Wrapped in Red", genre: "Holiday Pop")
        player.results = { term in
            term == "Kelly Clarkson" ? [
                DJTrack(id: "album", title: "Wrapped in Red", artist: song.artist, kind: "album"),
                DJTrack(id: "wrong", title: "Because of You", artist: song.artist),
                song
            ] : []
        }
        let generator = ScriptedGenerator(
            #"{"intent":"play","change":"similar","direction":"P!nk","energy":"","avoid":[],"count":1,"title":"Pink","artist":"P!nk","searches":["roon:den|private","Kelly Clarkson"]}"#,
            #"{"title":"Holiday Lights","artist":"P!nk"}"#,
            #"{"number":2}"#)
        let set = DJPerformance(model: LocalDJ(source: .onDevice(name: "Gemma", generator: generator)))
        await set.request(" " + request, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.log, ["play Underneath the Tree"])
        XCTAssertEqual(player.current, song)
        XCTAssertFalse(player.queries.contains(where: { $0.contains("private") || $0 == request }))
        XCTAssertEqual(generator.requests.last?.schema, DJSchema.library)
        for call in generator.requests.dropFirst() {
            let rows = try JSONDecoder().decode([[String]].self, from: Data(call.prompt.utf8))
            XCTAssertTrue(rows.contains(["request", request]))
            XCTAssertTrue(rows.contains { $0.first == "month" && $0.count == 2 })
            XCTAssertFalse(call.prompt.contains("Bromley"))
            XCTAssertFalse(call.prompt.contains("private"))
        }
    }

    func testSeasonalCueSurvivesLiteralModelSearchAndAnAvailableButOffBriefGuess() async {
        let player = PerformanceRig()
        let piano = DJTrack(id: "piano", title: "River Flows in You", artist: "Yiruma", genre: "Piano")
        let holiday = DJTrack(id: "holiday", title: "Christmas Wrapping", artist: "The Waitresses", genre: "New Wave")
        player.results = { term in
            if term.contains("Yiruma") { return [piano] }
            return term == "Christmas" ? [holiday] : []
        }
        let model = LocalDJ(direct: { _ in
            DJChange(direction: "Avril type music", energy: "empty", count: 1, searches: ["avril music december"])
        }, suggest: { _, _ in [DJRecording(piano)] }, choose: { prompt in
            let rows = try JSONDecoder().decode([[String]].self, from: Data(prompt.utf8))
            return rows.first(where: { $0.contains(holiday.title) }).flatMap { Int($0[0]) } ?? 0
        })
        let set = DJPerformance(model: model)
        await set.request("Avril type music but seasonal for December", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.log, ["play Christmas Wrapping"])
    }

    func testStyleReferenceSearchWorksEvenWhenModelSuggestsNothing() async {
        let player = PerformanceRig()
        let track = DJTrack(id: "good", title: "Sweetest Taboo", artist: "Sade")
        player.results = { term in term == "Sade" ? [track] : [] }
        let model = LocalDJ(direct: { _ in DJChange(change: .similar, direction: "Sophisticated pop", count: 1) },
                            suggest: { _, _ in [] }, choose: { _ in 1 })
        let set = DJPerformance(model: model)
        await set.request("Play some Sade-style music, but slower", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.log, ["play Sweetest Taboo"])
    }

    func testAnEnergyCorrectionKeepsBothPartsOfAStyleRequestButAReplacementDoesNot() async throws {
        let player = PerformanceRig()
        var changes = [DJChange(direction: "Holiday pop"), DJChange(change: .adjust, energy: "Faster"),
                       DJChange(direction: "Jazz")]
        var proposals = [String]()
        let model = LocalDJ(direct: { _ in changes.removeFirst() }, suggest: { prompt, _ in
            proposals.append(prompt)
            return []
        })
        var prior: DJBrief?
        for text in ["Blondie type music for Christmas", "Faster", "Switch to jazz"] {
            prior = try await model.plan(text, previous: prior, room: player.room, history: [], preferences: "").brief
        }
        XCTAssertTrue(proposals[1].contains("Blondie"))
        XCTAssertTrue(proposals[1].contains("Christmas"))
        XCTAssertFalse(proposals[2].contains("Blondie"))
        XCTAssertFalse(proposals[2].contains("Christmas"))
    }

    func testLiteralSongCalledEmptyStillRequiresThatRecording() async {
        let player = PerformanceRig()
        player.catalog = [DJTrack(id: "other", title: "Stupid Girl", artist: "Garbage")]
        let generator = ScriptedGenerator(
            #"{"intent":"play","change":"replace","direction":"","energy":"empty","avoid":[],"count":1,"title":"Empty","artist":"Garbage","searches":[]}"#)
        let set = DJPerformance(model: LocalDJ(source: .onDevice(name: "Gemma", generator: generator)))
        await set.request("Play Empty by Garbage", in: player.room, history: [], preferences: "", player: player).value
        XCTAssertTrue(player.log.isEmpty)
        XCTAssertTrue(set.notice?.contains("Empty") == true)
        XCTAssertEqual(generator.requests.count, 1)
    }

    func testCatalogRecoveryKeepsPreviewReadOnlyAndCanFillAFiniteQueueWithoutRepeats() async {
        for preview in [true, false] {
            let player = PerformanceRig()
            let start = player.current
            player.queue = [player.foreign]
            let ballad = DJTrack(id: "ballad", title: "A Case of You", artist: "Joni Mitchell")
            let next = DJTrack(id: "next", title: "River", artist: "Joni Mitchell")
            player.results = { term in term == "Joni Mitchell" ? [ballad, next] : [] }
            let model = LocalDJ(direct: { _ in DJChange(direction: "Joni Mitchell", count: 2) },
                                suggest: { _, _ in [] }, choose: { _ in 1 })
            let set = DJPerformance(model: model)
            await set.request("Queue two quiet Joni Mitchell songs", in: player.room, history: [], preferences: "",
                              player: player, previewOnly: preview).value
            XCTAssertEqual(player.current, start)
            XCTAssertEqual(preview ? set.preview : Array(player.queue.dropFirst()), [ballad, next])
            XCTAssertEqual(player.log, preview ? [] : ["queue A Case of You", "queue River"])
            XCTAssertEqual(player.queue.first, player.foreign)
            XCTAssertFalse(set.active)
        }
    }

    func testCatalogRecoveryUsesNearMissesAndReachesPastContextWindowWithoutRelaxingVetoes() async {
        let player = PerformanceRig()
        let skipped = DJTrack(id: "", title: "Skip", artist: "The Black Keys")
        let history = [DJEvent(date: Date(), roomID: player.room.id, track: skipped, feedback: .skip)]
        player.queue = [player.foreign]
        let track = DJTrack(id: "good", title: "Gold on the Ceiling", artist: rock.artist)
        player.results = { [current = player.current, guest = player.foreign] term in
            guard term == self.rock.title else { return [] }
            return [
                current, guest,
                DJTrack(id: "roon:den|skipped", title: skipped.title, artist: "Writer, The Black Keys"),
                DJTrack(id: "other", title: "Dance", artist: "Band", genre: "Electronic Dance Music"),
                DJTrack(id: "tribute", title: self.rock.title, artist: self.rock.artist, album: "Karaoke"),
                DJTrack(id: "bad", title: "Wrong", artist: "Someone Else"), track
            ]
        }
        var sizes = [Int]()
        let model = LocalDJ(direct: { _ in DJChange(direction: "Rock", avoid: ["EDM"], count: 1) },
                            suggest: { _, _ in [self.rock] }, choose: { prompt in
            let rows = try JSONDecoder().decode([[String]].self, from: Data(prompt.utf8)).filter { Int($0[0]) != nil }
            sizes.append(rows.count)
            if rows.count > 1 { throw DJContextOverflow() }
            return rows.first?.contains(track.title) == true ? 1 : 0
        })
        let set = DJPerformance(model: model)
        await set.request(cue, in: player.room, history: history, preferences: "", player: player).value
        XCTAssertEqual(sizes, [2, 1, 1])
        XCTAssertEqual(player.current, track)
        XCTAssertEqual(player.queries.filter { $0 == self.rock.title }.count, 1)
    }

    func testRecoveryNeverGuessesOnAbstentionOutOfRangeOrAnExplicitRecording() async {
        for number in [0, -1, 2, Int.max, 1] {
            let player = PerformanceRig()
            player.catalog = [player.foreign]
            let exact = number == 1
            var ranked = false
            let model = LocalDJ(direct: { _ in DJChange(direction: "Rock", count: 1, named: exact ? self.rock : nil) },
                                suggest: { _, _ in [self.rock] }, choose: { _ in ranked = true; return number })
            let set = DJPerformance(model: model)
            await set.request(exact ? "Play Lonely Boy by The Black Keys" : cue, in: player.room,
                              history: [], preferences: "", player: player).value
            XCTAssertEqual(ranked, !exact)
            XCTAssertTrue(player.log.isEmpty)
            XCTAssertNotNil(set.notice)
        }
    }

    func testQueueChangeDuringCatalogRankingVetoesTheWrite() async {
        let player = PerformanceRig()
        player.catalog = [DJTrack(id: "valid", title: "Little Black Submarines", artist: rock.artist)]
        let model = LocalDJ(direct: { _ in DJChange(direction: "Rock", count: 1) },
                            suggest: { _, _ in [self.rock] }, choose: { _ in
            player.queue.append(player.foreign)
            return 1
        })
        let set = DJPerformance(model: model)
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertEqual(player.queue, [player.foreign])
        XCTAssertTrue(player.log.isEmpty)
    }

    func testUnresolvableTrackNeverSubstitutesFirstSearchHitOrRepeatsWrite() async {
        let player = PerformanceRig()
        let set = DJPerformance(director: player)
        player.unavailable = true
        await set.request(cue, in: player.room, history: [], preferences: "", player: player).value
        XCTAssertFalse(set.active)
        XCTAssertFalse(player.log.contains(where: { $0.hasPrefix("play ") || $0.hasPrefix("queue ") }))
        XCTAssertNotNil(set.notice)
    }

    func testCancelledSlowSearchCannotTurnIntoPlaybackAfterNewTurn() async {
        let player = PerformanceRig()
        let set = DJPerformance(director: player)
        let started = expectation(description: "Slow search in progress")
        player.startSearch = { started.fulfill() }
        let obsolete = set.request(cue, in: player.room, history: [], preferences: "", player: player)
        await fulfillment(of: [started], timeout: 2)
        player.startSearch = nil
        let correction = set.request("Actually, more bluesy.", in: player.room, history: [], preferences: "", player: player)
        player.searchContinuation?.resume()
        await obsolete.value
        await correction.value
        XCTAssertEqual(player.log, ["play Blue"])
    }
}

@MainActor private final class PerformanceRig: DJDiscoveryPlayer, DJDirecting {
    var offsets: [Int?] = []
    var pages: [DJDiscoveryPage] = []
    func discovery(in room: DJRoom, offset: Int?) async throws -> DJDiscoveryPage {
        offsets.append(offset)
        guard let page = pages.first(where: { offset == nil || $0.offset == offset }) else {
            throw DJError("Unexpected library position")
        }
        return page
    }
    func rank(_ prompt: String, matching: Bool) async throws -> Int { XCTFail(); return 0 }
    let foreign = DJTrack(id: "guest", title: "Other", artist: "Guest")
    var current = DJTrack(id: "", title: "Bromley", artist: "Joy Orbison / Overmono")
    var queue = [DJTrack]()
    var playing = true
    var readable = true
    var keepTail = false
    var moreError: Error?
    var uncertainQueue = false
    var log = [String]()
    var startSearch: (() -> Void)?
    var searchContinuation: CheckedContinuation<Void, Never>?
    var receivedBrief: String?
    var unavailable = false
    var catalog: [DJTrack] = []
    var room: DJRoom {
        DJRoom(id: "roon:den", name: "Den", provider: "roon", playing: playing, current: current,
               volume: nil, canReadQueue: true, canSearch: true, canQueue: true)
    }
    func rooms() async throws -> [DJRoom] { [room] }
    func upcoming(in room: DJRoom) async throws -> [DJTrack]? { readable ? queue : nil }
    func play(_ track: DJTrack, in room: DJRoom, enqueue: Bool, matching: DJLineup?) async throws {
        log.append((enqueue ? "queue " : "play ") + track.title)
        if enqueue {
            queue.append(track)
            if uncertainQueue {
                throw DJError("Check the queue.", playerReply: "Unexpected menu", unconfirmedWrite: true)
            }
        } else {
            current = track
            if !keepTail { queue = [] }
            playing = true
        }
    }
    func control(_ action: DJAction, in room: DJRoom) async throws { XCTFail() }
    var queries = [String]()
    var results: ((String) -> [DJTrack])?
    func search(_ query: String, in room: DJRoom) async throws -> [DJTrack] {
        XCTAssertEqual(room.id, self.room.id)
        queries.append(query)
        if let startSearch { await withCheckedContinuation { searchContinuation = $0; startSearch() } }
        if unavailable { return [] }
        return results?(query) ?? catalog
    }
    func plan(_ request: String, previous: DJBrief?, room: DJRoom, history: [DJEvent], preferences: String) async throws -> DJPlan {
        receivedBrief = previous?.summary
        let blues = request.hasPrefix("Actually") || request.hasPrefix("Show me")
        let track = blues ? DJRecording(title: "Blue", artist: "Joni Mitchell") : DJRecording(title: "Lonely Boy", artist: "The Black Keys")
        catalog = [DJTrack(id: track.title, title: track.title, artist: track.artist)]
        return DJPlan(brief: DJBrief(summary: blues ? "Blues" : "Energetic rock"),
                      intent: request.contains("?") ? .question : request.hasPrefix("Show me") ? .preview : .play,
                      recordings: [track], continuous: !blues, count: blues ? 1 : nil)
    }
    func more(for plan: DJPlan, room: DJRoom, history: [DJEvent], excluding: [DJTrack]) async throws -> [DJRecording] {
        log.append("choose more")
        if let moreError { throw moreError }
        let next = current.title == "Lonely Boy" ? DJRecording(title: "Tick Tick Boom", artist: "The Hives") : DJRecording(title: "Have Love Will Travel", artist: "The Sonics")
        catalog = [DJTrack(id: next.title, title: next.title, artist: next.artist)]
        return [next]
    }
    func ask(_ question: String, about track: DJTrack, facts: [String]) async throws -> String { "A recording credit" }
}
