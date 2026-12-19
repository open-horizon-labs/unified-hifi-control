package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject
import java.time.DateTimeException
import java.time.LocalDate

/** The listening filters the shared journal understands, as typed in History. Feedback is applied locally. */
data class HistoryFilter(
    val room: String = "",
    val date: String = "",
    val weekday: Int = 0,
    val from: String = "",
    val until: String = "",
    val artist: String = "",
    val album: String = "",
    val genre: String = "",
    val query: String = "",
    val feedback: String = "",
) {
    val dateProblem: String get() =
        if (date.isNotBlank() && !validDay(date.trim())) "Enter a date as YYYY-MM-DD, for example ${LocalDate.now()}." else ""
    val fromProblem: String get() = clockProblem(from, end = false)
    val untilProblem: String get() = clockProblem(until, end = true)
    val valid: Boolean get() = dateProblem.isEmpty() && fromProblem.isEmpty() && untilProblem.isEmpty()
    /** A start after the end covers the night, for example 22:00 until 02:00. */
    val overnight: Boolean get() = valid && from.isNotBlank() && until.isNotBlank() && from.trim() > until.trim()
    val active: Boolean get() = this != HistoryFilter()

    /** Fields for the `journal` op. Blank filters are omitted rather than sent empty. */
    fun fields(): Array<Pair<String, Any?>> = buildList<Pair<String, Any?>> {
        fun text(name: String, value: String) { if (value.isNotBlank()) add(name to value.trim()) }
        text("room", room)
        text("date", date)
        if (weekday in 1..7) add("weekday" to weekday)
        text("from", from)
        text("to", until)
        text("artist", artist)
        text("album", album)
        text("genre", genre)
        text("query", query)
    }.toTypedArray()

    fun shows(row: JSONObject): Boolean {
        val vote = row.str("feedback")
        return when (feedback) {
            "" -> true
            "any" -> vote.isNotEmpty()
            else -> vote == feedback
        }
    }
}

private val day = Regex("""^(\d{4})-(\d{2})-(\d{2})$""")
private val clockPattern = Regex("""^(?:[01]\d|2[0-3]):[0-5]\d$""")

fun validDay(text: String): Boolean {
    val match = day.matchEntire(text) ?: return false
    val (year, month, date) = match.destructured
    return try { LocalDate.of(year.toInt(), month.toInt(), date.toInt()); true } catch (_: DateTimeException) { false }
}

/** 24:00 is only meaningful as the end of a range, as the engine requires. */
fun clockProblem(text: String, end: Boolean): String {
    val time = text.trim()
    if (time.isEmpty() || clockPattern.matches(time) || (end && time == "24:00")) return ""
    return if (time == "24:00") "Use 24:00 only as the end of a time range." else "Enter a time as HH:MM, for example 22:30."
}

data class VoteCounts(val like: Int, val dislike: Int, val skip: Int)

fun voteCounts(rows: List<JSONObject>): VoteCounts {
    var like = 0; var dislike = 0; var skip = 0
    for (row in rows) when (row.str("feedback")) {
        "like" -> like++
        "dislike" -> dislike++
        "skip" -> skip++
    }
    return VoteCounts(like, dislike, skip)
}

fun voteLabel(vote: String): String = when (vote) {
    "like" -> "Liked"
    "dislike" -> "Disliked"
    "skip" -> "Skipped"
    else -> ""
}

/** "45 s" under a minute, otherwise minutes and seconds. */
fun span(seconds: Double?): String {
    val s = Math.round(seconds ?: 0.0).coerceAtLeast(0)
    return if (s >= 60) "%d:%02d".format(s / 60, s % 60) else "$s s"
}

/**
 * The vote this device holds for the current recording in this room. The journal lists events
 * newest first and clearing removes the votes themselves, so the first vote for the recording is current.
 */
fun recalledVote(rows: List<JSONObject>, room: String, track: JSONObject): String {
    fun identity(value: String) = DirectorRules.key(value).ifEmpty { value.trim().lowercase() }
    val title = identity(track.str("title"))
    if (title.isEmpty()) return ""
    val artist = identity(track.str("artist"))
    val album = identity(track.str("album"))
    var exact = ""
    var partial = ""
    var ambiguous = false
    for (row in rows) {
        val vote = row.str("feedback")
        if (vote.isEmpty() || row.str("roomID") != room || identity(row.str("title")) != title) continue
        val by = identity(row.str("artist"))
        val on = identity(row.str("album"))
        if (artist == by && album == on) {
            if (exact.isEmpty()) exact = vote
        } else if ((artist.isEmpty() || by.isEmpty() || artist == by) && (album.isEmpty() || on.isEmpty() || album == on)) {
            if (partial.isEmpty()) partial = vote else ambiguous = true
        }
    }
    // Missing metadata can match a single compatible vote, but never choose between known editions.
    return exact.ifEmpty { if (ambiguous) "" else partial }
}
