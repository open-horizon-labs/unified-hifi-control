package com.openhorizonlabs.hiphi.dj

/**
 * The listening profile is plain text. The shared DJ reads only these bullet labels
 * ("- Styles: a; b"); free-form notes stay untouched and only guide a model.
 */
enum class TasteQuestion(val key: String, val title: String, val placeholder: String, val single: Boolean = false) {
    Styles("Styles", "What sounds draw you in?", "Add another style"),
    Artists("Artists", "Who should shape your sets?", "Add another artist"),
    Discovery("Discovery", "How far should the DJ wander?", "", single = true),
    Avoid("Avoid unless requested", "What should the DJ leave out?", "Add an artist, track or dealbreaker");

    val prefix: String get() = "- $key: "
}

/** Examples invite a choice. They are neither recommendations nor claims about catalog availability. */
val tasteSounds: List<Pair<String, List<String>>> = listOf(
    "Jazz" to listOf("Miles Davis", "Nina Simone", "Bill Evans", "Nubya Garcia"),
    "Rock" to listOf("Radiohead", "Fleetwood Mac", "Jimi Hendrix", "The War on Drugs"),
    "Soul & R&B" to listOf("Stevie Wonder", "Sade", "D’Angelo", "Cleo Sol"),
    "Folk" to listOf("Joni Mitchell", "Nick Drake", "Adrianne Lenker", "Paul Simon"),
    "Classical" to listOf("J. S. Bach", "Claude Debussy", "Martha Argerich", "Yo-Yo Ma"),
    "Electronic" to listOf("Four Tet", "Kraftwerk", "Björk", "Burial"),
    "Pop" to listOf("Prince", "Kate Bush", "Beyoncé", "Charli xcx"),
    "Hip-hop" to listOf("A Tribe Called Quest", "Kendrick Lamar", "Missy Elliott", "Little Simz"),
    "Blues" to listOf("B.B. King", "Bonnie Raitt", "Muddy Waters", "Buddy Guy"),
    "Country" to listOf("Dolly Parton", "Willie Nelson", "Kacey Musgraves", "Jason Isbell"),
    "Latin" to listOf("Celia Cruz", "Bad Bunny", "Natalia Lafourcade", "Rubén Blades"),
    "Metal" to listOf("Black Sabbath", "Metallica", "Tool", "Gojira"),
    "Ambient" to listOf("Brian Eno", "Hiroshi Yoshimura", "Grouper", "Hania Rani"),
    "Reggae" to listOf("Bob Marley", "Toots and the Maytals", "Chronixx", "Koffee"),
    "Afrobeat" to listOf("Fela Kuti", "Tony Allen", "Antibalas", "Seun Kuti"),
    "Bossa nova" to listOf("João Gilberto", "Nara Leão", "Antônio Carlos Jobim", "Astrud Gilberto"),
)

val discoveryChoices = listOf(
    "Mostly familiar songs",
    "Deep cuts by artists I know",
    "Familiar favorites and new artists in equal measure",
    "Mostly new artists and unexpected connections",
)

val avoidChoices = listOf(
    "Live versions", "Explicit lyrics", "Remixes", "Covers", "Vocals", "Long intros", "Repeats from the past week",
)

private fun TasteQuestion.labels(line: String) = line.trimStart().startsWith(prefix)

/** Values saved under one of our labels. Like the engine, every labelled line counts, indented or not. */
fun tasteValues(profile: String, question: TasteQuestion): List<String> =
    profile.lineSequence().filter(question::labels)
        .flatMap { it.trimStart().removePrefix(question.prefix).split("; ") }
        .map(String::trim).filter(String::isNotEmpty).toList()

/** Write our label as one line where it first appeared, leaving every other line as written. */
fun withTaste(profile: String, question: TasteQuestion, values: List<String>): String {
    val lines = if (profile.isEmpty()) mutableListOf() else profile.split('\n').toMutableList()
    val at = lines.indexOfFirst(question::labels)
    lines.removeAll(question::labels)
    if (values.isNotEmpty()) {
        val line = question.prefix + values.joinToString("; ")
        if (at >= 0) lines.add(at, line) else lines += line
    }
    return lines.joinToString("\n")
}

private fun List<String>.containsName(name: String) = any { it.equals(name, ignoreCase = true) }

private val whitespace = Regex("\\s+")

/** Toggle one offered choice. A single-choice question keeps at most one answer. */
fun toggleTaste(profile: String, question: TasteQuestion, choice: String): String {
    val values = tasteValues(profile, question)
    val next = when {
        values.containsName(choice) -> values.filterNot { it.equals(choice, ignoreCase = true) }
        question.single -> listOf(choice)
        else -> values + choice
    }
    return withTaste(profile, question, next)
}

/**
 * Add a typed answer. "; " separates values, so it can't be part of one.
 * Returns null when there is nothing valid to add.
 */
fun addTaste(profile: String, question: TasteQuestion, typed: String, offered: List<String>): String? {
    val name = typed.trim().replace(whitespace, " ")
    if (name.isEmpty() || name.contains("; ") || question.single) return null
    val values = tasteValues(profile, question)
    if (values.containsName(name)) return profile
    val canonical = offered.firstOrNull { it.equals(name, ignoreCase = true) } ?: name
    return withTaste(profile, question, values + canonical)
}

/** Choices for one question: offered examples, then anything already saved that isn't offered. */
fun tasteChoices(profile: String, question: TasteQuestion, roomArtists: List<String>, track: Pair<String, String>?): List<String> {
    val offered = when (question) {
        TasteQuestion.Styles -> tasteSounds.map { it.first }
        TasteQuestion.Artists -> artistSuggestions(tasteValues(profile, TasteQuestion.Styles), roomArtists)
        TasteQuestion.Discovery -> discoveryChoices
        TasteQuestion.Avoid -> avoidChoices + listOfNotNull(
            track?.takeIf { it.first.isNotBlank() && it.second.isNotBlank() }
                ?.let { "${it.first} by ${it.second}".replace(whitespace, " ") }
                ?.takeUnless { it.contains("; ") },
        )
    }
    val saved = tasteValues(profile, question)
    if (saved.isEmpty()) return offered
    val seen = java.util.TreeSet(String.CASE_INSENSITIVE_ORDER).apply { addAll(offered) }
    return offered + saved.filter { seen.add(it) }
}

/** This room's artists first, then examples from the chosen styles, interleaved. */
fun artistSuggestions(styles: List<String>, roomArtists: List<String>): List<String> = buildList {
    val seen = java.util.TreeSet(String.CASE_INSENSITIVE_ORDER)
    fun append(name: String) {
        val clean = name.trim().replace(whitespace, " ")
        if (clean.isNotEmpty() && !clean.contains("; ") && seen.add(clean)) add(clean)
    }
    roomArtists.forEach(::append)
    val groups = tasteSounds.filter { styles.isEmpty() || styles.containsName(it.first) }.map { it.second }
    val count = groups.maxOfOrNull { it.size } ?: 0
    for (i in 0 until count) for (group in groups) group.getOrNull(i)?.let(::append)
}

/** The DJ reads the whole saved profile; a starter must not single out an arbitrary subset. */
fun tasteStarter(profile: String, withModel: Boolean): String {
    val structured = sequenceOf(TasteQuestion.Artists, TasteQuestion.Styles, TasteQuestion.Avoid)
        .any { tasteValues(profile, it).isNotEmpty() }
    return if ((withModel && profile.isNotBlank()) || structured)
        "Start an ongoing set based on my listening profile." else ""
}
