package com.openhorizonlabs.hiphi.dj

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RecordModelTest {
    private fun times(source: String) = RecordModel.parseLyrics(source).map { it.time }

    @Test fun repeatedTimeTagsExpandAndSort() {
        val lines = RecordModel.parseLyrics("[01:00.5][00:10]Chorus\n[00:05]Verse")
        assertEquals(listOf("Verse", "Chorus", "Chorus"), lines.map { it.text })
        assertEquals(listOf(5.0, 10.0, 60.5), lines.map { it.time })
    }

    @Test fun offsetAppliesToEveryLineEvenWhenDeclaredLast() {
        assertEquals(listOf(9.5, 19.5), times("[00:10]a\n[00:20]b\n[offset:500]"))
        assertEquals(listOf(10.5), times("[offset:-500]\n[00:10]a"))
    }

    @Test fun metadataAndMalformedTagsMakeNoLines() {
        assertTrue(RecordModel.parseLyrics("[ti:Song]\n[ar:Band]\n[00:61]late\n[-1:10]neg\n[00:xx]bad\n[00:10 broken").isEmpty())
        assertTrue(RecordModel.parseLyrics("").isEmpty())
    }

    @Test fun crLfAndBlankRowsAreSeparators() {
        assertEquals(listOf("a", "b"), RecordModel.parseLyrics("[00:01]a\r\n\r\n[00:02]  b  \r\n").map { it.text })
    }

    @Test fun byteOrderMarkDoesNotDiscardFirstTimedLyric() {
        val lines = RecordModel.parseLyrics("\uFEFF[00:01]First\n[00:02]Second")
        assertEquals(listOf("First", "Second"), lines.map { it.text })
    }

    @Test fun emptyLyricKeepsItsTimeAsABreak() {
        val lines = RecordModel.parseLyrics("[00:01]\n[00:02]x")
        assertEquals(listOf("", "x"), lines.map { it.text })
    }

    @Test fun nonDecimalSecondsAreRejected() {
        assertTrue(RecordModel.parseLyrics("[00:NaN]x\n[00:1e1]y\n[00:12f]z").isEmpty())
    }

    @Test fun currentLineIsLastStartedLine() {
        val lines = RecordModel.parseLyrics("[00:05]a\n[00:10]b\n[00:15]c")
        assertNull(RecordModel.currentLine(lines, 4.9))
        assertEquals(0, RecordModel.currentLine(lines, 5.0))
        assertEquals(1, RecordModel.currentLine(lines, 14.99))
        assertEquals(2, RecordModel.currentLine(lines, 999.0))
        assertNull(RecordModel.currentLine(emptyList(), 1.0))
    }

    @Test fun positionAdvancesOnlyWhilePlayingAndStaysInTrack() {
        assertEquals(12.0, RecordModel.position(10.0, true, 2000, 200.0)!!, 0.001)
        assertEquals(10.0, RecordModel.position(10.0, false, 9000, 200.0)!!, 0.001)
        assertEquals(10.0, RecordModel.position(10.0, true, -500, null)!!, 0.001)
        assertEquals(30.0, RecordModel.position(29.0, true, 60000, 30.0)!!, 0.001)
        assertEquals(0.0, RecordModel.position(-1.0, false, 0, 30.0)!!, 0.001)
        assertNull(RecordModel.position(null, true, 1000, 30.0))
    }

    @Test fun seekTargetIsWholeSecondsInsideTheTrack() {
        assertEquals(0, RecordModel.seekTarget(-1.5, 100.0))
        assertEquals(12, RecordModel.seekTarget(12.9, 100.0))
        assertEquals(100, RecordModel.seekTarget(500.0, 100.0))
        assertEquals(500, RecordModel.seekTarget(500.0, null))
    }

    private val track = JSONObject().put("title", "Blue").put("artist", "A").put("album", "R").put("artworkKey", "k").put("duration", 200.0)

    @Test fun detailsMustDescribeTheOpenedRecording() {
        val good = JSONObject().put("track", track)
        assertTrue(RecordModel.sameDetailsTrack(good, track))
        val differentLength = JSONObject().put("track", JSONObject(track.toString()).put("duration", 147.0))
        assertFalse(RecordModel.sameDetailsTrack(differentLength, track))
        assertTrue(RecordModel.sameDetailsTrack(good, JSONObject(track.toString()).put("duration", JSONObject.NULL)))
        assertFalse(RecordModel.sameDetailsTrack(JSONObject().put("track", JSONObject(track.toString()).put("artworkKey", "other")), track))
        assertFalse(RecordModel.sameDetailsTrack(JSONObject().put("track", JSONObject.NULL), track))
        assertFalse(RecordModel.sameDetailsTrack(null, track))
    }

    @Test fun factsSkipMissingAndNullValuesAndNeverPrintNull() {
        val details = JSONObject()
            .put("year", 1959).put("label", JSONObject.NULL).put("genres", JSONArray().put("Jazz").put(JSONObject.NULL).put(" "))
            .put("track", JSONObject(track.toString()).put("sampleRate", 96000).put("bitDepth", 24).put("composer", JSONObject.NULL))
        val facts = RecordModel.facts(track, details)
        assertEquals("1959", facts.first { it.label == "Released" }.value)
        assertEquals("Jazz", facts.first { it.label == "Genre" }.value)
        assertEquals("96000 Hz", facts.first { it.label == "Sample rate" }.value)
        assertEquals("24 bit", facts.first { it.label == "Bit depth" }.value)
        assertTrue(facts.none { it.label == "Label" || it.label == "Composer" })
        assertTrue(facts.none { it.value == "null" })
    }

    @Test fun trackGenreIsUsedWhenRoonSendsNone() {
        val song = JSONObject(track.toString()).put("genre", "Soul")
        assertEquals("Soul", RecordModel.facts(song, null).first { it.label == "Genre" }.value)
        assertTrue(RecordModel.facts(track, JSONObject().put("year", 0)).none { it.label == "Released" })
    }

    @Test fun creditsAreDistinctAndNonBlank() {
        val details = JSONObject().put("credits", JSONArray().put(JSONObject().put("name", "Ann")).put(JSONObject().put("name", " ")).put(JSONObject().put("name", "Ann")).put(JSONObject().put("name", JSONObject.NULL)))
        assertEquals(listOf("Ann"), RecordModel.credits(details))
        assertEquals(emptyList<String>(), RecordModel.credits(null))
    }

    @Test fun lyricBodyPrefersTextThenStripsTimeTags() {
        fun lyrics(text: Any?, lrc: Any?) = JSONObject().put("lyrics", JSONObject().put("text", text ?: JSONObject.NULL).put("lrc", lrc ?: JSONObject.NULL))
        assertEquals("plain", RecordModel.lyricBody(lyrics("plain", "[00:01]x")))
        assertEquals("one\ntwo", RecordModel.lyricBody(lyrics(null, "[00:01]one\n[00:02]two")))
        assertNull(RecordModel.lyricBody(lyrics(null, "  ")))
        assertNull(RecordModel.lyricBody(lyrics("", "")))
        assertNull(RecordModel.lyricBody(JSONObject().put("lyrics", JSONObject.NULL)))
        assertEquals("no tags", RecordModel.lyricBody(lyrics(null, "no tags")))
    }

    @Test fun attributionJoinsPresentParts() {
        val lyrics = JSONObject().put("lyrics", JSONObject().put("author", "Ann").put("publisher", JSONObject.NULL))
        assertEquals("Ann", RecordModel.attribution(lyrics))
        assertEquals("", RecordModel.attribution(null))
    }

    @Test fun askContextAddsRoonFactsWithoutMutatingTheTrack() {
        val details = JSONObject().put("year", 1971).put("label", "Blue Note").put("genres", JSONArray().put("Jazz"))
            .put("credits", JSONArray().put(JSONObject().put("name", "Ann")))
        val context = RecordModel.askContext(track, details)
        assertEquals("Blue Note", context.getString("label"))
        assertEquals(1971, context.getInt("year"))
        assertEquals("Ann", context.getJSONArray("credits").getString(0))
        assertFalse(track.has("label"))
        assertEquals("Blue", RecordModel.askContext(track, null).getString("title"))
    }
}
