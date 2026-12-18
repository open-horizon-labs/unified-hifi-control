package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject

data class QueueRow(val title: String, val artist: String?, val album: String?, val duration: Double?)

/** One page from Rust. [next] is the offset of the following page, [partial] means the player gave only part of its queue. */
data class QueueChunk(val rows: List<QueueRow>, val next: Long?, val partial: Boolean)

/** Immutable presentation of a paged read; each transition returns a new value. */
data class QueueView(
    val rows: List<QueueRow> = emptyList(),
    val next: Long? = null,
    val partial: Boolean = false,
    val error: String? = null,
    val loaded: Boolean = false,
) {
    fun received(offset: Long, chunk: QueueChunk): QueueView = copy(
        rows = if (offset == 0L) chunk.rows else rows + chunk.rows,
        next = chunk.next,
        partial = (offset != 0L && partial) || chunk.partial,
        error = null,
        loaded = true,
    )

    fun failed(message: String): QueueView = copy(error = message)
}

object QueueModel {
    /** Null when Rust returned no queue at all. */
    fun parse(raw: Any?, offset: Long): QueueChunk? {
        val page = raw as? JSONObject ?: return null
        val items = page.optJSONArray("items") ?: return null
        val rows = items.rows().map { row ->
            QueueRow(
                title = row.str("title").trim().ifEmpty { "Untitled" },
                artist = row.str("artist").trim().ifEmpty { null },
                album = row.str("album").trim().ifEmpty { null },
                duration = row.num("duration")?.takeIf { it.isFinite() && it > 0 },
            )
        }
        // Rust accepts a u32 offset. An invalid or non-advancing cursor is not a complete queue.
        val next = page.num("next")?.let { number ->
            number.toLong().takeIf { it > offset && it <= UInt.MAX_VALUE.toLong() && it.toDouble() == number }
        }
        val partial = page.optBoolean("partial", false) || (!page.isNull("next") && next == null)
        return QueueChunk(rows, next, partial)
    }
}
