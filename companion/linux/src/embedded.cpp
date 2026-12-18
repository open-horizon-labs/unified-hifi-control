#include "embedded.h"
#include "uhc_phone.h"
#include <QJsonDocument>
#include <QPointer>
#include <QTimer>

namespace {
QJsonObject invoke(const QJsonObject &request) {
    const auto input = QJsonDocument(request).toJson(QJsonDocument::Compact);
    char *buffer = uhc_phone_call(input.constData());
    const auto reply = QJsonDocument::fromJson(QByteArray::fromRawData(buffer, qstrlen(buffer))).object();
    uhc_phone_free(buffer);
    return reply;
}
} // namespace

Embedded::Embedded(QObject *parent) : QObject(parent) {
    // Keep cancellation runnable even when provider calls occupy every worker.
    m_workers.setMaxThreadCount(qMax(2, QThread::idealThreadCount()));
    m_fast.setMaxThreadCount(3);
    m_events.setMaxThreadCount(1);
    m_cancel.setMaxThreadCount(1);
    m_lifecycle.setMaxThreadCount(1);
}

Embedded::~Embedded() {
    ++m_session;
    for (auto *pool : {&m_workers, &m_fast, &m_events, &m_cancel})
        pool->clear();
    for (auto *pool : {&m_workers, &m_fast, &m_events, &m_cancel})
        pool->waitForDone();
    m_lifecycle.waitForDone();
    if (m_started)
        invoke({{"op", "stop"}});
}

void Embedded::call(QJsonObject request, QObject *context, Reply callback) {
    submit(std::move(request), context, std::move(callback), {});
}

void Embedded::submit(QJsonObject request, QObject *context, Reply callback, Cancellation cancelled) {
    const auto op = request.value("op").toString();
    const bool lifecycle = op == "start" || op == "stop";
    const bool independent = op == "discoverRoon";
    const auto session = lifecycle ? ++m_session : m_session.load();
    const auto guard = QPointer<QObject>(context);
    if (!lifecycle && !independent && !m_running) {
        QMetaObject::invokeMethod(this, [this, op, session, guard, callback = std::move(callback)] {
            if ((session == m_session || op == "tool" || op == "tools") && guard && callback)
                callback({}, tr("Connect your local players first."));
        }, Qt::QueuedConnection);
        return;
    }
    const bool cancel = op == "cue" && request.value("action") == "end";
    const bool fast = op == "rooms" || op == "control" || op == "volume" || op == "link" ||
                      op == "hqpControl";
    auto &pool = lifecycle ? m_lifecycle : cancel ? m_cancel : op == "changes" ? m_events
                                          : fast ? m_fast : m_workers;
    pool.start([this, session, lifecycle, independent, op, guard, cancelled = std::move(cancelled),
                callback = std::move(callback), request = std::move(request)]() mutable {
        QJsonObject reply;
        if (lifecycle) {
            QWriteLocker lock(&m_lifetime);
            // A superseded start has no work to do. Stops must stay ordered with starts.
            if (op == "start" && session != m_session)
                return;
            reply = invoke(request);
            if (!reply.contains("error"))
                m_started = op == "start";
        } else if (independent) {
            if (session != m_session)
                return;
            reply = invoke(request);
        } else if (session == m_session) {
            QReadLocker lock(&m_lifetime);
            // A queued room action cannot start after the room was released or replaced.
            if (session != m_session || (cancelled && cancelled->load()))
                reply["error"] = tr("The selected room changed. Try again.");
            else
                reply = invoke(request);
        }
        QMetaObject::invokeMethod(this, [this, op, session, guard, callback = std::move(callback),
                                         reply = std::move(reply)] {
            if (session != m_session) {
                // The model hands off steering only once every outstanding
                // tool has finished. Never deliver the old room's result.
                if ((op == "tool" || op == "tools") && guard && callback)
                    callback({}, tr("The selected room changed. Try again."));
                return;
            }
            const auto error = reply.value("error").toString();
            if (op == "start" && error.isEmpty()) {
                m_running = true;
                emit runningChanged();
                if (session != m_session)
                    return;
                listen();
            }
            if (guard && callback)
                callback(reply.value("data"), error);
        }, Qt::QueuedConnection);
    });
    // Publish only after the lifecycle job is queued. A synchronous slot may enqueue a stop.
    if (lifecycle && m_running) {
        m_running = false;
        emit runningChanged();
    }
}

void Embedded::listen() {
    if (!m_running)
        return;
    call({{"op", "changes"}}, this, [this, session = m_session.load()](QJsonValue value, const QString &error) {
        if (!error.isEmpty()) {
            // A broken event channel must not turn into a busy loop.
            m_running = false;
            emit runningChanged();
            return;
        }
        if (value.toBool())
            emit changed();
        if (session == m_session)
            listen();
    });
}

void Embedded::tool(QString name, QJsonObject arguments, QObject *context, Reply callback) {
    call({{"op", "tool"}, {"name", std::move(name)}, {"arguments", std::move(arguments)}},
         context, std::move(callback));
}
