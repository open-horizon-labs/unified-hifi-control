package com.openhorizonlabs.hiphi.dj

import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class TrackFeedbackTest {
    private val track = obj("title" to "Blue", "artist" to "Joni Mitchell", "album" to "Blue", "duration" to 183.5, "artworkKey" to "cover")
    private fun room(id: String = "roon:den") = obj("id" to id, "state" to "playing", "current" to track)
    private fun status(saved: Boolean, listener: String = "p1") = obj("favorite" to saved, "profile" to listener, "banned" to false)

    @Test fun onlyAChangedRecordingOrDestinationNeedsANewCheck() {
        val target = TrackFeedback(room(), "ready", "p1")
        assertTrue(target.matches(room().put("state", "paused").put("seekPosition", 15), "ready", "p1"))
        assertFalse(target.matches(room().put("current", JSONObject(track.toString()).put("artworkKey", "other")), "ready", "p1"))
        assertFalse(target.matches(room(), "ready", "p2"))
        assertFalse(target.matches(room(), "readOnly", "p1"))
        assertFalse(target.matches(room("roon:office"), "ready", "p1"))
        assertTrue(TrackFeedback(room("lms:den"), "ready", "p1").matches(room("lms:den"), "disabled", "p2"))
    }

    @Test fun aSoleRoonProfileIsBoundBeforeSavingAndJournalFailureDoesNotUndoTheHeart() = runBlocking {
        val target = TrackFeedback(room(), "ready", "")
        target.check { status(false) }
        val notice = target.vote("like") { request ->
            when (request.str("op")) {
                "favoriteCurrent" -> {
                    assertTrue(sameJson(obj("op" to "favoriteCurrent", "action" to "add", "room" to "roon:den", "profile" to "p1", "track" to track), request))
                    status(true)
                }
                "feedback" -> {
                    assertEquals("like", request.str("feedback"))
                    throw EngineFailure("Disk full")
                }
                else -> error("Unexpected request")
            }
        }
        assertEquals("unlike", target.favorite?.action)
        assertTrue(notice.contains("Disk full"))
    }

    @Test fun aFailedOrMismatchedWriteNeverTurnsIntoALocalLike() = runBlocking {
        for (reply in listOf(status(false), status(true, "p2"), obj("profile" to "p1"), null)) {
            val target = TrackFeedback(room(), "ready", "p1")
            target.check { status(false) }
            val notice = target.vote("like") { request ->
                assertEquals("favoriteCurrent", request.str("op"))
                reply ?: throw EngineFailure("The track changed.")
            }
            assertEquals("retry", target.favorite?.action)
            assertEquals(target.favorite?.issue, notice)
        }
    }

    @Test fun multipleProfilesAndBansNeverOfferAnAdd() = runBlocking {
        val target = TrackFeedback(room(), "ready", "")
        target.check { throw EngineFailure("Choose a Roon profile in Library.") }
        assertEquals("profile", target.favorite?.action)
        target.check { status(false).put("banned", true) }
        assertEquals("retry", target.favorite?.action)
        assertTrue(target.favorite!!.issue.contains("banned", ignoreCase = true))
    }

    @Test fun lmsIsSharedAndOnlyExplicitRemovalClearsAnExistingLike() = runBlocking {
        for (vote in listOf("like", "skip", "dislike")) {
            val target = TrackFeedback(room("lms:den"), "disabled", "p1")
            target.check {
                assertFalse(it.has("profile"))
                status(true, "")
            }
            val writes = mutableListOf<String>()
            target.vote("unlike") { request ->
                assertFalse(request.has("profile"))
                when (request.str("op")) {
                    "favoriteCurrent" -> { writes.add(request.str("action")); status(false, "") }
                    "journal" -> JSONArray().put(JSONObject(track.toString()).put("roomID", "lms:den").put("feedback", vote))
                    "feedback" -> writes.add(request.str("feedback"))
                    else -> error("Unexpected request")
                }
            }
            assertEquals(if (vote == "like") listOf("remove", "clear") else listOf("remove"), writes)
            assertEquals("like", target.favorite?.action)
        }
    }

    @Test fun unsupportedPlayersAreLocalButALostConnectionIsNot() = runBlocking {
        val lms = TrackFeedback(room("lms:den"), "disabled", "p1")
        lms.check { throw EngineFailure("Check your connection.") }
        assertEquals("retry", lms.favorite?.action)
        lms.check { throw EngineFailure("LMS Favorites only supports local tracks.") }
        val local = listOf("disabled", "unavailable", "readOnly").map { TrackFeedback(room(), it, "p1") } +
            listOf(lms, TrackFeedback(room("musicassistant:den"), "ready", "p1"))
        for (target in local) {
            assertNull(target.favorite)
            val notice = target.vote("like") { assertEquals("feedback", it.str("op")) }
            assertTrue(notice.contains("DJ"))
        }
    }

    @Test fun privateFeedbackCannotRemoveAnExistingFavorite() = runBlocking {
        val target = TrackFeedback(room(), "ready", "p1")
        target.check { status(true) }
        for (vote in listOf("dislike", "skip", "clear")) {
            target.vote(vote) { assertEquals("feedback", it.str("op")) }
            assertEquals("unlike", target.favorite?.action)
        }
    }

    @Test fun aLoadingOrStaleHeartCannotWriteTheOppositeState() = runBlocking {
        val target = TrackFeedback(room(), "ready", "p1")
        for (state in listOf(null, true, false)) {
            if (state != null) target.check { status(state) }
            try {
                target.vote(if (state == false) "unlike" else "like") { fail("Stale tap reached the player") }
                fail("Accepted an action that did not match the displayed heart")
            } catch (_: StaleRoom) {
                assertEquals(state, target.favorite?.saved)
            }
        }
    }

    @Test fun changingRecordingsDropsALateStatusError() = runBlocking {
        val target = TrackFeedback(room(), "ready", "p1")
        try {
            target.check {
                target.retire()
                throw EngineFailure("Old profile failed.")
            }
            fail("Published a stale status")
        } catch (_: StaleRoom) {
            assertEquals("", target.favorite?.issue)
        }
    }

    @Test fun aRetiredWriteCannotPublishOrTouchTheJournal() = runBlocking {
        val target = TrackFeedback(room(), "ready", "p1")
        target.check { status(false) }
        try {
            target.vote("like") {
                assertEquals("favoriteCurrent", it.str("op"))
                target.retire()
                status(true)
            }
            fail("A reply arrived after the listener changed")
        } catch (_: StaleRoom) {
            assertNotEquals(true, target.favorite?.saved)
        }
    }
}
