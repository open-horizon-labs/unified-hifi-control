#pragma once
#include "agent.h"
#include "companion.h"
#include "embedded.h"
#include "favorite.h"
#include "hqp.h"
#include "music.h"
#include "taste.h"
#include "voice.h"
#include <QJsonObject>
#include <QTimer>
#include <functional>
#include <optional>

class Backend : public QObject {
    Q_OBJECT
    Q_PROPERTY(QString url MEMBER url NOTIFY changed)
    Q_PROPERTY(QString zoneId MEMBER zoneId NOTIFY changed)
    // Written only through saveProfile() and undo(), which persist and tell the local engine.
    Q_PROPERTY(QString profile READ profileText NOTIFY changed)
    Q_PROPERTY(QString conversation MEMBER conversation NOTIFY changed)
    Q_PROPERTY(QString status MEMBER status NOTIFY changed)
    Q_PROPERTY(QString detailsText MEMBER detailsText NOTIFY changed)
    Q_PROPERTY(bool detailsLoading READ detailsLoading NOTIFY changed)
    Q_PROPERTY(QString detailSources READ detailSources NOTIFY changed)
    Q_PROPERTY(QVariantMap lyrics READ lyrics NOTIFY changed)
    Q_PROPERTY(QVariantMap volume READ volume NOTIFY changed)
    Q_PROPERTY(bool signedIn MEMBER signedIn NOTIFY changed)
    // The Codex CLI is optional: rooms, transport and model-free cues work without it.
    Q_PROPERTY(bool agentAvailable READ agentAvailable NOTIFY changed)
    Q_PROPERTY(bool busy MEMBER busy NOTIFY changed)
    Q_PROPERTY(bool recording READ recording NOTIFY changed)
    // The Codex DJ's set. Companion::active is the model-free set and is separate.
    Q_PROPERTY(bool active MEMBER active NOTIFY changed)
    Q_PROPERTY(bool interviewed MEMBER interviewed NOTIFY changed)
    Q_PROPERTY(bool interviewMode READ interviewing NOTIFY changed)
    Q_PROPERTY(QVariantMap tasteStep READ tasteStep NOTIFY changed)
    Q_PROPERTY(QVariantList zones MEMBER zones NOTIFY changed)
    Q_PROPERTY(QVariantList revisions READ revisionList NOTIFY changed)
    Q_PROPERTY(QVariantMap track MEMBER track WRITE setTrack NOTIFY changed)
    Q_PROPERTY(QString trackRevision MEMBER trackRevision NOTIFY changed)
    Q_PROPERTY(bool liked READ displayedLike NOTIFY changed)
    Q_PROPERTY(QString likeRevision READ likeRevision NOTIFY changed)
    Q_PROPERTY(QString likeProvider READ likeProvider NOTIFY changed)
    Q_PROPERTY(QString likeError READ likeError NOTIFY changed)
    Q_PROPERTY(bool likePending READ likePending NOTIFY changed)
    Q_PROPERTY(bool canRate READ canRate NOTIFY changed)
    Q_PROPERTY(bool canNext READ canNext NOTIFY changed)
    Q_PROPERTY(bool canPrevious READ canPrevious NOTIFY changed)
    Q_PROPERTY(bool canLike READ canLike NOTIFY changed)
    Q_PROPERTY(QVariantMap queue READ queue NOTIFY changed)
    Q_PROPERTY(QString transportAction READ transportAction NOTIFY changed)
    Q_PROPERTY(bool canUndo READ canUndo NOTIFY changed)
    Q_PROPERTY(Companion *companion READ companion CONSTANT)
    Q_PROPERTY(Hqp *hqp READ hqp CONSTANT)
  public:
    explicit Backend(QString directory = {}, QObject *parent = nullptr);
    ~Backend() override;
    Companion *companion() const { return companion_; }
    Hqp *hqp() { return &hqp_; }
    QString profileText() const { return profile; }
    QVariantList revisionList() const { return revisions; }
    bool agentAvailable() const { return codexFound; }
    void start();
    Q_INVOKABLE void login();
    Q_INVOKABLE void logout();
    Q_INVOKABLE void connectBridge(QString address, QString secret);
    Q_INVOKABLE void selectZone(QString id);
    Q_INVOKABLE bool send(QString text);
    Q_INVOKABLE bool routeHqpRequest(QString text);
    Q_INVOKABLE void toggleVoice();
    bool recording() const { return voice.recording(); }
    bool submitVoice(QByteArray pcm);
    Q_INVOKABLE void interview();
    QVariantMap tasteStep() const;
    bool interviewing() const { return guide.has_value(); }
    Q_INVOKABLE bool answerTaste(QString action, QString choice = {});
    Q_INVOKABLE void skip();
    Q_INVOKABLE void endSession();
    Q_INVOKABLE bool saveProfile(QString text);
    Q_INVOKABLE void undo();
    Q_INVOKABLE void details() { if (pinned()) music.details(); }
    bool detailsLoading() const { return music.loadingDetails(); }
    QString detailSources() const { return music.sources(); }
    QVariantMap lyrics() const { return music.lyrics(); }
    QVariantMap volume() const { return pinned() ? music.volume() : QVariantMap{}; }
    Q_INVOKABLE bool setVolume(double level, const QString &revision) {
        return pinned() && music.setVolume(level, revision);
    }
    Q_INVOKABLE void refresh();
    QString transportAction() const;
    bool canUndo() const { return !revisions.isEmpty(); }
    Q_INVOKABLE bool transport(const QString &action);
    bool canRate() const { return valid && pinned() && !trackRevision.isEmpty(); }
    bool canLike() const { return canRate() && !likePending() && likeError().isEmpty(); }
    bool displayedLike() const { return likeProvider().isEmpty() ? liked : favorite.liked(); }
    QString likeRevision() const { return favorite.revision(); }
    QString likeProvider() const { return favorite.provider(); }
    QString likeError() const { return favorite.error(); }
    bool likePending() const { return favorite.pending(); }
    bool canNext() const { return pinned() && !guide && !trackRevision.isEmpty() && track.value("canSkip", true).toBool(); }
    bool canPrevious() const { return canNext() && track.value("canSkip").toBool(); }
    Q_INVOKABLE bool setLiked(bool desired, const QString &revision);
    Q_INVOKABLE bool rate(QString vote, const QString &revision);
    Q_INVOKABLE bool nextTrack(const QString &revision);
    Q_INVOKABLE bool previousTrack(const QString &revision);
    Q_INVOKABLE bool seek(double seconds, const QString &revision);
    QVariantMap queue() const { return pinned() ? music.queue() : QVariantMap{}; }
    Q_INVOKABLE void readQueue() { if (pinned()) music.readQueue(); }
    Q_INVOKABLE void loadMoreQueue() { if (pinned()) music.loadMoreQueue(); }
    Q_INVOKABLE bool ask(QString question, const QString &revision);
    Q_INVOKABLE void cancel();
    // An app-originated queue edit invalidates either DJ's ownership.
    Q_INVOKABLE void releaseLease();
  signals:
    void changed();
    void hqpRequested();

  private slots:
    void sleeping(bool suspending);

  private:
    friend class BackendTests;
    void show(QString message);
    void trace(const QString &stage, const QString &detail);
    void adopt(const QJsonObject &object);
    bool persist(QJsonObject updates, bool connectionOnly = false);
    void rememberRoom();
    bool saveTaste(QString text, bool completedInterview);
    enum class Turn { None, Request, Background, Question, Preview, Move, ConfirmMove };
    enum class Audio { None, Recording, Transcribing };
    static bool readOnly(Turn mode);
    void dismissMove();
    void finishMove(const QString &target, const QString &message);
    void run(QString prompt, Turn mode);
    void launchTurn(QString prompt, Turn mode, QString endpoint, QString bearer);
    void setTrack(QVariantMap item);
    bool pinned() const;
    bool canSteer() const;
    bool manualTransport(QString action, QString revision);
    bool audioCurrent() const;
    void stopAudio();
    void stopWriter();
    bool writerDraining() const;
    void afterWriter(std::function<void(QString)> done);
    // Stops this app's model turn, voice and pending moves. Native sets end too unless the
    // caller is replacing them (a direct cue already took control) or only the account changed.
    void halt(bool native);
    void endModel();
    bool switchMode(bool local);
    void enterMode(bool local);
    void resetMode(bool local);
    void syncPin();
    void syncHqp();
    void handoffHqp(const QString &revision, Hqp::WriteReady ready);
    void syncFavorite();
    bool saveLike(bool desired);
    bool applyLike(bool desired);
    void forwardFeedback(const QString &vote);
    void say(const QString &speaker, const QString &text);
    QString path, url, token, zoneId, otherZone, profile, conversation, status, detailsText, turnProfile;
    QVariantList zones, revisions, likes;
    QVariantMap track, recordingIdentity;
    QJsonObject saved;
    QByteArray lastRaw;
    QString trackRevision, turnRevision, turnPrompt, pinnedInCompanion, audioRoom, audioRevision;
    quint64 authority = 0, turnGeneration = 0;
    Audio audio = Audio::None;
    bool steeringBeforeMove = false;
    Turn turn = Turn::None;
    bool signedIn = false, busy = false, active = false, interviewed = false,
         liked = false, valid = true, codexFound = false, checking = false,
         accountBusy = false, modeLocal = false, started = false;
    std::optional<TasteGuide> guide;
    QString tasteRevision;
    Voice voice;
    Embedded embedded;
    Music music;
    Favorite favorite{&embedded};
    Hqp hqp_;
    Companion *companion_ = nullptr;
    Agent agent;
    QTimer settle, queueWatchdog, confirmationTimeout;
    bool checkAfterTurn = false;
};
