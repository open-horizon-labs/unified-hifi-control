#include <QJsonObject>
#include <QtTest>

#include "lyrics.h"

namespace {

QJsonObject make(const QString &text, const QString &lrc = QString())
{
    QJsonObject o;
    if (!text.isNull())
        o.insert(QStringLiteral("text"), text);
    if (!lrc.isNull())
        o.insert(QStringLiteral("lrc"), lrc);
    return o;
}

QList<int> msOf(const QVariantMap &d)
{
    QList<int> out;
    for (const QVariant &v : d.value(QStringLiteral("lines")).toList())
        out.append(v.toMap().value(QStringLiteral("ms")).toInt());
    return out;
}

QStringList textOf(const QVariantMap &d)
{
    QStringList out;
    for (const QVariant &v : d.value(QStringLiteral("lines")).toList())
        out.append(v.toMap().value(QStringLiteral("text")).toString());
    return out;
}

} // namespace

class LyricsTests : public QObject {
    Q_OBJECT

private slots:
    void emptyInputGivesEmptyMap()
    {
        QVERIFY(Lyrics::display({}).isEmpty());
        QVERIFY(Lyrics::display(make(QStringLiteral("  \n \r\n "))).isEmpty());
        QJsonObject creditsOnly{{"author", "Someone"}, {"publisher", "Somewhere"}};
        QVERIFY(Lyrics::display(creditsOnly).isEmpty());
    }

    void plainTextKeepsStanzasAndCredits()
    {
        QJsonObject in = make(QStringLiteral("\n\nfirst line\r\nsecond line\r\n\r\n\r\n\r\nnext verse  \n\n"));
        in.insert("author", "  A. Writer \n");
        in.insert("publisher", "Pub   House");
        const QVariantMap d = Lyrics::display(in);
        QCOMPARE(d.value("text").toString(), QStringLiteral("first line\nsecond line\n\nnext verse"));
        QVERIFY(d.value("lines").toList().isEmpty());
        QCOMPARE(d.value("author").toString(), QStringLiteral("A. Writer"));
        QCOMPARE(d.value("publisher").toString(), QStringLiteral("Pub House"));
    }

    void timedLrcFractionForms()
    {
        const QVariantMap d = Lyrics::display(make(QString(),
            QStringLiteral("[00:01.5]one\n[00:02.25]two\n[01:03.125]three\n[02:00]four\n[00:05:50]five")));
        QCOMPARE(msOf(d), (QList<int>{1500, 2250, 5500, 63125, 120000}));
        QCOMPARE(textOf(d), (QStringList{"one", "two", "five", "three", "four"}));
        QCOMPARE(d.value("text").toString(), QStringLiteral("one\ntwo\nthree\nfour\nfive"));
    }

    void multipleTimestampsRepeatLine()
    {
        const QVariantMap d = Lyrics::display(make(QString(),
            QStringLiteral("[00:30.00][01:10.00] chorus\n[00:10.00]verse")));
        QCOMPARE(msOf(d), (QList<int>{10000, 30000, 70000}));
        QCOMPARE(textOf(d), (QStringList{"verse", "chorus", "chorus"}));
        QCOMPARE(d.value("text").toString(), QStringLiteral("chorus\nverse"));
    }

    void offsetShiftsTimesAndClampsAtZero()
    {
        const QVariantMap d = Lyrics::display(make(QString(),
            QStringLiteral("[ti:Song]\n[offset:500]\n[00:00.20]a\n[00:10.00]b")));
        QCOMPARE(msOf(d), (QList<int>{0, 9500}));
        QVERIFY(!d.value("text").toString().contains("ti:"));
        QVERIFY(!d.value("text").toString().contains("offset"));

        const QVariantMap late = Lyrics::display(make(QString(),
            QStringLiteral("[offset:-1000]\n[00:01.00]a")));
        QCOMPARE(msOf(late), (QList<int>{2000}));
    }

    void crlfAndUnicode()
    {
        const QVariantMap d = Lyrics::display(make(QString(),
            QStringLiteral("\uFEFF[00:01.00]caf\u00e9 \u2603\r\n[00:02.00]\u65e5\u672c\u8a9e\u2028[00:03.00]\U0001F3B5 emoji\r")));
        QCOMPARE(msOf(d), (QList<int>{1000, 2000, 3000}));
        QCOMPARE(textOf(d), (QStringList{QStringLiteral("caf\u00e9 \u2603"),
                                         QStringLiteral("\u65e5\u672c\u8a9e"),
                                         QStringLiteral("\U0001F3B5 emoji")}));
    }

    void metadataOnlyLrcFallsBackToPlainText()
    {
        const QVariantMap d = Lyrics::display(make(QStringLiteral("real words\nmore words"),
            QStringLiteral("[ti:Name]\n[ar:Artist]\n[offset:100]")));
        QCOMPARE(d.value("text").toString(), QStringLiteral("real words\nmore words"));
        QVERIFY(d.value("lines").toList().isEmpty());

        // Nothing but metadata anywhere is no content.
        QVERIFY(Lyrics::display(make(QString(), QStringLiteral("[ti:Name]\n[ar:Artist]"))).isEmpty());
    }

    void malformedLrcIsPlainText()
    {
        const QVariantMap d = Lyrics::display(make(QString(),
            QStringLiteral("[00:1x]nope\n[99:999:999]nope\n[00:75.00 oops\njust a line")));
        QVERIFY(d.value("lines").toList().isEmpty());
        QVERIFY(d.value("text").toString().contains("just a line"));
    }

    void sectionHeadersSurviveAndWordStampsGo()
    {
        const QVariantMap d = Lyrics::display(make(QStringLiteral(
            "[Chorus]\n[00:01.00]<00:01.00>hel<00:01.40>lo [00:01.80]there\n[Verse 2]")));
        QCOMPARE(d.value("text").toString(), QStringLiteral("[Chorus]\nhello there\n[Verse 2]"));
        QCOMPARE(msOf(d), (QList<int>{1000}));
        QCOMPARE(textOf(d), (QStringList{"hello there"}));
    }

    void plainTextContainingLrcIsStripped()
    {
        const QVariantMap d = Lyrics::display(make(QStringLiteral("[ar:X]\n[00:01.00]hello\n[00:02.00]\n[00:03.00]world")));
        QCOMPARE(d.value("text").toString(), QStringLiteral("hello\n\nworld"));
        QCOMPARE(msOf(d), (QList<int>{1000, 2000, 3000}));
        QCOMPARE(textOf(d), (QStringList{"hello", "", "world"}));
    }

    void timedTextDerivedFromLrcWhenTextMissing()
    {
        const QVariantMap d = Lyrics::display(make(QString(), QStringLiteral("[00:02.00]b\n\n[00:01.00]a")));
        QCOMPARE(d.value("text").toString(), QStringLiteral("b\n\na"));
        QCOMPARE(textOf(d), (QStringList{"a", "b"}));
    }

    void stampsWithoutWordsAreNotUsable()
    {
        const QVariantMap d = Lyrics::display(make(QStringLiteral("some words"),
            QStringLiteral("[00:01.00]\n[00:02.00]  ")));
        QVERIFY(d.value("lines").toList().isEmpty());
        QCOMPARE(d.value("text").toString(), QStringLiteral("some words"));
    }

    void amplificationIsBounded()
    {
        // Many stamps on one line, many lines, and huge input all stay capped.
        QString stamps;
        for (int i = 0; i < 20000; ++i)
            stamps += QStringLiteral("[00:%1.00]").arg(i % 60, 2, 10, QLatin1Char('0'));
        QString lrc;
        for (int i = 0; i < 3000; ++i)
            lrc += stamps.left(16 * 10) + QStringLiteral("x") + QString::number(i) + QLatin1Char('\n');
        lrc += stamps + QStringLiteral("tail\n");
        const QVariantMap d = Lyrics::display(make(QString(), lrc));
        QVERIFY(d.value("lines").toList().size() <= 4000);
        QVERIFY(d.value("text").toString().size() <= 100000);

        const QString huge(5 * 1000 * 1000, QLatin1Char('a'));
        const QVariantMap h = Lyrics::display(make(huge));
        QVERIFY(h.isEmpty() || h.value("text").toString().size() <= 100000);

        QJsonObject credits{{"text", "x"}, {"author", QString(100000, QLatin1Char('q'))}};
        QVERIFY(Lyrics::display(credits).value("author").toString().size() <= 500);
    }
};

QTEST_APPLESS_MAIN(LyricsTests)
#include "lyrics_tests.moc"
