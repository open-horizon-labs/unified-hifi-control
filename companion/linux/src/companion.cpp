#include "companion.h"
#include "music.h"
#include <QClipboard>
#include <QDir>
#include <QGuiApplication>
#include <QJsonArray>
#include <QJsonDocument>
#include <QSaveFile>
#include <algorithm>
#include <iterator>
#include <utility>

namespace {
constexpr const char *RoonIdentity[] = {"roonCoreID", "roonBrokerID"};

void retainFields(QVariantMap &config, const QVariantMap &saved,
                  std::initializer_list<const char *> fields) {
    for (const auto *field : fields) {
        if (saved.contains(field))
            config[field] = saved.value(field);
        else
            config.remove(field);
    }
}

bool sameRoonAddress(const QVariantMap &a, const QVariantMap &b) {
    const auto serverId = [](const QVariantMap &config) {
        const auto id = config.value("roonServerID").toString();
        return id.isEmpty() && config.value("roonHost").toString().isEmpty()
            ? config.value("roonCoreID").toString() : id;
    };
    return a.value("roonHost").toString() == b.value("roonHost").toString()
        && a.value("roonPort", 9330).toInt() == b.value("roonPort", 9330).toInt()
        && serverId(a) == serverId(b);
}
} // namespace

Companion::Companion(Embedded *engine, Music *music, QString directory, QObject *parent)
    : QObject(parent), m_engine(engine), m_music(music), m_path(QDir(directory).filePath("players.json")) {
    QFile file(m_path);
    if (file.exists()) {
        if (file.open(QIODevice::ReadOnly))
            m_config = QJsonDocument::fromJson(file.readAll()).object().toVariantMap();
        if (m_config.isEmpty())
            m_notice = tr("Couldn’t read saved players. Check the file permissions or reconnect.");
    }
    // The authorizing state can change before the first zone exists. Once
    // connected, the Rust bus is the wake-up source for room changes.
    m_statusTimer.setInterval(1000);
    connect(&m_statusTimer, &QTimer::timeout, this, &Companion::updateStatus);
    connect(engine, &Embedded::runningChanged, this, [this] {
        if (m_engine->running() || !m_running)
            return;
        m_running = false;
        ++m_request;
        invalidateStatus();
        m_connection.clear();
        m_library = "disabled";
        m_devices.clear();
        m_devicesPending = m_devicesAgain = false;
        m_devicesRequest = 0;
        resetSelections();
        m_nativeEnding = false;
        m_writeRequest = 0;
        const auto stopped = tr("Local playback stopped. Refresh to reconnect.");
        const auto id = m_request;
        finishDrain(stopped);
        if (id == m_request)
            finish(stopped);
        emit runningChanged();
    });
    connect(engine, &Embedded::changed, this, [this] {
        if (!m_statusTimer.isActive())
            updateStatus();
        if (m_watchDevices)
            refreshDevices();
    });
}

Companion::~Companion() {
    if (m_roomCancelled)
        m_roomCancelled->store(true);
}

QVariantMap Companion::settings() const {
    auto result = m_config;
    result["maTokenSaved"] = !result.take("maToken").toString().isEmpty();
    result["lmsPasswordSaved"] = !result.take("lmsPassword").toString().isEmpty();
    result["hqpPasswordSaved"] = !result.take("hqpPassword").toString().isEmpty();
    return result;
}

bool Companion::hasHqpWebLogin() const {
    return m_config.value("hqplayer").toBool() &&
           !m_config.value("hqpUsername").toString().isEmpty() &&
           !m_config.value("hqpPassword").toString().isEmpty();
}

bool Companion::prepareHqpConfig(QVariantMap &config, const QVariantMap &saved) {
    const bool clear = config.take("clearHqpPassword").toBool();
    config.remove("hqpPasswordSaved");
    if (!config.value("hqplayer").toBool()) {
        config.remove("hqpUsername");
        config.remove("hqpPassword");
        config.remove("hqpWebPort");
        return true;
    }
    const auto input = config.value("hqpWebPort").toString().trimmed();
    if (input.isEmpty()) {
        config.remove("hqpWebPort");
    } else {
        bool ok;
        const auto port = input.toUShort(&ok);
        if (!ok || !port)
            return false;
        config["hqpWebPort"] = int(port);
    }
    const auto username = config.value("hqpUsername").toString();
    const auto password = config.value("hqpPassword").toString();
    // Omitting a port means the stock port. A blank password may retain an
    // existing one only for the same native and web endpoints AND account.
    const bool sameEndpoint =
        config.value("hqpHost").toString().trimmed() == saved.value("hqpHost").toString().trimmed() &&
        config.value("hqpPort", 4321).toInt() == saved.value("hqpPort", 4321).toInt() &&
        config.value("hqpWebPort", 8088).toInt() == saved.value("hqpWebPort", 8088).toInt();
    if (username.isEmpty() || clear || password.isEmpty())
        config.remove("hqpPassword");
    if (username.isEmpty() || (!sameEndpoint && password.isEmpty() &&
                               username == saved.value("hqpUsername").toString())) {
        config.remove("hqpUsername");
    } else if (!clear && password.isEmpty() && sameEndpoint &&
               username == saved.value("hqpUsername").toString() && saved.contains("hqpPassword")) {
        config["hqpPassword"] = saved.value("hqpPassword");
    }
    return true;
}

bool Companion::persist(const QVariantMap &config) {
    if (config.isEmpty())
        return !QFile::exists(m_path) || QFile::remove(m_path);
    QSaveFile file(m_path);
    const auto data = QJsonDocument::fromVariant(config).toJson(QJsonDocument::Compact);
    return QDir().mkpath(QFileInfo(m_path).absolutePath()) && file.open(QIODevice::WriteOnly)
        && file.setPermissions(QFileDevice::ReadOwner | QFileDevice::WriteOwner)
        && file.write(data) == data.size() && file.commit();
}

quint64 Companion::begin(bool roomRequest) {
    const auto id = ++m_request;
    m_notice.clear();
    m_roomRequest = roomRequest;
    const bool wasBusy = std::exchange(m_busy, true);
    emit changed();
    if (!wasBusy && id == m_request)
        emit busyChanged();
    return id;
}

void Companion::finish(QString notice) {
    const auto id = m_request;
    m_notice = std::move(notice);
    m_roomRequest = false;
    const bool wasBusy = std::exchange(m_busy, false);
    // QML settles synchronously on busyChanged and can begin the next operation.
    // Publish its result (including derived settings bindings) first.
    emit changed();
    if (id != m_request)
        return;
    if (wasBusy)
        emit busyChanged();
    if (id == m_request && !m_notice.isEmpty())
        emit message(m_notice);
}

void Companion::execute(QJsonObject request, std::function<void(QJsonValue)> apply) {
    const bool scoped = request.contains("room");
    const auto id = begin(scoped);
    if (id != m_request)
        return;
    auto done = [this, id, apply = std::move(apply)](QJsonValue data, QString error) {
        if (m_request != id)
            return;
        if (error.isEmpty())
            apply(std::move(data));
        if (m_request == id)
            finish(std::move(error));
    };
    if (scoped)
        callRoom(std::move(request), std::move(done));
    else
        m_engine->call(std::move(request), this, std::move(done));
}

void Companion::restore() {
    if (!local() || running() || busy())
        return;
    m_switching = true;
    const auto id = begin();
    if (id == m_request)
        restart(m_config, false);
}

void Companion::discover() {
    if (busy())
        return;
    m_servers.clear();
    execute({{"op", "discoverRoon"}}, [this](QJsonValue value) { m_servers = value.toVariant().toList(); });
}

void Companion::connectLocal(QVariantMap config) {
    if (busy())
        return;
    for (const auto *key : {"roonPort", "lmsPort", "maPort", "hqpPort"}) {
        if (config.contains(key))
            config[key] = config.value(key).toInt();
    }
    if (!prepareHqpConfig(config, m_config))
        return finish(tr("Enter an HQPlayer web port between 1 and 65535."));
    // A toggle pauses the provider; only explicit disconnect forgets the setup.
    // For disabled providers retain saved fields, never an unfinished draft.
    if (!config.value("roon").toBool())
        retainFields(config, m_config, {"roonHost", "roonPort", "roonServerID", "roonCoreID",
                                       "roonBrokerID", "roonLibrary"});
    else if (!config.value("roonLibrary", !config.value("roonCoreID").toString().isEmpty()).toBool()) {
        if (sameRoonAddress(config, m_config))
            retainFields(config, m_config, {"roonCoreID", "roonBrokerID"});
        else {
            config.remove("roonCoreID");
            config.remove("roonBrokerID");
        }
    } else if (config.value("roonCoreID").toString().isEmpty()) {
        config["roonCoreID"] = config.value("roonServerID").toString();
    }
    // Never forward an old credential to a changed host, port, account or transport.
    auto retain = [&](const char *enabled, const char *key, const char *clear,
                      std::initializer_list<std::pair<const char *, QVariant>> fields) {
        const bool forget = config.take(clear).toBool();
        if (!config.value(enabled).toBool()) {
            for (const auto &field : fields)
                retainFields(config, m_config, {field.first});
            retainFields(config, m_config, {key});
        } else if (forget) {
            config.remove(key);
        } else if (config.value(key).toString().isEmpty()) {
            config.remove(key);
            if (m_config.contains(key)
                && std::all_of(fields.begin(), fields.end(), [&](const auto &field) {
                    return config.value(field.first, field.second).toString()
                        == m_config.value(field.first, field.second).toString();
                }))
                config[key] = m_config.value(key);
        }
    };
    retain("lms", "lmsPassword", "clearLmsPassword",
           {{"lmsHost", {}}, {"lmsPort", 9000}, {"lmsUser", {}}});
    retain("musicAssistant", "maToken", "clearMaToken",
           {{"maHost", {}}, {"maPort", 8095}, {"maTLS", true}});
    if (!config.value("hqplayer").toBool())
        retainFields(config, m_config, {"hqpHost", "hqpPort", "hqpWebPort", "hqpUsername", "hqpPassword"});

    config.remove("listener");
    if (m_config.contains("listener") && sameRoonAddress(config, m_config)
        && std::all_of(std::begin(RoonIdentity), std::end(RoonIdentity), [&](const char *key) {
            return config.value(key).toString() == m_config.value(key).toString();
        }))
        config["listener"] = m_config.value("listener");

    m_switching = true;
    const auto id = begin();
    if (id != m_request)
        return;
    if (running() && config == m_config) {
        m_switching = false;
        return finish(persist(config) ? QString() : tr("Couldn’t save the player settings."));
    }
    restart(std::move(config), true);
}

void Companion::restart(QVariantMap config, bool save, QJsonObject server) {
    m_switching = true;
    const auto id = m_request;
    const bool stop = local() || m_engine->running();
    drainNative();
    const bool wasRunning = std::exchange(m_running, false);
    invalidateStatus();
    m_connection.clear();
    m_library = "disabled";
    m_devices.clear();
    m_devicesPending = m_devicesAgain = false;
    m_devicesRequest = 0;
    resetSelections();
    if (stop)
        m_music->connectBridge({}, {});
    if (id != m_request)
        return;
    if (stop) {
        afterDrain([this, id, save, config = std::move(config), server = std::move(server)](QString) mutable {
            if (id != m_request)
                return;
            m_engine->call({{"op", "stop"}}, this,
                           [this, id, save, config = std::move(config), server = std::move(server)]
                           (QJsonValue, QString error) mutable {
                if (id != m_request)
                    return;
                if (!error.isEmpty()) {
                    m_switching = false;
                    return finish(error);
                }
                start(std::move(config), save, id, std::move(server));
            });
        });
    } else {
        start(std::move(config), save, id, std::move(server));
    }
    emit changed();
    if (id == m_request && wasRunning)
        emit runningChanged();
}

void Companion::start(QVariantMap config, bool save, quint64 id, QJsonObject server, QString rejected) {
    auto options = QJsonObject::fromVariantMap(config);
    options.insert("journal", true);
    if (!config.value("roonLibrary", !config.value("roonCoreID").toString().isEmpty()).toBool()) {
        options.remove("roonCoreID");
        options.remove("roonBrokerID");
    }
    if (!config.value("lms").toBool())
        options.remove("lmsPassword");
    if (!config.value("musicAssistant").toBool())
        options.remove("maToken");
    if (!config.value("hqplayer").toBool())
        options.remove("hqpPassword");
    if (!server.isEmpty()) {
        options["roonHost"] = server["host"];
        options["roonPort"] = server["port"];
    }
    m_engine->call({{"op", "start"}, {"config", options}}, this,
                   [this, id, config = std::move(config), save, rejected = std::move(rejected)]
                   (QJsonValue data, QString error) {
        if (id != m_request)
            return;
        if (!error.isEmpty()) {
            if (save && local())
                return start(m_config, false, id, {}, error);
            m_switching = false;
            return finish(rejected.isEmpty() ? error
                          : tr("%1 Couldn’t reconnect using the previous settings: %2").arg(rejected, error));
        }
        const auto roonIssue = data["roonIssue"].toString();
        m_config = config;
        m_running = true;
        m_roonUnavailable = !roonIssue.isEmpty();
        if (m_roonUnavailable) {
            m_connection["state"] = "offline";
            m_library = m_config.value("roonLibrary").toBool() ? "unavailable" : "disabled";
        }
        const bool saved = !save || persist(config);
        m_music->useEmbedded(m_engine);
        if (id != m_request)
            return;
        emit modeChanged(true);
        if (id != m_request)
            return;
        m_switching = false;
        updateStatus();
        if (!rejected.isEmpty())
            finish(roonIssue.isEmpty() ? tr("%1 Reconnected using the previous player settings.").arg(rejected)
                                      : tr("%1 Previous player settings restored: %2").arg(rejected, roonIssue));
        else
            finish(saved ? roonIssue : tr("Connected for now. Couldn’t save the player settings."));
        // finish can synchronously start a room read or another settings operation.
        if (m_running)
            emit runningChanged();
    });
}

void Companion::leaveLocal() {
    const bool native = local() || m_switching;
    if (!native) {
        resetSelections();
        if (busy()) {
            ++m_request;
            finish(tr("The connection changed. Try again."));
        } else {
            emit changed();
        }
        return;
    }
    drainNative();
    invalidateStatus();
    m_connection.clear();
    m_library = "disabled";
    m_devices.clear();
    m_devicesPending = m_devicesAgain = false;
    m_devicesRequest = 0;
    m_servers.clear();
    m_config.clear();
    resetSelections();
    const bool wasRunning = std::exchange(m_running, false);
    m_switching = true;
    const auto id = begin();
    if (id != m_request)
        return;

    const bool removed = persist({});
    afterDrain([this, id, removed](QString) {
        if (id != m_request)
            return;
        m_engine->call({{"op", "stop"}}, this, [this, id, removed](QJsonValue, QString error) {
            if (id != m_request)
                return;
            m_switching = false;
            finish(!error.isEmpty() || removed ? error : tr("Disconnected. Couldn’t remove the saved player credentials."));
        });
    });
    m_music->connectBridge({}, {});
    if (id != m_request)
        return;
    emit modeChanged(false);
    if (id == m_request && wasRunning)
        emit runningChanged();
}

void Companion::disconnectLocal() {
    if (!busy())
        leaveLocal();
}

void Companion::refresh() {
    if (busy())
        return;
    if (local() && !running())
        return restore();
    emit refreshFavorite();
    if (running() && m_config.value("roon").toBool()) {
        const auto id = begin();
        if (id != m_request)
            return;
        m_engine->call({{"op", "refreshRoon"}}, this, [this, id](QJsonValue result, QString error) {
            if (id != m_request)
                return;
            if (result == "offline") {
                const auto unavailable = tr("Couldn’t reach Roon Server. Check your network, then refresh.");
                const auto serverID = m_config.value("roonServerID").toString();
                // A manual endpoint retries on its own. For a discovered server, resolve
                // the saved identity before tearing down other working players.
                if (serverID.isEmpty() || !m_config.value("roonHost").toString().isEmpty())
                    return finish(unavailable);
                m_engine->call({{"op", "discoverRoon"}}, this,
                               [this, id, serverID, unavailable](QJsonValue value, QString error) {
                    if (id != m_request)
                        return;
                    if (!error.isEmpty())
                        return finish(error);
                    const auto servers = value.toArray();
                    for (const QJsonValue &server : servers) {
                        if (server["id"] != serverID)
                            continue;
                        // The old endpoint can recover while discovery is running.
                        m_engine->call({{"op", "roonConnection"}}, this,
                                       [this, id, server](QJsonValue info, QString error) {
                            if (id != m_request)
                                return;
                            if (!error.isEmpty())
                                return finish(error);
                            const auto state = info["state"].toString();
                            if (state == "authorizing" || state == "connected") {
                                updateStatus();
                                return finish();
                            }
                            restart(m_config, false, server.toObject());
                        });
                        return;
                    }
                    finish(unavailable);
                });
                return;
            }
            m_music->refresh();
            updateStatus();
            if (id == m_request)
                finish(error);
        });
    } else {
        m_music->refresh();
    }
}

void Companion::retryApproval() {
    if (running() && !busy() && m_connection.value("state") == "authorizing") {
        execute({{"op", "retryRoonRegistration"}}, [this](QJsonValue) {
            invalidateStatus();
            m_connection["state"] = "connecting";
            updateStatus();
        });
    }
}

void Companion::useDirectRoon(QString directID, bool enabled) {
    if (!running() || busy() || m_connection.value("state") != "authorizing"
        || directID.isEmpty() || m_connection.value("directID") != directID)
        return;
    QJsonObject request{{"op", "useDirectRoon"}, {"directID", directID}, {"enabled", enabled}};
    if (enabled)
        request["listener"] = m_config.value("listener").toString();
    execute(std::move(request), [this](QJsonValue) { updateStatus(); });
}

void Companion::invalidateStatus() {
    ++m_statusRevision;
    m_statusPending = m_statusAgain = false;
    m_statusTimer.stop();
}

void Companion::updateStatus() {
    if (!running() || m_switching || m_roonUnavailable || !m_config.value("roon").toBool())
        return;
    if (m_statusPending) {
        m_statusAgain = true;
        return;
    }
    m_statusPending = true;
    m_engine->call({{"op", "roonConnection"}}, this, [this, revision = m_statusRevision]
                   (QJsonValue value, QString error) {
        if (revision != m_statusRevision)
            return;
        auto info = value.toObject().toVariantMap();
        info["extensionName"] = info.value("extension");
        info["serverName"] = info.value("server");
        info["name"] = info.value("server");
        if (!error.isEmpty())
            info["state"] = "offline";
        m_engine->call({{"op", "libraryStatus"}}, this, [this, info, revision](QJsonValue status, QString) {
            if (revision != m_statusRevision)
                return;
            m_statusPending = false;
            const bool again = std::exchange(m_statusAgain, false);
            const auto library = status.toString("unavailable");
            if (info.value("state") != "connected" || library == "connecting" || library == "pairing") {
                if (!m_statusTimer.isActive())
                    m_statusTimer.start();
            } else {
                m_statusTimer.stop();
            }
            if (m_library != library || m_connection != info) {
                m_connection = info;
                m_library = library;
                if (!libraryReady()) {
                    m_profiles.clear();
                    m_profile.clear();
                    resetLibrarySelection();
                }
                emit changed();
            }
            if (again && revision == m_statusRevision)
                updateStatus();
        });
    });
}

void Companion::loadDevices() {
    if (!running() || busy() || !m_config.value("devices").toBool())
        return;
    const auto id = begin();
    if (id == m_request) {
        m_watchDevices = true;
        m_devicesRequest = id;
        refreshDevices();
    }
}

void Companion::refreshDevices() {
    if (!running() || m_switching || !m_config.value("devices").toBool())
        return;
    if (m_devicesPending) {
        m_devicesAgain = true;
        return;
    }
    m_devicesPending = true;
    const auto id = std::exchange(m_devicesRequest, 0);
    m_engine->call({{"op", "devices"}}, this, [this, id](QJsonValue value, QString error) {
        if (!running() || m_switching)
            return;
        m_devicesPending = false;
        const bool again = std::exchange(m_devicesAgain, false);
        bool updated = false;
        if (error.isEmpty()) {
            auto devices = value.toObject().toVariantMap();
            updated = m_devices != devices;
            if (updated)
                m_devices = std::move(devices);
        }
        if (id != 0 && id == m_request)
            finish(error);
        else if (updated)
            emit changed();
        if (again || m_devicesRequest)
            refreshDevices();
    });
}

void Companion::link(QString deviceID) {
    if (!running() || busy() || m_room.isEmpty())
        return;
    QJsonObject request{{"op", "link"}, {"room", m_room}};
    if (!deviceID.isEmpty())
        request["device"] = deviceID;
    execute(request, [this](QJsonValue) { m_music->refresh(); });
}

void Companion::clearDiagnostics() {
    m_diagnostics.clear();
    emit changed();
}

void Companion::record(QString stage, QString detail) {
    m_diagnostics.append(QVariantMap{{"stage", std::move(stage)}, {"detail", std::move(detail)}});
    emit changed();
}

void Companion::copyDiagnostics() {
    QStringList lines;
    for (const auto &entry : std::as_const(m_diagnostics)) {
        const auto row = entry.toMap();
        lines << row.value("stage").toString() + ": " + row.value("detail").toString();
    }
    QGuiApplication::clipboard()->setText(lines.join('\n'));
}
