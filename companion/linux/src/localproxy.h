#pragma once

#include "proxy.h"

#include <QLocalServer>
#include <QPointer>

#include <memory>

class QLocalSocket;

// One DJ turn's MCP endpoint inside the app. A Unix socket in the turn's private workspace accepts a
// single connection from the same user, which must present the turn secret before anything else.
// The gate pins the room and mode given here. Revoking, a wrong secret, or the relay disconnecting
// closes it for good; no other process can reconnect to the turn.
class LocalProxy : public QObject {
    Q_OBJECT

public:
    LocalProxy(mcp::Gate::Turn turn, std::unique_ptr<mcp::Upstream> upstream, QObject *parent = nullptr);
    ~LocalProxy() override;

    bool listen(const QString &directory);
    QString path() const { return m_path; }
    QByteArray secret() const { return m_secret; }
    mcp::Gate &gate() { return m_gate; }
    const std::optional<QJsonObject> &hqpProposal() const { return m_gate.hqpProposal(); }
    void revoke();

signals:
    void traced(QString stage, QString detail);

private:
    void accept();
    void read();

    std::unique_ptr<mcp::Upstream> m_upstream;
    mcp::Gate m_gate;  // after the upstream it borrows
    QLocalServer m_server;
    QPointer<QLocalSocket> m_client;
    QString m_path;
    QByteArray m_secret;
    QByteArray m_hello;
    bool m_authenticated = false;
    bool m_closed = false;
};
