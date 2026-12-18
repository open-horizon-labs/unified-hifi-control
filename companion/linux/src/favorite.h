#pragma once

#include "embedded.h"
#include <optional>

// A heart is scoped to a recording and, for Roon, a listener. Its revision
// changes independently of transport, including when the destination changes.
class Favorite final : public QObject {
    Q_OBJECT
public:
    explicit Favorite(Embedded *engine);
    ~Favorite() override;
    void select(QString room, const QString &trackRevision, const QJsonObject &track,
                const QString &libraryStatus, QString profile);
    void refresh();
    bool setLiked(bool desired, const QString &revision);
    QString revision() const { return m_revision; }
    QString provider() const { return m_provider; } // Empty for DJ-only feedback.
    bool liked() const { return m_liked; }
    bool pending() const { return bool(m_pending); }
    QString error() const { return m_error; }

signals:
    void changed();
    void confirmed(bool liked);

private:
    friend class BackendTests;
    using Call = std::function<void(QJsonObject, Embedded::Reply, std::shared_ptr<std::atomic_bool>)>;
    explicit Favorite(Call call);
    void send(std::optional<bool> desired);
    Call m_call;
    std::shared_ptr<std::atomic_bool> m_pending;
    QJsonObject m_track;
    QString m_room, m_trackRevision, m_profile, m_resolved, m_provider, m_revision, m_error;
    bool m_liked = false;
};
