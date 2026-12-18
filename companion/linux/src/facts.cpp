#include "facts.h"

#include <QJsonArray>
#include <QLocale>
#include <QMap>
#include <QObject>
#include <QStringList>
#include <QUrl>

namespace {

QString text(const QJsonValue &value)
{
    return value.toString().trimmed();
}

QLocale ungroupedLocale()
{
    QLocale locale;
    locale.setNumberOptions(locale.numberOptions() | QLocale::OmitGroupSeparator);
    return locale;
}

QString withLabel(const QString &label, const QString &value)
{
    return value.isEmpty() ? QString() : QObject::tr("%1: %2").arg(label, value);
}

void appendUnique(QStringList &lines, const QString &line, Qt::CaseSensitivity cs = Qt::CaseSensitive)
{
    if (!line.isEmpty() && !lines.contains(line, cs))
        lines.append(line);
}

QString reference(const QString &name, const QString &link)
{
    if (name.isEmpty())
        return link;
    if (link.isEmpty() || name == link)
        return name;
    return QObject::tr("%1 — %2").arg(name, link);
}

QString clockTime(double seconds)
{
    if (!(seconds > 0 && seconds < 0x1p63))
        return {};
    const auto total = static_cast<qint64>(seconds);
    const auto locale = ungroupedLocale();
    const auto padded = [&locale](qint64 number) {
        const auto digits = locale.toString(number);
        return number < 10 ? locale.zeroDigit() + digits : digits;
    };
    if (total >= 3600)
        return QObject::tr("%1:%2:%3").arg(locale.toString(total / 3600),
                                         padded(total / 60 % 60), padded(total % 60));
    return QObject::tr("%1:%2").arg(locale.toString(total / 60), padded(total % 60));
}

void addNames(QStringList &names, const QJsonValue &value)
{
    if (!value.isArray()) {
        appendUnique(names, text(value), Qt::CaseInsensitive);
        return;
    }
    const auto entries = value.toArray();
    for (const auto &entry : entries)
        appendUnique(names, text(entry), Qt::CaseInsensitive);
}

bool albumScope(const QString &scope)
{
    return scope == "release" || scope == "album" || scope == "release-group";
}

QString genreLabel(const QString &scope)
{
    if (scope == "artist") return QObject::tr("Artist genres");
    if (albumScope(scope)) return QObject::tr("Album genres");
    if (scope == "recording") return QObject::tr("Recording genres");
    return QObject::tr("Genres");
}

using Genres = QMap<QString, QStringList>;

bool addDocumentFacts(QStringList &lines, Genres &genres, const QJsonObject &doc, const QString &publisher)
{
    bool useful = false;
    const auto scope = text(doc.value("entityScope"));
    const auto facts = doc.value("facts").toArray();
    for (const auto &entry : facts) {
        const auto fact = entry.toObject();
        auto name = text(fact.value("field"));
        if (name.startsWith("musicbrainz:"))
            name.remove(0, 12);
        const auto value = fact.value("value");
        const auto factScope = fact.value("scope").toString(scope);
        if (name == "genre" || name == "genres") {
            if (publisher == "wikidata")
                continue; // IDs are resolved into localized labels in details.genres.
            QStringList names;
            addNames(names, value);
            if (!names.isEmpty()) {
                auto &group = genres[genreLabel(factScope)];
                for (const auto &item : names)
                    appendUnique(group, item, Qt::CaseInsensitive);
                useful = true;
            }
            continue;
        }
        // Only known music fields belong here. Entity labels, recommendations,
        // identifiers and search metadata are not facts about the music.
        QString line;
        if (name == "summary" || name == "description") {
            line = text(value);
        } else if (name == "length" && (factScope.isEmpty() || factScope == "recording")) {
            const auto ms = value.toDouble();
            if (ms > 0)
                line = withLabel(QObject::tr("Duration"), clockTime(ms / 1000.0 + 0.5));
        } else if (name == "releaseDate" || name == "first-release-date") {
            line = withLabel(QObject::tr("Release date"), text(value));
        } else if (name == "label" && albumScope(factScope) && publisher != "wikidata") {
            line = withLabel(QObject::tr("Label"), text(value));
        } else if (name == "credits") {
            QStringList names;
            addNames(names, value);
            line = withLabel(QObject::tr("Credits"), QLocale().createSeparatedList(names));
        }
        if (!line.isEmpty()) {
            appendUnique(lines, line);
            useful = true;
        }
    }
    return useful;
}

bool uncertain(const QJsonObject &object)
{
    return object.value("ambiguous").toBool() || object.value("status") == "ambiguous"
        || object.value("basis") == "metadata-candidates";
}

bool unavailable(const QJsonObject &object)
{
    const auto status = object.value("status");
    return status == "unavailable" || status == "error";
}

bool reliable(const QJsonObject &details)
{
    if (uncertain(details) || unavailable(details))
        return false;
    // Enrichment documents are not linked to individual candidates in the
    // response. Don't assign their facts to the current music on a guess.
    for (const auto *key : {"entities", "catalog"}) {
        const auto entries = details.value(key).toArray();
        for (const auto &entry : entries)
            if (uncertain(entry.toObject()))
                return false;
    }
    return true;
}

QString publicLink(const QJsonValue &value)
{
    const auto link = text(value);
    const QUrl url(link, QUrl::StrictMode);
    if (!url.isValid() || (url.scheme() != "https" && url.scheme() != "http")
        || url.host().isEmpty() || !url.userInfo().isEmpty())
        return {};
    const auto path = url.path();
    if (url.host().startsWith("api.") || path.startsWith("/ws/") || path.contains("/api/")
        || path.endsWith("/api.php") || path.endsWith("/rest.php") || path.contains("/rest.php/")
        || path.startsWith("/wiki/Special:EntityData/"))
        return {};
    return link;
}

QString publisherName(const QString &publisher)
{
    if (publisher == "wikipedia") return QStringLiteral("Wikipedia");
    if (publisher == "wikidata") return QStringLiteral("Wikidata");
    if (publisher == "musicbrainz" || publisher == "musicbrainz-snapshot") return QStringLiteral("MusicBrainz");
    if (publisher == "listenbrainz") return QStringLiteral("ListenBrainz");
    return {};
}

QString licenseReference(const QJsonObject &license)
{
    return reference(text(license.value("id")), publicLink(license.value("url")));
}

void addAttribution(QStringList &sources, const QJsonObject &doc, const QString &publisher)
{
    const auto license = doc.value("license").toObject();
    const auto authors = text(license.value("attribution"));
    QStringList credit;
    appendUnique(credit, reference(publisherName(publisher), publicLink(doc.value("sourceUrl"))));
    appendUnique(credit, authors);
    appendUnique(credit, withLabel(QObject::tr("License"), licenseReference(license)));
    appendUnique(credit, withLabel(QObject::tr("Revision history"), publicLink(license.value("historyUrl"))));
    const auto change = text(license.value("modification"));
    if (!change.isEmpty() && change != "none" && change != "unmodified")
        credit.append(change == "extracted" ? QObject::tr("Excerpted") : QObject::tr("Adapted"));
    appendUnique(credit, withLabel(QObject::tr("License for adaptations"),
                                   licenseReference(license.value("modificationsShareAlike").toObject())));
    if (!credit.isEmpty())
        appendUnique(sources, credit.join(u'\n'));
}

// A recording may have several editions while a credited artist is independently
// known. Only show the artist's own article after the verified entity → page join.
bool artistArticle(const QJsonObject &doc, const QJsonArray &entities)
{
    if (doc.value("source") != "wikipedia")
        return false;
    const auto qid = text(doc.value("resolution").toObject().value("qid"));
    if (qid.isEmpty())
        return false;
    for (const auto &entry : entities) {
        const auto entity = entry.toObject();
        if (entity.value("kind") == "artist" && entity.value("qid") == qid &&
            !text(entity.value("mbid")).isEmpty())
            return true;
    }
    return false;
}

QString renderCloud(const QJsonObject &details, bool attribution)
{
    if (unavailable(details))
        return {};
    const bool identified = reliable(details);
    const auto entities = details.value("entities").toArray();

    QStringList lines;
    Genres genres;
    const auto sources = details.value("sources").toArray();
    for (const auto &entry : sources) {
        const auto source = entry.toObject();
        const auto doc = source.value("document").toObject();
        if (uncertain(source) || unavailable(source) || uncertain(doc) || unavailable(doc))
            continue;
        const auto publisher = doc.value("source").toString(text(source.value("source")));
        if (artistArticle(doc, entities) && !text(doc.value("rawText")).isEmpty()) {
            const auto license = doc.value("license").toObject();
            if (text(license.value("attribution")).isEmpty() || text(license.value("id")).isEmpty())
                continue;
            if (attribution)
                addAttribution(lines, doc, publisher);
            else {
                const auto lead = text(doc.value("rawText")).section(u'\n', 0, 0).trimmed();
                const auto end = lead.lastIndexOf(". ", 600);
                appendUnique(lines, lead.size() <= 600 ? lead : end > 100 ? lead.left(end + 1) : lead.left(600) + u'…');
            }
            continue;
        }
        if (!identified)
            continue;
        if (attribution) {
            QStringList sourceLines;
            Genres sourceGenres;
            if (addDocumentFacts(sourceLines, sourceGenres, doc, publisher))
                addAttribution(lines, doc, publisher);
        } else {
            addDocumentFacts(lines, genres, doc, publisher);
        }
    }

    const auto reportedGenres = identified ? details.value("genres").toArray() : QJsonArray();
    for (const auto &entry : reportedGenres) {
        const auto item = entry.toObject();
        const auto label = text(item.value("label"));
        if (label.isEmpty() || uncertain(item) || unavailable(item))
            continue;
        if (attribution)
            appendUnique(lines, publicLink(item.value("source")));
        else
            appendUnique(genres[genreLabel(text(item.value("scope")))], label, Qt::CaseInsensitive);
    }
    for (auto it = genres.cbegin(); it != genres.cend(); ++it)
        appendUnique(lines, withLabel(it.key(), QLocale().createSeparatedList(it.value())));
    return lines.join(attribution ? QStringLiteral("\n\n") : QStringLiteral("\n"));
}

} // namespace

namespace Facts {

QString native(const QJsonObject &item)
{
    QStringList lines;
    const auto track = item.value("track").toObject();
    const auto year = item.value("year");
    const auto yearNumber = year.toInteger();
    appendUnique(lines, withLabel(QObject::tr("Year"),
                                  yearNumber > 0 ? ungroupedLocale().toString(yearNumber) : text(year)));
    appendUnique(lines, withLabel(QObject::tr("Label"), text(item.value("label"))));

    QStringList genres;
    addNames(genres, item.value("genres"));
    if (genres.isEmpty())
        addNames(genres, track.value("genre"));
    appendUnique(lines, withLabel(QObject::tr("Genres"), QLocale().createSeparatedList(genres)));
    appendUnique(lines, withLabel(QObject::tr("Duration"),
                                  clockTime(item.value("duration_seconds").toDouble(track.value("duration").toDouble()))));

    const auto composer = text(track.value("composer"));
    bool creditedComposer = false;
    QStringList credits;
    const auto entries = item.value("credits").toArray();
    for (const auto &entry : entries) {
        const auto credit = entry.toObject();
        const auto name = text(credit.value("name"));
        if (name.isEmpty())
            continue;
        // Roon's composer role is known; an unknown numeric role is not a credit label.
        const auto role = credit.value("role");
        const bool composerRole = role.toInteger() == 1 || text(role).compare("Composer", Qt::CaseInsensitive) == 0;
        creditedComposer |= composerRole && name.compare(composer, Qt::CaseInsensitive) == 0;
        appendUnique(credits, reference(name, composerRole ? QObject::tr("Composer") : text(role)));
    }
    if (!creditedComposer)
        appendUnique(lines, withLabel(QObject::tr("Composer"), composer));
    appendUnique(lines, withLabel(QObject::tr("Credits"), QLocale().createSeparatedList(credits)));

    if (!track.isEmpty()) {
        const auto locale = ungroupedLocale();
        const auto number = [&](const char *field) {
            const auto value = track.value(field).toInteger();
            return value > 0 ? locale.toString(value) : QString();
        };
        appendUnique(lines, withLabel(QObject::tr("Disc"), number("discNumber")));
        appendUnique(lines, withLabel(QObject::tr("Track"), number("trackNumber")));
        appendUnique(lines, withLabel(QObject::tr("Format"), text(track.value("format"))));
        if (const auto rate = number("sampleRate"); !rate.isEmpty())
            appendUnique(lines, withLabel(QObject::tr("Sample rate"), QObject::tr("%1 Hz").arg(rate)));
        if (const auto bits = number("bitDepth"); !bits.isEmpty())
            appendUnique(lines, withLabel(QObject::tr("Bit depth"), QObject::tr("%1 bit").arg(bits)));
    }
    return lines.join(u'\n');
}

QString cloud(const QJsonObject &details)
{
    return renderCloud(details, false);
}

QString sources(const QJsonObject &details)
{
    return renderCloud(details, true);
}

} // namespace Facts
