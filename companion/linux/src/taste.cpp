#include "taste.h"
#include <algorithm>

namespace {
// Examples invite a choice. They are neither recommendations nor claims about catalog availability.
struct Sound {
    const char *name;
    const char *artists;
};
constexpr Sound sounds[] = {
    {"Jazz", "Miles Davis|Nina Simone|Bill Evans|Nubya Garcia"},
    {"Rock", "Radiohead|Fleetwood Mac|Jimi Hendrix|The War on Drugs"},
    {"Soul & R&B", "Stevie Wonder|Sade|D’Angelo|Cleo Sol"},
    {"Folk", "Joni Mitchell|Nick Drake|Adrianne Lenker|Paul Simon"},
    {"Classical", "J. S. Bach|Claude Debussy|Martha Argerich|Yo-Yo Ma"},
    {"Electronic", "Four Tet|Kraftwerk|Björk|Burial"},
    {"Pop", "Prince|Kate Bush|Beyoncé|Charli xcx"},
    {"Hip-hop", "A Tribe Called Quest|Kendrick Lamar|Missy Elliott|Little Simz"},
    {"Blues", "B.B. King|Bonnie Raitt|Muddy Waters|Buddy Guy"},
    {"Country", "Dolly Parton|Willie Nelson|Kacey Musgraves|Jason Isbell"},
    {"Latin", "Celia Cruz|Bad Bunny|Natalia Lafourcade|Rubén Blades"},
    {"Metal", "Black Sabbath|Metallica|Tool|Gojira"},
    {"Ambient", "Brian Eno|Hiroshi Yoshimura|Grouper|Hania Rani"},
    {"Reggae", "Bob Marley|Toots and the Maytals|Chronixx|Koffee"},
    {"Afrobeat", "Fela Kuti|Tony Allen|Antibalas|Seun Kuti"},
    {"Bossa nova", "João Gilberto|Nara Leão|Antônio Carlos Jobim|Astrud Gilberto"},
};
void appendUnique(QStringList &out, const QString &name) {
    if (!name.isEmpty() && !name.contains("; ") &&
        !out.contains(name, Qt::CaseInsensitive))
        out.append(name);
}
} // namespace

TasteGuide::TasteGuide(QString profile, const QVariantMap &track) : original(std::move(profile)) {
    QStringList genres;
    for (const auto &sound : sounds)
        genres.append(QString::fromUtf8(sound.name));
    QStringList avoid{
        tr("Live versions"), tr("Explicit lyrics"),           tr("Remixes"), tr("Covers"), tr("Vocals"),
        tr("Long intros"),   tr("Repeats from the past week")};
    const auto title = track.value("title").toString().simplified();
    const auto artist = track.value("artist").toString().simplified();
    appendUnique(roomArtists, artist);
    if (!title.isEmpty() && !artist.isEmpty())
        appendUnique(avoid, tr("%1 by %2").arg(title, artist));
    questions = {
        {tr("What sounds draw you in?"), "Styles", genres, tr("Add another style"), {}, {}},
        {tr("Who should shape your sets?"), "Artists", {}, tr("Add another artist"), {}, {}},
        {tr("How far should the DJ wander?"),
         "Discovery",
         {tr("Mostly familiar songs"), tr("Deep cuts by artists I know"),
          tr("Familiar favorites and new artists in equal measure"),
          tr("Mostly new artists and unexpected connections")},
         {},
         {},
         {}},
        {tr("What should the DJ leave out?"),
         "Avoid unless requested",
         avoid,
         tr("Add an artist, track or dealbreaker"),
         {},
         {}},
    };
    // Match only our own bullet labels; never replace free-form notes that happen to mention a style.
    const auto lines = original.split('\n');
    for (auto &q : questions) {
        q.key = "- " + q.key + ": ";
        for (const auto &line : lines) {
            if (!line.startsWith(q.key))
                continue;
            q.saved = line.mid(q.key.size()).split("; ", Qt::SkipEmptyParts);
            q.selected = q.saved;
            break;
        }
    }
}

void TasteGuide::setRoomArtists(QStringList artists) {
    for (const auto &name : artists)
        appendUnique(roomArtists, name.simplified());
}

QStringList TasteGuide::artistSuggestions() const {
    QStringList result = roomArtists;
    QList<QStringList> examples;
    for (const auto &sound : sounds) {
        if (questions[Sounds].selected.isEmpty() ||
            questions[Sounds].selected.contains(sound.name, Qt::CaseInsensitive))
            examples.append(QString::fromUtf8(sound.artists).split('|'));
    }
    // Interleave styles so the first pick doesn't crowd out the others.
    for (int i = 0; i < 4 && result.size() < 16; ++i) {
        for (const auto &group : examples) {
            appendUnique(result, group.value(i));
            if (result.size() >= 16)
                break;
        }
    }
    return result;
}

QVariantMap TasteGuide::page() const {
    QVariantMap page{{"index", index}, {"total", questions.size()}, {"review", reviewing()}};
    if (reviewing()) {
        const auto text = preview();
        page.insert("title", tr("Your listening profile"));
        page.insert("preview", text);
        page.insert("modified", text != original);
        page.insert("starter", starter());
        return page;
    }
    const auto &q = questions.at(index);
    auto options = index == Artists ? artistSuggestions() : q.options;
    for (const auto &name : q.saved + q.selected)
        if (!options.contains(name, Qt::CaseInsensitive))
            options.append(name);
    QString hint = tr("Pick as many as you like, or skip.");
    if (index == Artists && !roomArtists.isEmpty())
        hint = tr("This room’s artists come first. Only your picks count.");
    if (index == Discovery) {
        const auto anchor = questions[Artists].selected.value(0);
        hint = anchor.isEmpty() ? tr("Choose one default. You can always ask for a change.")
                                : tr("Imagine a set starting with %1. What comes next?").arg(anchor);
    }
    if (index == Avoid)
        hint = tr("The DJ will avoid these unless you ask for them.");
    page.insert("title", q.title);
    page.insert("hint", hint);
    page.insert("choices", options);
    page.insert("selected", q.selected);
    page.insert("answered", !q.selected.isEmpty() || q.selected != q.saved);
    page.insert("placeholder", q.placeholder);
    return page;
}

bool TasteGuide::answer(const QString &action, QString choice) {
    if (action == "back" && index > 0) {
        index = reviewing() ? reviewFrom : index - 1;
        return true;
    }
    if (reviewing())
        return false;
    auto &q = questions[index];
    if (action == "next" || action == "review") {
        if (!choice.trimmed().isEmpty() && !answer("add", choice))
            return false;
        reviewFrom = index;
        index = action == "review" ? questions.size() : index + 1;
        return true;
    }
    if (action == "add" && !q.placeholder.isEmpty()) {
        choice = choice.simplified();
        if (choice.isEmpty() || choice.contains("; "))
            return false;
        const auto options = page().value("choices").toStringList();
        const auto match = std::find_if(options.begin(), options.end(), [&](const auto &name) {
            return name.compare(choice, Qt::CaseInsensitive) == 0;
        });
        appendUnique(q.selected, match == options.end() ? choice : *match);
        return true;
    }
    if (action != "pick" || !page().value("choices").toStringList().contains(choice))
        return false;
    if (!q.selected.removeOne(choice)) {
        if (index == Discovery)
            q.selected.clear();
        q.selected.append(choice);
    }
    return true;
}

QString TasteGuide::preview() const {
    QStringList lines;
    if (!original.isEmpty())
        lines = original.split('\n');
    for (const auto &q : questions) {
        if (q.selected == q.saved)
            continue;
        const auto it = std::find_if(lines.begin(), lines.end(),
                                     [&](const QString &line) { return line.startsWith(q.key); });
        if (q.selected.isEmpty()) {
            if (it != lines.end())
                lines.erase(it);
        } else if (it == lines.end())
            lines.append(q.key + q.selected.join("; "));
        else
            *it = q.key + q.selected.join("; ");
    }
    return lines.join('\n');
}

QString TasteGuide::starter() const {
    const auto &artists = questions[Artists].selected;
    const auto &styles = questions[Sounds].selected;
    if (artists.isEmpty() && styles.isEmpty())
        return questions[Discovery].selected.isEmpty() && questions[Avoid].selected.isEmpty()
                   ? QString()
                   : tr("Start an ongoing set based on my listening profile.");
    const auto seeds = (artists.isEmpty() ? styles : artists).mid(0, 2);
    const auto anchor = seeds.size() == 1 ? seeds.first() : tr("%1 and %2").arg(seeds[0], seeds[1]);
    return tr("Start an ongoing set inspired by %1. Follow my listening profile.").arg(anchor);
}
