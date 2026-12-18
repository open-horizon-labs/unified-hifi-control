#include "tray.h"

#include "backend.h"

#include <QDBusAbstractAdaptor>
#include <QDBusArgument>
#include <QDBusConnection>
#include <QDBusConnectionInterface>
#include <QDBusMetaType>
#include <QDBusPendingCallWatcher>
#include <QDBusPendingReply>
#include <QDBusServiceWatcher>
#include <QGuiApplication>
#include <QHash>
#include <QIcon>
#include <QImage>
#include <QPointer>
#include <QProcess>
#include <QQuickWindow>
#include <QUuid>
#include <QtEndian>

#include <tuple>
#include <utility>

namespace {
constexpr auto appService = "org.openhorizonlabs.HiPhiDJ";
constexpr auto appPath = "/org/openhorizonlabs/HiPhiDJ";
constexpr auto itemPath = "/StatusNotifierItem";
constexpr auto menuPath = "/MenuBar";
constexpr auto watcherService = "org.kde.StatusNotifierWatcher";
constexpr auto portalService = "org.freedesktop.portal.Desktop";
constexpr auto portalPath = "/org/freedesktop/portal/desktop";
constexpr auto shortcutsInterface = "org.freedesktop.portal.GlobalShortcuts";
constexpr auto requestInterface = "org.freedesktop.portal.Request";
constexpr auto shortcutId = "summon";

class Prompt {
public:
    void attach(QObject &root) {
        m_root = &root;
        if (m_pending)
            summon(std::exchange(m_pendingToken, QString{}));
    }

    void setTrayToken(const QString &token) { m_trayToken = token; }
    void summonFromTray(const char *page = nullptr) { summon(std::exchange(m_trayToken, QString{}), page); }

    void summon(const QString &token, const char *page = nullptr) {
        if (!m_root) {
            m_pending = true;
            m_pendingToken = token;
            return;
        }
        m_pending = false;
        auto *window = qobject_cast<QQuickWindow *>(m_root.data());
        const bool wayland = QGuiApplication::platformName().startsWith("wayland");
        const auto waylandToken = wayland ? token.toUtf8() : QByteArray{};
        const bool passToken = !waylandToken.isEmpty();
        QByteArray previousToken;
        if (passToken) {
            // Qt Wayland reads this when the surface is shown.
            previousToken = qgetenv("XDG_ACTIVATION_TOKEN");
            qputenv("XDG_ACTIVATION_TOKEN", waylandToken);
        }
        QMetaObject::invokeMethod(m_root.data(), "summon");
        if (window) {
            if (window->visibility() == QWindow::Minimized)
                window->showNormal();
            if (!wayland)
                window->raise();
            window->requestActivate();
        }
        if (passToken) {
            if (previousToken.isNull() || previousToken == waylandToken)
                qunsetenv("XDG_ACTIVATION_TOKEN");
            else
                qputenv("XDG_ACTIVATION_TOKEN", previousToken);
        }
        if (page)
            QMetaObject::invokeMethod(m_root.data(), page);

        // Hyprland can also focus an already-mapped prompt when a launcher
        // or an older portal doesn't give us a usable activation token.
        QObject::disconnect(m_focusOnFrame);
        if (!window || !wayland || qEnvironmentVariableIsEmpty("HYPRLAND_INSTANCE_SIGNATURE"))
            return;
        const auto focus = [window] {
            if (!window->isActive())
                QProcess::startDetached("hyprctl", {"dispatch", "focuswindow",
                    QStringLiteral("pid:%1").arg(QCoreApplication::applicationPid())});
        };
        if (window->isExposed())
            focus();
        else
            m_focusOnFrame = QObject::connect(window, &QQuickWindow::frameSwapped, window, focus,
                Qt::ConnectionType(Qt::QueuedConnection | Qt::SingleShotConnection));
    }

private:
    QPointer<QObject> m_root;
    QMetaObject::Connection m_focusOnFrame;
    QString m_pendingToken;
    QString m_trayToken;
    bool m_pending = false;
};

class ApplicationAdaptor final : public QDBusAbstractAdaptor {
    Q_OBJECT
    Q_CLASSINFO("D-Bus Interface", "org.freedesktop.Application")

public:
    ApplicationAdaptor(QObject *parent, Prompt &prompt) : QDBusAbstractAdaptor(parent), m_prompt(prompt) {}

public slots:
    void Voice() { m_prompt.summon({}, "voiceRequest"); }

    void Activate(const QVariantMap &platformData) {
        m_prompt.summon(platformData.value("activation-token").toString());
    }

private:
    Prompt &m_prompt;
};

using IconImage = std::tuple<int, int, QByteArray>;
using IconImages = QList<IconImage>;
using ToolTipData = std::tuple<QString, IconImages, QString, QString>;

IconImages trayIcon() {
    const QImage image = QGuiApplication::windowIcon().pixmap(32).toImage().convertToFormat(QImage::Format_ARGB32);
    if (image.isNull())
        return {};

    QByteArray pixels(image.width() * image.height() * int(sizeof(quint32)), Qt::Uninitialized);
    for (int y = 0; y < image.height(); ++y)
        qToBigEndian<quint32>(image.constScanLine(y), image.width(), pixels.data() + y * image.width() * sizeof(quint32));
    return {{image.width(), image.height(), std::move(pixels)}};
}

class StatusNotifierAdaptor final : public QDBusAbstractAdaptor {
    Q_OBJECT
    Q_CLASSINFO("D-Bus Interface", "org.kde.StatusNotifierItem")
    Q_PROPERTY(QString Category READ category CONSTANT)
    Q_PROPERTY(QString Id READ id CONSTANT)
    Q_PROPERTY(QString Title READ title CONSTANT)
    Q_PROPERTY(QString Status READ status CONSTANT)
    Q_PROPERTY(int WindowId READ windowId CONSTANT)
    Q_PROPERTY(QString IconName READ iconName CONSTANT)
    Q_PROPERTY(IconImages IconPixmap READ iconPixmap CONSTANT)
    Q_PROPERTY(ToolTipData ToolTip READ toolTip)
    Q_PROPERTY(bool ItemIsMenu READ itemIsMenu CONSTANT)
    Q_PROPERTY(QDBusObjectPath Menu READ menu CONSTANT)

public:
    StatusNotifierAdaptor(QObject *parent, const Backend &backend, Prompt &prompt)
        : QDBusAbstractAdaptor(parent), m_backend(backend), m_prompt(prompt), m_icon(trayIcon()) {}

    QString category() const { return QStringLiteral("ApplicationStatus"); }
    QString id() const { return QStringLiteral("hiphidj"); }
    QString title() const { return QStringLiteral("HiPhi DJ"); }
    QString status() const { return QStringLiteral("Active"); }
    int windowId() const { return 0; }
    QString iconName() const { return QIcon::hasThemeIcon(id()) ? id() : QString{}; }
    IconImages iconPixmap() const { return m_icon; }
    ToolTipData toolTip() const { return {QString{}, {}, title(), m_description}; }
    bool itemIsMenu() const { return false; }
    QDBusObjectPath menu() const { return QDBusObjectPath(QString::fromLatin1(menuPath)); }

    void refresh() {
        const auto track = m_backend.property("track").toMap();
        const auto trackTitle = track.value("title").toString();
        const auto artist = track.value("artist").toString();
        const auto description = trackTitle.isEmpty() ? artist : artist.isEmpty() ? trackTitle
            : tr("%1 — %2").arg(trackTitle, artist);
        const auto escaped = description.toHtmlEscaped();
        if (m_description != escaped) {
            m_description = escaped;
            emit NewToolTip();
        }
    }

public slots:
    void ProvideXdgActivationToken(const QString &token) { m_prompt.setTrayToken(token); }
    void Activate(int, int) { m_prompt.summonFromTray(); }

signals:
    void NewToolTip();

private:
    const Backend &m_backend;
    Prompt &m_prompt;
    const IconImages m_icon;
    QString m_description;
};

// DBusMenu encodes child layouts in variants so the recursive structure has
// the same finite signature at every depth: (ia{sv}av).
using MenuLayout = std::tuple<int, QVariantMap, QVariantList>;
using MenuPropertyGroup = std::tuple<int, QVariantMap>;
using MenuEvent = std::tuple<int, QString, QDBusVariant, uint>;
using MenuProperties = QList<MenuPropertyGroup>;
using MenuEvents = QList<MenuEvent>;
using MenuIds = QList<int>;

enum MenuId { Root, Show, Pause, ChooseRoom, EndSession, Separator, Profile, Settings, Quit, FirstRoom };

class MenuAdaptor final : public QDBusAbstractAdaptor {
    Q_OBJECT
    Q_CLASSINFO("D-Bus Interface", "com.canonical.dbusmenu")
    Q_PROPERTY(uint Version READ version CONSTANT)
    Q_PROPERTY(QString TextDirection READ textDirection)
    Q_PROPERTY(QString Status READ status CONSTANT)
    Q_PROPERTY(QStringList IconThemePath READ iconThemePath CONSTANT)

public:
    MenuAdaptor(QObject *parent, Backend &backend, Prompt &prompt)
        : QDBusAbstractAdaptor(parent), m_backend(backend), m_prompt(prompt) {}

    uint version() const { return 3; }
    QString textDirection() const { return QGuiApplication::isRightToLeft() ? "rtl" : "ltr"; }
    QString status() const { return QStringLiteral("normal"); }
    QStringList iconThemePath() const { return {}; }

    void refresh(bool languageChanged = false) {
        const auto zoneId = m_backend.property("zoneId").toString();
        const auto zones = m_backend.property("zones").toList();
        const bool active = m_backend.property("active").toBool() || m_backend.companion()->active();
        const auto action = m_backend.transportAction();
        if (!languageChanged && zoneId == m_zoneId && zones == m_zones && active == m_active && action == m_action)
            return;
        m_zoneId = zoneId;
        m_zones = zones;
        m_active = active;

        m_items.clear();
        m_items[Root] = {{"children-display", "submenu"}};
        m_items[Show] = label(tr("Show HiPhi DJ"));
        m_action = action;
        m_items[Pause] = label(action == "pause" ? tr("Pause") : tr("Play"), !action.isEmpty());
        m_items[EndSession] = label(tr("End session"), active);
        m_items[Separator] = {{"type", "separator"}};
        m_items[Profile] = label(tr("Profile"));
        m_items[Settings] = label(tr("Settings"));
        m_items[Quit] = label(tr("Quit"));

        QHash<QString, int> roomIds;
        m_roomOrder.clear();
        m_roomForItem.clear();
        for (const auto &entry : zones) {
            const auto zone = entry.toMap();
            const auto id = zone.value("id").toString();
            if (id.isEmpty() || roomIds.contains(id))
                continue;
            auto item = m_roomIds.value(id);
            if (!item)
                item = m_nextRoom++;
            roomIds.insert(id, item);
            m_roomForItem.insert(item, id);
            m_roomOrder.append(item);
            const auto name = zone.value("name").toString();
            m_items[item] = label(name.isEmpty() ? id : name);
            m_items[item].insert("toggle-type", "radio");
            m_items[item].insert("toggle-state", id == zoneId ? 1 : 0);
        }
        m_roomIds = std::move(roomIds);
        m_items[ChooseRoom] = label(tr("Choose room"), !m_roomOrder.isEmpty());
        m_items[ChooseRoom].insert("children-display", "submenu");
        emit LayoutUpdated(++m_revision, Root);
    }

public slots:
    uint GetLayout(int parentId, int depth, const QStringList &names, MenuLayout &layout) {
        layout = layoutFor(parentId, depth, names);
        return m_revision;
    }

    MenuProperties GetGroupProperties(const MenuIds &ids, const QStringList &names) const {
        MenuProperties items;
        if (ids.isEmpty()) {
            for (auto it = m_items.cbegin(); it != m_items.cend(); ++it)
                items.append({it.key(), selectProperties(it.value(), names)});
        } else {
            for (const int id : ids) {
                const auto it = m_items.constFind(id);
                if (it != m_items.cend())
                    items.append({id, selectProperties(it.value(), names)});
            }
        }
        return items;
    }

    QDBusVariant GetProperty(int id, const QString &name, const QDBusMessage &message) const {
        const auto it = m_items.constFind(id);
        if (it != m_items.cend() && it->contains(name))
            return QDBusVariant(it->value(name));
        message.setDelayedReply(true);
        QDBusConnection::sessionBus().send(message.createErrorReply(
            QDBusError::InvalidArgs, QStringLiteral("Unknown menu property")));
        return {};
    }

    void Event(int id, const QString &event, const QDBusVariant &, uint) { handleEvent(id, event); }

    MenuIds EventGroup(const MenuEvents &events) {
        MenuIds unknown;
        for (const auto &[id, event, data, timestamp] : events) {
            if (!handleEvent(id, event))
                unknown.append(id);
        }
        return unknown;
    }

    bool AboutToShow(int) const { return false; }

    MenuIds AboutToShowGroup(const MenuIds &ids, MenuIds &unknown) const {
        for (const int id : ids) {
            if (!m_items.contains(id))
                unknown.append(id);
        }
        return {};
    }

signals:
    void LayoutUpdated(uint revision, int parentId);

private:
    static QVariantMap label(QString text, bool enabled = true) {
        return {{"label", text.replace('_', "__")}, {"enabled", enabled}};
    }

    static QVariantMap selectProperties(const QVariantMap &props, const QStringList &names) {
        if (names.isEmpty())
            return props;
        QVariantMap selected;
        for (const auto &name : names) {
            const auto it = props.constFind(name);
            if (it != props.cend())
                selected.insert(name, it.value());
        }
        return selected;
    }

    MenuLayout layoutFor(int id, int depth, const QStringList &names) const {
        static const MenuIds rootOrder{Show, Pause, ChooseRoom, EndSession, Separator, Profile, Settings, Quit};
        QVariantList children;
        if (depth != 0 && (id == Root || id == ChooseRoom)) {
            const auto &order = id == Root ? rootOrder : m_roomOrder;
            for (const int child : order)
                children.append(QVariant::fromValue(layoutFor(child, depth < 0 ? -1 : depth - 1, names)));
        }
        return {id, selectProperties(m_items.value(id), names), std::move(children)};
    }

    bool handleEvent(int id, const QString &event) {
        const auto it = m_items.constFind(id);
        if (it == m_items.cend())
            return false;
        if (event != "clicked" || !it->value("enabled", true).toBool())
            return true;
        switch (id) {
        case Show: m_prompt.summonFromTray(); break;
        case Pause: m_backend.transport(m_action); break;
        case EndSession: m_backend.endSession(); break;
        case Profile: m_prompt.summonFromTray("showProfile"); break;
        case Settings: m_prompt.summonFromTray("settings"); break;
        case Quit: QCoreApplication::exit(0); break;
        default:
            if (const auto room = m_roomForItem.value(id); !room.isEmpty())
                m_backend.selectZone(room);
            break;
        }
        return true;
    }

    Backend &m_backend;
    Prompt &m_prompt;
    QHash<int, QVariantMap> m_items;
    QHash<QString, int> m_roomIds;
    QHash<int, QString> m_roomForItem;
    MenuIds m_roomOrder;
    int m_nextRoom = FirstRoom;
    uint m_revision = 0;
    QString m_zoneId;
    QString m_action;
    QVariantList m_zones;
    bool m_active = false;
};

using Shortcut = std::tuple<QString, QVariantMap>;
using Shortcuts = QList<Shortcut>;

class GlobalShortcut final : public QObject {
    Q_OBJECT

public:
    GlobalShortcut(const QDBusConnection &bus, Prompt &prompt, QObject *parent)
        : QObject(parent), m_bus(bus), m_prompt(prompt) {}

    ~GlobalShortcut() override {
        if (!m_request.isEmpty())
            m_bus.send(QDBusMessage::createMethodCall(portalService, m_request, requestInterface, "Close"));
        if (!m_session.isEmpty())
            m_bus.send(QDBusMessage::createMethodCall(portalService, m_session, "org.freedesktop.portal.Session", "Close"));
    }

    void start() {
        if (!m_bus.connect(portalService, portalPath, shortcutsInterface, "Activated",
                           this, SLOT(activated(QDBusObjectPath,QString,qulonglong,QVariantMap)))) {
            unavailable();
            return;
        }
        request("CreateSession", {}, {{"session_handle_token", token()}});
    }

private slots:
    void response(uint code, const QVariantMap &results) {
        disconnectRequest();
        if (code != 0) {
            unavailable();
            return;
        }
        if (m_session.isEmpty()) {
            m_session = results.value("session_handle").toString();
            if (m_session.isEmpty()) {
                unavailable();
                return;
            }
            const Shortcuts shortcuts{{QString::fromLatin1(shortcutId),
                {{"description", tr("Show HiPhi DJ")}, {"preferred_trigger", "CTRL+ALT+j"}}}};
            request("BindShortcuts", {QVariant::fromValue(QDBusObjectPath(m_session)),
                QVariant::fromValue(shortcuts), QString{}}, {});
            return;
        }
        const auto shortcuts = qdbus_cast<Shortcuts>(results.value("shortcuts"));
        for (const auto &[id, properties] : shortcuts) {
            if (id == shortcutId)
                return;
        }
        unavailable();
    }

    void activated(const QDBusObjectPath &session, const QString &id, qulonglong, const QVariantMap &options) {
        if (session.path() == m_session && id == shortcutId)
            m_prompt.summon(options.value("activation_token").toString());
    }

private:
    static QString token() { return QStringLiteral("hiphidj_") + QUuid::createUuid().toString(QUuid::Id128); }

    void request(const QString &method, QVariantList args, QVariantMap options) {
        const auto handle = token();
        const auto sender = m_bus.baseService().mid(1).replace('.', '_');
        const auto path = QStringLiteral("/org/freedesktop/portal/desktop/request/%1/%2").arg(sender, handle);
        // Subscribe before calling: a portal can answer before the method reply arrives.
        if (!listen(path)) {
            unavailable();
            return;
        }
        options.insert("handle_token", handle);
        args.append(options);
        auto call = QDBusMessage::createMethodCall(portalService, portalPath, shortcutsInterface, method);
        call.setArguments(args);
        auto *pending = new QDBusPendingCallWatcher(m_bus.asyncCall(call), this);
        connect(pending, &QDBusPendingCallWatcher::finished, this, [this, path](QDBusPendingCallWatcher *finished) {
            const QDBusPendingReply<QDBusObjectPath> reply = *finished;
            finished->deleteLater();
            if (m_request != path)
                return;
            if (reply.isError()) {
                disconnectRequest();
                unavailable();
            } else if (reply.value().path() != path) {
                disconnectRequest();
                if (!listen(reply.value().path()))
                    unavailable();
            }
        });
    }

    bool listen(const QString &path) {
        if (!m_bus.connect(portalService, path, requestInterface, "Response", this, SLOT(response(uint,QVariantMap))))
            return false;
        m_request = path;
        return true;
    }

    void disconnectRequest() {
        m_bus.disconnect(portalService, m_request, requestInterface, "Response", this, SLOT(response(uint,QVariantMap)));
        m_request.clear();
    }

    static void unavailable() { qWarning("HiPhi DJ: no global shortcut; launch hiphidj again to summon the prompt."); }

    QDBusConnection m_bus;
    Prompt &m_prompt;
    QString m_request;
    QString m_session;
};
} // namespace

struct Tray::Private {
    QDBusConnection bus = QDBusConnection::sessionBus();
    Prompt prompt;
    QObject activationObject;
    QObject itemObject;
    QObject menuObject;
    MenuAdaptor *menu = nullptr;
    StatusNotifierAdaptor *item = nullptr;
    bool ownsService = false;
};

Tray::Tray() : d(std::make_unique<Private>()) {}

Tray::~Tray() {
    if (d->ownsService)
        d->bus.unregisterService(appService);
}

Tray::Launch Tray::claimInstance(const QString &activationToken) {
    if (!d->bus.isConnected()) {
        qWarning("HiPhi DJ: cannot connect to the session bus.");
        return Launch::Failed;
    }
    new ApplicationAdaptor(&d->activationObject, d->prompt);
    // Export first so a concurrent launch can call Activate as soon as we own the name.
    if (!d->bus.registerObject(appPath, &d->activationObject, QDBusConnection::ExportAdaptors)) {
        qWarning("HiPhi DJ: cannot export the activation object.");
        return Launch::Failed;
    }
    const auto ownership = d->bus.interface()->registerService(appService);
    if (!ownership.isValid()) {
        qWarning() << "HiPhi DJ: cannot claim the application name:" << ownership.error().message();
        return Launch::Failed;
    }
    if (ownership.value() == QDBusConnectionInterface::ServiceRegistered) {
        d->ownsService = true;
        return Launch::Primary;
    }

    QVariantMap platformData;
    if (!activationToken.isEmpty())
        platformData.insert("activation-token", activationToken);
    auto call = QDBusMessage::createMethodCall(appService, appPath, "org.freedesktop.Application", "Activate");
    call.setArguments({platformData});
    const QDBusReply<void> reply = d->bus.call(call, QDBus::Block, 5000);
    if (reply.isValid())
        return Launch::ActivatedExisting;
    qWarning() << "HiPhi DJ: cannot summon the running prompt:" << reply.error().message();
    return Launch::Failed;
}

void Tray::start(Backend &backend, QObject &root) {
    d->prompt.attach(root);
    qDBusRegisterMetaType<IconImage>();
    qDBusRegisterMetaType<IconImages>();
    qDBusRegisterMetaType<ToolTipData>();
    qDBusRegisterMetaType<MenuLayout>();
    qDBusRegisterMetaType<MenuPropertyGroup>();
    qDBusRegisterMetaType<MenuProperties>();
    qDBusRegisterMetaType<MenuEvent>();
    qDBusRegisterMetaType<MenuEvents>();
    qDBusRegisterMetaType<MenuIds>();
    qDBusRegisterMetaType<Shortcut>();
    qDBusRegisterMetaType<Shortcuts>();
    // QtDBus resolves the aliases used in the adaptor's exported signatures by name.
    qRegisterMetaType<IconImages>("IconImages");
    qRegisterMetaType<ToolTipData>("ToolTipData");
    qRegisterMetaType<MenuLayout>("MenuLayout");
    qRegisterMetaType<MenuProperties>("MenuProperties");
    qRegisterMetaType<MenuEvents>("MenuEvents");
    qRegisterMetaType<MenuIds>("MenuIds");

    d->item = new StatusNotifierAdaptor(&d->itemObject, backend, d->prompt);
    d->menu = new MenuAdaptor(&d->menuObject, backend, d->prompt);
    retranslate();
    connect(&backend, &Backend::changed, this, [this] {
        d->item->refresh();
        d->menu->refresh();
    });
    if (d->bus.registerObject(menuPath, &d->menuObject, QDBusConnection::ExportAdaptors)
        && d->bus.registerObject(itemPath, &d->itemObject, QDBusConnection::ExportAdaptors)) {
        const auto registerItem = [this] {
            // Passing an object path registers it under our connection's unique name.
            auto call = QDBusMessage::createMethodCall(watcherService, "/StatusNotifierWatcher",
                watcherService, "RegisterStatusNotifierItem");
            call.setAutoStartService(false);
            call.setArguments({QString::fromLatin1(itemPath)});
            d->bus.asyncCall(call);
        };
        auto *watcher = new QDBusServiceWatcher(watcherService, d->bus, QDBusServiceWatcher::WatchForOwnerChange, this);
        connect(watcher, &QDBusServiceWatcher::serviceOwnerChanged, this,
            [registerItem](const QString &, const QString &, const QString &owner) {
                if (!owner.isEmpty())
                    registerItem();
            });
        registerItem();
    } else {
        qWarning("HiPhi DJ: cannot export the status notifier and its menu.");
    }

    (new GlobalShortcut(d->bus, d->prompt, &d->itemObject))->start();
}

void Tray::retranslate() {
    d->item->refresh();
    d->menu->refresh(true);
}

#include "tray.moc"
