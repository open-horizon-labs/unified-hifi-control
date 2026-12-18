#include "companion.h"
#include "music.h"
#include <QJsonArray>
#include <QPointer>
#include <QSet>
#include <algorithm>
#include <utility>

void Companion::resetSelections() {
    if (m_roomCancelled)
        std::exchange(m_roomCancelled, {})->store(true);
    ++m_scope;
    m_active = m_performing = m_previewing = m_observing = m_observeAgain = false;
    m_catalogPending = m_bridgeSending = false;
    m_confirmation.clear();
    m_history.clear();
    m_profile.clear();
    m_profiles.clear();
    resetLibrarySelection();
    m_preview.clear();
    m_diagnostics.clear();
}

void Companion::resetLibrarySelection() {
    m_shelf.clear();
    m_query.clear();
    m_marks.clear();
    m_albums.clear();
    m_next = -1;
}

void Companion::pin(QString room) {
    if (room == m_room)
        return;
    drainNative();
    m_room = std::move(room);
    resetSelections();
    if (m_switching)
        return;
    if (m_roomRequest) {
        ++m_request;
        finish(tr("The selected room changed. Try again."));
    } else {
        if (!busy())
            m_notice.clear();
        emit changed();
    }
}

void Companion::callRoom(QJsonObject request, Embedded::Reply callback) {
    if (!m_roomCancelled)
        m_roomCancelled = std::make_shared<std::atomic_bool>(false);
    m_engine->submit(std::move(request), this, std::move(callback), m_roomCancelled);
}

void Companion::loadHistory(QVariantMap filters) {
    if (busy())
        return;
    auto request = QJsonObject::fromVariantMap(filters);
    request["op"] = "journal";
    const auto room = request.value("room").toString();
    if (room.isEmpty())
        request.remove("room");
    else if (room != m_room) {
        const auto id = begin(true);
        if (id == m_request)
            finish(tr("The selected room changed. Try again."));
        return;
    }
    execute(request, [this](QJsonValue value) { m_history = value.toVariant().toList(); });
}

void Companion::clearHistory() {
    if (!running() || m_switching || (busy() && !m_roomRequest))
        return;
    // End before invalidating the room work: the native end must follow a
    // dispatched refill, while queued searches and their previews go stale.
    drainNative();
    if (m_roomCancelled)
        std::exchange(m_roomCancelled, {})->store(true);
    ++m_scope;
    m_performing = m_previewing = m_observing = m_observeAgain = m_catalogPending = false;
    m_preview.clear();
    m_marks.clear();
    const auto id = begin();
    if (id != m_request)
        return;
    afterDrain([this, id](QString error) {
        if (id != m_request)
            return;
        if (!error.isEmpty())
            return finish(error);
        m_engine->call({{"op", "clearJournal"}}, this, [this, id](QJsonValue, QString clearError) {
            if (id != m_request)
                return;
            if (clearError.isEmpty())
                m_history.clear();
            finish(std::move(clearError));
        });
    });
}

void Companion::feedback(QString vote, QVariantMap track) {
    if (!running() || m_switching || m_room.isEmpty())
        return;
    callRoom({{"op", "feedback"}, {"room", m_room}, {"feedback", vote},
              {"track", QJsonObject::fromVariantMap(track)}},
             [this, scope = m_scope](QJsonValue, QString error) {
        if (scope == m_scope && !error.isEmpty())
            emit message(error);
    });
}

bool Companion::libraryReady() const {
    return m_library == "ready" || m_library == "readOnly";
}

void Companion::loadProfiles() {
    if (busy() || !running() || !libraryReady() || !m_room.startsWith("roon:"))
        return;
    execute({{"op", "profiles"}, {"room", m_room}}, [this](QJsonValue value) {
        if (!libraryReady())
            return;
        m_profiles = value.toVariant().toList();
        const auto saved = m_config.value("listener").toString();
        QString selected;
        for (const auto &profile : std::as_const(m_profiles)) {
            const auto id = profile.toMap().value("id").toString();
            if ((saved.isEmpty() && m_profiles.size() == 1) || saved == id) {
                selected = id;
                break;
            }
        }
        if (selected != m_profile) {
            m_profile = std::move(selected);
            resetLibrarySelection();
        }
    });
}

void Companion::selectProfile(QString id) {
    if (busy() || !libraryReady() || id.isEmpty() || id == m_profile)
        return;
    for (const auto &profile : std::as_const(m_profiles)) {
        if (profile.toMap().value("id") != id)
            continue;
        const auto select = [this, id, scope = m_scope](QJsonValue) {
            if (scope == m_scope && libraryReady()) {
                m_profile = id;
                resetLibrarySelection();
            }
            m_config["listener"] = id;
            if (!persist(m_config))
                emit message(tr("Couldn’t save the selected listener."));
        };
        const auto directID = m_connection.value("directID").toString();
        if (m_connection.value("state") == "authorizing" && !directID.isEmpty()
            && m_connection.value("direct") != "available") {
            execute({{"op", "directRoonListener"}, {"directID", directID}, {"listener", id}}, select);
        } else {
            select({});
            emit changed();
        }
        return;
    }
}

void Companion::browse(QString shelf, QString query, bool more) {
    if (m_profile.isEmpty() || !running() || !libraryReady() || busy())
        return;
    if (more) {
        if (shelf != m_shelf || query != m_query || !hasMore())
            return;
    } else {
        resetLibrarySelection();
        m_shelf = shelf;
        m_query = query;
    }
    QJsonObject request{{"room", m_room}, {"profile", m_profile}};
    if (shelf == "catalog") {
        request["op"] = "catalog";
        request["query"] = query;
    } else {
        request["op"] = "albums";
        request["shelf"] = shelf;
        request["offset"] = more ? m_next : 0;
    }
    execute(request, [this, profile = m_profile](QJsonValue data) {
        if (!libraryReady() || m_profile != profile)
            return;
        m_albums.append(data["items"].toVariant().toList());
        m_next = data["next"].toInteger(-1);
    });
}

bool Companion::currentAlbum(const QString &id) const {
    return libraryReady() && !m_profile.isEmpty()
        && std::any_of(m_albums.cbegin(), m_albums.cend(), [&](const QVariant &item) {
            return item.toMap().value("id") == id;
        });
}

void Companion::mark(QString id, QString shelf, QString action) {
    if (busy() || !running() || !libraryReady() || (m_library == "readOnly" && action != "status"))
        return;
    if (!currentAlbum(id)) {
        const auto request = begin(true);
        if (request == m_request)
            finish(tr("Choose the item again for this room and listener."));
        return;
    }
    if (m_marks.value("id") != id)
        m_marks = {{"id", id}};
    m_marks["busy"] = true;
    m_marks.remove("error");
    const auto request = begin(true);
    if (request != m_request)
        return;
    callRoom({{"op", "mark"}, {"room", m_room}, {"profile", m_profile},
              {"id", id}, {"shelf", shelf}, {"action", action}},
             [this, request, id, favoriteEdit = shelf == "favorites" && action != "status"]
             (QJsonValue data, QString error) {
        if (request != m_request)
            return;
        if (m_marks.value("id") == id) {
            m_marks.insert(data.toObject().toVariantMap());
            m_marks["busy"] = false;
            m_marks["error"] = error;
        }
        if (favoriteEdit && error.isEmpty())
            emit refreshFavorite();
        finish(error);
    });
}

bool Companion::catalogPlayback() const {
    return m_library == "ready" || (m_library == "readOnly" && m_connection.value("direct") == "ready");
}

void Companion::playCatalog(QString id, bool enqueue) {
    if (busy() || !running() || !catalogPlayback())
        return;
    if (m_nativeEnding || m_writeRequest)
        return emit message(tr("The previous DJ action is still stopping. Try again."));
    if (!currentAlbum(id))
        return emit message(tr("Choose the item again for this room and listener."));
    m_catalogPending = true;
    const auto request = begin(true);
    if (request != m_request)
        return;
    steer(request, [this, request, id = std::move(id), enqueue] {
        drainNative();
        afterDrain([this, request, id, enqueue](QString error) {
            if (request != m_request)
                return;
            m_catalogPending = false;
            if (!error.isEmpty())
                return finish(error);
            if (!catalogPlayback() || !currentAlbum(id))
                return finish(tr("Choose the item again for this room and listener."));
            m_writeRequest = request;
            callRoom({{"op", "playCatalog"}, {"room", m_room}, {"profile", m_profile},
                      {"id", id}, {"enqueue", enqueue}}, [this, request, enqueue](QJsonValue, QString error) {
                m_writeRequest = 0;
                finishDrain(error);
                if (request != m_request)
                    return;
                if (error.isEmpty()) {
                    emit message(enqueue ? tr("Added to the queue.") : tr("Playback confirmed."));
                    if (request == m_request)
                        m_music->refresh();
                }
                if (request == m_request)
                    finish(error);
            });
        });
    });
}

void Companion::search(QString query, bool mix) {
    if (busy() || m_room.isEmpty())
        return;
    query = query.trimmed();
    m_preview.clear();
    const auto id = begin(true);
    if (id != m_request)
        return;
    const auto done = [guard = QPointer<Companion>(this), id, native = local()]
                      (QJsonValue value, QString error) {
        const auto self = guard.data();
        if (!self || self->m_request != id)
            return;
        if (error.isEmpty()) {
            if (native) {
                self->m_preview = value.toVariant().toList();
            } else {
                for (const QJsonValue &row : value.toArray()) {
                    const auto ref = row["ref"].toString();
                    if (ref.isEmpty())
                        continue;
                    auto item = row.toObject().toVariantMap();
                    item["id"] = self->m_room + "|" + ref;
                    if (item.value("artist").toString().isEmpty())
                        item["artist"] = row["subtitle"].toString();
                    self->m_preview.append(item);
                }
            }
            if (self->m_preview.isEmpty())
                error = tr("No playable matches. Try another artist or title.");
        }
        self->finish(error);
    };
    if (local())
        callRoom({{"op", mix ? "mix" : "search"}, {"room", m_room}, {"query", query}}, done);
    else
        m_music->bridgeTool("hifi_search", {{"zone_id", m_room}, {"query", query}}, done);
}

void Companion::removePreview(int index) {
    if (!busy() && index >= 0 && index < m_preview.size()) {
        m_preview.removeAt(index);
        emit changed();
    }
}

void Companion::sendBridge(QVariantList tracks, bool append, qsizetype index, quint64 request) {
    if (request != m_request)
        return;
    if (index == tracks.size()) {
        m_bridgeSending = false;
        m_music->refresh();
        if (request == m_request)
            finish(tr("Sent %n selections to the room.", nullptr, index));
        return;
    }
    m_writeRequest = request;
    const auto id = tracks[index].toMap().value("id").toString();
    QJsonObject args{{"zone_id", m_room}, {"ref", id.mid(m_room.size() + 1)},
                     {"action", append || index > 0 ? "queue" : "play"}};
    m_music->bridgeTool("hifi_play_ref", args,
                        [guard = QPointer<Companion>(this), tracks = std::move(tracks), append, index, request]
                        (QJsonValue, QString error) mutable {
        const auto self = guard.data();
        if (!self)
            return;
        self->m_writeRequest = 0;
        self->finishDrain(error);
        if (request != self->m_request)
            return;
        if (!error.isEmpty()) {
            self->m_bridgeSending = false;
            return self->finish(tr("Sent %1 of %2. Check the queue. %3").arg(index).arg(tracks.size()).arg(error));
        }
        self->sendBridge(std::move(tracks), append, index + 1, request);
    });
}

bool Companion::currentPreview(const QVariantList &tracks) const {
    if (tracks == m_preview)
        return true;
    if (tracks.size() > m_preview.size())
        return false;
    if (tracks.size() == 1)
        return m_preview.contains(tracks.constFirst());
    QSet<QString> ids;
    for (const auto &track : m_preview)
        ids.insert(track.toMap().value("id").toString());
    return std::all_of(tracks.cbegin(), tracks.cend(), [&](const QVariant &track) {
        return ids.remove(track.toMap().value("id").toString());
    });
}

void Companion::observe() {
    cue("observe");
}

bool Companion::nativeSteering() const {
    return m_active || m_observing || (m_performing && !m_previewing) || !m_confirmation.isEmpty();
}

bool Companion::steeringPending() const {
    return nativeSteering() || m_nativeEnding || m_catalogPending || m_bridgeSending || m_writeRequest != 0;
}

void Companion::steer(quint64 request, std::function<void()> perform) {
    ++m_steeringRevision;
    emit steering();
    if (request != m_request)
        return;
    auto ready = [guard = QPointer<Companion>(this), request, perform = std::move(perform)](bool granted) {
        const auto self = guard.data();
        if (!self || request != self->m_request)
            return;
        if (!granted) {
            self->m_performing = self->m_previewing = self->m_catalogPending = self->m_bridgeSending = false;
            return self->finish(tr("Playback changed before the DJ could take over."));
        }
        perform();
    };
    if (m_steeringGate)
        m_steeringGate(std::move(ready));
    else
        ready(true);
}

void Companion::drainNative() {
    if (!m_engine->running() || m_nativeEnding || !nativeSteering())
        return;
    m_active = m_observing = m_observeAgain = false;
    if (!m_previewing)
        m_performing = false;
    m_confirmation.clear();
    m_nativeEnding = true;
    m_engine->call({{"op", "cue"}, {"action", "end"}, {"room", m_room}, {"sequence", qint64(++m_sequence)}},
                   this, [this](QJsonValue data, QString error) {
        m_nativeEnding = false;
        if (error.isEmpty() && (data["stale"].toBool() || data["interrupted"].toBool()))
            error = tr("Playback changed before the DJ could stop.");
        finishDrain(error);
        emit changed();
    });
}

void Companion::afterDrain(std::function<void(QString)> callback) {
    if (m_nativeEnding || m_writeRequest)
        m_drainWaiters.push_back(std::move(callback));
    else
        callback({});
}

void Companion::finishDrain(QString error) {
    if (m_drainWaiters.empty())
        return;
    if (!error.isEmpty() && m_drainError.isEmpty())
        m_drainError = std::move(error);
    if (m_nativeEnding || m_writeRequest)
        return;
    const auto result = std::exchange(m_drainError, {});
    for (auto &callback : std::exchange(m_drainWaiters, {}))
        callback(result);
}

void Companion::endCue(std::function<void(QString)> done) {
    if (!steeringPending()) {
        if (done)
            done({});
        return;
    }
    const bool cancel = (m_performing && !m_previewing) || m_catalogPending || m_bridgeSending
        || (m_writeRequest != 0 && m_writeRequest == m_request);
    m_catalogPending = m_bridgeSending = false;
    drainNative();
    const auto scope = m_scope;
    const auto revision = m_steeringRevision;
    if (cancel) {
        ++m_request;
        finish();
    } else {
        emit changed();
    }
    afterDrain([this, scope, revision, done = std::move(done)](QString error) {
        if (error.isEmpty() && (scope != m_scope || revision != m_steeringRevision || steeringPending()))
            error = tr("The selected room or cue changed. Try again.");
        if (done)
            done(std::move(error));
        else if (!error.isEmpty() && scope == m_scope)
            emit message(error);
    });
}

void Companion::cue(QString action, QVariantList tracks, QString query) {
    const bool observe = action == "observe", end = action == "end";
    if (end)
        return endCue();
    const bool preview = action == "preview";
    if (m_room.isEmpty() || m_switching || (busy() && !observe))
        return;
    if (!preview && (m_nativeEnding || m_writeRequest)) {
        if (!observe)
            emit message(tr("The previous DJ action is still stopping. Try again."));
        return;
    }
    if (!tracks.isEmpty() && !currentPreview(tracks))
        return emit message(tr("Search again in the selected room."));
    if (!local()) {
        if ((action == "play" || action == "append") && !tracks.isEmpty()) {
            m_bridgeSending = true;
            const auto id = begin(true);
            if (id != m_request)
                return;
            steer(id, [this, tracks = std::move(tracks), append = action == "append", id]() mutable {
                sendBridge(std::move(tracks), append, 0, id);
            });
        }
        return;
    }
    if (!running())
        return;
    if (observe) {
        if (m_performing || m_observing) {
            m_observeAgain = true;
            return;
        }
        if (!m_active || !m_confirmation.isEmpty())
            return;
    }
    if (action == "accept" && m_confirmation.isEmpty())
        return;
    const auto scope = m_scope;
    quint64 id = 0;
    const auto confirmation = action == "accept" ? m_confirmation : QString();
    if (observe) {
        m_observing = true;
    } else {
        m_performing = true;
        m_previewing = preview;
        id = begin(true);
        if (id != m_request)
            return;
    }

    QJsonObject request{{"op", "cue"}, {"action", action}, {"room", m_room}};
    if (!tracks.isEmpty())
        request["tracks"] = QJsonArray::fromVariantList(tracks);
    if (!query.isEmpty())
        request["query"] = query;
    request["profile"] = m_preferences;
    auto perform = [this, request = std::move(request), confirmation, scope, id, observe, preview]() mutable {
        if (!confirmation.isEmpty() && confirmation != m_confirmation) {
            m_performing = false;
            return finish(tr("The next track changed. Review the queue and try again."));
        }
        if (!preview && !observe) {
            m_observing = m_observeAgain = false;
            m_confirmation.clear();
        }
        const auto seq = preview ? m_sequence : ++m_sequence;
        request["sequence"] = qint64(seq);
        callRoom(std::move(request), [this, seq, scope, id, observe, preview](QJsonValue value, QString error) {
            if (scope != m_scope || (!preview && seq != m_sequence) || (!observe && id != m_request))
                return;
            if (observe)
                m_observing = false;
            else
                m_performing = m_previewing = false;
            const bool again = !m_observing && !m_performing && std::exchange(m_observeAgain, false);
            const bool interrupted = value["interrupted"].toBool() || value["stale"].toBool();
            if (error.isEmpty() && !interrupted) {
                if (!preview) {
                    m_active = value["active"].toBool();
                    m_confirmation = value["confirmation"].toString();
                }
                if (!observe && value["tracks"].isArray())
                    m_preview = value["tracks"].toVariant().toList();
                if (seq == m_sequence && value["trace"].isArray())
                    m_diagnostics = value["trace"].toVariant().toList();
            }
            const auto note = error.isEmpty() ? value["notice"].toString() : error;
            if (!observe)
                finish(interrupted ? QString() : note);
            else if (!interrupted) {
                emit changed();
                if (seq == m_sequence && !note.isEmpty())
                    emit message(note);
            }
            if (again && scope == m_scope && seq == m_sequence)
                this->observe();
        });
    };
    if (observe || preview)
        perform();
    else
        steer(id, std::move(perform));
}
