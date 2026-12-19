package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject

/** Roon collections of one listener. `wire` is the shared engine's `shelf` value; Search uses `catalog`. */
enum class Shelf(val wire: String) { Favorites("favorites"), ListenLater("listenLater"), Played("played"), Catalog("catalog") }

/** Why the Roon library can't be browsed, or null when it can (read-only included). */
fun libraryReason(status: String, extension: String): String? = when (status) {
    "ready", "readOnly" -> null
    "disabled" -> "Turn on Roon library in Players for lyrics, Favorites and Listen Later."
    "pairing" -> "In Roon, open Settings → Extensions on this server and enable $extension."
    "connecting" -> "Connecting to the Roon library…"
    "unavailable" -> "Can’t reach the Roon library. Check your Wi-Fi and Roon Server, then refresh."
    else -> "Checking the Roon library…"
}

fun shelfEmpty(shelf: Shelf, search: String): String = when (shelf) {
    Shelf.Favorites -> "No favorite albums yet. Use Search to add one."
    Shelf.ListenLater -> "No albums waiting. Use Search to add one."
    Shelf.Played -> "No albums marked as played."
    Shelf.Catalog -> "No matches for “$search”. Try another title or artist."
}

/** "Album · Record · Qobuz": the kind, then the album and edition the engine reported. */
fun itemLine(item: JSONObject): String = listOf(
    item.str("kind").replaceFirstChar { it.uppercase() },
    item.str("album"),
    item.str("version"),
).filter { it.isNotBlank() }.joinToString(" · ")

/** Searching for the current track title lists matching tracks before albums, keeping each group's order. */
fun tracksFirst(items: List<JSONObject>): List<JSONObject> = items.sortedBy { if (it.str("kind") == "track") 0 else 1 }

/** Next provider offset of a collection page, or null on the last page. */
fun nextOffset(page: JSONObject): Long? = page.num("next")?.toLong()

/** One library change offered for an item, sent as `mark` with this shelf and action. */
data class MarkChoice(val label: String, val shelf: Shelf, val action: String)

/**
 * Changes available from the observed marks. Roon accepts Listen Later changes only for albums,
 * so `later` is null for tracks; an unknown state offers nothing rather than guessing.
 */
fun markChoices(favorite: Boolean?, later: String?): List<MarkChoice> = buildList {
    when (favorite) {
        true -> add(MarkChoice("Remove from Favorites", Shelf.Favorites, "remove"))
        false -> add(MarkChoice("Add to Favorites", Shelf.Favorites, "add"))
        null -> {}
    }
    when (later) {
        "removed" -> add(MarkChoice("Add to Listen Later", Shelf.ListenLater, "add"))
        "pending" -> {
            add(MarkChoice("Mark played", Shelf.ListenLater, "played"))
            add(MarkChoice("Remove from Listen Later", Shelf.ListenLater, "remove"))
        }
        "played" -> {
            add(MarkChoice("Mark unplayed", Shelf.ListenLater, "add"))
            add(MarkChoice("Remove from Listen Later", Shelf.ListenLater, "remove"))
        }
    }
}

fun laterLabel(later: String): String = when (later) {
    "pending" -> "Waiting in Listen Later"
    "played" -> "Played"
    else -> "Not in Listen Later"
}

/** What a confirmed change did, from the state before and the state Roon read back. */
fun markNotice(shelf: Shelf, before: String?, after: JSONObject): String = if (shelf == Shelf.Favorites) {
    if (after.optBoolean("favorite")) "Saved to Favorites." else "Removed from Favorites."
} else when (after.str("later")) {
    "played" -> "Marked played."
    "pending" -> if (before == "played") "Marked unplayed." else "Saved to Listen Later."
    else -> "Removed from Listen Later."
}

/** Move one preview row; out-of-range moves leave the list as it is. */
fun <T> List<T>.moved(from: Int, to: Int): List<T> {
    if (from !in indices || to !in indices || from == to) return this
    return toMutableList().apply { add(to, removeAt(from)) }
}
