#include "companion.h"
#include "embedded.h"
#include "music.h"
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QTcpServer>
#include <QTcpSocket>
#include <QTemporaryDir>
#include <QtTest>

class EmbeddedTest : public QObject {
    Q_OBJECT
private slots:
    void connectWithoutBridgeAndForget() {
        QTemporaryDir home;
        QVERIFY(home.isValid());
        qputenv("CONFIG_DIR", home.path().toUtf8());
        qputenv("UHC_CONFIG_DIR", home.path().toUtf8());
        Embedded engine;
        Music music;
        Companion app(&engine, &music, home.path());
        QVariantMap applied;
        bool settled = false;
        connect(&app, &Companion::changed, this, [&] { applied = app.settings(); });
        const auto settleConnection = connect(&app, &Companion::busyChanged, this, [&] {
            if (app.busy() || !app.local())
                return;
            // NetworkPanel reads its applied binding synchronously when busy clears.
            QVERIFY(app.running());
            QVERIFY(applied.value("lmsPasswordSaved").toBool());
            settled = true;
        });
        app.connectLocal({{"lms", true}, {"lmsHost", "127.0.0.1"}, {"lmsPort", "1"},
                          {"lmsPassword", "private-test-value"}});
        app.pin("lms:new-room");
        QVERIFY(app.busy());
        QTRY_VERIFY_WITH_TIMEOUT(settled, 6000);
        disconnect(settleConnection);
        QVERIFY(app.local());
        QVERIFY(!app.settings().contains("lmsPassword"));
        QVERIFY(!QJsonDocument::fromVariant(app.diagnostics()).toJson().contains("private-test-value"));
        QFile settings(home.filePath("players.json"));
        QVERIFY(settings.open(QIODevice::ReadOnly));
        QVERIFY(!(settings.permissions() & (QFileDevice::ReadGroup | QFileDevice::WriteGroup
                                            | QFileDevice::ReadOther | QFileDevice::WriteOther)));
        settings.close();
        bool gotRooms = false;
        engine.call({{"op", "rooms"}}, this, [&](QJsonValue v, QString error) {
            QVERIFY2(error.isEmpty(), qPrintable(error));
            QVERIFY(v.isArray());
            QVERIFY(v.toArray().isEmpty());
            gotRooms = true;
        });
        QTRY_VERIFY(gotRooms);
        bool toolsReady = false;
        engine.call({{"op", "tools"}}, this, [&](QJsonValue v, QString error) {
            QVERIFY2(error.isEmpty(), qPrintable(error));
            for (const QJsonValue &tool : v["tools"].toArray())
                if (tool["name"] == QStringLiteral("hifi_search")) toolsReady = true;
        });
        QTRY_VERIFY(toolsReady);
        app.connectLocal({{"lms", true}, {"lmsHost", "invalid/endpoint"}, {"lmsPort", 1}});
        QTRY_VERIFY_WITH_TIMEOUT(!app.busy(), 6000);
        QVERIFY(app.running());
        QVERIFY(!app.notice().isEmpty());
        QCOMPARE(app.settings().value("lmsHost").toString(), "127.0.0.1");
        QVERIFY(app.settings().value("lmsPasswordSaved").toBool());
        app.connectLocal({{"lms", false}, {"lmsHost", "unfinished/host"},
                          {"hqplayer", true}, {"hqpHost", "127.0.0.1"}, {"hqpPort", 1}});
        QTRY_VERIFY_WITH_TIMEOUT(!app.busy(), 6000);
        QVERIFY(app.running());
        QVERIFY(!app.settings().value("lms").toBool());
        QCOMPARE(app.settings().value("lmsHost").toString(), "127.0.0.1");
        QVERIFY(app.settings().value("lmsPasswordSaved").toBool());
        app.connectLocal({{"lms", true}, {"lmsHost", "127.0.0.1"}, {"lmsPort", 1}});
        QTRY_VERIFY_WITH_TIMEOUT(!app.busy(), 6000);
        QVERIFY(app.settings().value("lms").toBool());
        QVERIFY(app.settings().value("lmsPasswordSaved").toBool());
        app.connectLocal({{"lms", true}, {"lmsHost", "127.0.0.1"}, {"lmsPort", 2}});
        QTRY_VERIFY_WITH_TIMEOUT(!app.busy(), 6000);
        QVERIFY(app.running());
        QCOMPARE(app.settings().value("lmsPort").toInt(), 2);
        QVERIFY(!app.settings().value("lmsPasswordSaved").toBool());
        QVERIFY(settings.open(QIODevice::ReadOnly));
        QVERIFY(!settings.readAll().contains("private-test-value"));
        settings.close();
        bool drained = false;
        engine.tool("hifi_zones", {}, this, [&](QJsonValue result, QString error) {
            QVERIFY(!error.isEmpty());
            QVERIFY(result.isNull());
            drained = true;
        });
        app.disconnectLocal();
        app.pin("lms:previous-bridge-room");
        QVERIFY(app.busy());
        QTRY_VERIFY_WITH_TIMEOUT(!app.running() && !app.local() && !app.busy(), 6000);
        QTRY_VERIFY(drained);
        Companion reopened(&engine, &music, home.path());
        QVERIFY(!reopened.local());
    }

    void invalidEndpointNeverStartsOrLeaksCredentials() {
        QTemporaryDir home;
        Embedded engine;
        Music music;
        Companion app(&engine, &music, home.path());
        app.connectLocal({{"lms", true}, {"lmsHost", "user@remote/invalid"},
                          {"lmsPassword", "secret-test-password"}});
        QTRY_VERIFY(!app.busy());
        QVERIFY(!app.running());
        QVERIFY(!app.notice().isEmpty());
        QVERIFY(!app.notice().contains("secret-test-password"));
        QVERIFY(!app.local());
    }

    void leavingWhileStartingDoesNotReselectLocal() {
        QTemporaryDir home;
        QVERIFY(home.isValid());
        qputenv("CONFIG_DIR", home.path().toUtf8());
        qputenv("UHC_CONFIG_DIR", home.path().toUtf8());
        Embedded engine;
        Music music;
        Companion app(&engine, &music, home.path());
        QSignalSpy mode(&app, &Companion::modeChanged);
        app.connectLocal({{"lms", true}, {"lmsHost", "127.0.0.1"}, {"lmsPort", 1}});
        app.leaveLocal();
        QTRY_VERIFY_WITH_TIMEOUT(!app.busy(), 6000);
        QVERIFY(!app.running());
        QVERIFY(!engine.running());
        QVERIFY(!QFile::exists(home.filePath("players.json")));
        QCOMPARE(mode.size(), 1);
        QCOMPARE(mode[0][0].toBool(), false);
    }

    void bridgeEndWaitsForTheFirstWriteAndDropsTheRest() {
        QTemporaryDir home;
        QVERIFY(home.isValid());
        QTcpServer server;
        QVERIFY(server.listen(QHostAddress::LocalHost));
        int writes = 0;
        std::function<void()> confirmWrite;
        connect(&server, &QTcpServer::newConnection, this, [&] {
            auto *socket = server.nextPendingConnection();
            connect(socket, &QTcpSocket::readyRead, socket,
                    [&, socket, wire = QByteArray(), read = false]() mutable {
                wire += socket->readAll();
                const auto headers = wire.indexOf("\r\n\r\n");
                if (read || headers < 0 || !wire.startsWith("POST "))
                    return;
                const auto rpc = QJsonDocument::fromJson(wire.mid(headers + 4)).object();
                if (rpc.isEmpty())
                    return;
                read = true;
                const auto respond = [socket, id = rpc["id"]](QJsonValue data) {
                    const QJsonObject result{{"id", id}, {"jsonrpc", "2.0"},
                        {"result", QJsonObject{{"structuredContent", QJsonObject{{"data", data}}}}}};
                    const auto body = QJsonDocument(result).toJson(QJsonDocument::Compact);
                    socket->write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n"
                                  "Content-Length: " + QByteArray::number(body.size()) + "\r\n\r\n" + body);
                    socket->disconnectFromHost();
                };
                const auto name = rpc["params"]["name"].toString();
                if (name == "hifi_search")
                    respond(QJsonArray{QJsonObject{{"ref", "first"}, {"title", "First"}},
                                       QJsonObject{{"ref", "second"}, {"title", "Second"}}});
                else if (name == "hifi_play_ref") {
                    if (++writes == 1)
                        confirmWrite = [respond] { respond(QJsonObject{{"status", "confirmed"}}); };
                }
            });
        });

        Embedded engine;
        Music music;
        Companion app(&engine, &music, home.path());
        music.connectBridge(QString("http://127.0.0.1:%1").arg(server.serverPort()), {});
        app.pin("lms:room");
        app.search("First", false);
        QTRY_COMPARE(app.preview().size(), 2);
        const auto old = app.preview();
        app.removePreview(1);
        app.cue("append", old, {});
        QVERIFY(!app.steeringPending());
        QVERIFY(!app.busy());

        app.search("First", false);
        QTRY_COMPARE(app.preview().size(), 2);
        std::function<void(bool)> gate;
        app.setSteeringGate([&](std::function<void(bool)> ready) { gate = std::move(ready); });
        app.cue("append", app.preview(), {});
        QVERIFY(gate);
        QCOMPARE(writes, 0);
        gate(true);
        QTRY_VERIFY(confirmWrite);
        int acks = 0;
        const auto done = [&](QString error) {
            QVERIFY2(error.isEmpty(), qPrintable(error));
            ++acks;
        };
        app.endCue(done);
        app.endCue(done);
        QCOMPARE(acks, 0);
        QVERIFY(app.steeringPending());
        confirmWrite();
        QTRY_COMPARE(acks, 2);
        QVERIFY(!app.steeringPending());
        QTest::qWait(50);
        QCOMPARE(writes, 1);
    }
};

QTEST_MAIN(EmbeddedTest)
#include "embedded_test.moc"
