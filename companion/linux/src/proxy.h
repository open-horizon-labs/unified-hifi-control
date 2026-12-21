#pragma once

#include <QByteArray>
#include <QJsonArray>
#include <QJsonObject>
#include <QObject>
#include <QString>
#include <QStringList>
#include <QUrl>

#include <functional>
#include <memory>
#include <optional>

// `hiphidj --mcp-proxy <URL ending in /mcp> <zone> <mode>` serves the gate below on stdio against a
// UHC bridge. `hiphidj --mcp-proxy --local <socket>` is the relay Codex launches for app turns: the
// gate then runs inside the app, which pins the room and mode (see localproxy.h).
int runProxy(int argc, char **argv);

namespace mcp {

enum class Mode { Interactive, Background, Interview, Question };

std::optional<Mode> parseMode(QStringView text);
QString modeName(Mode mode);
// A provider-prefixed zone id as advertised by UHC, e.g. `roon:1601…`.
bool validZone(const QString &zone);
// Explicit read-only wording. Such a request never drafts an HQPlayer change.
bool readOnlyRequest(const QString &prompt);
// Explicit HQPlayer addressing, independent of any permission to propose a change.
bool addressesHqp(const QString &prompt);
// The explicitly shared HQPlayer prompt uses the same allowlist as the local assistant.
QJsonObject hqpHandoffContext(const QJsonObject &snapshot, const QJsonArray &profiles);

// The result is a JSON-RPC result object (`{tools}` for list, a CallToolResult for call). A non-empty
// error is a transport failure. Callbacks are dropped when `context` is destroyed.
using Reply = std::function<void(QJsonObject result, QString error)>;

class Upstream {
public:
    virtual ~Upstream() = default;
    virtual void list(QObject *context, Reply reply) = 0;
    virtual void call(const QString &name, const QJsonObject &arguments, QObject *context, Reply reply) = 0;
};

std::unique_ptr<Upstream> httpUpstream(QUrl endpoint, QByteArray session);

// The MCP server: JSON-RPC framing and room/mode policy. Transports feed
// raw bytes, write each `output` frame and call `resume()` once it has been written.
class Gate : public QObject {
    Q_OBJECT

public:
    struct Hqp {
        QString target;
        QJsonObject context;  // Trusted native readback. Never forward this object to the relay.
        bool allowProposal = false;
    };

    struct Turn {
        QString zone;
        Mode mode = Mode::Interactive;
        std::optional<Hqp> hqp = std::nullopt;  // Replaces all music tools, not an extra capability.
    };

    Gate(Turn turn, Upstream &upstream, QObject *parent = nullptr);
    // The HQPlayer specialization serves only captured data and needs no upstream.
    Gate(Turn turn, Upstream *upstream, QObject *parent = nullptr);

    void feed(QByteArrayView data);
    void resume();
    void revoke();
    bool revoked() const { return m_revoked; }
    bool accepting() const { return !m_pending && !m_writing && !m_revoked; }
    // No playback change is in flight. A revoked gate still counts replies to changes it already
    // sent, so a cancelled turn's last change can be awaited before anything else acts.
    bool idle() const { return m_outstanding == 0; }
    const std::optional<QJsonObject> &hqpProposal() const { return m_hqpProposal; }

signals:
    void output(QByteArray frame);
    void wantInput();
    void traced(QString stage, QString detail);
    void revokedChanged();
    void drained();  // the last in-flight change answered

private:
    void pump();
    void dispatch(const QJsonObject &request);
    void listTools(const QJsonValue &id);
    void callTool(const QJsonValue &id, const QJsonObject &params);
    void listHqpTools(const QJsonValue &id);
    void callHqpTool(const QJsonValue &id, const QJsonObject &params);
    bool validHqpScope() const;
    void forward(const QJsonValue &id, const QString &name, const QJsonObject &arguments,
                 const QString &action, bool write);
    Reply counted(Reply reply);
    void askList(Reply reply);
    void ask(const QString &name, const QJsonObject &arguments, Reply reply, bool write = false);
    void hold(const QJsonValue &id);
    bool current(quint64 generation) const { return generation == m_generation && !m_revoked; }
    void send(const QJsonValue &id, const QString &key, const QJsonObject &value);
    void result(const QJsonValue &id, const QJsonObject &value);
    void error(const QJsonValue &id, int code, const QString &message);
    void trace(const QString &stage, const QString &detail);

    const Turn m_turn;
    Upstream *const m_upstream;
    std::optional<QJsonObject> m_hqpProposal;
    QByteArray m_input;
    QJsonValue m_pendingId;
    quint64 m_generation = 0;
    quint64 m_request = 0;
    int m_outstanding = 0;
    bool m_discardLine = false;
    bool m_pending = false;
    bool m_writing = false;
    bool m_revoked = false;
};

}  // namespace mcp
