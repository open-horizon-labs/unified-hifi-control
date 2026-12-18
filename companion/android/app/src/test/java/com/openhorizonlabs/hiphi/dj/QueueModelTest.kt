package com.openhorizonlabs.hiphi.dj

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class QueueModelTest {
    private fun page(vararg rows: JSONObject, next: Any? = null, partial: Boolean = false) =
        JSONObject().put("items", JSONArray(rows.toList())).put("next", next ?: JSONObject.NULL).put("partial", partial)

    private fun row(title: Any?, artist: Any? = null, duration: Any? = null) =
        JSONObject().put("title", title ?: JSONObject.NULL).put("artist", artist ?: JSONObject.NULL)
            .put("album", JSONObject.NULL).put("duration", duration ?: JSONObject.NULL)

    @Test fun nullFieldsNeverBecomeTheWordNull() {
        val chunk = QueueModel.parse(page(row(null), row("Song", "Band", 215.0)), 0)!!
        assertEquals("Untitled", chunk.rows[0].title)
        assertNull(chunk.rows[0].artist)
        assertNull(chunk.rows[0].album)
        assertEquals("Band", chunk.rows[1].artist)
        assertEquals(215.0, chunk.rows[1].duration!!, 0.0)
    }

    @Test fun missingQueueIsNotAnEmptyQueue() {
        assertNull(QueueModel.parse(null, 0))
        assertNull(QueueModel.parse("nope", 0))
        assertNull(QueueModel.parse(JSONObject(), 0))
        assertEquals(0, QueueModel.parse(JSONObject().put("items", JSONArray()), 0)!!.rows.size)
    }

    @Test fun nextCursorMustAdvance() {
        assertEquals(50L, QueueModel.parse(page(row("a"), next = 50), 0)!!.next)
        assertEquals(2_147_483_648L, QueueModel.parse(page(row("a"), next = 2_147_483_648L), 0)!!.next)
        assertTrue(QueueModel.parse(page(row("a"), next = 50.5), 50)!!.partial)
        val stuck = QueueModel.parse(page(row("a"), next = 50), 50)!!
        assertNull(stuck.next)
        assertTrue(stuck.partial)
        assertTrue(QueueModel.parse(page(row("a"), next = -3), 0)!!.partial)
        assertFalse(QueueModel.parse(page(row("a")), 0)!!.partial)
        assertTrue(QueueModel.parse(page(partial = true), 0)!!.partial)
    }

    @Test fun pagesAppendAndRefreshReplaces() {
        val first = QueueModel.parse(page(row("a"), row("b"), next = 2), 0)!!
        val second = QueueModel.parse(page(row("c")), 2)!!
        var view = QueueView().received(0, first)
        assertEquals(2L, view.next)
        view = view.received(2, second)
        assertEquals(listOf("a", "b", "c"), view.rows.map { it.title })
        assertNull(view.next)
        view = view.received(0, first)
        assertEquals(listOf("a", "b"), view.rows.map { it.title })
    }

    @Test fun failureKeepsWhatWasLoaded() {
        val view = QueueView().received(0, QueueModel.parse(page(row("a"), next = 1), 0)!!).failed("Offline")
        assertEquals("Offline", view.error)
        assertEquals(1, view.rows.size)
        assertEquals(1L, view.next)
        assertNull(view.received(1, QueueModel.parse(page(row("b")), 1)!!).error)
    }

    @Test fun partialPageNeverBecomesACompleteQueueByAppending() {
        val first = QueueModel.parse(page(row("Blue"), next = 1, partial = true), 0)!!
        val rest = QueueModel.parse(page(row("Red")), 1)!!
        val combined = QueueView().received(0, first).received(1, rest)
        assertTrue(combined.partial)
        assertFalse(combined.received(0, rest).partial)
    }
}
