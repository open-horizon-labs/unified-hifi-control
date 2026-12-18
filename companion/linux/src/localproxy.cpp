#include "localproxy.h"

#include <QDir>
#include <QFile>
#include <QLocalSocket>
#include <QRandomGenerator>
#include <QTimer>

#include <array>

#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

namespace {
constexpr qint64 readBufferBytes = 64 * 1024;
constexpr int helloTimeoutMs = 10000;

QByteArray turnSecret()
{
    std::array<quint32, 8> words;
    QRandomGenerator::system()->fillRange(words.data(), words.size());
    return QByteArray(reinterpret_cast<const char *>(words.data()), sizeof words).toHex();
}

bool sameUser(QLocalSocket *socket)
{
#ifdef SO_PEERCRED
    ucred peer{};
    socklen_t size = sizeof peer;
    return ::getsockopt(static_cast<int>(socket->socketDescriptor()), SOL_SOCKET, SO_PEERCRED, &peer, &size) == 0 &&
        size == sizeof peer && peer.uid == ::getuid();
#else
    Q_UNUSED(socket);
    return true;  // The 0700 workspace and the turn secret still apply.
#endif
}

bool sameBytes(const QByteArray &a, const QByteArray &b)
{
    if (a.size() != b.size())
        return false;
    unsigned char difference = 0;
    for (qsizetype i = 0; i < a.size(); ++i)
        difference |= static_cast<unsigned char>(a[i] ^ b[i]);
    return difference == 0;
}
}

LocalProxy::LocalProxy(mcp::Gate::Turn turn, std::unique_ptr<mcp::Upstream> upstream, QObject *parent)
    : QObject(parent), m_upstream(std::move(upstream)), m_gate(std::move(turn), m_upstream.get()),
      m_secret(turnSecret())
{
    m_server.setSocketOptions(QLocalServer::UserAccessOption);
    m_server.setMaxPendingConnections(1);
    connect(&m_server, &QLocalServer::newConnection, this, &LocalProxy::accept);
    connect(&m_gate, &mcp::Gate::traced, this, &LocalProxy::traced);
    connect(&m_gate, &mcp::Gate::revokedChanged, this, &LocalProxy::revoke);
    connect(&m_gate, &mcp::Gate::wantInput, this, &LocalProxy::read, Qt::QueuedConnection);
    connect(&m_gate, &mcp::Gate::output, this, [this](QByteArray frame) {
        if (!m_client || m_client->write(frame) != frame.size())
            revoke();
    });
}

LocalProxy::~LocalProxy()
{
    m_closed = true;
    m_gate.disconnect(this);
    m_server.disconnect(this);
    if (m_client) {
        m_client->disconnect(this);
        delete m_client.data();
    }
}

bool LocalProxy::listen(const QString &directory)
{
    const auto path = QDir(directory).absoluteFilePath(QStringLiteral("mcp.sock"));
    if (m_closed || QFile::encodeName(path).size() >= static_cast<qsizetype>(sizeof(sockaddr_un::sun_path)) ||
        !m_server.listen(path))
        return false;
    m_path = path;
    return true;
}

void LocalProxy::revoke()
{
    if (m_closed)
        return;
    m_closed = true;
    m_gate.revoke();
    m_server.close();
    if (m_client) {
        m_client->disconnect(this);
        m_client->abort();
        m_client->deleteLater();
    }
}

void LocalProxy::accept()
{
    while (auto *socket = m_server.nextPendingConnection()) {
        if (m_closed || m_client || !sameUser(socket)) {
            socket->abort();
            socket->deleteLater();
            if (!m_closed && !m_client)
                revoke();  // Someone else reached the turn's socket. Fail closed.
            continue;
        }
        m_client = socket;
        socket->setReadBufferSize(readBufferBytes);
        connect(socket, &QLocalSocket::readyRead, this, &LocalProxy::read);
        connect(socket, &QLocalSocket::disconnected, this, &LocalProxy::revoke);
        connect(socket, &QLocalSocket::errorOccurred, this, &LocalProxy::revoke);
        connect(socket, &QLocalSocket::bytesWritten, this, [this] {
            if (m_client && m_client->bytesToWrite() == 0)
                m_gate.resume();
        });
        QTimer::singleShot(helloTimeoutMs, this, [this] {
            if (!m_authenticated)
                revoke();
        });
        read();  // Qt can deliver the first bytes before the readyRead connection is installed.
    }
}

void LocalProxy::read()
{
    if (m_closed || !m_client)
        return;
    if (!m_authenticated) {
        const auto expected = m_secret + '\n';
        m_hello += m_client->read(expected.size() - m_hello.size());
        if (m_hello.size() < expected.size()) {
            if (!m_hello.contains('\n'))
                return;
        }
        if (!sameBytes(m_hello, expected)) {
            emit traced(QStringLiteral("DJ tool"), QStringLiteral("Rejected an unauthenticated connection"));
            revoke();
            return;
        }
        m_authenticated = true;
        m_hello.clear();
        m_server.close();  // Removes the socket file: the turn now has exactly one client.
    }
    if (m_gate.accepting() && m_client->bytesAvailable() > 0)
        m_gate.feed(m_client->readAll());
}
