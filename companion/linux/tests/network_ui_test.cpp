#include <QJSValue>
#include <QQmlComponent>
#include <QQmlContext>
#include <QQmlEngine>
#include <QQuickItem>
#include <QtTest>
#include <memory>

namespace {
template <typename Predicate>
QQuickItem *findItem(QQuickItem *root, const Predicate &matches) {
    for (auto *child : root->childItems()) {
        if (matches(child))
            return child;
        if (auto *found = findItem(child, matches))
            return found;
    }
    return nullptr;
}

struct Players {
    QQmlEngine engine;
    std::unique_ptr<QObject> backend;
    std::unique_ptr<QObject> panel;
    QObject *companion = nullptr;
    QString error;

    Players() {
        QQmlComponent source(&engine);
        source.setData(R"qml(
            import QtQuick
            QtObject {
                property string url: ""
                property string zoneId: ""
                property var zones: []
                property QtObject hqp: QtObject {
                    property string error: ""
                    property bool canPair: false
                    property bool canUnpair: false
                    property bool paired: false
                }
                property QtObject companion: QtObject {
                    property bool busy: false
                    property bool local: false
                    property bool running: false
                    property string notice: ""
                    property var settings: ({})
                    property var connection: ({})
                    property var devices: ({})
                    property var servers: []
                    property string libraryStatus: "disabled"
                    property var last: ({})
                    property int starts: 0
                    property int finds: 0
                    property int directRequests: 0
                    function useDirectRoon(id, enabled) {
                        last = { directID: id, enabled: enabled }
                        ++directRequests
                        busy = true
                    }
                    function discover() { ++finds; busy = true }
                    function connectLocal(config) { last = config; ++starts; busy = true }
                }
            }
        )qml", QUrl("qrc:/NetworkTest.qml"));
        backend.reset(source.create());
        if (!backend) {
            error = source.errorString();
            return;
        }
        companion = backend->property("companion").value<QObject *>();
        engine.rootContext()->setContextProperty("backend", backend.get());
    }

    void show() {
        if (!companion)
            return;
        QQmlComponent source(&engine);
        source.setData(R"qml(
            import QtQuick
            import "."
            NetworkPanel {
                width: 430; height: 500
                host: Rectangle {
                    color: "black"
                    property color ink: "white"
                    property color quietInk: "lightgray"
                    property color accent: "cyan"
                    property color rule: "gray"
                    property color hoverSurface: "gray"
                    property color surface: "black"
                    property int corner: 6
                }
            }
        )qml", QUrl("qrc:/NetworkHost.qml"));
        panel.reset(source.create());
        error = source.errorString();
    }

    QQuickItem *root() const { return qobject_cast<QQuickItem *>(panel.get()); }

    QQuickItem *control(const QString &label, const char *signal) const {
        return findItem(root(), [&](auto *item) {
            return item->property("text").toString() == label && item->metaObject()->indexOfSignal(signal) >= 0;
        });
    }

    QQuickItem *field(const QString &name) const {
        return findItem(root(), [&](auto *item) { return item->objectName() == name; });
    }

    QVariantMap last() const { return companion->property("last").value<QJSValue>().toVariant().toMap(); }
};
}

class NetworkUiTest : public QObject {
    Q_OBJECT
private slots:
    void enablingRoonRequiresAChoiceWhenMultipleServersAnswer() {
        Players players;
        players.show();
        QVERIFY2(players.panel, qPrintable(players.error));
        QCoreApplication::processEvents();
        QCOMPARE(players.companion->property("finds").toInt(), 0);
        auto *roon = players.control("Roon", "toggled()");
        QVERIFY(roon);
        QVERIFY(roon->setProperty("checked", true));
        QVERIFY(QMetaObject::invokeMethod(roon, "toggled"));
        QTRY_COMPARE_WITH_TIMEOUT(players.companion->property("finds").toInt(), 1, 1000);
        players.companion->setProperty("servers", QVariantList{
            QVariantMap{{"id", "11111111-2222-3333-4444-555555555555"}, {"name", "First"}, {"host", "first"}},
            QVariantMap{{"id", "22222222-3333-4444-5555-666666666666"}, {"name", "Second"}, {"host", "second"}}});
        players.companion->setProperty("busy", false);
        QCoreApplication::processEvents();
        QCOMPARE(players.companion->property("starts").toInt(), 0);
        auto *second = players.control("Second · second", "clicked()");
        QVERIFY(second);
        QVERIFY(QMetaObject::invokeMethod(second, "clicked"));
        QTRY_COMPARE_WITH_TIMEOUT(players.companion->property("starts").toInt(), 1, 1000);
        QCOMPARE(players.last().value("roonServerID").toString(), QStringLiteral("22222222-3333-4444-5555-666666666666"));
    }

    void enablingRoonConnectsToTheOnlyDiscoveredServer() {
        Players players;
        players.show();
        QVERIFY2(players.panel, qPrintable(players.error));
        auto *roon = players.control("Roon", "toggled()");
        QVERIFY(roon);
        QVERIFY(roon->setProperty("checked", true));
        QVERIFY(QMetaObject::invokeMethod(roon, "toggled"));
        QTRY_COMPARE_WITH_TIMEOUT(players.companion->property("finds").toInt(), 1, 1000);
        const auto id = QStringLiteral("11111111-2222-3333-4444-555555555555");
        players.companion->setProperty("servers", QVariantList{
            QVariantMap{{"id", id}, {"name", "Roon server"}, {"host", "192.168.1.20"}}});
        players.companion->setProperty("busy", false);
        QTRY_COMPARE_WITH_TIMEOUT(players.companion->property("starts").toInt(), 1, 1000);
        QCOMPARE(players.last().value("roonServerID").toString(), id);
        QVERIFY(players.last().value("roonHost").toString().isEmpty());
    }

    void directRoonRequiresAnExplicitChoiceForEachPendingApproval() {
        Players players;
        auto *app = players.companion;
        QVERIFY2(app, qPrintable(players.error));
        app->setProperty("settings", QVariantMap{{"roon", true}, {"roonHost", "127.0.0.1"},
                                                 {"roonLibrary", true}, {"lms", true}});
        app->setProperty("local", true);
        app->setProperty("running", true);
        app->setProperty("libraryStatus", "pairing");
        QVariantMap pending{{"state", "authorizing"}, {"server", "Studio"}, {"extension", "HiPhi DJ (Linux)"}};
        app->setProperty("connection", pending);
        players.show();
        QVERIFY2(players.panel, qPrintable(players.error));
        const auto action = [&](const QString &label) {
            auto *button = players.control(label, "clicked()");
            return button && button->isVisible() ? button : nullptr;
        };
        const auto shows = [&](const QString &part) {
            return findItem(players.root(), [&](auto *item) {
                return item->isVisible() && item->property("text").toString().contains(part);
            }) != nullptr;
        };
        const auto use = QStringLiteral("Use direct while waiting for approval");
        const auto stop = QStringLiteral("Stop direct connection");
        QVERIFY(!action(use));
        QVERIFY(action("Request approval again"));
        pending["direct"] = "available";
        pending["directID"] = "expired";
        app->setProperty("connection", pending);
        QCoreApplication::processEvents();
        QVERIFY(action(use));
        QVERIFY(shows("Studio"));
        QVERIFY(shows("We recommend enabling HiPhi DJ (Linux)"));
        QVERIFY(!shows("on this server and enable"));
        QVERIFY(QMetaObject::invokeMethod(action(use), "pressed"));
        pending["directID"] = "first";
        app->setProperty("connection", pending);
        QVERIFY(QMetaObject::invokeMethod(action(use), "clicked"));
        QCOMPARE(app->property("directRequests").toInt(), 0);
        QVERIFY(QMetaObject::invokeMethod(action(use), "clicked"));
        QCOMPARE(players.last().value("directID").toString(), "first");
        QCOMPARE(players.last().value("enabled"), QVariant(true));
        app->setProperty("busy", false);
        QVERIFY(!shows("Connected directly"));
        pending["direct"] = "connecting";
        app->setProperty("connection", pending);
        QVERIFY(action(stop));
        QVERIFY(!action(use));
        pending["direct"] = "ready";
        app->setProperty("connection", pending);
        app->setProperty("libraryStatus", "ready");
        QVERIFY(shows("Connected directly to Studio"));
        QVERIFY(shows("Roon library connected."));
        QVERIFY(!action("Request approval again"));
        QVERIFY(action(stop));
        QVERIFY(QMetaObject::invokeMethod(action(stop), "clicked"));
        QCOMPARE(players.last().value("enabled"), QVariant(false));
        QCOMPARE(players.last().value("directID").toString(), "first");
        app->setProperty("busy", false);
        app->setProperty("connection", QVariantMap{{"state", "connected"}, {"server", "Studio"}});
        QVERIFY(!action(use));
        QVERIFY(!action(stop));
        QVERIFY(!shows("We recommend enabling"));
        pending["direct"] = "available";
        pending["directID"] = "second";
        app->setProperty("connection", pending);
        QCOMPARE(app->property("directRequests").toInt(), 2);
        QVERIFY(action(use));
        QVERIFY(QMetaObject::invokeMethod(action(use), "clicked"));
        QCOMPARE(players.last().value("directID").toString(), "second");
        pending["direct"] = "unavailable";
        app->setProperty("connection", pending);
        app->setProperty("busy", false);
        QVERIFY(shows("Direct connection unavailable"));
        QVERIFY(action(stop));
        QVERIFY(!action("Request approval again"));
        QCOMPARE(app->property("starts").toInt(), 0);
        QCOMPARE(app->property("finds").toInt(), 0);
    }

    void endpointChangeWaitsForReplacementPasswordAndPanelExit() {
        Players players;
        QVERIFY2(players.companion, qPrintable(players.error));
        players.companion->setProperty("settings", QVariantMap{{"lms", true}, {"lmsHost", "old.lan"},
            {"lmsPort", 9000}, {"lmsPasswordSaved", true}, {"openhome", true}});
        players.companion->setProperty("local", true);
        players.companion->setProperty("running", true);
        players.show();
        QVERIFY2(players.panel, qPrintable(players.error));
        auto *port = players.field("lmsPort");
        auto *password = players.field("lmsPassword");
        QVERIFY(password);
        QVERIFY(port);
        QVERIFY(port->setProperty("text", "0"));
        QVERIFY(QMetaObject::invokeMethod(port, "textEdited"));
        QVERIFY(QMetaObject::invokeMethod(port, "editingFinished"));
        QCoreApplication::processEvents();
        QCOMPARE(players.companion->property("starts").toInt(), 0);
        QVERIFY(port->setProperty("text", "9001"));
        QVERIFY(QMetaObject::invokeMethod(port, "textEdited"));
        QCoreApplication::processEvents();
        QCOMPARE(players.companion->property("starts").toInt(), 0);
        QVERIFY(QMetaObject::invokeMethod(port, "editingFinished"));
        QCoreApplication::processEvents();
        QCOMPARE(players.companion->property("starts").toInt(), 0);
        QVERIFY(password->setProperty("text", "replacement"));
        QVERIFY(QMetaObject::invokeMethod(password, "textEdited"));
        QCoreApplication::processEvents();
        QCOMPARE(players.companion->property("starts").toInt(), 0);
        QVERIFY(QMetaObject::invokeMethod(players.panel.get(), "leavePanel"));
        QTRY_COMPARE_WITH_TIMEOUT(players.companion->property("starts").toInt(), 1, 1000);
        const auto last = players.last();
        QCOMPARE(last.value("lmsPort").toInt(), 9001);
        QCOMPARE(last.value("lmsPassword").toString(), QStringLiteral("replacement"));
    }

    void unchangedEndpointRetriesWithoutResendingSecrets() {
        Players players;
        QVERIFY2(players.companion, qPrintable(players.error));
        players.companion->setProperty("settings", QVariantMap{{"lms", true}, {"lmsHost", "saved.lan"},
            {"lmsPort", 9000}, {"lmsPasswordSaved", true}});
        players.companion->setProperty("local", true);
        players.companion->setProperty("running", true);
        players.show();
        QVERIFY2(players.panel, qPrintable(players.error));
        QCoreApplication::processEvents();
        QCOMPARE(players.companion->property("starts").toInt(), 0);
        auto *openhome = players.control("OpenHome", "toggled()");
        QVERIFY(openhome);
        QVERIFY(openhome->setProperty("checked", true));
        QVERIFY(QMetaObject::invokeMethod(openhome, "toggled"));
        QTRY_COMPARE_WITH_TIMEOUT(players.companion->property("starts").toInt(), 1, 1000);
        QVERIFY(players.last().value("openhome").toBool());
        QVERIFY(!players.last().contains("lmsPassword"));

        players.companion->setProperty("notice", "Connection failed");
        players.companion->setProperty("busy", false);
        QCoreApplication::processEvents();
        QCOMPARE(players.companion->property("starts").toInt(), 1);
        auto *retry = players.control("Try again", "clicked()");
        QVERIFY(retry && retry->isVisible());
        QVERIFY(QMetaObject::invokeMethod(retry, "clicked"));
        QTRY_COMPARE_WITH_TIMEOUT(players.companion->property("starts").toInt(), 2, 1000);
        QVERIFY(!players.last().contains("lmsPassword"));
    }
};

QTEST_MAIN(NetworkUiTest)
#include "network_ui_test.moc"
