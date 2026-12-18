#pragma once
#include <QObject>
#include <QProcess>

class Voice : public QObject {
    Q_OBJECT
  public:
    static constexpr int maxBytes = 16000 * 2 * 30;
    bool recording() const { return mic != nullptr; }
    void start();
    void finish();
    void cancel();
    void transcribe(QByteArray pcm);
  signals:
    void captured(QByteArray pcm);
    void transcript(QString text);
    void failed(QString reason);

  private:
    void fail(QString reason);
    QProcess *mic = nullptr;
    QProcess *server = nullptr;
    QByteArray buffer;
};
