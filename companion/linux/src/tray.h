#pragma once

#include <QObject>

#include <memory>

class Backend;

class Tray final : public QObject {
public:
    enum class Launch { Primary, ActivatedExisting, Failed };

    Tray();
    ~Tray() override;

    Launch claimInstance(const QString &activationToken);
    void start(Backend &backend, QObject &root);
    void retranslate();

private:
    struct Private;
    std::unique_ptr<Private> d;
};
