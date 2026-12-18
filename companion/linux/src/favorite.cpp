#include "favorite.h"
#include <QUuid>
#include <utility>

Favorite::Favorite(Embedded *engine)
    : m_call([this, engine](QJsonObject request, Embedded::Reply reply, auto cancelled) {
        engine->submit(std::move(request), this, std::move(reply), std::move(cancelled));
    }) {}

Favorite::Favorite(Call call) : m_call(std::move(call)) {}

Favorite::~Favorite() {
    if (m_pending)
        m_pending->store(true);
}

void Favorite::select(QString room, const QString &trackRevision, const QJsonObject &track,
                      const QString &libraryStatus, QString profile) {
    const bool roon = room.startsWith("roon:") && libraryStatus == "ready";
    if (trackRevision.isEmpty() || (!roon && !room.startsWith("lms:")))
        room.clear();
    if (!roon || room.isEmpty())
        profile.clear();
    if (room == m_room && trackRevision == m_trackRevision && profile == m_profile)
        return;
    if (m_pending)
        std::exchange(m_pending, {})->store(true);
    m_room = std::move(room);
    m_profile = std::move(profile);
    m_resolved.clear();
    m_error.clear();
    m_liked = false;
    m_revision = trackRevision;
    m_trackRevision = trackRevision;
    if (m_room.isEmpty()) {
        m_provider.clear();
        m_track = {};
        return;
    }
    m_track = track;
    m_provider = roon ? QStringLiteral("Roon") : QStringLiteral("LMS");
    send(std::nullopt);
}

void Favorite::refresh() {
    if (!pending() && !m_provider.isEmpty()) {
        send(std::nullopt);
        emit changed();
    }
}

bool Favorite::setLiked(bool desired, const QString &revision) {
    if (revision != m_revision || m_provider.isEmpty() || pending() || !m_error.isEmpty() || desired == m_liked)
        return false;
    send(desired);
    emit changed();
    return true;
}

void Favorite::send(std::optional<bool> desired) {
    m_revision = QUuid::createUuid().toString(QUuid::Id128);
    m_error.clear();
    m_pending = std::make_shared<std::atomic_bool>(false);
    QJsonObject request{{"op", "favoriteCurrent"}, {"room", m_room}, {"track", m_track},
                        {"action", !desired ? "status" : *desired ? "add" : "remove"}};
    // When status resolved the only available listener, pin writes to that
    // exact listener even if the server's list changes before the click.
    const auto profile = desired ? m_resolved : m_profile;
    if (m_provider == "Roon")
        request["profile"] = profile;
    m_call(std::move(request), [this, desired, profile, cancelled = m_pending](QJsonValue data, QString error) {
        if (cancelled->load())
            return;
        m_pending.reset();
        const auto value = data["favorite"];
        const auto listener = data["profile"].toString();
        if (!desired && m_provider == "LMS" && error == "LMS Favorites only supports local tracks.") {
            // Only a status read can establish this stream is DJ-only. Never
            // turn a failed or uncertain write into a successful local vote.
            m_provider.clear();
        } else if (!error.isEmpty()) {
            m_error = std::move(error);
        } else if (data["banned"].toBool()) {
            m_error = tr("This track is banned in Roon.");
        } else if (!value.isBool() || (desired && value.toBool() != *desired) ||
                   (m_provider == "Roon" && (listener.isEmpty() || (!profile.isEmpty() && profile != listener)))) {
            m_error = tr("Couldn’t confirm %1 Favorites. Refresh and try again.").arg(m_provider);
        } else {
            m_resolved = listener;
            m_liked = value.toBool();
            if (desired)
                emit confirmed(m_liked);
        }
        emit changed();
    }, m_pending);
}
