#include "music.h"
#include "embedded.h"
#include "facts.h"
#include "lyrics.h"
#include "session.h"

#include <QByteArrayView>
#include <QDateTime>
#include <QJsonArray>
#include <QJsonDocument>
#include <QNetworkReply>
#include <QNetworkRequest>
#include <QStringList>
#include <QUrlQuery>
#include <QUuid>
#include <cmath>

#include <algorithm>
#include <limits>
#include <memory>
#include <utility>

namespace {
constexpr int readTimeoutMs = 8000;
constexpr int detailsTimeoutMs = 15000; // UHC's Cloud read alone can take ten seconds.
constexpr int toolTimeoutMs = 30000;    // Searches, mixes and cues can walk a whole library.
constexpr int streamIdleMs = 40000;     // UHC sends a keepalive comment every fifteen seconds.
constexpr int roomPollMs = 2000;        // Sample quiet providers as well as the listening journal.
constexpr int bridgeVolumeReadbackMs = 550;
constexpr qint64 maxReplyBytes = 4 * 1024 * 1024;
constexpr qsizetype maxEventBytes = 1024 * 1024;
constexpr auto protocol = "2026-07-28";
const QStringList itemFields{QStringLiteral("title"), QStringLiteral("artist"), QStringLiteral("album")};

void cancel(QNetworkReply *&slot) {
    if (auto *reply = std::exchange(slot, nullptr))
        reply->abort();
}

bool validVolume(const QJsonObject &control) {
    const auto low = control.value("min");
    const auto high = control.value("max");
    const auto level = control.value("value");
    const auto step = control.value("step").toDouble();
    return low.isDouble() && high.isDouble() && level.isDouble() && step > 0 &&
           high.toDouble() > low.toDouble();
}

QString newRevision() {
    return QUuid::createUuid().toString(QUuid::Id128);
}

QJsonObject recordingGuard(const QJsonObject &current) {
    if (current.isEmpty())
        return {};
    QJsonObject recording;
    for (const auto *key : {"title", "artist", "album", "duration", "artworkKey"}) {
        const auto value = current.value(key);
        if (!value.isUndefined() && !value.isNull())
            recording.insert(key, value);
    }
    return recording;
}

bool hasMusic(const QVariantMap &track) {
    for (const auto &key : itemFields)
        if (!track.value(key).toString().trimmed().isEmpty())
            return true;
    return false;
}

QByteArray mediaType(const QNetworkReply *reply) {
    const auto type = reply->rawHeader("Content-Type");
    const auto separator = type.indexOf(';');
    return (separator < 0 ? type : type.first(separator)).trimmed().toLower();
}

// Keep incomplete lines and events across TCP chunks; comment pings are not events.
std::optional<QByteArray> takeFrame(QByteArray &wire, QByteArray &data) {
    qsizetype start = 0;
    for (auto end = wire.indexOf('\n'); end >= 0; end = wire.indexOf('\n', start)) {
        auto line = QByteArrayView(wire.constData() + start, end - start);
        start = end + 1;
        if (line.endsWith('\r'))
            line.chop(1);
        if (line.empty()) {
            if (!data.isEmpty()) {
                wire.remove(0, start);
                data.chop(1);
                return std::exchange(data, QByteArray());
            }
        } else if (line.startsWith("data:") || line == QByteArrayView("data")) {
            auto field = line.sliced(std::min<qsizetype>(5, line.size()));
            if (field.startsWith(' '))
                field = field.sliced(1);
            data.append(field.data(), field.size());
            data += '\n';
        }
    }
    wire.remove(0, start);
    return std::nullopt;
}

QJsonObject rpcMessage(QByteArray body, bool eventStream, qint64 id) {
    const auto parse = [id](const QByteArray &bytes) {
        const auto message = QJsonDocument::fromJson(bytes).object();
        return message.value("id").toInteger(-1) == id ? message : QJsonObject();
    };
    if (!eventStream)
        return parse(body);
    QByteArray data;
    while (const auto frame = takeFrame(body, data)) {
        const auto message = parse(*frame);
        if (!message.isEmpty())
            return message;
    }
    return {};
}

QString textContent(const QJsonObject &result) {
    for (const auto &value : result.value("content").toArray()) {
        const auto entry = value.toObject();
        if (entry.value("type").toString() == QStringLiteral("text"))
            return entry.value("text").toString();
    }
    return {};
}

// A CallToolResult from the bridge or the embedded engine, as (data, error, refusal code).
void deliverTool(const QJsonObject &result, const std::function<void(QJsonValue, QString, QString)> &finished) {
    const auto envelope = result.value("structuredContent").toObject();
    if (result.value("isError").toBool()) {
        const auto refusal = envelope.value("refusal").toObject();
        const auto message = textContent(result);
        finished({}, message.isEmpty() ? Music::tr("MCP tool refused the read.") : message,
                 refusal.value("code").toString(refusal.value("reason").toString()));
        return;
    }
    const auto data = envelope.value("data");
    if (envelope.value("outcome").toString() == "accepted" && (data.isNull() || data.isUndefined())) {
        finished({}, {}, {});
        return;
    }
    if (data.isUndefined() || data.isNull()) {
        finished({}, Music::tr("The player returned an invalid MCP result."), {});
        return;
    }
    finished(data, {}, {});
}

bool matchesMusic(const QJsonObject &identity, const QVariantMap &track) {
    for (const auto &key : itemFields)
        if (identity.value(key).toString().trimmed() != track.value(key).toString().trimmed())
            return false;
    return true;
}

QVariantMap queueState(const QString &status, QVariantList items = {}, bool truncated = false) {
    return {{"status", status}, {"items", std::move(items)}, {"truncated", truncated}};
}

bool sameRecording(const QVariantMap &row, const QVariantMap &track) {
    const auto text = [](const QVariantMap &item, const QString &key) {
        return item.value(key).toString().simplified();
    };
    const auto title = text(row, itemFields[0]);
    if (title.isEmpty() || title.compare(text(track, itemFields[0]), Qt::CaseInsensitive) != 0)
        return false;
    bool corroborated = false;
    for (qsizetype i = 1; i < itemFields.size(); ++i) {
        const auto reported = text(row, itemFields[i]);
        const auto observed = text(track, itemFields[i]);
        if (reported.isEmpty() || observed.isEmpty())
            continue;
        if (reported.compare(observed, Qt::CaseInsensitive) != 0)
            return false;
        corroborated = true;
    }
    return corroborated;
}

void appendQueueRow(QVariantList &rows, QVariantMap row, double duration, bool current) {
    if (row.value("title").toString().trimmed().isEmpty())
        return;
    if (duration > 0)
        row.insert("durationSeconds", duration);
    if (current)
        row.insert("current", true);
    rows.append(std::move(row));
}

QVariantMap spotifyQueueRow(const QJsonObject &item) {
    const auto artists = item.value("artists").toArray();
    return {{"title", item.value("name").toString()},
            {"artist", artists.isEmpty() ? item.value("show").toObject().value("name").toString()
                                          : artists.first().toObject().value("name").toString()},
            {"album", item.value("album").toObject().value("name").toString()}};
}

QVariantMap visibleQueue(const QJsonObject &data, const QString &zone, const QVariantMap &track) {
    const auto state = data.value("state").toObject();
    const auto &snapshot = state.isEmpty() ? data : state;
    if (data.value("zone_id").toString(zone) != zone || snapshot.value("zone_id").toString(zone) != zone)
        return queueState(QStringLiteral("unavailable"));

    QVariantList rows;
    std::optional<qint64> next;
    bool truncated = data.value("truncated").toBool() || snapshot.value("truncated").toBool();
    const auto providerQueue = snapshot.value("queue");
    if (zone.startsWith(QStringLiteral("spotify:")) && providerQueue.isArray()) {
        // The Spotify endpoint is account-wide and doesn't identify the active device.
        const auto current = snapshot.value("currently_playing").toObject();
        auto row = spotifyQueueRow(current);
        if (!sameRecording(row, track))
            return queueState(QStringLiteral("unavailable"));
        appendQueueRow(rows, std::move(row), current.value("duration_ms").toDouble() / 1000, true);
        for (const auto &entry : providerQueue.toArray()) {
            const auto item = entry.toObject();
            appendQueueRow(rows, spotifyQueueRow(item), item.value("duration_ms").toDouble() / 1000, false);
        }
        return queueState(QStringLiteral("ready"), std::move(rows), truncated);
    }

    const auto entries = snapshot.value("items");
    if (!entries.isArray())
        return queueState(QStringLiteral("unavailable"));
    const auto items = entries.toArray();
    if (zone.startsWith(QStringLiteral("musicassistant:")) && providerQueue.isObject()) {
        const auto queue = providerQueue.toObject();
        const auto current = queue.value("current_index").toInteger(-1);
        truncated |= queue.value("items").toInteger() > items.size();
        // MA returns a bounded page from the start of the whole queue, including history.
        for (qsizetype i = std::clamp<qint64>(current, 0, items.size()); i < items.size(); ++i) {
            const auto item = items.at(i).toObject();
            const auto media = item.value("media_item").toObject();
            const auto artists = media.value("artists").toArray();
            const auto album = media.value("album");
            appendQueueRow(rows,
                           {{"title", media.value("name").toString(item.value("name").toString())},
                            {"artist", artists.isEmpty() ? media.value("artist").toString()
                                                         : artists.first().toObject().value("name").toString()},
                            {"album", album.toString(album.toObject().value("name").toString())}},
                           item.value("duration").toDouble(media.value("duration").toDouble()), i == current);
        }
    } else {
        const auto count = snapshot.value("count").toInteger(-1);
        const auto offset = snapshot.value("offset").toInteger(-1);
        // Paged reads count from the current item: a later page ends at offset + its rows.
        const auto end = std::max<qint64>(offset, 0) + items.size();
        truncated |= count > end || snapshot.value("total").toInteger(-1) > end;
        for (qsizetype i = 0; i < items.size(); ++i) {
            const auto item = items.at(i).toObject();
            const auto lines = item.value("three_line").toObject();
            QVariantMap row{{"title", item.value("title").toString(lines.value("line1").toString())},
                            {"artist", item.value("artist").toString(lines.value("line2").toString())},
                            {"album", item.value("album").toString(lines.value("line3").toString())}};
            // Some providers' first row can be an upcoming track. Pagination alone
            // doesn't establish that it is the pinned room's current recording.
            const bool current = i == 0 && offset <= 0 &&
                                 item.value("current").toBool(sameRecording(row, track));
            appendQueueRow(rows, std::move(row),
                           item.value("duration_seconds").toDouble(item.value("length").toDouble()), current);
        }
        if (offset >= 0 && !items.isEmpty() && count > end)
            next = end;
    }
    auto queue = queueState(QStringLiteral("ready"), std::move(rows), truncated);
    if (next)
        queue.insert("next", *next);
    return queue;
}

} // namespace

namespace MusicLocal {

QVariantMap queuePage(const QJsonObject &page, qint64 offset, const QVariantMap &track) {
    const auto entries = page.value("items");
    if (!entries.isArray())
        return queueState(QStringLiteral("unavailable"));
    const auto items = entries.toArray();
    QVariantList rows;
    for (qsizetype i = 0; i < items.size(); ++i) {
        const auto item = items.at(i).toObject();
        QVariantMap row{{"title", item.value("title").toString()},
                        {"artist", item.value("artist").toString()},
                        {"album", item.value("album").toString()}};
        // Only the first row of the first page can be current. Even with a
        // marker, the queue and playback reads must name the same recording.
        const bool current = offset == 0 && i == 0 && item.value("current").toBool(true) &&
                             sameRecording(row, track);
        appendQueueRow(rows, std::move(row), item.value("duration").toDouble(), current);
    }
    const auto next = page.value("next");
    // A next offset that doesn't advance would page forever.
    const bool more = next.isDouble() && next.toInteger() > offset && !items.isEmpty();
    auto queue = queueState(QStringLiteral("ready"), std::move(rows), page.value("partial").toBool() || more);
    if (more)
        queue.insert("next", next.toInteger());
    return queue;
}

QJsonObject volumeControl(const QJsonObject &room) {
    QJsonObject control;
    for (const auto &[from, to] : {std::pair{"volume", "value"}, std::pair{"volumeMin", "min"},
                                   std::pair{"volumeMax", "max"}, std::pair{"volumeStep", "step"}}) {
        const auto value = room.value(from);
        if (!value.isDouble())
            return {};
        control.insert(to, value);
    }
    if (room.value("volumeScale").isString())
        control.insert("scale", room.value("volumeScale"));
    // The engine refuses a step aimed at an output that has since changed.
    if (room.value("outputID").isString())
        control.insert("output_id", room.value("outputID"));
    return validVolume(control) ? control : QJsonObject();
}

QByteArray imageType(const QByteArray &bytes) {
    if (bytes.startsWith("\x89PNG\r\n\x1a\n"))
        return "image/png";
    if (bytes.startsWith("\xff\xd8\xff"))
        return "image/jpeg";
    if (bytes.startsWith("GIF87a") || bytes.startsWith("GIF89a"))
        return "image/gif";
    if (bytes.size() >= 12 && bytes.startsWith("RIFF") && bytes.sliced(8, 4) == "WEBP")
        return "image/webp";
    return {};
}

} // namespace MusicLocal

Music::Music(QObject *parent)
    : QObject(parent), m_reconnect(this), m_reloadZones(this), m_streamIdle(this),
      m_queue(queueState(QStringLiteral("idle"))), m_network(this) {
    m_track = blankTrack();
    m_moveCheck.setSingleShot(true);
    connect(&m_moveCheck, &QTimer::timeout, this, &Music::checkMove);
    m_reconnect.setSingleShot(true);
    m_reloadZones.setSingleShot(true);
    m_reloadZones.setInterval(120);
    m_roomPoll.setSingleShot(true);
    m_roomPoll.setInterval(roomPollMs);
    connect(&m_roomPoll, &QTimer::timeout, this, &Music::loadZones);
    m_volumeDelay.setSingleShot(true);
    m_volumeDelay.setInterval(145);
    m_volumeReadback.setSingleShot(true);
    connect(&m_volumeDelay, &QTimer::timeout, this, &Music::sendVolume);
    connect(&m_volumeReadback, &QTimer::timeout, this, [this] {
        if (!m_local)
            return loadZones();
        // The player never showed the submitted level. Drop the remaining
        // gesture rather than sending another relative write from old data.
        m_target.reset();
        m_sent.reset();
        m_volumeSettlesAt = 0;
        m_volumeRevision = newRevision();
        const auto selection = m_selection;
        emit volumeChanged();
        if (selection == m_selection)
            emit failed(tr("Volume change not confirmed. Check the room level."));
    });
    m_streamIdle.setSingleShot(true);
    m_streamIdle.setInterval(streamIdleMs);
    connect(&m_reconnect, &QTimer::timeout, this, &Music::openEvents);
    connect(&m_reloadZones, &QTimer::timeout, this, &Music::loadZones);
    connect(&m_streamIdle, &QTimer::timeout, this, [this] {
        m_events->setProperty("musicError", tr("Bridge event stream timed out."));
        m_events->abort();
    });
}

Music::~Music() {
    if (m_roomWriteCancelled)
        m_roomWriteCancelled->store(true);
}

void Music::drop(Lane &lane) {
    ++lane.serial;
    lane.local = false;
    if (auto *reply = std::exchange(lane.reply, nullptr))
        reply->abort();
}

bool Music::online() const {
    return m_local ? m_engine && m_engine->running() : !m_base.isEmpty();
}

// Ends the bridge and local room reads. The caller clears playback and
// publishes the empty room list when this returns true.
bool Music::resetConnection() {
    ++m_bridge;
    ++m_selection;
    m_reconnect.stop();
    m_reloadZones.stop();
    m_roomPoll.stop();
    m_streamIdle.stop();
    cancel(m_events);
    cancel(m_bootstrap);
    drop(m_zoneReply);
    m_eventWire.clear();
    m_eventData.clear();
    m_seenNames.clear();
    m_backoffMs = 1000;
    m_reportedStreamFailure = false;
    m_base.clear();
    m_token.clear();
    m_roomsAgain = false;
    m_volumeSettlesAt = 0;
    m_roomsError.clear();
    const bool hadZones = !m_zones.isEmpty();
    m_zones.clear();
    m_haveZones = false;
    return hadZones;
}

void Music::useEmbedded(Embedded *engine) {
    if (engine && m_local && m_engine == engine) {
        // Already following it: a reset would publish an empty room list and end the session.
        if (online() && !m_haveZones)
            loadZones();
        return;
    }
    if (!engine)
        return connectBridge({}, {});
    if (m_engine)
        QObject::disconnect(m_engine, nullptr, this, nullptr);
    m_engine = engine;
    m_local = true;
    // Bus events can get a snapshot before the quiet-provider poll.
    connect(engine, &Embedded::changed, this, [this] {
        if (online() && !m_reloadZones.isActive())
            m_reloadZones.start();
    });
    connect(engine, &Embedded::runningChanged, this, &Music::followEngine);
    connect(engine, &QObject::destroyed, this, &Music::followEngine);
    followEngine();
}

void Music::followEngine() {
    if (!m_local)
        return;
    // A start or stop invalidates every read and guard taken from the old runtime.
    const bool hadZones = resetConnection();
    const auto bridge = m_bridge;
    clearPlayback();
    if (bridge != m_bridge)
        return;
    if (hadZones)
        emit zonesChanged({});
    if (bridge == m_bridge && online())
        loadZones();
}

void Music::connectBridge(QString baseUrl, QString token) {
    if (m_engine)
        QObject::disconnect(m_engine, nullptr, this, nullptr);
    m_engine.clear();
    m_local = false;
    const bool hadZones = resetConnection();
    const auto bridge = m_bridge;

    baseUrl = baseUrl.trimmed();
    const QUrl url(baseUrl, QUrl::StrictMode);
    auto secret = token.trimmed().toUtf8();
    const bool validToken =
        std::all_of(secret.cbegin(), secret.cend(), [](unsigned char ch) { return ch > 32 && ch < 127; });
    const bool validUrl = url.isValid() && !url.host().isEmpty() && url.userInfo().isEmpty() &&
                          !url.hasQuery() && !url.hasFragment() &&
                          (url.scheme() == QStringLiteral("http") || url.scheme() == QStringLiteral("https"));
    if (validUrl && validToken) {
        m_base = url;
        m_token = std::move(secret);
    }
    clearPlayback();
    if (bridge != m_bridge)
        return;
    if (hadZones)
        emit zonesChanged({});
    if (bridge != m_bridge || baseUrl.isEmpty())
        return;
    if (m_base.isEmpty()) {
        emit failed(tr("Use an HTTP(S) bridge base URL and a valid bearer token."));
        return;
    }
    openEvents();
    refresh();
}

void Music::selectZone(QString id) {
    if (id == m_zone)
        return;
    const auto selection = ++m_selection;
    m_zone = std::move(id);
    clearPlayback();
    if (selection != m_selection)
        return;
    if (m_local)
        return loadZones();
    if (!m_zone.isEmpty())
        loadZones();
    loadPlayback();
}

void Music::refresh() {
    if (!online())
        return;
    loadZones();
    if (!m_local)
        loadPlayback(true);
}

QUrl Music::endpoint(const QString &path) const {
    auto url = m_base;
    auto prefix = url.path(QUrl::FullyEncoded);
    while (prefix.endsWith('/'))
        prefix.chop(1);
    url.setPath(prefix + path, QUrl::StrictMode);
    return url;
}

QNetworkRequest Music::request(const QUrl &url) const {
    QNetworkRequest req(url);
    // Neither the bearer nor an MCP POST may be forwarded by a redirect.
    req.setAttribute(QNetworkRequest::RedirectPolicyAttribute, QNetworkRequest::ManualRedirectPolicy);
    applySession(req, m_token);
    return req;
}

QString Music::replyError(const QNetworkReply *reply) const {
    const auto local = reply->property("musicError").toString();
    if (!local.isEmpty())
        return local;
    const auto status = reply->attribute(QNetworkRequest::HttpStatusCodeAttribute).toInt();
    if (status && (status < 200 || status >= 300))
        return tr("Bridge returned HTTP %1.").arg(status);
    if (reply->error() != QNetworkReply::NoError)
        return reply->errorString();
    return {};
}

void Music::watchReply(QNetworkReply *&slot, QNetworkReply *reply, int timeoutMs, qint64 limit,
                       Finished finished) {
    slot = reply;
    reply->setReadBufferSize(limit + 1);
    connect(reply, &QIODevice::readyRead, this, [reply, limit] {
        if (reply->bytesAvailable() > limit) {
            reply->setProperty("musicError", tr("Bridge response is too large."));
            reply->abort();
        }
    });
    QTimer::singleShot(timeoutMs, reply, [reply] {
        if (reply->isRunning()) {
            reply->setProperty("musicError", tr("Bridge request timed out."));
            reply->abort();
        }
    });
    connect(reply, &QNetworkReply::finished, this,
            [this, &slot, reply, limit, finished = std::move(finished)] {
                reply->deleteLater();
                // Clearing the slot before aborting also suppresses cancellation errors.
                if (slot != reply)
                    return;
                slot = nullptr;
                finished(reply, reply->bytesAvailable() > limit ? tr("Bridge response is too large.")
                                                                : replyError(reply));
            });
}

void Music::engineCall(Lane &lane, int timeoutMs, std::function<void(Reply)> send, Reply finished) {
    drop(lane);
    lane.local = true;
    const auto serial = lane.serial;
    // The first of the reply and the deadline settles the lane; a newer request
    // or drop() has already moved the serial on.
    auto settle = [&lane, serial, finished = std::move(finished)](QJsonValue data, QString error) {
        if (lane.serial != serial || !lane.local)
            return;
        lane.local = false;
        finished(std::move(data), std::move(error));
    };
    if (timeoutMs > 0)
        QTimer::singleShot(timeoutMs, this, [settle] { settle({}, tr("The player engine didn’t answer in time.")); });
    send(std::move(settle));
}

void Music::op(Lane &lane, QJsonObject request, int timeoutMs, Reply finished, bool roomWrite) {
    if (roomWrite && !m_roomWriteCancelled)
        m_roomWriteCancelled = std::make_shared<std::atomic_bool>(false);
    engineCall(lane, timeoutMs,
               [this, roomWrite, request = std::move(request)](Reply reply) mutable {
                   m_engine->submit(std::move(request), this, std::move(reply),
                                    roomWrite ? m_roomWriteCancelled : nullptr);
               }, std::move(finished));
}

void Music::call(Lane &lane, const QString &tool, QJsonObject arguments, int timeoutMs, ToolResult finished) {
    if (m_local) {
        // The same MCP handler as the bridge, in process: guards and refusals are identical.
        engineCall(
            lane, timeoutMs,
            [this, tool, arguments = std::move(arguments)](Reply reply) {
                m_engine->tool(tool, arguments, this, std::move(reply));
            },
            [finished = std::move(finished)](QJsonValue result, QString error) {
                if (!error.isEmpty())
                    finished({}, error, {});
                else
                    deliverTool(result.toObject(), finished);
            });
        return;
    }
    drop(lane);
    auto req = request(endpoint(QStringLiteral("/mcp")));
    req.setHeader(QNetworkRequest::ContentTypeHeader, QStringLiteral("application/json"));
    req.setRawHeader("Accept", "application/json, text/event-stream");
    req.setRawHeader("MCP-Protocol-Version", protocol);
    req.setRawHeader("Mcp-Method", "tools/call");
    req.setRawHeader("Mcp-Name", tool.toUtf8());
    const auto id = ++m_rpcId;
    const QJsonObject meta{
        {"io.modelcontextprotocol/protocolVersion", protocol},
        {"io.modelcontextprotocol/clientCapabilities", QJsonObject()},
        {"io.modelcontextprotocol/clientInfo", QJsonObject{{"name", "hiphidj"}, {"version", "1"}}},
    };
    const QJsonObject params{{"name", tool}, {"arguments", std::move(arguments)}, {"_meta", meta}};
    const QJsonObject message{{"jsonrpc", "2.0"}, {"id", id}, {"method", "tools/call"}, {"params", params}};
    auto *reply = m_network.post(req, QJsonDocument(message).toJson(QJsonDocument::Compact));
    watchReply(
        lane.reply, reply, timeoutMs, maxReplyBytes,
        [id, finished = std::move(finished)](QNetworkReply *response, QString error) {
            if (!error.isEmpty()) {
                finished({}, error, {});
                return;
            }
            const auto rpc = rpcMessage(response->readAll(), mediaType(response) == "text/event-stream", id);
            if (rpc.value("error").isObject()) {
                const auto message = rpc.value("error").toObject().value("message").toString();
                finished({}, message.isEmpty() ? tr("MCP request failed.") : message, {});
                return;
            }
            deliverTool(rpc.value("result").toObject(), finished);
        });
}

void Music::bridgeTool(QString name, QJsonObject arguments, Reply callback) {
    const auto done = [this, selection = m_selection, callback = std::move(callback)]
                      (QJsonValue data, QString error) {
        if (selection == m_selection)
            callback(std::move(data), std::move(error));
        else
            callback({}, tr("The room changed before the player answered."));
    };
    if (m_local || !online()) {
        QTimer::singleShot(0, this, [done] { done({}, tr("Connect to the bridge first.")); });
        return;
    }
    // An old write may already have reached the bridge. Settle once it replies
    // (or times out) so the caller doesn't start another set before it drains.
    auto lane = std::make_shared<Lane>();
    call(*lane, name, std::move(arguments), toolTimeoutMs,
         [lane, done](QJsonValue data, QString error, QString) { done(std::move(data), std::move(error)); });
}

void Music::bootstrap(QString base, QString secret) {
    cancel(m_bootstrap);
    QNetworkRequest req(QUrl(base + "/api/controller/bootstrap"));
    req.setAttribute(QNetworkRequest::RedirectPolicyAttribute, QNetworkRequest::ManualRedirectPolicy);
    req.setAttribute(QNetworkRequest::CookieSaveControlAttribute, QNetworkRequest::Manual);
    req.setHeader(QNetworkRequest::ContentTypeHeader, QStringLiteral("application/json"));
    auto *reply = m_network.post(req, QJsonDocument(QJsonObject{{"token", secret}}).toJson());
    watchReply(m_bootstrap, reply, readTimeoutMs, 8192, [this, base](QNetworkReply *r, QString error) {
        auto csrf = QJsonDocument::fromJson(r->readAll()).object()["csrf_token"].toString();
        auto cookie = r->rawHeader("Set-Cookie").split(';').first();
        if (!error.isEmpty() || !cookie.startsWith("uhc_controller=") || csrf.isEmpty()) {
            emit failed(tr("Pairing failed. Check the bridge and its one-time controller token."));
            return;
        }
        emit connected(base, QString::fromLatin1(cookie) + ":" + csrf);
    });
}

bool Music::transport(const QString &action) {
    const bool skips = action == "next" || action == "previous";
    if (!online() || m_zone.isEmpty() || m_transportReply ||
        (skips ? !m_track.value("canSkip").toBool() : action != "play" && action != "pause"))
        return false;
    control(action, skips);
    return true;
}

bool Music::seek(double seconds) {
    // Only the engine reports a position and a seekable track; the bridge never sets canSeek.
    if (!m_local || !online() || m_zone.isEmpty() || m_transportReply || !m_track.value("canSeek").toBool() ||
        m_recording.isEmpty() || !std::isfinite(seconds) || seconds < 0 ||
        seconds > m_track.value("duration").toDouble() || seconds > std::numeric_limits<quint32>::max())
        return false;
    control(QJsonObject{{"seek", QJsonObject{{"seconds", qint64(seconds)}, {"track", m_recording}}}}, false, true);
    return true;
}

void Music::control(QJsonValue action, bool skips, bool seeking) {
    // Manual transport doesn't wait for model, metadata or queue reads.
    const auto done = [this, skips, seeking](const QString &error) {
        if (seeking) {
            // A pre-seek snapshot must not restore the old position or absorb
            // a small seek into the usual interpolation drift allowance.
            m_positionSample.reset();
            drop(m_zoneReply);
        }
        if (!error.isEmpty()) {
            if (seeking)
                loadPlayback();
            emit failed(error);
            return;
        }
        // A skip can land on a repeat with identical now-playing metadata.
        const bool hadQueue = skips && resetQueue();
        loadPlayback();
        if (hadQueue)
            emit queueChanged();
    };
    if (m_local) {
        op(m_transportReply, {{"op", "control"}, {"room", m_zone}, {"action", std::move(action)}}, 0,
           [done](QJsonValue, QString error) { done(error); }, true);
        return;
    }
    call(m_transportReply, "hifi_control", {{"zone_id", m_zone}, {"action", std::move(action)}}, readTimeoutMs,
         [done](QJsonValue, QString error, QString) { done(error); });
}

void Music::cancelMove() {
    ++m_moveGeneration;
    m_moveCheck.stop();
    drop(m_moveReply);
    m_move = {};
}

void Music::interruptMove() {
    if (!m_move.target.isEmpty()) {
        cancelMove();
        emit moveFinished({}, tr("Connection interrupted. Check both rooms before trying again."));
    }
}

void Music::endMove(QString error) {
    const auto move = std::exchange(m_move, {});
    if (!error.isEmpty())
        emit moveFinished({}, error);
    else if (move.action == "copy")
        emit moveFinished({}, tr("Queue copied to %1. I’m still here in the original room.").arg(move.room));
    else if (move.action == "swap")
        emit moveFinished(move.target, tr("Queues swapped. I’m following your music in %1.").arg(move.room));
    else
        emit moveFinished(move.target, tr("Playback moved to %1.").arg(move.room));
}

void Music::movePlayback(const QString &room, const QString &action, bool replace) {
    if (!m_move.target.isEmpty())
        return;
    if (m_moveWrite)
        return endMove(tr("The previous queue change is still stopping. Try again."));
    const auto provider = m_zone.section(':', 0, 0);
    if (action != "transfer" && (provider != "lms" || (action != "copy" && action != "swap")))
        return endMove(tr("Copy and swap require two Lyrion rooms."));
    m_move.action = action;
    m_move.replace = replace;
    m_move.state = m_track.value("state").toString();
    if (!online() || m_transportReply ||
        (m_move.state != "playing" && !(provider == "lms" && m_move.state == "paused")) ||
        m_track.value("title").toString().isEmpty())
        return endMove(tr("Start playback in this room before moving it."));

    for (const auto &entry : m_zones) {
        const auto zone = entry.toMap();
        const auto name = zone.value("name").toString().simplified();
        if (name.compare(room, Qt::CaseInsensitive) != 0)
            continue;
        if (!m_move.target.isEmpty())
            return endMove(tr("More than one room is named %1. Choose a unique room name.").arg(room));
        m_move.target = zone.value("id").toString();
        m_move.room = name;
    }
    if (m_move.target.isEmpty())
        return endMove(tr("No room named %1 is available.").arg(room));
    if (m_move.target == m_zone)
        return endMove(tr("Playback is already in %1.").arg(m_move.room));
    if (m_move.target.section(':', 0, 0) != provider)
        return endMove(tr("Both rooms must use the same music provider."));
    for (const auto &field : itemFields)
        m_move.recording.insert(field, m_track.value(field));
    m_move.recordingRevision = m_track.value("recordingRevision").toString();

    call(m_moveReply, "hifi_capabilities", {{"zone_id", m_zone}}, readTimeoutMs,
         [this, provider](QJsonValue data, QString error, QString) {
        if (!error.isEmpty())
            return endMove(error);
        for (const auto &row : data.toObject().value("providers").toArray()) {
            if (row.toObject().value("provider") != provider)
                continue;
            for (const auto &entry : row.toObject().value("capabilities").toArray()) {
                const auto capability = entry.toObject();
                if (capability.value("capability") == "queue_transfer" && capability.value("support") == "supported")
                    return provider == "lms" ? readDestination() : checkMove();
            }
        }
        endMove(tr("This bridge doesn’t support moving playback between these rooms."));
    });
}

void Music::readDestination() {
    call(m_moveReply, "hifi_queue", {{"action", "read"}, {"zone_id", m_move.target}}, readTimeoutMs,
         [this](QJsonValue value, QString error, QString) {
        if (!error.isEmpty())
            return endMove(error);
        const auto queue = value.toObject();
        const auto count = queue.value("count").toInt(-1);
        const auto items = queue.value("items").toArray();
        const auto ref = queue.value("queue_ref").toString();
        const auto revision = queue.value("queue_revision").toString();
        if (queue.value("zone_id") != m_move.target || count < 0 || !queue.value("items").isArray() ||
            items.size() > count || (count && items.isEmpty()) ||
            std::any_of(items.cbegin(), items.cend(), [](const QJsonValue &item) { return !item.isObject(); }) ||
            ref.trimmed().isEmpty() || revision.trimmed().isEmpty())
            return endMove(tr("I couldn’t verify the queue in %1.").arg(m_move.room));
        if (!count && m_move.action == "swap")
            return endMove(tr("Both rooms need a queue to swap. %1 is empty.").arg(m_move.room));
        m_move.count = count;
        if (count)
            m_move.guards = {{"queue_ref", ref}, {"queue_revision", revision}};
        checkMove();
    });
}

void Music::confirmMove() {
    // Recheck the pair and recording, never refresh the approved destination guards.
    if (m_move.guards.isEmpty() || m_move.replace)
        return;
    m_move.replace = true;
    checkMove();
}

void Music::checkMove() {
    // First check both visible rooms and the source recording. After the one
    // write, only read: Roon's acknowledgement can precede the zone events.
    call(m_moveReply, "hifi_zones", {}, readTimeoutMs, [this](QJsonValue data, QString error, QString) {
        if (!error.isEmpty())
            return endMove(error);
        QString from, to, source;
        for (const auto &entry : data.toArray()) {
            const auto zone = entry.toObject();
            const auto id = zone.value("zone_id").toString();
            if (id == m_zone) {
                from = zone.value("state").toString();
                source = zone.value("zone_name").toString();
            }
            if (zone.value("zone_name").toString().simplified().compare(m_move.room, Qt::CaseInsensitive) == 0) {
                if (id != m_move.target)
                    return endMove(tr("The room list changed. Check the destination and try again."));
                to = zone.value("state").toString();
            }
        }
        const auto idle = [](const QString &state) { return state == "paused" || state == "stopped"; };
        if (from.isEmpty() || to.isEmpty())
            return endMove(tr("The room list changed. Check the destination and try again."));
        if (!m_move.observations) {
            if (from != m_move.state)
                return endMove(tr("The track changed. Ask again to move the current music."));
            if (!idle(to) && !(m_zone.startsWith("lms:") && to == "playing"))
                return endMove(tr("Pause %1 before moving playback there.").arg(m_move.room));
        } else if ((m_move.action == "transfer" && !idle(from)) ||
                   (m_move.action == "copy" && from != m_move.state) || to != m_move.state) {
            if (++m_move.observations <= 6)
                return m_moveCheck.start(500);
            return endMove(tr("Queue change not confirmed. Check both rooms before trying again."));
        }
        const auto id = m_move.observations ? m_move.target : m_zone;
        call(m_moveReply, "hifi_now_playing", {{"zone_id", id}}, readTimeoutMs,
             [this, id, source](QJsonValue value, QString error, QString) {
            const auto current = value.toObject();
            if (!error.isEmpty())
                return endMove(error);
            const bool matches = current.value("zone_id") == id && current.value("state") == m_move.state &&
                                 matchesMusic(current, m_move.recording);
            if (m_move.observations) {
                if (!matches && ++m_move.observations <= 6)
                    return m_moveCheck.start(500);
                return endMove(matches ? QString() : tr("Queue change not confirmed. Check both rooms before trying again."));
            }
            if (!matches || m_transportReply || m_track.value("state") != m_move.state ||
                m_track.value("recordingRevision").toString() != m_move.recordingRevision ||
                !matchesMusic(QJsonObject::fromVariantMap(m_move.recording), m_track))
                return endMove(tr("The track changed. Ask again to move the current music."));
            if (m_move.count && !m_move.replace) {
                if (source.trimmed().isEmpty())
                    return endMove(tr("The room list changed. Check the destination and try again."));
                const auto question = m_move.action == "swap"
                    ? tr("%1 has a queue of %2. Swap it with the queue in %3?")
                    : m_move.action == "copy"
                    ? tr("%1 has a queue of %2. Replace it with a copy of the queue from %3?")
                    : tr("%1 has a queue of %2. Replace it and move the queue out of %3?");
                emit confirmReplacement(question.arg(m_move.room, QString::number(m_move.count), source));
                return;
            }
            submitMove();
        });
    });
}

void Music::submitMove() {
    auto args = std::move(m_move.guards);
    args.insert("action", m_move.action);
    args.insert("zone_id", m_zone);
    args.insert("target_zone_id", m_move.target);
    // Cancelling the observation cannot recall a submitted write. Let it answer
    // before the next writer takes over, even if its original room is gone.
    call(m_moveWrite, "hifi_queue", std::move(args), m_local ? 0 : 25000,
         [this, generation = m_moveGeneration, lms = m_zone.startsWith("lms:")]
         (QJsonValue value, QString error, QString code) {
        const bool refused = !error.isEmpty() && !code.isEmpty();
        QString uncertainty;
        if (!refused && (!error.isEmpty() || (lms && value.toObject().value("status") != "confirmed")))
            uncertainty = tr("Queue change not confirmed. Check both rooms before trying again.");
        if (generation == m_moveGeneration) {
            if (refused)
                endMove(tr("The bridge refused the queue change. %1").arg(error));
            else if (!uncertainty.isEmpty())
                endMove(uncertainty);
            else {
                m_move.observations = 1;
                checkMove();
            }
        }
        emit handoffDrained(std::move(uncertainty));
    });
    if (m_move.action != "copy")
        emit handoffSubmitted();
}

void Music::loadRoomArtists() {
    if (!online() || m_zone.isEmpty())
        return;
    // Suggestions only: an unsupported or empty history never blocks manual picks.
    call(m_historyReply, "hifi_listening_history",
         {{"zone_id", m_zone}, {"group_by", "artist"}, {"limit", 6}}, readTimeoutMs,
         [this](QJsonValue data, QString error, QString) {
             if (!error.isEmpty())
                 return;
             QStringList artists;
             for (const auto &entry : data.toObject().value("groups").toArray()) {
                 const auto artist = entry.toObject().value("label").toString().simplified();
                 if (!artist.isEmpty())
                     artists.append(artist);
             }
             if (!artists.isEmpty())
                 emit roomArtists(artists);
         });
}

void Music::readQueuePage(Lane &lane, qint64 offset, std::function<void(QVariantMap, QString)> finished) {
    if (m_local) {
        op(lane, {{"op", "queue"}, {"room", m_zone}, {"offset", offset}}, readTimeoutMs,
           [this, offset, finished = std::move(finished)](QJsonValue data, QString error) {
               if (!error.isEmpty())
                   finished({}, error);
               else
                   finished(MusicLocal::queuePage(data.toObject(), offset, m_track), {});
           });
        return;
    }
    QJsonObject args{{"zone_id", m_zone}, {"action", "read"}};
    if (offset)
        args.insert("offset", offset);
    call(lane, "hifi_queue", std::move(args), readTimeoutMs,
         [this, finished = std::move(finished)](QJsonValue data, QString error, QString) {
             if (!error.isEmpty())
                 finished({}, error);
             else
                 finished(visibleQueue(data.toObject(), m_zone, m_track), {});
         });
}

void Music::readQueue() {
    if (!online() || m_zone.isEmpty() || (m_local && !m_track.value("canReadQueue").toBool())) {
        drop(m_queueReadReply);
        drop(m_queueMoreReply);
        setQueue(queueState(QStringLiteral("unavailable")));
        return;
    }
    // This slot is independent of the background steering check; manual reads
    // never start a DJ turn, and can refresh an existing snapshot.
    drop(m_queueMoreReply);
    readQueuePage(m_queueReadReply, 0, [this](QVariantMap queue, QString error) {
        setQueue(error.isEmpty() ? std::move(queue) : queueState(QStringLiteral("unavailable")));
    });
    setQueue(queueState(QStringLiteral("loading")));
}

void Music::loadMoreQueue() {
    const auto next = m_queue.value("next");
    if (!online() || m_zone.isEmpty() || m_queue.value("status") != "ready" || !next.isValid() ||
        m_queueMoreReply)
        return;
    // Any new snapshot or reset drops this lane, so a page never lands on another queue.
    readQueuePage(m_queueMoreReply, next.toLongLong(), [this](QVariantMap page, QString error) {
        if (error.isEmpty() && page.value("status") != "ready")
            error = tr("The queue changed. Open it again.");
        if (!error.isEmpty()) {
            emit failed(error);
            return;
        }
        auto queue = m_queue;
        auto items = queue.value("items").toList();
        for (const auto &entry : page.value("items").toList()) {
            auto row = entry.toMap();
            row.remove("current");
            items.append(std::move(row));
        }
        queue.insert("items", std::move(items));
        queue.insert("truncated", page.value("truncated"));
        if (page.contains("next"))
            queue.insert("next", page.value("next"));
        else
            queue.remove("next");
        setQueue(std::move(queue));
    });
}

void Music::setQueue(QVariantMap queue) {
    if (queue == m_queue)
        return;
    m_queue = std::move(queue);
    emit queueChanged();
}

bool Music::resetQueue() {
    drop(m_queueReadReply);
    drop(m_queueMoreReply);
    if (m_queue.value("status") == QStringLiteral("idle"))
        return false;
    m_queue = queueState(QStringLiteral("idle"));
    return true;
}

void Music::checkQueue() {
    if (!online() || m_zone.isEmpty() || m_queueReply || (m_local && !m_track.value("canReadQueue").toBool()))
        return;
    readQueuePage(m_queueReply, 0, [this](QVariantMap queue, QString error) {
        if (m_track.value("state").toString().compare(QStringLiteral("playing"), Qt::CaseInsensitive))
            return;
        if (!error.isEmpty()) {
            emit failed(error);
            return;
        }
        if (queue.value("status") != "ready" || queue.value("truncated").toBool())
            return;
        const auto items = queue.value("items").toList();
        const auto current = !items.isEmpty() && items.first().toMap().value("current").toBool();
        // A complete observation supersedes the visible snapshot, including
        // any page still in flight. Don't interrupt a manual refresh.
        const auto selection = m_selection;
        if (m_queue.value("status") == "ready") {
            drop(m_queueMoreReply);
            setQueue(std::move(queue));
        }
        if (selection == m_selection && items.size() - int(current) <= 1)
            emit queueLow();
    });
}

void Music::openEvents() {
    if (m_base.isEmpty() || m_events)
        return;
    auto req = request(endpoint(QStringLiteral("/events")));
    req.setRawHeader("Accept", "text/event-stream");
    auto *reply = m_network.get(req);
    reply->setReadBufferSize(64 * 1024);
    m_events = reply;
    m_streamIdle.start();
    const auto open = [this, reply] {
        if (m_events != reply || reply->property("musicSseOpen").toBool())
            return;
        const auto status = reply->attribute(QNetworkRequest::HttpStatusCodeAttribute).toInt();
        if (!status)
            return;
        if (status != 200 || mediaType(reply) != "text/event-stream") {
            if (status == 200)
                reply->setProperty("musicError", tr("Bridge did not return an event stream."));
            reply->abort();
            return;
        }
        reply->setProperty("musicSseOpen", true);
        // The bridge has no event replay. Resnapshot after subscribing to cover the gap.
        m_seenNames.clear();
        if (clearDetails())
            emit detailsChanged({});
        if (m_events == reply)
            refresh();
    };
    connect(reply, &QNetworkReply::metaDataChanged, this, open);
    connect(reply, &QIODevice::readyRead, this, [this, reply, open] {
        open();
        if (m_events != reply || !reply->property("musicSseOpen").toBool())
            return;
        m_streamIdle.start();
        m_backoffMs = 1000;
        m_reportedStreamFailure = false;
        m_eventWire += reply->readAll();
        while (m_events == reply) {
            if (m_eventWire.size() + m_eventData.size() > maxEventBytes) {
                reply->setProperty("musicError", tr("Bridge event stream exceeded its buffer limit."));
                reply->abort();
                return;
            }
            const auto frame = takeFrame(m_eventWire, m_eventData);
            if (!frame)
                break;
            consumeEvent(QJsonDocument::fromJson(*frame).object());
        }
    });
    connect(reply, &QNetworkReply::finished, this, [this, reply] {
        reply->deleteLater();
        if (m_events != reply)
            return;
        m_events = nullptr;
        m_streamIdle.stop();
        m_eventWire.clear();
        m_eventData.clear();
        drop(m_playbackReply);
        drop(m_artReply);
        m_imageKey.reset();
        const bool hadDetails = clearDetails();
        const bool report = !std::exchange(m_reportedStreamFailure, true);
        m_reconnect.start(m_backoffMs);
        m_backoffMs = std::min(30000, m_backoffMs * 2);
        const auto selection = m_selection;
        interruptMove();
        if (hadDetails && selection == m_selection)
            emit detailsChanged({});
        if (report && selection == m_selection) {
            // A lost stream need not mean the rest of the bridge is offline.
            loadZones();
            const auto error = replyError(reply);
            emit failed(error.isEmpty() ? tr("Bridge event stream disconnected; reconnecting.")
                                        : tr("Bridge event stream: %1").arg(error));
        }
    });
}

void Music::consumeEvent(const QJsonObject &event) {
    const auto type = event.value("type").toString();
    const auto payload = event.value("payload").toObject();
    if (type == "VolumeChanged") {
        if (!m_control.isEmpty() && !payload.value("output_id").toString().isEmpty() &&
            payload.value("output_id") == m_control.value("output_id") && payload.value("value").isDouble()) {
            auto control = m_control;
            control.insert("value", payload.value("value"));
            control.insert("is_muted", payload.value("is_muted"));
            observeVolume(control);
        }
        return;
    }
    if (type == "LinkedDeviceChanged" && payload.value("zone_ids").toArray().contains(m_zone)) {
        observeVolume(payload.value("volume_control").toObject());
        if (m_control.isEmpty())
            m_reloadZones.start();
        return;
    }
    const bool full = type == QStringLiteral("ZoneDiscovered");
    const bool updated = type == QStringLiteral("ZoneUpdated");
    const bool removed = type == QStringLiteral("ZoneRemoved");
    const bool nowPlaying = type == QStringLiteral("NowPlayingChanged");
    if (!full && !updated && !removed && !nowPlaying)
        return;
    const auto zone = full ? payload.value("zone").toObject() : payload;
    const auto id = zone.value("zone_id").toString();
    if (id.isEmpty())
        return;

    const auto name = zone.value(full ? "zone_name" : "display_name").toString();
    bool listChanged = removed;
    const auto bridge = m_bridge;
    if (removed && (id == m_zone || id == m_move.target))
        interruptMove();
    if (bridge != m_bridge)
        return;
    if (removed)
        m_seenNames.remove(id);
    if ((full || updated) && (!m_seenNames.contains(id) || m_seenNames.value(id) != name)) {
        m_seenNames.insert(id, name);
        listChanged = true;
    }
    if (listChanged && !m_reloadZones.isActive())
        m_reloadZones.start();
    if (removed) {
        drop(m_zoneReply); // An older list could otherwise reintroduce this room.
        const auto changed = m_zones.removeIf([&id](const QVariant &entry) {
            return entry.toMap().value("id").toString() == id;
        });
        if (id == m_zone)
            clearPlayback();
        if (changed && bridge == m_bridge)
            emit zonesChanged(m_zones);
        return;
    }
    if (id != m_zone)
        return;
    // A raw discovery can describe the streamer's level, not the linked amplifier.
    if (full && zone.value("volume_control").toObject() != m_control && !m_reloadZones.isActive())
        m_reloadZones.start();
    const auto state = zone.value("state").toString();
    if (full && !state.isEmpty()) {
        const auto item = zone.value("now_playing").toObject();
        drop(m_playbackReply);
        applyPlayback(item, state, item.value("image_key").toString());
    } else if (m_havePlayback && nowPlaying) {
        const auto currentState = m_track.value("state").toString();
        drop(m_playbackReply);
        applyPlayback(payload, currentState, payload.value("image_key").toString());
    } else if (m_havePlayback && updated && !state.isEmpty() && state != m_track.value("state").toString()) {
        QJsonObject item;
        for (const auto &key : itemFields)
            item.insert(key, m_track.value(key).toString());
        drop(m_playbackReply);
        applyPlayback(item, state, m_imageKey);
    } else if (!m_havePlayback && !m_playbackReply) {
        loadPlayback();
    }
}

void Music::loadZones() {
    m_reloadZones.stop();
    if (m_local)
        return loadRooms();
    if (m_base.isEmpty())
        return;
    // The same visible rooms as hifi_zones, with effective range, unit, step and output.
    drop(m_zoneReply);
    const auto req = request(endpoint(QStringLiteral("/zones")));
    watchReply(m_zoneReply.reply, m_network.get(req), readTimeoutMs, maxReplyBytes,
               [this](QNetworkReply *reply, QString error) {
        const auto bridge = m_bridge;
        const auto selection = m_selection;
        const auto data = QJsonDocument::fromJson(reply->readAll()).object().value("zones");
        if (!error.isEmpty() || !data.isArray()) {
            const bool hadZones = !m_zones.isEmpty();
            m_zones.clear();
            m_seenNames.clear();
            m_haveZones = false;
            clearPlayback();
            if (hadZones && bridge == m_bridge)
                emit zonesChanged({});
            if (bridge == m_bridge)
                emit failed(error.isEmpty() ? tr("Bridge returned an invalid zone list.") : error);
            return;
        }
        QVariantList zones;
        QJsonObject control;
        for (const auto &entry : data.toArray()) {
            const auto zone = entry.toObject();
            const auto id = zone.value("zone_id").toString();
            if (id.isEmpty())
                continue;
            zones.append(QVariantMap{{"id", id}, {"name", zone.value("zone_name").toString()}});
            if (id == m_zone)
                control = zone.value("volume_control").toObject();
        }
        if (!std::exchange(m_haveZones, true) || m_zones != zones) {
            m_zones = std::move(zones);
            emit zonesChanged(m_zones);
        }
        if (selection == m_selection)
            observeVolume(control, true);
    });
}

QVariantMap Music::volume() const {
    if (m_control.isEmpty())
        return {};
    auto result = m_control.toVariantMap();
    result.remove("output_id");
    result.insert("revision", m_volumeRevision);
    result.insert("pending", m_target.has_value());
    if (m_target)
        result.insert("value", *m_target);
    return result;
}

bool Music::resetVolume() {
    m_volumeDelay.stop();
    m_volumeReadback.stop();
    drop(m_volumeReply);
    m_target.reset();
    m_sent.reset();
    m_volumeSettlesAt = 0;
    return !std::exchange(m_control, {}).isEmpty();
}

void Music::observeVolume(QJsonObject control, bool readback) {
    if (!validVolume(control)) {
        if (resetVolume())
            emit volumeChanged();
        return;
    }
    // A new output or changed range invalidates every outstanding gesture.
    for (const auto *key : {"min", "max", "step", "scale", "output_id"}) {
        if (control.value(key) != m_control.value(key)) {
            resetVolume();
            break;
        }
    }
    const double level = control.value("value").toDouble();
    const double step = control.value("step").toDouble();
    bool confirmed = false;
    if (m_sent && !m_volumeReply) {
        if (m_local && readback) {
            const double delta = std::abs(m_volumeExpected - level);
            confirmed = delta <= step * 0.001 || (level != m_volumeFrom && delta < step / 2);
        } else if (!m_local && m_sent == m_target) {
            confirmed = std::abs(*m_sent - level) < step / 2 || (readback && !m_volumeReadback.isActive());
        }
    }
    if (control == m_control && !confirmed)
        return;
    const auto previous = m_target.value_or(m_control.value("value").toDouble());
    const bool first = m_control.isEmpty();
    m_control = std::move(control);
    if (confirmed) {
        m_volumeReadback.stop();
        m_volumeSettlesAt = 0;
        if (m_sent == m_target)
            m_target.reset();
        else
            m_volumeDelay.start();
        m_sent.reset();
    }
    if (first || previous != m_target.value_or(level))
        m_volumeRevision = newRevision();
    emit volumeChanged();
}

bool Music::setVolume(double value, const QString &revision) {
    if (!online() || m_zone.isEmpty() || m_control.isEmpty() ||
        revision != m_volumeRevision || !std::isfinite(value))
        return false;
    const double low = m_control.value("min").toDouble(), high = m_control.value("max").toDouble();
    const double step = m_control.value("step").toDouble();
    if (value < low || value > high)
        return false;
    if (value != high)
        value = std::clamp(low + std::round((value - low) / step) * step, low, high);
    const auto observed = m_control.value("value").toDouble();
    if (value == m_target.value_or(observed))
        return true;
    m_target = value;
    m_volumeRevision = newRevision();
    if (!m_sent && (value == observed || ((!m_local || (value != low && value != high)) &&
                                         std::abs(value - observed) < step / 2))) {
        m_target.reset();
        m_volumeDelay.stop();
    } else if (!m_local) {
        if (m_target != m_sent) {
            m_volumeReadback.stop();
            if (!m_volumeDelay.isActive())
                m_volumeDelay.start();
        } else if (!m_volumeReply) {
            m_volumeReadback.start(bridgeVolumeReadbackMs);
        }
    } else if (!m_sent && !m_volumeDelay.isActive()) {
        m_volumeDelay.start();
    }
    emit volumeChanged();
    return true;
}

void Music::sendVolume() {
    // One write in flight. Further presses replace the target, never abort/retry a write.
    if (!m_target || m_volumeReply || m_sent == m_target)
        return;
    const auto failedWrite = [this](const QString &error) {
        const bool hadVolume = resetVolume();
        const auto selection = m_selection;
        loadZones();
        if (hadVolume)
            emit volumeChanged();
        if (selection == m_selection)
            emit failed(tr("Volume change failed. %1").arg(error));
    };
    if (m_local) {
        // Never compute another relative write until the last level was read back.
        if (m_sent)
            return;
        const double step = m_control.value("step").toDouble();
        const double observed = m_control.value("value").toDouble();
        const double low = m_control.value("min").toDouble(), high = m_control.value("max").toDouble();
        const double distance = (*m_target - observed) / step;
        const double steps = *m_target == low || *m_target == high
            ? std::copysign(std::ceil(std::abs(distance)), distance) : std::round(distance);
        if (!steps) {
            m_target.reset();
            m_volumeRevision = newRevision();
            emit volumeChanged();
            return;
        }
        if (steps < std::numeric_limits<qint32>::min() || steps > std::numeric_limits<qint32>::max())
            return failedWrite(tr("The requested volume change is outside the player’s range."));
        // Some players quantize the native write differently from the UI step
        // (LMS rounds a 2.5% delta to an integer). Accept the changed level
        // within half a step, then use that actual level for any queued press.
        m_volumeFrom = observed;
        m_volumeExpected = std::clamp(observed + steps * step, low, high);
        m_sent = m_target;
        QJsonObject request{{"op", "volume"}, {"room", m_zone}, {"steps", qint64(steps)}, {"expectedVolume", observed}};
        if (m_control.contains("output_id"))
            request.insert("outputID", m_control.value("output_id"));
        op(m_volumeReply, std::move(request), 0, [this, failedWrite](QJsonValue, QString error) {
            if (!error.isEmpty())
                return failedWrite(error);
            m_volumeSettlesAt = m_roomsRequested + 1;
            m_volumeReadback.start(readTimeoutMs);
            loadZones();
        }, true);
        return;
    }
    m_sent = m_target;
    call(m_volumeReply, "hifi_control",
         {{"zone_id", m_zone}, {"action", "volume_set"}, {"value", *m_sent}}, readTimeoutMs,
         [this, failedWrite](QJsonValue, QString error, QString) {
        if (!error.isEmpty()) {
            failedWrite(error);
        } else if (m_sent != m_target) {
            if (!m_volumeDelay.isActive())
                sendVolume();
        } else if (std::abs(*m_sent - m_control.value("value").toDouble()) <
                   m_control.value("step").toDouble() / 2) {
            m_sent.reset();
            m_target.reset();
            emit volumeChanged();
        } else {
            m_volumeReadback.start(bridgeVolumeReadbackMs);
        }
    });
}

void Music::loadPlayback(bool refreshArtwork) {
    if (m_local)
        return loadZones();
    if (m_base.isEmpty() || m_zone.isEmpty())
        return;
    call(m_playbackReply, QStringLiteral("hifi_now_playing"), {{"zone_id", m_zone}}, readTimeoutMs,
         [this, refreshArtwork](QJsonValue data, QString error, QString code) {
             const auto selection = m_selection;
             if (!error.isEmpty()) {
                 if (code == QStringLiteral("unknown_target"))
                     applyPlayback({}, QStringLiteral("unknown"), QString());
                 if (selection == m_selection)
                     emit failed(error);
                 return;
             }
             const auto item = data.toObject();
             const auto state = item.value("state").toString();
             if (item.value("zone_id").toString() != m_zone || state.isEmpty()) {
                 emit failed(tr("Bridge returned invalid playback state for the pinned zone."));
                 return;
             }
             applyPlayback(item, state, std::nullopt, refreshArtwork);
         });
}

void Music::applyPlayback(const QJsonObject &item, const QString &state, std::optional<QString> imageKey,
                          bool refreshArtwork, bool touched, bool recordingChanged) {
    bool musicChanged = false;
    for (const auto &key : itemFields) {
        auto value = item.value(key).toString();
        if (value != m_track.value(key).toString()) {
            m_track.insert(key, std::move(value));
            musicChanged = true;
        }
    }
    const bool stateChanged = state != m_track.value("state").toString();
    const bool steer = m_havePlayback && (musicChanged || stateChanged);
    m_havePlayback = true;
    if (stateChanged)
        m_track.insert("state", state);
    const bool keyChanged = imageKey && m_imageKey && imageKey != m_imageKey;
    const bool learnedKey = imageKey && !m_imageKey;
    const bool newItem = musicChanged || keyChanged || recordingChanged;
    if (newItem)
        m_track.insert("recordingRevision", hasMusic(m_track) ? newRevision() : QString());
    if (newItem || stateChanged)
        drop(m_queueReply);
    const bool hadQueue = newItem && resetQueue();
    const bool hadDetails = newItem && clearDetails();
    const bool clearArt =
        ((musicChanged && !imageKey) || keyChanged || (learnedKey && imageKey->isEmpty())) &&
        !m_track.value("art").toString().isEmpty();
    if (clearArt)
        m_track.insert("art", QString());
    if (imageKey || musicChanged)
        m_imageKey = std::move(imageKey);
    if (keyChanged || learnedKey || refreshArtwork || (!m_local && musicChanged))
        loadArtwork();

    const auto selection = m_selection;
    if (hadDetails)
        emit detailsChanged({});
    if ((newItem || stateChanged || clearArt || touched) && selection == m_selection)
        emit trackChanged(m_track);
    if (hadQueue && selection == m_selection)
        emit queueChanged();
    if (steer && selection == m_selection)
        emit playbackChanged();
}

void Music::loadArtwork() {
    drop(m_artReply);
    if (m_imageKey ? m_imageKey->isEmpty() : !hasMusic(m_track))
        return;
    if (m_local) {
        // Every local room snapshot names its artwork; no key means no artwork yet.
        if (!m_imageKey)
            return;
        op(m_artReply, {{"op", "artwork"}, {"room", m_zone}, {"key", *m_imageKey}}, readTimeoutMs,
           [this](QJsonValue data, QString error) {
               if (!error.isEmpty()) {
                   emit failed(tr("Artwork: %1").arg(error));
                   return;
               }
               // Null: the room moved on from this key (its new item already cleared
               // the art), or the source has no usable image.
               const auto encoded = data.toString().toLatin1();
               const auto type = MusicLocal::imageType(QByteArray::fromBase64(encoded));
               if (type.isEmpty())
                   return;
               const auto art = QString::fromLatin1("data:" + type + ";base64," + encoded);
               if (art != m_track.value("art").toString()) {
                   m_track.insert("art", art);
                   emit trackChanged(m_track);
               }
           });
        return;
    }

    // A Roon key identifies the image even if playback advances before the GET is read.
    const bool keyed = m_imageKey && m_zone.startsWith(QStringLiteral("roon:"));
    QUrl url = endpoint(keyed ? QStringLiteral("/roon/image") : QStringLiteral("/now_playing/image"));
    QUrlQuery query;
    query.addQueryItem(keyed ? QStringLiteral("image_key") : QStringLiteral("zone_id"),
                       QString::fromLatin1(QUrl::toPercentEncoding(keyed ? *m_imageKey : m_zone)));
    query.addQueryItem(QStringLiteral("width"), QStringLiteral("512"));
    query.addQueryItem(QStringLiteral("height"), QStringLiteral("512"));
    url.setQuery(query);
    auto req = request(url);
    req.setRawHeader("Accept", "image/*");
    watchReply(m_artReply.reply, m_network.get(req), readTimeoutMs, maxReplyBytes,
               [this](QNetworkReply *reply, QString error) {
                   if (!error.isEmpty()) {
                       emit failed(tr("Artwork: %1").arg(error));
                       return;
                   }
                   const auto type = mediaType(reply);
                   const auto body = reply->readAll();
                   if (body.isEmpty() || !type.startsWith("image/")) {
                       emit failed(tr("Bridge returned invalid artwork."));
                       return;
                   }
                   // UHC's non-cacheable SVG is a placeholder, not album art.
                   const auto art = type == "image/svg+xml" && reply->rawHeader("Cache-Control") == "no-store"
                                        ? QString()
                                        : QString::fromLatin1("data:" + type + ";base64," + body.toBase64());
                   if (art != m_track.value("art").toString()) {
                       m_track.insert("art", art);
                       emit trackChanged(m_track);
                   }
               });
}

void Music::details() {
    if (!online() || m_zone.isEmpty() || !hasMusic(m_track)) {
        emit failed(tr("Select a zone with music before requesting details."));
        return;
    }
    if (m_nativeReply || m_cloudReply)
        return;
    m_nativeDetails.clear();
    m_cloudDetails.clear();
    m_sources.clear();
    m_lyrics.clear();
    m_detailsVisible = true;
    if (m_local) {
        // The engine matches Roon's native graph to the room's recording and
        // refuses when the track advances during the read.
        op(m_nativeReply, {{"op", "details"}, {"room", m_zone}}, detailsTimeoutMs,
           [this](QJsonValue data, QString error) {
               const auto view = data.toObject();
               const auto track = view.value("track").toObject();
               const auto identity = recordingGuard(track);
               // Native enrichment can supply a duration the room did not know.
               auto expected = m_recording;
               if (!expected.contains("duration"))
                   expected.insert("duration", identity.value("duration"));
               if (error.isEmpty() && !identity.isEmpty() && identity == expected) {
                   const auto facts = Facts::native(view);
                   if (!facts.isEmpty())
                       m_nativeDetails = facts;
                   const auto words = view.value("lyrics").toObject();
                   if (!words.isEmpty())
                       m_lyrics = Lyrics::display(words);
                   const auto at = m_track.value("positionAt").toLongLong();
                   if (!m_lyrics.isEmpty() && at) {
                       const bool playing = m_track.value("state").toString() == "playing";
                       const auto elapsed = playing ? QDateTime::currentMSecsSinceEpoch() - at : 0;
                       m_lyrics.insert("positionMs",
                                       qRound64(m_track.value("position").toDouble() * 1000) + elapsed);
                   }
               }
               publishDetails();
           });
    } else {
        readBridgeDetails();
    }
    call(m_cloudReply, QStringLiteral("hifi_music_details"), {{"zone_id", m_zone}, {"language", "en"}},
         detailsTimeoutMs, [this](QJsonValue data, QString error, QString) {
             const auto context = data.toObject();
             const auto cloud = context.value("details").toObject();
             const auto identity = context.value("identity").toObject();
             if (error.isEmpty() && context.value("zone_id").toString() == m_zone &&
                 !identity.isEmpty() && matchesMusic(identity, m_track) &&
                 !cloud.value("status").toString().isEmpty()) {
                 m_cloudDetails = Facts::cloud(cloud);
                 m_sources = Facts::sources(cloud);
                 if (m_nativeDetails.isEmpty() && identity.value("duration_ms").toDouble() > 0)
                     m_nativeDetails = Facts::native({{"duration_seconds", identity.value("duration_ms").toDouble() / 1000}});
             }
             publishDetails();
         });
    publishDetails();
}

void Music::readBridgeDetails() {
    const auto readDetails = [this](bool extended) {
        QJsonObject args{{"zone_id", m_zone}};
        if (extended)
            args.insert("extended", true);
        call(m_nativeReply, QStringLiteral("hifi_now_playing"), std::move(args), detailsTimeoutMs,
             [this](QJsonValue data, QString error, QString) {
                 const auto item = data.toObject();
                 const auto lines = item.value("three_line").toObject();
                 const QJsonObject recording{
                     {"title", item.value("title").toString(lines.value("line1").toString())},
                     {"artist", item.value("artist").toString(lines.value("line2").toString())},
                     {"album", item.value("album").toString(lines.value("line3").toString())}};
                 if (error.isEmpty() && item.value("zone_id").toString(m_zone) == m_zone &&
                     matchesMusic(recording, m_track)) {
                     const auto facts = Facts::native(item);
                     if (!facts.isEmpty())
                         m_nativeDetails = facts;
                     const auto words = item.value("lyrics").toObject();
                     if (!words.isEmpty())
                         m_lyrics = Lyrics::display(words);
                     if (!m_lyrics.isEmpty() && item.value("seek_position").isDouble())
                         m_lyrics.insert("positionMs", qRound64(item.value("seek_position").toDouble() * 1000));
                 }
                 publishDetails();
             });
    };
    call(m_nativeReply, QStringLiteral("hifi_capabilities"), {{"zone_id", m_zone}}, readTimeoutMs,
         [this, readDetails](QJsonValue data, QString error, QString) {
             if (error.isEmpty()) {
                 for (const auto &entry : data.toObject().value("zones").toArray()) {
                     const auto zone = entry.toObject();
                     if (zone.value("zone_id").toString() == m_zone) {
                         const auto actions = zone.value("music_actions").toObject();
                         readDetails(actions.value("hifi_now_playing").toArray().contains("extended"));
                         return;
                     }
                 }
             }
             readDetails(false);
         });
}

bool Music::clearDetails() {
    drop(m_nativeReply);
    drop(m_cloudReply);
    m_nativeDetails.clear();
    m_cloudDetails.clear();
    m_sources.clear();
    m_lyrics.clear();
    return std::exchange(m_detailsVisible, false);
}

void Music::publishDetails() {
    QStringList sections{m_nativeDetails, m_cloudDetails};
    sections.removeAll(QString());
    emit detailsChanged(sections.join("\n\n"));
}

void Music::clearPlayback() {
    if (m_roomWriteCancelled)
        std::exchange(m_roomWriteCancelled, {})->store(true);
    const bool hadMove = !m_move.target.isEmpty();
    cancelMove();
    const bool hadQueue = resetQueue();
    const bool hadVolume = resetVolume();
    drop(m_playbackReply);
    drop(m_artReply);
    drop(m_queueReply);
    drop(m_historyReply);
    drop(m_transportReply);
    m_havePlayback = false;
    m_imageKey.reset();
    m_recording = {};
    m_positionSample.reset();
    const auto blank = blankTrack();
    const bool changed = m_track != blank;
    m_track = blank;
    const auto selection = m_selection;
    if (clearDetails())
        emit detailsChanged({});
    if (changed && selection == m_selection)
        emit trackChanged(m_track);
    if (hadQueue && selection == m_selection)
        emit queueChanged();
    if (hadVolume && selection == m_selection)
        emit volumeChanged();
    if (hadMove && selection == m_selection)
        emit moveFinished({}, tr("Connection interrupted. Check both rooms before trying again."));
}

QVariantMap Music::blankTrack() const {
    // A bridge refuses what its player can't do, and reports no position to seek
    // from. Local rooms state their own capabilities in each snapshot.
    const bool bridge = !m_local && !m_base.isEmpty();
    return {{"title", QString()}, {"artist", QString()}, {"album", QString()}, {"art", QString()},
            {"state", QString()}, {"duration", 0.0}, {"position", 0.0}, {"positionAt", qint64(0)},
            {"recordingRevision", QString()},
            {"canSeek", false}, {"canSkip", bridge}, {"canSearch", bridge}, {"canQueue", bridge},
            {"canReadQueue", bridge}};
}

void Music::loadRooms() {
    if (!online())
        return;
    // Never abandon a read for a newer one: under a steady stream of changes no
    // reply would land. One more read after this covers everything since.
    if (m_zoneReply) {
        m_roomsAgain = true;
        return;
    }
    m_roomPoll.stop();
    m_roomsAgain = false;
    const auto requested = ++m_roomsRequested;
    const auto bridge = m_bridge;
    const auto selection = m_selection;
    op(m_zoneReply, {{"op", "rooms"}}, 0, [this, requested, bridge, selection](QJsonValue data, QString error) {
        if (selection == m_selection) {
            if (error.isEmpty() && !data.isArray())
                error = tr("The player engine returned an invalid room list.");
            if (!error.isEmpty()) {
                const bool hadVolume = resetVolume();
                const bool report = std::exchange(m_roomsError, error) != error;
                if (hadVolume)
                    emit volumeChanged();
                if (report && selection == m_selection)
                    emit failed(error);
            } else {
                m_roomsError.clear();
                applyRooms(data.toArray(), m_volumeSettlesAt && requested >= m_volumeSettlesAt);
            }
        }
        if (bridge != m_bridge || m_zoneReply)
            return;
        if (std::exchange(m_roomsAgain, false))
            loadZones();
        else
            m_roomPoll.start();
    });
}

void Music::applyRooms(const QJsonArray &rooms, bool readback) {
    QVariantList zones;
    QJsonObject room, hqPlayer;
    bool target = false;
    for (const auto &entry : rooms) {
        const auto row = entry.toObject();
        const auto id = row.value("id").toString();
        if (id.isEmpty())
            continue;
        QVariantMap zone{{"id", id}, {"name", row.value("name").toString()}};
        if (const auto hqpTarget = row.value("hqpTarget").toString(); !hqpTarget.isEmpty())
            zone.insert("hqpTarget", hqpTarget);
        zones.append(std::move(zone));
        if (id == m_zone)
            room = row;
        if (hqPlayer.isEmpty() && id.startsWith(QLatin1String("hqplayer:")))
            hqPlayer = row;
        target |= id == m_move.target;
    }
    const auto bridge = m_bridge;
    const auto selection = m_selection;
    if (!m_move.target.isEmpty() && (room.isEmpty() || !target))
        interruptMove();
    if (bridge != m_bridge || selection != m_selection)
        return;
    if (!std::exchange(m_haveZones, true) || m_zones != zones) {
        m_zones = std::move(zones);
        emit zonesChanged(m_zones);
    }
    if (bridge != m_bridge || selection != m_selection)
        return;
    if (!hqPlayer.isEmpty())
        emit hqPlayerSampled(hqPlayer);
    if (bridge != m_bridge || selection != m_selection)
        return;
    if (room.isEmpty()) {
        if (!m_zone.isEmpty())
            clearPlayback();
        return;
    }
    observeVolume(MusicLocal::volumeControl(room), readback);
    if (bridge != m_bridge || selection != m_selection || m_zone.isEmpty())
        return;

    const auto current = room.value("current").toObject();
    auto recording = recordingGuard(current);
    const bool recordingChanged = m_recording != recording;
    if (recordingChanged)
        m_recording = std::move(recording);
    auto state = room.value("state").toString();
    if (state.isEmpty())
        state = room.value("playing").toBool() ? QStringLiteral("playing")
                : current.isEmpty()            ? QStringLiteral("stopped")
                                               : QStringLiteral("paused");
    const bool sameItem = !recordingChanged && state == m_track.value("state").toString();
    const bool touched = applyRoom(room, current, sameItem);
    applyPlayback(current, state, current.value("artworkKey").toString(), false, touched, recordingChanged);
}

bool Music::applyRoom(const QJsonObject &room, const QJsonObject &current, bool sameItem) {
    bool touched = false;
    const auto update = [this, &touched](const QString &key, QVariant value) {
        if (m_track.value(key) != value) {
            m_track.insert(key, std::move(value));
            touched = true;
        }
    };
    const double duration = std::max(0.0, current.value("duration").toDouble());
    const auto sample = room.value("seekPosition");
    const bool timed = !current.isEmpty() && sample.isDouble();
    update("duration", duration);
    update("canSeek", timed && duration > 0 && room.value("canSeek").toBool());
    for (const auto *key : {"canSkip", "canSearch", "canQueue", "canReadQueue"})
        update(key, room.value(key).toBool());
    if (!timed) {
        m_positionSample.reset();
        update("position", 0.0);
        update("positionAt", qint64(0));
        return touched;
    }

    const double observed = std::clamp(sample.toDouble(), 0.0,
                                       duration > 0 ? duration : std::numeric_limits<double>::max());
    // Polls can repeat one cached sample. Don't rewind the interpolated
    // clock unless the provider has supplied a new position or track/state.
    if (sameItem && m_positionSample == observed)
        return touched;
    const auto now = QDateTime::currentMSecsSinceEpoch();
    const auto at = m_track.value("positionAt").toLongLong();
    const bool playing = m_track.value("state").toString() == QStringLiteral("playing");
    const double expected = m_track.value("position").toDouble() + (playing && at ? (now - at) / 1000.0 : 0);
    if (!sameItem || !m_positionSample || !playing || std::abs(observed - expected) > 1.5) {
        update("position", observed);
        update("positionAt", now);
    }
    m_positionSample = observed;
    return touched;
}
