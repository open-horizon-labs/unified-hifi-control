#include "lyrics.h"

#include <QJsonValue>
#include <QRegularExpression>
#include <QString>
#include <QStringList>
#include <QStringView>
#include <QVariantList>

#include <algorithm>
#include <vector>

namespace {

// Bounds so hostile or broken input cannot balloon the output.
constexpr qsizetype kMaxInputChars = 200000;
constexpr qsizetype kMaxSourceLines = 5000;
constexpr qsizetype kMaxLineChars = 1000;
constexpr qsizetype kMaxStampsPerLine = 16;
constexpr qsizetype kMaxTimedEntries = 4000;
constexpr qsizetype kMaxTimedChars = 300000;
constexpr qsizetype kMaxPlainChars = 100000;
constexpr qsizetype kMaxCreditChars = 500;
constexpr qsizetype kMaxTagChars = 64;
constexpr qint64 kMaxOffsetMs = 10 * 60 * 1000;

struct Timed {
    int ms;
    QString text;
};

struct Parsed {
    QStringList plain; // one entry per lyric line in source order; "" is a blank line
    std::vector<Timed> timed; // unsorted, offset not yet applied
    qint64 offsetMs = 0;
    bool usable = false; // at least one timed line with text
};

// Strips control characters and unifies every line break to "\n".
QString normalize(QString raw)
{
    bool truncated = false;
    if (raw.size() > kMaxInputChars) {
        raw.truncate(kMaxInputChars);
        truncated = true;
    }
    QString out;
    out.reserve(raw.size());
    for (qsizetype i = 0; i < raw.size(); ++i) {
        const QChar c = raw.at(i);
        const char16_t u = c.unicode();
        if (u == '\r') {
            if (i + 1 < raw.size() && raw.at(i + 1) == QLatin1Char('\n'))
                continue;
            out.append(QLatin1Char('\n'));
        } else if (u == '\n' || u == '\v' || u == '\f' || u == 0x85 || u == 0x2028 || u == 0x2029) {
            out.append(QLatin1Char('\n'));
        } else if (u == '\t') {
            out.append(QLatin1Char(' '));
        } else if (u < 0x20 || u == 0x7f || u == 0xfeff) {
            continue;
        } else {
            out.append(c);
        }
    }
    if (truncated) {
        // The last line is probably cut mid-way; drop it.
        const qsizetype cut = out.lastIndexOf(QLatin1Char('\n'));
        out.truncate(cut < 0 ? 0 : cut);
    }
    return out;
}

const QRegularExpression &timestampPattern()
{
    static const QRegularExpression re(QStringLiteral("^(\\d{1,3}):(\\d{1,2})(?:[.:](\\d{1,3}))?$"));
    return re;
}

const QRegularExpression &inlineStampPattern()
{
    static const QRegularExpression re(
        QStringLiteral("[\\[<]\\d{1,3}:\\d{1,2}(?:[.:]\\d{1,3})?[\\]>]"));
    return re;
}

// mm:ss, mm:ss.x, mm:ss.xx, mm:ss.xxx (or ":" before the fraction) -> ms.
bool parseTimestamp(const QString &body, int *ms)
{
    const QRegularExpressionMatch m = timestampPattern().match(body);
    if (!m.hasMatch())
        return false;
    const int minutes = m.capturedView(1).toInt();
    const int seconds = m.capturedView(2).toInt();
    if (seconds > 99)
        return false;
    int fraction = 0;
    const QStringView frac = m.capturedView(3);
    if (!frac.isEmpty()) {
        fraction = frac.toInt();
        if (frac.size() == 1)
            fraction *= 100;
        else if (frac.size() == 2)
            fraction *= 10;
    }
    *ms = (minutes * 60 + seconds) * 1000 + fraction;
    return true;
}

bool isMetadataKey(const QString &key)
{
    static const QStringList keys = {
        QStringLiteral("ti"), QStringLiteral("ar"), QStringLiteral("al"), QStringLiteral("au"),
        QStringLiteral("by"), QStringLiteral("offset"), QStringLiteral("length"),
        QStringLiteral("re"), QStringLiteral("ve"), QStringLiteral("la"), QStringLiteral("id"),
        QStringLiteral("tool"), QStringLiteral("lang"), QStringLiteral("#"),
    };
    return keys.contains(key.toLower());
}

QString cleanLine(QString text)
{
    text.remove(inlineStampPattern());
    text = text.trimmed();
    if (text.size() > kMaxLineChars) {
        text.truncate(kMaxLineChars);
        if (text.back().isHighSurrogate())
            text.chop(1);
        text = text.trimmed();
    }
    return text;
}

Parsed parse(const QString &raw)
{
    Parsed out;
    const QString src = normalize(raw);
    qsizetype timedChars = 0;
    qsizetype lineNo = 0;
    qsizetype start = 0;

    while (start <= src.size() && lineNo < kMaxSourceLines) {
        qsizetype end = src.indexOf(QLatin1Char('\n'), start);
        if (end < 0)
            end = src.size();
        const QStringView line = QStringView(src).mid(start, end - start);
        start = end + 1;
        ++lineNo;

        // Leading [mm:ss.xx] stamps and [key:value] metadata tags.
        QList<int> stamps;
        bool metadata = false;
        qsizetype pos = 0;
        while (true) {
            while (pos < line.size() && line.at(pos).isSpace())
                ++pos;
            if (pos >= line.size() || line.at(pos) != QLatin1Char('['))
                break;
            const qsizetype close = line.indexOf(QLatin1Char(']'), pos + 1);
            if (close < 0 || close - pos - 1 > kMaxTagChars)
                break;
            const QString body = line.mid(pos + 1, close - pos - 1).toString().trimmed();
            int ms = 0;
            if (parseTimestamp(body, &ms)) {
                if (stamps.size() < kMaxStampsPerLine)
                    stamps.append(ms);
            } else {
                const qsizetype colon = body.indexOf(QLatin1Char(':'));
                if (colon <= 0 || !isMetadataKey(body.left(colon).trimmed()))
                    break;
                metadata = true;
                if (body.left(colon).trimmed().compare(QLatin1String("offset"), Qt::CaseInsensitive) == 0) {
                    bool ok = false;
                    const qint64 value = body.mid(colon + 1).trimmed().toLongLong(&ok);
                    if (ok)
                        out.offsetMs = std::clamp(value, -kMaxOffsetMs, kMaxOffsetMs);
                }
            }
            pos = close + 1;
        }

        const QString text = cleanLine(line.mid(pos).toString());
        if (metadata && stamps.isEmpty() && text.isEmpty())
            continue; // pure metadata line, not lyrics

        out.plain.append(text);
        if (stamps.isEmpty())
            continue;
        for (const int ms : std::as_const(stamps)) {
            if (static_cast<qsizetype>(out.timed.size()) >= kMaxTimedEntries
                || timedChars + text.size() > kMaxTimedChars)
                break;
            timedChars += text.size();
            out.timed.push_back({ms, text});
            if (!text.isEmpty())
                out.usable = true;
        }
    }
    return out;
}

// Joins lines, trims blank edges, collapses blank runs to one stanza break.
QString joinPlain(const QStringList &lines)
{
    QString out;
    bool pendingBlank = false;
    for (const QString &line : lines) {
        if (line.isEmpty()) {
            pendingBlank = !out.isEmpty();
            continue;
        }
        if (out.size() + line.size() + 2 > kMaxPlainChars)
            break;
        if (!out.isEmpty())
            out.append(pendingBlank ? QStringLiteral("\n\n") : QStringLiteral("\n"));
        pendingBlank = false;
        out.append(line);
    }
    return out;
}

QString credit(const QJsonValue &value)
{
    QString text = value.toString().simplified();
    if (text.size() > kMaxCreditChars) {
        text.truncate(kMaxCreditChars);
        if (text.back().isHighSurrogate())
            text.chop(1);
        text = text.trimmed();
    }
    return text;
}

QVariantList timedLines(const Parsed &parsed)
{
    std::vector<Timed> sorted;
    sorted.reserve(parsed.timed.size());
    for (const Timed &t : parsed.timed) {
        const qint64 shifted = static_cast<qint64>(t.ms) - parsed.offsetMs;
        sorted.push_back({static_cast<int>(std::max<qint64>(shifted, 0)), t.text});
    }
    std::stable_sort(sorted.begin(), sorted.end(),
                     [](const Timed &a, const Timed &b) { return a.ms < b.ms; });

    QVariantList lines;
    lines.reserve(static_cast<qsizetype>(sorted.size()));
    bool previousEmpty = true; // no leading blank entries
    for (const Timed &t : sorted) {
        if (t.text.isEmpty() && previousEmpty)
            continue;
        previousEmpty = t.text.isEmpty();
        lines.append(QVariantMap{{QStringLiteral("ms"), t.ms}, {QStringLiteral("text"), t.text}});
    }
    return lines;
}

} // namespace

namespace Lyrics {

QVariantMap display(const QJsonObject &lyrics)
{
    const Parsed fromLrc = parse(lyrics.value(QStringLiteral("lrc")).toString());
    const Parsed fromText = parse(lyrics.value(QStringLiteral("text")).toString());

    QString text = joinPlain(fromText.plain);
    if (text.isEmpty())
        text = joinPlain(fromLrc.plain);
    if (text.isEmpty())
        return {};

    QVariantList lines;
    if (fromLrc.usable)
        lines = timedLines(fromLrc);
    else if (fromText.usable)
        lines = timedLines(fromText);

    return {
        {QStringLiteral("text"), text},
        {QStringLiteral("lines"), lines},
        {QStringLiteral("author"), credit(lyrics.value(QStringLiteral("author")))},
        {QStringLiteral("publisher"), credit(lyrics.value(QStringLiteral("publisher")))},
    };
}

} // namespace Lyrics
