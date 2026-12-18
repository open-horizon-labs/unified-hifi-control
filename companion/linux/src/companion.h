#pragma once
#include "embedded.h"
#include <QTimer>
#include <QVariant>
#include <vector>

class Music;

// View state only. References, history, queue ownership and playback decisions
// live in the Rust session; a new room invalidates every pending selection.
class Companion final : public QObject {
    Q_OBJECT
    Q_PROPERTY(bool local READ local NOTIFY changed)
    Q_PROPERTY(bool running READ running NOTIFY runningChanged)
    Q_PROPERTY(bool busy READ busy NOTIFY busyChanged)
    Q_PROPERTY(bool active READ active NOTIFY changed)
    Q_PROPERTY(QString notice READ notice NOTIFY changed)
    Q_PROPERTY(QString confirmation READ confirmation NOTIFY changed)
    Q_PROPERTY(QString libraryStatus READ libraryStatus NOTIFY changed)
    Q_PROPERTY(QString profile READ profile NOTIFY changed)
    Q_PROPERTY(QVariantMap settings READ settings NOTIFY changed)
    Q_PROPERTY(QVariantMap connection READ connection NOTIFY changed)
    Q_PROPERTY(QVariantMap devices READ devices NOTIFY changed)
    Q_PROPERTY(QVariantMap marks READ marks NOTIFY changed)
    Q_PROPERTY(QVariantList servers READ servers NOTIFY changed)
    Q_PROPERTY(QVariantList diagnostics READ diagnostics NOTIFY changed)
    Q_PROPERTY(QVariantList preview READ preview NOTIFY changed)
    Q_PROPERTY(QVariantList history READ history NOTIFY changed)
    Q_PROPERTY(QVariantList profiles READ profiles NOTIFY changed)
    Q_PROPERTY(QVariantList albums READ albums NOTIFY changed)
    Q_PROPERTY(bool hasMore READ hasMore NOTIFY changed)
public:
    Companion(Embedded *engine, Music *music, QString directory, QObject *parent = nullptr);
    ~Companion() override;
    bool local() const { return !m_config.isEmpty(); }
    bool running() const { return m_running; }
    bool busy() const { return m_busy; }
    bool active() const { return m_active; }
    QString notice() const { return m_notice; }
    QString confirmation() const { return m_confirmation; }
    QString libraryStatus() const { return m_library; }
    QString profile() const { return m_profile; }
    // Library loads profiles lazily. Before it opens, the engine can validate
    // the listener saved for this server without guessing from a display name.
    QString favoriteProfile() const {
        return m_profiles.isEmpty() ? m_config.value("listener").toString() : m_profile;
    }
    QVariantMap settings() const;
    bool hasHqpWebLogin() const;
    QVariantMap connection() const { return m_connection; }
    QVariantMap devices() const { return m_devices; }
    QVariantMap marks() const { return m_marks; }
    QVariantList servers() const { return m_servers; }
    QVariantList diagnostics() const { return m_diagnostics; }
    QVariantList preview() const { return m_preview; }
    QVariantList history() const { return m_history; }
    QVariantList profiles() const { return m_profiles; }
    QVariantList albums() const { return m_albums; }
    bool hasMore() const { return m_next >= 0; }

    void restore();
    void leaveLocal();
    void pin(QString room);
    void record(QString stage, QString detail);
    void observe();
    bool steeringPending() const;
    void endCue(std::function<void(QString)> done = {});
    using SteeringGate = std::function<void(std::function<void(bool)>)>;
    void setSteeringGate(SteeringGate gate) { m_steeringGate = std::move(gate); }
    void setPreferences(QString text) { m_preferences = std::move(text); }
    Q_INVOKABLE void discover();
    Q_INVOKABLE void connectLocal(QVariantMap config);
    Q_INVOKABLE void disconnectLocal();
    Q_INVOKABLE void refresh();
    Q_INVOKABLE void retryApproval();
    Q_INVOKABLE void useDirectRoon(QString directID, bool enabled);
    Q_INVOKABLE void loadDevices();
    Q_INVOKABLE void link(QString deviceID);
    Q_INVOKABLE void loadHistory(QVariantMap filters);
    Q_INVOKABLE void clearHistory();
    Q_INVOKABLE void clearDiagnostics();
    Q_INVOKABLE void copyDiagnostics();
    Q_INVOKABLE void loadProfiles();
    Q_INVOKABLE void selectProfile(QString id);
    Q_INVOKABLE void browse(QString shelf, QString query, bool more);
    Q_INVOKABLE void mark(QString id, QString shelf, QString action);
    Q_INVOKABLE void playCatalog(QString id, bool enqueue);
    Q_INVOKABLE void search(QString query, bool mix);
    Q_INVOKABLE void removePreview(int index);
    Q_INVOKABLE void cue(QString action, QVariantList tracks = {}, QString query = {});
    void feedback(QString vote, QVariantMap track);

signals:
    void changed();
    void busyChanged();
    void runningChanged();
    void message(QString text);
    void modeChanged(bool local);
    void refreshFavorite();
    void steering();

private:
    friend class HqpTest;
    static bool prepareHqpConfig(QVariantMap &config, const QVariantMap &saved);
    Embedded *m_engine;
    Music *m_music;
    const QString m_path;
    QVariantMap m_config, m_connection, m_devices, m_marks;
    QVariantList m_servers, m_diagnostics, m_preview, m_history, m_profiles, m_albums;
    QString m_notice, m_confirmation, m_profile, m_preferences, m_room, m_shelf, m_query;
    QString m_library = "disabled";
    qint64 m_next = -1;
    bool m_running = false, m_switching = false, m_roomRequest = false;
    bool m_busy = false, m_active = false, m_observing = false, m_observeAgain = false;
    bool m_performing = false, m_previewing = false;
    bool m_nativeEnding = false, m_catalogPending = false, m_bridgeSending = false;
    bool m_watchDevices = false, m_devicesPending = false, m_devicesAgain = false;
    quint64 m_writeRequest = 0, m_steeringRevision = 0, m_devicesRequest = 0;
    QString m_drainError;
    SteeringGate m_steeringGate;
    std::vector<std::function<void(QString)>> m_drainWaiters;
    bool m_statusPending = false, m_statusAgain = false, m_roonUnavailable = false;
    quint64 m_request = 0, m_sequence = 0, m_scope = 0, m_statusRevision = 0;
    Embedded::Cancellation m_roomCancelled;
    QTimer m_statusTimer;
    quint64 begin(bool roomRequest = false);
    void finish(QString notice = {});
    void execute(QJsonObject request, std::function<void(QJsonValue)> apply);
    void start(QVariantMap config, bool save, quint64 id, QJsonObject server, QString rejected = {});
    void restart(QVariantMap config, bool save, QJsonObject server = {});
    bool persist(const QVariantMap &config);
    void invalidateStatus();
    void updateStatus();
    void refreshDevices();
    void resetSelections();
    void resetLibrarySelection();
    bool libraryReady() const;
    bool catalogPlayback() const;
    bool currentAlbum(const QString &id) const;
    bool currentPreview(const QVariantList &tracks) const;
    void callRoom(QJsonObject request, Embedded::Reply callback);
    bool nativeSteering() const;
    void steer(quint64 request, std::function<void()> perform);
    void drainNative();
    void afterDrain(std::function<void(QString)> callback);
    void finishDrain(QString error);
    void sendBridge(QVariantList tracks, bool append, qsizetype index, quint64 request);
};
