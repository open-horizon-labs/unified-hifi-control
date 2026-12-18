#include "localproxy.h"

#include <QJsonArray>
#include <QJsonDocument>
#include <QLocalSocket>
#include <QTemporaryDir>
#include <QTest>
#include <QTimer>

#include <algorithm>
#include <utility>

namespace {
// A room whose playback and queue the test edits as another controller would.
struct Room final : mcp::Upstream {
    QJsonObject playing{{"state", "playing"}, {"title", "Solar"}, {"artist", "Miles Davis"}};
    QJsonArray queue{QJsonObject{{"title", "Blue in Green"}, {"artist", "Bill Evans"}},
                     QJsonObject{{"title", "So What"}, {"artist", "Miles Davis"}}};
    QList<QPair<QString, QJsonObject>> calls;
    int listings = 0;
    bool appends = false;  // an accepted queue write adds a track at the end
    bool readableQueue = true;
    bool refuseControl = false;
    QJsonObject queueFields;
    mcp::Reply pendingWrite;

    static QJsonObject data(const QJsonObject &payload, const char *outcome = "ok") {
        return {{"content", QJsonArray{QJsonObject{{"type", "text"}, {"text", "test result"}}}},
                {"structuredContent", QJsonObject{{"outcome", outcome}, {"data", payload}}}};
    }

    void list(QObject *context, mcp::Reply reply) override {
        ++listings;
        QJsonArray tools;
        for (const auto *name : {"hifi_now_playing", "hifi_queue", "hifi_play_ref", "hifi_devices"})
            tools.append(QJsonObject{{"name", name}});
        QTimer::singleShot(0, context, [reply, tools] { reply({{"tools", tools}}, {}); });
    }

    void call(const QString &name, const QJsonObject &arguments, QObject *context, mcp::Reply reply) override {
        calls.append({name, arguments});
        auto result = data({{"message", "Request accepted"}}, "accepted");
        if (name == u"hifi_now_playing") {
            auto fields = playing;
            fields.insert("zone_id", arguments.value("zone_id"));
            result = data(fields);
        } else if (name == u"hifi_queue" && arguments.value("action") == "read") {
            auto fields = queueFields;
            const auto zone = arguments.value("zone_id").toString();
            const bool musicAssistant = zone.startsWith(u"musicassistant:");
            if (!musicAssistant && !fields.contains("zone_id"))
                fields.insert("zone_id", zone);
            fields.insert("items", queue);
            result = readableQueue ? data(fields) : QJsonObject{{"isError", true}};
            if (readableQueue && musicAssistant) {
                auto envelope = result.value("structuredContent").toObject();
                envelope["scope"] = QJsonObject{{"zone_id", zone}};
                result["structuredContent"] = envelope;
            }
        } else if (name == u"hifi_control" && refuseControl) {
            result = {{"isError", true}};
        } else if (pendingWrite) {
            pendingWrite = std::move(reply);
            return;
        } else if (appends)
            queue.append(QJsonObject{{"title", "Flamenco Sketches"}, {"artist", "Miles Davis"}});
        QTimer::singleShot(0, context, [reply, result] { reply(result, {}); });
    }

    int writes() const {
        int count = 0;
        for (const auto &call : calls)
            count += call.first == u"hifi_play_ref";
        return count;
    }

    mcp::Snapshot snapshot() const {
        return *mcp::snapshot(data(playing), data({{"items", queue}}));
    }
};

QJsonObject exchange(QLocalSocket &socket, const QJsonObject &message) {
    socket.write(QJsonDocument(message).toJson(QJsonDocument::Compact) + '\n');
    if (!QTest::qWaitFor([&] { return socket.canReadLine(); }, 5000))
        return {};
    return QJsonDocument::fromJson(socket.readLine()).object();
}

QJsonObject queueTrack(int id = 1) {
    return {{"jsonrpc", "2.0"}, {"id", id}, {"method", "tools/call"},
            {"params", QJsonObject{{"name", "hifi_play_ref"},
                                   {"arguments", QJsonObject{{"action", "queue"}, {"ref", "opaque"}}}}}};
}

QJsonObject hqpCall(const QString &name, const QJsonObject &arguments = {}) {
    return {{"jsonrpc", "2.0"}, {"id", 1}, {"method", "tools/call"},
            {"params", QJsonObject{{"name", name}, {"arguments", arguments}}}};
}

QJsonObject hqpContext() {
    const QJsonObject selection{{"current", "listed choice"}, {"choices", QJsonArray{"listed choice", "listed choice wide"}}};
    const QJsonObject status{{"connected", true}, {"active_profile", "Studio"}, {"host", "private-player-host"},
                             {"optionsUnavailableReason", "private-error"},
                             {"pipeline", QJsonObject{{"filter", "running filter"}, {"futureField", "private-field"}}},
                             {"options", QJsonObject{{"filter1x", selection}}}};
    const QJsonObject room{{"id", "hqplayer:a"}, {"playing", true}, {"volume", -25}, {"volumeScale", "decibel"},
                           {"volumeMin", -60}, {"volumeMax", 0}, {"volumeStep", 1}, {"canSeek", true},
                           {"current", QJsonObject{{"duration", 100}, {"title", "private track title"},
                                                   {"url", "private-track-url"}}}};
    const QJsonObject snapshot{{"status", status}, {"room", room}, {"canNext", false}, {"canPrevious", true}};
    return {{"snapshot", snapshot}, {"profiles", QJsonArray{"Studio", "Studio Wide"}}};
}
 
struct Turn {
    QTemporaryDir directory;
    Room *room = new Room;
    LocalProxy proxy;
    QLocalSocket client;

    explicit Turn(mcp::Mode mode, std::optional<mcp::Snapshot> lease = {}, QString trigger = {},
                  const std::function<void(Room &)> &setup = {}, QString zone = QStringLiteral("roon:a"))
        : proxy({std::move(zone), mode, std::move(lease), std::move(trigger)},
                std::unique_ptr<mcp::Upstream>(setupRoom(room, setup))) {}
 
    explicit Turn(mcp::Gate::Hqp scope, QString zone = QStringLiteral("roon:a"))
        : proxy({std::move(zone), mcp::Mode::Question, {}, {}, std::move(scope)},
                std::unique_ptr<mcp::Upstream>(room)) {}

    static Room *setupRoom(Room *room, const std::function<void(Room &)> &setup) {
        if (setup)
            setup(*room);
        return room;
    }

    bool open(const QByteArray &secret = {}) {
        if (!proxy.listen(directory.path()))
            return false;
        client.connectToServer(proxy.path());
        if (!client.waitForConnected(2000))
            return false;
        client.write((secret.isNull() ? proxy.secret() : secret) + '\n');
        return true;
    }
};
}

class LocalProxyTest : public QObject {
    Q_OBJECT

private slots:
    void readOnlyWording() {
        QVERIFY(mcp::readOnlyRequest("Recommend some late-night jazz"));
        QVERIFY(mcp::readOnlyRequest("What would you play after this?"));
        QVERIFY(mcp::readOnlyRequest("Don't play anything, just tell me about Coltrane"));
        QVERIFY(!mcp::readOnlyRequest("Could you play Solar?"));
        QVERIFY(!mcp::readOnlyRequest("Play something festive with female vocals"));
        QVERIFY(!mcp::readOnlyRequest("Play Don’t Stop Me Now"));
        QVERIFY(!mcp::readOnlyRequest("Put on some jazz, but don't play Miles Davis"));
        QVERIFY(!mcp::readOnlyRequest("Can you play one of the tracks you recommend?"));
        QVERIFY(!mcp::readOnlyRequest("Find Solar and play it"));
        QVERIFY(!mcp::readOnlyRequest("Could you find and queue Solar?"));
        QVERIFY(mcp::readOnlyRequest("Can you recommend some jazz?"));
        QVERIFY(mcp::readOnlyRequest("Find Solar without playing it"));
        QVERIFY(mcp::readOnlyRequest("Read-only: tell me about Solar"));
        QVERIFY(mcp::readOnlyRequest("Don't make any changes. Show me the queue."));
        QVERIFY(mcp::readOnlyRequest("No changes, just list what's queued."));
        QVERIFY(mcp::readOnlyRequest("Add a recommendation, but don't play or queue anything."));
    }

    void explicitHqpAddressingDoesNotMatchAnotherWord() {
        QVERIFY(mcp::addressesHqp("What filter is HQPlayer running?"));
        QVERIFY(mcp::addressesHqp("What profiles are on HQ Player?"));
        QVERIFY(mcp::addressesHqp("What mode is hqp in?"));
        QVERIFY(!mcp::addressesHqp("Use HQPlayertools"));
        QVERIFY(!mcp::addressesHqp("What filter is the player running?"));
    }
 
    void progressionIsNotAnEdit() {
        Room room;
        const auto before = room.snapshot();
        room.playing["title"] = "Blue in Green";
        room.playing["artist"] = "Bill Evans";
        room.queue.removeFirst();
        QVERIFY(mcp::follows(before, room.snapshot()));

        // A provider listing the playing track first advances the same way.
        Room listed;
        listed.queue.prepend(QJsonObject{{"title", "Solar"}, {"artist", "Miles Davis"}});
        const auto head = listed.snapshot();
        listed.playing["title"] = "Blue in Green";
        listed.playing["artist"] = "Bill Evans";
        listed.queue.removeFirst();
        QVERIFY(mcp::follows(head, listed.snapshot()));
    }

    void editsAreForeign() {
        Room room;
        const auto before = room.snapshot();
        auto removed = room;
        removed.queue.removeFirst();  // the next track vanished while Solar still plays
        QVERIFY(!mcp::follows(before, removed.snapshot()));
        auto added = room;
        added.queue.append(QJsonObject{{"title", "Nardis"}, {"artist", "Bill Evans"}});
        QVERIFY(!mcp::follows(before, added.snapshot()));
        auto reordered = room;
        reordered.queue = QJsonArray{room.queue.at(1), room.queue.at(0)};
        QVERIFY(!mcp::follows(before, reordered.snapshot()));
        auto replaced = room;
        replaced.playing["title"] = "Giant Steps";  // not from the queue
        replaced.queue.removeFirst();
        QVERIFY(!mcp::follows(before, replaced.snapshot()));
    }

    void wrongSecretRevokesTheTurn() {
        Turn turn(mcp::Mode::Interactive);
        QVERIFY(turn.open(QByteArray(64, 'f')));
        QTRY_VERIFY(turn.proxy.gate().revoked());
        QTRY_COMPARE(turn.client.state(), QLocalSocket::UnconnectedState);
        QVERIFY(turn.room->calls.isEmpty());
        QLocalSocket second;
        second.connectToServer(turn.proxy.path());
        QVERIFY(!second.waitForConnected(500));
    }

    void previewPinsRoomAndReadsOnly() {
        Turn turn(mcp::Mode::Preview);
        QVERIFY(turn.open());
        const auto listed = exchange(turn.client, {{"jsonrpc", "2.0"}, {"id", 1}, {"method", "tools/list"}});
        QCOMPARE(listed.value("result").toObject().value("tools").toArray().size(), 2);
        QVERIFY(exchange(turn.client, queueTrack()).contains("error"));
        const auto read = exchange(turn.client, {{"jsonrpc", "2.0"}, {"id", 2}, {"method", "tools/call"},
                                                 {"params", QJsonObject{{"name", "hifi_queue"}}}});
        QVERIFY(read.contains("result"));
        QCOMPARE(turn.room->calls.size(), 1);
        QCOMPARE(turn.room->calls.first().second,
                 (QJsonObject{{"action", "read"}, {"zone_id", "roon:a"}}));
        // The relay disconnecting ends the turn for good.
        turn.client.disconnectFromServer();
        QTRY_VERIFY(turn.proxy.gate().revoked());
    }

    void hqpHandoffIncludesExactChoicesButNotDeviceIdentity() {
        const auto context = hqpContext();
        const auto handoff = mcp::hqpHandoffContext(context.value("snapshot").toObject(),
                                                    context.value("profiles").toArray());
        const auto controls = handoff.value("controls").toObject();
        QVERIFY(controls.value("status").isObject());
        QVERIFY(controls.value("profiles").isObject());
        QVERIFY(controls.value("options_filter1x").isObject());
        QVERIFY(!controls.contains("options_filterNx"));
        QCOMPARE(controls.value("set_filter1x").toObject().value("choices").toArray(),
                 (QJsonArray{"listed choice", "listed choice wide"}));
        QCOMPARE(controls.value("load_profile").toObject().value("choices").toArray(),
                 (QJsonArray{"Studio", "Studio Wide"}));
        QCOMPARE(controls.value("seek").toObject().value("maximum").toInt(), 100);
        const auto json = QJsonDocument(handoff).toJson(QJsonDocument::Compact);
        QVERIFY(!json.contains("private"));
        QVERIFY(!json.contains("hqplayer:a"));
    }

    void hqpQuestionExposesOnlySafeSnapshotWithoutProposal() {
        Turn turn(mcp::Gate::Hqp{QStringLiteral("hqplayer:a"), hqpContext(), false});
        QVERIFY(turn.open());
        const auto listed = exchange(turn.client, {{"jsonrpc", "2.0"}, {"id", 1}, {"method", "tools/list"}});
        const auto tools = QJsonDocument(listed).toJson(QJsonDocument::Compact);
        QVERIFY(tools.contains("hqp_status"));
        QVERIFY(tools.contains("hqp_profiles"));
        QVERIFY(tools.contains("hqp_options"));
        QVERIFY(!tools.contains("hqp_propose"));
        QVERIFY(!tools.contains("hifi_"));
        const auto status = exchange(turn.client, hqpCall("hqp_status"));
        QVERIFY(status.contains("result"));
        const auto body = QJsonDocument(status).toJson(QJsonDocument::Compact);
        QVERIFY(body.contains("running filter"));
        QVERIFY(body.contains("listed choice"));
        QVERIFY(!body.contains("private"));
        QVERIFY(!body.contains("hqplayer:a"));
        QVERIFY(exchange(turn.client, hqpCall("hqp_profiles")).contains("result"));
        QVERIFY(QJsonDocument(exchange(turn.client, hqpCall("hqp_options", {{"setting", "filter1x"}})))
                    .toJson(QJsonDocument::Compact).contains("listed choice wide"));
        QVERIFY(exchange(turn.client, hqpCall("hqp_status", {{"room", "roon:a"}})).contains("error"));
        QVERIFY(exchange(turn.client, hqpCall("hqp_propose", {{"tool", "pause"}})).contains("error"));
        QVERIFY(exchange(turn.client, queueTrack()).contains("error"));
        QVERIFY(!turn.proxy.hqpProposal());
        QCOMPARE(turn.room->listings, 0);
        QVERIFY(turn.room->calls.isEmpty());
    }

    void hqpProposalRequiresExactChoiceAndCannotWrite() {
        Turn turn(mcp::Gate::Hqp{QStringLiteral("hqplayer:a"), hqpContext(), true});
        QVERIFY(turn.open());
        const auto propose = [&](const QJsonObject &args) {
            return exchange(turn.client, hqpCall("hqp_propose", args));
        };
        const auto match = exchange(turn.client, hqpCall("hqp_find_choice", {{"tool", "set_filter1x"},
                                                                            {"matching", "listed"}}));
        QCOMPARE(match.value("result").toObject().value("structuredContent").toObject().value("matches").toInt(), 2);
        for (const auto &args : {
                 QJsonObject{{"tool", "set_filter1x"}, {"choice", "Listed choice"}},
                 QJsonObject{{"tool", "set_filter1x"}, {"choice", "listed choice"}, {"value", 1}},
                 QJsonObject{{"tool", "load_profile"}, {"choice", "Studio"}, {"target", "hqplayer:b"}},
                 QJsonObject{{"tool", "volume_set"}, {"value", 1}},
                 QJsonObject{{"tool", "volume_up"}, {"value", -1}},
                 QJsonObject{{"tool", "seek"}, {"value", 101}},
                 QJsonObject{{"tool", "next"}},
                 QJsonObject{{"tool", "set_dither"}, {"choice", "listed choice"}}}) {
            QVERIFY(propose(args).contains("error"));
            QVERIFY(!turn.proxy.hqpProposal());
        }
        QVERIFY(propose({{"tool", "set_filter1x"}, {"choice", "listed choice"}}).contains("result"));
        QVERIFY(propose({{"tool", "pause"}}).contains("error"));
        QVERIFY(exchange(turn.client, hqpCall("hifi_hqplayer_set_pipeline",
                                              {{"setting", "filter_1x"}, {"value", "listed choice"}})).contains("error"));
        QVERIFY(turn.proxy.hqpProposal());
        QCOMPARE(*turn.proxy.hqpProposal(), (QJsonObject{{"tool", "set_filter1x"}, {"choice", "listed choice"}}));
        QVERIFY(turn.room->calls.isEmpty());
        QCOMPARE(turn.proxy.gate().writes(), 0);
    }

    void hqpRejectsForeignReadbackAndCannotUseMusicFallback() {
        Turn wrongTarget(mcp::Gate::Hqp{QStringLiteral("hqplayer:b"), hqpContext(), true});
        QVERIFY(wrongTarget.open());
        QVERIFY(exchange(wrongTarget.client, hqpCall("hqp_status")).contains("error"));
        QVERIFY(exchange(wrongTarget.client, hqpCall("hqp_propose", {{"tool", "pause"}})).contains("error"));
        QVERIFY(exchange(wrongTarget.client, hqpCall("hifi_now_playing")).contains("error"));
        QVERIFY(wrongTarget.room->calls.isEmpty());

        Turn direct(mcp::Gate::Hqp{QStringLiteral("hqplayer:a"), hqpContext(), true}, QStringLiteral("hqplayer:b"));
        QVERIFY(direct.open());
        QVERIFY(exchange(direct.client, hqpCall("hqp_status")).contains("error"));
        QVERIFY(direct.room->calls.isEmpty());
    }
 
    void backgroundWithoutLeaseFailsClosed() {
        Turn turn(mcp::Mode::Background);
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, queueTrack()).contains("error"));
        QVERIFY(turn.room->calls.isEmpty());
    }

    void leaseWithoutQueueEventDoesNotAuthorizeAnAppend() {
        Room seed;
        Turn turn(mcp::Mode::Background, seed.snapshot());
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, queueTrack()).contains("error"));
        QVERIFY(turn.room->calls.isEmpty());
    }

    void backgroundAppendsToItsLeasedSet() {
        Room seed;
        seed.queue.removeLast();
        Turn turn(mcp::Mode::Background, seed.snapshot(), mcp::recordingKey("Solar", "Miles Davis"), [](Room &room) {
            room.queue.removeLast();
            room.appends = true;
        });
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, queueTrack(1)).contains("result"));
        QCOMPARE(turn.room->writes(), 1);
        // The read-back after its own append is the new baseline, so a second append is allowed.
        QVERIFY(exchange(turn.client, queueTrack(2)).contains("result"));
        QCOMPARE(turn.room->writes(), 2);
        QVERIFY(exchange(turn.client, queueTrack(3)).contains("error"));
        QCOMPARE(turn.room->writes(), 2);
        std::optional<mcp::Snapshot> lease;
        bool foreign = true;
        turn.proxy.gate().settle([&](std::optional<mcp::Snapshot> room, bool changed) {
            lease = std::move(room);
            foreign = changed;
        });
        QTRY_VERIFY(lease.has_value());
        QVERIFY(!foreign);
        QCOMPARE(lease->queue.size(), 3);
    }

    void backgroundRefusesForeignQueueEdits() {
        Room seed;
        Turn turn(mcp::Mode::Background, seed.snapshot(), mcp::recordingKey("Solar", "Miles Davis"),
                  [](Room &room) { room.queue.append(QJsonObject{{"title", "Nardis"}, {"artist", "Bill Evans"}}); });
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, queueTrack(1)).contains("error"));
        turn.room->queue.removeLast();  // even if the room looks right again, the set has ended
        QVERIFY(exchange(turn.client, queueTrack(2)).contains("error"));
        QCOMPARE(turn.room->writes(), 0);
        bool settled = false, foreign = false;
        turn.proxy.gate().settle([&](std::optional<mcp::Snapshot> room, bool changed) {
            settled = !room;
            foreign = changed;
        });
        QTRY_VERIFY(settled);
        QVERIFY(foreign);
    }

    void backgroundRefusesStaleOrStoppedPlayback() {
        Room seed;
        const auto trigger = mcp::recordingKey("Solar", "Miles Davis");
        Turn stale(mcp::Mode::Background, seed.snapshot(), trigger, [](Room &room) {
            room.playing["title"] = "Blue in Green";
            room.playing["artist"] = "Bill Evans";
            room.queue.removeFirst();
        });
        QVERIFY(stale.open());
        QVERIFY(exchange(stale.client, queueTrack()).contains("error"));
        QCOMPARE(stale.room->writes(), 0);

        Turn paused(mcp::Mode::Background, seed.snapshot(), trigger,
                    [](Room &room) { room.playing["state"] = "paused"; });
        QVERIFY(paused.open());
        QVERIFY(exchange(paused.client, queueTrack()).contains("error"));
        QCOMPARE(paused.room->writes(), 0);
    }

    void backgroundDoesNotAppendAgainAfterAnEdit() {
        Room seed;
        seed.queue.removeLast();
        Turn turn(mcp::Mode::Background, seed.snapshot(), mcp::recordingKey("Solar", "Miles Davis"), [](Room &room) {
            room.queue.removeLast();
            room.appends = true;
        });
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, queueTrack(1)).contains("result"));
        turn.room->queue.removeFirst();
        QVERIFY(exchange(turn.client, queueTrack(2)).contains("error"));
        QCOMPARE(turn.room->writes(), 1);
    }

    void firstInteractiveWriteChecksTheRoom() {
        Turn turn(mcp::Mode::Interactive);
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, {{"jsonrpc", "2.0"}, {"id", 1}, {"method", "tools/list"}}).contains("result"));
        turn.room->queue.removeLast();  // another controller edits while Luna chooses a record
        QVERIFY(exchange(turn.client, queueTrack(2)).contains("error"));
        turn.room->queue.append(QJsonObject{{"title", "So What"}, {"artist", "Miles Davis"}});
        QVERIFY(exchange(turn.client, queueTrack(3)).contains("error"));  // don't work around a refusal
        QCOMPARE(turn.room->writes(), 0);
    }

    void firstInteractiveWriteChecksAnExistingLease() {
        Room seed;
        Turn turn(mcp::Mode::Interactive, seed.snapshot(), {}, [](Room &room) {
            room.queue.removeFirst();
        });
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, queueTrack()).contains("error"));
        QCOMPARE(turn.room->writes(), 0);
    }

    void explicitTransportDoesNotRequireQueueSupport() {
        Turn turn(mcp::Mode::Interactive, {}, {}, [](Room &room) { room.readableQueue = false; },
                  QStringLiteral("hqplayer:a"));
        QVERIFY(turn.open());
        for (const auto *action : {"repeat_off", "set_repeat", "shuffle_on", "set_shuffle", "set_pipeline"})
            QVERIFY(exchange(turn.client, hqpCall("hifi_control", {{"action", action}})).contains("error"));
        QVERIFY(turn.room->calls.isEmpty());
        const auto reply = exchange(turn.client, {{"jsonrpc", "2.0"}, {"id", 1}, {"method", "tools/call"},
            {"params", QJsonObject{{"name", "hifi_control"}, {"arguments", QJsonObject{{"action", "pause"}}}}}});
        QVERIFY(reply.contains("result"));
        QVERIFY(std::any_of(turn.room->calls.cbegin(), turn.room->calls.cend(),
                            [](const auto &call) { return call.first == u"hifi_control"; }));
        bool settled = false;
        turn.proxy.gate().settle([&](std::optional<mcp::Snapshot> lease, bool) { settled = !lease; });
        QTRY_VERIFY(settled);
    }

    void anAcceptedButUnobservedAppendCannotSeedASetOrBeRetried() {
        Turn turn(mcp::Mode::Interactive);
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, queueTrack()).contains("error"));
        QVERIFY(exchange(turn.client, queueTrack(2)).contains("error"));
        bool settled = false;
        turn.proxy.gate().settle([&](std::optional<mcp::Snapshot> lease, bool) { settled = !lease; });
        QTRY_VERIFY(settled);
        QCOMPARE(turn.room->writes(), 1);
    }

    void refusedPlaybackChangeCannotBeFollowedByAnAppend() {
        Turn turn(mcp::Mode::Interactive, {}, {}, [](Room &room) { room.refuseControl = true; });
        QVERIFY(turn.open());
        const auto reply = exchange(turn.client, hqpCall("hifi_control", {{"action", "play"}}));
        QVERIFY(reply.value("result").toObject().value("isError").toBool());
        QVERIFY(exchange(turn.client, queueTrack(2)).contains("error"));
        QCOMPARE(turn.room->writes(), 0);
    }

    void interactiveAppendRequiresCompleteRoomBoundQueue() {
        for (const auto &fields : {
                 QJsonObject{{"zone_id", "roon:b"}},
                 QJsonObject{{"zone_id", QJsonValue::Null}},
                 QJsonObject{{"truncated", true}},
                 QJsonObject{{"offset", 1}}}) {
            Turn turn(mcp::Mode::Interactive, {}, {}, [&](Room &room) { room.queueFields = fields; });
            QVERIFY(turn.open());
            QVERIFY(exchange(turn.client, queueTrack()).contains("error"));
            QCOMPARE(turn.room->writes(), 0);
        }
        Turn unavailable(mcp::Mode::Interactive, {}, {}, [](Room &room) { room.readableQueue = false; });
        QVERIFY(unavailable.open());
        QVERIFY(exchange(unavailable.client, queueTrack()).contains("error"));
        QCOMPARE(unavailable.room->writes(), 0);
    }

    void nativeQueueWithoutItsCurrentItemCannotAuthorizeAnAppend() {
        for (const auto *state : {"playing", "paused"}) {
            Turn turn(mcp::Mode::Interactive, {}, {}, [state](Room &room) {
                room.playing["state"] = QString::fromLatin1(state);
                room.queue = {};
                room.queueFields = {{"offset", 0}, {"count", 0}};
            });
            QVERIFY(turn.open());
            QVERIFY(exchange(turn.client, queueTrack()).contains("error"));
            QCOMPARE(turn.room->writes(), 0);
        }
    }

    void anIdenticalActiveQueueInAnotherGroupIsNotTheSameAppendTarget() {
        Turn turn(mcp::Mode::Interactive, {}, {}, [](Room &room) {
            room.queue.prepend(QJsonObject{{"title", "Solar"}, {"artist", "Miles Davis"}});
            room.queueFields = {{"queue", QJsonObject{{"queue_id", "first-group"}, {"current_index", 0}}}};
        }, QStringLiteral("musicassistant:a"));
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, {{"jsonrpc", "2.0"}, {"id", 1}, {"method", "tools/list"}}).contains("result"));
        turn.room->queueFields["queue"] = QJsonObject{{"queue_id", "second-group"}, {"current_index", 0}};
        QVERIFY(exchange(turn.client, queueTrack(2)).contains("error"));
        QCOMPARE(turn.room->writes(), 0);
    }

    void nativeRevisionChangeStopsAnAppendWithIdenticalDisplayRows() {
        Turn turn(mcp::Mode::Interactive, {}, {}, [](Room &room) {
            room.queue.prepend(QJsonObject{{"title", "Solar"}, {"artist", "Miles Davis"}});
            room.queueFields = {{"offset", 0}, {"guard", QJsonObject{{"revision", "before"}}}};
        });
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, {{"jsonrpc", "2.0"}, {"id", 1}, {"method", "tools/list"}}).contains("result"));
        turn.room->queueFields["guard"] = QJsonObject{{"revision", "after"}};
        QVERIFY(exchange(turn.client, queueTrack(2)).contains("error"));
        QCOMPARE(turn.room->writes(), 0);
    }

    void revokingWhileAWriteIsPendingDrainsWithoutAnotherCall() {
        Turn turn(mcp::Mode::Interactive);
        turn.room->pendingWrite = [](QJsonObject, QString) {};
        QVERIFY(turn.open());
        const auto frame = QJsonDocument(queueTrack()).toJson(QJsonDocument::Compact) + '\n';
        turn.client.write(frame + frame);
        QTRY_COMPARE(turn.room->writes(), 1);
        QVERIFY(!turn.proxy.gate().idle());
        turn.proxy.revoke();
        QVERIFY(!turn.proxy.gate().idle());
        const auto calls = turn.room->calls.size();
        std::exchange(turn.room->pendingWrite, mcp::Reply{})(Room::data({}, "accepted"), {});
        QVERIFY(turn.proxy.gate().idle());
        QCOMPARE(turn.room->calls.size(), calls);
        QCOMPARE(turn.room->writes(), 1);
    }

    void spotifyAccountQueueIsNotALease() {
        const auto playing = Room::data({{"zone_id", "spotify:a"}, {"state", "playing"}, {"title", "Solar"}});
        const auto accountQueue = Room::data({{"queue", QJsonArray{QJsonObject{{"name", "So What"}}}}});
        QVERIFY(!mcp::snapshot(playing, accountQueue));
    }

    void nativeQueueBelongsToTheRequestedRoomAndCurrentItem() {
        const auto playing = Room::data({{"zone_id", "lms:a"}, {"state", "playing"}, {"title", "Solar"},
                                         {"artist", "Miles Davis"}});
        const QJsonObject solar{{"three_line", QJsonObject{{"line1", "Solar"}, {"line2", "Miles Davis"}}}};
        QJsonObject page{{"zone_id", "lms:a"}, {"offset", 0}, {"count", 2}, {"items", QJsonArray{solar}},
                         {"queue_ref", "opaque"}, {"queue_revision", "snapshot"}};
        const auto room = mcp::snapshot(playing, Room::data(page));
        QVERIFY(room && room->truncated);
        QCOMPARE(room->queue, QStringList{mcp::recordingKey("Solar", "Miles Davis")});
        page.insert("zone_id", "lms:b");
        QVERIFY(!mcp::snapshot(playing, Room::data(page)));
    }

    void sameTitleByAnotherArtistIsNotProgression() {
        Room room;
        const auto before = room.snapshot();
        room.queue.removeFirst();
        room.playing["title"] = "Blue in Green";
        room.playing["artist"] = "An unrelated artist";
        QVERIFY(!mcp::follows(before, room.snapshot()));
    }

    void foreignEditAfterLastWriteIsNotLeased() {
        Turn turn(mcp::Mode::Interactive, {}, {}, [](Room &room) { room.appends = true; });
        QVERIFY(turn.open());
        QVERIFY(exchange(turn.client, queueTrack()).contains("result"));
        turn.room->queue.append(QJsonObject{{"title", "Nardis"}, {"artist", "Bill Evans"}});
        bool settled = false, foreign = false;
        turn.proxy.gate().settle([&](std::optional<mcp::Snapshot> room, bool changed) {
            settled = !room;
            foreign = changed;
        });
        QTRY_VERIFY(settled);
        QVERIFY(foreign);
    }
};

QTEST_MAIN(LocalProxyTest)
#include "localproxy_test.moc"
