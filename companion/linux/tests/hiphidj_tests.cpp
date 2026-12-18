#include <QDir>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLocalServer>
#include <QLocalSocket>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickItem>
#include <QQuickStyle>
#include <QQuickWindow>
#include <QRegularExpression>
#include <QTemporaryDir>
#include <QTcpServer>
#include <QTcpSocket>
#include <QtTest>
#include <functional>
#include <utility>

#include "backend.h"
#include "facts.h"
#include "music.h"
#include "session.h"
#include "theme.h"
#include "translator.h"

namespace {

bool write(const QString &path, const QByteArray &contents) {
    QFile file(path);
    return file.open(QIODevice::WriteOnly) && file.write(contents) == contents.size();
}

int lines(const QString &path) {
    QFile file(path);
    return file.open(QIODevice::ReadOnly) ? file.readAll().count('\n') : 0;
}

using BridgeReply = std::function<void(QJsonObject)>;

QJsonObject toolResult(const QJsonObject &rpc, QJsonObject data) {
    return {{"id", rpc["id"]}, {"jsonrpc", "2.0"},
            {"result", QJsonObject{{"structuredContent", QJsonObject{{"data", std::move(data)}}}}}};
}

template <typename Handler>
void serveLoopback(QTcpServer &bridge, Handler handle) {
    QObject::connect(&bridge, &QTcpServer::newConnection, &bridge, [&bridge, handle] {
        auto *socket = bridge.nextPendingConnection();
        QObject::connect(socket, &QTcpSocket::readyRead, socket,
                         [socket, handle, wire = QByteArray(), handled = false]() mutable {
            wire += socket->readAll();
            const auto headers = wire.indexOf("\r\n\r\n");
            if (handled || headers < 0)
                return;
            QJsonObject rpc;
            if (wire.startsWith("POST /mcp ") || wire.startsWith("POST /jsonrpc.js ")) {
                rpc = QJsonDocument::fromJson(wire.mid(headers + 4)).object();
                if (rpc.isEmpty())
                    return;
            }
            handled = true;
            handle(wire.first(wire.indexOf("\r\n")), rpc, [socket](QJsonObject data) {
                if (!socket->isOpen())
                    return;
                const auto json = QJsonDocument(data).toJson(QJsonDocument::Compact);
                socket->write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: "
                              + QByteArray::number(json.size()) + "\r\n\r\n" + json);
                socket->disconnectFromHost();
            });
        });
    });
}

// The window's item with this objectName. What a Repeater, ListView or Loader
// makes isn't a QObject child of the window, so findChild never finds it; walk
// the items instead. Popups aren't items: find those with findChild.
QQuickItem *item(QQuickItem *from, const QString &name) {
    for (auto *child : from->childItems()) {
        if (child->objectName() == name)
            return child;
        if (auto *found = item(child, name))
            return found;
    }
    return nullptr;
}

// A hyprctl that answers with response.json beside it and counts its calls.
QString fakeHyprctl(const QString &directory) {
    const QString command = directory + "/hyprctl";
    write(command, "#!/bin/bash\necho >> '" + directory.toUtf8() + "/calls'\ncat '" + directory.toUtf8() +
                       "/response.json'\n");
    QFile::setPermissions(command, QFile::ReadOwner | QFile::WriteOwner | QFile::ExeOwner);
    return command;
}

QJsonObject readCatalog(const QString &path) {
    QFile file(path);
    return file.open(QIODevice::ReadOnly) ? QJsonDocument::fromJson(file.readAll()).object() : QJsonObject();
}

// The placeholders in a text, sorted: %1 to %99, and the count (%n, %Ln).
QStringList placeholders(const QString &text) {
    static const QRegularExpression placeholder("%L?(?:[1-9][0-9]?|n)");
    QStringList found;
    for (auto it = placeholder.globalMatch(text); it.hasNext();)
        found << it.next().captured();
    found.sort();
    return found;
}

// Every text the sources hand to qsTr() or tr(), and whether a call passes it
// a count. It walks the code a token at a time, so a string never hides a
// comment or the other way round, C++'s adjacent literals join, and QML's
// single quotes count. A text that isn't a literal can't be in a catalog.
QMap<QString, bool> translatables(const QString &folder, QStringList *problems) {
    QMap<QString, bool> found;
    for (const QFileInfo &info : QDir(folder).entryInfoList({"*.qml", "*.js", "*.cpp", "*.h"}, QDir::Files)) {
        QFile file(info.filePath());
        if (!file.open(QIODevice::ReadOnly))
            continue;
        const QString code = QString::fromUtf8(file.readAll());
        qsizetype i = 0;
        auto literal = [&](QString *text) {
            const QChar quote = code[i++];
            for (; i < code.size() && code[i] != quote; ++i) {
                if (code[i] == '\\' && i + 1 < code.size()) {
                    const QChar escaped = code[++i];
                    const int digits = escaped == 'u' ? 4 : escaped == 'x' ? 2 : 0;
                    bool hex = false;
                    const ushort unit = code.mid(i + 1, digits).toUShort(&hex, 16);
                    if (digits && hex) {
                        *text += QChar(unit);
                        i += digits;
                    } else {
                        *text += escaped == 'n' ? QChar('\n') : escaped == 't' ? QChar('\t') : escaped;
                    }
                } else {
                    *text += code[i];
                }
            }
            ++i;
        };
        auto skipSpace = [&] {
            while (i < code.size() && code[i].isSpace())
                ++i;
        };
        while (i < code.size()) {
            const QChar c = code[i];
            if (code.mid(i, 2) == "//") {
                i = code.indexOf('\n', i);
                if (i < 0)
                    break;
            } else if (code.mid(i, 2) == "/*") {
                i = code.indexOf("*/", i + 2);
                if (i < 0)
                    break;
                i += 2;
            } else if (c == '"' || c == '\'') {
                QString skipped;
                literal(&skipped);
            } else if (c.isLetter() || c == '_') {
                const qsizetype start = i;
                while (i < code.size() && (code[i].isLetterOrNumber() || code[i] == '_'))
                    ++i;
                const QString word = code.mid(start, i - start);
                skipSpace();
                if ((word != "qsTr" && word != "tr") || i >= code.size() || code[i] != '(')
                    continue;
                ++i;
                skipSpace();
                if (i >= code.size() || (code[i] != '"' && code[i] != '\'')) {
                    *problems << info.fileName() + ": not a literal: " + code.mid(start, 40);
                    continue;
                }
                QString text;
                do {
                    literal(&text);
                    skipSpace();
                } while (i < code.size() && code[i] == '"');
                // The arguments after the text, to the call's closing parenthesis.
                int depth = 0, commas = 0;
                while (i < code.size()) {
                    const QChar d = code[i];
                    if (d == '"' || d == '\'') {
                        QString skipped;
                        literal(&skipped);
                        continue;
                    }
                    if (d == '(' || d == '[' || d == '{')
                        ++depth;
                    else if ((d == ')' || d == ']' || d == '}') && depth-- == 0)
                        break;
                    else if (d == ',' && depth == 0)
                        ++commas;
                    ++i;
                }
                found[text] = found.value(text) || commas >= 2;
            } else {
                ++i;
            }
        }
    }
    return found;
}

} // namespace

class HiphiDjTests : public QObject {
    Q_OBJECT

  private slots:
    void initTestCase() { QQuickStyle::setStyle("Material"); }

    void voiceRejectsInvalidAudioAndUnavailableRooms() {
        Voice voice;
        QSignalSpy failed(&voice, &Voice::failed);
        QSignalSpy transcript(&voice, &Voice::transcript);
        voice.transcribe(QByteArray(32000, 0));
        voice.transcribe(QByteArray(7001, 'x'));
        voice.transcribe(QByteArray(Voice::maxBytes + 2, 'x'));
        QCOMPARE(failed.count(), 3);
        QCOMPARE(transcript.count(), 0);
        QTemporaryDir dir;
        Backend dj(dir.path());
        QVERIFY(!dj.submitVoice(QByteArray(32000, 'x')));
        dj.toggleVoice();
        QVERIFY(!dj.recording());
        QVERIFY(!dj.property("busy").toBool());
    }

    void transportUsesObservedRoomState() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        dj.setProperty("zoneId", "roon:test");
        dj.setProperty("zones", QVariantList{QVariantMap{{"id", "roon:test"}}});
        for (const auto &state : {"paused", "playing", "stopped", "unknown"}) {
            dj.setProperty("track", QVariantMap{{"state", state}, {"title", "A"}});
            const QString expected = QString(state) == "playing" ? "pause" : QString(state) == "unknown" ? "" : "play";
            QCOMPARE(dj.transportAction(), expected);
            QVERIFY(!dj.transport(expected == "play" ? "pause" : "play"));
        }
        dj.setProperty("track", QVariantMap{{"state", "stopped"}});
        QVERIFY(dj.transportAction().isEmpty());
        dj.setProperty("track", QVariantMap{{"state", "paused"}});
        dj.setProperty("zones", QVariantList{});
        QVERIFY(!dj.transport("play"));
    }

    void likesFollowTheRecordingAndRejectStaleActions() {
        QTemporaryDir dir;
        const QVariantMap song{{"title", "Night Game"}, {"artist", "Paul Simon"}, {"album", "Still Crazy"}};
        auto pin = [&](Backend &dj) {
            dj.setProperty("zones", QVariantList{QVariantMap{{"id", "roon:a"}}, QVariantMap{{"id", "roon:b"}}});
            dj.selectZone("roon:a");
            dj.setProperty("track", song);
        };
        {
            Backend dj(dir.path());
            pin(dj);
            const auto revision = dj.property("trackRevision").toString();
            QVERIFY(!revision.isEmpty());
            QVERIFY(dj.setLiked(true, revision));
            QVERIFY(dj.setLiked(true, revision));
            QVERIFY(dj.property("liked").toBool());
            auto other = song;
            other["album"] = "Live";
            dj.setProperty("track", other);
            QVERIFY(!dj.property("liked").toBool());
            QVERIFY(!dj.setLiked(true, revision));
            QVERIFY(!dj.nextTrack(revision));
            dj.setProperty("track", song);
            QVERIFY(!dj.setLiked(false, revision));
            QVERIFY(dj.property("liked").toBool());
            const auto latest = dj.property("trackRevision").toString();
            dj.selectZone("roon:b");
            dj.setProperty("track", song);
            QVERIFY(!dj.setLiked(false, latest));
            QVERIFY(dj.property("liked").toBool());
        }
        Backend restored(dir.path());
        pin(restored);
        QVERIFY(restored.property("liked").toBool());
        QVERIFY(restored.setLiked(false, restored.property("trackRevision").toString()));
        Backend afterUndo(dir.path());
        pin(afterUndo);
        QVERIFY(!afterUndo.property("liked").toBool());
    }
    void movePlayback_data() {
        QTest::addColumn<QString>("scenario");
        QTest::addColumn<int>("writes");
        QTest::addColumn<bool>("follow");
        for (const auto *scenario : {"unmentioned", "question", "ambiguous", "occupied", "changed", "unsupported",
                                     "wrongProvider", "sameRoom", "unavailable"})
            QTest::newRow(scenario) << QString(scenario) << 0 << false;
        for (const auto *scenario : {"refused", "wrongTrack", "stillPlaying", "cancelled"})
            QTest::newRow(scenario) << QString(scenario) << 1 << false;
        QTest::newRow("move to hqp") << QString("roon") << 1 << true;
        QTest::newRow("move an active set") << QString("musicassistant") << 1 << true;
        for (const auto *scenario : {"roonCopy", "lmsDecline", "lmsSwapEmpty", "lmsBadGuard",
                                     "lmsWrongQueue", "lmsNoCount", "lmsCancelled", "lmsChanged", "lmsMention",
                                     "lmsDisconnected", "lmsInterrupted"})
            QTest::newRow(scenario) << QString(scenario) << 0 << false;
        for (const auto *scenario : {"lmsCopy", "lmsOverwrite", "lmsCopyYes", "lmsStale", "lmsAccepted", "lmsWrongTrack"})
            QTest::newRow(scenario) << QString(scenario) << 1 << false;
        for (const auto *scenario : {"lmsPaused", "lmsMoveYes", "lmsSwap"})
            QTest::newRow(scenario) << QString(scenario) << 1 << true;
    }

    void movePlayback() {
        QFETCH(QString, scenario);
        QFETCH(int, writes);
        QFETCH(bool, follow);
        QTemporaryDir dir;
        const auto savedPath = qgetenv("PATH");
        const auto savedData = qgetenv("XDG_DATA_HOME");
        const auto restore = qScopeGuard([&] {
            qputenv("PATH", savedPath);
            if (savedData.isNull()) qunsetenv("XDG_DATA_HOME");
            else qputenv("XDG_DATA_HOME", savedData);
        });
        qputenv("XDG_DATA_HOME", dir.path().toUtf8());
        qputenv("PATH", dir.path().toUtf8() + ":" + savedPath);
        const auto codex = dir.filePath("codex");
        // A model can propose a room, never report a successful move on its own.
        QVERIFY(write(codex, R"(#!/bin/sh
cat >/dev/null
echo '{"message":"I moved it!","keepPlaying":true,"updatedProfile":"wrong","moveToRoom":"HQP"}' >response.json
)"));
        QVERIFY(QFile::setPermissions(codex, QFileDevice::ReadOwner | QFileDevice::ExeOwner));
        const bool lms = scenario.startsWith("lms");
        const bool swap = scenario.startsWith("lmsSwap");
        const bool copy = scenario.contains("Copy") || scenario == "lmsOverwrite";
        const bool paused = scenario == "lmsPaused" || scenario == "lmsSwap";
        const bool empty = scenario == "lmsCopy" || scenario == "lmsPaused" || scenario == "lmsSwapEmpty" ||
                           scenario == "lmsAccepted";
        const QString provider = lms ? "lms" : scenario == "musicassistant" ? "musicassistant" : "roon";
        const QString source = provider + ":front";
        const QString target = scenario == "wrongProvider" ? "lms:other" : provider + ":hqp";
        const QString title = "Santa Claus Is Back In Town";
        const QString room = scenario == "sameRoom" ? "hqp" : "Front Family Room";
        int submissions = 0, snapshots = 0, reads = 0;
        bool answered = false;
        BridgeReply disconnect;
        QTcpServer bridge;
        QVERIFY(bridge.listen(QHostAddress::LocalHost));
        Backend dj(dir.path());
        serveLoopback(bridge, [&](const QByteArray &request, const QJsonObject &rpc, BridgeReply reply) {
            if (request.startsWith("GET /events ")) {
                disconnect = std::move(reply);
                return;
            }
            const bool moved = submissions && scenario != "refused" && scenario != "lmsStale";
            const QString state = paused ? "paused" : "playing";
            QJsonArray rooms{QJsonObject{{"zone_id", source}, {"zone_name", room},
                             {"state", moved && !copy && scenario != "stillPlaying" ? swap ? "playing" : "stopped" : state}}};
            if (scenario != "sameRoom" && scenario != "unavailable")
                rooms.append(QJsonObject{{"zone_id", target}, {"zone_name", "hqp"},
                             {"state", moved ? state : scenario == "occupied" || swap ? "playing" : "paused"}});
            if (scenario == "ambiguous")
                rooms.append(QJsonObject{{"zone_id", "roon:third"}, {"zone_name", "HQP"}, {"state", "paused"}});
            if (request.startsWith("GET /zones ")) {
                reply({{"zones", rooms}});
                return;
            }
            if (rpc.isEmpty())
                return;
            const auto params = rpc["params"].toObject();
            const auto name = params["name"].toString();
            const auto args = params["arguments"].toObject();
            const auto zone = args["zone_id"].toString();
            if (name == "hifi_zones") {
                auto response = toolResult(rpc, {});
                response["result"] = QJsonObject{{"structuredContent", QJsonObject{{"outcome", "ok"}, {"data", rooms}}}};
                reply(response);
            } else if (name == "hifi_capabilities") {
                QCOMPARE(zone, source);
                const QJsonObject capability{{"capability", "queue_transfer"},
                                             {"support", scenario == "unsupported" ? "unsupported" : "supported"}};
                const QJsonObject entry{{"provider", provider}, {"capabilities", QJsonArray{capability}}};
                reply(toolResult(rpc, {{"providers", QJsonArray{entry}}}));
            } else if (name == "hifi_now_playing") {
                QVERIFY(zone == source || zone == target);
                auto current = zone == source ? rooms.first().toObject() : rooms.last().toObject();
                current["title"] = (zone == target && (scenario == "wrongTrack" || scenario == "lmsWrongTrack")) ||
                    (zone == source && ((scenario == "changed" && snapshots > 0) ||
                     (scenario == "lmsChanged" && answered) || (swap && moved))) ? QString("Another song") : title;
                current["artist"] = "Elvis Presley";
                current["album"] = "Christmas";
                ++snapshots;
                reply(toolResult(rpc, current));
            } else {
                QCOMPARE(name, "hifi_queue");
                if (lms && args["action"] == "read") {
                    QCOMPARE(zone, target);
                    ++reads;
                    QJsonObject queue{{"zone_id", scenario == "lmsWrongQueue" ? source : target},
                                      {"count", empty ? 0 : 2}, {"queue_ref", "target-ref"},
                                      {"queue_revision", "original-revision"},
                                      {"items", empty ? QJsonArray{} : QJsonArray{QJsonObject{{"title", "Another song"}}}}};
                    if (scenario == "lmsBadGuard")
                        queue.remove("queue_revision");
                    if (scenario == "lmsNoCount")
                        queue.remove("count");
                    reply(toolResult(rpc, queue));
                    return;
                }
                QJsonObject expected{{"zone_id", source}, {"action", copy ? "copy" : swap ? "swap" : "transfer"},
                                     {"target_zone_id", target}};
                if (lms && !empty) {
                    QVERIFY(answered || scenario == "lmsOverwrite");
                    expected.insert("queue_ref", "target-ref");
                    expected.insert("queue_revision", "original-revision");
                }
                QCOMPARE(args, expected);
                ++submissions;
                if (scenario == "cancelled") {
                    dj.cancel();
                    return;
                }
                if (lms) {
                    if (scenario == "lmsStale")
                        reply({{"id", rpc["id"]}, {"result", QJsonObject{{"isError", true}}}});
                    else
                        reply(toolResult(rpc, {{"status", scenario == "lmsAccepted" ? "accepted" : "confirmed"}}));
                    return;
                }
                const bool refused = scenario == "refused";
                const QJsonObject envelope{{"outcome", refused ? "error" : "accepted"}, {"data", expected}};
                reply({{"id", rpc["id"]}, {"jsonrpc", "2.0"},
                       {"result", QJsonObject{{"isError", refused}, {"structuredContent", envelope}}}});
            }
        });
        dj.connectBridge(QString("http://127.0.0.1:%1").arg(bridge.serverPort()), {});
        QTRY_VERIFY(!dj.property("zones").toList().isEmpty());
        dj.selectZone(source);
        QTRY_COMPARE(dj.property("track").toMap()["title"].toString(), title);
        dj.setProperty("signedIn", true);
        const bool steering = provider == "musicassistant" || scenario == "lmsMoveYes" ||
                              scenario == "lmsCopyYes" || scenario == "lmsWrongTrack";
        dj.setProperty("active", steering);
        if (scenario == "question")
            QVERIFY(dj.ask("Move playback to hqp", dj.property("trackRevision").toString()));
        else if (scenario == "lmsMention")
            dj.send("Don't copy the queue to hqp.");
        else if (scenario == "lmsOverwrite")
            dj.send("Copy the music to hqp and overwrite its queue.");
        else if (copy)
            dj.send("Copy this to hqp.");
        else if (swap)
            dj.send("Swap queues with hqp.");
        else
            dj.send(scenario == "unmentioned" ? "Move playback to hqp2" : "Move playback to hqp.");
        QTRY_VERIFY_WITH_TIMEOUT(!dj.property("busy").toBool(), 8000);
        if (lms && !empty && scenario != "lmsOverwrite" && scenario != "lmsMention" &&
            scenario != "lmsNoCount" && scenario != "lmsBadGuard" && scenario != "lmsWrongQueue") {
            QCOMPARE(submissions, 0);
            const auto question = dj.property("status").toString();
            QVERIFY(question.contains("hqp") && question.contains("2") && question.contains('?'));
            QVERIFY(dj.property("conversation").toString().contains(question));
            if (scenario == "lmsCancelled") {
                dj.cancel();
            } else if (scenario == "lmsDisconnected") {
                QVERIFY(disconnect);
                disconnect({});
                QTRY_VERIFY(dj.property("conversation").toString().contains("Connection interrupted"));
            } else if (scenario == "lmsInterrupted") {
                dj.send("What are we listening to?");
                QTRY_VERIFY(!dj.property("busy").toBool());
            }
            answered = true;
            dj.send(scenario == "lmsDecline" ? "No, thanks." : "Yes, please!");
            QTRY_VERIFY_WITH_TIMEOUT(!dj.property("busy").toBool(), 8000);
        }
        if (lms && scenario != "lmsMention")
            QCOMPARE(reads, 1);
        if (scenario == "lmsCopy" || scenario == "lmsCopyYes" || scenario == "lmsOverwrite")
            QVERIFY(dj.property("conversation").toString().contains("copied", Qt::CaseInsensitive));
        QCOMPARE(submissions, writes);
        QCOMPARE(dj.property("zoneId").toString(), follow ? target : source);
        QCOMPARE(Backend(dir.path()).property("zoneId").toString(), follow ? target : source);
        QVERIFY(!dj.property("status").toString().contains("I moved it!"));
        QVERIFY(dj.property("profile").toString().isEmpty());
        QCOMPARE(dj.property("active").toBool(), steering && scenario != "lmsWrongTrack");
        if (follow) {
            QTRY_COMPARE(dj.property("track").toMap()["title"].toString(), title);
            QVERIFY(dj.property("conversation").toString().contains(swap ? "Swap queues with hqp." : "Move playback to hqp."));
            QVERIFY(dj.property("status").toString().contains("hqp"));
        }
    }

    void lyrionDetailsAndQueueUseThisPlayersRecording() {
        QTcpServer bridge;
        QVERIFY(bridge.listen(QHostAddress::LocalHost));
        const QString zone = "lms:aa:bb:cc:dd:ee:ff";
        const QJsonObject track{{"zone_id", zone}, {"state", "playing"}, {"title", "Opener"},
                                {"artist", "Quartet"}, {"album", "Live"}};
        serveLoopback(bridge, [&](const QByteArray &request, const QJsonObject &rpc, BridgeReply reply) {
            if (request.startsWith("GET /zones ")) {
                reply({{"zones", QJsonArray{QJsonObject{{"zone_id", zone}, {"zone_name", "Lounge"}}}}});
                return;
            }
            if (rpc.isEmpty())
                return;
            const auto params = rpc["params"].toObject();
            const auto args = params["arguments"].toObject();
            QCOMPARE(args["zone_id"].toString(), zone);
            QJsonObject result;
            if (params["name"] == "hifi_capabilities") {
                QJsonObject actions{{"hifi_now_playing", QJsonArray{"extended"}}};
                result["zones"] = QJsonArray{QJsonObject{{"zone_id", zone}, {"music_actions", actions}}};
            } else if (params["name"] == "hifi_now_playing") {
                result = track;
                if (args["extended"].toBool())
                    result["lyrics"] = QJsonObject{{"text", "The first line"}};
            } else if (params["name"] == "hifi_queue") {
                result = {{"zone_id", zone}, {"count", 2}, {"offset", 0},
                          {"items", QJsonArray{track, QJsonObject{{"title", "Second"}}}}};
            } else {
                QCOMPARE(params["name"].toString(), "hifi_music_details");
            }
            reply(toolResult(rpc, result));
        });

        Music player;
        QSignalSpy changes(&player, &Music::trackChanged);
        QSignalSpy refill(&player, &Music::queueLow);
        player.connectBridge(QString("http://127.0.0.1:%1").arg(bridge.serverPort()), {});
        player.selectZone(zone);
        QTRY_VERIFY(!changes.isEmpty() && changes.last().first().toMap()["title"] == "Opener");
        player.details();
        player.readQueue();
        QTRY_VERIFY(!player.loadingDetails() && player.queue()["status"] == "ready");
        QCOMPARE(player.lyrics()["text"].toString(), "The first line");
        const auto items = player.queue()["items"].toList();
        QCOMPARE(items.size(), 2);
        QVERIFY(items.first().toMap()["current"].toBool());
        QVERIFY(!items.last().toMap()["current"].toBool());
        player.checkQueue();
        QTRY_COMPARE(refill.size(), 1);
    }

    void queueWatchdogRecoversAndDoesNotRestartAnEndedSet() {
        QTcpServer bridge;
        QVERIFY(bridge.listen(QHostAddress::LocalHost));
        QString state = "playing";
        int reads = 0, pauses = 0;
        std::function<void(int)> queueReply;
        serveLoopback(bridge, [&](const QByteArray &request, const QJsonObject &rpc, BridgeReply reply) {
            if (request.startsWith("GET /zones ")) {
                reply({{"zones", QJsonArray{QJsonObject{{"zone_id", "roon:a"}, {"zone_name", "Room"}}}}});
                return;
            }
            if (rpc.isEmpty())
                return;
            const auto params = rpc["params"].toObject();
            const auto args = params["arguments"].toObject();
            QCOMPARE(args["zone_id"].toString(), "roon:a");
            if (params["name"] == "hifi_queue") {
                QCOMPARE(args["action"].toString(), "read");
                QVERIFY(!queueReply);
                ++reads;
                queueReply = [rpc, reply](int upcoming) {
                    if (upcoming < 0) {
                        reply({{"id", rpc["id"]}, {"jsonrpc", "2.0"},
                               {"error", QJsonObject{{"code", -32000}, {"message", "Temporary queue failure"}}}});
                        return;
                    }
                    QJsonArray items{QJsonObject{{"title", "Opener"}}};
                    for (int i = 0; i < upcoming; ++i)
                        items.append(QJsonObject{{"title", QString("Pick %1").arg(i)}});
                    reply(toolResult(rpc, {{"zone_id", "roon:a"}, {"offset", 0},
                                           {"count", int(items.size())}, {"items", items}}));
                };
            } else if (params["name"] == "hifi_control") {
                QCOMPARE(args["action"].toString(), "pause");
                ++pauses;
                // Leave now-playing stale to cover a queue reply before pause is observed.
                reply(toolResult(rpc, {}));
            } else {
                QCOMPARE(params["name"].toString(), "hifi_now_playing");
                reply(toolResult(rpc, {{"zone_id", "roon:a"}, {"state", state}, {"title", "Opener"}}));
            }
        });

        QTemporaryDir dir;
        Backend dj(dir.path());
        dj.connectBridge(QString("http://127.0.0.1:%1").arg(bridge.serverPort()), {});
        QTRY_COMPARE(dj.property("zones").toList().size(), 1);
        dj.selectZone("roon:a");
        const auto observedState = [&] { return dj.property("track").toMap().value("state").toString(); };
        QTRY_COMPARE(observedState(), "playing");
        dj.setProperty("signedIn", true);
        // The Music client stays on loopback. Any attempted agent turn fails URL
        // validation before starting Codex or accessing its local data.
        dj.setProperty("url", "invalid");
        int turns = 0;
        connect(&dj, &Backend::changed, &dj, [&] {
            if (dj.property("busy").toBool() && dj.property("status").toString() == "Checking the queue…")
                ++turns;
        });
        auto *watchdog = dj.findChild<QTimer *>("queueWatchdog");
        QVERIFY(watchdog);
        watchdog->setInterval(30);
        const auto queueSize = [&] { return dj.queue().value("items").toList().size(); };

        // Keep the visible queue open so the test can observe when replies were processed.
        dj.readQueue();
        QTRY_COMPARE(reads, 1);
        std::exchange(queueReply, {})(2);
        QTRY_COMPARE(queueSize(), 3);
        QVERIFY(dj.setProperty("active", true)); // The controlled-upgrade handoff.
        QTRY_COMPARE(reads, 2);
        QTest::qWait(100);
        QCOMPARE(reads, 2); // Multiple watchdog ticks, one outstanding read.
        std::exchange(queueReply, {})(-1);
        QTRY_COMPARE(dj.property("status").toString(), "Temporary queue failure");
        QTRY_COMPARE(reads, 3);
        dj.setProperty("busy", true);
        std::exchange(queueReply, {})(0);
        QTRY_COMPARE(queueSize(), 1);
        QTest::qWait(100);
        QCOMPARE(reads, 3);
        QCOMPARE(turns, 0);
        dj.setProperty("busy", false);
        QTRY_COMPARE(reads, 4);
        std::exchange(queueReply, {})(2);
        QTRY_COMPARE(queueSize(), 3);
        QTRY_COMPARE(reads, 5);
        QCOMPARE(turns, 0); // A successful read of a healthy queue is not a trigger.
        std::exchange(queueReply, {})(0);
        QTRY_COMPARE(turns, 1);
        QVERIFY(!dj.property("active").toBool()); // Deliberately invalid agent URL.

        for (const QString &action : {QString("cancel"), QString("end"), QString("pause"),
                                      QString("paused"), QString("stopped")}) {
            const int nextRead = reads + 1;
            QVERIFY(dj.setProperty("active", true));
            QTRY_COMPARE(reads, nextRead);
            if (action == "cancel")
                dj.cancel();
            else if (action == "end")
                dj.endSession();
            else if (action == "pause") {
                QVERIFY(dj.transport("pause"));
                QTRY_COMPARE(pauses, 1);
                QCOMPARE(observedState(), "playing");
            } else {
                state = action;
                dj.refresh();
                QTRY_COMPARE(observedState(), action);
            }
            const int upcoming = queueSize() == 1 ? 1 : 0;
            std::exchange(queueReply, {})(upcoming);
            if (state == "playing") {
                QTRY_COMPARE(queueSize(), 1 + upcoming); // Low reply arrived after the user action.
            } else {
                state = "playing";
                dj.refresh();
                QTRY_COMPARE(observedState(), "playing");
            }
            QTest::qWait(100);
            QCOMPARE(reads, nextRead);
            QCOMPARE(turns, 1);
            QVERIFY(!dj.property("active").toBool());
        }
    }

    void volumeGesturesCoalesceAndStayWithTheirRoom() {
        QTcpServer bridge;
        QVERIFY(bridge.listen(QHostAddress::LocalHost));
        QList<double> sent;
        double observed = -40.5;
        std::function<void()> acknowledge;
        serveLoopback(bridge, [&](const QByteArray &request, const QJsonObject &rpc, BridgeReply reply) {
            if (request.startsWith("GET /zones ")) {
                const QJsonObject control{{"value", observed}, {"min", -80}, {"max", -10}, {"step", 0.5},
                                          {"scale", "decibel"}, {"output_id", "amp:main"}};
                reply({{"zones", QJsonArray{
                    QJsonObject{{"zone_id", "roon:a"}, {"zone_name", "Listening room"}, {"volume_control", control}},
                    QJsonObject{{"zone_id", "roon:b"}, {"zone_name", "Fixed output"}}}}});
                return;
            }
            if (rpc.isEmpty())
                return;
            const auto params = rpc["params"].toObject();
            const auto args = params["arguments"].toObject();
            if (params["name"] == "hifi_control") {
                QCOMPARE(args["zone_id"].toString(), "roon:a");
                QCOMPARE(args["action"].toString(), "volume_set");
                QVERIFY(!acknowledge);
                sent.append(args["value"].toDouble());
                acknowledge = [&, rpc, reply] {
                    observed = sent.last();
                    reply(toolResult(rpc, {}));
                };
            } else {
                reply(toolResult(rpc, {{"zone_id", args["zone_id"]}, {"state", "paused"}}));
            }
        });
        QTemporaryDir dir;
        Theme theme(dir.path());
        Translator translator(dir.path() + "/language");
        Backend dj(dir.path());
        dj.connectBridge(QString("http://127.0.0.1:%1").arg(bridge.serverPort()), {});
        QTRY_COMPARE(dj.property("zones").toList().size(), 2);
        dj.selectZone("roon:a");
        QTRY_COMPARE(dj.volume()["value"].toDouble(), -40.5);
        const auto initial = dj.volume()["revision"].toString();
        QVERIFY(!dj.setVolume(-9, initial));
        dj.setProperty("signedIn", true);
        dj.setProperty("interviewed", true);
        dj.setProperty("track", QVariantMap{{"title", "Night Game"}, {"artist", "Paul Simon"}, {"state", "paused"}});
        QQmlApplicationEngine engine;
        engine.rootContext()->setContextProperty("translator", &translator);
        engine.rootContext()->setContextProperty("theme", &theme);
        engine.rootContext()->setContextProperty("backend", &dj);
        engine.load(QUrl("qrc:/Main.qml"));
        QVERIFY(!engine.rootObjects().isEmpty());
        auto *win = qobject_cast<QQuickWindow *>(engine.rootObjects().first());
        QVERIFY(win && QTest::qWaitForWindowExposed(win));
        auto *slider = item(win->contentItem(), "volumeSlider");
        QVERIFY(slider && slider->isVisible());
        const auto point = [win](const QString &name) {
            const auto *button = item(win->contentItem(), name);
            return button->mapToScene(button->boundingRect().center()).toPoint();
        };
        for (const auto *name : {"volumeUp", "volumeUp", "volumeUp", "volumeDown"})
            QTest::mouseClick(win, Qt::LeftButton, {}, point(name));
        QCOMPARE(dj.volume()["value"].toDouble(), -39.5);
        QVERIFY(!dj.setVolume(-22, initial));
        QTRY_COMPARE(sent, QList<double>{-39.5});
        // A reversal while the first write is in flight must not be lost to its delayed reply.
        for (int i = 0; i < 3; ++i)
            QTest::mouseClick(win, Qt::LeftButton, {}, point("volumeDown"));
        QCOMPARE(dj.volume()["value"].toDouble(), -41.);
        QTest::qWait(180);
        QCOMPARE(sent.size(), 1);
        std::exchange(acknowledge, {})();
        QTRY_COMPARE(sent, (QList<double>{-39.5, -41.}));
        std::exchange(acknowledge, {})();
        QTRY_VERIFY(!dj.volume()["pending"].toBool());
        const auto shots = qEnvironmentVariable("DJ_VOLUME_SHOTS");
        for (int width : {583, 360}) {
            win->resize(width, win->height());
            QTest::qWait(45);
            QVERIFY(slider->width() > 100);
            if (!shots.isEmpty())
                QVERIFY(win->grabWindow().save(shots + QString("/level-%1.png").arg(width)));
        }
        const QPoint start = point("volumeSlider");
        QTest::mousePress(win, Qt::LeftButton, {}, start);
        QTest::mouseMove(win, start + QPoint(30, 0));
        QTest::qWait(180);
        QCOMPARE(sent.size(), 2);
        const QPoint right = start + QPoint(int(slider->width()/2), 0);
        QTest::mouseMove(win, right);
        QTest::mouseRelease(win, Qt::LeftButton, {}, right);
        QTRY_COMPARE(sent.size(), 3);
        QCOMPARE(sent.last(), -10.);
        std::exchange(acknowledge, {})();
        QTRY_VERIFY(!dj.volume()["pending"].toBool());
        QTest::mouseClick(win, Qt::LeftButton, {}, point("volumeDown"));
        QTest::mouseClick(win, Qt::LeftButton, {}, point("volumeUp"));
        QVERIFY(!dj.volume()["pending"].toBool());
        QTest::mouseClick(win, Qt::LeftButton, {}, point("volumeDown"));
        const auto revision = dj.volume()["revision"].toString();
        dj.selectZone("roon:b");
        QTest::qWait(190);
        QVERIFY(!slider->isVisible());
        QVERIFY(!dj.setVolume(-40, revision));
        QCOMPARE(sent.size(), 3);
    }

    void guidedTasteKeepsLongNames() {
        TasteGuide guide({}, {});
        const QString name = QStringLiteral("Orchestra ") + QString(130, 'A');
        QVERIFY(guide.answer("add", name));
        QVERIFY(guide.answer("review", {}));
        QVERIFY(guide.preview().contains(name));
    }

    void guidedTasteUsesRoomHistoryAsSuggestionsNotVotes() {
        TasteGuide guide("Save Sunday mornings for acoustic sets.",
                         {{"artist", "Paul Simon"}, {"title", "Night Game"}});
        guide.setRoomArtists({"Bill Evans", "Paul Simon", "", "bill evans"});
        QVERIFY(guide.answer("pick", "Jazz"));
        QVERIFY(guide.answer("next", {}));
        const auto choices = guide.page()["choices"].toStringList();
        QCOMPARE(choices.first(), "Paul Simon");
        QCOMPARE(choices.count("Bill Evans"), 1);
        QVERIFY(choices.contains("Miles Davis"));
        QVERIFY(!guide.answer("pick", "Not a real button"));
        QVERIFY(guide.answer("add", "  Ella   Fitzgerald "));
        QVERIFY(guide.answer("next", "ella fitzgerald"));
        QVERIFY(guide.page()["hint"].toString().contains("Ella Fitzgerald"));
        QVERIFY(guide.answer("pick", "Mostly familiar songs"));
        QVERIFY(guide.answer("pick", "Deep cuts by artists I know"));
        QVERIFY(guide.answer("next", {}));
        QVERIFY(guide.answer("pick", "Night Game by Paul Simon"));
        QVERIFY(guide.answer("next", {}));
        QVERIFY(guide.reviewing());
        QCOMPARE(guide.preview(), "Save Sunday mornings for acoustic sets.\n- Styles: Jazz\n"
                                  "- Artists: Ella Fitzgerald\n- Discovery: Deep cuts by artists I know\n"
                                  "- Avoid unless requested: Night Game by Paul Simon");
        QVERIFY(guide.page()["starter"].toString().contains("Ella Fitzgerald"));
        QVERIFY(guide.answer("back", {}));
        QVERIFY(guide.answer("pick", "Night Game by Paul Simon"));
        QVERIFY(guide.answer("next", {}));
        QVERIFY(!guide.preview().contains("Paul Simon"));
    }

    void guideEditsAreAtomicAndReversible() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        QVERIFY(dj.saveProfile("Keep this note.\n- Styles: Jazz"));
        dj.interview();
        QVERIFY(dj.answerTaste("pick", "Folk"));
        QVERIFY(!dj.answerTaste("save"));
        QVERIFY(dj.answerTaste("discard"));
        QCOMPARE(dj.property("profile").toString(), "Keep this note.\n- Styles: Jazz");
        dj.interview();
        QVERIFY(dj.answerTaste("pick", "Jazz"));
        QVERIFY(dj.answerTaste("next", "Bossa nova"));
        QVERIFY(dj.answerTaste("review", "João Gilberto"));
        QVERIFY(dj.tasteStep()["review"].toBool());
        QVERIFY(dj.answerTaste("back"));
        QCOMPARE(dj.tasteStep()["selected"].toStringList(), QStringList{"João Gilberto"});
        QVERIFY(dj.answerTaste("review"));
        QVERIFY(dj.answerTaste("save"));
        Backend fresh(dir.path());
        QCOMPARE(fresh.property("profile").toString(), "Keep this note.\n- Styles: Bossa nova\n- Artists: João Gilberto");
        QVERIFY(fresh.property("interviewed").toBool());
        QVERIFY(!fresh.property("busy").toBool());
        QVERIFY(fresh.property("conversation").toString().isEmpty());
        fresh.undo();
        QCOMPARE(fresh.property("profile").toString(), "Keep this note.\n- Styles: Jazz");
        fresh.interview();
        for (int i = 0; i < 4; ++i) QVERIFY(fresh.answerTaste("next"));
        QVERIFY(fresh.saveProfile("Edited on another device"));
        QVERIFY(!fresh.answerTaste("save"));
        QCOMPARE(fresh.property("profile").toString(), "Edited on another device");
    }

    void skippingEveryQuestionLeavesNoTasteOrAgentRequest() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        dj.interview();
        QVERIFY(dj.interviewing());
        for (int i = 0; i < 4; ++i) QVERIFY(dj.answerTaste("next"));
        QVERIFY(dj.tasteStep()["starter"].toString().isEmpty());
        QVERIFY(dj.answerTaste("save"));
        QVERIFY(!dj.canUndo());
        QVERIFY(!dj.property("busy").toBool());
        QVERIFY(!dj.property("active").toBool());
        Backend fresh(dir.path());
        QVERIFY(fresh.property("profile").toString().isEmpty());
        QVERIFY(fresh.property("interviewed").toBool());
    }

    void listenerTasteSurvivesRestartAndUndo() {
        QTemporaryDir dir;
        Backend backend(dir.path());
        QVERIFY(backend.saveProfile("Never play live albums"));
        QVERIFY(backend.saveProfile("Live albums on Fridays"));
        backend.skip();
        Backend restarted(dir.path());
        QVERIFY(restarted.property("interviewed").toBool());
        QCOMPARE(restarted.property("profile").toString(), QString("Live albums on Fridays"));
        restarted.undo();
        Backend finalState(dir.path());
        QCOMPARE(finalState.property("profile").toString(), QString("Never play live albums"));
        QVERIFY(!(QFileInfo(dir.filePath("listener.json")).permissions() & QFileDevice::ReadOther));
    }

    void damagedProfileIsNotOverwritten() {
        QTemporaryDir dir;
        const auto path = dir.filePath("listener.json");
        QVERIFY(write(path, "{"));
        Backend backend(dir.path());
        QVERIFY(!backend.saveProfile("replacement"));
        QFile f(path);
        QVERIFY(f.open(QIODevice::ReadOnly));
        QCOMPARE(f.readAll(), QByteArray("{"));
    }

    void themeFallsBack() {
        QTemporaryDir dir;
        Theme theme(dir.path());
        QCOMPARE(theme.accent(), QColor("#FFD60A"));
        QCOMPARE(theme.accentForeground(), QColor("black"));
        QVERIFY(!theme.light());
        QCOMPARE(theme.radius(), 0);
    }

    void themeReadsThePalette() {
        QTemporaryDir dir;
        QVERIFY(QDir(dir.path()).mkpath("theme"));
        QVERIFY(write(dir.path() + "/theme/colors.toml", "mode = \"light\"\n"
                                                         "theme_type = \"dark\"\n"
                                                         "accent = \"#112233\"\n"
                                                         "bg = #fafafa # paper\n"
                                                         "foreground = '#202020'\n"
                                                         "color1 = \"#aa0000\"\n"));

        Theme theme(dir.path());
        QCOMPARE(theme.accent(), QColor("#112233"));
        QCOMPARE(theme.accentForeground(), QColor("white"));
        QCOMPARE(theme.background(), QColor("#fafafa"));
        QCOMPARE(theme.foreground(), QColor("#202020"));
        QCOMPARE(theme.colors().value("red").value<QColor>(), QColor("#aa0000"));
        QVERIFY(theme.light());
    }

    void themeKeepsTheHiPhiBrandOnAnyDesktopPalette() {
        // The desktop picks light or dark; the HiPhi canvas and accent stay
        // HiPhi's whatever accent the desktop theme uses.
        QTemporaryDir dir;
        Theme theme(dir.path());
        QCOMPARE(theme.canvas(), QColor("#071a2e"));
        QCOMPARE(theme.brand(), QColor("#00c8f0"));
        QCOMPARE(theme.brandForeground(), QColor("black"));
        QVERIFY(QDir(dir.path()).mkpath("theme"));
        QVERIFY(write(dir.path() + "/theme/colors.toml", "accent = \"#ff2200\"\nbackground = \"#fefefe\"\n"));
        QTRY_VERIFY(theme.light());
        QCOMPARE(theme.accent(), QColor("#ff2200"));
        QCOMPARE(theme.canvas(), QColor("#f8fafb"));
        QCOMPARE(theme.brand(), QColor("#00677d"));
        QCOMPARE(theme.brandForeground(), QColor("white"));
        QVERIFY(theme.ink().lightness() < 64);
    }

    void themeAsksHyprlandAgainOnlyWhenItReloads() {
        // The fake Hyprland lives outside the theme directory, whose changes
        // the Theme also follows.
        QTemporaryDir dir, hypr;
        const QString command = fakeHyprctl(hypr.path());
        QVERIFY(write(hypr.filePath("response.json"), "{\"int\":4}"));
        QLocalServer events;
        QVERIFY(events.listen(hypr.filePath("events.sock")));

        // Once on start, and once more when the event socket connects.
        Theme theme(dir.path(), nullptr, command, events.fullServerName());
        QTRY_VERIFY(events.hasPendingConnections());
        QLocalSocket *hyprland = events.nextPendingConnection();
        QTRY_COMPARE(lines(hypr.filePath("calls")), 2);
        QTRY_COMPARE(theme.radius(), 4);

        QVERIFY(write(hypr.filePath("response.json"), "{\"int\":10}"));
        QTest::qWait(300);
        QCOMPARE(lines(hypr.filePath("calls")), 2);
        // Events arrive in pieces; only a whole configreloaded line counts.
        hyprland->write("activewindow>>kitty,~\nconfigrel");
        hyprland->flush();
        QTest::qWait(100);
        QCOMPARE(lines(hypr.filePath("calls")), 2);
        hyprland->write("oaded>>\n");
        QTRY_COMPARE(theme.radius(), 10);
        QCOMPARE(lines(hypr.filePath("calls")), 3);
    }

    void themeReachesHyprlandOnceItListens() {
        QTemporaryDir dir, hypr;
        const QString command = fakeHyprctl(hypr.path());
        QVERIFY(write(hypr.filePath("response.json"), "{\"int\":4}"));
        Theme theme(dir.path(), nullptr, command, hypr.filePath("events.sock"));
        QTRY_COMPARE(theme.radius(), 4);

        QVERIFY(write(hypr.filePath("response.json"), "{\"int\":8}"));
        QLocalServer events;
        QVERIFY(events.listen(hypr.filePath("events.sock")));
        QTRY_VERIFY_WITH_TIMEOUT(events.hasPendingConnections(), 5000);
        QTRY_COMPARE(theme.radius(), 8);
    }

    void translatorFallsBackToEnglish() {
        QTemporaryDir dir;
        Translator translator(dir.path() + "/language", dir.path());
        QCOMPARE(translator.language(), QString("en"));
        QVERIFY(translator.translate("Main", "Save").isNull());
    }

    void translatorFollowsTheLanguageFile() {
        QTemporaryDir dir;
        QVERIFY(write(dir.path() + "/language", "pt-BR\n"));
        QVERIFY(write(dir.path() + "/pt.json", R"({"Save": "Guardar", "Open": "Abrir"})"));
        QVERIFY(write(dir.path() + "/pt-BR.json", R"({"Save": "Salvar"})"));

        Translator translator(dir.path() + "/language", dir.path());
        QCOMPARE(translator.language(), QString("pt-BR"));
        QCOMPARE(translator.translate("Main", "Save"), QString("Salvar"));
        QCOMPARE(translator.translate("Main", "Open"), QString("Abrir"));
        QVERIFY(translator.translate("Main", "Quit").isNull());
    }

    void translatorSeesAFirstPick() {
        // Before the first pick there is no ~/.config/omarchy to watch.
        QTemporaryDir dir;
        QVERIFY(write(dir.path() + "/da.json", R"({"Save": "Gem"})"));
        Translator translator(dir.path() + "/omarchy/language", dir.path());
        QVERIFY(QDir(dir.path()).mkpath("omarchy"));
        QVERIFY(write(dir.path() + "/omarchy/language", "da\n"));
        QTRY_COMPARE(translator.translate("Main", "Save"), QString("Gem"));
    }

    void translatorPicksPluralForms() {
        QTemporaryDir dir;
        QVERIFY(write(dir.path() + "/language", "ru\n"));
        QVERIFY(write(dir.path() + "/en.json", R"({"%n clips": {"one": "%n clip", "other": "%n clips"},
                                                   "%n files": {"one": "%n file", "other": "%n files"}})"));
        QVERIFY(write(
            dir.path() + "/ru.json",
            R"({"%n clips": {"one": "%n клип", "few": "%n клипа", "many": "%n клипов", "other": "%n клипа"}})"));

        Translator translator(dir.path() + "/language", dir.path());
        QCOMPARE(translator.translate("Main", "%n clips", nullptr, 21), QString("%n клип"));
        QCOMPARE(translator.translate("Main", "%n clips", nullptr, 22), QString("%n клипа"));
        QCOMPARE(translator.translate("Main", "%n clips", nullptr, 25), QString("%n клипов"));
        // An untranslated counted string falls back to English, with English rules.
        QCOMPARE(translator.translate("Main", "%n files", nullptr, 21), QString("%n files"));
    }

    void englishCatalogListsEveryString() {
        // en.json is what translators work from: every text the sources
        // translate is in it, as itself or, when counted, as its English
        // plural forms, and nothing else is.
        const QString sources = QFileInfo(QFINDTESTDATA("../src/Main.qml")).absolutePath();
        QStringList problems;
        const QMap<QString, bool> used = translatables(sources, &problems);
        const QJsonObject english = readCatalog(sources + "/i18n/en.json");
        for (auto it = used.begin(); it != used.end(); ++it) {
            const QJsonValue value = english.value(it.key());
            if (value.isUndefined())
                problems << "missing from en.json: " + it.key();
            else if (it.value() && (value.toObject().keys() != QStringList{"one", "other"} ||
                                    value.toObject().value("other").toString() != it.key()))
                problems << "counted, so needs its one and other forms: " + it.key();
            else if (!it.value() && value.toString() != it.key())
                problems << "should be itself: " + it.key();
        }
        for (const QString &key : english.keys())
            if (!used.contains(key))
                problems << "in en.json but no source translates it: " + key;
        QVERIFY2(problems.isEmpty(), qPrintable(problems.join('\n')));
    }

    void catalogsMatchTheEnglishOne() {
        // A catalog may lack a string (it shows in English meanwhile), but what
        // it has translates something in en.json, with the same placeholders,
        // and a counted string has every form its language uses.
        const QString folder = QFileInfo(QFINDTESTDATA("../src/i18n/en.json")).absolutePath();
        const QJsonObject english = readCatalog(folder + "/en.json");
        QStringList problems;
        for (const QFileInfo &file : QDir(folder).entryInfoList({"*.json"}, QDir::Files)) {
            const QString code = file.completeBaseName();
            const QJsonObject catalog = readCatalog(file.filePath());
            if (catalog.isEmpty())
                problems << code + ": not a JSON object, or empty";
            // Some languages reach a form only at a million ("many" in French).
            QSet<QString> categories{"other", Translator::pluralCategory(code, 1000000)};
            for (long long n = 0; n <= 1000; ++n)
                categories << Translator::pluralCategory(code, n);
            for (auto it = catalog.begin(); it != catalog.end(); ++it) {
                const QString where = code + ": " + it.key() + ": ";
                const QJsonValue source = english.value(it.key());
                if (source.isUndefined()) {
                    problems << where + "not in en.json";
                } else if (source.isString()) {
                    if (!it.value().isString() || it.value().toString().isEmpty())
                        problems << where + "needs a translation";
                    else if (placeholders(it.value().toString()) != placeholders(it.key()))
                        problems << where + "has other placeholders than the English";
                } else {
                    const QJsonObject forms = it.value().toObject();
                    const QStringList wanted = placeholders(source.toObject().value("other").toString());
                    for (const QString &category : categories)
                        if (forms.value(category).toString().isEmpty())
                            problems << where + "needs its " + category + " form";
                    // A form other than "other" may say its number in words.
                    for (auto form = forms.begin(); form != forms.end(); ++form) {
                        const QStringList has = placeholders(form.value().toString());
                        QStringList needed = wanted;
                        if (form.key() != "other")
                            needed.removeIf(
                                [&](const QString &p) { return p.endsWith('n') && !has.contains(p); });
                        if (has != needed)
                            problems << where + form.key() + " has other placeholders than the English";
                    }
                }
            }
        }
        QVERIFY2(problems.isEmpty(), qPrintable(problems.join('\n')));
    }

    void controllerSessionAndRecordingMetadata() {
        QNetworkRequest request(QUrl("https://bridge.local:8088/mcp"));
        applySession(request, "uhc_controller=example:csrf");
        QCOMPARE(request.rawHeader("Origin"), QByteArray("https://bridge.local:8088"));
        QCOMPARE(request.rawHeader("Cookie"), QByteArray("uhc_controller=example"));
        QCOMPARE(request.rawHeader("X-UHC-CSRF-Token"), QByteArray("csrf"));
        QJsonObject item{{"title", "Solar"}, {"artist", "Bill Evans"},
                         {"album", "Sunday at the Village Vanguard"}, {"seek_position", 42}};
        QVERIFY(Facts::native(item).isEmpty());
        item.insert("year", 1961);
        item.insert("duration_seconds", 285);
        item.insert("credits", QJsonArray{QJsonObject{{"name", "Miles Davis"}, {"role", 1}},
                                          QJsonObject{{"name", "Paul Motian"}, {"role", 99}}});
        const auto native = Facts::native(item);
        QVERIFY(native.contains("Year: 1961"));
        QVERIFY(native.contains("Duration: 4:45"));
        QVERIFY(native.contains("Miles Davis — Composer"));
        QVERIFY(native.contains("Paul Motian"));
        for (const auto *hidden : {"Solar", "Bill Evans", "Sunday at the Village Vanguard", "0:42", "99"})
            QVERIFY2(!native.contains(hidden), qPrintable(native));

        const QJsonObject outage{{"status", "unavailable"},
                                 {"unavailable", QJsonArray{"musicbrainz:outage", "provider:internal-error"}}};
        QVERIFY(Facts::cloud(outage).isEmpty());
        QVERIFY(Facts::sources(outage).isEmpty());

        const auto partial = readCatalog(QFINDTESTDATA("partial-music.json"));

        const auto cloud = Facts::cloud(partial);
        QVERIFY2(cloud.contains("An American jazz pianist and composer."), qPrintable(cloud));
        QVERIFY(cloud.contains("Artist genres: Jazz"));
        QCOMPARE(cloud.count("Jazz"), 1);
        QVERIFY(cloud.contains("Genres: Bebop"));
        QVERIFY(cloud.contains("Duration: 7:57"));
        for (const auto *hidden : {"Bill Evans", "Ahmad Jamal", "Wikipedia", "http", "extract", "hidden-",
                                   "outage", "cached", "shortened", "Search offset", "partial"})
            QVERIFY2(!cloud.contains(hidden), qPrintable(cloud));

        const auto sources = Facts::sources(partial);
        for (const auto *credit : {"Wikipedia contributors", "https://en.wikipedia.org/wiki/Bill_Evans",
                                   "CC-BY-SA-4.0", "https://creativecommons.org/licenses/by-sa/4.0/",
                                   "action=history", "Excerpted", "License for adaptations", "CC0-1.0",
                                   "https://www.wikidata.org/wiki/Q8341"})
            QVERIFY2(sources.contains(credit), qPrintable(sources));
        for (const auto *hidden : {"ListenBrainz", "hidden-", "/ws/2/", "query=example"})
            QVERIFY2(!sources.contains(hidden), qPrintable(sources));

        auto ambiguous = partial;
        ambiguous.insert("status", "ambiguous");
        QVERIFY(Facts::cloud(ambiguous).isEmpty());
        QVERIFY(Facts::sources(ambiguous).isEmpty());
        ambiguous = partial;
        ambiguous.insert("catalog", QJsonArray{QJsonObject{{"ambiguous", true}}});
        QVERIFY(Facts::cloud(ambiguous).isEmpty());
        QVERIFY(Facts::sources(ambiguous).isEmpty());
        ambiguous = partial;
        ambiguous.insert("entities", QJsonArray{QJsonObject{{"basis", "metadata-candidates"}}});
        QVERIFY(Facts::cloud(ambiguous).isEmpty());
        QVERIFY(Facts::sources(ambiguous).isEmpty());

        const QJsonObject article{{"source", "wikipedia"}, {"rawText", "An artist biography.\nDiscography"},
                                  {"resolution", QJsonObject{{"qid", "Q27"}}},
                                  {"license", QJsonObject{{"id", "CC-BY-SA-4.0"}, {"attribution", "Contributors"}}}};
        ambiguous.insert("status", "ambiguous");
        ambiguous.insert("sources", QJsonArray{QJsonObject{{"document", article}}});
        QVERIFY(Facts::cloud(ambiguous).isEmpty());
        ambiguous.insert("entities", QJsonArray{QJsonObject{{"kind","artist"}, {"qid","Q27"}, {"mbid","artist-id"}}});
        QCOMPARE(Facts::cloud(ambiguous), QString("An artist biography."));
        QVERIFY(Facts::sources(ambiguous).contains("Contributors"));
    }

    void guidedTasteFitsAndDraftsWithoutSending() {
        QTemporaryDir dir;
        Translator translator(dir.path() + "/language");
        Theme theme(dir.path());
        Backend backend(dir.path());
        backend.setProperty("zones", QVariantList{QVariantMap{{"id", "roon:office"}, {"name", "Office"}}});
        backend.setProperty("zoneId", "roon:office");
        backend.setProperty("signedIn", true);
        backend.setProperty("track", QVariantMap{{"title", "Night Game"}, {"artist", "Paul Simon"}, {"state", "paused"}});
        QQmlApplicationEngine engine;
        QStringList warnings;
        connect(&engine, &QQmlEngine::warnings, this, [&](const QList<QQmlError> &errors) {
            for (const auto &error : errors)
                warnings << error.toString();
        });
        engine.rootContext()->setContextProperty("translator", &translator);
        engine.rootContext()->setContextProperty("theme", &theme);
        engine.rootContext()->setContextProperty("backend", &backend);
        engine.load(QUrl("qrc:/Main.qml"));
        QVERIFY(!engine.rootObjects().isEmpty());
        auto *win = qobject_cast<QQuickWindow *>(engine.rootObjects().first());
        QVERIFY(win && QTest::qWaitForWindowExposed(win));
        const auto shots = qEnvironmentVariable("DJ_TASTE_SHOTS");
        auto click = [&](const QString &name) {
            QTRY_VERIFY(item(win->contentItem(), name));
            auto *control = item(win->contentItem(), name);
            QTRY_VERIFY(control->isVisible() && control->isEnabled() && control->width() > 0);
            QTest::qWait(30);
            const auto pos = control->mapToScene(control->boundingRect().center()).toPoint();
            QVERIFY2(QRect(QPoint(), win->size()).contains(pos), qPrintable(name));
            QTest::mouseClick(win, Qt::LeftButton, {}, pos);
        };
        click("startTaste");
        QVERIFY(backend.interviewing());
        for (int i = 0; i <= 4; ++i) {
            QTRY_COMPARE(backend.tasteStep()["index"].toInt(), i);
            if (i < 4) click(i == 2 ? "tasteChoice1" : "tasteChoice0");
            for (const int width : {360, 583}) {
                win->resize(width, 425);
                QTest::qWait(40);
                auto *next = item(win->contentItem(), "tasteNext");
                QVERIFY(next && next->isVisible());
                auto bottom = next->mapToScene(next->boundingRect().bottomRight());
                QVERIFY(bottom.y() <= win->height() && bottom.x() <= win->width());
                if (!shots.isEmpty())
                    QVERIFY(win->grabWindow().save(shots + QString("/taste-%1-%2.png").arg(width).arg(i)));
            }
            if (i < 4) click("tasteNext");
        }
        click("draftSet");
        QTRY_VERIFY(!backend.interviewing());
        QVERIFY(item(win->contentItem(), "prompt")->property("text").toString().contains("Paul Simon"));
        QVERIFY(backend.property("conversation").toString().isEmpty());
        QVERIFY(!backend.property("busy").toBool());
        QCOMPARE(backend.transportAction(), "play");
        QVERIFY2(warnings.isEmpty(), qPrintable(warnings.join('\n')));
    }

    void signedOutRoomSearchesAndCuesWithoutTheAgent() {
        // A pinned room is enough to listen: no ChatGPT sign-in gates the
        // deck, direct cues or search, and Enter previews instead of asking
        // the agent or starting playback.
        QTemporaryDir dir;
        Translator translator(dir.path() + "/language");
        QVERIFY(QCoreApplication::installTranslator(&translator));
        Theme theme(dir.path());
        Backend backend(dir.path());
        qputenv("UHC_CONFIG_DIR", dir.path().toUtf8());
        QTcpServer player;
        QVERIFY(player.listen(QHostAddress::LocalHost));
        QStringList writes;
        const QString file = "file:///music/So%20What.flac";
        bool saved = false;
        serveLoopback(player, [&](QByteArray, QJsonObject rpc, BridgeReply reply) {
            const auto args = rpc["params"].toArray().at(1).toArray();
            const auto command = args.at(0).toString();
            QJsonObject result;
            if (command == "players") {
                result = {{"count", 1}, {"players_loop", QJsonArray{QJsonObject{
                    {"playerid", "aa:bb:cc:dd:ee:ff"}, {"name", "Office"},
                    {"model", "squeezeplay"}, {"power", 1}, {"connected", 1}}}}};
            } else if (command == "status") {
                result = {{"mode", "pause"}, {"power", 1}, {"player_connected", 1}, {"mixer volume", 35},
                          {"time", 61}, {"duration", 562}, {"playlist_tracks", 1},
                          {"playlist_cur_index", 0}, {"playlist_timestamp", 123},
                          {"playlist_loop", QJsonArray{QJsonObject{
                              {"playlist index", 0}, {"title", "So What"}, {"artist", "Miles Davis"},
                              {"album", "Kind of Blue"}, {"duration", 562}, {"id", 17}, {"url", file}}}}};
            } else if (command == "songinfo") {
                result = {{"songinfo_loop", QJsonArray{QJsonObject{{"id", 17}, {"title", "So What"}, {"url", file}}}}};
            } else if (command == "favorites") {
                if (args.at(1) == "exists")
                    result = {{"exists", saved && args.at(2) == file ? 1 : 0}};
                else if (args.at(2) == "url:" + file)
                    saved = args.at(1) == "add";
            } else if (command == "search") {
                result = {{"albums_count", 1}, {"albums_loop", QJsonArray{QJsonObject{
                    {"album_id", 101}, {"album", "Kind of Blue"}, {"artist", "Miles Davis"}}}}};
            } else if (command == "play" || command == "playlist" || command == "playlistcontrol") {
                writes << command;
            }
            reply({{"id", rpc["id"]}, {"result", result}});
        });
        auto *local = backend.companion();
        local->connectLocal({{"lms", true}, {"lmsHost", "127.0.0.1"}, {"lmsPort", player.serverPort()}});
        QTRY_VERIFY_WITH_TIMEOUT(!backend.property("zones").toList().isEmpty(), 8000);
        backend.selectZone("lms:aa:bb:cc:dd:ee:ff");
        QTRY_COMPARE(backend.property("track").toMap().value("title").toString(), QString("So What"));
        QVERIFY(!backend.property("signedIn").toBool());
        QQmlApplicationEngine engine;
        QStringList warnings;
        connect(&engine, &QQmlEngine::warnings, this, [&](const QList<QQmlError> &errors) {
            for (const auto &error : errors)
                warnings << error.toString();
        });
        engine.rootContext()->setContextProperty("translator", &translator);
        engine.rootContext()->setContextProperty("theme", &theme);
        engine.rootContext()->setContextProperty("backend", &backend);
        engine.load(QUrl("qrc:/Main.qml"));
        QVERIFY(!engine.rootObjects().isEmpty());
        auto *win = qobject_cast<QQuickWindow *>(engine.rootObjects().first());
        QVERIFY(win && QTest::qWaitForWindowExposed(win));
        win->requestActivate();
        QVERIFY(QTest::qWaitForWindowActive(win));

        for (const char *name : {"cueSurprise", "cueSimilar", "cueReject", "cueMix", "searchButton", "transportToggle"}) {
            auto *control = item(win->contentItem(), name);
            QVERIFY2(control && control->isVisible() && control->isEnabled(), name);
            const QPointF corner = control->mapToScene(QPointF(control->width(), control->height()));
            QVERIFY2(corner.x() <= win->width() && corner.y() <= win->height(), name);
        }
        QVERIFY(!item(win->contentItem(), "voiceButton")->isVisible());
        auto *offer = item(win->contentItem(), "startTaste");
        QVERIFY(!offer || !offer->isVisible());
        // A paused Lyrion room keeps its position and seek control.
        auto *seek = item(win->contentItem(), "seekSlider");
        QVERIFY(seek && seek->isVisible() && seek->isEnabled());
        QCOMPARE(seek->property("value").toDouble(), 61.0);
        auto *heart = item(win->contentItem(), "likeTrack");
        QVERIFY(heart && heart->isVisible());
        QTRY_VERIFY2(heart->isEnabled(), qPrintable(backend.likeError()));
        QCOMPARE(backend.likeProvider(), "LMS");
        QVERIFY(!backend.displayedLike());
        if (const auto path = qEnvironmentVariable("DJ_TEST_SCREENSHOT"); !path.isEmpty()) {
            QTest::qWait(200);
            QVERIFY(win->grabWindow().save(path + ".local.png"));
        }

        auto *prompt = item(win->contentItem(), "prompt");
        QVERIFY(prompt);
        QTRY_VERIFY(prompt->hasActiveFocus());
        for (const char key : QByteArrayLiteral("Miles Davis"))
            QTest::keyClick(win, key);
        QTest::keyClick(win, Qt::Key_Return);
        QTRY_COMPARE(win->property("panel").toString(), QString("search"));
        QCOMPARE(win->property("searchQuery").toString(), QString("Miles Davis"));
        QTRY_VERIFY_WITH_TIMEOUT(!local->busy(), 5000);
        QVERIFY2(!local->preview().isEmpty(), qPrintable(local->notice()));
        QCOMPARE(local->preview().first().toMap().value("title").toString(), QString("Kind of Blue"));
        QVERIFY(writes.isEmpty());
        QVERIFY(prompt->property("text").toString().isEmpty());
        QVERIFY(backend.property("conversation").toString().isEmpty());
        QVERIFY(!backend.property("busy").toBool());
        QCOMPARE(backend.transportAction(), "play");
        QTest::keyClick(win, Qt::Key_Escape);
        QTRY_COMPARE(win->property("panel").toString(), QString());
        QVERIFY(win->isVisible());

        for (const bool desired : {true, false}) {
            QTRY_VERIFY(heart->isEnabled());
            QTest::mouseClick(win, Qt::LeftButton, Qt::NoModifier,
                              heart->mapToScene(heart->boundingRect().center()).toPoint());
            QTRY_COMPARE(saved, desired);
            QTRY_COMPARE(backend.displayedLike(), desired);
        }

        auto *loader = item(win->contentItem(), "panelLoader");
        QVERIFY(loader);
        for (const char *name : {"network", "queue", "diagnostics", "history", "library", "details", "search"}) {
            QVERIFY(QMetaObject::invokeMethod(win, "openPanel", Q_ARG(QString, QString::fromLatin1(name))));
            QTRY_VERIFY2(loader->isVisible(), qPrintable(warnings.join('\n')));
            if (QByteArrayView(name) == "queue") {
                QTRY_COMPARE(backend.property("queue").toMap().value("status").toString(), QString("ready"));
                const auto rows = backend.property("queue").toMap().value("items").toList();
                QCOMPARE(rows.size(), 1);
                QCOMPARE(rows.first().toMap().value("title").toString(), QString("So What"));
                QVERIFY(rows.first().toMap().value("current").toBool());
            }
            win->resize(360, 480);
            QTRY_VERIFY(loader->height() > 0);
            QTRY_VERIFY(loader->mapToScene(QPointF(loader->width(), loader->height())).y() <= win->height());
            if (const auto path = qEnvironmentVariable("DJ_TEST_SCREENSHOT"); !path.isEmpty()) {
                QTest::qWait(200);
                QVERIFY(win->grabWindow().save(path + "." + name + ".png"));
            }
            QTest::keyClick(win, Qt::Key_Escape);
            QTRY_COMPARE(win->property("panel").toString(), QString());
        }
        QVERIFY(writes.isEmpty());
        QVERIFY2(warnings.isEmpty(), qPrintable(warnings.join('\n')));
        local->disconnectLocal();
        QTRY_VERIFY_WITH_TIMEOUT(!local->running(), 5000);
    }

    void roomPickerCoversTheTrackAndLeavesTheHeaderAlone() {
        QTemporaryDir dir;
        Translator translator(dir.filePath("language"));
        Theme theme(dir.path());
        Backend backend(dir.path());
        QVariantList rooms;
        for (int i = 0; i < 18; ++i)
            rooms << QVariantMap{{"id", QString("roon:%1").arg(i)}, {"name", QString("Room %1").arg(i)}};
        backend.setProperty("zones", rooms);
        backend.setProperty("zoneId", "roon:0");
        backend.setProperty("track", QVariantMap{{"title", "The Köln Concert, Part I"}, {"artist", "Keith Jarrett"}});
        QQmlApplicationEngine engine;
        engine.rootContext()->setContextProperty("translator", &translator);
        engine.rootContext()->setContextProperty("theme", &theme);
        engine.rootContext()->setContextProperty("backend", &backend);
        engine.load(QUrl("qrc:/Main.qml"));
        QVERIFY(!engine.rootObjects().isEmpty());
        auto *win = qobject_cast<QQuickWindow *>(engine.rootObjects().first());
        QVERIFY(win && QTest::qWaitForWindowExposed(win));
        auto *context = qmlContext(win);
        auto *picker = qobject_cast<QQuickItem *>(context->objectForName("zonePicker"));
        auto *stage = qobject_cast<QQuickItem *>(context->objectForName("stageHost"));
        auto *reveal = context->objectForName("reveal");
        QVERIFY(picker && stage && reveal);
        // Compare against a visible track, not the first frame of the entrance animation.
        QTRY_VERIFY(!reveal->property("running").toBool());
        QCOMPARE(stage->opacity(), 1.0);
        auto *popup = picker->property("popup").value<QObject *>();
        QVERIFY(popup);
        auto *list = popup->property("contentItem").value<QQuickItem *>();
        QVERIFY(list);
        const auto shots = qEnvironmentVariable("DJ_ROOM_SHOTS");
        for (int width : {560, 340}) {
            win->setWidth(width);
            QTRY_COMPARE(win->width(), width);
            // The deck fits its height on the next event loop after a breakpoint change.
            QTRY_COMPARE(win->height(), win->property("deckHeight").toInt());
            QSignalSpy frame(win, &QQuickWindow::frameSwapped);
            win->update();
            QVERIFY(frame.wait());
            QTRY_COMPARE(win->height(), win->property("deckHeight").toInt());
            const auto closed = win->grabWindow();
            if (!shots.isEmpty())
                QVERIFY(closed.save(shots + QString("/closed-%1.png").arg(width)));
            const auto point = picker->mapToScene(picker->boundingRect().center()).toPoint();
            QTest::mouseClick(win, Qt::LeftButton, {}, point);
            QTRY_VERIFY(popup->property("opened").toBool());
            QVERIFY(list->mapToScene({0, 0}).y() >= picker->mapToScene({0, picker->height()}).y());
            const auto open = win->grabWindow();
            if (!shots.isEmpty())
                QVERIFY(open.save(shots + QString("/rooms-%1.png").arg(width)));
            const qreal scale = open.devicePixelRatio();
            const int corner = qRound(44 * scale);
            QCOMPARE(open.copy(0, 0, corner, corner), closed.copy(0, 0, corner, corner));
            // Changing what's behind the list must not change a pixel of the menu.
            const auto bounds = list->mapRectToScene(list->boundingRect()).intersected(
                stage->mapRectToScene(stage->boundingRect())).adjusted(4, 4, -4, -4);
            QVERIFY(!bounds.isEmpty());
            const auto overlap = QTransform::fromScale(scale, scale).mapRect(bounds).toAlignedRect();
            stage->setOpacity(0);
            QCOMPARE(win->grabWindow().copy(overlap), open.copy(overlap));
            stage->setOpacity(1);
            QTest::keyClick(win, Qt::Key_End);
            QTest::keyClick(win, Qt::Key_Escape);
            QTRY_VERIFY(!popup->property("visible").toBool());
            QVERIFY(win->isVisible());
            QCOMPARE(backend.property("zoneId").toString(), "roon:0");
        }
        QTest::keyClick(win, Qt::Key_Space);
        QTRY_VERIFY(popup->property("opened").toBool());
        QTest::keyClick(win, Qt::Key_End);
        QTest::keyClick(win, Qt::Key_Return);
        QTRY_COMPARE(backend.property("zoneId").toString(), "roon:17");
    }

    void windowLoadsAndAnswersTheKeyboard() {
        // A temp language and theme, so the test never depends on the desktop's.
        QTemporaryDir dir;
        Translator translator(dir.path() + "/language");
        QCoreApplication::installTranslator(&translator);
        Theme theme(dir.path());
        Backend backend(dir.path());

        QQmlApplicationEngine engine;
        QStringList warnings;
        connect(&engine, &QQmlEngine::warnings, this, [&](const QList<QQmlError> &errors) {
            for (const auto &error : errors)
                warnings << error.toString();
        });
        engine.rootContext()->setContextProperty("translator", &translator);
        engine.rootContext()->setContextProperty("theme", &theme);
        engine.rootContext()->setContextProperty("backend", &backend);
        engine.load(QUrl("qrc:/Main.qml"));
        QVERIFY(!engine.rootObjects().isEmpty());
        auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().first());
        QVERIFY(window);
        QVERIFY(QTest::qWaitForWindowExposed(window));
        window->requestActivate();
        QVERIFY(QTest::qWaitForWindowActive(window));

        QTest::keyClick(window, Qt::Key_P, Qt::ControlModifier);
        auto *editor = item(window->contentItem(), "profileEditor");
        QVERIFY(editor);
        QTRY_VERIFY(editor->isVisible());
        auto *back = item(window->contentItem(), "panelBack");
        QVERIFY(back);
        for (const QSize size : {QSize(360, 400), QSize(583, 423)}) {
            window->resize(size);
            QTRY_COMPARE(window->size(), size);
            for (auto *control : {editor, back}) {
                QTRY_VERIFY(control->width() > 0);
                QTRY_VERIFY(control->mapToScene(QPointF(control->width(), control->height())).x() <= size.width() - 10);
                QTRY_VERIFY(control->mapToScene(QPointF(control->width(), control->height())).y() <= size.height());
            }
        }
        editor->forceActiveFocus();
        QTest::keyClick(window, Qt::Key_J);
        QCOMPARE(editor->property("text").toString(), QString("j"));
        QTest::keyClick(window, Qt::Key_Escape);
        QTest::keyClick(window, Qt::Key_P, Qt::ControlModifier);
        QTRY_COMPARE(editor->property("text").toString(), QString("j"));
        QTest::keyClick(window, Qt::Key_Escape);
        QTest::keyClick(window, Qt::Key_Escape);
        QTRY_VERIFY(!window->isVisible());
        backend.setProperty("zones", QVariantList{QVariantMap{{"id", "roon:office"}, {"name", "Office"}}});
        backend.setProperty("zoneId", "roon:office");
        backend.setProperty("signedIn", true);
        backend.setProperty("track", QVariantMap{{"title", "The Köln Concert, Part I"},
                                                 {"artist", "Keith Jarrett"},
                                                 {"album", "The Köln Concert"},
                                                 {"state", "playing"},
                                                 {"art", ""}});
        QVERIFY(QMetaObject::invokeMethod(window, "summon"));
        auto *prompt = item(window->contentItem(), "prompt");
        QVERIFY(prompt);
        QTRY_VERIFY(prompt->hasActiveFocus());
        auto *heart = item(window->contentItem(), "likeTrack");
        QTRY_VERIFY(heart && heart->isVisible() && heart->width() > 0);
        QVERIFY(backend.property("likeProvider").toString().isEmpty());
        QVERIFY(heart->property("text").toString().contains("DJ"));
        const auto point = heart->mapToScene(heart->boundingRect().center()).toPoint();
        QTest::mousePress(window, Qt::LeftButton, {}, point);
        QVERIFY(heart->property("pressed").toBool());
        const auto first = backend.property("track").toMap();
        auto next = first;
        next["title"] = "Part II";
        backend.setProperty("track", next);
        QTest::mouseRelease(window, Qt::LeftButton, {}, point);
        QVERIFY(!backend.property("liked").toBool());
        backend.setProperty("track", first);
        QVERIFY(!backend.property("liked").toBool());
        QTest::mouseClick(window, Qt::LeftButton, {}, point);
        QVERIFY(backend.property("liked").toBool());
        QTest::mouseClick(window, Qt::LeftButton, {}, point);
        QVERIFY(!backend.property("liked").toBool());
        prompt->forceActiveFocus();
        QTest::keyClick(window, Qt::Key_M);
        QCOMPARE(prompt->property("text").toString(), QString("m"));
        auto *reply = item(window->contentItem(), "latestReply");
        QVERIFY(reply);
        backend.setProperty("status", QString("An album and a recording\n").repeated(20));
        QTRY_VERIFY(reply->isVisible() && reply->height() > 0);
        QTRY_VERIFY(reply->property("contentHeight").toReal() > reply->height());
        backend.setProperty("status", QString());
        QTRY_VERIFY(!reply->isVisible());
        if (const auto output = qEnvironmentVariable("DJ_TEST_SCREENSHOT"); !output.isEmpty()) {
            prompt->setProperty("text", "Something soulful for a late night");
            QTest::qWait(400);
            QVERIFY(window->grabWindow().save(output));
            if (const auto cover = qEnvironmentVariable("DJ_TEST_COVER"); !cover.isEmpty()) {
                backend.setProperty("interviewed", true);
                backend.setProperty("track", QVariantMap{{"title", "Consequences of the Crown"},
                                                        {"artist", "Shelby Lynne"},
                                                        {"album", "Consequences of the Crown"},
                                                        {"state", "playing"},
                                                        {"art", QUrl::fromLocalFile(cover).toString()}});
                QTest::qWait(500);
                QVERIFY(window->grabWindow().save(output + ".cover.png"));
            }
        }

        QVERIFY2(warnings.isEmpty(), qPrintable(warnings.join('\n')));
        QCoreApplication::removeTranslator(&translator);
    }
};

QTEST_MAIN(HiphiDjTests)
#include "hiphidj_tests.moc"
