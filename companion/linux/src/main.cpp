#include <QDir>
#include <QFile>
#include <QStandardPaths>
#include <QGuiApplication>
#include <QIcon>
#include <QKeySequence>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickStyle>
#include <QQuickWindow>
#include <QTimer>
#include <QUrl>

#include <optional>

#include "backend.h"
#include "remote.h"
#include "theme.h"
#include "translator.h"
#include "tray.h"
#include "proxy.h"

int main(int argc, char *argv[]) {
    if (argc > 1 && QByteArray(argv[1]) == "--mcp-proxy")
        return runProxy(argc, argv);
    const auto shot = qEnvironmentVariable("OMARCHY_LOOK_SCREENSHOT");
    // Read this before Qt initializes the window system, so a second launch
    // can forward the launcher's Wayland activation token to the first.
    const auto activationToken = qEnvironmentVariable("XDG_ACTIVATION_TOKEN");
    QGuiApplication app(argc, argv);
    app.setApplicationName("hiphidj");
    app.setApplicationVersion("0.1.0");
    // Keep extension credentials, journal and device links separate from a
    // bridge on this machine, including when the shell has CONFIG_DIR set.
    const auto data = QStandardPaths::writableLocation(QStandardPaths::AppLocalDataLocation);
    const auto engineDir = QDir(data).filePath("engine");
    if (data.isEmpty() || !QDir().mkpath(engineDir) ||
        !QFile::setPermissions(engineDir, QFile::ReadOwner | QFile::WriteOwner | QFile::ExeOwner))
        return 1;
    qputenv("UHC_CONFIG_DIR", QFile::encodeName(engineDir));
    qputenv("UHC_DATA_DIR", QFile::encodeName(engineDir));
    qputenv("CONFIG_DIR", QFile::encodeName(engineDir));

    std::optional<Tray> tray;
    if (shot.isEmpty()) {
        tray.emplace();
        switch (tray->claimInstance(activationToken)) {
        case Tray::Launch::ActivatedExisting: return 0;
        case Tray::Launch::Failed: return 1;
        case Tray::Launch::Primary: break;
        }
        app.setQuitOnLastWindowClosed(false);
    }

    // Matches the window to hiphidj.desktop, so the compositor (Wayland app_id)
    // and the launcher pick up the same dial as the phone.
    app.setDesktopFileName("hiphidj");
    app.setWindowIcon(QIcon(":/hiphidj.png"));

    QQuickStyle::setStyle("Material");

    // Installed before anything is translated, and every qsTr() binding is
    // re-evaluated when the Omarchy language changes.
    Translator translator;
    app.installTranslator(&translator);

    Theme theme;
    Backend backend;
    if (shot.isEmpty() && qEnvironmentVariableIsSet("HIPHIDJ_REMOTE_USER")
        && !startRemote(backend))
        return 1;

    QQmlApplicationEngine engine;
    QObject::connect(&translator, &Translator::changed, &engine, &QQmlEngine::retranslate);
    engine.rootContext()->setContextProperty("translator", &translator);
    engine.rootContext()->setContextProperty("theme", &theme);
    engine.rootContext()->setContextProperty("backend", &backend);
    engine.load(QUrl("qrc:/Main.qml"));
    if (engine.rootObjects().isEmpty())
        return 1;

    // `omarchy agent look app` runs the app offscreen with these set, to see
    // the window without a display: size it to OMARCHY_LOOK_SIZE when given,
    // press the keys in OMARCHY_LOOK_KEYS through the window's Shortcuts,
    // save it once it has settled, and quit.
    if (!shot.isEmpty()) {
        const QStringList size = qEnvironmentVariable("OMARCHY_LOOK_SIZE").split('x');
        if (auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().constFirst()); window && size.size() == 2)
            window->resize(size[0].toInt(), size[1].toInt());
        const QStringList keys = qEnvironmentVariable("OMARCHY_LOOK_KEYS").split(' ', Qt::SkipEmptyParts);
        for (int i = 0; i < keys.size(); ++i) {
            QTimer::singleShot(800 + i * 300, &app, [&engine, key = QKeySequence(keys[i])] {
                for (QObject *shortcut : engine.rootObjects().constFirst()->findChildren<QObject *>()) {
                    if (qstrcmp(shortcut->metaObject()->className(), "QQuickShortcut") == 0
                        && shortcut->property("enabled").toBool()
                        && QKeySequence(shortcut->property("sequence").toString()) == key) {
                        QMetaObject::invokeMethod(shortcut, "activated");
                        break;
                    }
                }
            });
        }
        const int delay = qEnvironmentVariableIsSet("OMARCHY_LOOK_DELAY_MS") ? qEnvironmentVariableIntValue("OMARCHY_LOOK_DELAY_MS") : 1500;
        QTimer::singleShot(800 + keys.size() * 300 + delay, &app, [&engine, shot] {
            if (auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().constFirst()))
                window->grabWindow().save(shot);
            QCoreApplication::exit(0);
        });
    } else {
        tray->start(backend, *engine.rootObjects().constFirst());
        QObject::connect(&translator, &Translator::changed, &*tray, &Tray::retranslate);
        backend.start();
    }

    return app.exec();
}
