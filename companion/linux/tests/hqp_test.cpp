#include "companion.h"
#include "hqp.h"
#include "music.h"
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QTemporaryDir>
#include <QtTest>
#include <deque>

namespace {
const QString source = QStringLiteral("lms:living");
const QString player = QStringLiteral("hqplayer:default");

QJsonObject readback(QString choice = QStringLiteral("poly-sinc"), double level = -5,
                     QString title = QStringLiteral("Blue in Green")) {
    return {{"status", QJsonObject{{"connected", true}, {"options", QJsonObject{
        {"filter1x", QJsonObject{{"current", "other"}, {"choices", QJsonArray{choice}}}},
        {"adaptive_volume", false}}}}},
        {"room", QJsonObject{{"id", player}, {"volumeScale", "decibel"}, {"volume", level},
                             {"volumeMin", -50}, {"volumeMax", 0}, {"volumeStep", 2},
                             {"outputID", player}, {"canSeek", true}, {"seekPosition", 12},
                             {"current", QJsonObject{{"title", title}, {"duration", 240}}}}},
        {"muted", false}, {"canNext", true}, {"canPrevious", false}};
}

struct Requests {
    struct Pending {
        QJsonObject request;
        Embedded::Reply reply;
        std::shared_ptr<std::atomic_bool> cancelled;
    };
    std::deque<Pending> queue;

    void send(QJsonObject request, Embedded::Reply reply, std::shared_ptr<std::atomic_bool> cancelled) {
        queue.push_back({std::move(request), std::move(reply), std::move(cancelled)});
    }
    QJsonObject front() const { return queue.empty() ? QJsonObject{} : queue.front().request; }
    void settle(QJsonValue result = {}, QString error = {}) {
        QVERIFY(!queue.empty());
        auto pending = std::move(queue.front());
        queue.pop_front();
        pending.reply(std::move(result), std::move(error));
    }
};
}

class HqpTest : public QObject {
    Q_OBJECT
private slots:
    void cancelledScopeNeverWritesOrHydrates() {
        Requests requests;
        Hqp hqp([&](auto request, auto reply, auto cancelled) {
            requests.send(std::move(request), std::move(reply), std::move(cancelled));
        });
        hqp.select(source, player, player);
        const auto first = hqp.revision();
        QCOMPARE(requests.front().value("op").toString(), "hqpStatus");
        requests.settle(readback());
        QVERIFY(hqp.available());
        const auto proposal = hqp.proposePipeline("filter1x", "poly-sinc", first);
        QVERIFY(!proposal.isEmpty());
        QVERIFY(hqp.applyProposal(proposal));
        QCOMPARE(requests.front().value("op").toString(), "hqpStatus");
        const auto cancelled = requests.queue.front().cancelled;
        hqp.select("lms:office", {}, player);
        QVERIFY(cancelled->load());
        requests.settle(readback());
        QVERIFY(requests.queue.empty());
        QVERIFY(hqp.snapshot().isEmpty());
        QVERIFY(hqp.canPair());
        QVERIFY(!hqp.applyProposal(proposal));
        QVERIFY(!hqp.pair(first));
    }

    void confirmationUsesFreshChoicesAndOpaqueDraft() {
        Requests requests;
        Hqp hqp([&](auto request, auto reply, auto cancelled) {
            requests.send(std::move(request), std::move(reply), std::move(cancelled));
        });
        hqp.select(source, player, player);
        requests.settle(readback());
        auto proposal = hqp.proposePipeline("filter1x", "poly-sinc", hqp.revision());
        QVERIFY(!proposal.isEmpty());
        auto changed = proposal;
        changed["summary"] = "a different setting";
        QVERIFY(!hqp.applyProposal(changed));
        QVERIFY(hqp.applyProposal(proposal));
        requests.settle(readback("new-filter"));
        QVERIFY(requests.queue.empty());
        QVERIFY(!hqp.error().isEmpty());
        QVERIFY(!hqp.applyProposal(proposal));
        proposal = hqp.proposePipeline("adaptive_volume", "true", hqp.revision());
        QVERIFY(hqp.applyProposal(proposal));
        requests.settle(readback("new-filter"));
        QCOMPARE(requests.front().value("op").toString(), "hqpSet");
        QCOMPARE(requests.front().value("room").toString(), source);
        QCOMPARE(requests.front().value("target").toString(), player);
        QCOMPARE(requests.front().value("setting").toString(), "adaptive_volume");
        QCOMPARE(requests.front().value("value").toString(), "true");
        requests.settle();
        requests.settle(readback("new-filter"));
    }

    void restartConfirmationDoesNotUseTheOldProfileList() {
        Requests requests;
        Hqp hqp([&](auto request, auto reply, auto cancelled) {
            requests.send(std::move(request), std::move(reply), std::move(cancelled));
        });
        hqp.setWebLogin(true);
        hqp.select(source, player, player);
        requests.settle(readback());
        QCOMPARE(requests.front().value("op").toString(), "hqpProfiles");
        requests.settle(QJsonArray{"old-profile", "different-profile"});
        const auto proposal = hqp.proposeProfile("old-profile", hqp.revision());
        QVERIFY(proposal.value("restart").toBool());
        QVERIFY(hqp.applyProposal(proposal));
        requests.settle(readback());
        QCOMPARE(requests.front().value("op").toString(), "hqpProfiles");
        requests.settle(QJsonArray{"different-profile"});
        QVERIFY(requests.queue.empty());
        QVERIFY(!hqp.error().isEmpty());
    }

    void playbackGuardSurvivesTheFinalRead() {
        Requests requests;
        Hqp hqp([&](auto request, auto reply, auto cancelled) {
            requests.send(std::move(request), std::move(reply), std::move(cancelled));
        });
        hqp.select(player, player, player);
        requests.settle(readback());
        bool owned = true;
        hqp.setWriteGate([&](const QString &, Hqp::WriteReady ready) {
            ready({}, [&] { return owned; });
        });
        QVERIFY(hqp.control("pause", hqp.revision()));
        QCOMPARE(requests.front().value("op").toString(), "hqpStatus");
        owned = false;
        requests.settle(readback());
        QVERIFY(requests.queue.empty());
        QVERIFY(!hqp.error().isEmpty());
    }

    void modelReviewCannotRetargetOrWrite() {
        Requests requests;
        Hqp hqp([&](auto request, auto reply, auto cancelled) {
            requests.send(std::move(request), std::move(reply), std::move(cancelled));
        });
        hqp.select(source, player, player);
        requests.settle(readback());
        const auto revision = hqp.revision();
        QJsonObject planning;
        hqp.reviewContext(revision, [&](QJsonValue data, QString error) {
            QVERIFY(error.isEmpty());
            planning = data.toObject();
        });
        requests.settle(readback());
        QVERIFY(!planning.isEmpty());
        QVERIFY(!hqp.reviewTool("set_filter1x", {{"choice", "poly-sinc"}, {"room", "lms:other"}}, revision, planning));
        QVERIFY(hqp.reviewTool("set_filter1x", {{"choice", "poly-sinc"}}, revision, planning));
        QVERIFY(!hqp.proposal().isEmpty());
        QVERIFY(requests.queue.empty());
        hqp.dismissProposal();
        QVERIFY(hqp.proposal().isEmpty());
        hqp.refresh();
        requests.settle(readback("different"));
        QVERIFY(!hqp.reviewTool("set_filter1x", {{"choice", "poly-sinc"}}, revision, planning));
    }

    void externalHandoffUsesOnlyAllowlistedSettingsAndCannotReuseAScope() {
        Requests requests;
        Hqp hqp([&](auto request, auto reply, auto cancelled) {
            requests.send(std::move(request), std::move(reply), std::move(cancelled));
        });
        hqp.select(source, player, player);
        auto snapshot = readback();
        auto status = snapshot.value("status").toObject();
        status["host"] = "internal.example";
        snapshot["status"] = status;
        requests.settle(snapshot);
        const auto prompt = hqp.makeAssistantPrompt();
        QVERIFY(prompt.contains("poly-sinc"));
        QVERIFY(!prompt.contains("internal.example"));
        QVERIFY(!prompt.contains("Blue in Green"));
        QVERIFY(!prompt.contains(source));
        QVERIFY(!prompt.contains(player));
        const auto id = hqp.m_handoffID;
        auto makeReply = [&](const QJsonObject &parameters) {
            auto object = parameters;
            object.insert("request", id);
            return QString::fromUtf8(QJsonDocument(object).toJson(QJsonDocument::Compact));
        };
        QVERIFY(!hqp.reviewAssistantReply(makeReply({{"tool", "mute"}, {"room", "lms:elsewhere"}}), hqp.revision()));
        const auto reply = makeReply({{"tool", "set_filter1x"}, {"choice", "poly-sinc"}});
        QVERIFY(hqp.reviewAssistantReply(reply, hqp.revision()));
        QVERIFY(!hqp.proposal().isEmpty());
        QVERIFY(requests.queue.empty());
        hqp.select("lms:office", player, player);
        requests.settle(readback());
        QVERIFY(!hqp.reviewAssistantReply(reply, hqp.revision()));
        QVERIFY(hqp.proposal().isEmpty());
    }

    void handoffSeekStaysWithTheRecordingItSharedAndReviewed() {
        Requests requests;
        Hqp hqp([&](auto request, auto reply, auto cancelled) {
            requests.send(std::move(request), std::move(reply), std::move(cancelled));
        });
        const auto recording = [](const char *key) {
            auto snapshot = readback();
            auto room = snapshot.value("room").toObject();
            auto current = room.value("current").toObject();
            current["artworkKey"] = QString::fromLatin1(key);
            room["current"] = current;
            snapshot["room"] = room;
            return snapshot;
        };
        const auto first = recording("original-track");
        const auto next = recording("different-track");  // Same title, artist and duration.
        hqp.select(source, player, player);
        requests.settle(first);
        const auto makeReply = [&] {
            return QString::fromUtf8(QJsonDocument(QJsonObject{
                {"request", hqp.m_handoffID}, {"tool", "seek"}, {"value", 20}
            }).toJson(QJsonDocument::Compact));
        };

        QVERIFY(!hqp.makeAssistantPrompt().isEmpty());
        auto reply = makeReply();
        hqp.refresh();
        requests.settle(next);
        QVERIFY(!hqp.reviewAssistantReply(reply, hqp.revision()));
        QVERIFY(hqp.proposal().isEmpty());
        QVERIFY(requests.queue.empty());

        QVERIFY(!hqp.makeAssistantPrompt().isEmpty());
        reply = makeReply();
        QVERIFY(hqp.reviewAssistantReply(reply, hqp.revision()));
        auto draft = hqp.proposal();
        QVERIFY(!draft.isEmpty());
        QVERIFY(requests.queue.empty());  // a pasted suggestion is not consent
        QVERIFY(hqp.applyProposal(draft));
        QCOMPARE(requests.front().value("op").toString(), "hqpStatus");
        requests.settle(first);
        QVERIFY(requests.queue.empty());
        QVERIFY(!hqp.error().isEmpty());
        QVERIFY(!hqp.applyProposal(draft));

        QVERIFY(!hqp.makeAssistantPrompt().isEmpty());
        QVERIFY(hqp.reviewAssistantReply(makeReply(), hqp.revision()));
        QVERIFY(hqp.applyProposal(hqp.proposal()));
        requests.settle(first);
        QCOMPARE(requests.front().value("op").toString(), "hqpControl");
        QCOMPARE(requests.front().value("action").toString(), "seek");
        QCOMPARE(requests.front().value("track"), first.value("room").toObject().value("current"));
        requests.settle();
        requests.settle(first);
    }

    void seekNeverFollowsTheNextRecording() {
        Requests requests;
        Hqp hqp([&](auto request, auto reply, auto cancelled) {
            requests.send(std::move(request), std::move(reply), std::move(cancelled));
        });
        hqp.select(source, player, player);
        requests.settle(readback());
        const auto revision = hqp.revision();
        const auto recording = hqp.snapshot().value("recordingRevision").toString();
        QVERIFY(!recording.isEmpty());
        QVERIFY(hqp.seek(14.5, revision, recording));
        requests.settle(readback("poly-sinc", -5, "So What"));
        QVERIFY(requests.queue.empty());
        QVERIFY(!hqp.error().isEmpty());
        QVERIFY(!hqp.seek(14.5, revision, recording));
    }

    void volumeTapsBatchAndRespectNativeHeadroom() {
        Requests requests;
        Hqp hqp([&](auto request, auto reply, auto cancelled) {
            requests.send(std::move(request), std::move(reply), std::move(cancelled));
        });
        hqp.select(source, player, player);
        requests.settle(readback());
        QVERIFY(hqp.adjustVolume(1, hqp.revision()));
        QVERIFY(hqp.adjustVolume(2, hqp.revision()));
        QCOMPARE(hqp.projectedVolume().toDouble(), 0.0);
        QTRY_COMPARE_WITH_TIMEOUT(requests.front().value("op").toString(), "hqpStatus", 1000);
        requests.settle(readback());
        QCOMPARE(requests.front().value("op").toString(), "hqpControl");
        QCOMPARE(requests.front().value("action").toString(), "volume_up");
        QCOMPARE(requests.front().value("value").toDouble(), 5.0);
        QVERIFY(hqp.adjustVolume(-1, hqp.revision()));
        requests.settle();
        requests.settle(readback("poly-sinc", 0));
        QTRY_COMPARE_WITH_TIMEOUT(requests.front().value("op").toString(), "hqpStatus", 1000);
        requests.settle(readback("poly-sinc", 0));
        QCOMPARE(requests.front().value("action").toString(), "volume_down");
        QCOMPARE(requests.front().value("value").toDouble(), 2.0);
    }

    void pairingUsesObservedLinkAndCanUnpairOffline() {
        Requests requests;
        Hqp hqp([&](auto request, auto reply, auto cancelled) {
            requests.send(std::move(request), std::move(reply), std::move(cancelled));
        });
        hqp.select(source, {}, player);
        QVERIFY(hqp.canPair());
        QVERIFY(hqp.pair(hqp.revision()));
        QCOMPARE(requests.front().value("op").toString(), "hqpLink");
        QCOMPARE(requests.front().value("instance").toString(), player);
        QVERIFY(requests.front().value("target").isUndefined());
        requests.settle();
        QVERIFY(!hqp.paired()); // Only the engine's next rooms projection grants control.
        hqp.select(source, player, {});
        QVERIFY(hqp.paired());
        QVERIFY(!hqp.available());
        QVERIFY(hqp.canUnpair());
        QVERIFY(hqp.unpair(hqp.revision()));
        QCOMPARE(requests.front().value("target").toString(), player);
        QVERIFY(requests.front().value("instance").isNull());
    }

    void savedWebPasswordIsNotAnAppliedSetting() {
        QTemporaryDir directory;
        QVERIFY(directory.isValid());
        QFile file(directory.filePath("players.json"));
        QVERIFY(file.open(QIODevice::WriteOnly));
        QVERIFY(file.write(R"({"hqplayer":true,"hqpUsername":"owner","hqpPassword":"secret"})") > 0);
        file.close();
        Embedded engine;
        Music music;
        Companion config(&engine, &music, directory.path());
        const auto settings = config.settings();
        QVERIFY(settings.value("hqpPasswordSaved").toBool());
        QVERIFY(!settings.contains("hqpPassword"));
        QCOMPARE(settings.value("hqpUsername").toString(), "owner");
    }

    void webCredentialsNeverFollowEndpointOrAccountChanges() {
        const QVariantMap saved{{"hqplayer", true}, {"hqpHost", "hq.local"}, {"hqpPort", 4321},
                                {"hqpUsername", "owner"}, {"hqpPassword", "secret"}};
        auto unchanged = saved;
        unchanged.remove("hqpPassword");
        unchanged["hqpWebPort"] = "8088";
        QVERIFY(Companion::prepareHqpConfig(unchanged, saved));
        QCOMPARE(unchanged.value("hqpPassword").toString(), "secret");
        for (const auto &changed : {QVariantMap{{"hqpHost", "elsewhere.local"}}, QVariantMap{{"hqpPort", 5555}},
                                    QVariantMap{{"hqpWebPort", 9999}}, QVariantMap{{"hqpUsername", "other"}},
                                    QVariantMap{{"clearHqpPassword", true}}, QVariantMap{{"hqplayer", false}}}) {
            auto config = saved;
            config.remove("hqpPassword");
            for (auto it = changed.cbegin(); it != changed.cend(); ++it)
                config.insert(it.key(), it.value());
            QVERIFY(Companion::prepareHqpConfig(config, saved));
            QVERIFY(!config.contains("hqpPassword"));
            QVERIFY(!config.contains("clearHqpPassword"));
        }
        auto invalid = saved;
        invalid["hqpWebPort"] = "0";
        QVERIFY(!Companion::prepareHqpConfig(invalid, saved));
        invalid["hqpWebPort"] = 8088.5;
        QVERIFY(!Companion::prepareHqpConfig(invalid, saved));
        auto replacement = saved;
        replacement["hqpHost"] = "elsewhere.local";
        replacement["hqpPassword"] = "new-secret";
        QVERIFY(Companion::prepareHqpConfig(replacement, saved));
        QCOMPARE(replacement.value("hqpPassword").toString(), "new-secret");
    }
};
QTEST_GUILESS_MAIN(HqpTest)
#include "hqp_test.moc"
