#pragma once

#include <QJsonObject>
#include <QObject>
#include <QReadWriteLock>
#include <QThreadPool>
#include <atomic>
#include <functional>
#include <memory>

// Main-thread endpoint for the process's single native engine. Worker threads
// only borrow the Rust runtime for the duration of one synchronous FFI call.
class Embedded final : public QObject {
    Q_OBJECT
public:
    using Reply = std::function<void(QJsonValue, QString)>;
    explicit Embedded(QObject *parent = nullptr);
    ~Embedded() override;
    bool running() const { return m_running; }
    void call(QJsonObject request, QObject *context, Reply callback);
    void tool(QString name, QJsonObject arguments, QObject *context, Reply callback);

signals:
    void changed();
    void runningChanged();

private:
    friend class Companion;
    friend class Favorite;
    friend class Hqp;
    friend class Music;
    using Cancellation = std::shared_ptr<std::atomic_bool>;
    void submit(QJsonObject request, QObject *context, Reply callback, Cancellation cancelled);
    void listen();
    bool m_running = false;
    bool m_started = false;
    std::atomic<quint64> m_session{0};
    QReadWriteLock m_lifetime;
    QThreadPool m_workers, m_fast, m_events, m_cancel, m_lifecycle;
};
