#include <QQmlComponent>
#include <QQmlContext>
#include <QQmlEngine>
#include <QQuickItem>
#include <QtTest>
#include <memory>

namespace {
QQuickItem *findItem(QQuickItem *root, const QString &name) {
    for (auto *child : root->childItems()) {
        if (child->objectName() == name) return child;
        if (auto *found = findItem(child, name)) return found;
    }
    return nullptr;
}
}

class HqpUiTest : public QObject {
    Q_OBJECT
private slots:
    void manualAndExternalChangesRequireConfirmation();
};

QTEST_MAIN(HqpUiTest)
#include "hqp_ui_test.moc"

// Keep raw QML out of the class parsed by moc.
#ifndef Q_MOC_RUN
void HqpUiTest::manualAndExternalChangesRequireConfirmation() {
        QQmlEngine engine;
        QQmlComponent harness(&engine);
        harness.setData(R"qml(
            import QtQuick
            QtObject {
                property QtObject hqp: QtObject {
                    property string revision: "first-room"
                    property bool paired: true
                    property bool available: true
                    property bool busy: false
                    property string error: ""
                    property string target: "hqplayer:dsp"
                    property string room: "roon:source"
                    property string profileIssue: ""
                    property bool volumeAdjustable: false
                    property var profiles: ["Profile A", "Profile B"]
                    property var snapshot: ({status: {connected: true}, room: {}})
                    property int loads: 0
                    property string lastLoaded: ""
                    property var proposal: ({})
                    function setWatching(on) {}
                    function proposeProfile(profile, scope) { return {summary: profile, revision: scope} }
                    function applyProposal(change) {
                        loads++
                        lastLoaded = change.summary
                        proposal = ({})
                        return true
                    }
                    function copyAssistantPrompt() { return true }
                    function reviewAssistantReply(reply, scope) {
                        if (reply !== "{\"request\":\"test-request\",\"tool\":\"load_profile\",\"choice\":\"Profile B\"}" || scope !== revision)
                            return false
                        proposal = {summary: "Profile B", revision: scope, restart: true}
                        return true
                    }
                    function dismissProposal() { proposal = ({}) }
                }
                property QtObject companion: QtObject { property var settings: ({}) }
                property bool agentAvailable: false
                property bool signedIn: false
            }
        )qml", QUrl("qrc:/HqpTest.qml"));
        std::unique_ptr<QObject> backend(harness.create());
        QVERIFY2(backend, qPrintable(harness.errorString()));
        engine.rootContext()->setContextProperty("backend", backend.get());
        QQmlComponent hostComponent(&engine);
        hostComponent.setData(R"qml(
            import QtQuick
            import "."
            HqpPanel {
                width: 410; height: 500
                host: QtObject {
                    property bool visible: true
                    property color ink: "white"
                    property color quietInk: "lightgray"
                    property color accent: "cyan"
                    property color color: "black"
                    property color rule: "gray"
                    property string roomName: "Listening room"
                }
            }
        )qml", QUrl("qrc:/HqpHost.qml"));
        std::unique_ptr<QObject> object(hostComponent.create());
        QVERIFY2(object, qPrintable(hostComponent.errorString()));
        auto *root = qobject_cast<QQuickItem *>(object.get());
        QVERIFY(root);
        auto *picker = findItem(root, "hqpProfilePicker");
        auto *approve = findItem(root, "hqpConfirmProfile");
        auto *hqp = backend->property("hqp").value<QObject *>();
        QVERIFY(picker && approve && hqp);
        QVERIFY(!approve->isVisible());
        QVERIFY(QMetaObject::invokeMethod(picker, "activated", Q_ARG(int, 1)));
        QVERIFY(approve->isVisible());
        QCOMPARE(hqp->property("loads").toInt(), 0);
        hqp->setProperty("revision", "second-room");
        QVERIFY(!approve->isVisible());
        QCOMPARE(hqp->property("loads").toInt(), 0);
        QVERIFY(QMetaObject::invokeMethod(picker, "activated", Q_ARG(int, 0)));
        QVERIFY(approve->isVisible());
        QVERIFY(QMetaObject::invokeMethod(approve, "clicked"));
        QCOMPARE(hqp->property("loads").toInt(), 1);
        QCOMPARE(hqp->property("lastLoaded").toString(), QString("Profile A"));
        QVERIFY(!approve->isVisible());

        auto *handoff = findItem(root, "hqpExternalAssistant");
        auto *copy = findItem(root, "hqpCopyAssistantPrompt");
        auto *reply = findItem(root, "hqpExternalReply");
        auto *review = findItem(root, "hqpReviewExternalReply");
        auto *reject = findItem(root, "hqpRejectProposal");
        auto *apply = findItem(root, "hqpApproveProposal");
        QVERIFY(handoff && copy && reply && review && reject && apply);
        QVERIFY(handoff->isVisible());
        QVERIFY(QMetaObject::invokeMethod(handoff, "clicked"));
        QVERIFY(!reply->isVisible());
        QVERIFY(QMetaObject::invokeMethod(copy, "clicked"));
        QVERIFY(reply->isVisible());
        QVERIFY(reply->setProperty("text", QStringLiteral("{\"request\":\"test-request\",\"tool\":\"load_profile\",\"choice\":\"Profile B\"}")));
        QVERIFY(QMetaObject::invokeMethod(review, "clicked"));
        QVERIFY(reject->isVisible() && apply->isVisible());
        QCOMPARE(hqp->property("loads").toInt(), 1);
        QVERIFY(QMetaObject::invokeMethod(reject, "clicked"));
        QVERIFY(!apply->isVisible());
        QCOMPARE(hqp->property("loads").toInt(), 1);
}
#endif
