#pragma once

#include "proxy.h"

#include <QByteArray>
#include <QObject>
#include <QPointer>
#include <QStringList>

#include <memory>
#include <optional>

class Embedded;
class Hqp;
class LocalProxy;

class Agent : public QObject {
    Q_OBJECT

public:
    explicit Agent(QObject *parent = nullptr);
    ~Agent() override;

    // The in-process engine used when run() receives `embedded:/mcp` and an empty token.
    void setEmbedded(Embedded *engine);
    void setHqp(Hqp *hqp);
    // A separate, local-only turn; only the explicit proposal entry point grants drafting.
    void askHqp(QString prompt, bool allowProposal);

    Q_INVOKABLE void login();
    Q_INVOKABLE void checkLogin();
    Q_INVOKABLE void logout();
    Q_INVOKABLE void cancel();
    Q_INVOKABLE void run(QString mcpUrl, QString token, QString zoneId, QString profile,
                         QString context, QString prompt);
    // Forget what the last DJ turn verifiably left in the room. Background turns cannot add music
    // until an interactive turn changes playback again.
    Q_INVOKABLE void releaseLease();
    // A cancelled or ended turn still has a playback change in flight. True from the moment
    // cancel() returns; `drained()` follows exactly once when the last such change answers.
    // New DJ turns are refused meanwhile; direct steering should wait for it too.
    bool draining() const { return m_draining > 0; }

signals:
    void authenticated(bool signedIn);
    void response(QString message, QString updatedProfile, bool keepPlaying, QString moveToRoom);
    void failed(QString message);
    void notice(QString message);
    // One DJ tool call, guard verdict or mode decision. Never carries credentials, refs or URLs.
    void traced(QString stage, QString detail);
    void drained();
    void hqpResponse(QString message);
    void hqpFailed(QString message);

private:
    enum class Operation { Login, Status, Logout, Run, Hqp };
    struct Job;
    struct Lease {
        QString origin;
        QString zone;
        mcp::Snapshot room;
    };

    void start(Operation operation, QStringList args);
    std::unique_ptr<Job> prepare(Operation operation, QString profile = {});
    void launch(std::unique_ptr<Job> job, QStringList args, QByteArray input = {}, QString secret = {});
    void finish(Job *job, bool succeeded);
    void finishHqp(Job *job, bool succeeded);
    void revokeHqpIfStale();
    QString mountTools(Job *job, mcp::Gate::Turn turn, std::unique_ptr<mcp::Upstream> upstream);
    void launchDj(std::unique_ptr<Job> job, QString instructions, QString servers, const QJsonObject &request);
    void conclude(Job *job, QString message, QString profile, bool keepPlaying, QString room);
    void retire(Job *job);
    void detain(LocalProxy *proxy);

    Job *m_job = nullptr;
    QPointer<Embedded> m_embedded;
    QPointer<Hqp> m_hqp;
    QString m_hqpPending;
    quint64 m_hqpRequest = 0;
    std::optional<Lease> m_lease;
    int m_draining = 0;
};
