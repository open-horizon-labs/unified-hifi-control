#pragma once

#include <QHash>
#include <QJsonArray>
#include <QJsonObject>
#include <QNetworkAccessManager>
#include <QObject>
#include <QPointer>
#include <QTimer>
#include <QUrl>
#include <QVariant>

#include <atomic>
#include <functional>
#include <memory>
#include <optional>

class Embedded;
class QNetworkReply;
class QNetworkRequest;

// Projections of the shared engine's native ops (src/phone.rs), free of Music
// state so they stay testable without a running engine.
namespace MusicLocal {
// A `queue` op page as Music::queue(): status, items {title, artist, album,
// durationSeconds?, current?}, truncated and next (absent at the end).
QVariantMap queuePage(const QJsonObject &page, qint64 offset, const QVariantMap &track);
// A `rooms` entry's volume as a bridge volume_control, or {} without a usable range.
QJsonObject volumeControl(const QJsonObject &room);
// The image MIME type of decoded artwork bytes, or empty when it isn't a known image.
QByteArray imageType(const QByteArray &bytes);
} // namespace MusicLocal

class Music : public QObject
{
    Q_OBJECT

public:
    using Reply = std::function<void(QJsonValue data, QString error)>;

    explicit Music(QObject *parent = nullptr);
    ~Music() override;

    // Leaves local mode and connects the bridge; an empty URL disconnects.
    Q_INVOKABLE void connectBridge(QString baseUrl, QString token);
    // Leaves the bridge and follows the shared in-process engine while it runs.
    void useEmbedded(Embedded *engine);
    bool local() const { return m_local; }
    const QJsonObject &recording() const { return m_recording; }
    Q_INVOKABLE void selectZone(QString id);
    Q_INVOKABLE void refresh();
    Q_INVOKABLE void details();
    void checkQueue();
    void readQueue();
    // Appends the next page of a ready queue that has `next`.
    void loadMoreQueue();
    QVariantMap queue() const { return m_queue; }
    void loadRoomArtists();
    // play, pause, next or previous in the pinned room.
    bool transport(const QString &action);
    // Absolute position in the current track; requires track canSeek.
    bool seek(double seconds);
    // One MCP tool on the bridge, with unwrapped data. A stale reply settles
    // with an error, not data from the previous connection or room.
    void bridgeTool(QString name, QJsonObject arguments, Reply callback);
    // The bridge's Roon profiles for the selected room; empty when it has none to offer.
    void roonProfiles(std::function<void(QJsonArray)> callback);
    void movePlayback(const QString &room, const QString &action);
    void cancelMove();
    bool handoffDraining() const { return bool(m_moveWrite); }
    QVariantMap volume() const;
    bool setVolume(double value, const QString &revision);
    bool loadingDetails() const { return m_nativeReply || m_cloudReply; }
    QString sources() const { return m_sources; }
    QVariantMap lyrics() const { return m_lyrics; }
    void bootstrap(QString url,QString secret);

signals:
    void zonesChanged(QVariantList zones);
    void hqPlayerSampled(const QJsonObject &direct);
    // title, artist, album, art, state, duration and position (seconds, 0 when
    // unknown), positionAt (epoch ms of the position sample, 0 when unknown),
    // recordingRevision (opaque, empty when unknown), canSeek, canSkip,
    // canSearch, canQueue, canReadQueue. Always all keys.
    void trackChanged(QVariantMap track);
    void volumeChanged();
    // Text, not markup: source material can contain arbitrary text.
    void detailsChanged(QString details);
    void failed(QString error);
    // Initial hydration, artwork, progress, volume and other zones do not trigger steering.
    void playbackChanged();
    void queueLow();
    void queueChanged();
    void roomArtists(QStringList artists);
    void connected(QString url,QString session);
    void handoffSubmitted();
    void handoffDrained(QString uncertainty);
    void moveFinished(QString target, QString message);

private:
    using ToolResult = std::function<void(QJsonValue data, QString error, QString code)>;
    using Finished = std::function<void(QNetworkReply *, QString error)>;

    // One request purpose. A newer request or drop() discards the older reply,
    // whether it travels over the bridge or through the embedded engine.
    struct Lane {
        QNetworkReply *reply = nullptr;
        quint64 serial = 0;
        bool local = false;
        explicit operator bool() const { return reply || local; }
    };

    static void drop(Lane &lane);
    bool online() const;
    bool resetConnection();
    void followEngine();
    QNetworkRequest request(const QUrl &url) const;
    QUrl endpoint(const QString &path) const;
    void watchReply(QNetworkReply *&slot, QNetworkReply *reply, int timeoutMs, qint64 limit,
                    Finished finished);
    QString replyError(const QNetworkReply *reply) const;
    void call(Lane &lane, const QString &tool, QJsonObject arguments, int timeoutMs, ToolResult finished);
    void op(Lane &lane, QJsonObject request, int timeoutMs, Reply finished, bool roomWrite = false);
    void engineCall(Lane &lane, int timeoutMs, std::function<void(Reply)> send, Reply finished);
    void control(QJsonValue action, bool skips, bool seeking = false);
    void readQueuePage(Lane &lane, qint64 offset, std::function<void(QVariantMap, QString)> finished);
    void readDestination();
    void submitMove();
    void interruptMove();
    void checkMove();
    void endMove(QString error);
    void openEvents();
    void consumeEvent(const QJsonObject &event);
    void loadZones();
    void loadRooms();
    void applyRooms(const QJsonArray &rooms, bool readback);
    bool applyRoom(const QJsonObject &room, const QJsonObject &current, bool sameItem);
    void observeVolume(QJsonObject control, bool readback = false);
    void sendVolume();
    bool resetVolume();
    void loadPlayback(bool refreshArtwork = false);
    void applyPlayback(const QJsonObject &item, const QString &state,
                       std::optional<QString> imageKey, bool refreshArtwork = false, bool touched = false,
                       bool recordingChanged = false);
    void loadArtwork();
    void readBridgeDetails();
    void clearPlayback();
    QVariantMap blankTrack() const;
    void setQueue(QVariantMap queue);
    bool resetQueue();
    bool clearDetails();
    void publishDetails();

    struct Move {
        QString target, room, action, state, recordingRevision;
        QVariantMap recording;
        QJsonObject guards;
        int observations = 0;
    };
    Move m_move;
    Lane m_moveReply, m_moveWrite;
    quint64 m_moveGeneration = 0;
    QTimer m_moveCheck;
    QTimer m_reconnect;
    QTimer m_reloadZones;
    QTimer m_roomPoll;
    QTimer m_streamIdle;
    QTimer m_volumeDelay, m_volumeReadback;
    QJsonObject m_control;
    QString m_volumeRevision;
    std::optional<double> m_target, m_sent;
    double m_volumeExpected = 0, m_volumeFrom = 0;
    QUrl m_base;
    QByteArray m_token;
    QPointer<Embedded> m_engine;
    std::shared_ptr<std::atomic_bool> m_roomWriteCancelled;
    bool m_local = false;
    QString m_zone;
    QVariantList m_zones;
    QHash<QString, QString> m_seenNames;
    QVariantMap m_track;
    QVariantMap m_queue;
    std::optional<QString> m_imageKey;
    QJsonObject m_recording;
    std::optional<double> m_positionSample;
    QString m_nativeDetails;
    QString m_cloudDetails;
    QString m_sources;
    QVariantMap m_lyrics;
    bool m_detailsVisible = false;
    bool m_havePlayback = false;
    bool m_haveZones = false;
    // Local rooms: a change during a read asks for one more; a volume write
    // settles only on a snapshot requested after its reply.
    bool m_roomsAgain = false;
    quint64 m_roomsRequested = 0;
    quint64 m_volumeSettlesAt = 0;
    QString m_roomsError;
    quint64 m_bridge = 0;
    quint64 m_selection = 0;
    qint64 m_rpcId = 0;
    int m_backoffMs = 1000;
    bool m_reportedStreamFailure = false;
    QByteArray m_eventWire;
    QByteArray m_eventData;
    QNetworkReply *m_events = nullptr;
    Lane m_zoneReply;
    Lane m_playbackReply;
    Lane m_artReply;
    Lane m_nativeReply;
    Lane m_cloudReply;
    Lane m_queueReply;
    Lane m_queueReadReply;
    Lane m_queueMoreReply;
    Lane m_historyReply;
    Lane m_transportReply;
    Lane m_volumeReply;
    QNetworkReply *m_bootstrap = nullptr;
    QNetworkAccessManager m_network;
};
