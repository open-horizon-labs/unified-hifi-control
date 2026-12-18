#include "backend.h"
#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QJsonDocument>
#include <QLockFile>
#include <QRegularExpression>
#include <QSaveFile>
#include <QStandardPaths>
#include <QUuid>
#include <QtDBus/QDBusConnection>
#include <cmath>
#include <utility>

namespace {
bool isQuestion(const QString &text) {
    static const QRegularExpression question(
        QStringLiteral(R"(^(?:(?:can|could|would|will) you )?(?:who|whose|what|where|when|why|how|which|tell me|explain|do you know|is|are|was|were)\b)"),
        QRegularExpression::CaseInsensitiveOption);
    static const QRegularExpression noHandoff(
        QStringLiteral(R"(\b(?:don['’]t|dont|do not|without|never) (?:move|transfer|copy|swap|switch|replace|overwrite)\b)"),
        QRegularExpression::CaseInsensitiveOption);
    static const QRegularExpression request(
        QStringLiteral(R"(^(?:(?:can|could|would|will) you )?(?:please )?(?:play|queue|add|shuffle|move|transfer|copy|swap|switch)\b)"),
        QRegularExpression::CaseInsensitiveOption);
    return question.match(text).hasMatch() || noHandoff.match(text).hasMatch()
        || (text.contains('?') && !(text.indexOf('?') == text.size() - 1 && request.match(text).hasMatch()));
}

QString bridgeAddress(const QString &address) {
    QUrl endpoint(address.trimmed(), QUrl::StrictMode);
    if (!endpoint.isValid() || endpoint.host().isEmpty() ||
        !(endpoint.scheme() == "http" || endpoint.scheme() == "https") ||
        endpoint.authority().contains('@') || endpoint.hasQuery() || endpoint.hasFragment())
        return {};
    if (endpoint.path().endsWith("/mcp"))
        endpoint.setPath(endpoint.path().chopped(4));
    return endpoint.adjusted(QUrl::StripTrailingSlash).toString();
}
}

Backend::Backend(QString directory, QObject *parent)
    : QObject(parent), hqp_(&embedded, this), queueWatchdog(this) {
    if (directory.isEmpty())
        directory = QStandardPaths::writableLocation(QStandardPaths::AppLocalDataLocation);
    path = QDir(directory).filePath("listener.json");
    QFile file(path);
    if (file.exists()) {
        if (file.open(QIODevice::ReadOnly)) {
            lastRaw = file.readAll();
            saved = QJsonDocument::fromJson(lastRaw).object();
        }
        valid = saved.value("version").toInt() == 1;
        if (!valid) {
            saved = {};
            status = tr("Cannot read the local profile. Restore listener.json before saving.");
        }
    }
    // Each mode remembers its own room: a bridge zone id means nothing to the local engine.
    url = bridgeAddress(saved.value("url").toString());
    if (!url.isEmpty())
        token = saved.value("token").toString();
    zoneId = saved.value("zone").toString();
    otherZone = saved.value("localZone").toString();
    settle.setSingleShot(true);
    queueWatchdog.setObjectName(QStringLiteral("queueWatchdog"));
    queueWatchdog.setInterval(15000);

    companion_ = new Companion(&embedded, &music, QFileInfo(path).absolutePath(), this);
    adopt(saved);
    agent.setEmbedded(&embedded);
    agent.setHqp(&hqp_);
    hqp_.setAssistant([this](QString prompt, bool allowProposal) {
        if (!modeLocal || !embedded.running() || !signedIn || !codexFound ||
            checking || busy || guide || turn != Turn::None || writerDraining()) {
            hqp_.finishAssistant(!signedIn ? tr("Sign in to ask here, or copy the settings to another assistant.")
                                          : tr("The DJ is busy. Try again in a moment."), true);
            return false;
        }
        agent.askHqp(std::move(prompt), allowProposal);
        return true;
    });
    hqp_.setWriteGate([this](const QString &revision, Hqp::WriteReady ready) {
        handoffHqp(revision, std::move(ready));
    });
    connect(&hqp_, &Hqp::changed, this, &Backend::changed);
    connect(&hqp_, &Hqp::roomsNeedRefresh, &music, &Music::refresh);
    connect(&music, &Music::hqPlayerSampled, &hqp_, &Hqp::sample);
    connect(&agent, &Agent::hqpResponse, &hqp_, [this](QString answer) {
        hqp_.finishAssistant(std::move(answer), false);
    });
    connect(&agent, &Agent::hqpFailed, &hqp_, [this](QString error) {
        hqp_.finishAssistant(std::move(error), true);
    });
    companion_->setSteeringGate([this](std::function<void(bool)> done) {
        afterWriter([this, ticket = authority, done = std::move(done)](QString error) {
            done(error.isEmpty() && ticket == authority && pinned());
        });
    });

    // The handoff restores active through the Qt property, without a playback event.
    connect(this, &Backend::changed, this, [this] {
        if (busy || !canSteer())
            queueWatchdog.stop();
        else if (!queueWatchdog.isActive())
            queueWatchdog.start();
    });
    connect(&queueWatchdog, &QTimer::timeout, this, [this] {
        if (!busy && !settle.isActive() && canSteer())
            music.checkQueue();
    });
    connect(&voice, &Voice::failed, this, [this](const QString &error) {
        if (audio != Audio::None) {
            stopAudio();
            show(error);
        }
    });
    connect(&voice, &Voice::captured, this, [this](QByteArray pcm) {
        const bool current = audio == Audio::Recording && audioCurrent();
        stopAudio();
        if (current)
            submitVoice(std::move(pcm));
    });
    connect(&voice, &Voice::transcript, this, [this](const QString &text) {
        const bool current = audio == Audio::Transcribing && audioCurrent();
        stopAudio();
        if (current)
            send(text);
    });
    connect(&settle, &QTimer::timeout, this, [this] {
        if (canSteer()) {
            if (busy)
                checkAfterTurn = true;
            else {
                queueWatchdog.start();
                music.checkQueue();
            }
        }
    });
    connect(&music, &Music::queueLow, this, [this] {
        if (canSteer()) {
            if (busy)
                checkAfterTurn = true;
            else
                run({}, Turn::Background);
        }
    });
    connect(&music, &Music::playbackChanged, this, [this] {
        if (active)
            settle.start(3500);
    });
    connect(&music, &Music::zonesChanged, this, [this](QVariantList list) {
        const bool hadRoom = pinned();
        zones = std::move(list);
        syncHqp();
        if (!pinned() && !zoneId.isEmpty()) {
            if (hadRoom) {
                endSession();
                setTrack({});
            }
            status = tr("Pinned room unavailable. Choose a room or reconnect.");
        } else if (pinned() && !hadRoom && valid) {
            status.clear();
        }
        syncPin();
        emit changed();
    });
    connect(&music, &Music::volumeChanged, this, &Backend::changed);
    connect(&music, &Music::trackChanged, this, &Backend::setTrack);
    connect(&music, &Music::queueChanged, this, &Backend::changed);
    connect(&music, &Music::detailsChanged, this, [this](QString text) {
        detailsText = text;
        emit changed();
    });
    connect(&music, &Music::failed, this, &Backend::show);
    connect(&music, &Music::roomArtists, this, [this](const QStringList &names) {
        if (guide) {
            guide->setRoomArtists(names);
            emit changed();
        }
    });
    connect(&music, &Music::connected, this, [this](QString base, QString session) {
        if (modeLocal || url != base)
            return;
        token = session;
        music.connectBridge(url, token);
        persist({{"url", url}, {"token", token}, {"zone", zoneId}}, true);
    });
    connect(&agent, &Agent::authenticated, this, [this](bool ok) {
        signedIn = ok;
        if (std::exchange(accountBusy, false))
            busy = false;
        checking = false;
        if (!ok) {
            active = false;
            conversation.clear();
        }
        show({});
    });
    connect(&agent, &Agent::failed, this, [this](QString error) {
        const bool checkingAccount = std::exchange(checking, false);
        const bool changingAccount = std::exchange(accountBusy, false);
        const auto failed = std::exchange(turn, Turn::None);
        if (failed == Turn::None && !checkingAccount && !changingAccount)
            return;
        if (failed != Turn::None || changingAccount)
            busy = false;
        if (failed != Turn::None) {
            if (!readOnly(failed))
                stopWriter();
            trace(QStringLiteral("model"), QStringLiteral("The model turn failed"));
        }
        show(error);
    });
    connect(&agent, &Agent::notice, this, [this](QString message) {
        if (accountBusy || turn != Turn::None)
            show(std::move(message));
    });
    connect(&agent, &Agent::traced, this, [this](QString stage, QString detail) { trace(stage, detail); });

    // The engine owns its own state. These only keep this window honest about it.
    connect(companion_, &Companion::changed, this, [this] {
        syncFavorite();
        emit changed();
    });
    connect(companion_, &Companion::refreshFavorite, &favorite, &Favorite::refresh);
    connect(&favorite, &Favorite::changed, this, &Backend::changed);
    connect(&favorite, &Favorite::confirmed, this, &Backend::saveLike);
    connect(companion_, &Companion::message, this, &Backend::show);
    connect(companion_, &Companion::modeChanged, this, &Backend::enterMode);
    connect(companion_, &Companion::steering, this, [this] {
        ++authority;
        stopWriter();
    });
    connect(&embedded, &Embedded::runningChanged, this, [this] {
        if (!embedded.running() && modeLocal) {
            endSession();
            status = tr("Local playback stopped.");
        }
        emit changed();
    });

    confirmationTimeout.setSingleShot(true);
    connect(&confirmationTimeout, &QTimer::timeout, this, [this] {
        dismissMove();
        const auto message = tr("Confirmation expired. Ask again to check both rooms.");
        say("DJ", message);
        show(message);
    });
    connect(&music, &Music::confirmReplacement, this, [this](const QString &question) {
        turn = Turn::ConfirmMove;
        busy = false;
        confirmationTimeout.start(90000);
        say("DJ", question);
        show(question);
    });
    connect(&music, &Music::handoffSubmitted, this, [this] {
        // The original room may now contain someone else's queue. Resume
        // steering only after the destination and recording are verified.
        active = false;
        emit changed();
    });
    connect(&music, &Music::moveFinished, this, &Backend::finishMove);
    connect(&agent, &Agent::response, this, [this](QString message, QString updated, bool keep, QString room) {
        if (turn != Turn::Request && turn != Turn::Background && !readOnly(turn))
            return;
        if (turn == Turn::Request && !room.isEmpty()) {
            // The model interprets intent, not authority. Never take a name from a
            // previous turn, a profile, another track or a background event.
            // The native command binds the verb to the destination, not a room
            // mentioned in passing. Overwrite permission is never model output.
            const QRegularExpression command(
                "^(?:(?:can|could|would) you )?(?:please )?(move|transfer|switch|copy|duplicate|swap|exchange) "
                "(?:(?:the |my |our |this )?(?:current )?(?:playback|music|set|queues?|this|it|what(?:['’]s| is) playing) )?"
                "(?:to|into|with|over to) (?:the )?" + QRegularExpression::escape(room) +
                "(?:(?:,| and|, and|\\.) (?:please )?((?:replace|overwrite|replacing|overwriting) "
                "(?:(?:its|the|that|the existing|the destination|the target) queue|what['’]s there|it)))?"
                "(?:,? please)?[.!?]*$", QRegularExpression::CaseInsensitiveOption);
            const auto request = command.match(turnPrompt);
            if (turn != Turn::Request || !request.hasMatch()) {
                busy = false;
                turn = Turn::None;
                const auto message = tr("Name one destination, for example: Move playback to Kitchen.");
                say("DJ", message);
                show(message);
                return;
            }
            const auto verb = request.captured(1).toLower();
            const QString action = verb == "copy" || verb == "duplicate" ? "copy" :
                                   verb == "swap" || verb == "exchange" ? "swap" : "transfer";
            turn = Turn::Move;
            steeringBeforeMove = active;
            trace(QStringLiteral("move"), QStringLiteral("Checking a %1 to another room").arg(action));
            if (turnRevision.isEmpty() || turnRevision != trackRevision) {
                finishMove({}, tr("The track changed. Ask again to move the current music."));
                return;
            }
            show(tr("Checking %1…").arg(room));
            afterWriter([this, room, action, replace = !request.captured(2).isEmpty(), ticket = turnGeneration]
                        (QString error) {
                if (ticket != turnGeneration || turn != Turn::Move || !pinned())
                    return;
                if (!error.isEmpty())
                    finishMove({}, error);
                else if (turnRevision != trackRevision)
                    finishMove({}, tr("The track changed. Ask again to move the current music."));
                else
                    music.movePlayback(room, action, replace);
            });
            return;
        }
        busy = false;
        const auto completed = std::exchange(turn, Turn::None);
        if (completed == Turn::Question && turnRevision != trackRevision) {
            // An answer about another recording is worse than none.
            trace(QStringLiteral("model"), QStringLiteral("Dropped an answer after the track changed"));
            status = tr("The track changed before the answer arrived. Ask again.");
            emit changed();
            return;
        }
        if (!readOnly(completed))
            active = keep && !companion_->steeringPending();
        if (!message.isEmpty())
            say("DJ", message);
        status = message;
        trace(QStringLiteral("model"), completed == Turn::Question ? QStringLiteral("Answered a question")
                                       : completed == Turn::Preview ? QStringLiteral("Finished a preview")
                                       : completed == Turn::Background ? QStringLiteral("Checked the queue")
                                                                       : QStringLiteral("Finished a request"));
        if (completed == Turn::Request && profile == turnProfile && updated != profile) {
            if (saveProfile(updated))
                status = message + "  " + tr("Taste updated. Review or undo in Profile.");
        }
        if (completed == Turn::Request)
            music.refresh();
        if (completed == Turn::Background && music.queue().value("status") == "ready")
            music.readQueue();
        if (active && (completed == Turn::Request || checkAfterTurn))
            settle.start(350);
        checkAfterTurn = false;
        emit changed();
    });
}

Backend::~Backend() {
    // The companion talks to the members below; it must go while they are alive.
    agent.cancel();
    voice.cancel();
    delete companion_;
}

void Backend::trace(const QString &stage, const QString &detail) {
    companion_->record(stage, detail);
}

void Backend::say(const QString &speaker, const QString &text) {
    conversation += speaker + "   " + text + "\n\n";
}

void Backend::dismissMove() {
    if (turn == Turn::ConfirmMove) {
        confirmationTimeout.stop();
        music.cancelMove();
        turn = Turn::None;
    }
}

void Backend::finishMove(const QString &target, const QString &message) {
    if (turn != Turn::Move && turn != Turn::ConfirmMove)
        return;
    const bool wasMoving = turn == Turn::Move;
    confirmationTimeout.stop();
    turn = Turn::None;
    checkAfterTurn = false;
    settle.stop();
    // Keep the conversation and steering intent, not the old room's queue authority.
    agent.releaseLease();
    status = message;
    say("DJ", message);
    trace(QStringLiteral("move"), target.isEmpty() ? QStringLiteral("The move did not complete")
                                                   : QStringLiteral("The move completed"));
    if (!target.isEmpty()) {
        // Unlike a manual pin change, this is the same set and conversation.
        zoneId = target;
        setTrack({});
        syncPin();
        rememberRoom();
        active = steeringBeforeMove;
        if (active)
            settle.start(350);
    }
    if (wasMoving)
        busy = false;
    emit changed();
}

void Backend::setTrack(QVariantMap item) {
    if (!pinned())
        item.clear();
    if (item == track)
        return;
    const bool stateChanged = item.value("state") != track.value("state");
    const auto state = item.value("state").toString().toLower();
    const bool adapterRecordingChanged =
        item.value("recordingRevision") != track.value("recordingRevision");
    track = std::move(item);
    QVariantMap key;
    if (!track.value("title").toString().trimmed().isEmpty()) {
        for (const auto *field : {"title", "artist", "album"})
            key.insert(field, track.value(field).toString());
    }
    const bool newRecording = key != recordingIdentity || adapterRecordingChanged;
    if (newRecording) {
        recordingIdentity = std::move(key);
        trackRevision = recordingIdentity.isEmpty() ? QString() : QUuid::createUuid().toString(QUuid::Id128);
        liked = !recordingIdentity.isEmpty() && likes.contains(recordingIdentity);
        syncFavorite();
        detailsText.clear();
        if (audio != Audio::None && !audioCurrent()) {
            stopAudio();
            status = tr("The track changed before the voice request finished. Try again.");
        }
    }
    if (active && stateChanged && (state == "paused" || state == "stopped")) {
        active = false;
        settle.stop();
        checkAfterTurn = false;
        if (turn == Turn::Background)
            stopWriter();
        else if (turn != Turn::Request)
            agent.releaseLease();
    }
    const auto ticket = authority;
    emit changed();
    if (ticket != authority || !pinned())
        return;
    if (stateChanged && (state == "paused" || state == "stopped") && companion_->active()) {
        // Observing later can miss a quick pause/resume, or a stop that clears
        // the recording entirely. Release a running set on the observed edge.
        companion_->endCue();
    } else if ((newRecording || stateChanged) && !recordingIdentity.isEmpty()) {
        companion_->observe();
    }
}

bool Backend::nextTrack(const QString &revision) {
    return canNext() && revision == trackRevision && manualTransport(QStringLiteral("next"), revision);
}

bool Backend::previousTrack(const QString &revision) {
    return canPrevious() && revision == trackRevision && manualTransport(QStringLiteral("previous"), revision);
}

bool Backend::seek(double seconds, const QString &revision) {
    if (!pinned() || guide || revision.isEmpty() || revision != trackRevision || turn == Turn::Move ||
        writerDraining() ||
        !std::isfinite(seconds) || seconds < 0 || !track.value("canSeek").toBool())
        return false;
    const double duration = track.value("duration").toDouble();
    if (duration > 0 && seconds > duration)
        return false;
    return music.seek(seconds);
}

void Backend::syncFavorite() {
    const auto room = modeLocal && music.local() && companion_->running() ? zoneId : QString();
    favorite.select(room, trackRevision, music.recording(), companion_->libraryStatus(),
                    room.startsWith("roon:") ? companion_->favoriteProfile() : QString());
}

bool Backend::applyLike(bool desired) {
    if (desired == liked)
        return persist({});
    auto updated = likes;
    if (desired)
        updated.prepend(recordingIdentity);
    else
        updated.removeOne(recordingIdentity);
    return persist({{"likes", QJsonValue::fromVariant(updated)}});
}

void Backend::forwardFeedback(const QString &vote) {
    // The journal lives in the local engine; a bridge keeps its own.
    if (companion_->local())
        companion_->feedback(vote, recordingIdentity);
}

bool Backend::saveLike(bool desired) {
    const auto revision = likeRevision();
    if (!applyLike(desired))
        return false;
    if (revision == likeRevision())
        forwardFeedback(desired ? QStringLiteral("like") : QStringLiteral("clear"));
    return true;
}

bool Backend::setLiked(bool desired, const QString &revision) {
    if (!canLike() || revision != likeRevision())
        return false;
    return likeProvider().isEmpty() ? saveLike(desired) : favorite.setLiked(desired, revision);
}

bool Backend::rate(QString vote, const QString &revision) {
    if (vote == "like")
        return setLiked(true, revision);
    if (!(vote == "dislike" || vote == "skip" || vote == "clear") || !canRate() ||
        revision != trackRevision)
        return false;
    // Only an explicit Unlike withdraws a provider favorite.
    if (vote != "skip" && !applyLike(false))
        return false;
    forwardFeedback(vote);
    return true;
}

void Backend::show(QString message) {
    status = message;
    emit changed();
}

void Backend::start() {
    if (std::exchange(started, true))
        return;
    codexFound = !QStandardPaths::findExecutable(QStringLiteral("codex")).isEmpty();
    QDBusConnection::systemBus().connect(
        QStringLiteral("org.freedesktop.login1"), QStringLiteral("/org/freedesktop/login1"),
        QStringLiteral("org.freedesktop.login1.Manager"), QStringLiteral("PrepareForSleep"), this,
        SLOT(sleeping(bool)));
    // Rooms and playback never wait for Codex, and a damaged profile only blocks saving.
    if (companion_->local()) {
        switchMode(true);
        companion_->restore();
    } else if (!url.isEmpty()) {
        music.connectBridge(url, token);
    }
    if (codexFound) {
        checking = true;
        agent.checkLogin();
    }
    emit changed();
}

void Backend::sleeping(bool suspending) {
    if (suspending) {
        // A turn cannot finish across a suspend; its answer would describe a stale room.
        if (turn != Turn::None || audio != Audio::None) {
            halt(false);
            trace(QStringLiteral("lifecycle"), QStringLiteral("Stopped the model turn for suspend"));
        }
        return;
    }
    refresh();
}

void Backend::refresh() {
    music.refresh();
    hqp_.refresh();
    if (companion_->local())
        companion_->refresh();
}

void Backend::login() {
    if (!busy && !checking && !hqp_.assistantBusy()) {
        codexFound = !QStandardPaths::findExecutable(QStringLiteral("codex")).isEmpty();
        accountBusy = busy = true;
        emit changed();
        agent.login();
    }
}

void Backend::logout() {
    if (!busy && !checking && !hqp_.assistantBusy()) {
        // Signing out removes the model, not a model-free set or the player.
        endModel();
        accountBusy = busy = true;
        emit changed();
        agent.logout();
    }
}

bool Backend::pinned() const {
    for (const auto &z : zones)
        if (!zoneId.isEmpty() && z.toMap().value("id").toString() == zoneId)
            return true;
    return false;
}

bool Backend::readOnly(Turn mode) {
    return mode == Turn::Question || mode == Turn::Preview;
}

bool Backend::canSteer() const {
    return turn != Turn::Move && turn != Turn::ConfirmMove && active && signedIn && pinned() &&
           !companion_->steeringPending() && !writerDraining() && !hqp_.assistantBusy() &&
           track.value("state").toString().compare(QStringLiteral("playing"), Qt::CaseInsensitive) == 0;
}

bool Backend::writerDraining() const {
    return agent.draining() || music.handoffDraining();
}

void Backend::afterWriter(std::function<void(QString)> done) {
    if (music.handoffDraining()) {
        connect(&music, &Music::handoffDrained, this, [this, done = std::move(done)](QString error) mutable {
            if (error.isEmpty())
                afterWriter(std::move(done));
            else
                done(std::move(error));
        }, Qt::SingleShotConnection);
    } else if (agent.draining()) {
        connect(&agent, &Agent::drained, this, [this, done = std::move(done)]() mutable {
            afterWriter(std::move(done));
        }, Qt::SingleShotConnection);
    } else {
        done({});
    }
}

void Backend::syncHqp() {
    if (!modeLocal || !music.local() || !embedded.running()) {
        hqp_.select({}, {}, {});
        hqp_.setWebLogin(false);
        return;
    }
    QString room, target, instance;
    for (const auto &entry : std::as_const(zones)) {
        const auto row = entry.toMap();
        const auto id = row.value("id").toString();
        if (!id.isEmpty() && id == zoneId) {
            room = id;
            target = row.value("hqpTarget").toString();
        }
        if (instance.isEmpty() && id.startsWith(QLatin1String("hqplayer:")))
            instance = id;
    }
    hqp_.setWebLogin(companion_->hasHqpWebLogin());
    hqp_.select(std::move(room), std::move(target), std::move(instance));
}

void Backend::handoffHqp(const QString &revision, Hqp::WriteReady ready) {
    if (!modeLocal || !embedded.running() || !pinned() || revision != hqp_.revision()) {
        ready(tr("The HQPlayer pairing changed. Refresh the room and try again."), {});
        return;
    }
    // A DSP paired to a source room is not its media player. Its controls must
    // not stop, transfer or take the source queue's lease.
    if (hqp_.room() != hqp_.target()) {
        ready({}, {});
        return;
    }
    stopWriter();
    const auto ticket = ++authority;
    auto proceed = [this, revision, ticket, ready = std::move(ready)](QString error) mutable {
        if (!error.isEmpty()) {
            ready(std::move(error), {});
            return;
        }
        afterWriter([this, revision, ticket, ready = std::move(ready)](QString drainError) {
            if (!drainError.isEmpty()) {
                ready(std::move(drainError), {});
                return;
            }
            const auto current = [this, revision, ticket] {
                return ticket == authority && revision == hqp_.revision() && pinned();
            };
            if (current())
                ready({}, current);
            else
                ready(tr("Playback changed before the HQPlayer control could run. Try again."), {});
        });
    };
    if (companion_->steeringPending())
        companion_->endCue(std::move(proceed));
    else
        proceed({});
}

void Backend::syncPin() {
    syncHqp();
    const auto wanted = pinned() ? zoneId : QString();
    if (wanted == pinnedInCompanion)
        return;
    pinnedInCompanion = wanted;
    companion_->pin(wanted);
    music.selectZone(wanted);
}

bool Backend::switchMode(bool local) {
    if (local == modeLocal)
        return false;
    std::swap(zoneId, otherZone);
    modeLocal = local;
    return true;
}

void Backend::enterMode(bool local) {
    // Leaving a bridge that is already left, for example after connectBridge, changes nothing.
    if (!local && !modeLocal)
        return;
    resetMode(local);
    if (!local && !url.isEmpty())
        music.connectBridge(url, token);
}

void Backend::resetMode(bool local) {
    // The saved room of this mode is repinned only once its own room list
    // arrives, even when the old backend advertised the same room ID.
    if (switchMode(local))
        zones.clear();
    endSession();
    setTrack({});
    syncPin();
    emit changed();
}

void Backend::adopt(const QJsonObject &object) {
    const auto previous = profile;
    profile = object.value("profile").toString();
    revisions = object.value("revisions").toVariant().toList();
    likes = object.value("likes").toVariant().toList();
    interviewed = object.value("interviewed").toBool();
    liked = !recordingIdentity.isEmpty() && likes.contains(recordingIdentity);
    if (profile != previous)
        companion_->setPreferences(profile);
}

bool Backend::persist(QJsonObject updates, bool connectionOnly) {
    const auto saveError = tr("Could not save the local profile. Check disk space and permissions.");
    if (!QDir().mkpath(QFileInfo(path).absolutePath())) {
        show(saveError);
        return false;
    }
    // A cooperating process cannot change the snapshot between comparison and commit.
    // Never block the UI on another writer.
    QLockFile lock(path + ".lock");
    if (!lock.tryLock()) {
        show(tr("The local profile is being saved elsewhere. Try again."));
        return false;
    }

    QFile latest(path);
    if (latest.exists()) {
        if (!latest.open(QIODevice::ReadOnly)) {
            lock.unlock();
            show(tr("listener.json cannot be read. Restore it before saving."));
            return false;
        }
        const auto raw = latest.readAll();
        if (!valid || raw != lastRaw) {
            auto object = QJsonDocument::fromJson(raw).object();
            if (object.value("version").toInt() != 1) {
                lock.unlock();
                show(tr("listener.json cannot be read. Restore it before saving."));
                return false;
            }
            valid = true;
            saved = std::move(object);
            lastRaw = raw;
            adopt(saved);
            if (!connectionOnly) {
                lock.unlock();
                show(tr("Taste changed elsewhere. Reloaded the latest; repeat your change if you still want it."));
                return false;
            }
        }
    }
    if (updates.isEmpty())
        return true;
    // An unrelated edit must not copy a running bridge's old credentials back over
    // the saved connection. Nor can its room be pinned on a different saved bridge.
    if (updates.contains("zone") && !updates.contains("url") && bridgeAddress(saved.value("url").toString()) != url) {
        lock.unlock();
        show(tr("The saved bridge changed elsewhere. Reconnect to save its room."));
        return false;
    }
    auto out = saved;
    out.insert("version", 1);
    for (auto it = updates.constBegin(); it != updates.constEnd(); ++it)
        out.insert(it.key(), it.value());
    const auto data = QJsonDocument(out).toJson();
    QSaveFile file(path);
    file.setDirectWriteFallback(false);
    if (!file.open(QIODevice::WriteOnly) || !file.setPermissions(QFileDevice::ReadOwner | QFileDevice::WriteOwner) ||
        file.write(data) != data.size() || !file.commit()) {
        lock.unlock();
        show(saveError);
        return false;
    }
    valid = true;
    saved = std::move(out);
    lastRaw = data;
    if (!connectionOnly)
        adopt(saved);
    lock.unlock();
    emit changed();
    return true;
}

void Backend::rememberRoom() {
    persist({{modeLocal ? "localZone" : "zone", zoneId}}, true);
}

void Backend::connectBridge(QString address, QString secret) {
    const auto base = bridgeAddress(address);
    if (base.isEmpty()) {
        show(tr("Enter the bridge URL, for example http://nas.local:8088"));
        return;
    }
    // Switch before stopping local players: their modeChanged(false) should
    // not reconnect an old bridge when the listener just chose another one.
    resetMode(false);
    // A start can still be pending while local() is false.
    companion_->leaveLocal();
    const bool newBridge = base != url;
    if (newBridge) {
        zoneId.clear();
        token.clear();
        syncPin();
    }
    url = base;
    if (!secret.trimmed().isEmpty()) {
        show(tr("Pairing…"));
        music.connectBridge({}, {});
        music.bootstrap(base, secret.trimmed());
        return;
    }
    show(tr("Connecting…"));
    music.connectBridge(url, token);
    if (newBridge)
        persist({{"url", url}, {"token", token}, {"zone", zoneId}}, true);
}

void Backend::selectZone(QString id) {
    if (zoneId == id)
        return;
    const auto previous = zoneId;
    zoneId = id;
    if (!pinned()) {
        zoneId = previous;
        show(tr("Choose an available room."));
        return;
    }
    // Ends the old room's sets while the engine still points at it, then repins.
    zoneId = previous;
    endSession();
    zoneId = id;
    setTrack({});
    syncPin();
    rememberRoom();
    emit changed();
}

void Backend::toggleVoice() {
    if (guide)
        return;
    if (recording()) {
        voice.finish();
        return;
    }
    if (busy)
        return;
    if (!signedIn || !pinned()) {
        show(tr("Sign in and pin a room first."));
        return;
    }
    audio = Audio::Recording;
    audioRoom = zoneId;
    audioRevision = trackRevision;
    busy = true;
    voice.start();
    show(tr("Recording · press again to send, Esc to discard"));
}

bool Backend::submitVoice(QByteArray pcm) {
    if (busy || guide || !signedIn || !pinned())
        return false;
    audio = Audio::Transcribing;
    audioRoom = zoneId;
    audioRevision = trackRevision;
    busy = true;
    show(tr("Transcribing with ChatGPT…"));
    if (audio == Audio::Transcribing)
        voice.transcribe(std::move(pcm));
    return true;
}

bool Backend::audioCurrent() const {
    return pinned() && signedIn && audioRoom == zoneId && audioRevision == trackRevision;
}

void Backend::stopAudio() {
    if (audio == Audio::None)
        return;
    audio = Audio::None;
    voice.cancel();
    busy = false;
}

bool Backend::routeHqpRequest(QString text) {
    if (!modeLocal || !embedded.running() || !hqp_.paired() || !mcp::addressesHqp(text))
        return false;
    const auto revision = hqp_.revision();
    if (signedIn)
        hqp_.ask(std::move(text), false);
    if (hqp_.revision() == revision)
        emit hqpRequested();
    return true;
}

bool Backend::send(QString text) {
    text = text.trimmed();
    if (text.isEmpty())
        return false;
    if (routeHqpRequest(text))
        return true;
    // Exact transport intents are controls, not prompts. Don't route a refused or
    // stale control to the model as a different way of changing playback.
    static const QRegularExpression control(
        QStringLiteral(R"(^(?:(?:can|could|would|will) you )?(?:please )?(?:(pause|play|resume)(?: (?:the )?(?:music|playback))?|(next|previous)(?: track| song)?|(skip)(?: (?:this|the) (?:track|song))?)(?:,? please)?[.!?]*$)"),
        QRegularExpression::CaseInsensitiveOption);
    const auto direct = control.match(text.simplified());
    if (direct.hasMatch()) {
        if (!direct.captured(1).isEmpty())
            return transport(direct.captured(1).compare("pause", Qt::CaseInsensitive) == 0
                                 ? QStringLiteral("pause") : QStringLiteral("play"));
        if (direct.captured(2).compare("previous", Qt::CaseInsensitive) == 0)
            return previousTrack(trackRevision);
        return nextTrack(trackRevision);
    }
    if (busy || guide)
        return false;
    if (turn == Turn::ConfirmMove && signedIn && pinned()) {
        static const QRegularExpression yes("^(?:yes|yeah|yep|confirm|go ahead|do it)(?:,? (?:please|go ahead|do it))?[.!]*$",
                                            QRegularExpression::CaseInsensitiveOption);
        static const QRegularExpression no("^(?:no|nope|cancel|never ?mind|stop)(?:,? (?:thanks|please|thank you))?[.!]*$",
                                           QRegularExpression::CaseInsensitiveOption);
        const bool consent = yes.match(text.simplified()).hasMatch();
        if (consent || no.match(text.simplified()).hasMatch()) {
            confirmationTimeout.stop();
            say(tr("You"), text);
            if (!consent || turnRevision != trackRevision) {
                music.cancelMove();
                finishMove({}, consent ? tr("The track changed. Ask again to move the current music.")
                                       : tr("Cancelled. Both queues are unchanged."));
            } else {
                busy = true;
                turn = Turn::Move;
                show(tr("Checking the queue…"));
                if (turn == Turn::Move)
                    music.confirmMove();
            }
            return true;
        }
    }
    const auto mode = mcp::readOnlyRequest(text) ? Turn::Preview : isQuestion(text) ? Turn::Question : Turn::Request;
    if (!signedIn && mode != Turn::Question && modeLocal && pinned() && companion_->running() &&
        !companion_->busy()) {
        // A library lookup is not permission to play or to replace a running set.
        companion_->search(std::move(text), false);
        return true;
    }
    run(std::move(text), mode);
    return busy;
}

bool Backend::ask(QString question, const QString &revision) {
    question = question.trimmed();
    if (!pinned() || busy || guide || revision.isEmpty() || revision != trackRevision ||
        question.isEmpty())
        return false;
    if (!signedIn) {
        show(tr("Sign in with ChatGPT to ask the DJ about this track."));
        return false;
    }
    run(std::move(question), Turn::Question);
    return busy;
}

void Backend::run(QString prompt, Turn mode) {
    if (hqp_.assistantBusy()) {
        if (mode != Turn::Background)
            show(tr("Finish the HQPlayer question before asking the DJ."));
        return;
    }
    if (!signedIn || !pinned()) {
        show(tr("Sign in and pin a room first."));
        return;
    }
    const bool background = mode == Turn::Background;
    QString endpoint = url + "/mcp", bearer = token;
    if (modeLocal) {
        // The model reaches the same in-process engine as the buttons; there is no server.
        if (!embedded.running()) {
            if (!background)
                show(tr("Local playback is starting. Try again in a moment."));
            return;
        }
        endpoint = QStringLiteral("embedded:/mcp");
        bearer.clear();
    }
    // A new utterance is not consent to an earlier handoff. Dismiss the unsubmitted
    // move so a later “yes” can't be mistaken for permission to replace its queue.
    dismissMove();
    busy = true;
    turn = mode;
    turnProfile = profile;
    turnPrompt = mode == Turn::Request ? prompt.simplified() : QString();
    turnRevision = trackRevision;
    if (mode == Turn::Request)
        ++authority;
    const auto ticket = ++turnGeneration;
    auto launch = [this, ticket, mode, prompt = std::move(prompt), endpoint = std::move(endpoint),
                   bearer = std::move(bearer)](QString error) mutable {
        if (ticket != turnGeneration || turn != mode)
            return;
        if (!error.isEmpty()) {
            turn = Turn::None;
            busy = false;
            show(std::move(error));
            return;
        }
        afterWriter([this, ticket, mode, prompt = std::move(prompt), endpoint = std::move(endpoint),
                    bearer = std::move(bearer)](QString drainError) mutable {
            if (ticket != turnGeneration || turn != mode || !pinned())
                return;
            if (!drainError.isEmpty()) {
                turn = Turn::None;
                busy = false;
                show(std::move(drainError));
                return;
            }
            launchTurn(std::move(prompt), mode, std::move(endpoint), std::move(bearer));
        });
    };
    // Only a write turn takes ownership. Wait for the native/bridge queue writer to
    // stop, including an already submitted write, before giving Codex any tools.
    if (mode == Turn::Request)
        companion_->endCue(std::move(launch));
    else
        launch({});
    if (turn == mode && (writerDraining() || (mode == Turn::Request && companion_->steeringPending())))
        show(tr("Waiting for the current queue change…"));
}

void Backend::launchTurn(QString prompt, Turn mode, QString endpoint, QString bearer) {
    const auto ticket = turnGeneration;
    const bool background = mode == Turn::Background;
    if (mode == Turn::Question && turnRevision != trackRevision) {
        turn = Turn::None;
        busy = false;
        show(tr("The track changed before the question could be sent. Ask again."));
        return;
    }
    trace(QStringLiteral("model"), mode == Turn::Question ? QStringLiteral("Started a question")
                                   : mode == Turn::Preview ? QStringLiteral("Started a preview")
                                   : background ? QStringLiteral("Started a queue check")
                                                : QStringLiteral("Started a request"));
    QJsonObject current;
    for (const auto *key : {"title", "artist", "album", "state", "duration", "position"}) {
        if (const auto field = track.constFind(key); field != track.constEnd())
            current.insert(key, QJsonValue::fromVariant(*field));
    }
    QJsonObject ctx{{"current", current}};
    if (mode != Turn::Question) {
        ctx.insert("conversation", conversation);
        ctx.insert("local_time", QDateTime::currentDateTime().toString(Qt::ISODate));
        ctx.insert("active", active);
        if (!likes.isEmpty())
            ctx.insert("liked_tracks", QJsonValue::fromVariant(likes));
    }
    if (background) {
        ctx.insert("mode", "background");
        ctx.insert("trigger", "queue_low");
    } else {
        if (mode == Turn::Preview)
            ctx.insert("mode", "preview");
        if (mode == Turn::Question) {
            ctx.insert("mode", "question");
            ctx.insert("track_details", detailsText);
            prompt = tr("About %1: %2").arg(track.value("title").toString(), prompt);
        }
        say(tr("You"), prompt);
    }
    show(background ? tr("Checking the queue…") : tr("Listening…"));
    if (ticket != turnGeneration || turn != mode || !pinned())
        return;
    agent.run(endpoint, bearer, zoneId, mode == Turn::Question ? QString() : profile,
              QString::fromUtf8(QJsonDocument(ctx).toJson(QJsonDocument::Compact)), prompt);
}

void Backend::interview() {
    if (busy || active || guide)
        return;
    dismissMove();
    guide.emplace(profile, track);
    tasteRevision = QUuid::createUuid().toString(QUuid::Id128);
    if (pinned())
        music.loadRoomArtists();
    show({});
}

QVariantMap Backend::tasteStep() const {
    if (!guide)
        return {};
    auto page = guide->page();
    page.insert("revision", tasteRevision);
    return page;
}

bool Backend::answerTaste(QString action, QString choice) {
    if (!guide || busy)
        return false;
    if (action == "discard") {
        guide.reset();
        show({});
        return true;
    }
    if (action == "save" && guide->reviewing()) {
        if (profile != guide->original) {
            show(tr("Taste changed elsewhere. Close and restart to use the latest profile."));
            return false;
        }
        const auto next = guide->preview();
        const bool changedTaste = next != profile;
        if (!saveTaste(next, true))
            return false;
        guide.reset();
        show(changedTaste ? tr("Taste saved. Edit or undo in Profile.") : QString());
        return true;
    }
    if (!guide->answer(action, std::move(choice))) {
        if (action == "add" || action == "next" || action == "review")
            show(tr("Add one name at a time."));
        return false;
    }
    tasteRevision = QUuid::createUuid().toString(QUuid::Id128);
    show({});
    return true;
}

void Backend::skip() {
    if (!guide && saveTaste(profile, true))
        show({});
}

void Backend::halt(bool native) {
    ++authority;
    ++turnGeneration;
    confirmationTimeout.stop();
    const auto cancelled = std::exchange(turn, Turn::None);
    settle.stop();
    checkAfterTurn = false;
    active = false;
    music.cancelMove();
    stopAudio();
    busy = accountBusy;
    if (cancelled == Turn::Request || cancelled == Turn::Background || readOnly(cancelled))
        agent.cancel();
    // The listener or the app now owns the room; a DJ turn's queue snapshot is void.
    agent.releaseLease();
    if (native)
        companion_->endCue();
    status.clear();
    if (cancelled == Turn::Move || cancelled == Turn::ConfirmMove) {
        status = cancelled == Turn::ConfirmMove ? tr("Cancelled. Both queues are unchanged.")
                                                : tr("Cancelled. A change already sent may still take effect. Check both rooms.");
        say("DJ", status);
        trace(QStringLiteral("move"), QStringLiteral("Cancelled"));
    } else if (cancelled != Turn::None) {
        trace(QStringLiteral("model"), QStringLiteral("Cancelled"));
    }
    emit changed();
}

void Backend::stopWriter() {
    if (turn != Turn::None && !readOnly(turn)) {
        halt(false);
        return;
    }
    const bool wasActive = std::exchange(active, false);
    const bool wasListening = audio != Audio::None;
    stopAudio();
    settle.stop();
    checkAfterTurn = false;
    agent.releaseLease();
    if (wasListening)
        status.clear();
    if (wasActive || wasListening)
        emit changed();
}

void Backend::releaseLease() {
    ++authority;
    stopWriter();
    companion_->endCue();
}

void Backend::cancel() {
    if (hqp_.assistantBusy())
        agent.cancel();
    if (accountBusy) {
        accountBusy = false;
        agent.cancel();
    }
    halt(true);
}

void Backend::endModel() {
    halt(false);
    guide.reset();
    conversation.clear();
    show({});
}

void Backend::endSession() {
    halt(true);
    guide.reset();
    conversation.clear();
    show({});
}

QString Backend::transportAction() const {
    if (!pinned())
        return {};
    const auto state = track.value("state").toString().toLower();
    if (state == "playing")
        return "pause";
    if (state == "paused" || (state == "stopped" && !track.value("title").toString().isEmpty()))
        return "play";
    return {};
}

bool Backend::transport(const QString &action) {
    if (action.isEmpty() || action != transportAction())
        return false;
    return manualTransport(action, {});
}

bool Backend::manualTransport(QString action, QString revision) {
    const auto room = zoneId;
    stopWriter();
    const auto ticket = ++authority;
    const auto send = [this, action, revision, room, ticket] {
        if (ticket != authority || room != zoneId || !pinned() || (!revision.isEmpty() && revision != trackRevision))
            return false;
        if (action == "next" ? !canNext() : action == "previous" ? !canPrevious() : action != transportAction())
            return false;
        return music.transport(action);
    };
    if (!companion_->steeringPending() && !writerDraining())
        return send();
    companion_->endCue([this, send, ticket](QString error) {
        if (ticket != authority)
            return;
        if (!error.isEmpty()) {
            show(std::move(error));
            return;
        }
        afterWriter([this, send, ticket](QString drainError) {
            if (ticket != authority)
                return;
            if (!drainError.isEmpty())
                show(std::move(drainError));
            else if (!send())
                show(tr("Playback changed before the control could run. Try again."));
        });
    });
    return true;
}

bool Backend::saveProfile(QString text) {
    return saveTaste(std::move(text), false);
}

bool Backend::saveTaste(QString text, bool completedInterview) {
    QJsonObject updates;
    const bool changedTaste = profile != text;
    if (changedTaste) {
        auto updated = revisions;
        updated.prepend(
            QVariantMap{{"date", QDateTime::currentDateTime().toString(Qt::ISODate)}, {"text", profile}});
        updates.insert("profile", std::move(text));
        updates.insert("revisions", QJsonValue::fromVariant(updated));
    }
    if (completedInterview && !interviewed)
        updates.insert("interviewed", true);
    if (!persist(std::move(updates)))
        return false;
    if (changedTaste)
        trace(QStringLiteral("profile"), QStringLiteral("Taste saved"));
    return true;
}

void Backend::undo() {
    if (revisions.isEmpty())
        return;
    auto updated = revisions;
    const auto profile = updated.takeFirst().toMap().value("text").toString();
    if (persist({{"profile", profile}, {"revisions", QJsonValue::fromVariant(updated)}})) {
        trace(QStringLiteral("profile"), QStringLiteral("Taste change undone"));
        show(tr("Taste change undone."));
    }
}
