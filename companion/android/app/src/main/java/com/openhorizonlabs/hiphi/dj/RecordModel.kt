package com.openhorizonlabs.hiphi.dj

import org.json.JSONArray
import org.json.JSONObject

/** One timed lyric. [time] is seconds from the start of the recording and can be negative after an offset tag. */
data class LyricLine(val time: Double, val text: String)

data class Fact(val label: String, val value: String)

/** Pure projections behind the Record surface. They never hold player state. */
object RecordModel {
    private val rowBreak = Regex("[\\n\\r\\u000B\\u000C\\u0085\\u2028\\u2029]+")
    private val decimal = Regex("^[+-]?(\\d+\\.?\\d*|\\.\\d+)$")

    /**
     * Parse LRC with the same rules as the iPhone: several time tags per row,
     * a global `[offset:ms]` applied to every line, metadata tags ignored.
     */
    fun parseLyrics(source: String): List<LyricLine> {
        var offset = 0.0
        val lines = ArrayList<LyricLine>()
        for (row in source.removePrefix("\uFEFF").splitToSequence(rowBreak)) {
            if (row.isEmpty()) continue
            var text = row
            val times = ArrayList<Double>()
            while (text.startsWith("[")) {
                val end = text.indexOf(']')
                if (end < 0) break
                val tag = text.substring(1, end).split(':').filter { it.isNotEmpty() }
                if (tag.size != 2 || !decimal.matches(tag[1])) break
                val number = tag[1].toDouble()
                if (!number.isFinite()) break
                if (tag[0] == "offset") {
                    offset = number / 1000.0
                } else {
                    val minutes = tag[0].takeIf { m -> m.all { it in '0'..'9' } }?.toIntOrNull()
                    if (minutes != null && number >= 0.0 && number < 60.0) times += minutes * 60.0 + number else break
                }
                text = text.substring(end + 1)
            }
            val lyric = text.trim()
            times.forEach { lines += LyricLine(it, lyric) }
        }
        lines.sortBy { it.time }
        return if (offset == 0.0) lines else lines.map { LyricLine(it.time - offset, it.text) }
    }

    /** Index of the line being sung at [seconds], or null before the first line. */
    fun currentLine(lines: List<LyricLine>, seconds: Double): Int? {
        var low = 0
        var high = lines.size - 1
        var found: Int? = null
        while (low <= high) {
            val mid = (low + high) ushr 1
            if (lines[mid].time <= seconds) {
                found = mid
                low = mid + 1
            } else high = mid - 1
        }
        return found
    }

    /** Seconds into the track: the last Rust sample plus local time since it only while playing. */
    fun position(seek: Double?, playing: Boolean, elapsedMillis: Long, duration: Double?): Double? {
        val base = seek ?: return null
        return playbackPosition(base, playing, elapsedMillis / 1000.0, duration?.takeIf { it > 0 } ?: Double.POSITIVE_INFINITY)
    }

    /** Whole seconds within the recording, without rounding past a fractional end time. */
    fun seekTarget(seconds: Double, duration: Double?): Int {
        val limit = duration?.takeIf { it > 0 } ?: Double.POSITIVE_INFINITY
        return seconds.coerceIn(0.0, limit).toInt()
    }

    /** The details reader must describe the very recording the user opened. */
    fun sameDetailsTrack(details: JSONObject?, track: JSONObject): Boolean {
        val found = details?.optJSONObject("track") ?: return false
        return found.str("title") == track.str("title") && found.str("artist") == track.str("artist") &&
            found.str("album") == track.str("album") && found.str("artworkKey") == track.str("artworkKey") &&
            (track.num("duration") == null || track.num("duration") == found.num("duration"))
    }

    private fun strings(source: JSONObject?, key: String): List<String> {
        val array = source?.optJSONArray(key) ?: return emptyList()
        return (0 until array.length()).mapNotNull { array.optString(it, "").takeIf { s -> !array.isNull(it) && s.isNotBlank() } }
    }

    fun credits(details: JSONObject?): List<String> =
        (details?.rows("credits") ?: emptyList()).map { it.str("name").trim() }.filter { it.isNotEmpty() }.distinct()

    fun attribution(details: JSONObject?): String {
        val lyrics = details?.optJSONObject("lyrics")
        return listOf("author", "publisher").mapNotNull { lyrics?.str(it)?.trim()?.takeIf { s -> s.isNotEmpty() } }.joinToString(" · ")
    }

    /** Plain lyric text; a synced source is shown without its time tags. */
    fun lyricBody(details: JSONObject?, timed: List<LyricLine>? = null): String? {
        val lyrics = details?.optJSONObject("lyrics") ?: return null
        lyrics.str("text").takeIf { it.isNotBlank() }?.let { return it }
        val lrc = lyrics.str("lrc").takeIf { it.isNotBlank() } ?: return null
        val parsed = timed ?: parseLyrics(lrc)
        return if (parsed.isEmpty()) lrc else parsed.joinToString("\n") { it.text }
    }

    private fun whole(value: Double?): String? = value?.takeIf { it.isFinite() }?.let { Math.round(it).toString() }

    fun facts(track: JSONObject, details: JSONObject?): List<Fact> {
        val song = details?.optJSONObject("track") ?: track
        val out = ArrayList<Fact>()
        details?.num("year")?.takeIf { it > 0 }?.let { whole(it) }?.let { out += Fact("Released", it) }
        details?.str("label")?.takeIf { it.isNotBlank() }?.let { out += Fact("Label", it) }
        val genres = strings(details, "genres")
        if (genres.isNotEmpty()) out += Fact("Genre", genres.joinToString(", "))
        else song.str("genre").takeIf { it.isNotBlank() }?.let { out += Fact("Genre", it) }
        song.str("composer").takeIf { it.isNotBlank() }?.let { out += Fact("Composer", it) }
        whole(song.num("discNumber"))?.let { out += Fact("Disc", it) }
        whole(song.num("trackNumber"))?.let { out += Fact("Track", it) }
        song.num("duration")?.takeIf { it.isFinite() && it > 0 }?.let { out += Fact("Duration", clock(it)) }
        song.str("format").takeIf { it.isNotBlank() }?.let { out += Fact("Format", it) }
        whole(song.num("sampleRate"))?.let { out += Fact("Sample rate", "$it Hz") }
        whole(song.num("bitDepth"))?.let { out += Fact("Bit depth", "$it bit") }
        whole(song.num("bitrate"))?.let { out += Fact("Bit rate", "$it kbps") }
        return out
    }

    /** The recording plus what Roon added, for a model that answers questions about it. */
    fun askContext(track: JSONObject, details: JSONObject?): JSONObject {
        if (details == null) return track
        val context = JSONObject(track.toString())
        context.put("credits", JSONArray(credits(details)))
        context.put("genres", JSONArray(strings(details, "genres")))
        details.str("label").takeIf { it.isNotBlank() }?.let { context.put("label", it) }
        details.num("year")?.takeIf { it > 0 }?.let { context.put("year", it.toLong()) }
        return context
    }
}
