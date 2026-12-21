#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QTcpServer>
#include <QTcpSocket>
#include <QtTest>

#include <functional>

#include "facts.h"
#include "music.h"

namespace {

using Respond = std::function<void(QJsonObject)>;
using Handler = std::function<void(const QByteArray &line, const QJsonObject &rpc, Respond respond)>;

// A loopback bridge: one request per connection, answered whenever the handler calls respond.
void serve(QTcpServer &bridge, Handler handle) {
    QObject::connect(&bridge, &QTcpServer::newConnection, &bridge, [&bridge, handle] {
        auto *socket = bridge.nextPendingConnection();
        QObject::connect(socket, &QTcpSocket::readyRead, socket,
                         [socket, handle, wire = QByteArray(), handled = false]() mutable {
            wire += socket->readAll();
            const auto headers = wire.indexOf("\r\n\r\n");
            if (handled || headers < 0)
                return;
            QJsonObject rpc;
            if (wire.startsWith("POST ")) {
                rpc = QJsonDocument::fromJson(wire.mid(headers + 4)).object();
                if (rpc.isEmpty())
                    return;
            }
            handled = true;
            handle(wire.first(wire.indexOf("\r\n")), rpc, [socket](QJsonObject data) {
                if (!socket->isOpen())
                    return;
                const auto json = QJsonDocument(data).toJson(QJsonDocument::Compact);
                socket->write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n"
                              "Content-Length: " + QByteArray::number(json.size()) + "\r\n\r\n" + json);
                socket->disconnectFromHost();
            });
        });
    });
}

QJsonObject toolResult(const QJsonObject &rpc, const QJsonValue &data = {}) {
    QJsonObject envelope{{"outcome", data.isNull() ? "accepted" : "ok"}};
    if (!data.isNull())
        envelope.insert("data", data);
    return {{"id", rpc["id"]}, {"jsonrpc", "2.0"},
            {"result", QJsonObject{{"structuredContent", envelope}}}};
}

const QVariantMap playing{{"title", "Opener"}, {"artist", "Ada"}, {"album", "First"}};

} // namespace

class MusicTest : public QObject {
    Q_OBJECT

private slots:
    void localDetailsKeepTrackCreditsAndTechnicalFactsWhenEnrichmentIsSparse() {
        const QJsonObject track{{"duration", 200}, {"genre", "Jazz"}, {"composer", "Ada"},
                                {"format", "FLAC"}, {"sampleRate", 44100}, {"bitDepth", 24},
                                {"discNumber", 1}, {"trackNumber", 3}};
        QJsonObject view{{"track", track}};
        const auto sparse = Facts::native(view);
        for (const auto *fact : {"Genres: Jazz", "Composer: Ada", "Duration: 3:20", "Format: FLAC",
                                 "Sample rate: 44100 Hz", "Bit depth: 24 bit", "Disc: 1", "Track: 3"})
            QVERIFY2(sparse.contains(fact), fact);

        view["genres"] = QJsonArray{"Vocal Jazz"};
        view["credits"] = QJsonArray{QJsonObject{{"name", "Ada"}, {"role", 1}}};
        const auto enriched = Facts::native(view);
        QVERIFY(enriched.contains("Genres: Vocal Jazz"));
        QVERIFY(!enriched.contains("Genres: Jazz"));
        QVERIFY(!enriched.contains("Composer: Ada"));
        QVERIFY(enriched.contains("Credits: Ada — Composer"));
    }

    void localQueuePagesMarkOnlyTheCorroboratedFirstRowCurrent() {
        const QJsonObject first{{"items", QJsonArray{QJsonObject{{"title", "Opener"}, {"artist", "Ada"},
                                                                 {"album", "First"}, {"duration", 200}},
                                                     QJsonObject{{"title", "Second"}, {"artist", "Ada"}}}},
                                {"next", 2}, {"partial", false}};
        auto queue = MusicLocal::queuePage(first, 0, playing);
        QCOMPARE(queue["status"].toString(), "ready");
        auto items = queue["items"].toList();
        QCOMPARE(items.size(), 2);
        QVERIFY(items[0].toMap()["current"].toBool());
        QCOMPARE(items[0].toMap()["durationSeconds"].toDouble(), 200.0);
        QVERIFY(!items[1].toMap().contains("current"));
        QCOMPARE(queue["next"].toLongLong(), qint64(2));
        QVERIFY(queue["truncated"].toBool());

        // A later page repeating the recording isn't the playing item.
        const QJsonObject later{{"items", QJsonArray{QJsonObject{{"title", "Opener"}, {"artist", "Ada"}}}},
                                {"next", QJsonValue::Null}, {"partial", false}};
        queue = MusicLocal::queuePage(later, 2, playing);
        QVERIFY(!queue["items"].toList()[0].toMap().contains("current"));
        QVERIFY(!queue.contains("next"));
        QVERIFY(!queue["truncated"].toBool());

        // A title-only match isn't corroborated, and a next that doesn't advance never pages.
        const QJsonObject loose{{"items", QJsonArray{QJsonObject{{"title", "Opener"}, {"current", true}}}},
                                {"next", 0}, {"partial", true}};
        queue = MusicLocal::queuePage(loose, 0, playing);
        QVERIFY(!queue["items"].toList()[0].toMap().contains("current"));
        QVERIFY(!queue.contains("next"));
        QVERIFY(queue["truncated"].toBool());

        QCOMPARE(MusicLocal::queuePage({}, 0, playing)["status"].toString(), "unavailable");
    }

    void localVolumeNeedsARangeAndCarriesItsOutput() {
        QJsonObject room{{"volume", 30}, {"volumeMin", 0}, {"volumeMax", 100}, {"volumeStep", 1},
                         {"volumeScale", "percentage"}, {"outputID", "out-1"}};
        const auto control = MusicLocal::volumeControl(room);
        QCOMPARE(control["value"].toDouble(), 30.0);
        QCOMPARE(control["output_id"].toString(), "out-1");
        QCOMPARE(control["scale"].toString(), "percentage");
        room.remove("outputID");
        QVERIFY(!MusicLocal::volumeControl(room).contains("output_id"));
        room["volumeStep"] = QJsonValue::Null;
        QVERIFY(MusicLocal::volumeControl(room).isEmpty());
        room["volumeStep"] = 0;
        QVERIFY(MusicLocal::volumeControl(room).isEmpty());
        room["volumeStep"] = 1;
        room["volumeMax"] = room["volumeMin"].toDouble();
        QVERIFY(MusicLocal::volumeControl(room).isEmpty());
    }

    void artworkMustBeARecognisedImage() {
        QCOMPARE(MusicLocal::imageType(QByteArray("\x89PNG\r\n\x1a\n....", 12)), QByteArray("image/png"));
        QCOMPARE(MusicLocal::imageType(QByteArray("\xff\xd8\xff\xe0", 4)), QByteArray("image/jpeg"));
        QCOMPARE(MusicLocal::imageType(QByteArray("RIFF\x10\0\0\0WEBPVP8 ", 16)), QByteArray("image/webp"));
        QVERIFY(MusicLocal::imageType("<html>signed URL</html>").isEmpty());
        QVERIFY(MusicLocal::imageType({}).isEmpty());
    }

    void volumeGestureCannotFollowAChangedOutputOrRoom() {
        QTcpServer bridge;
        QVERIFY(bridge.listen(QHostAddress::LocalHost));
        QString loungeOutput = "amp:first";
        QJsonObject write;
        serve(bridge, [&](const QByteArray &line, const QJsonObject &rpc, Respond respond) {
            const auto volume = [](const QString &output) -> QJsonObject {
                return {{"output_id", output}, {"value", -25.0}, {"min", -60.0}, {"max", -10.0},
                        {"step", 0.5}, {"scale", "decibel"}};
            };
            if (line.startsWith("GET /zones ")) {
                respond({{"zones", QJsonArray{
                    QJsonObject{{"zone_id", "lms:a"}, {"zone_name", "Lounge"},
                                {"volume_control", volume(loungeOutput)}},
                    QJsonObject{{"zone_id", "lms:b"}, {"zone_name", "Study"},
                                {"volume_control", volume("amp:study")}}}}});
                return;
            }
            const auto params = rpc["params"].toObject();
            const auto args = params["arguments"].toObject();
            if (params["name"] == "hifi_now_playing") {
                respond(toolResult(rpc, QJsonObject{{"zone_id", args["zone_id"]}, {"state", "playing"},
                                                    {"title", "Opener"}}));
            } else if (params["name"] == "hifi_control") {
                write = args;
                respond(toolResult(rpc));
            }
        });

        Music player;
        player.connectBridge(QString("http://127.0.0.1:%1").arg(bridge.serverPort()), {});
        player.selectZone("lms:a");
        const auto revision = [&] { return player.volume().value("revision").toString(); };
        QTRY_VERIFY(!revision().isEmpty());
        const auto first = revision();
        loungeOutput = "amp:replacement";
        player.refresh();
        QTRY_VERIFY(revision() != first && !revision().isEmpty());
        QVERIFY(!player.setVolume(-24.0, first));

        const auto second = revision();
        player.selectZone("lms:b");
        QTRY_VERIFY(!revision().isEmpty());
        QVERIFY(!player.setVolume(-24.0, second));
        QVERIFY(player.setVolume(-24.0, revision()));
        QTRY_VERIFY(!write.isEmpty());
        QCOMPARE(write.value("zone_id").toString(), "lms:b");
        QCOMPARE(write.value("action").toString(), "volume_set");
        QCOMPARE(write.value("value").toDouble(), -24.0);
    }

    void cancellingASubmittedHandoffKeepsItsWriteInTheGate_data() {
        QTest::addColumn<bool>("uncertain");
        QTest::newRow("settled-write") << false;
        QTest::newRow("uncertain-write") << true;
    }

    void cancellingASubmittedHandoffKeepsItsWriteInTheGate() {
        QFETCH(bool, uncertain);
        QTcpServer bridge;
        QVERIFY(bridge.listen(QHostAddress::LocalHost));
        std::function<void()> confirmWrite;
        int writes = 0;
        serve(bridge, [&](const QByteArray &line, const QJsonObject &rpc, Respond respond) {
            const QJsonArray zones{QJsonObject{{"zone_id", "roon:a"}, {"zone_name", "Lounge"}, {"state", "playing"}},
                                   QJsonObject{{"zone_id", "roon:b"}, {"zone_name", "Study"}, {"state", "paused"}}};
            if (line.startsWith("GET /zones "))
                return respond({{"zones", zones}});
            const auto name = rpc["params"]["name"].toString();
            if (name == "hifi_now_playing") {
                respond(toolResult(rpc, QJsonObject{{"zone_id", "roon:a"}, {"state", "playing"},
                                                    {"title", "Opener"}, {"artist", "Ada"}, {"album", "First"}}));
            } else if (name == "hifi_capabilities") {
                const QJsonArray caps{QJsonObject{{"capability", "queue_transfer"}, {"support", "supported"}}};
                const QJsonArray providers{QJsonObject{{"provider", "roon"}, {"capabilities", caps}}};
                respond(toolResult(rpc, QJsonObject{{"providers", providers}}));
            } else if (name == "hifi_zones") {
                respond(toolResult(rpc, zones));
            } else if (name == "hifi_queue") {
                QCOMPARE(rpc["params"]["arguments"]["action"].toString(), "transfer");
                ++writes;
                confirmWrite = [rpc, respond, uncertain] {
                    if (uncertain)
                        respond({{"id", rpc["id"]}, {"jsonrpc", "2.0"}, {"error", QJsonObject{{"message", "Unconfirmed"}}}});
                    else
                        respond(toolResult(rpc));
                };
            }
        });

        Music player;
        QSignalSpy tracks(&player, &Music::trackChanged);
        QSignalSpy drained(&player, &Music::handoffDrained);
        QSignalSpy finished(&player, &Music::moveFinished);
        QSignalSpy rooms(&player, &Music::zonesChanged);
        player.connectBridge(QString("http://127.0.0.1:%1").arg(bridge.serverPort()), {});
        player.selectZone("roon:a");
        QTRY_COMPARE(tracks.last().first().toMap()["title"].toString(), "Opener");
        QTRY_VERIFY(!rooms.isEmpty());
        player.movePlayback("Study", "transfer");
        QTRY_VERIFY(confirmWrite);
        player.cancelMove();
        QVERIFY(player.handoffDraining());
        player.movePlayback("Study", "transfer");
        QCOMPARE(finished.size(), 1);
        QVERIFY(finished.first().first().toString().isEmpty());
        QCOMPARE(drained.size(), 0);
        QCOMPARE(writes, 1);

        confirmWrite();
        QTRY_COMPARE(drained.size(), 1);
        QCOMPARE(drained.first().first().toString().isEmpty(), !uncertain);
        QVERIFY(!player.handoffDraining());
        QCOMPARE(finished.size(), 1); // A late success never repins the cancelled destination.
    }

    void movingIntoAPlayingRoomWithAQueueReplacesItWithoutAsking() {
        QTcpServer bridge;
        QVERIFY(bridge.listen(QHostAddress::LocalHost));
        bool written = false;
        QJsonObject write;
        serve(bridge, [&](const QByteArray &line, const QJsonObject &rpc, Respond respond) {
            const QJsonArray zones{
                QJsonObject{{"zone_id", "lms:a"}, {"zone_name", "Lounge"}, {"state", written ? "stopped" : "playing"}},
                QJsonObject{{"zone_id", "lms:b"}, {"zone_name", "Study"}, {"state", "playing"}}};
            if (line.startsWith("GET /zones "))
                return respond({{"zones", zones}});
            if (rpc.isEmpty())
                return;
            const auto args = rpc["params"]["arguments"].toObject();
            const auto name = rpc["params"]["name"].toString();
            if (name == "hifi_now_playing") {
                respond(toolResult(rpc, QJsonObject{{"zone_id", args["zone_id"]}, {"state", "playing"},
                                                    {"title", "Opener"}, {"artist", "Ada"}, {"album", "First"}}));
            } else if (name == "hifi_capabilities") {
                const QJsonArray caps{QJsonObject{{"capability", "queue_transfer"}, {"support", "supported"}}};
                const QJsonArray providers{QJsonObject{{"provider", "lms"}, {"capabilities", caps}}};
                respond(toolResult(rpc, QJsonObject{{"providers", providers}}));
            } else if (name == "hifi_zones") {
                respond(toolResult(rpc, zones));
            } else if (name == "hifi_queue" && args["action"] == "read" && args["zone_id"] == "lms:b") {
                respond(toolResult(rpc, QJsonObject{{"zone_id", "lms:b"}, {"count", 2}, {"offset", 0},
                                                    {"queue_ref", "ref-b"}, {"queue_revision", "rev-7"},
                                                    {"items", QJsonArray{QJsonObject{{"title", "Theirs"}},
                                                                         QJsonObject{{"title", "Next"}}}}}));
            } else if (name == "hifi_queue" && args["action"] == "read") {
                respond(toolResult(rpc, QJsonObject{{"zone_id", "lms:a"}, {"count", 1}, {"offset", 0},
                                                    {"items", QJsonArray{QJsonObject::fromVariantMap(playing)}}}));
            } else if (name == "hifi_queue") {
                write = args;
                written = true;
                respond(toolResult(rpc, QJsonObject{{"status", "confirmed"}}));
            }
        });

        Music player;
        QSignalSpy tracks(&player, &Music::trackChanged);
        QSignalSpy rooms(&player, &Music::zonesChanged);
        QSignalSpy finished(&player, &Music::moveFinished);
        player.connectBridge(QString("http://127.0.0.1:%1").arg(bridge.serverPort()), {});
        player.selectZone("lms:a");
        QTRY_COMPARE(tracks.last().first().toMap()["title"].toString(), "Opener");
        QTRY_VERIFY(!rooms.isEmpty());
        player.movePlayback("Study", "transfer");
        QTRY_VERIFY(written);
        QCOMPARE(write["action"].toString(), "transfer");
        QCOMPARE(write["zone_id"].toString(), "lms:a");
        QCOMPARE(write["target_zone_id"].toString(), "lms:b");
        QCOMPARE(write["queue_ref"].toString(), "ref-b");
        QCOMPARE(write["queue_revision"].toString(), "rev-7");
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(finished.first().first().toString(), "lms:b");
    }

    void queueLowFiresWhenTheSetRanDryButNotWhenPaused_data() {
        QTest::addColumn<QString>("state");
        QTest::addColumn<bool>("low");
        QTest::newRow("stopped") << "stopped" << true;
        QTest::newRow("paused") << "paused" << false;
    }

    void queueLowFiresWhenTheSetRanDryButNotWhenPaused() {
        QFETCH(QString, state);
        QFETCH(bool, low);
        QTcpServer bridge;
        QVERIFY(bridge.listen(QHostAddress::LocalHost));
        int reads = 0;
        serve(bridge, [&](const QByteArray &line, const QJsonObject &rpc, Respond respond) {
            if (line.startsWith("GET /zones "))
                return respond({{"zones", QJsonArray{QJsonObject{{"zone_id", "lms:a"}, {"zone_name", "Lounge"}}}}});
            if (rpc.isEmpty())
                return;
            const auto name = rpc["params"]["name"].toString();
            if (name == "hifi_now_playing") {
                respond(toolResult(rpc, QJsonObject{{"zone_id", "lms:a"}, {"state", state},
                                                    {"title", "Opener"}, {"artist", "Ada"}, {"album", "First"}}));
            } else if (name == "hifi_queue") {
                ++reads;
                respond(toolResult(rpc, QJsonObject{{"zone_id", "lms:a"}, {"count", 0}, {"offset", 0},
                                                    {"items", QJsonArray{}}}));
            }
        });

        Music player;
        QSignalSpy tracks(&player, &Music::trackChanged);
        QSignalSpy lowSpy(&player, &Music::queueLow);
        player.connectBridge(QString("http://127.0.0.1:%1").arg(bridge.serverPort()), {});
        player.selectZone("lms:a");
        QTRY_COMPARE(tracks.last().first().toMap()["state"].toString(), state);
        const auto before = reads;
        player.checkQueue();
        QTRY_VERIFY(reads > before);
        if (low)
            QTRY_VERIFY(!lowSpy.isEmpty());
        else {
            QTest::qWait(200);
            QVERIFY(lowSpy.isEmpty());
        }
    }

    void bridgeQueuePagesAndSettlesStaleToolRepliesWithoutData() {
        QTcpServer bridge;
        QVERIFY(bridge.listen(QHostAddress::LocalHost));
        Respond heldSearch;
        QJsonObject heldRpc;
        QJsonObject transport;
        serve(bridge, [&](const QByteArray &line, const QJsonObject &rpc, Respond respond) {
            if (line.startsWith("GET /zones ")) {
                respond({{"zones", QJsonArray{QJsonObject{{"zone_id", "lms:a"}, {"zone_name", "Lounge"}},
                                              QJsonObject{{"zone_id", "lms:b"}, {"zone_name", "Study"}}}}});
                return;
            }
            if (rpc.isEmpty())
                return; // Events and artwork stay open; nothing here depends on them.
            const auto params = rpc["params"].toObject();
            const auto args = params["arguments"].toObject();
            const auto name = params["name"].toString();
            if (name == "hifi_now_playing") {
                respond(toolResult(rpc, QJsonObject{{"zone_id", args["zone_id"]},
                                                    {"state", transport.isEmpty() ? "playing" : "paused"},
                                                    {"title", "Opener"}, {"artist", "Ada"}, {"album", "First"}}));
            } else if (name == "hifi_queue" && !args.contains("offset")) {
                respond(toolResult(rpc, QJsonObject{{"zone_id", "lms:a"}, {"count", 3}, {"offset", 0},
                                                    {"items", QJsonArray{QJsonObject::fromVariantMap(playing),
                                                                         QJsonObject{{"title", "Second"}}}}}));
            } else if (name == "hifi_queue") {
                QCOMPARE(args["offset"].toInt(), 2);
                respond(toolResult(rpc, QJsonObject{{"zone_id", "lms:a"}, {"count", 3}, {"offset", 2},
                                                    {"items", QJsonArray{QJsonObject{{"title", "Third"}}}}}));
            } else if (name == "hifi_search") {
                heldSearch = respond;
                heldRpc = rpc;
            } else if (name == "hifi_control") {
                transport = args;
                respond(toolResult(rpc));
            }
        });

        Music player;
        QSignalSpy tracks(&player, &Music::trackChanged);
        player.connectBridge(QString("http://127.0.0.1:%1").arg(bridge.serverPort()), {});
        // Capability keys are present before any track: a bridge refuses what it can't do,
        // and reports no position to seek from.
        QVERIFY(!tracks.isEmpty());
        const auto blank = tracks.last().first().toMap();
        for (const auto *key : {"canSkip", "canSearch", "canQueue", "canReadQueue"})
            QVERIFY2(blank[key].toBool(), key);
        QVERIFY(!blank["canSeek"].toBool());
        QVERIFY(!player.seek(10));

        player.selectZone("lms:a");
        QTRY_COMPARE(tracks.last().first().toMap()["title"].toString(), "Opener");
        player.readQueue();
        QTRY_COMPARE(player.queue()["status"].toString(), "ready");
        QCOMPARE(player.queue()["next"].toLongLong(), qint64(2));
        QVERIFY(player.queue()["truncated"].toBool());
        player.loadMoreQueue();
        QTRY_COMPARE(player.queue()["items"].toList().size(), 3);
        const auto items = player.queue()["items"].toList();
        QVERIFY(items[0].toMap()["current"].toBool());
        QCOMPARE(items[2].toMap()["title"].toString(), "Third");
        QVERIFY(!items[2].toMap().contains("current"));
        QVERIFY(!player.queue().contains("next"));
        QVERIFY(!player.queue()["truncated"].toBool());

        int answers = 0;
        QJsonValue answer;
        player.bridgeTool("hifi_search", {{"query", "Ada"}}, [&](QJsonValue data, QString error) {
            ++answers;
            QVERIFY(error.isEmpty());
            answer = data;
        });
        QTRY_VERIFY(heldSearch);
        QVERIFY(player.transport("pause"));
        QTRY_COMPARE(transport["action"].toString(), "pause");
        QCOMPARE(transport["zone_id"].toString(), "lms:a");
        QTRY_COMPARE(tracks.last().first().toMap()["state"].toString(), "paused");
        QCOMPARE(answers, 0);
        heldSearch(toolResult(heldRpc, QJsonArray{QJsonObject{{"title", "Opener"}}}));
        QTRY_COMPARE(answers, 1);
        QCOMPARE(answer.toArray().first().toObject()["title"].toString(), "Opener");

        // A reply that arrives after the room changed belongs to the old room:
        // the caller still learns the call settled, without its data.
        heldSearch = {};
        QJsonValue stale;
        QString staleError;
        player.bridgeTool("hifi_search", {{"query", "Ada"}}, [&](QJsonValue data, QString error) {
            ++answers;
            stale = data;
            staleError = error;
        });
        QTRY_VERIFY(heldSearch);
        player.selectZone("lms:b");
        heldSearch(toolResult(heldRpc, QJsonArray{QJsonObject{{"title", "Old room"}}}));
        QTRY_COMPARE(answers, 2);
        QVERIFY(!staleError.isEmpty());
        QVERIFY(stale.isUndefined() || stale.isNull());

        // The same selection on a new connection does not inherit old data.
        heldSearch = {};
        staleError.clear();
        player.bridgeTool("hifi_search", {{"query", "Ada"}}, [&](QJsonValue data, QString error) {
            ++answers;
            stale = data;
            staleError = error;
        });
        QTRY_VERIFY(heldSearch);
        player.connectBridge({}, {});
        heldSearch(toolResult(heldRpc, QJsonArray{QJsonObject{{"title", "Old connection"}}}));
        QTRY_COMPARE(answers, 3);
        QVERIFY(!staleError.isEmpty());
        QVERIFY(stale.isUndefined() || stale.isNull());
    }
};

QTEST_MAIN(MusicTest)
#include "music_test.moc"
