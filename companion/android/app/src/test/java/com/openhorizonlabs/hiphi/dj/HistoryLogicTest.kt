package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HistoryLogicTest {
    @Test
    fun journalFieldsUseEngineNamesAndOmitBlanks() {
        val fields = HistoryFilter(room = "roon:den", weekday = 3, until = " 02:00 ", artist = "  ", genre = "Jazz", feedback = "like")
            .fields().toMap()
        assertEquals(mapOf("room" to "roon:den", "weekday" to 3, "to" to "02:00", "genre" to "Jazz"), fields)
        assertTrue(HistoryFilter().fields().isEmpty())
    }

    @Test
    fun midnightIsOnlyAnEndAndImpossibleDatesAreRejected() {
        assertEquals("", HistoryFilter(until = "24:00").untilProblem)
        assertTrue(HistoryFilter(from = "24:00").fromProblem.isNotEmpty())
        assertTrue(HistoryFilter(from = "7:30").fromProblem.isNotEmpty())
        assertFalse(HistoryFilter(date = "2026-02-30").valid)
        assertTrue(HistoryFilter(date = "2024-02-29").valid)
        assertTrue(HistoryFilter(from = "22:00", until = "02:00").overnight)
        assertFalse(HistoryFilter(from = "08:00", until = "17:00").overnight)
    }

    @Test
    fun feedbackFilterDistinguishesAnyVoteFromPlays() {
        val play = JSONObject("""{"title":"A","feedback":null}""")
        val skip = JSONObject("""{"title":"B","feedback":"skip"}""")
        assertEquals(listOf(skip), listOf(play, skip).filter(HistoryFilter(feedback = "any")::shows))
        assertEquals(listOf(play, skip), listOf(play, skip).filter(HistoryFilter()::shows))
        assertTrue(listOf(play, skip).none(HistoryFilter(feedback = "like")::shows))
        assertEquals(VoteCounts(0, 0, 1), voteCounts(listOf(play, skip)))
    }

    @Test
    fun recalledVoteIsTheNewestForThisSongInThisRoomOnly() {
        val rows = listOf(
            JSONObject("""{"roomID":"roon:den","title":"Blue","artist":"Joni Mitchell","feedback":null,"observedSeconds":30}"""),
            JSONObject("""{"roomID":"roon:office","title":"Blue","artist":"Joni Mitchell","feedback":"dislike"}"""),
            JSONObject("""{"roomID":"roon:den","title":"blue","artist":"joni mitchell","feedback":"like"}"""),
            JSONObject("""{"roomID":"roon:den","title":"Blue","artist":"Joni Mitchell","feedback":"skip"}"""),
            JSONObject("""{"roomID":"roon:den","title":"Blue","artist":"Other Singer","feedback":"dislike"}"""),
        )
        val track = JSONObject("""{"title":"Blue","artist":"Joni Mitchell"}""")
        assertEquals("like", recalledVote(rows, "roon:den", track))
        assertEquals("dislike", recalledVote(rows, "roon:office", track))
        assertEquals("", recalledVote(rows.take(1), "roon:den", track))
        assertEquals("", recalledVote(rows, "roon:den", JSONObject("""{"title":null}""")))
    }

    @Test
    fun recallsTheRightEditionAndDoesNotGuessWhenAlbumMetadataDisappears() {
        val rows = listOf(
            JSONObject("""{"roomID":"roon:den","title":"Le ciel","artist":"Beyoncé","album":"Live","feedback":"skip"}"""),
            JSONObject("""{"roomID":"roon:den","title":"Le ciel","artist":"Beyoncé","album":"Studio","feedback":"like"}"""),
        )
        val studio = JSONObject("""{"title":"LE CIEL","artist":"Beyonce","album":"Studio"}""")
        val unknown = JSONObject("""{"title":"Le ciel","artist":"Beyoncé","album":null}""")
        assertEquals("like", recalledVote(rows, "roon:den", studio))
        assertEquals("", recalledVote(rows, "roon:den", unknown))
        assertEquals("skip", recalledVote(rows.take(1), "roon:den", unknown))
    }

    @Test
    fun spansRoundAndNeverGoNegative() {
        assertEquals("0 s", span(null))
        assertEquals("0 s", span(-4.0))
        assertEquals("59 s", span(59.4))
        assertEquals("1:00", span(59.6))
        assertEquals("61:05", span(3665.0))
    }
}
