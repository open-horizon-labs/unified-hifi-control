#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLockFile>
#include <QScopeGuard>
#include <QTcpServer>
#include <QTcpSocket>
#include <QTemporaryDir>
#include <QtTest>
#include <cmath>
#include <functional>
#include <limits>

#include "backend.h"

namespace {

bool write(const QString &path, const QByteArray &contents) {
    QFile file(path);
    return file.open(QIODevice::WriteOnly | QIODevice::Truncate) && file.write(contents) == contents.size();
}

QByteArray read(const QString &path) {
    QFile file(path);
    return file.open(QIODevice::ReadOnly) ? file.readAll() : QByteArray();
}

QJsonObject stored(const QTemporaryDir &dir) {
    return QJsonDocument::fromJson(read(dir.filePath("listener.json"))).object();
}

const QVariantMap song{{"title", "Night Game"}, {"artist", "Paul Simon"}, {"album", "Still Crazy"}};

void pin(Backend &dj, const QString &room = "roon:a") {
    dj.setProperty("zones", QVariantList{QVariantMap{{"id", room}, {"name", "Office"}}});
    dj.setProperty("zoneId", room);
}

QVariantMap playing(QVariantMap item) {
    item["state"] = "playing";
    return item;
}

auto useCodexFixture(const QTemporaryDir &dir) {
    const auto savedPath = qgetenv("PATH");
    const auto savedData = qgetenv("XDG_DATA_HOME");
    qputenv("XDG_DATA_HOME", dir.path().toUtf8());
    qputenv("PATH", dir.path().toUtf8() + ":" + savedPath);
    return qScopeGuard([savedPath, savedData] {
        qputenv("PATH", savedPath);
        if (savedData.isNull())
            qunsetenv("XDG_DATA_HOME");
        else
            qputenv("XDG_DATA_HOME", savedData);
    });
}

}

class BackendTests : public QObject {
    Q_OBJECT
  private slots:
    void storedTasteIsNeverTruncated() {
        QTemporaryDir dir;
        constexpr int saves = 40, tracks = 90;
        // Well past the old 32,000 character limit, and 40 full revisions of it.
        const QString big = QString("Never play live albums. ").repeated(1500);
        {
            Backend dj(dir.path());
            for (int i = 0; i < saves; ++i)
                QVERIFY(dj.saveProfile(big + QString::number(i)));
            QCOMPARE(dj.property("profile").toString().size(), big.size() + 2);
            QCOMPARE(dj.property("revisions").toList().size(), saves);
            pin(dj);
            for (int i = 0; i < tracks; ++i) {
                dj.setProperty("track", QVariantMap{{"title", QString("Song %1").arg(i)}, {"artist", "A"}});
                QVERIFY(dj.setLiked(true, dj.property("trackRevision").toString()));
            }
        }
        Backend restored(dir.path());
        QCOMPARE(restored.property("profile").toString(), big + QString::number(saves - 1));
        QCOMPARE(restored.property("revisions").toList().size(), saves);
        pin(restored);
        for (const int i : {0, tracks / 2, tracks - 1}) {
            restored.setProperty("track", QVariantMap{{"title", QString("Song %1").arg(i)}, {"artist", "A"}});
            QVERIFY2(restored.property("liked").toBool(), qPrintable(QString::number(i)));
        }
    }

    void anotherProcessesTasteEditIsAdoptedNotOverwritten() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        QVERIFY(dj.saveProfile("mine"));
        auto object = stored(dir);
        object["profile"] = "edited by hand";
        object["interviewed"] = true;
        QVERIFY(write(dir.filePath("listener.json"), QJsonDocument(object).toJson()));
        const auto edited = read(dir.filePath("listener.json"));
        QVERIFY(!dj.saveProfile("replacement"));
        QCOMPARE(dj.property("profile").toString(), "edited by hand");
        QVERIFY(dj.property("interviewed").toBool());
        QCOMPARE(read(dir.filePath("listener.json")), edited);
        QVERIFY(dj.property("status").toString().contains("elsewhere"));
        // Having seen the latest, the listener's next attempt goes through on top of it.
        QVERIFY(dj.saveProfile("replacement"));
        QCOMPARE(stored(dir)["profile"].toString(), "replacement");
        QCOMPARE(stored(dir)["revisions"].toArray().first().toObject()["text"].toString(), "edited by hand");
    }

    void aLikeIsNotWrittenOverAnotherProcessesEdit() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("track", song);
        const auto revision = dj.property("trackRevision").toString();
        QVERIFY(dj.saveProfile("mine"));
        auto object = stored(dir);
        object["profile"] = "theirs";
        QVERIFY(write(dir.filePath("listener.json"), QJsonDocument(object).toJson()));
        QVERIFY(!dj.setLiked(true, revision));
        QVERIFY(!dj.property("liked").toBool());
        QCOMPARE(stored(dir)["profile"].toString(), "theirs");
        QVERIFY(dj.setLiked(true, revision));
        QCOMPARE(stored(dir)["profile"].toString(), "theirs");
        QCOMPARE(stored(dir)["likes"].toArray().size(), 1);
    }

    void providerLikesFollowTheRecordingAndListener() {
        const QJsonObject track{{"title", "Night Game"}, {"artist", "Paul Simon"},
                                {"album", "Still Crazy"}, {"duration", 195}, {"artworkKey", "cover"}};
        QJsonObject request;
        Embedded::Reply reply;
        std::shared_ptr<std::atomic_bool> cancelled;
        int calls = 0;
        Favorite heart([&](auto command, auto done, auto cancel) {
            request = std::move(command);
            reply = std::move(done);
            cancelled = std::move(cancel);
            ++calls;
        });
        QSignalSpy confirmed(&heart, &Favorite::confirmed);
        heart.select("roon:a", "first", track, "ready", {});
        QCOMPARE(heart.provider(), "Roon");
        QCOMPARE(request.value("action").toString(), "status");
        QCOMPARE(request.value("track").toObject(), track);
        QVERIFY(!heart.setLiked(true, heart.revision()));
        reply(QJsonObject{{"favorite", true}, {"profile", "alex"}}, {});
        QVERIFY(heart.liked());
        QVERIFY(confirmed.isEmpty());
        heart.select("roon:a", "first", track, "ready", {});
        QCOMPARE(calls, 1);
        const auto before = heart.revision();
        QVERIFY(heart.setLiked(false, before));
        QCOMPARE(request.value("action").toString(), "remove");
        QCOMPARE(request.value("profile").toString(), "alex");
        QVERIFY(!heart.setLiked(false, before));
        auto stale = reply;
        const auto oldCancel = cancelled;
        heart.select("roon:a", "first", track, "ready", "sam");
        QVERIFY(oldCancel->load());
        QCOMPARE(request.value("action").toString(), "status");
        QCOMPARE(request.value("profile").toString(), "sam");
        reply(QJsonObject{{"favorite", true}, {"profile", "sam"}}, {});
        stale(QJsonObject{{"favorite", false}, {"profile", "alex"}}, {});
        QVERIFY(heart.liked());
        QVERIFY(!heart.setLiked(false, before));
        QVERIFY(confirmed.isEmpty());
        QVERIFY(heart.setLiked(false, heart.revision()));
        reply(QJsonObject{{"favorite", false}, {"profile", "sam"}}, {});
        QVERIFY(!heart.liked());
        QCOMPARE(confirmed.size(), 1);
        QVERIFY(!confirmed.takeFirst().first().toBool());
        QVERIFY(heart.setLiked(true, heart.revision()));
        QCOMPARE(request.value("action").toString(), "add");
        stale = reply;
        heart.select("roon:a", "next", track, "ready", "sam");
        stale(QJsonObject{{"favorite", true}, {"profile", "sam"}}, {});
        QVERIFY(heart.pending());
        QVERIFY(confirmed.isEmpty());
        reply(QJsonObject{{"favorite", false}, {"profile", "sam"}, {"banned", true}}, {});
        QVERIFY(!heart.setLiked(true, heart.revision()));
        QVERIFY(!heart.error().isEmpty());
    }

    void serviceStatusIsNotADjVoteAndLocalFeedbackCannotEraseIt() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("track", song);
        const auto trackRevision = dj.property("trackRevision").toString();
        QVERIFY(dj.setLiked(true, trackRevision));

        Embedded::Reply reply;
        int calls = 0;
        dj.favorite.m_call = [&](auto, auto done, auto) {
            reply = std::move(done);
            ++calls;
        };
        dj.favorite.select("roon:a", trackRevision, QJsonObject::fromVariantMap(song), "ready", "alex");
        QVERIFY(!dj.canLike());
        reply(QJsonObject{{"favorite", false}, {"profile", "alex"}}, {});
        QVERIFY(!dj.property("liked").toBool());
        QCOMPARE(stored(dir)["likes"].toArray().size(), 1);
        QVERIFY(!dj.setLiked(true, trackRevision));
        QVERIFY(dj.setLiked(true, dj.likeRevision()));
        QVERIFY(!dj.property("liked").toBool());
        reply(QJsonObject{{"favorite", true}, {"profile", "alex"}}, {});
        for (const auto *vote : {"dislike", "skip", "clear"}) {
            QVERIFY(dj.rate(vote, trackRevision));
            QVERIFY(dj.property("liked").toBool());
        }
        QCOMPARE(calls, 2);
        QVERIFY(stored(dir)["likes"].toArray().isEmpty());
        QVERIFY(dj.setLiked(false, dj.likeRevision()));
        reply(QJsonObject{{"favorite", false}, {"profile", "alex"}}, {});
        QVERIFY(!dj.property("liked").toBool());
        QVERIFY(dj.setLiked(true, dj.likeRevision()));
        QVERIFY(stored(dir)["likes"].toArray().isEmpty());
        reply({}, "Unconfirmed");
        QVERIFY(stored(dir)["likes"].toArray().isEmpty());
        QVERIFY(!dj.canLike());
        dj.favorite.refresh();
        reply(QJsonObject{{"favorite", false}, {"profile", "alex"}}, {});
        QVERIFY(dj.setLiked(true, dj.likeRevision()));
        reply(QJsonObject{{"favorite", true}, {"profile", "alex"}}, {});
        QCOMPARE(stored(dir)["likes"].toArray().size(), 1);
        QVERIFY(dj.setLiked(false, dj.likeRevision()));
        reply(QJsonObject{{"favorite", false}, {"profile", "alex"}}, {});
        QVERIFY(stored(dir)["likes"].toArray().isEmpty());
    }

    void onlyUnsupportedTracksFallBackToDj() {
        QJsonObject request;
        Embedded::Reply reply;
        Favorite heart([&](auto command, auto done, auto) {
            request = std::move(command);
            reply = std::move(done);
        });
        QSignalSpy confirmed(&heart, &Favorite::confirmed);
        const auto track = QJsonObject::fromVariantMap(song);
        for (const auto *status : {"disabled", "readOnly", "unavailable"}) {
            heart.select("roon:a", "song", track, status, "alex");
            QVERIFY(heart.provider().isEmpty());
        }
        QVERIFY(!reply);
        const auto local = heart.revision();
        heart.select("roon:a", "song", track, "ready", {});
        reply({}, "Choose a Roon profile in Library.");
        QCOMPARE(heart.provider(), "Roon");
        QVERIFY(!heart.error().isEmpty());
        QVERIFY(!heart.setLiked(true, local));

        heart.select("lms:a", "song", track, "disabled", "alex");
        QCOMPARE(heart.provider(), "LMS");
        QVERIFY(!request.contains("profile"));
        reply(QJsonObject{{"favorite", false}}, {});
        QVERIFY(heart.setLiked(true, heart.revision()));
        QVERIFY(!request.contains("profile"));
        reply({}, "Couldn’t confirm the change.");
        QVERIFY(!heart.error().isEmpty());
        QVERIFY(!heart.liked());
        QCOMPARE(heart.provider(), "LMS");
        QVERIFY(confirmed.isEmpty());
        heart.refresh();
        QCOMPARE(request.value("action").toString(), "status");
        reply(QJsonObject{{"favorite", false}}, {});
        QVERIFY(heart.setLiked(true, heart.revision()));
        reply(QJsonObject{{"favorite", true}}, {});
        QVERIFY(heart.liked());
        QCOMPARE(confirmed.size(), 1);
        QVERIFY(confirmed.first().first().toBool());

        heart.select("lms:a", "radio", track, "disabled", {});
        reply({}, "LMS Favorites only supports local tracks.");
        QVERIFY(heart.provider().isEmpty());
        QVERIFY(heart.error().isEmpty());
        QVERIFY(!heart.pending());
    }

    void aRoomChangeKeepsAnotherProcessesTasteEdit() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        QVERIFY(dj.saveProfile("mine"));
        auto object = stored(dir);
        object["profile"] = "theirs";
        QVERIFY(write(dir.filePath("listener.json"), QJsonDocument(object).toJson()));
        dj.setProperty("zones", QVariantList{QVariantMap{{"id", "roon:a"}}});
        dj.selectZone("roon:a");
        QCOMPARE(dj.property("zoneId").toString(), "roon:a");
        QCOMPARE(stored(dir)["zone"].toString(), "roon:a");
        QCOMPARE(stored(dir)["profile"].toString(), "theirs");
        QCOMPARE(dj.property("profile").toString(), "theirs");
    }

    void tasteAndLocalPinDoNotBringBackOldBridgeCredentials() {
        QTemporaryDir dir;
        const auto path = dir.filePath("listener.json");
        QVERIFY(write(path, "{\"version\":1,\"url\":\"http://first.local\",\"token\":\"old\",\"zone\":\"roon:first\"}"));
        Backend dj(dir.path());
        QVERIFY(write(path, "{\"version\":1,\"url\":\"http://second.local\",\"token\":\"new\",\"zone\":\"roon:second\"}"));
        emit dj.companion()->modeChanged(true);
        dj.setProperty("zones", QVariantList{QVariantMap{{"id", "roon:local"}}});
        dj.selectZone("roon:local");
        QVERIFY(dj.saveProfile("Quiet piano"));
        const auto object = stored(dir);
        QCOMPARE(object["url"].toString(), "http://second.local");
        QCOMPARE(object["token"].toString(), "new");
        QCOMPARE(object["zone"].toString(), "roon:second");
        QCOMPARE(object["localZone"].toString(), "roon:local");
        const auto other = QFileDevice::ReadGroup | QFileDevice::WriteGroup | QFileDevice::ExeGroup
                          | QFileDevice::ReadOther | QFileDevice::WriteOther | QFileDevice::ExeOther;
        QVERIFY(!(QFile::permissions(path) & other));
    }

    void anotherWriterHoldingTheProfileLockCannotBeOverwritten() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        QVERIFY(dj.saveProfile("saved"));
        QLockFile lock(dir.filePath("listener.json.lock"));
        QVERIFY(lock.tryLock());
        QVERIFY(!dj.saveProfile("contested"));
        QCOMPARE(stored(dir)["profile"].toString(), "saved");
        QCOMPARE(dj.profileText(), "saved");
        lock.unlock();
        QVERIFY(dj.saveProfile("retry"));
    }

    void aStoredUrlDoesNotExposeCredentialsThroughTheUi() {
        QTemporaryDir dir;
        QVERIFY(write(dir.filePath("listener.json"),
                      "{\"version\":1,\"url\":\"https://user:private@example.net\",\"token\":\"sensitive\"}"));
        Backend dj(dir.path());
        QVERIFY(dj.property("url").toString().isEmpty());
    }

    void anUnreadableReplacementIsLeftAlone() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        QVERIFY(dj.saveProfile("mine"));
        QVERIFY(write(dir.filePath("listener.json"), "{ half an edit"));
        QVERIFY(!dj.saveProfile("later"));
        QCOMPARE(read(dir.filePath("listener.json")), QByteArray("{ half an edit"));
        QCOMPARE(dj.property("profile").toString(), "mine");
        // Once the file is whole again, its content is what the next save builds on.
        QVERIFY(write(dir.filePath("listener.json"), R"({"version":1,"profile":"repaired"})"));
        QVERIFY(!dj.saveProfile("later"));
        QCOMPARE(dj.property("profile").toString(), "repaired");
        QVERIFY(dj.saveProfile("later"));
    }

    void aDeletedFileIsSimplyRecreated() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        QVERIFY(dj.saveProfile("mine"));
        QVERIFY(QFile::remove(dir.filePath("listener.json")));
        QVERIFY(dj.saveProfile("again"));
        QCOMPARE(stored(dir)["profile"].toString(), "again");
    }

    void unknownKeysAndBothModesRoomsSurviveASave() {
        QTemporaryDir dir;
        QVERIFY(write(dir.filePath("listener.json"),
                      R"({"version":1,"zone":"roon:bridge","localZone":"roon:local","future":{"keep":[1,2]}})"));
        Backend dj(dir.path());
        QCOMPARE(dj.property("zoneId").toString(), "roon:bridge");
        QVERIFY(dj.saveProfile("x"));
        const auto object = stored(dir);
        QCOMPARE(object["zone"].toString(), "roon:bridge");
        QCOMPARE(object["localZone"].toString(), "roon:local");
        QCOMPARE(object["future"].toObject()["keep"].toArray().size(), 2);
    }

    void eachModeKeepsItsOwnRoom() {
        QTemporaryDir dir;
        QVERIFY(write(dir.filePath("listener.json"),
                      "{\"version\":1,\"zone\":\"roon:bridge\",\"localZone\":\"roon:local\",\"url\":\"http://127.0.0.1:9\"}"));
        Backend dj(dir.path());
        auto *companion = dj.companion();
        // Leaving a bridge that was never entered changes nothing.
        emit companion->modeChanged(false);
        QCOMPARE(dj.property("zoneId").toString(), "roon:bridge");
        pin(dj, "roon:bridge");
        emit companion->modeChanged(true);
        QCOMPARE(dj.property("zoneId").toString(), "roon:local");
        QVERIFY(dj.property("zones").toList().isEmpty());
        QVERIFY(dj.property("track").toMap().isEmpty());
        QCOMPARE(stored(dir)["zone"].toString(), "roon:bridge");
        QCOMPARE(stored(dir)["localZone"].toString(), "roon:local");
        // The engine reconnecting keeps this mode's room.
        emit companion->modeChanged(true);
        QCOMPARE(dj.property("zoneId").toString(), "roon:local");
        emit companion->modeChanged(false);
        QCOMPARE(dj.property("zoneId").toString(), "roon:bridge");
        QCOMPARE(dj.property("url").toString(), "http://127.0.0.1:9");
        QCOMPARE(stored(dir)["localZone"].toString(), "roon:local");
    }

    void leavingAModeEndsItsSessionAndTheNewOneStartsClean() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("signedIn", true);
        dj.setProperty("active", true);
        dj.setProperty("conversation", "You   play jazz\n\n");
        dj.setProperty("track", playing(song));
        emit dj.companion()->modeChanged(true);
        QVERIFY(!dj.property("active").toBool());
        QVERIFY(dj.property("conversation").toString().isEmpty());
        QVERIFY(!dj.property("busy").toBool());
        QVERIFY(dj.property("track").toMap().isEmpty());
        QVERIFY(dj.property("trackRevision").toString().isEmpty());
    }

    void signedOutPlaybackRestoresEachPinAndControlsLocalLyrion() {
        QTemporaryDir dir;
        const auto oldPath = qgetenv("PATH");
        const auto oldConfig = qgetenv("UHC_CONFIG_DIR");
        const auto restore = qScopeGuard([oldPath, oldConfig] {
            qputenv("PATH", oldPath);
            if (oldConfig.isNull())
                qunsetenv("UHC_CONFIG_DIR");
            else
                qputenv("UHC_CONFIG_DIR", oldConfig);
        });
        qputenv("PATH", dir.path().toUtf8());
        qputenv("UHC_CONFIG_DIR", dir.path().toUtf8());

        bool available = true;
        double level = 35, position = 61;
        int seeks = 0;
        QList<int> volumeWrites;
        std::function<void()> finishVolume;
        // Keep the LMS adapter's companion CLI connection away from localhost's usual 9090.
        const QHostAddress fixtureHost(QStringLiteral("127.0.0.2"));
        QTcpServer bridge;
        QVERIFY(bridge.listen(fixtureHost));
        connect(&bridge, &QTcpServer::newConnection, &bridge, [&] {
            auto *socket = bridge.nextPendingConnection();
            connect(socket, &QTcpSocket::readyRead, socket, [&, socket, wire = QByteArray()]() mutable {
                wire += socket->readAll();
                const auto headers = wire.indexOf("\r\n\r\n");
                if (headers < 0 || wire.startsWith("GET /events "))
                    return;
                const auto send = [socket](const QJsonObject &response) {
                    const auto body = QJsonDocument(response).toJson(QJsonDocument::Compact);
                    socket->write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: "
                                  + QByteArray::number(body.size()) + "\r\n\r\n" + body);
                    socket->disconnectFromHost();
                };
                QJsonObject response;
                if (wire.startsWith("POST /jsonrpc.js ")) {
                    const auto rpc = QJsonDocument::fromJson(wire.mid(headers + 4)).object();
                    if (rpc.isEmpty())
                        return;
                    const auto command = rpc["params"].toArray().at(1).toArray();
                    QJsonObject result;
                    if (command.at(0) == "players") {
                        result = {{"count", 1}, {"players_loop", QJsonArray{QJsonObject{
                            {"playerid", "aa:bb:cc:dd:ee:ff"}, {"name", "Study"},
                            {"model", "squeezeplay"}, {"power", 1}, {"connected", 1}}}}};
                    } else if (command.at(0) == "status") {
                        result = {{"mode", "pause"}, {"power", 1}, {"mixer volume", level},
                                  {"time", position}, {"duration", 562}, {"can_seek", 1},
                                  {"playlist_tracks", 1}, {"playlist_cur_index", 0},
                                  {"playlist_loop", QJsonArray{QJsonObject{{"title", "So What"},
                                      {"artist", "Miles Davis"}, {"album", "Kind of Blue"}, {"duration", 562}}}}};
                    } else if (command.at(0) == "time") {
                        position = command.at(1).toDouble();
                        ++seeks;
                    } else if (command.at(0) == "mixer" && command.at(1) == "volume" &&
                               command.at(2).toString().startsWith('+')) {
                        const auto delta = command.at(2).toString().toInt();
                        volumeWrites.append(delta);
                        if (volumeWrites.size() == 1) {
                            finishVolume = [&, delta, send, id = rpc["id"]] {
                                level += delta;
                                send({{"id", id}, {"result", QJsonObject{}}});
                            };
                            return;
                        }
                        level += delta;
                    } else if (command.at(0) == "search") {
                        result = {{"albums_count", 1}, {"albums_loop", QJsonArray{QJsonObject{
                            {"album_id", 101}, {"album", "Kind of Blue"}, {"artist", "Miles Davis"}}}}};
                    }
                    response = {{"id", rpc["id"]}, {"result", result}};
                } else if (wire.startsWith("GET /zones ")) {
                    QJsonArray zones;
                    if (available)
                        zones.append(QJsonObject{{"zone_id", "roon:a"}, {"zone_name", "Office"}});
                    response.insert("zones", zones);
                } else {
                    const auto rpc = QJsonDocument::fromJson(wire.mid(headers + 4)).object();
                    if (rpc.isEmpty())
                        return;
                    QCOMPARE(rpc["params"].toObject()["name"].toString(), "hifi_now_playing");
                    const QJsonObject data{{"zone_id", "roon:a"}, {"title", "Night Game"},
                                           {"artist", "Paul Simon"}, {"state", "playing"}};
                    const QJsonObject result{{"structuredContent", QJsonObject{{"data", data}}}};
                    response = {{"jsonrpc", "2.0"}, {"id", rpc["id"]}, {"result", result}};
                }
                send(response);
            });
        });
        const QString lyrion = "lms:aa:bb:cc:dd:ee:ff";
        const QJsonObject stored{{"version", 1}, {"zone", "roon:a"}, {"localZone", lyrion},
                                 {"url", QString("http://%1:%2").arg(fixtureHost.toString()).arg(bridge.serverPort())}};
        QVERIFY(write(dir.filePath("listener.json"), QJsonDocument(stored).toJson()));
        Backend dj(dir.path());
        dj.start();
        QTRY_COMPARE_WITH_TIMEOUT(dj.transportAction(), "pause", 3000);
        QVERIFY(!dj.agentAvailable());
        QVERIFY(!dj.property("signedIn").toBool());
        const auto oldRevision = dj.property("trackRevision").toString();

        available = false;
        dj.refresh();
        QTRY_VERIFY_WITH_TIMEOUT(dj.property("zones").toList().isEmpty(), 3000);
        QCOMPARE(dj.property("zoneId").toString(), "roon:a");
        QVERIFY(dj.property("trackRevision").toString().isEmpty());
        QVERIFY(!dj.nextTrack(oldRevision));

        available = true;
        dj.refresh();
        QTRY_COMPARE_WITH_TIMEOUT(dj.transportAction(), "pause", 3000);
        QVERIFY(dj.property("trackRevision").toString() != oldRevision);
        QVERIFY(!dj.setLiked(true, oldRevision));

        auto *local = dj.companion();
        local->connectLocal({{"lms", true}, {"lmsHost", fixtureHost.toString()}, {"lmsPort", bridge.serverPort()}});
        QTRY_COMPARE(dj.property("track").toMap().value("title").toString(), "So What");
        QCOMPARE(dj.property("zoneId").toString(), lyrion);
        QVERIFY(!dj.property("signedIn").toBool());
        const auto revision = dj.property("trackRevision").toString();
        QVERIFY(!dj.seek(90, oldRevision));
        QVERIFY(dj.seek(90, revision));
        QTRY_COMPARE(seeks, 1);
        QCOMPARE(position, 90.0);

        // LMS advertises 2.5% steps but rounds a relative write to an integer.
        QTRY_COMPARE(dj.volume()["value"].toDouble(), 35.0);
        QVERIFY(dj.setVolume(37.5, dj.volume()["revision"].toString()));
        QTRY_VERIFY(finishVolume);
        QVERIFY(dj.setVolume(42.5, dj.volume()["revision"].toString()));
        QCOMPARE(volumeWrites.size(), 1);
        finishVolume();
        QTRY_COMPARE(volumeWrites.size(), 2);
        QTRY_VERIFY(!dj.volume()["pending"].toBool());
        QCOMPARE(dj.volume()["value"].toDouble(), 43.0);

        local->search("Miles Davis", false);
        QTRY_VERIFY(!local->preview().isEmpty());
        const auto preview = local->preview();
        local->clearHistory();
        QTRY_VERIFY(!local->busy());
        QVERIFY2(local->notice().isEmpty(), qPrintable(local->notice()));
        QVERIFY(local->preview().isEmpty());
        local->cue("append", preview);
        QVERIFY(!local->steeringPending());

        local->disconnectLocal();
        QTRY_COMPARE(dj.property("track").toMap().value("title").toString(), "Night Game");
        QCOMPARE(dj.property("zoneId").toString(), "roon:a");
        QVERIFY(!dj.seek(100, revision));
    }

    void manualPlaybackNeedsNoAccountAndNoCodex() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        pin(dj);
        QVERIFY(!dj.property("signedIn").toBool());
        dj.setProperty("track", playing(QVariantMap(song)));
        QVERIFY(dj.canNext());
        QVERIFY(dj.canLike());
        QCOMPARE(dj.transportAction(), "pause");
        const auto revision = dj.property("trackRevision").toString();
        QVERIFY(dj.setLiked(true, revision));
        QVERIFY(dj.rate("skip", revision));
        QVERIFY(!dj.property("busy").toBool());
        auto paused = song;
        paused["state"] = "paused";
        dj.setProperty("track", paused);
        QCOMPARE(dj.transportAction(), "play");
        auto skippable = song;
        skippable["state"] = "playing";
        QVERIFY(!dj.canPrevious());
        skippable["canSkip"] = true;
        dj.setProperty("track", skippable);
        QVERIFY(dj.canPrevious());
    }

    void ratingsFollowTheCurrentRecordingOnly() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("track", song);
        const auto revision = dj.property("trackRevision").toString();
        QVERIFY(!dj.rate("love", revision));
        QVERIFY(!dj.rate("like", "stale"));
        QVERIFY(!dj.rate("like", {}));
        QVERIFY(dj.rate("like", revision));
        QVERIFY(dj.property("liked").toBool());
        // A skip is not a retraction of a saved like; a dislike or a clear is.
        QVERIFY(dj.rate("skip", revision));
        QVERIFY(dj.property("liked").toBool());
        QVERIFY(dj.rate("dislike", revision));
        QVERIFY(!dj.property("liked").toBool());
        QVERIFY(dj.rate("like", revision));
        QVERIFY(dj.rate("clear", revision));
        QVERIFY(!dj.property("liked").toBool());
        auto other = song;
        other["album"] = "Live";
        dj.setProperty("track", other);
        QVERIFY(!dj.rate("like", revision));
        dj.setProperty("zones", QVariantList{});
        QVERIFY(!dj.rate("like", dj.property("trackRevision").toString()));
    }

    void anAdapterRecordingChangeInvalidatesControlsEvenWhenTheTitleStaysTheSame() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        pin(dj);
        auto item = playing(song);
        item["recordingRevision"] = "first";
        dj.setProperty("track", item);
        const auto first = dj.property("trackRevision").toString();
        QVERIFY(dj.setLiked(true, first));
        item["position"] = 40;
        dj.setProperty("track", item);
        QCOMPARE(dj.property("trackRevision").toString(), first);
        item["recordingRevision"] = "second";
        dj.setProperty("track", item);
        QVERIFY(dj.property("trackRevision").toString() != first);
        QVERIFY(!dj.setLiked(false, first));
        QVERIFY(dj.property("liked").toBool());
    }

    void seekingNeedsASeekableCurrentTrackInsideItsLength() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        pin(dj);
        auto item = playing(QVariantMap(song));
        dj.setProperty("track", item);
        const auto revision = dj.property("trackRevision").toString();
        QVERIFY(!dj.seek(10, revision));
        item["canSeek"] = true;
        item["duration"] = 200.0;
        dj.setProperty("track", item);
        QVERIFY(!dj.seek(10, "stale"));
        QVERIFY(!dj.seek(-1, revision));
        QVERIFY(!dj.seek(201, revision));
        QVERIFY(!dj.seek(std::nan(""), revision));
        QVERIFY(!dj.seek(std::numeric_limits<double>::infinity(), revision));
    }

    void questionsAreForTheCurrentTrackAndNeedAnAccount() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("track", playing(QVariantMap(song)));
        const auto revision = dj.property("trackRevision").toString();
        QVERIFY(!dj.ask("Who produced this?", revision));
        QVERIFY(dj.property("status").toString().contains("Sign in"));
        QVERIFY(!dj.property("busy").toBool());
        dj.setProperty("signedIn", true);
        QVERIFY(!dj.ask("   ", revision));
        QVERIFY(!dj.ask("Who produced this?", "stale"));
        QVERIFY(!dj.property("busy").toBool());
        QVERIFY(dj.property("conversation").toString().isEmpty());
    }

    void withoutAnAccountTheTranscriptIsUntouchedAndNothingStarts() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("track", playing(QVariantMap(song)));
        QVERIFY(!dj.send("play something quiet"));
        QVERIFY(!dj.property("busy").toBool());
        QVERIFY(dj.property("conversation").toString().isEmpty());
    }

    void aDirectCueReplacesTheModelsSetButNeverAReadOnlyQuestion_data() {
        QTest::addColumn<QString>("text");
        QTest::addColumn<bool>("askAboutTrack");
        QTest::addColumn<bool>("readOnly");
        QTest::newRow("explicit-question") << QString("Who produced this?") << true << true;
        // Typed text always reaches the DJ as a request; only the Ask button is read-only.
        QTest::newRow("typed-question") << QString("Who produced this") << false << false;
        QTest::newRow("typed-suggestion") << QString("Suggest a quieter next track") << false << false;
        QTest::newRow("typed-request") << QString("Could you play something quiet?") << false << false;
    }

    void aDirectCueReplacesTheModelsSetButNeverAReadOnlyQuestion() {
        QFETCH(QString, text);
        QFETCH(bool, askAboutTrack);
        QFETCH(bool, readOnly);
        QTemporaryDir dir;
        const auto restore = useCodexFixture(dir);
        // A model that never answers keeps the turn open without any network.
        QVERIFY(write(dir.filePath("codex"), "#!/bin/sh\ncat >/dev/null\nsleep 30\n"));
        QVERIFY(QFile::setPermissions(dir.filePath("codex"), QFileDevice::ReadOwner | QFileDevice::ExeOwner));
        QVERIFY(write(dir.filePath("listener.json"), "{\"version\":1,\"url\":\"http://127.0.0.1:9\"}"));
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("signedIn", true);
        dj.setProperty("track", playing(QVariantMap(song)));
        const auto revision = dj.property("trackRevision").toString();

        dj.setProperty("active", true);
        QVERIFY(askAboutTrack ? dj.ask(text, revision) : dj.send(text));
        QVERIFY(dj.property("busy").toBool());
        emit dj.companion()->steering();
        QCOMPARE(dj.property("busy").toBool(), readOnly);
        QVERIFY(!dj.property("active").toBool());
        dj.cancel();
    }

    void typedPlaybackControlDoesNotFallBackToTheModel() {
        QTemporaryDir dir;
        const auto restore = useCodexFixture(dir);
        QVERIFY(write(dir.filePath("codex"), "#!/bin/sh\ncat >/dev/null\n"));
        QVERIFY(QFile::setPermissions(dir.filePath("codex"), QFileDevice::ReadOwner | QFileDevice::ExeOwner));
        QVERIFY(write(dir.filePath("listener.json"), "{\"version\":1,\"url\":\"http://127.0.0.1:9\"}"));
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("signedIn", true);
        dj.setProperty("track", playing(song));
        // The test has a remembered URL but no connection. Refusal is final.
        QVERIFY(!dj.send("Please pause the music."));
        QVERIFY(!dj.property("busy").toBool());
        QVERIFY(dj.property("conversation").toString().isEmpty());
    }

    void aPendingReadOnlyTurnDoesNotHidePlayOrTakeTheSet() {
        QTemporaryDir dir;
        const auto restore = useCodexFixture(dir);
        QVERIFY(write(dir.filePath("codex"), R"(#!/bin/sh
cat >/dev/null
echo '{"message":"A few suggestions.","keepPlaying":false,"updatedProfile":"Do not save this","moveToRoom":null}' >response.json
)"));
        QVERIFY(QFile::setPermissions(dir.filePath("codex"), QFileDevice::ReadOwner | QFileDevice::ExeOwner));
        QVERIFY(write(dir.filePath("listener.json"),
                      "{\"version\":1,\"url\":\"http://127.0.0.1:9\",\"profile\":\"My taste\"}"));
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("signedIn", true);
        auto item = song;
        item["state"] = "paused";
        dj.setProperty("track", item);
        dj.setProperty("active", true);
        QVERIFY(dj.ask("Suggest alternate versions", dj.property("trackRevision").toString()));
        QVERIFY(dj.property("busy").toBool());
        QCOMPARE(dj.transportAction(), "play");
        QTRY_VERIFY_WITH_TIMEOUT(!dj.property("busy").toBool(), 3000);
        QVERIFY(dj.property("conversation").toString().contains("A few suggestions."));
        QVERIFY(dj.property("active").toBool());
        QCOMPARE(dj.profileText(), "My taste");
    }

    void typedTextAlwaysReachesTheDjWithTheConversation() {
        QTemporaryDir dir;
        const auto restore = useCodexFixture(dir);
        // The first turn asks a clarifying question; every later turn answers plainly.
        QVERIFY(write(dir.filePath("codex"), QStringLiteral(R"(#!/bin/sh
cat >>'%1/inputs'
echo >>'%1/inputs'
if [ -e '%1/asked' ]; then
  echo '{"message":"Queued an hour.","keepPlaying":false,"updatedProfile":null,"moveToRoom":null}' >response.json
else
  : >'%1/asked'
  echo '{"message":"Which Roon profile should I use, Muness or Emily?","keepPlaying":false,"updatedProfile":null,"moveToRoom":null}' >response.json
fi
)").arg(dir.path()).toUtf8()));
        QVERIFY(QFile::setPermissions(dir.filePath("codex"), QFileDevice::ReadOwner | QFileDevice::ExeOwner));
        QVERIFY(write(dir.filePath("listener.json"), "{\"version\":1,\"url\":\"http://127.0.0.1:9\"}"));
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("signedIn", true);
        dj.setProperty("track", playing(song));
        const auto turns = [&] {
            QList<QJsonObject> requests;
            for (const auto &line : read(dir.filePath("inputs")).split('\n'))
                if (!line.trimmed().isEmpty())
                    requests << QJsonDocument::fromJson(line).object();
            return requests;
        };

        QVERIFY(dj.send("Queue up an hour of older Christmas music"));
        QTRY_VERIFY_WITH_TIMEOUT(!dj.property("busy").toBool(), 3000);
        // A question mark is how listeners answer, not a sign they changed the subject.
        QVERIFY(dj.send("huh? Muness, but why does that matter?"));
        QTRY_VERIFY_WITH_TIMEOUT(!dj.property("busy").toBool(), 3000);
        auto requests = turns();
        QCOMPARE(requests.size(), 2);
        QCOMPARE(requests[1].value("mode").toString(), "interactive");
        QCOMPARE(requests[1].value("prompt").toString(), "huh? Muness, but why does that matter?");
        QVERIFY(requests[1].value("context").toObject().value("conversation").toString().contains("Which Roon profile"));
        QVERIFY(!dj.property("conversation").toString().contains("About Night Game"));

        // A typed question about the recording is still the DJ's, so it can act on a follow-up.
        QVERIFY(dj.send("Who wrote this?"));
        QTRY_VERIFY_WITH_TIMEOUT(!dj.property("busy").toBool(), 3000);
        requests = turns();
        QCOMPARE(requests.size(), 3);
        QCOMPARE(requests[2].value("mode").toString(), "interactive");
        QCOMPARE(requests[2].value("prompt").toString(), "Who wrote this?");
    }

    void aRemoteBridgeSuppliesTheRoonProfile_data() {
        QTest::addColumn<QString>("listed");
        QTest::addColumn<QString>("chosen");
        QTest::addColumn<int>("offered");
        const QString one = R"([{"id":"01aa","name":"Muness"}])";
        const QString two = R"([{"id":"01aa","name":"Muness"},{"id":"01bb","name":"Emily"}])";
        QTest::newRow("only profile") << one << "01aa" << 0;
        QTest::newRow("several profiles") << two << "" << 2;
        QTest::newRow("bridge without profiles") << "" << "" << 0;
    }

    void aRemoteBridgeSuppliesTheRoonProfile() {
        QFETCH(QString, listed);
        QTemporaryDir dir;
        const auto restore = useCodexFixture(dir);
        QVERIFY(write(dir.filePath("codex"), QStringLiteral(R"(#!/bin/sh
cat >'%1/input'
echo '{"message":"Queued.","keepPlaying":false,"updatedProfile":null,"moveToRoom":null}' >response.json
)").arg(dir.path()).toUtf8()));
        QVERIFY(QFile::setPermissions(dir.filePath("codex"), QFileDevice::ReadOwner | QFileDevice::ExeOwner));
        QTcpServer bridge;
        QVERIFY(bridge.listen(QHostAddress::LocalHost));
        connect(&bridge, &QTcpServer::newConnection, &bridge, [&] {
            auto *socket = bridge.nextPendingConnection();
            connect(socket, &QTcpSocket::readyRead, socket, [&, socket, wire = QByteArray()]() mutable {
                wire += socket->readAll();
                const auto headers = wire.indexOf("\r\n\r\n");
                if (headers < 0)
                    return;
                QJsonObject response;
                if (wire.startsWith("GET /zones ")) {
                    response.insert("zones", QJsonArray{QJsonObject{{"zone_id", "roon:a"}, {"zone_name", "Office"}}});
                } else {
                    const auto rpc = QJsonDocument::fromJson(wire.mid(headers + 4)).object();
                    if (rpc.isEmpty())
                        return;
                    const auto params = rpc["params"].toObject();
                    QJsonObject content;
                    if (params["name"] == "hifi_profiles") {
                        QCOMPARE(params["arguments"].toObject(), (QJsonObject{{"zone_id", "roon:a"}}));
                        if (listed.isEmpty())
                            content = {{"outcome", "unsupported"}};
                        else
                            content = {{"outcome", "ok"}, {"data", QJsonObject{
                                {"profiles", QJsonDocument::fromJson(listed.toUtf8()).array()}}}};
                    } else {
                        content = {{"data", QJsonObject{{"zone_id", "roon:a"}, {"title", "Night Game"},
                                                        {"artist", "Paul Simon"}, {"state", "playing"}}}};
                    }
                    response = {{"jsonrpc", "2.0"}, {"id", rpc["id"]},
                                {"result", QJsonObject{{"structuredContent", content}}}};
                }
                const auto body = QJsonDocument(response).toJson(QJsonDocument::Compact);
                socket->write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: "
                              + QByteArray::number(body.size()) + "\r\n\r\n" + body);
                socket->disconnectFromHost();
            });
        });
        QVERIFY(write(dir.filePath("listener.json"), QJsonDocument(QJsonObject{
            {"version", 1}, {"zone", "roon:a"},
            {"url", QString("http://127.0.0.1:%1").arg(bridge.serverPort())}}).toJson()));
        Backend dj(dir.path());
        dj.start();
        QTRY_COMPARE_WITH_TIMEOUT(dj.transportAction(), "pause", 3000);
        dj.setProperty("signedIn", true);

        QVERIFY(dj.send("Fill the queue with similar music"));
        QTRY_VERIFY_WITH_TIMEOUT(!dj.property("busy").toBool(), 5000);
        const auto context = QJsonDocument::fromJson(read(dir.filePath("input"))).object()["context"].toObject();
        QCOMPARE(context["current"].toObject()["title"].toString(), "Night Game");
        QTEST(context["roon_profile_id"].toString(), "chosen");
        QTEST(int(context["roon_profiles"].toArray().size()), "offered");
    }

    void pausingOrSkippingKeepsTheModelsSet() {
        QTemporaryDir dir;
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("active", true);
        dj.setProperty("track", playing(QVariantMap(song)));
        // Not a network call: no bridge is connected, so only the app's own state is checked.
        dj.transport("pause");
        QVERIFY(dj.property("active").toBool());
        dj.nextTrack(dj.property("trackRevision").toString());
        QVERIFY(dj.property("active").toBool());
    }

    void aFailedTurnLeavesTheSetRunning() {
        QTemporaryDir dir;
        const auto restore = useCodexFixture(dir);
        QVERIFY(write(dir.filePath("codex"), "#!/bin/sh\ncat >/dev/null\nexit 1\n"));
        QVERIFY(QFile::setPermissions(dir.filePath("codex"), QFileDevice::ReadOwner | QFileDevice::ExeOwner));
        QVERIFY(write(dir.filePath("listener.json"), "{\"version\":1,\"url\":\"http://127.0.0.1:9\"}"));
        Backend dj(dir.path());
        pin(dj);
        dj.setProperty("signedIn", true);
        dj.setProperty("track", playing(song));
        dj.setProperty("active", true);
        QVERIFY(dj.send("More like this"));
        QTRY_VERIFY_WITH_TIMEOUT(!dj.property("busy").toBool(), 3000);
        QVERIFY(dj.property("active").toBool());
    }
};

QTEST_MAIN(BackendTests)
#include "backend_test.moc"
