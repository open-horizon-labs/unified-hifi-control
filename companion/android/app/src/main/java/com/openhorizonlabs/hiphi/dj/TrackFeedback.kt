package com.openhorizonlabs.hiphi.dj

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CancellationException
import org.json.JSONArray
import org.json.JSONObject

private const val CHOOSE_PROFILE = "Choose a Roon profile in Library."
private const val LMS_STREAM = "LMS Favorites only supports local tracks."

/** Null [saved] means unknown, never an invitation to add. A null Favorite means DJ only. */
internal class Favorite(val service: String, val profile: String, val saved: Boolean? = null, val issue: String = "") {
    val action = when {
        issue == CHOOSE_PROFILE -> "profile"
        issue.isNotEmpty() -> "retry"
        saved == true -> "unlike"
        saved == false -> "like"
        else -> null
    }
    val label = when (action) {
        "profile" -> "Choose a Roon profile"
        "retry" -> "Check $service again"
        "unlike" -> "Unlike in $service"
        "like" -> "Like in $service"
        else -> "Checking $service…"
    }
}

private fun service(room: String, library: String): String? = when {
    room.startsWith("roon:") && library == "ready" -> "Roon"
    room.startsWith("lms:") -> "LMS"
    else -> null
}

/** One pinned recording and destination, shared by the deck, controls and listening history. */
internal class TrackFeedback(room: JSONObject, library: String, private val listener: String) {
    private val id = room.str("id")
    val track: JSONObject = room.getJSONObject("current")
    private val provider = service(id, library)
    var favorite by mutableStateOf(provider?.let { Favorite(it, if (it == "Roon") listener else "") })
        private set
    @Volatile var active = true
        private set

    fun retire() { active = false }

    fun matches(room: JSONObject, library: String, listener: String): Boolean = active && id == room.str("id") &&
        track.sameRecording(room.optJSONObject("current")) && service(id, library) == provider &&
        (provider != "Roon" || this.listener == listener)

    // A reply or error can arrive after A → B → A. Comparing just the current title is insufficient.
    private suspend fun send(request: JSONObject, call: suspend (JSONObject) -> Any?): Any? {
        if (!active) throw StaleRoom()
        try {
            return call(request)
        } finally {
            if (!active) throw StaleRoom()
        }
    }

    private suspend fun update(before: Favorite, desired: Boolean?, call: suspend (JSONObject) -> Any?) {
        val action = when (desired) { true -> "add"; false -> "remove"; null -> "status" }
        val request = obj("op" to "favoriteCurrent", "room" to id, "track" to track, "action" to action)
        if (provider == "Roon") request.put("profile", before.profile)
        val result = send(request, call) as? JSONObject
        val saved = result?.opt("favorite") as? Boolean
        val profile = result?.str("profile").orEmpty()
        if (result?.opt("banned") == true) throw EngineFailure("This track is banned in Roon. Unban it in Roon first.")
        if (saved == null || (desired != null && saved != desired) ||
            (provider == "Roon" && (profile.isBlank() || (before.profile.isNotBlank() && before.profile != profile)))
        ) throw EngineFailure("${before.service} didn’t confirm this favorite.")
        favorite = Favorite(before.service, profile, saved)
    }

    suspend fun check(call: suspend (JSONObject) -> Any?) {
        val service = provider ?: return
        val profile = if (service == "Roon") listener else ""
        val loading = Favorite(service, profile)
        favorite = loading
        try {
            update(loading, null, call)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            favorite = if (service == "LMS" && e.message == LMS_STREAM) null
            else Favorite(service, profile, issue = e.message?.takeIf(String::isNotBlank) ?: "Couldn’t check $service Favorites.")
        }
    }

    suspend fun vote(value: String, call: suspend (JSONObject) -> Any?): String {
        val native = favorite?.takeIf { value == "like" || value == "unlike" }
        if (value == "unlike" && native == null) throw StaleRoom()
        if (native != null) {
            if (native.action != value) throw StaleRoom()
            try {
                update(native, value == "like", call)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val issue = e.message?.takeIf(String::isNotBlank) ?: "Couldn’t change ${native.service} Favorites."
                favorite = Favorite(native.service, native.profile, issue = issue)
                return issue
            }
        }
        val title = track.str("title")
        val message = when (value) {
            "like" -> "Liked “$title” in ${native?.service ?: "DJ"}."
            "unlike" -> "Removed “$title” from ${native?.service} Favorites."
            "dislike" -> "Disliked “$title” in DJ."
            "skip" -> "Marked “$title” as skipped in DJ."
            "clear" -> "Cleared DJ feedback for “$title”."
            else -> error("Unknown feedback.")
        }
        try {
            // Removing a provider favorite must not erase an independent skip or dislike.
            val vote = if (value == "unlike") {
                val rows = send(obj("op" to "journal", "room" to id, "query" to title), call) as? JSONArray
                    ?: throw EngineFailure("Couldn’t check DJ feedback.")
                if (recalledVote(rows.rows(), id, track) != "like") return message
                "clear"
            } else value
            send(obj("op" to "feedback", "room" to id, "feedback" to vote, "track" to track), call)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (native == null) throw e
            return "$message Couldn’t update DJ feedback. ${e.message.orEmpty()}".trim()
        }
        return message
    }
}
