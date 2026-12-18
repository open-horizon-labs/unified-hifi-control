package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LibraryLogicTest {
    private fun labels(favorite: Boolean?, later: String?) = markChoices(favorite, later).map { Triple(it.label, it.shelf, it.action) }

    @Test
    fun playedAlbumsCanBeMarkedUnplayedOrRemovedButNeverMarkedPlayedAgain() {
        assertEquals(
            listOf(
                Triple("Add to Favorites", Shelf.Favorites, "add"),
                Triple("Mark unplayed", Shelf.ListenLater, "add"),
                Triple("Remove from Listen Later", Shelf.ListenLater, "remove"),
            ),
            labels(false, "played"),
        )
        assertEquals(
            listOf(Triple("Mark played", Shelf.ListenLater, "played"), Triple("Remove from Listen Later", Shelf.ListenLater, "remove")),
            labels(null, "pending"),
        )
    }

    @Test
    fun unknownOrTrackStatesOfferNoGuessedChanges() {
        // Tracks have no Listen Later state; an unread favorite state offers nothing.
        assertEquals(listOf(Triple("Remove from Favorites", Shelf.Favorites, "remove")), labels(true, null))
        assertTrue(markChoices(null, null).isEmpty())
        assertTrue(markChoices(null, "unexpected").isEmpty())
    }

    @Test
    fun noticesFollowTheStateRoonReadBack() {
        assertEquals("Marked unplayed.", markNotice(Shelf.ListenLater, "played", JSONObject("""{"later":"pending"}""")))
        assertEquals("Saved to Listen Later.", markNotice(Shelf.ListenLater, "removed", JSONObject("""{"later":"pending"}""")))
        assertEquals("Removed from Listen Later.", markNotice(Shelf.ListenLater, "pending", JSONObject("""{"later":"removed"}""")))
        assertEquals("Removed from Favorites.", markNotice(Shelf.Favorites, null, JSONObject("""{"favorite":false,"banned":null}""")))
    }

    @Test
    fun aNullNextOffsetEndsPagingInsteadOfReadingZero() {
        assertNull(nextOffset(JSONObject("""{"items":[],"next":null}""")))
        assertNull(nextOffset(JSONObject("""{"items":[]}""")))
        assertEquals(200L, nextOffset(JSONObject("""{"items":[],"next":200}""")))
    }

    @Test
    fun itemLinesSkipMissingAndNullFields() {
        assertEquals("Album · Qobuz", itemLine(JSONObject("""{"kind":"album","album":null,"version":"Qobuz"}""")))
        assertEquals("Track · Blue", itemLine(JSONObject("""{"kind":"track","album":"Blue","version":null}""")))
    }

    @Test
    fun trackSearchesKeepEachGroupInRoonOrder() {
        val rows = listOf("album" to "A1", "track" to "T1", "album" to "A2", "track" to "T2")
            .map { (kind, title) -> JSONObject().put("kind", kind).put("title", title) }
        assertEquals(listOf("T1", "T2", "A1", "A2"), tracksFirst(rows).map { it.str("title") })
    }

    @Test
    fun previewMovesStayInBounds() {
        val list = listOf("a", "b", "c")
        assertEquals(listOf("b", "a", "c"), list.moved(0, 1))
        assertEquals(listOf("c", "a", "b"), list.moved(2, 0))
        assertEquals(list, list.moved(2, 3))
        assertEquals(list, list.moved(-1, 0))
    }

    @Test
    fun readOnlyAndReadyBrowseWhileEveryOtherStatusExplainsWhy() {
        assertNull(libraryReason("ready", "HiPhi DJ (Android)"))
        assertNull(libraryReason("readOnly", "HiPhi DJ (Android)"))
        assertTrue(libraryReason("pairing", "HiPhi DJ (Android)")!!.contains("HiPhi DJ (Android)"))
        assertTrue(libraryReason("", "x") != null)
    }
}
