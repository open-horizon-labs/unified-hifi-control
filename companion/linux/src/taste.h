#pragma once

#include <QCoreApplication>
#include <QVariantMap>

// One draft shared by the tray and the private remote. Only explicit answers enter the profile.
class TasteGuide {
    Q_DECLARE_TR_FUNCTIONS(TasteGuide)
  public:
    TasteGuide(QString profile, const QVariantMap &track);
    void setRoomArtists(QStringList artists);
    QVariantMap page() const;
    bool answer(const QString &action, QString choice);
    bool reviewing() const { return index == questions.size(); }
    QString preview() const;
    const QString original;

  private:
    enum Step { Sounds, Artists, Discovery, Avoid };
    struct Question {
        QString title, key;
        QStringList options;
        QString placeholder;
        QStringList saved, selected;
    };
    QList<Question> questions;
    QStringList roomArtists;
    int index = 0;
    int reviewFrom = 0;
    QStringList artistSuggestions() const;
    QString starter() const;
};
