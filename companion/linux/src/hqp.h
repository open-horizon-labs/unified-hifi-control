#pragma once

#include "embedded.h"
#include <QStringList>
#include <QTimer>
#include <QVariant>
#include <optional>
#include <utility>

// A separate, explicit control path. The selected room's regular transport and
// amplifier controls never use this object, even when there is a DSP link.
class Hqp final : public QObject {
    Q_OBJECT
    Q_PROPERTY(QString room READ room NOTIFY changed)
    Q_PROPERTY(QString target READ target NOTIFY changed)
    Q_PROPERTY(QString instance READ instance NOTIFY changed)
    Q_PROPERTY(QString revision READ revision NOTIFY changed)
    Q_PROPERTY(bool canPair READ canPair NOTIFY changed)
    Q_PROPERTY(bool canUnpair READ canUnpair NOTIFY changed)
    Q_PROPERTY(bool paired READ paired NOTIFY changed)
    Q_PROPERTY(bool available READ available NOTIFY changed)
    Q_PROPERTY(bool busy READ busy NOTIFY changed)
    Q_PROPERTY(QString error READ error NOTIFY changed)
    Q_PROPERTY(QVariantMap snapshot READ snapshot NOTIFY changed)
    Q_PROPERTY(QStringList profiles READ profiles NOTIFY changed)
    Q_PROPERTY(QString profileIssue READ profileIssue NOTIFY changed)
    Q_PROPERTY(bool volumeAdjustable READ volumeAdjustable NOTIFY changed)
    Q_PROPERTY(QVariant projectedVolume READ projectedVolume NOTIFY changed)
    Q_PROPERTY(bool assistantBusy READ assistantBusy NOTIFY changed)
    Q_PROPERTY(QString answer READ answer NOTIFY changed)
    Q_PROPERTY(QVariantMap proposal READ proposal NOTIFY changed)

public:
    explicit Hqp(Embedded *engine, QObject *parent = nullptr);
    ~Hqp() override;
    void select(QString room, QString target, QString instance);
    void setWebLogin(bool configured);
    void sample(const QJsonObject &direct);

    QString room() const { return m_room; }
    QString target() const { return m_target; }
    QString instance() const { return m_instance; }
    QString revision() const { return m_revision; }
    bool canPair() const;
    bool canUnpair() const;
    bool paired() const { return !m_target.isEmpty(); }
    bool available() const;
    bool busy() const { return m_busy; }
    QString error() const { return m_error.isEmpty() ? m_sampleError : m_error; }
    QVariantMap snapshot() const { return m_snapshot.toVariantMap(); }
    QStringList profiles() const { return m_profiles; }
    QString profileIssue() const { return m_profileIssue; }
    bool volumeAdjustable() const;
    QVariant projectedVolume() const;
    bool assistantBusy() const { return m_assistantBusy; }
    QString answer() const { return m_answer; }
    QVariantMap proposal() const;

    Q_INVOKABLE void setWatching(bool watching);
    Q_INVOKABLE void refresh();
    Q_INVOKABLE bool pair(const QString &revision);
    Q_INVOKABLE bool unpair(const QString &revision);
    Q_INVOKABLE bool control(const QString &action, const QString &revision);
    Q_INVOKABLE bool controlValue(const QString &action, double value, const QString &revision);
    Q_INVOKABLE bool seek(double seconds, const QString &revision, const QString &recordingRevision);
    Q_INVOKABLE bool adjustVolume(int steps, const QString &revision);
    Q_INVOKABLE QVariantMap proposePipeline(const QString &setting, const QString &value, const QString &revision);
    Q_INVOKABLE QVariantMap proposeProfile(const QString &profile, const QString &revision);
    Q_INVOKABLE bool applyProposal(const QVariantMap &proposal);
    Q_INVOKABLE void dismissProposal();
    Q_INVOKABLE bool ask(QString prompt, bool allowProposal);
    Q_INVOKABLE bool copyAssistantPrompt();
    Q_INVOKABLE bool reviewAssistantReply(const QString &reply, const QString &revision);

    // The model only sees a projection of a read and can stage one typed draft.
    // Only a separate, explicit UI confirmation can apply it.
    void reviewContext(const QString &revision, Embedded::Reply done);
    bool reviewTool(const QString &tool, const QJsonObject &args, const QString &revision,
                    const QJsonObject &context);
    using Assistant = std::function<bool(QString, bool)>;
    void setAssistant(Assistant assistant) { m_assistant = std::move(assistant); }
    void finishAssistant(QString message, bool failed);
    using WritePermit = std::function<bool()>;
    using WriteReady = std::function<void(QString, WritePermit)>;
    using WriteGate = std::function<void(const QString &, WriteReady)>;
    void setWriteGate(WriteGate gate) { m_writeGate = std::move(gate); }

signals:
    void changed();
    void roomsNeedRefresh();

private:
    friend class HqpTest;
    using Cancellation = std::shared_ptr<std::atomic_bool>;
    using Call = std::function<void(QJsonObject, Embedded::Reply, Cancellation)>;
    explicit Hqp(Call call, QObject *parent = nullptr);
    using Settled = std::function<void(QString)>;
    struct Change {
        QJsonObject command;
        QJsonObject output;
        QString recording, summary;
        bool restarts() const { return command.value("op") == QStringLiteral("hqpLoad"); }
    };
    struct Draft {
        Change change;
        QVariantMap view;
        bool assistant;
    };

    bool liveTarget() const;
    bool scopeCurrent(const QString &revision) const;
    void call(QJsonObject request, Embedded::Reply done);
    void read(const QString &ticket, bool includeProfiles, Settled done);
    void quietRead();
    bool publishSnapshot(QJsonObject data);
    void clearSnapshot();
    bool begin(const QString &ticket);
    void finish(const QString &ticket, QString error = {});
    void fail(QString error);
    void clearVolume();
    static std::optional<Change> validate(QJsonObject command, const QJsonObject &snapshot,
                                          const QStringList &profiles);
    QVariantMap prepare(QJsonObject command, const QString &ticket);
    QVariantMap stage(Change change, bool assistant);
    bool link(bool connect, const QString &ticket);
    bool runControl(QJsonObject command, const QString &ticket);
    bool run(Change change, const QString &ticket);
    void send(Change change, const QString &ticket, bool batch = false);
    void flushVolume();
    void scheduleVolume();
    QString makeAssistantPrompt();

    Call m_call;
    Cancellation m_cancelled;
    QString m_room, m_target, m_instance, m_revision, m_error, m_profileIssue, m_recordingRevision;
    QString m_answer, m_handoffID, m_sampleError;
    QJsonObject m_snapshot, m_recording, m_volumeOutput, m_handoffContext;
    QStringList m_profiles;
    QTimer m_volumeDelay;
    double m_volumeSteps = 0, m_inFlightDelta = 0;
    quint64 m_statusSerial = 0;
    bool m_quiet = false, m_busy = false, m_watching = false, m_webLogin = false;
    bool m_volumeBatch = false, m_assistantBusy = false;
    std::optional<Draft> m_draft;
    Assistant m_assistant;
    WriteGate m_writeGate;
};
