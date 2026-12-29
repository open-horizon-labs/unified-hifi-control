#include "proxy.h"
#include "session.h"

#include <QByteArrayView>
#include <QCoreApplication>
#include <QHash>
#include <QJsonArray>
#include <QJsonDocument>
#include <QNetworkAccessManager>
#include <QNetworkReply>
#include <QNetworkRequest>
#include <QRegularExpression>
#include <QSocketNotifier>
#include <QTimer>

#include <algorithm>
#include <cerrno>
#include <cmath>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <limits>
#include <poll.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
#include <utility>

namespace {
constexpr auto protocol = "2026-07-28";
constexpr int httpTimeoutMs = 25000;     // UHC can spend 20 seconds confirming a write.
constexpr int requestTimeoutMs = 30000;  // Any transport. After this the turn loses its tools.
constexpr qsizetype maxLineBytes = 256 * 1024;
constexpr qint64 maxReplyBytes = 4 * 1024 * 1024;
constexpr auto secretVariable = "HIPHIDJ_UHC_MCP_TOKEN";

using mcp::Mode;

struct ToolPolicy {
    QStringList reads = {};  // An empty string denotes a tool without an action.
    QStringList writes = {};  // Allowed in interactive and background turns.
    QString defaultAction = {};
};

const QHash<QString, ToolPolicy> &toolPolicies()
{
    // The bridge advertises availability, not authority. Keep new tools and actions closed by default.
    static const QHash<QString, ToolPolicy> policies{
        {"hifi_capabilities", {{""}}},
        {"hifi_now_playing", {{""}}},
        {"hifi_listening_history", {{""}}},
        {"hifi_music_details", {{""}}},
        {"hifi_zone_metadata", {{"read"}}},
        {"hifi_search", {{""}}},
        {"hifi_profiles", {{""}}},
        {"hifi_queue", {{"read"}, {"jump", "reorder", "remove", "clear"}, "read"}},
        {"hifi_control", {{"status", "sleep_timer", "crossfade"},
                          {"play", "pause", "stop", "playpause", "play_pause", "previous", "prev", "next",
                           "seek", "repeat_off", "repeat_context", "repeat_track", "shuffle_on", "shuffle_off",
                           "set_repeat", "set_shuffle", "set_auto_radio", "set_sleep_timer", "set_crossfade"}}},
        {"hifi_play", {{}, {"play", "radio", "queue"}, "play"}},
        {"hifi_play_ref", {{}, {"play", "next", "shuffle", "radio", "queue"}, "play"}},
        {"hifi_collections", {{"browse", "playlists", "favorites", "streaming_services", "streaming_browse",
                               "streaming_album", "streaming_playlist", "streaming_artist_albums",
                               "streaming_search_artist_albums"}}},
        {"hifi_album", {{"details", "versions", "credits", "tracks", "track_times", "description", "review", "find"}}},
        {"hifi_artist", {{"details", "appearances"}}},
        {"hifi_library", {{"albums", "tracks", "tags", "genres", "status"}, {"add"}}},
        {"hifi_favorites", {{"albums", "status"}, {"add", "remove"}}},
        {"hifi_listen_later", {{"list", "status"}, {"add", "played", "remove"}}},
        {"hifi_playlist", {{"list", "get", "items", "artists", "genres", "folders",
                            "preview_smart", "preview_smart_update"},
                           {"create", "rename", "delete", "append_tracks", "append_albums", "move_items",
                            "remove_items", "create_smart", "import_smart", "update_smart"}}},
    };
    return policies;
}

bool canWrite(Mode mode)
{
    return mode == Mode::Interactive || mode == Mode::Background;
}

bool selectsOnlyZone(const QJsonValue &value, const QString &zone)
{
    if (value.isArray()) {
        for (const auto &item : value.toArray())
            if (!selectsOnlyZone(item, zone))
                return false;
    } else if (value.isObject()) {
        const auto object = value.toObject();
        for (auto it = object.constBegin(); it != object.constEnd(); ++it) {
            const auto key = it.key();
            if (key == QStringLiteral("zone_id") || key.endsWith(QStringLiteral("_zone_id"))) {
                if (it.value().toString() != zone)
                    return false;
            } else if (key == QStringLiteral("zone_ids") || key.endsWith(QStringLiteral("_zone_ids"))) {
                if (!it.value().isArray())
                    return false;
                for (const auto &item : it.value().toArray())
                    if (item.toString() != zone)
                        return false;
            } else if (!selectsOnlyZone(it.value(), zone)) {
                return false;
            }
        }
    }
    return true;
}

QJsonObject bridgeMessage(const QByteArray &body, bool eventStream, qint64 id)
{
    const auto match = [id](const QByteArray &json) {
        const auto message = QJsonDocument::fromJson(json).object();
        if (message.value("jsonrpc").toString() == QStringLiteral("2.0") &&
            message.value("id").toInteger(-1) == id &&
            (message.value("result").isObject() != message.value("error").isObject()))
            return message;
        return QJsonObject{};
    };
    if (!eventStream)
        return match(body);

    QByteArray data;
    qsizetype start = 0;
    while (true) {
        const auto end = body.indexOf('\n', start);
        if (end < 0)
            return {};
        auto line = QByteArrayView(body.constData() + start, end - start);
        start = end + 1;
        if (line.endsWith('\r'))
            line.chop(1);
        if (line.empty() && !data.isEmpty()) {
            const auto message = match(data);
            if (!message.isEmpty())
                return message;
            data.clear();
        } else if (line.startsWith("data:")) {
            auto field = line.sliced(5);
            if (field.startsWith(' '))
                field = field.sliced(1);
            data.append(field.data(), field.size());
            data += '\n';
        }
    }
}

class HttpUpstream final : public mcp::Upstream {
public:
    HttpUpstream(QUrl endpoint, QByteArray session)
        : m_endpoint(std::move(endpoint)), m_session(std::move(session)) {}

    void list(QObject *context, mcp::Reply reply) override
    {
        post("tools/list", {}, context, std::move(reply));
    }

    void call(const QString &name, const QJsonObject &arguments, QObject *context, mcp::Reply reply) override
    {
        post("tools/call", {{"name", name}, {"arguments", arguments}}, context, std::move(reply));
    }

private:
    struct Flags {
        bool tooLarge = false;
        bool timedOut = false;
    };

    void post(const QByteArray &method, QJsonObject params, QObject *context, mcp::Reply done)
    {
        QNetworkRequest request(m_endpoint);
        request.setAttribute(QNetworkRequest::RedirectPolicyAttribute, QNetworkRequest::ManualRedirectPolicy);
        applySession(request, m_session);
        request.setHeader(QNetworkRequest::ContentTypeHeader, QStringLiteral("application/json"));
        request.setRawHeader("Accept", "application/json, text/event-stream");
        request.setRawHeader("MCP-Protocol-Version", protocol);
        request.setRawHeader("Mcp-Method", method);
        if (method != "tools/list")
            request.setRawHeader("Mcp-Name", params.value("name").toString().toUtf8());

        params.insert("_meta", QJsonObject{
            {"io.modelcontextprotocol/protocolVersion", protocol},
            {"io.modelcontextprotocol/clientCapabilities", QJsonObject{}},
            {"io.modelcontextprotocol/clientInfo", QJsonObject{{"name", "hiphidj"}, {"version", "1"}}},
        });
        const auto rpcId = ++m_nextId;
        const QJsonObject message{{"jsonrpc", "2.0"}, {"id", rpcId},
                                  {"method", QString::fromLatin1(method)}, {"params", params}};
        auto *reply = m_network.post(request, QJsonDocument(message).toJson(QJsonDocument::Compact));
        auto flags = std::make_shared<Flags>();
        reply->setReadBufferSize(maxReplyBytes + 1);
        QObject::connect(reply, &QIODevice::readyRead, reply, [reply, flags] {
            if (reply->bytesAvailable() > maxReplyBytes) {
                flags->tooLarge = true;
                reply->abort();
            }
        });
        QTimer::singleShot(httpTimeoutMs, reply, [reply, flags] {
            if (reply->isRunning()) {
                flags->timedOut = true;
                reply->abort();
            }
        });
        QObject::connect(reply, &QNetworkReply::finished, reply, &QObject::deleteLater);
        QObject::connect(reply, &QNetworkReply::finished, context, [reply, flags, rpcId, done = std::move(done)] {
            if (flags->tooLarge || reply->bytesAvailable() > maxReplyBytes)
                return done({}, QStringLiteral("UHC MCP response is too large."));
            if (flags->timedOut)
                return done({}, QStringLiteral("UHC MCP request timed out."));
            const auto status = reply->attribute(QNetworkRequest::HttpStatusCodeAttribute).toInt();
            if (status && (status < 200 || status >= 300))
                return done({}, QStringLiteral("UHC MCP returned HTTP %1.").arg(status));
            if (reply->error() != QNetworkReply::NoError)
                return done({}, QStringLiteral("UHC MCP request failed."));
            const auto type = reply->rawHeader("Content-Type");
            const auto separator = type.indexOf(';');
            const auto media = (separator < 0 ? type : type.first(separator)).trimmed().toLower();
            const auto rpc = bridgeMessage(reply->readAll(), media == "text/event-stream", rpcId);
            if (rpc.isEmpty())
                return done({}, QStringLiteral("Invalid response from UHC MCP."));
            // Do not print upstream HTTP diagnostics, URLs, or echoed request metadata.
            if (rpc.value("error").isObject())
                return done({}, QStringLiteral("UHC MCP rejected the request."));
            done(rpc.value("result").toObject(), {});
        });
    }

    const QUrl m_endpoint;
    const QByteArray m_session;
    QNetworkAccessManager m_network;
    qint64 m_nextId = 0;
};

QString normalized(const QString &text)
{
    QString out;
    out.reserve(text.size());
    for (const auto c : text.toLower())
        out += c.isLetterOrNumber() ? c : QChar(u' ');
    return out.simplified();
}

QJsonObject listing(QJsonArray tools = {})
{
    return {{"tools", std::move(tools)}, {"resultType", "complete"}, {"cacheScope", "private"}, {"ttlMs", 0}};
}

const QStringList &hqpSettings()
{
    static const QStringList names{"mode", "samplerate", "filter1x", "filterNx", "shaper", "junk_filter",
                                   "matrix_profile", "convolution", "adaptive_volume", "repeat", "random"};
    return names;
}

QJsonArray strings(const QJsonArray &values)
{
    QJsonArray out;
    for (const auto &value : values)
        if (value.isString())
            out.append(value);
    return out;
}

QJsonObject hqpSelection(const QJsonObject &options, const QString &name)
{
    if (!hqpSettings().contains(name))
        return {};
    const auto selection = options.value(name);
    if (selection.isObject()) {
        const auto fields = selection.toObject();
        if (fields.value("current").isString() && fields.value("choices").isArray())
            return {{"current", fields.value("current")}, {"choices", fields.value("choices")}};
    } else if (selection.isBool() &&
               (name == u"convolution" || name == u"adaptive_volume" || name == u"random")) {
        return {{"current", selection.toBool() ? "true" : "false"}, {"choices", QJsonArray{"false", "true"}}};
    } else if (selection.isString() && name == u"repeat") {
        return {{"current", selection}, {"choices", QJsonArray{"off", "one", "all"}}};
    }
    return {};
}

double hqpNumber(const QJsonObject &object, const char *key)
{
    return object.value(QLatin1StringView(key)).toDouble(std::numeric_limits<double>::quiet_NaN());
}

// The only data sent to Luna. Track metadata, device IDs, host and provider
// diagnostics are deliberately not copied even when the runtime adds new fields.
QJsonObject hqpReadback(const QJsonObject &snapshot)
{
    const auto status = snapshot.value("status").toObject();
    const auto room = snapshot.value("room").toObject();
    const auto rawPipeline = status.value("pipeline").toObject();
    const auto options = status.value("options").toObject();
    QJsonObject readback{{"connected", status.value("connected").toBool()}, {"playing", room.value("playing").toBool()}};
    if (status.value("active_profile").isString())
        readback.insert("activeProfile", status.value("active_profile"));
    QJsonObject pipeline;
    for (const auto *key : {"state", "mode", "filter", "shaper"}) {
        const auto name = QLatin1StringView(key);
        if (rawPipeline.value(name).isString())
            pipeline.insert(name, rawPipeline.value(name));
    }
    if (rawPipeline.value("rate").isDouble())
        pipeline.insert("rate", rawPipeline.value("rate"));
    if (!pipeline.isEmpty())
        readback.insert("runningPipeline", pipeline);
    QJsonObject configured;
    for (const auto &name : hqpSettings()) {
        const auto field = options.value(name);
        auto current = field.isObject() ? field.toObject().value("current") : field;
        if (current.isBool() && (name == u"convolution" || name == u"adaptive_volume" || name == u"random"))
            current = current.toBool() ? QJsonValue("true") : QJsonValue("false");
        if (current.isString())
            configured.insert(name, current);
    }
    if (!configured.isEmpty())
        readback.insert("configured", configured);
    if (snapshot.value("muted").isBool())
        readback.insert("muted", snapshot.value("muted"));
    if (room.value("volumeScale") == "decibel" && room.value("volume").isDouble())
        readback.insert("volumeDB", room.value("volume"));
    if (room.value("seekPosition").isDouble())
        readback.insert("positionSeconds", room.value("seekPosition"));
    const auto duration = room.value("current").toObject().value("duration");
    if (duration.isDouble())
        readback.insert("durationSeconds", duration);
    return readback;
}

QJsonArray hqpChoices(const QString &tool, const QJsonObject &snapshot, const QJsonArray &profiles)
{
    if (tool == u"load_profile")
        return profiles;
    if (!tool.startsWith(u"set_"))
        return {};
    return hqpSelection(snapshot.value("status").toObject().value("options").toObject(), tool.sliced(4))
        .value("choices").toArray();
}

QJsonObject hqpControls(const QJsonObject &snapshot, const QJsonArray &profiles)
{
    if (!snapshot.value("status").toObject().value("connected").toBool())
        return {};
    QJsonObject controls;
    auto choice = [&](const QString &name) {
        const auto choices = hqpChoices(name, snapshot, profiles);
        if (!choices.isEmpty())
            controls.insert(name, QJsonObject{{"choiceCount", choices.size()}});
    };
    choice(QStringLiteral("load_profile"));
    for (const auto &name : hqpSettings())
        choice(QStringLiteral("set_") + name);
    for (const auto *name : {"play", "pause", "stop", "play_pause"})
        controls.insert(QLatin1StringView(name), QJsonObject{});
    if (snapshot.value("canNext").toBool())
        controls.insert("next", QJsonObject{});
    if (snapshot.value("canPrevious").toBool())
        controls.insert("previous", QJsonObject{});
    const auto limit = [&](const char *name, double min, double max, const char *unit) {
        controls.insert(QLatin1StringView(name), QJsonObject{{"minimum", min}, {"maximum", max},
                                                          {"unit", QLatin1StringView(unit)}});
    };
    const auto room = snapshot.value("room").toObject();
    const auto duration = hqpNumber(room.value("current").toObject(), "duration");
    if (room.value("canSeek").toBool() && std::isfinite(duration) && duration > 0)
        limit("seek", 0, duration, "seconds");
    const auto low = hqpNumber(room, "volumeMin");
    const auto high = hqpNumber(room, "volumeMax");
    const auto volume = hqpNumber(room, "volume");
    const auto step = hqpNumber(room, "volumeStep");
    if (room.value("volumeScale") == "decibel" &&
        std::isfinite(low) && std::isfinite(high) && std::isfinite(step) && step > 0 &&
        low < high && volume >= low && volume <= high) {
        controls.insert("mute", QJsonObject{});
        limit("volume_set", low, high, "dB");
        if (high - volume >= step)
            limit("volume_up", step, high - volume, "dB delta");
        if (volume - low >= step)
            limit("volume_down", step, volume - low, "dB delta");
    }
    return controls;
}

QJsonObject hqpTool(const char *name, const char *description, const QJsonObject &properties = {},
                    const QJsonArray &required = {}, bool readOnly = true)
{
    return {{"name", QLatin1StringView(name)}, {"description", QLatin1StringView(description)},
            {"annotations", QJsonObject{{"readOnlyHint", readOnly}}},
            {"inputSchema", QJsonObject{{"type", "object"}, {"properties", properties},
                                        {"required", required}, {"additionalProperties", false}}}};
}

QJsonObject hqpResult(const QJsonObject &data)
{
    // Include the text fallback for clients that only surface MCP content.
    const auto text = QString::fromUtf8(QJsonDocument(data).toJson(QJsonDocument::Compact));
    return {{"structuredContent", data}, {"content", QJsonArray{QJsonObject{{"type", "text"}, {"text", text}}}}};
}

}

namespace mcp {

std::optional<Mode> parseMode(QStringView text)
{
    if (text == u"interactive")
        return Mode::Interactive;
    if (text == u"background")
        return Mode::Background;
    if (text == u"interview")
        return Mode::Interview;
    if (text == u"question")
        return Mode::Question;
    return std::nullopt;
}

QString modeName(Mode mode)
{
    switch (mode) {
    case Mode::Interactive: return QStringLiteral("interactive");
    case Mode::Background: return QStringLiteral("background");
    case Mode::Interview: return QStringLiteral("interview");
    case Mode::Question: return QStringLiteral("question");
    }
    return {};
}

bool validZone(const QString &zone)
{
    static const QStringList providers{
        "roon", "lms", "openhome", "upnp", "hqplayer", "applemusic", "spotify", "musicassistant",
    };
    const auto colon = zone.indexOf(u':');
    return colon > 0 && colon < zone.size() - 1 && zone.trimmed() == zone && providers.contains(zone.first(colon));
}

bool readOnlyRequest(const QString &prompt)
{
    static const QRegularExpression play(
        QStringLiteral(R"(^(?:(?:please|just|(?:can|could|would|will) you|i d like you to) )*(?:play|queue|put on|start|pause|stop|resume|skip|add|move|transfer|copy|swap)\b)"));
    static const QRegularExpression preview(
        QStringLiteral(R"(^(?:(?:please|just|(?:can|could|would|will) you|i d like you to) )*(?:preview|find|show me|suggest|recommend|what (?:would|could|might) you play)\b)"));
    static const QRegularExpression followThrough(
        QStringLiteral(R"(^(?:(?:please|(?:can|could|would|will) you) )*(?:find|search for|pick|choose|recommend|suggest) (?:and (?:then )?(?:play|queue)\b|.*\b(?:and (?:then )?|then )(?:play|queue) (?:it|them|that|one|the first|the best)\b))"));
    static const QRegularExpression negation(
        QStringLiteral(R"(^(?:(?:please|just) )*(?:don t|dont|do not|never) (?:play|change|interrupt|queue|start|skip|stop|touch)\b)"));
    static const QRegularExpression noChange(
        QStringLiteral(R"(\bwithout (?:playing|changing|interrupting|queueing|queuing|starting|skipping|stopping|touching)\b)"));
    static const QRegularExpression noWrites(
        QStringLiteral(R"(^(?:read only|no changes|(?:(?:please|just) )*(?:don t|dont|do not|never) make (?:any )?changes)\b|\b(?:but|and) (?:please )?(?:don t|dont|do not|never) (?:make (?:any )?changes|(?:play|queue|change)(?: or (?:play|queue|change))* anything)\b)"));
    const auto input = normalized(prompt);
    // Wording inside a requested title or preference is not a read-only instruction. An explicit
    // no-change instruction applies to the whole request, even after an apparent command.
    return noWrites.match(input).hasMatch() ||
        (!play.match(input).hasMatch() && (negation.match(input).hasMatch() || noChange.match(input).hasMatch() ||
        (preview.match(input).hasMatch() && !followThrough.match(input).hasMatch())));
}

bool addressesHqp(const QString &prompt)
{
    static const QRegularExpression name(QStringLiteral(R"(\bhq\s*(?:player|p)\b)"),
                                          QRegularExpression::CaseInsensitiveOption |
                                          QRegularExpression::UseUnicodePropertiesOption);
    return name.match(prompt).hasMatch();
}

QJsonObject hqpHandoffContext(const QJsonObject &snapshot, const QJsonArray &profiles)
{
    auto controls = hqpControls(snapshot, profiles);
    for (auto it = controls.begin(); it != controls.end(); ++it) {
        auto parameter = it.value().toObject();
        if (!parameter.contains("choiceCount"))
            continue;
        parameter.remove("choiceCount");
        parameter.insert("choices", strings(hqpChoices(it.key(), snapshot, profiles)));
        it.value() = parameter;
    }
    controls.insert("status", QJsonObject{});
    controls.insert("profiles", QJsonObject{});
    const auto options = snapshot.value("status").toObject().value("options").toObject();
    for (const auto &name : hqpSettings()) {
        if (!hqpSelection(options, name).isEmpty())
            controls.insert(QStringLiteral("options_") + name, QJsonObject{});
    }
    return {{"status", hqpReadback(snapshot)}, {"controls", controls}};
}

Gate::Gate(Turn turn, Upstream &upstream, QObject *parent)
    : Gate(std::move(turn), &upstream, parent) {}

Gate::Gate(Turn turn, Upstream *upstream, QObject *parent)
    : QObject(parent), m_turn(std::move(turn)), m_upstream(upstream)
{
    Q_ASSERT(m_turn.hqp || m_upstream);
}

void Gate::feed(QByteArrayView data)
{
    if (m_revoked)
        return;
    m_input.append(data);
    pump();
}

void Gate::resume()
{
    m_writing = false;
    pump();
}

void Gate::revoke()
{
    if (m_revoked)
        return;
    m_revoked = true;
    ++m_generation;
    m_pending = false;
    m_input.clear();
    emit revokedChanged();
}

// One upstream operation or one output frame at a time. Transport backpressure bounds memory and
// prevents successive playback mutations from being sent out of order.
void Gate::pump()
{
    while (accepting()) {
        const auto end = m_input.indexOf('\n');
        if (end < 0) {
            if (m_discardLine) {
                m_input.clear();
            } else if (m_input.size() > maxLineBytes) {
                m_input.clear();
                m_discardLine = true;
                error(QJsonValue::Null, -32700, QStringLiteral("MCP input line too large."));
                return;
            }
            emit wantInput();
            return;
        }
        if (std::exchange(m_discardLine, false)) {
            m_input.remove(0, end + 1);
        } else if (end > maxLineBytes) {
            m_input.remove(0, end + 1);
            error(QJsonValue::Null, -32700, QStringLiteral("MCP input line too large."));
        } else {
            QJsonParseError parseError;
            const auto doc = QJsonDocument::fromJson(QByteArray::fromRawData(m_input.constData(), end), &parseError);
            m_input.remove(0, end + 1);
            if (parseError.error != QJsonParseError::NoError)
                error(QJsonValue::Null, -32700, QStringLiteral("Invalid JSON."));
            else
                dispatch(doc.object());
        }
    }
}

void Gate::hold(const QJsonValue &id)
{
    m_pending = true;
    m_pendingId = id;
    const auto request = ++m_request;
    QTimer::singleShot(requestTimeoutMs, this, [this, request] {
        if (!m_pending || m_request != request || m_revoked)
            return;
        // The operation may still complete upstream. Never let a later call overtake it.
        trace(QStringLiteral("DJ tool"), QStringLiteral("Timed out; music tools revoked for this turn"));
        m_pending = false;
        error(m_pendingId, -32000, QStringLiteral("The music request timed out. Check playback before retrying."));
        revoke();
    });
}

void Gate::send(const QJsonValue &id, const QString &key, const QJsonObject &value)
{
    m_pending = false;
    m_writing = true;
    auto frame = QJsonDocument(QJsonObject{{"jsonrpc", "2.0"}, {"id", id}, {key, value}}).toJson(QJsonDocument::Compact);
    frame += '\n';
    emit output(std::move(frame));
}

void Gate::result(const QJsonValue &id, const QJsonObject &value)
{
    send(id, QStringLiteral("result"), value);
}

void Gate::error(const QJsonValue &id, int code, const QString &message)
{
    send(id, QStringLiteral("error"), {{"code", code}, {"message", message}});
}

void Gate::trace(const QString &stage, const QString &detail)
{
    emit traced(stage, detail);
}

void Gate::dispatch(const QJsonObject &request)
{
    const auto id = request.value("id");
    const bool requestId = id.isString() || id.isDouble();
    const auto method = request.value("method").toString();
    if (request.value("jsonrpc").toString() != QStringLiteral("2.0") || method.isEmpty() ||
        (!id.isUndefined() && !requestId)) {
        error(QJsonValue::Null, -32600, QStringLiteral("Invalid JSON-RPC request."));
        return;
    }
    if (!requestId)  // Notifications, including initialized, never reach the music service.
        return;

    const auto supplied = request.value("params");
    if (!supplied.isUndefined() && !supplied.isObject()) {
        error(id, -32602, QStringLiteral("MCP params must be an object."));
        return;
    }
    const auto params = supplied.toObject();
    const QJsonObject serverInfo{{"name", "hiphidj"}, {"version", "1"}};
    const QJsonObject capabilities{{"tools", QJsonObject{}}};
    if (method == QStringLiteral("initialize")) {
        static const QStringList legacyVersions{
            "2024-10-07", "2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25",
        };
        const auto requested = params.value("protocolVersion").toString();
        const auto version = legacyVersions.contains(requested) ? requested : QStringLiteral("2025-11-25");
        result(id, {{"protocolVersion", version}, {"serverInfo", serverInfo}, {"capabilities", capabilities}});
    } else if (method == QStringLiteral("server/discover")) {
        result(id, {{"resultType", "complete"}, {"supportedVersions", QJsonArray{protocol}},
                    {"cacheScope", "private"}, {"ttlMs", 0}, {"capabilities", capabilities},
                    {"_meta", QJsonObject{{"io.modelcontextprotocol/serverInfo", serverInfo}}}});
    } else if (method == QStringLiteral("ping")) {
        result(id, {});
    } else if (method == QStringLiteral("tools/list")) {
        if (m_turn.hqp)
            return listHqpTools(id);
        if (m_turn.mode == Mode::Interview)
            return result(id, listing());
        listTools(id);
    } else if (method == QStringLiteral("tools/call")) {
        if (m_turn.hqp)
            return callHqpTool(id, params);
        callTool(id, params);
    } else {
        error(id, -32601, QStringLiteral("MCP method not available on this proxy."));
    }
}

bool Gate::validHqpScope() const
{
    const auto &scope = *m_turn.hqp;
    const auto snapshot = scope.context.value("snapshot").toObject();
    return validZone(m_turn.zone) && scope.target.startsWith(u"hqplayer:") && validZone(scope.target) &&
           (!m_turn.zone.startsWith(u"hqplayer:") || m_turn.zone == scope.target) &&
           snapshot.value("room").toObject().value("id").toString() == scope.target &&
           snapshot.value("status").toObject().value("connected").isBool();
}

void Gate::listHqpTools(const QJsonValue &id)
{
    if (!validHqpScope())
        return result(id, listing());
    const QJsonObject string{{"type", "string"}};
    QJsonArray tools{
        hqpTool("hqp_status", "Read the running pipeline, configured values, playback state and available proposal controls."),
        hqpTool("hqp_profiles", "Read the complete list of saved profiles."),
        hqpTool("hqp_options", "Read the current value and all choices for an exact HQPlayer setting name.",
                {{"setting", QJsonObject{{"type", "string"}, {"enum", QJsonArray::fromStringList(hqpSettings())}}}},
                {"setting"}),
        hqpTool("hqp_find_choice", "Find an exact choice for a set_* or load_profile tool. Refine ambiguous matches.",
                {{"tool", string}, {"matching", string}}, {"tool", "matching"}),
    };
    if (m_turn.hqp->allowProposal)
        tools.append(hqpTool("hqp_propose", "Draft one explicitly requested HQPlayer change for the listener to review. Never applies it.",
                             {{"tool", string}, {"choice", string}, {"value", QJsonObject{{"type", "number"}}}},
                             {"tool"}, false));
    result(id, listing(std::move(tools)));
}

void Gate::callHqpTool(const QJsonValue &id, const QJsonObject &params)
{
    const auto deny = [&](const QString &message) { error(id, -32602, message); };
    if (!validHqpScope())
        return deny(QStringLiteral("Refresh the room’s HQPlayer connection."));
    const auto supplied = params.value("arguments");
    if (!supplied.isUndefined() && !supplied.isObject())
        return deny(QStringLiteral("HQPlayer arguments must be an object."));
    const auto args = supplied.toObject();
    const auto name = params.value("name").toString();
    const auto &scope = *m_turn.hqp;
    const auto snapshot = scope.context.value("snapshot").toObject();
    if (name == u"hqp_status" && args.isEmpty()) {
        auto status = hqpReadback(snapshot);
        if (scope.allowProposal)
            status.insert("controls", hqpControls(snapshot, scope.context.value("profiles").toArray()));
        return result(id, hqpResult(status));
    }
    if (name == u"hqp_options" && args.size() == 1) {
        const auto options = snapshot.value("status").toObject().value("options").toObject();
        auto selection = hqpSelection(options, args.value("setting").toString());
        if (!selection.isEmpty()) {
            selection.insert("choices", strings(selection.value("choices").toArray()));
            return result(id, hqpResult(selection));
        }
        return deny(QStringLiteral("That HQPlayer setting is not available."));
    }
    const auto profiles = scope.context.value("profiles").toArray();
    if (name == u"hqp_profiles" && args.isEmpty())
        return result(id, hqpResult({{"profiles", strings(profiles)}}));
    const auto tool = args.value("tool").toString();
    if (name == u"hqp_find_choice" && args.size() == 2 && args.value("matching").isString()) {
        const auto choices = hqpChoices(tool, snapshot, profiles);
        if (choices.isEmpty())
            return deny(QStringLiteral("Choose a setting or saved profile with available choices."));
        const auto query = args.value("matching").toString();
        qsizetype matches = 0;
        QJsonValue match;
        for (const auto &choice : choices) {
            if (!choice.isString())
                continue;
            const auto value = choice.toString();
            if (value == query)
                return result(id, hqpResult({{"matches", 1}, {"choice", choice}}));
            if (value.contains(query, Qt::CaseInsensitive)) {
                ++matches;
                match = choice;
            }
        }
        return result(id, hqpResult({{"matches", matches}, {"choice", matches == 1 ? match : QJsonValue::Null}}));
    }
    if (name != u"hqp_propose" || !scope.allowProposal)
        return deny(QStringLiteral("Tool or arguments not available in this HQPlayer turn."));
    if (m_hqpProposal)
        return deny(QStringLiteral("This turn already drafted a change. Do not draft another one."));
    const auto controls = hqpControls(snapshot, profiles);
    const auto command = controls.value(tool);
    if (!command.isObject())
        return deny(QStringLiteral("That HQPlayer control is not available."));
    const auto bounds = command.toObject();
    bool valid;
    if (bounds.contains("choiceCount")) {
        const auto choice = args.value("choice");
        valid = args.size() == 2 && choice.isString() && hqpChoices(tool, snapshot, profiles).contains(choice);
    } else if (bounds.contains("minimum")) {
        const auto value = hqpNumber(args, "value");
        valid = args.size() == 2 && std::isfinite(value) &&
                value >= bounds.value("minimum").toDouble() && value <= bounds.value("maximum").toDouble();
    } else {
        valid = args.size() == 1;
    }
    if (!valid)
        return deny(QStringLiteral("Use exactly the listed choice or permitted value for this control."));
    m_hqpProposal = args;
    result(id, hqpResult({{"drafted", true}, {"applied", false}}));
}

void Gate::listTools(const QJsonValue &id)
{
    hold(id);
    const auto generation = m_generation;
    askList([this, id, generation](QJsonObject listed, QString failure) {
        if (!current(generation))
            return;
        const auto tools = listed.value("tools");
        if (!failure.isEmpty() || !tools.isArray())
            return error(id, -32000, failure.isEmpty() ? QStringLiteral("Invalid tool list from UHC MCP.") : failure);
        QJsonArray allowed;
        const auto &policies = toolPolicies();
        for (const auto &entry : tools.toArray()) {
            const auto policy = policies.constFind(entry.toObject().value("name").toString());
            if (policy != policies.cend() && (!policy->reads.isEmpty() || canWrite(m_turn.mode)))
                allowed.append(entry);
        }
        result(id, listing(std::move(allowed)));
    });
}

void Gate::callTool(const QJsonValue &id, const QJsonObject &params)
{
    const auto mode = m_turn.mode;
    const auto name = params.value("name").toString();
    const auto &policies = toolPolicies();
    const auto policy = policies.constFind(name);
    const auto stage = policy == policies.cend() ? QStringLiteral("DJ tool")
                                                 : QStringLiteral("DJ tool · %1").arg(name);
    const auto deny = [&](const QString &message) {
        trace(stage, QStringLiteral("denied: %1").arg(message));
        error(id, -32602, message);
    };
    if (mode == Mode::Interview)
        return deny(QStringLiteral("Music tools are disabled in interview mode."));
    if (policy == policies.cend())
        return deny(QStringLiteral("Tool not available on this proxy."));
    const auto supplied = params.value("arguments");
    if (!supplied.isUndefined() && !supplied.isObject())
        return deny(QStringLiteral("Tool arguments must be an object."));
    auto arguments = supplied.toObject();
    if (arguments.contains("args_json"))
        return deny(QStringLiteral("Use the named tool's typed arguments."));
    if (!selectsOnlyZone(arguments, m_turn.zone))
        return deny(QStringLiteral("Music tools are restricted to the configured zone."));
    const auto selector = arguments.value("action");
    const auto action = selector.isUndefined() ? policy->defaultAction : selector.toString();
    const bool read = policy->reads.contains(action);
    if (name == u"hifi_control" && (action == u"sleep_timer" || action == u"set_sleep_timer" ||
                                   action == u"crossfade" || action == u"set_crossfade")) {
        if (!m_turn.zone.startsWith(u"roon:") && !m_turn.zone.startsWith(u"lms:"))
            return deny(QStringLiteral("Sleep timers and crossfade require a Roon or LMS room."));
        if (!read && mode != Mode::Interactive)
            return deny(QStringLiteral("Only change sleep timers or crossfade on a listener's request."));
    }
    // HQPlayer repeat/random are pipeline settings, not permission to change a
    // source player's repeat or shuffle through the ordinary transport tool.
    if (name == u"hifi_control" && m_turn.zone.startsWith(u"hqplayer:") &&
        (action == u"set_repeat" || action.startsWith(u"repeat_") ||
         action == u"set_shuffle" || action.startsWith(u"shuffle_")))
        return deny(QStringLiteral("Review HQPlayer repeat and shuffle in the HQPlayer panel."));
    const bool allowed = (selector.isUndefined() || !action.isEmpty()) &&
        (read || (canWrite(mode) && policy->writes.contains(action)));
    if (!allowed) {
        return deny(mode == Mode::Question ? QStringLiteral("Question mode allows only reads.")
                                           : QStringLiteral("Tool action not available on this proxy."));
    }
    // Pin the permitted default instead of relying on the bridge's default for read-only turns.
    if (!canWrite(mode) && selector.isUndefined() && !action.isEmpty())
        arguments.insert("action", action);
    // Forward the checked arguments, pinning even tools for which zone_id is optional.
    arguments.insert("zone_id", m_turn.zone);
    forward(id, name, arguments, action, !read);
}

void Gate::forward(const QJsonValue &id, const QString &name, const QJsonObject &arguments,
                   const QString &action, bool write)
{
    if (m_revoked)
        return;
    hold(id);
    const auto generation = m_generation;
    ask(name, arguments, [this, id, name, action, write, generation](QJsonObject outcome, QString failure) {
        if (!current(generation))
            return;
        const auto stage = QStringLiteral("DJ tool · %1").arg(name);
        const auto detail = action.isEmpty() ? QStringLiteral("read") : action;
        if (!failure.isEmpty()) {
            trace(stage, detail + QStringLiteral(" · failed"));
            error(id, -32000, failure);
            return;
        }
        const bool refused = outcome.value("isError").toBool();
        trace(stage, detail + (refused ? QStringLiteral(" · refused by player")
                           : write ? QStringLiteral(" · accepted by player") : QStringLiteral(" · ok")));
        result(id, outcome);
    }, write);
}

Reply Gate::counted(Reply reply)
{
    ++m_outstanding;
    return [this, reply = std::move(reply)](QJsonObject result, QString failure) {
        --m_outstanding;
        reply(std::move(result), std::move(failure));
        if (m_outstanding == 0)
            emit drained();
    };
}

void Gate::askList(Reply reply)
{
    m_upstream->list(this, std::move(reply));
}

void Gate::ask(const QString &name, const QJsonObject &arguments, Reply reply, bool write)
{
    // Only changes are awaited after a revoke; a late read has no effect.
    m_upstream->call(name, arguments, this, write ? counted(std::move(reply)) : std::move(reply));
}

}  // namespace mcp

namespace {

// Stand-alone stdio transport for `--mcp-proxy <URL> <zone> <mode>`.
class StdioTransport : public QObject {
public:
    explicit StdioTransport(mcp::Gate &gate)
        : m_gate(gate), m_stdin(STDIN_FILENO, QSocketNotifier::Read), m_stdout(STDOUT_FILENO, QSocketNotifier::Write)
    {
        m_stdout.setEnabled(false);
        connect(&m_stdin, &QSocketNotifier::activated, this, [this] { readInput(); });
        connect(&m_stdout, &QSocketNotifier::activated, this, [this] { writeOutput(); });
        connect(&gate, &mcp::Gate::output, this, [this](QByteArray frame) {
            m_output = std::move(frame);
            m_outputOffset = 0;
            m_stdout.setEnabled(true);
        });
        connect(&gate, &mcp::Gate::wantInput, this, [this] { m_stdin.setEnabled(true); });
        connect(&gate, &mcp::Gate::revokedChanged, this, [this] {
            m_stdin.setEnabled(false);
            if (m_output.isEmpty())
                QCoreApplication::exit(1);
        });
    }

private:
    void readInput()
    {
        char chunk[8192];
        const auto count = ::read(STDIN_FILENO, chunk, sizeof chunk);
        if (count < 0 && (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK))
            return;
        m_stdin.setEnabled(false);
        if (count <= 0) {
            QCoreApplication::exit(count == 0 ? 0 : 1);
            return;
        }
        m_gate.feed(QByteArrayView(chunk, count));
    }

    void writeOutput()
    {
        const auto count = ::write(STDOUT_FILENO, m_output.constData() + m_outputOffset, m_output.size() - m_outputOffset);
        if (count < 0) {
            if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK)
                return;
            QCoreApplication::exit(1);
            return;
        }
        m_outputOffset += count;
        if (m_outputOffset == m_output.size()) {
            m_stdout.setEnabled(false);
            m_output.clear();
            m_outputOffset = 0;
            if (m_gate.revoked())
                QCoreApplication::exit(1);
            else
                m_gate.resume();
        }
    }

    mcp::Gate &m_gate;
    QSocketNotifier m_stdin;
    QSocketNotifier m_stdout;
    QByteArray m_output;
    qsizetype m_outputOffset = 0;
};

bool writeAll(int fd, const char *data, size_t size)
{
    while (size > 0) {
        const auto count = ::write(fd, data, size);
        if (count < 0) {
            if (errno == EINTR)
                continue;
            if (errno == EAGAIN || errno == EWOULDBLOCK) {
                pollfd wait{fd, POLLOUT, 0};
                ::poll(&wait, 1, -1);
                continue;
            }
            return false;
        }
        data += count;
        size -= static_cast<size_t>(count);
    }
    return true;
}

// `--mcp-proxy --local <socket>`: Codex's stdio MCP server for an app turn. It only proves it was
// started for this turn and copies bytes; the app pins the room and mode and applies every check.
int relay(const char *path)
{
    const QByteArray secret = qgetenv(secretVariable);
    ::unsetenv(secretVariable);
    sockaddr_un address{};
    address.sun_family = AF_UNIX;
    if (secret.size() != 64 || !std::all_of(secret.cbegin(), secret.cend(), [](char c) {
            return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f');
        }) || path[0] != '/' || std::strlen(path) >= sizeof address.sun_path) {
        std::fputs("Invalid DJ socket or turn secret.\n", stderr);
        return 2;
    }
    std::strcpy(address.sun_path, path);
    const int socket = ::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (socket < 0 || ::connect(socket, reinterpret_cast<const sockaddr *>(&address), sizeof address) != 0) {
        std::fputs("The DJ turn is no longer available.\n", stderr);
        return 1;
    }
    std::signal(SIGPIPE, SIG_IGN);
    const auto hello = secret + '\n';
    if (!writeAll(socket, hello.constData(), static_cast<size_t>(hello.size())))
        return 1;

    pollfd fds[2] = {{STDIN_FILENO, POLLIN, 0}, {socket, POLLIN, 0}};
    char buffer[65536];
    while (true) {
        if (::poll(fds, 2, -1) < 0) {
            if (errno == EINTR)
                continue;
            return 1;
        }
        for (int i = 0; i < 2; ++i) {
            if (!(fds[i].revents & (POLLIN | POLLHUP | POLLERR)))
                continue;
            const auto count = ::read(fds[i].fd, buffer, sizeof buffer);
            if (count < 0 && (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK))
                continue;
            if (count <= 0)  // Codex closed stdin, or the app ended or revoked the turn.
                return count == 0 ? 0 : 1;
            if (!writeAll(i == 0 ? socket : STDOUT_FILENO, buffer, static_cast<size_t>(count)))
                return 1;
        }
    }
}
}  // namespace

int runProxy(int argc, char **argv)
{
    if (argc == 4 && QByteArrayView(argv[1]) == QByteArrayView("--mcp-proxy") &&
        QByteArrayView(argv[2]) == QByteArrayView("--local"))
        return relay(argv[3]);
    if (argc != 5 || QByteArrayView(argv[1]) != QByteArrayView("--mcp-proxy")) {
        std::fputs("Usage: hiphidj --mcp-proxy <HTTP(S) URL ending in /mcp> <prefixed zone id> "
                   "interactive|background|interview|question\n", stderr);
        return 2;
    }
    const QUrl endpoint(QString::fromLocal8Bit(argv[2]), QUrl::StrictMode);
    const auto zone = QString::fromLocal8Bit(argv[3]);
    const auto mode = mcp::parseMode(QString::fromLocal8Bit(argv[4]));
    const auto token = qgetenv(secretVariable);
    if (!endpoint.isValid() || endpoint.host().isEmpty() || !endpoint.userInfo().isEmpty() ||
        endpoint.hasQuery() || endpoint.hasFragment() ||
        !endpoint.path(QUrl::FullyEncoded).endsWith(QStringLiteral("/mcp")) ||
        (endpoint.scheme() != QStringLiteral("http") && endpoint.scheme() != QStringLiteral("https")) ||
        !mcp::validZone(zone) || !mode ||
        !std::all_of(token.cbegin(), token.cend(), [](unsigned char c) { return c > 32 && c < 127; })) {
        std::fputs("Invalid MCP proxy URL, zone, mode, or bearer token.\n", stderr);
        return 2;
    }
    const int inputFlags = ::fcntl(STDIN_FILENO, F_GETFL);
    const int outputFlags = ::fcntl(STDOUT_FILENO, F_GETFL);
    if (inputFlags < 0 || outputFlags < 0 || ::fcntl(STDOUT_FILENO, F_SETFL, outputFlags | O_NONBLOCK) < 0) {
        std::fputs("Could not open MCP stdio transport.\n", stderr);
        return 1;
    }
    QCoreApplication app(argc, argv);
    const auto upstream = mcp::httpUpstream(endpoint, token);
    mcp::Gate gate({zone, *mode}, *upstream);
    StdioTransport transport(gate);
    const int status = app.exec();
    ::fcntl(STDOUT_FILENO, F_SETFL, outputFlags);
    return status;
}

namespace mcp {
std::unique_ptr<Upstream> httpUpstream(QUrl endpoint, QByteArray session)
{
    return std::make_unique<HttpUpstream>(std::move(endpoint), std::move(session));
}
}  // namespace mcp
