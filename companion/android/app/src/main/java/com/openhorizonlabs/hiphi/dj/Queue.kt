package com.openhorizonlabs.hiphi.dj

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException


/** Upcoming tracks the room shares, read a page at a time from Rust. */
@Composable
fun Queue(dj: DJSession) {
    val room = dj.room
    val roomId = dj.roomId
    val recording = room?.optJSONObject("current")?.let(::trackKey)
    val readable = room?.optBoolean("canReadQueue", false) == true
    val epoch = dj.epoch
    val running = dj.running
    val canRead = running && roomId.isNotEmpty() && readable
    var view by remember(roomId, epoch, recording, canRead) { mutableStateOf(QueueView()) }
    var requested by remember(roomId, epoch, recording, canRead) { mutableStateOf(if (canRead) 0L else null) }
    var failedOffset by remember(roomId, epoch, recording, canRead) { mutableStateOf(0L) }

    fun currentQueue(): Boolean = dj.roomId == roomId && dj.epoch == epoch && dj.running &&
        dj.room?.optBoolean("canReadQueue") == true && dj.room?.optJSONObject("current")?.let(::trackKey) == recording

    LaunchedEffect(roomId, epoch, recording, canRead, requested) {
        val offset = requested ?: return@LaunchedEffect
        try {
            if (!canRead || !currentQueue()) return@LaunchedEffect
            val result = dj.call("queue", "room" to roomId, "offset" to offset)
            if (!currentQueue()) return@LaunchedEffect
            val chunk = QueueModel.parse(result, offset)
            if (chunk == null) {
                failedOffset = offset
                view = view.failed("The player didn’t return a queue.")
            } else view = view.received(offset, chunk)
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            if (currentQueue()) {
                failedOffset = offset
                view = view.failed("Couldn’t read the queue. Check your player and try again.")
            }
        } finally {
            requested = null
        }
    }

    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        when {
            !running -> item { Hint("Connect to your players to read the queue.") }
            room == null -> item { Hint("Choose an available room to see its queue.") }
            !readable -> item { Hint("This player doesn’t share its queue.") }
            else -> {
                item { Section("Queue · ${room.str("name", "Room")}") }
                itemsIndexed(view.rows) { index, row ->
                    QueueItem(index, row)
                    HorizontalDivider()
                }
                item {
                    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        val error = view.error
                        val next = view.next
                        if (view.partial) Hint("The player shared only part of the queue.")
                        when {
                            requested != null -> Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(12.dp),
                            ) {
                                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                                Text("Reading queue…")
                            }
                            error != null -> {
                                Text(error, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                TextButton(onClick = { if (requested == null) requested = failedOffset }) {
                                    Text("Try again")
                                }
                            }
                            next != null -> TextButton(onClick = { if (requested == null) requested = next }) {
                                Text("Load more")
                            }
                            view.loaded && view.rows.isEmpty() && !view.partial -> Hint("Nothing queued.")
                        }
                        if (view.loaded && requested == null && (error == null || failedOffset != 0L)) {
                            TextButton(onClick = { if (requested == null) requested = 0L }) { Text("Refresh") }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun QueueItem(index: Int, row: QueueRow) {
    val detail = listOfNotNull(row.artist, row.album).joinToString(" · ")
    val time = row.duration?.let { clock(it) }
    Row(
        Modifier.fillMaxWidth().heightIn(min = 56.dp).semantics(mergeDescendants = true) {},
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(
            "${index + 1}",
            Modifier.widthIn(min = 28.dp),
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Column(Modifier.weight(1f)) {
            Text(row.title, style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
            if (detail.isNotEmpty()) {
                Text(detail, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
        }
        if (time != null) Text(time, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}
