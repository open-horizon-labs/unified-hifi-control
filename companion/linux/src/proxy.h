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

enum class Mode { Interactive, Background, Interview, Question, Preview };

std::optional<Mode> parseMode(QStringView text);
QString modeName(Mode mode);
// A provider-prefixed zone id as advertised by UHC, e.g. `roon:1601…`.
bool validZone(const QString &zone);
// Explicit read-only wording. The model may decline to play, but it cannot promote such a request.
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

// What the room was doing: the playing recording and the readable queue page.
struct Snapshot {
    QString state;
    QString current;     // normalized title + artist
    QString title;       // normalized title
    QStringList queue;   // normalized title + artist per item, in order
    QString revision;   // provider's snapshot revision, when available
    QJsonValue queueIdentity;  // provider's active queue handle, when available
    bool truncated = false;
    bool queueKnown = true;
};

QString recordingKey(const QString &title, const QString &artist = {});
// Parse two CallToolResults (`hifi_now_playing`, `hifi_queue` read). Empty when either is unreadable.
std::optional<Snapshot> snapshot(const QJsonObject &nowPlaying, const QJsonObject &queue);
// True when `fresh` is `baseline` after normal playback: items consumed from the head and the current
// recording taken from the consumed items (or still the same with nothing consumed). Nothing added,
// removed or reordered, except unseen items revealed past a truncated page.
bool follows(const Snapshot &baseline, const Snapshot &fresh);

// The MCP server: JSON-RPC framing, room/mode policy and the autonomous write guard. Transports feed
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
        // The room as the previous DJ turn verifiably left it. Background writes require it.
        std::optional<Snapshot> lease;
        QString trigger;  // recordingKey of the track that raised the background event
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
    int writes() const { return m_writes; }
    // No playback change is in flight. A revoked gate still counts replies to changes it already
    // sent, so a cancelled turn's last change can be awaited before anything else acts.
    bool idle() const { return m_outstanding == 0; }
    bool foreign() const { return m_foreign; }
    const std::optional<QJsonObject> &hqpProposal() const { return m_hqpProposal; }

    // After a successful turn: a fresh read-back of the room, leased to the next turn only when it
    // follows what this turn verifiably left (the read-back after its last write, or the prior lease).
    void settle(std::function<void(std::optional<Snapshot> lease, bool foreign)> done);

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
    enum class Effect { Read, LibraryWrite, PlaybackWrite };
    void forward(const QJsonValue &id, const QString &name, const QJsonObject &arguments,
                 const QString &action, Effect effect);
    void guardedWrite(const QJsonValue &id, const QString &name, const QJsonObject &arguments,
                      const QString &action);
    void capture(std::function<void(std::optional<Snapshot>)> done);
    Reply counted(Reply reply);
    void askList(Reply reply);
    void ask(const QString &name, const QJsonObject &arguments, Reply reply, bool write = false);
    void refuse(const QJsonValue &id, const QString &stage, const QString &message);
    void hold(const QJsonValue &id);
    bool current(quint64 generation) const { return generation == m_generation && !m_revoked; }
    void send(const QJsonValue &id, const QString &key, const QJsonObject &value);
    void result(const QJsonValue &id, const QJsonObject &value);
    void error(const QJsonValue &id, int code, const QString &message);
    void trace(const QString &stage, const QString &detail);

    const Turn m_turn;
    Upstream *const m_upstream;
    std::optional<Snapshot> m_baseline;  // the lease or turn-start read, then each own read-back
    std::optional<QJsonObject> m_hqpProposal;
    QByteArray m_input;
    QJsonValue m_pendingId;
    quint64 m_generation = 0;
    quint64 m_request = 0;
    int m_writes = 0;
    int m_outstanding = 0;
    bool m_discardLine = false;
    bool m_pending = false;
    bool m_writing = false;
    bool m_revoked = false;
    bool m_foreign = false;  // another controller changed the room: no lease, no autonomous writes
    bool m_halted = false;   // a write was refused or uncertain; never retry it
    bool m_verifiedWrite = false;
    bool m_primed = false;
};

}  // namespace mcp
