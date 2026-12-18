#include <libsoup/soup.h>
#include "remote.h"
#include "backend.h"
#include <QCryptographicHash>
#include <QFile>
#include <QDateTime>
#include <QStandardPaths>
#include <QJsonDocument>
#include <QUuid>

namespace {
struct PlayerRelease {
    struct Asset {
        const char *route, *resource, *type;
        QByteArray body;
    };
    Asset assets[4] = {
        {"/", ":/web/index.html", "text/html; charset=utf-8", {}},
        {"/player.css", ":/web/player.css", "text/css", {}},
        {"/player.js", ":/web/player.js", "text/javascript", {}},
        {"/update.js", ":/web/update.js", "text/javascript", {}},
    };
    QByteArray build;
};

const PlayerRelease &playerRelease() {
    static const auto release = [] {
        PlayerRelease result;
        QCryptographicHash hash(QCryptographicHash::Sha256);
        for (auto &asset : result.assets) {
            QFile file(QString::fromLatin1(asset.resource));
            if (!file.open(QIODevice::ReadOnly)) {
                qWarning() << file.fileName() << file.errorString();
                return PlayerRelease{};
            }
            asset.body = file.readAll();
            hash.addData(QByteArray::number(asset.body.size()) + ':');
            hash.addData(asset.body);
        }
        result.build = hash.result().toHex();
        result.assets[0].body.replace("@BUILD@", result.build);
        return result;
    }();
    return release;
}

struct Remote {
    Backend &dj;
    QByteArray user, host;
    QString revision = QUuid::createUuid().toString(QUuid::Id128);
};

void respond(SoupServerMessage *msg, int status, const QByteArray &body = {}, const char *type = "application/json") {
    soup_server_message_set_status(msg, status, nullptr);
    if (!body.isEmpty())
        soup_server_message_set_response(msg, type, SOUP_MEMORY_COPY, body.constData(), body.size());
}

void handle(SoupServer *, SoupServerMessage *msg, const char *path, GHashTable *query, gpointer data) {
    auto &remote = *static_cast<Remote *>(data);
    auto &dj = remote.dj;
    auto *headers = soup_server_message_get_request_headers(msg);
    auto header = [headers](const char *name) { return QByteArray(soup_message_headers_get_list(headers, name)); };
    auto *out = soup_server_message_get_response_headers(msg);
    soup_message_headers_append(out, "Cache-Control", "no-store");
    soup_message_headers_append(out, "X-Content-Type-Options", "nosniff");
    soup_message_headers_append(out, "Content-Security-Policy", "default-src 'self'; img-src data:; frame-ancestors 'none'; base-uri 'none'; object-src 'none'");
    if (header("Host") != remote.host || header("Tailscale-User-Login") != remote.user)
        return respond(msg, 403);
    const QByteArray method(soup_server_message_get_method(msg));
    const QByteArray route(path);
    const auto &release = playerRelease();
    if (method == "GET" && route != "/state") {
        for (const auto &asset : release.assets)
            if (route == asset.route) return respond(msg, 200, asset.body, asset.type);
        return respond(msg, 404);
    }
    if (method == "POST" && route == "/action") {
        if (header("Origin") != "https://" + remote.host || header("Content-Type") != "application/json")
            return respond(msg, 403);
        auto *body = soup_server_message_get_request_body(msg);
        auto request = QJsonDocument::fromJson(QByteArray::fromRawData(body->data, body->length)).object();
        auto action = request.value("action").toString();
        auto value = request.value("value").toString();
        if (!request.value("zoneId").isString() || request.value("zoneId").toString() != dj.property("zoneId").toString())
            return respond(msg, 409, R"({"error":"Room changed. Check the selected room."})");
        if (dj.property("busy").toBool() && action != "pause" && action != "volume" && action != "like" &&
            action != "queue" && action != "next" && action != "details" && action != "cancel" && action != "end")
            return respond(msg, 409, R"({"error":"DJ is busy."})");
        if ((action == "profile" || action == "undo") && request.value("previous") != dj.property("profile").toString())
            return respond(msg, 409, R"({"error":"Taste changed elsewhere. Copy your draft and reopen Taste."})");
        if (action == "voice") {
            auto decoded = QByteArray::fromBase64Encoding(value.toLatin1(), QByteArray::AbortOnBase64DecodingErrors);
            if (!decoded || decoded.decoded.isEmpty() || decoded.decoded.size() > Voice::maxBytes)
                return respond(msg, 400, R"({"error":"Invalid recording. Try again."})");
            if (!dj.submitVoice(std::move(decoded.decoded)))
                return respond(msg, 409, R"({"error":"Check sign-in and room before recording."})");
        } else if (action == "zone") {
            dj.selectZone(value);
            if (dj.property("zoneId").toString() != value)
                return respond(msg, 409, R"({"error":"Room is no longer available."})");
        } else if (action == "send" && !value.trimmed().isEmpty()) {
            if (!dj.send(value))
                return respond(msg, 409, R"({"error":"Check sign-in and room before sending."})");
        } else if (action == "queue") {
            dj.readQueue();
        } else if (action == "ask" || action == "next" || action == "like") {
            const auto revision = request.value("trackRevision").toString();
            const auto desired = request.value("value");
            if (action == "like" && !desired.isBool())
                return respond(msg, 400, R"({"error":"Choose Like or Unlike."})");
            const bool ok = action == "ask" ? dj.ask(value, revision)
                          : action == "next" ? dj.nextTrack(revision)
                          : dj.setLiked(desired.toBool(), revision);
            if (!ok)
                return respond(msg, 409, R"({"error":"Check the current track and try again."})");
        } else if (action == "volume") {
            const auto level = request.value("value");
            if (!level.isDouble() || !dj.setVolume(level.toDouble(), request.value("volumeRevision").toString()))
                return respond(msg, 409, R"({"error":"Volume changed. Check the room and level."})");
        } else if (action == "pause" || action == "play") {
            if (!dj.transport(action))
                return respond(msg, 409, R"({"error":"Playback changed. Check the current state."})");
        }
        else if (action == "cancel") dj.cancel();
        else if (action == "end") dj.endSession();
        else if (action == "details") dj.details();
        else if (action == "interview") {
            if (dj.property("active").toBool() || dj.companion()->active())
                return respond(msg, 409, R"({"error":"End DJ steering before changing taste."})");
            dj.interview();
        } else if (action == "taste") {
            if (!dj.interviewing() || request.value("tasteRevision").toString() != dj.tasteStep().value("revision").toString())
                return respond(msg, 409, R"({"error":"Choices changed elsewhere. Check this step again."})");
            if (!dj.answerTaste(value, request.value("choice").toString())) {
                const auto message = dj.property("status").toString();
                return respond(msg, 400, QJsonDocument(QJsonObject{{"error", message.isEmpty()
                    ? QStringLiteral("Add one name at a time.") : message}}).toJson());
            }
        }
        else if (action == "skip") dj.skip();
        else if (action == "profile" && request.value("value").isString()) {
            if (!dj.saveProfile(value)) return respond(msg, 400, R"({"error":"Profile not saved."})");
        } else if (action == "undo") dj.undo();
        else if (action == "refresh") dj.refresh();
        else return respond(msg, 400);
    } else if (method != "GET" || route != "/state") return respond(msg, 405);
    soup_message_headers_append(out, "X-Player-Build", release.build.constData());
    if (method == "GET" && query &&
        remote.revision == QString::fromUtf8(static_cast<char *>(g_hash_table_lookup(query, "since"))))
        return respond(msg, 204);
    QJsonObject state{{"revision", remote.revision}};
    for (const auto *key : {"zoneId", "zones", "signedIn", "busy", "active", "profile", "conversation", "status",
                            "track", "trackRevision", "canNext", "canLike", "liked", "queue",
                            "likeProvider", "likeRevision", "likePending", "likeError",
                            "transportAction", "volume", "canUndo", "detailsText", "detailsLoading",
                            "detailSources", "lyrics", "interviewMode", "interviewed", "tasteStep"})
        state.insert(key, QJsonValue::fromVariant(dj.property(key)));
    state.insert("active", state.value("active").toBool() || dj.companion()->active());
    respond(msg, 200, QJsonDocument(state).toJson(QJsonDocument::Compact));
}
}

bool startRemote(Backend &dj) {
    // Tailscale Serve injects the identity header. Never trust it on a LAN listener.
    const auto host = qgetenv("HIPHIDJ_REMOTE_HOST");
    const auto user = qgetenv("HIPHIDJ_REMOTE_USER");
    if (host.isEmpty() || user.isEmpty() || playerRelease().build.isEmpty()) return false;
    auto *server = soup_server_new(nullptr, nullptr);
    GError *error = nullptr;
    if (!soup_server_listen_local(server, 17891, SOUP_SERVER_LISTEN_IPV4_ONLY, &error)) {
        qWarning() << error->message;
        g_error_free(error);
        g_object_unref(server);
        return false;
    }
    // A controlled upgrade can hand off an idle conversation once. A normal
    // launch never resumes steering from the persistent profile.
    QFile handoff(QStandardPaths::writableLocation(QStandardPaths::RuntimeLocation) + "/hiphidj-handoff.json");
    if (handoff.open(QIODevice::ReadOnly)) {
        const auto saved = QJsonDocument::fromJson(handoff.readAll()).object();
        const auto age = QDateTime::currentSecsSinceEpoch() - saved.value("at").toInteger();
        if (handoff.remove() && age >= 0 && age <= 30 && !saved.value("zoneId").toString().isEmpty() &&
            saved.value("zoneId").toString() == dj.property("zoneId").toString()) {
            dj.setProperty("conversation", saved.value("conversation").toString());
            // A restart cannot restore the in-memory queue lease. Keep the
            // conversation, never re-arm writes from a saved playing flag.
        }
    }
    auto *remote = new Remote{dj, user, host};
    QObject::connect(&dj, &Backend::changed, &dj, [remote] { remote->revision = QUuid::createUuid().toString(QUuid::Id128); });
    soup_server_add_early_handler(server, nullptr, [](SoupServer *, SoupServerMessage *msg, const char *, GHashTable *, gpointer) {
        auto *h = soup_server_message_get_request_headers(msg);
        if (soup_message_headers_get_encoding(h) == SOUP_ENCODING_CHUNKED || soup_message_headers_get_content_length(h) > Voice::maxBytes * 4 / 3 + 4096)
            respond(msg, 413);
    }, nullptr, nullptr);
    soup_server_add_handler(server, nullptr, handle, remote, [](gpointer p) { delete static_cast<Remote *>(p); });
    QObject::connect(&dj, &QObject::destroyed, [server] {
        soup_server_disconnect(server);
        g_object_unref(server);
    });
    return true;
}
