#include "agent.h"
#include "embedded.h"
#include "hqp.h"
#include "localproxy.h"

#include <QCoreApplication>
#include <QDir>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QProcess>
#include <QStandardPaths>
#include <QTemporaryDir>
#include <QTimer>
#include <QUrl>

#include <chrono>
#include <memory>
#include <utility>

#ifdef Q_OS_UNIX
#include <signal.h>
#include <unistd.h>
#endif

namespace {
using namespace Qt::StringLiterals;
using namespace std::chrono_literals;

// Carries only the per-turn secret that admits Codex's relay to this turn's local socket.
const auto TokenVariable = u"HIPHIDJ_UHC_MCP_TOKEN"_s;
const auto EmbeddedUrl = u"embedded:/mcp"_s;
const auto SchemaName = u"response-schema.json"_s;
const auto ResultName = u"response.json"_s;
constexpr char ResponseSchema[] = R"json({
  "type": "object",
  "properties": {
    "message": {"type": "string"},
    "updatedProfile": {"type": ["string", "null"]},
    "keepPlaying": {"type": "boolean"},
    "moveToRoom": {"type": ["string", "null"]}
  },
  "required": ["message", "updatedProfile", "keepPlaying", "moveToRoom"],
  "additionalProperties": false
})json";
constexpr char HqpResponseSchema[] = R"json({
  "type": "object",
  "properties": {"message": {"type": "string"}},
  "required": ["message"],
  "additionalProperties": false
})json";

QString tomlString(const QString &text) {
    // JSON's quoted strings also work in TOML for the bundled Markdown and paths.
    const auto quoted = QJsonDocument(QJsonArray{text}).toJson(QJsonDocument::Compact);
    return QString::fromUtf8(quoted.constData() + 1, quoted.size() - 2);
}

// Provider credentials, UHC configuration and API keys never reach Codex or anything it launches.
bool sensitive(const QString &key) {
    const auto name = key.toUpper();
    for (const auto *prefix : {"UHC_", "SPOTIFY_", "MUSIC_ASSISTANT_", "LMS_", "ROON", "HQP", "QOBUZ", "TIDAL",
                               "OPENAI_", "CHATGPT_", "CODEX_", "HIPHIDJ_", "FIRMWARE_"}) {
        if (name.startsWith(QLatin1StringView(prefix)))
            return true;
    }
    for (const auto *word : {"TOKEN", "SECRET", "PASSWORD", "PASSWD", "API_KEY", "APIKEY", "CREDENTIAL",
                             "PRIVATE_KEY"}) {
        if (name.contains(QLatin1StringView(word)))
            return true;
    }
    return name == u"CONFIG_DIR" || name == u"PORT";
}

// Sign-in needs the desktop session to open a browser. A DJ turn gets only what Codex needs to run.
QProcessEnvironment codexEnvironment(bool turn) {
    static const QStringList kept{
        u"PATH"_s, u"HOME"_s, u"USER"_s, u"LOGNAME"_s, u"LANG"_s, u"LANGUAGE"_s, u"TZ"_s, u"TMPDIR"_s,
        u"XDG_RUNTIME_DIR"_s, u"DBUS_SESSION_BUS_ADDRESS"_s, u"SSL_CERT_FILE"_s, u"SSL_CERT_DIR"_s,
        u"HTTP_PROXY"_s, u"HTTPS_PROXY"_s, u"NO_PROXY"_s, u"ALL_PROXY"_s,
        u"http_proxy"_s, u"https_proxy"_s, u"no_proxy"_s, u"all_proxy"_s,
    };
    const auto system = QProcessEnvironment::systemEnvironment();
    QProcessEnvironment environment;
    for (const auto &key : system.keys()) {
        if (sensitive(key) || (turn && !kept.contains(key) && !key.startsWith(u"LC_"_s)))
            continue;
        environment.insert(key, system.value(key));
    }
    return environment;
}

class EmbeddedUpstream final : public mcp::Upstream {
public:
    explicit EmbeddedUpstream(Embedded *engine) : m_engine(engine) {}

    void list(QObject *context, mcp::Reply reply) override {
        if (!m_engine)
            return reply({}, unavailable());
        m_engine->call(QJsonObject{{u"op"_s, u"tools"_s}}, context,
                       [reply = std::move(reply)](QJsonValue data, QString error) {
            if (!error.isEmpty() || !data.isObject())
                return reply({}, unavailable());
            reply(data.toObject(), {});
        });
    }

    void call(const QString &name, const QJsonObject &arguments, QObject *context, mcp::Reply reply) override {
        if (!m_engine)
            return reply({}, unavailable());
        // The result is the engine's whole CallToolResult; a player refusal arrives as isError.
        m_engine->tool(name, arguments, context, [reply = std::move(reply)](QJsonValue data, QString error) {
            if (!error.isEmpty() || !data.isObject())
                return reply({}, unavailable());
            reply(data.toObject(), {});
        });
    }

private:
    // Engine errors can name local paths or hosts. The model and diagnostics get a plain failure.
    static QString unavailable() { return u"The local music engine could not complete the request."_s; }

    QPointer<Embedded> m_engine;
};
}

struct Agent::Job : QProcess {
    enum class Stop { None, Cancelled, TimedOut, InputError, Revoked };

    Job(Operation operation, QString profile, QObject *parent)
        : QProcess(parent), operation(operation), profile(std::move(profile)) {
#ifdef Q_OS_UNIX
        // Some Codex installations launch the binary through a shim. Kill the whole turn.
        setChildProcessModifier([] { ::setsid(); });
#endif
    }

    void stopProcess() {
#ifdef Q_OS_UNIX
        if (const auto pid = processId(); state() == QProcess::Running && pid > 0
            && ::kill(-static_cast<pid_t>(pid), SIGKILL) == 0) {
            return;
        }
#endif
        kill();
    }

    // Revoke the turn's tools before the process dies, so nothing it queued can still run.
    void halt(Stop reason) {
        stop = reason;
        if (proxy)
            proxy->revoke();
        stopProcess();
    }

    Operation operation;
    QString profile;
    QString program;
    std::unique_ptr<QTemporaryDir> workspace;
    std::unique_ptr<LocalProxy> proxy;  // destroyed before its workspace
    mcp::Mode mode = mcp::Mode::Interactive;
    QString origin;
    QString zone;
    QString hqpRevision;
    QJsonObject hqpContext;
    Stop stop = Stop::None;
    bool settling = false;
};

Agent::Agent(QObject *parent) : QObject(parent) {}

Agent::~Agent() {
    if (m_job) {
        m_job->disconnect(this);
        if (m_job->proxy)
            m_job->proxy->disconnect(this);
        m_job->stopProcess();
    }
}

void Agent::setEmbedded(Embedded *engine) {
    if (m_embedded)
        m_embedded->disconnect(this);
    m_embedded = engine;
    if (!engine)
        return;
    connect(engine, &Embedded::runningChanged, this, [this] {
        if (m_embedded && m_embedded->running())
            return;
        revokeHqpIfStale();
        if (m_lease && m_lease->origin == EmbeddedUrl)
            m_lease.reset();
        if (m_job && m_job->origin == EmbeddedUrl && m_job->stop == Job::Stop::None)
            m_job->halt(Job::Stop::Revoked);
    });
}

void Agent::setHqp(Hqp *hqp) {
    if (m_hqp)
        m_hqp->disconnect(this);
    m_hqp = hqp;
    revokeHqpIfStale();
    if (hqp) {
        connect(hqp, &Hqp::changed, this, &Agent::revokeHqpIfStale);
        connect(hqp, &QObject::destroyed, this, &Agent::revokeHqpIfStale);
    }
}

void Agent::revokeHqpIfStale() {
    const auto revision = m_hqp && m_embedded && m_embedded->running() ? m_hqp->revision() : QString();
    if (m_job && m_job->operation == Operation::Hqp && m_job->hqpRevision != revision &&
        m_job->stop == Job::Stop::None)
        m_job->halt(Job::Stop::Revoked);
    if (!m_hqpPending.isEmpty() && m_hqpPending != revision) {
        m_hqpPending.clear();
        ++m_hqpRequest;
        emit hqpFailed(tr("The room or paired HQPlayer changed. Make a new request."));
    }
}

void Agent::askHqp(QString prompt, bool allowProposal) {
    prompt = prompt.trimmed();
    if (prompt.isEmpty() || !m_hqp || !m_embedded || !m_embedded->running() ||
        m_hqp->room().isEmpty() || m_hqp->target().isEmpty() || m_hqp->revision().isEmpty()) {
        emit hqpFailed(tr("Select an available paired HQPlayer and enter a request."));
        return;
    }
    if (m_job || !m_hqpPending.isEmpty()) {
        emit hqpFailed(tr("A Codex operation is already in progress."));
        return;
    }
    // Only the dedicated UI can grant drafting. Explicit read-only wording can narrow it further.
    allowProposal = allowProposal && !mcp::readOnlyRequest(prompt);
    const auto ticket = ++m_hqpRequest;
    const auto revision = m_hqpPending = m_hqp->revision();
    const auto zone = m_hqp->room();
    const auto target = m_hqp->target();
    m_hqp->reviewContext(revision, [self = QPointer<Agent>(this), ticket, revision, zone, target,
                                    prompt = std::move(prompt), allowProposal](QJsonValue data, QString error) {
        if (!self || ticket != self->m_hqpRequest || self->m_hqpPending != revision)
            return;
        self->m_hqpPending.clear();
        if (!self->m_hqp || self->m_hqp->revision() != revision) {
            emit self->hqpFailed(tr("The room or paired HQPlayer changed. Make a new request."));
            return;
        }
        if (!error.isEmpty() || !data.isObject()) {
            // Native diagnostics can name the host or a private path.
            emit self->hqpFailed(tr("Could not read the paired HQPlayer. Check its connection and try again."));
            return;
        }
        QFile skill(u":/DJ.md"_s);
        if (!skill.open(QIODevice::ReadOnly)) {
            emit self->hqpFailed(tr("The bundled DJ instructions could not be opened."));
            return;
        }
        const auto instructions = QString::fromUtf8(skill.readAll());
        if (skill.error() != QFileDevice::NoError || instructions.trimmed().isEmpty()) {
            emit self->hqpFailed(tr("The bundled DJ instructions could not be read."));
            return;
        }
        auto job = self->prepare(Operation::Hqp);
        if (!job)
            return;
        job->origin = EmbeddedUrl;
        job->hqpRevision = revision;
        job->hqpContext = data.toObject();
        mcp::Gate::Turn turn{zone, mcp::Mode::Question, {}, {},
                             mcp::Gate::Hqp{target, job->hqpContext, allowProposal}};
        auto servers = self->mountTools(job.get(), std::move(turn), {});
        if (servers.isEmpty()) {
            emit self->hqpFailed(tr("Could not open a private channel for the DJ turn."));
            return;
        }
        self->launchDj(std::move(job), instructions, std::move(servers),
                       {{u"prompt"_s, prompt}, {u"mode"_s, allowProposal ? u"hqp_proposal"_s : u"hqp_question"_s}});
    });
}

void Agent::login() {
    start(Operation::Login, {u"login"_s});
}

void Agent::checkLogin() {
    start(Operation::Status, {u"login"_s, u"status"_s});
}

void Agent::logout() {
    start(Operation::Logout, {u"logout"_s});
}

void Agent::cancel() {
    if (!m_hqpPending.isEmpty()) {
        m_hqpPending.clear();
        ++m_hqpRequest;
        emit hqpFailed(tr("HQPlayer request cancelled."));
        return;
    }
    if (!m_job)
        return;
    // A cancelled turn may have sent a change that has not landed yet. Nothing it left is leased.
    auto *job = std::exchange(m_job, nullptr);
    if (job->operation == Operation::Run)
        m_lease.reset();
    if (job->stop == Job::Stop::None)
        job->halt(Job::Stop::Cancelled);
    else
        job->stop = Job::Stop::Cancelled;  // Already revoked; never report it into the next turn.
    // The dying process no longer blocks a new turn. Only a change already in flight does, and it
    // counts in draining() from this moment.
    if (job->proxy)
        detain(job->proxy.release());
    if (job->settling)
        job->deleteLater();  // Codex already exited; no finished signal will retire it.
    if (job->operation == Operation::Hqp)
        emit hqpFailed(tr("HQPlayer request cancelled."));
    else
        emit notice(tr("Codex operation cancelled. Playback changes already sent may still take effect."));
}

void Agent::releaseLease() {
    if (m_lease)
        emit traced(u"DJ lease"_s, u"Released; background turns can't add music until the DJ plays again"_s);
    m_lease.reset();
}

void Agent::run(QString mcpUrl, QString token, QString zoneId, QString profile,
                QString context, QString prompt) {
    const bool embedded = mcpUrl == EmbeddedUrl;
    QUrl url;
    if (embedded) {
        if (!m_embedded || !m_embedded->running()) {
            emit failed(tr("Start local playback before asking the DJ."));
            return;
        }
        if (!token.isEmpty()) {
            emit failed(tr("Local playback doesn't use a UHC token."));
            return;
        }
    } else {
        url = QUrl(mcpUrl, QUrl::StrictMode);
        if (!url.isValid() || (url.scheme() != u"http" && url.scheme() != u"https")
            || url.host().isEmpty() || url.authority().contains(u'@') || url.hasQuery()
            || url.hasFragment() || !url.path(QUrl::FullyEncoded).endsWith(u"/mcp"_s)) {
            emit failed(tr("Enter a UHC MCP HTTP or HTTPS URL without credentials, a query, or a fragment."));
            return;
        }
        for (const auto c : token) {
            if (c.unicode() <= 32 || c.unicode() >= 127) {
                emit failed(tr("Enter a UHC bearer token without spaces or control characters."));
                return;
            }
        }
    }
    zoneId = zoneId.trimmed();
    if (zoneId.isEmpty()) {
        emit failed(tr("Select a playback zone before starting the DJ."));
        return;
    }
    if (!mcp::validZone(zoneId)) {
        emit failed(tr("The DJ can't use this playback zone."));
        return;
    }

    const auto contextObject = QJsonDocument::fromJson(context.toUtf8());
    const auto contextFields = contextObject.object();
    const auto contextMode = contextFields.value(u"mode"_s).toString();
    const bool emptyPrompt = prompt.trimmed().isEmpty();
    // Only app-authored context chooses the mode. Listener text can narrow authority, never grant it.
    const bool interview = contextFields.value(u"interview"_s).toBool();
    const bool question = !interview && contextMode == u"question";
    const bool background = !interview && emptyPrompt && contextMode == u"background";
    if (emptyPrompt && !background) {
        emit failed(tr("Enter a DJ request or provide a background playback event."));
        return;
    }
    const bool preview = !interview && !question && !background
        && (contextMode == u"preview" || mcp::readOnlyRequest(prompt));
    const auto mode = interview ? mcp::Mode::Interview : question ? mcp::Mode::Question
                    : background ? mcp::Mode::Background : preview ? mcp::Mode::Preview
                    : mcp::Mode::Interactive;

    const auto origin = embedded ? EmbeddedUrl : url.toString(QUrl::FullyEncoded);
    if (m_lease && (m_lease->origin != origin || m_lease->zone != zoneId))
        m_lease.reset();
    QString trigger;
    if (background) {
        const auto current = contextFields.value(u"current"_s).toObject();
        const auto title = current.value(u"title"_s).toString();
        if (!m_lease || contextFields.value(u"trigger"_s).toString() != u"queue_low" || title.trimmed().isEmpty()) {
            // Only a real queue-low event for an existing verified set can schedule Sol.
            emit traced(u"DJ lease"_s, u"No verified queue event for this set; background turn skipped"_s);
            emit response({}, std::move(profile), false, {});
            return;
        }
        trigger = mcp::recordingKey(title, current.value(u"artist"_s).toString());
    }

    QFile skill(u":/DJ.md"_s);
    if (!skill.open(QIODevice::ReadOnly)) {
        emit failed(tr("The bundled DJ instructions could not be opened."));
        return;
    }
    const auto instructions = QString::fromUtf8(skill.readAll());
    if (skill.error() != QFileDevice::NoError || instructions.trimmed().isEmpty()) {
        emit failed(tr("The bundled DJ instructions could not be read."));
        return;
    }

    auto job = prepare(Operation::Run, profile);
    if (!job)
        return;
    job->mode = mode;
    job->origin = origin;
    job->zone = zoneId;

    // The in-app gate owns tool discovery and every call check. Interviews mount nothing.
    auto servers = u"mcp_servers={}"_s;
    if (!interview) {
        auto upstream = embedded ? std::unique_ptr<mcp::Upstream>(std::make_unique<EmbeddedUpstream>(m_embedded))
                                 : mcp::httpUpstream(url, token.toUtf8());
        mcp::Gate::Turn turn{zoneId, mode, m_lease ? std::optional(m_lease->room) : std::nullopt,
                             std::move(trigger)};
        servers = mountTools(job.get(), std::move(turn), std::move(upstream));
        if (servers.isEmpty()) {
            emit failed(tr("Could not open a private channel for the DJ turn."));
            return;
        }
    }
    emit traced(u"DJ turn"_s, mcp::modeName(mode)
                + (mode == mcp::Mode::Question || mode == mcp::Mode::Preview ? u" · read-only"_s : QString()));

    const QJsonObject request{
        {u"zone_id"_s, zoneId},
        {u"profile"_s, profile},
        {u"context"_s, contextObject.isObject() ? QJsonValue(contextFields) : QJsonValue(context)},
        {u"prompt"_s, prompt},
        {u"mode"_s, mcp::modeName(mode)},
    };
    launchDj(std::move(job), instructions, std::move(servers), request);
}

QString Agent::mountTools(Job *job, mcp::Gate::Turn turn, std::unique_ptr<mcp::Upstream> upstream) {
    const bool hqp = turn.hqp.has_value();
    const bool allowProposal = hqp && turn.hqp->allowProposal;
    const auto mode = turn.mode;
    job->proxy = std::make_unique<LocalProxy>(std::move(turn), std::move(upstream));
    connect(job->proxy.get(), &LocalProxy::traced, this, &Agent::traced);
    if (!job->proxy->listen(job->workspace->path()))
        return {};
    auto servers = u"mcp_servers={uhc={command="_s + tomlString(QCoreApplication::applicationFilePath())
        + u", args=[\"--mcp-proxy\",\"--local\","_s + tomlString(job->proxy->path())
        + u"], startup_timeout_sec=30, env_vars=[\""_s + TokenVariable + u"\"], tools={"_s;
    // Non-interactive Codex cannot prompt. The private gate, not Codex approvals, owns authority.
    if (hqp) {
        if (allowProposal)
            servers += u"hqp_propose={approval_mode=\"approve\"}"_s;
    } else {
        if (mode == mcp::Mode::Interactive || mode == mcp::Mode::Background)
            servers += u"hifi_play={approval_mode=\"approve\"}, hifi_play_ref={approval_mode=\"approve\"}, "_s
                       u"hifi_control={approval_mode=\"approve\"}, "_s;
        servers += u"hifi_queue={approval_mode=\"approve\"}, hifi_collections={approval_mode=\"approve\"}"_s;
    }
    return servers + u"}}}"_s;
}

void Agent::launchDj(std::unique_ptr<Job> job, QString instructions, QString servers, const QJsonObject &request) {
    const bool background = job->mode == mcp::Mode::Background;
    QStringList args{
        u"--no-daemon"_s, u"exec"_s, u"-c"_s, u"approval_policy=\"never\""_s,
        u"--model"_s, background ? u"gpt-6.2-sol"_s : u"gpt-6-luna"_s,
        u"-c"_s, background ? u"model_reasoning_effort=\"medium\""_s : u"model_reasoning_effort=\"low\""_s,
        u"--ephemeral"_s, u"--skip-git-repo-check"_s, u"--ignore-user-config"_s,
        u"--ignore-rules"_s, u"--strict-config"_s, u"--sandbox"_s, u"read-only"_s,
        u"--color"_s, u"never"_s,
        u"-c"_s, u"web_search=\"disabled\""_s,
        u"-c"_s, u"project_doc_max_bytes=0"_s,
        u"-c"_s, u"developer_instructions="_s + tomlString(instructions),
        u"-c"_s, std::move(servers),
        u"--enable"_s, u"skip_host_skill_discovery"_s,
    };
    // Code-mode-only models need the bundled host to reach the DJ's MCP relay.
    // Keep shell, browser and other external tools disabled independently.
    for (const auto &feature : {u"shell_tool"_s, u"unified_exec"_s, u"apps"_s, u"plugins"_s,
                               u"hooks"_s, u"skill_mcp_dependency_install"_s, u"multi_agent"_s,
                               u"multi_agent_v2"_s, u"browser_use"_s, u"browser_use_external"_s,
                               u"in_app_browser"_s, u"computer_use"_s,
                               u"image_generation"_s, u"memories"_s,
                               u"goals"_s, u"daemon_auto_start"_s, u"mcp_connection_sharing"_s}) {
        args << u"--disable"_s << feature;
    }
    args << u"--output-schema"_s << SchemaName << u"--output-last-message"_s << ResultName << u"-"_s;
    const auto secret = job->proxy ? QString::fromLatin1(job->proxy->secret()) : QString();
    launch(std::move(job), std::move(args), QJsonDocument(request).toJson(QJsonDocument::Compact), secret);
}

void Agent::start(Operation operation, QStringList args) {
    if (auto job = prepare(operation))
        launch(std::move(job), std::move(args));
}

std::unique_ptr<Agent::Job> Agent::prepare(Operation operation, QString profile) {
    const auto report = [&](QString message) {
        if (operation == Operation::Hqp)
            emit hqpFailed(std::move(message));
        else
            emit failed(std::move(message));
    };
    if (m_job || !m_hqpPending.isEmpty()) {
        report(tr("A Codex operation is already in progress."));
        return {};
    }
    if (operation == Operation::Run && m_draining) {
        emit failed(tr("The DJ is still finishing its last change. Try again in a moment."));
        return {};
    }
    const auto program = QStandardPaths::findExecutable(u"codex"_s);
    if (program.isEmpty()) {
        report(tr("The official Codex CLI was not found on PATH."));
        return {};
    }

    // The CLI owns its credentials. Signing out of HiPhi DJ must not sign out the user's terminal.
    const auto appData = QStandardPaths::writableLocation(QStandardPaths::AppLocalDataLocation);
    const auto codexHome = QDir(appData).filePath(u"codex"_s);
    if (appData.isEmpty() || !QDir().mkpath(codexHome)) {
        report(tr("Could not open HiPhi DJ’s private Codex data directory."));
        return {};
    }

    auto job = std::make_unique<Job>(operation, std::move(profile), this);
    job->program = program;
    job->setWorkingDirectory(codexHome);
    const bool turn = operation == Operation::Run || operation == Operation::Hqp;
    auto environment = codexEnvironment(turn);
    environment.insert(u"CODEX_HOME"_s, codexHome);
    job->setProcessEnvironment(environment);
    if (turn) {
        // QTemporaryDir creates the directory 0700: it holds the turn's socket, schema and reply.
        job->workspace = std::make_unique<QTemporaryDir>(QDir::temp().filePath(u"hiphidj-XXXXXX"_s));
        if (!job->workspace->isValid()) {
            report(tr("Could not create a private workspace for the DJ turn."));
            return {};
        }
        const QDir workspace(job->workspace->path());
        QFile schema(workspace.filePath(SchemaName));
        const auto format = operation == Operation::Hqp ? QByteArrayView(HqpResponseSchema) : QByteArrayView(ResponseSchema);
        if (!schema.open(QIODevice::WriteOnly) || schema.write(format.data(), format.size()) != format.size() || !schema.flush()) {
            report(tr("Could not prepare the DJ response schema."));
            return {};
        }
        job->setWorkingDirectory(workspace.absolutePath());
    }
    return job;
}

void Agent::launch(std::unique_ptr<Job> job, QStringList args, QByteArray input, QString secret) {
    if (!secret.isEmpty()) {
        auto environment = job->processEnvironment();
        environment.insert(TokenVariable, secret);
        job->setProcessEnvironment(environment);
    }
    args.prepend(u"forced_login_method=\"chatgpt\""_s);
    args.prepend(u"-c"_s);
    job->setProgram(job->program);
    job->setArguments(args);
    if (job->operation == Operation::Status) {
        job->setProcessChannelMode(QProcess::MergedChannels);
    } else {
        // Codex output can include OAuth URLs or private MCP data. Do not surface it in the UI.
        job->setStandardOutputFile(QProcess::nullDevice());
        job->setStandardErrorFile(QProcess::nullDevice());
    }

    auto *process = job.release();
    m_job = process;
    connect(process, &QProcess::started, this, [this, process, input = std::move(input)]() mutable {
        if (process->stop != Job::Stop::None) {
            process->stopProcess();
            return;
        }
        if (!input.isEmpty() && process->write(input) != input.size()) {
            process->halt(Job::Stop::InputError);
            return;
        }
        input.clear();
        process->closeWriteChannel();
        if (process->operation == Operation::Login) {
            emit notice(tr("Complete ChatGPT sign-in in your browser."));
        }
    });
    connect(process, &QProcess::errorOccurred, this, [this, process](QProcess::ProcessError error) {
        if (error == QProcess::FailedToStart) {
            finish(process, false);
        } else if (error == QProcess::WriteError && process->stop == Job::Stop::None) {
            process->halt(Job::Stop::InputError);
        }
    });
    connect(process, &QProcess::finished, this, [this, process](int code, QProcess::ExitStatus status) {
        finish(process, status == QProcess::NormalExit && code == 0);
    });
    const auto timeout = process->operation == Operation::Login ? 5min
                       : (process->operation == Operation::Run || process->operation == Operation::Hqp) ? 2min : 15s;
    QTimer::singleShot(timeout, process, [this, process] {
        if (m_job == process && process->stop == Job::Stop::None) {
            process->halt(Job::Stop::TimedOut);
        }
    });
    process->start();
}

void Agent::finish(Job *job, bool succeeded) {
    if (m_job != job) {
        if (job->stop == Job::Stop::Cancelled)
            retire(job);  // cancel() already reported it and detained its gate
        return;
    }
    if (job->settling) {
        return;
    }
    // Codex is gone; nothing may use the turn's channel again.
    if (job->proxy)
        job->proxy->revoke();
    if (job->operation == Operation::Hqp)
        return finishHqp(job, succeeded);
    const auto end = [this, job] {
        m_job = nullptr;
        retire(job);
    };
    // Any turn that might have changed playback without verifying the result leaves no lease.
    const bool writer = job->operation == Operation::Run
        && (job->mode == mcp::Mode::Interactive || job->mode == mcp::Mode::Background);

    switch (job->stop) {
    case Job::Stop::Cancelled:
        end();
        emit notice(tr("Codex operation cancelled. Playback changes already sent may still take effect."));
        return;
    case Job::Stop::TimedOut:
        if (writer)
            m_lease.reset();
        end();
        emit failed(tr("Codex timed out. Check playback before retrying any changes."));
        return;
    case Job::Stop::InputError:
        end();
        emit failed(tr("Could not send the DJ request to Codex."));
        return;
    case Job::Stop::Revoked:
        m_lease.reset();
        end();
        emit failed(tr("Local playback stopped, so the DJ turn ended. Check playback before retrying changes."));
        return;
    case Job::Stop::None:
        break;
    }

    switch (job->operation) {
    case Operation::Login:
        end();
        if (succeeded) {
            checkLogin();
        } else {
            emit failed(tr("Codex could not complete ChatGPT sign-in. Check your browser and try again."));
        }
        return;
    case Operation::Status: {
        const auto status = job->readAllStandardOutput().toLower();
        end();
        if (succeeded && status.contains("logged in using chatgpt")) {
            emit authenticated(true);
        } else if (succeeded || status.contains("not logged in")) {
            emit authenticated(false);
        } else {
            emit failed(tr("Codex could not check ChatGPT sign-in status."));
        }
        return;
    }
    case Operation::Logout:
        end();
        if (succeeded) {
            emit authenticated(false);
        } else {
            emit failed(tr("Codex could not sign out of ChatGPT."));
        }
        return;
    case Operation::Run:
    case Operation::Hqp:
        break;
    }

    if (!succeeded) {
        if (writer)
            m_lease.reset();
        end();
        emit failed(tr("The DJ turn did not complete. Check ChatGPT sign-in, the Codex CLI, and UHC. Check playback before retrying changes."));
        return;
    }
    QFile result(QDir(job->workspace->path()).filePath(ResultName));
    if (!result.open(QIODevice::ReadOnly)) {
        if (writer)
            m_lease.reset();
        end();
        emit failed(tr("Codex finished without a DJ response. Check playback before retrying changes."));
        return;
    }
    const auto bytes = result.readAll();
    const auto reply = QJsonDocument::fromJson(bytes).object();
    const auto message = reply.value(u"message"_s);
    const auto revision = reply.value(u"updatedProfile"_s);
    const auto keepPlaying = reply.value(u"keepPlaying"_s);
    const auto room = reply.value(u"moveToRoom"_s);
    if (reply.size() != 4 || !message.isString()
        || !(revision.isNull() || revision.isString()) || !keepPlaying.isBool()
        || !(room.isNull() || (room.isString() && !room.toString().trimmed().isEmpty()))) {
        if (writer)
            m_lease.reset();
        end();
        emit failed(tr("Codex returned an invalid DJ response. Check playback before retrying changes."));
        return;
    }

    // The app-assigned mode bounds the answer too, whatever the model returned.
    const auto mode = job->mode;
    const bool keep = keepPlaying.toBool() && writer;
    // Only turns that act on the listener's direction may revise taste; Ask and Preview never do.
    const bool revises = mode == mcp::Mode::Interactive || mode == mcp::Mode::Interview;
    const auto profile = revision.isNull() || !revises ? job->profile : revision.toString();
    const auto destination = mode == mcp::Mode::Interactive ? room.toString().simplified() : QString();
    auto text = message.toString();
    if ((mode == mcp::Mode::Question || mode == mcp::Mode::Preview) && room.isString())
        text = tr("This request is read-only. I did not move anything.");
    if (job->proxy && job->proxy->gate().foreign())
        text = tr("Playback or the queue changed while I was deciding. I stopped without making another change.");
    if (!keep || !job->proxy) {
        if (writer)
            m_lease.reset();  // A finite request, a stop or a failure ends the set.
        conclude(job, std::move(text), profile, keep, destination);
        return;
    }
    // Lease the room to the next turn only after reading it back and confirming it still follows
    // what this turn verifiably left.
    job->settling = true;
    job->proxy->gate().settle([this, job = QPointer<Job>(job), text = std::move(text), profile, destination](
                                  std::optional<mcp::Snapshot> lease, bool foreign) mutable {
        if (!job || m_job != job)
            return;
        job->settling = false;
        if (job->stop != Job::Stop::None) {
            finish(job.data(), false);
            return;
        }
        if (lease) {
            m_lease = Lease{job->origin, job->zone, std::move(*lease)};
        } else {
            m_lease.reset();
            if (foreign)
                text = tr("Playback or the queue changed while I was deciding. I stopped without making another change.");
        }
        conclude(job.data(), std::move(text), profile, m_lease.has_value(), destination);
    });
}

void Agent::finishHqp(Job *job, bool succeeded) {
    m_job = nullptr;
    const auto fail = [&](QString message) {
        retire(job);
        emit hqpFailed(std::move(message));
    };
    if (job->stop == Job::Stop::Revoked || !m_hqp || m_hqp->revision() != job->hqpRevision)
        return fail(tr("The room or paired HQPlayer changed. Make a new request."));
    if (job->stop == Job::Stop::TimedOut)
        return fail(tr("The HQPlayer request timed out. Nothing was applied."));
    if (!succeeded || job->stop != Job::Stop::None)
        return fail(tr("Codex did not complete the HQPlayer request. Nothing was applied."));
    QFile result(QDir(job->workspace->path()).filePath(ResultName));
    if (!result.open(QIODevice::ReadOnly))
        return fail(tr("Codex finished without an HQPlayer answer."));
    const auto reply = QJsonDocument::fromJson(result.readAll()).object();
    const auto message = reply.value(u"message"_s).toString().trimmed();
    if (reply.size() != 1 || message.isEmpty())
        return fail(tr("Codex returned an invalid HQPlayer answer."));
    if (auto proposal = job->proxy->hqpProposal()) {
        const auto tool = proposal->take(u"tool"_s).toString();
        if (!m_hqp->reviewTool(tool, *proposal, job->hqpRevision, job->hqpContext))
            return fail(tr("That HQPlayer change is no longer available. Nothing was applied."));
        retire(job);
        emit hqpResponse(tr("Review the proposed HQPlayer change before applying it."));
    } else {
        retire(job);
        emit hqpResponse(message);
    }
}

void Agent::conclude(Job *job, QString message, QString profile, bool keepPlaying, QString room) {
    m_job = nullptr;
    retire(job);
    emit response(std::move(message), std::move(profile), keepPlaying, std::move(room));
}

void Agent::retire(Job *job) {
    job->deleteLater();
    if (job->proxy)
        detain(job->proxy.release());
}

void Agent::detain(LocalProxy *proxy) {
    proxy->revoke();
    proxy->setParent(this);
    if (proxy->gate().idle()) {
        proxy->deleteLater();
        return;
    }
    // Killing Codex does not recall a change the gate already sent. Keep the revoked gate until
    // the music service answers, so the app can sequence steering after it.
    ++m_draining;
    connect(&proxy->gate(), &mcp::Gate::drained, this, [this, proxy] {
        proxy->deleteLater();
        if (--m_draining == 0)
            emit drained();
    }, Qt::SingleShotConnection);
}
