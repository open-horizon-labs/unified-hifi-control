package com.openhorizonlabs.hiphi.dj

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.viewModelScope
import com.openhorizonlabs.hiphi.dj.DirectorRules.Change
import com.openhorizonlabs.hiphi.dj.DirectorRules.Intent
import com.openhorizonlabs.hiphi.dj.DirectorRules.Recording
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import org.json.JSONObject

/**
 * Turns typed and spoken requests into shared Rust cues, track answers or a preview.
 *
 * Whichever model the listener chose only interprets words and suggests titles and artists.
 * Operations come from [DirectorRules], play targets from Rust search rows, and the set
 * itself (selection, queue proof, refills) from the Rust `cue` performance. Main thread only.
 */
class Director(private val dj: DJSession) {
    var draft by mutableStateOf("")
    var working by mutableStateOf(false)
        private set
    private var deckAnswer by mutableStateOf<TrackAnswer?>(null)
    private var recordAnswer by mutableStateOf<TrackAnswer?>(null)

    /** The Deck's question refers to the recording the listener was hearing. */
    val answer: String get() = answerFor(deckAnswer, dj.room?.optJSONObject("current"))

    fun trackQuestionAnswer(track: JSONObject): String = answerFor(recordAnswer, track)

    /** A request addressed to HQPlayer, for its panel to review. Nothing changes until approval there. */
    var hqpQuestion by mutableStateOf("")

    private var ticket = 0L
    private var job: Job? = null
    private var brief: DirectorRules.Brief? = null
    private var briefRoom = ""

    private class Turn(val ticket: Long, val epoch: Long, val room: String, val modelRevision: Long)
    private class TrackAnswer(val turn: Turn, val track: JSONObject, val text: String)
    private class Refusal(message: String) : Exception(message)

    private fun answerFor(answer: TrackAnswer?, track: JSONObject?): String =
        answer?.takeIf { inRoom(it.turn) && it.track.sameRecording(track) }?.text.orEmpty()

    /** End the conversational brief when the listener or set changes, not on every interruption. */
    fun reset() {
        cancel()
        brief = null
        briefRoom = ""
        deckAnswer = null
        recordAnswer = null
        hqpQuestion = ""
    }

    /** Snapshot on Main when sending a programme or observe cue; the saved profile is never edited. */
    fun effectiveCueProfile(): String = DirectorRules.effectiveCueProfile(dj.profile, brief.takeIf { briefRoom == dj.roomId })

    /** Synchronously invalidates the running turn. Nothing it computed can reach the room afterwards. */
    fun cancel() {
        ticket++
        job?.cancel()
        job = null
        working = false
    }

    fun submit(text: String, preview: Boolean = false, searchOnly: Boolean = false) {
        val request = text.trim()
        if (request.isEmpty()) return
        // Even a question, preview, or refused newer request supersedes an older pending write.
        cancel()
        if (!searchOnly && DirectorRules.addressesHqp(request)) return routeHqp(request)
        val room = dj.room ?: return dj.tell("Choose a room first.")
        if (searchOnly) {
            if (!room.optBoolean("canSearch")) return dj.tell("Choose a room that supports music search.")
            draft = ""
            start { turn -> search(turn, request) }
            return
        }
        val readOnly = DirectorRules.readOnlyIntent(request)
        if (!preview && readOnly == null) DirectorRules.transport(request)?.let { action ->
            // End and pause can interrupt an already dispatched cue through the session.
            if (dj.busy && action != "end" && action != "pause") return dj.tell("Wait for the current request to finish.")
            draft = ""
            return control(room, action)
        }
        if (readOnly == Intent.Question) {
            if (!dj.models.available) return dj.tell("Questions need a model. Choose one in Models.")
            val current = room.optJSONObject("current") ?: return dj.tell("Play a track first, then ask about it.")
            draft = ""
            deckAnswer = null
            start { turn -> deckAnswer = respond(turn, request, current) }
            return
        }
        if (dj.busy && !preview && readOnly != Intent.Preview) return dj.tell("Wait for the current request to finish.")
        if (!room.optBoolean("canSearch")) return dj.tell("Choose a room that supports music search.")
        if (!preview && readOnly == null) DirectorRules.shortcut(request)?.let { change ->
            draft = ""
            return programme(room, request, change)
        }
        draft = ""
        if (!dj.models.available) {
            // No AI without a model. A request is only a catalog search, never a guess at intent.
            start { turn -> search(turn, request) }
        } else {
            start { turn -> direct(turn, room, request, preview, readOnly) }
        }
    }

    /** The handle only cancels the question started here, not a newer Deck request. */
    fun ask(text: String, track: JSONObject): (() -> Unit)? {
        val question = text.trim()
        if (question.isEmpty()) return null
        cancel()
        recordAnswer = null
        when {
            !dj.models.available -> dj.tell("Questions need a model. Choose one in Models.")
            track.str("title").isBlank() -> dj.tell("Play a track first, then ask about it.")
            dj.room == null -> dj.tell("Choose a room first.")
            else -> {
                val turn = start { turn -> recordAnswer = respond(turn, question, track) }
                return {
                    if (turn.ticket == ticket) cancel()
                    if (recordAnswer?.turn === turn) recordAnswer = null
                }
            }
        }
        return null
    }

    private fun routeHqp(request: String) {
        val room = dj.room
        if (room == null || room.str("hqpTarget").isEmpty()) {
            dj.tell("Pair HQPlayer with this room in Players first.")
            return dj.open(Page.Players)
        }
        draft = ""
        hqpQuestion = request
        dj.open(Page.HQPlayer)
    }

    private fun control(room: JSONObject, action: String) {
        when {
            action == "end" -> dj.end()
            (action == "next" || action == "previous") && !room.optBoolean("canSkip") ->
                dj.tell("${room.str("name", "This room")} can’t skip tracks.")
            else -> dj.transport(action)
        }
    }

    /** A chip or its typed words. Rust chooses the music; the brief only keeps the conversation. */
    private fun programme(room: JSONObject, request: String, change: Change) {
        val current = room.optJSONObject("current")
        if (current == null && change != Change.Surprise) {
            return dj.tell(if (change == Change.Similar) "Play a track first, then ask for more like it."
                else "Nothing is playing in ${room.str("name", "this room")}.")
        }
        val fresh = DirectorRules.steer(request, brief.takeIf { briefRoom == dj.roomId }, current, change, "", "", emptyList())
        remember(fresh, dj.roomId)
        dj.log("DJ · ${change.wire}")
        // Rust anchors Similar to the current artist and inherits Reject's previous source.
        // Surprise can still discover inside an established, unanchored direction.
        dj.cue(cueAction(change), query = if (change == Change.Surprise) DirectorRules.seedQuery(fresh) else "",
            requiredArtist = fresh.artist)
    }

    private fun cueAction(change: Change) = when (change) {
        Change.Similar -> "similar"
        Change.Reject -> "reject"
        else -> "surprise"
    }

    private fun start(work: suspend (Turn) -> Unit): Turn {
        val turn = Turn(ticket, dj.epoch, dj.roomId, dj.models.revision)
        working = true
        val workJob = dj.viewModelScope.launch(start = CoroutineStart.LAZY) {
            try {
                work(turn)
            } catch (stop: CancellationException) {
                throw stop
            } catch (error: Exception) {
                // Provider and Rust messages are already user facing; nothing here is logged.
                if (live(turn)) dj.tell(error.message?.takeIf(String::isNotBlank) ?: "That request didn’t work. Try again.")
            } finally {
                if (turn.ticket == ticket) {
                    working = false
                    job = null
                }
            }
        }
        job = workJob
        workJob.start()
        return turn
    }

    private fun inRoom(turn: Turn) = turn.epoch == dj.epoch && turn.room == dj.roomId

    private fun live(turn: Turn) = turn.ticket == ticket && inRoom(turn) && turn.modelRevision == dj.models.revision

    /** Every suspension can outlive the room, the listener or the request. Stale work stops silently. */
    private fun check(turn: Turn) {
        if (!live(turn)) throw CancellationException("Superseded")
    }

    /** Release the turn before handing it to the session, so our own write never cancels it. */
    private fun finish(turn: Turn) {
        check(turn)
        working = false
        job = null
    }

    private fun refuse(message: String): Nothing = throw Refusal(message)

    private fun roomName(turn: Turn) = dj.room?.takeIf { it.str("id") == turn.room }?.str("name")?.takeIf(String::isNotBlank)
        ?: "this room"

    /** Shared Rust search, read-only. Rows keep their exact player references. */
    private suspend fun searchRows(turn: Turn, query: String, requiredArtist: String? = null): List<JSONObject> {
        check(turn)
        val reply = dj.call("cue", "room" to turn.room, "action" to "preview", "query" to query,
            "requiredArtist" to requiredArtist) as? JSONObject
        check(turn)
        if (reply == null || reply.optBoolean("interrupted")) throw CancellationException("Superseded")
        if (!reply.has("tracks")) refuse(reply.str("notice").ifBlank { "Search didn’t work in ${roomName(turn)}. Try again." })
        return reply.rows("tracks")
    }

    private suspend fun search(turn: Turn, request: String) {
        val tracks = searchRows(turn, request)
        if (tracks.isEmpty()) refuse("No matches in ${roomName(turn)}. Try another title or artist.")
        preview(turn, tracks)
    }

    private suspend fun respond(turn: Turn, question: String, track: JSONObject): TrackAnswer {
        // Evidence is optional context. Use it only if it is about the asked recording.
        val details = try {
            dj.call("details", "room" to turn.room) as? JSONObject
        } catch (stop: CancellationException) {
            throw stop
        } catch (unavailable: Exception) {
            null
        }
        check(turn)
        val evidence = details?.takeIf { DirectorRules.describes(it, track) }
        val facts = DirectorRules.facts(track, evidence)
        val reply = dj.models.generate(DirectorRules.questionPrompt(question, track, facts))
        check(turn)
        val text = DirectorRules.answer(reply) ?: refuse("The model didn’t answer. Try asking another way.")
        finish(turn)
        dj.log("DJ · Answered a track question with ${facts.size} ${if (facts.size == 1) "fact" else "facts"}")
        return TrackAnswer(turn, track, text)
    }

    private suspend fun direct(turn: Turn, room: JSONObject, request: String, previewOnly: Boolean, readOnly: Intent?) {
        val current = room.optJSONObject("current")
        val previous = brief.takeIf { briefRoom == turn.room }
        val guard = if (!previewOnly && readOnly == null) dj.lineupGuard(turn.room) else null
        check(turn)
        val reply = dj.models.generate(DirectorRules.interpretPrompt(request, previous, current, effectiveCueProfile()))
        check(turn)
        val plan = DirectorRules.interpret(reply) ?: refuse("I couldn’t understand that direction. Try rephrasing it.")
        // The listener's words bound the model: it may decline to play, never promote a read-only request.
        val intent = DirectorRules.resolveIntent(request, plan.intent, previewOnly, readOnly)
        if (intent == Intent.Question) {
            val track = current ?: refuse("Play a track first, then ask about it.")
            deckAnswer = null
            deckAnswer = respond(turn, request, track)
            return
        }
        val fresh = DirectorRules.steer(request, previous, current, plan.change, plan.direction, plan.energy,
            plan.avoid, plan.seeds, plan.songs)
        val profile = DirectorRules.effectiveCueProfile(dj.profile, fresh)
        val requestedCount = DirectorRules.trackCount(request, fresh.direction, plan.count)
        val named = if (requestedCount == null || requestedCount == 1) {
            DirectorRules.requestedRecording(request, plan.named)
        } else null
        val count = requestedCount ?: if (named != null) 1 else null
        if (count != null && count <= 0) refuse("Choose at least one track.")
        dj.log("DJ · ${intent.wire} · ${fresh.change.wire}${count?.let { " · $it" } ?: ""}")

        when {
            intent == Intent.Preview -> {
                val tracks = selections(turn, plan, fresh, named, count, current, profile)
                if (tracks.isEmpty()) refuse("No matches in ${roomName(turn)}. Try another title or artist.")
                preview(turn, tracks)
            }
            named != null || count != null || intent != Intent.Play -> {
                // A finite request, or placement behind what's queued. Nothing here leases refills.
                val tracks = selections(turn, plan, fresh, named, count ?: 1, current, profile)
                if (tracks.isEmpty()) {
                    refuse(named?.let { "I couldn’t find “${it.title}” by ${it.artist} in ${roomName(turn)}. Check the title or artist." }
                        ?: "I couldn’t find a match in ${roomName(turn)}. Try an artist or a song title.")
                }
                if (count != null && tracks.size < count) {
                    preview(turn, tracks)
                    dj.tell("Found ${tracks.size} of $count tracks. Review the matches in Search; I didn’t change the queue.")
                    return
                }
                val proof = requireNotNull(guard)
                commit(turn, room, fresh)
                dj.log("DJ · Chose ${tracks.size} ${if (tracks.size == 1) "track" else "tracks"}")
                dj.cue(intent.wire, tracks, guard = proof)
            }
            else -> {
                // Only these literal terms are searched on every refill; the cue profile carries
                // exclusions. A failed search must not widen an explicit new direction.
                val query = DirectorRules.seedQuery(fresh)
                if ((fresh.change == Change.Replace || fresh.change == Change.Adjust) && query.isEmpty() &&
                    (fresh.direction.isNotEmpty() || fresh.exclusions.isEmpty())
                ) refuse("Name a song, an artist or a mood.")
                val proof = requireNotNull(guard)
                commit(turn, room, fresh)
                dj.log("DJ · Set from ${if (query.isEmpty()) "the room" else "${query.count { it == ';' } + 1} search terms"}")
                dj.cue(cueAction(fresh.change), query = query, guard = proof, requiredArtist = fresh.artist)
            }
        }
    }

    private fun preview(turn: Turn, tracks: List<JSONObject>) {
        finish(turn)
        dj.showPreview(tracks)
        dj.open(Page.Search)
    }

    private fun commit(turn: Turn, expected: JSONObject, fresh: DirectorRules.Brief) {
        check(turn)
        if (dj.busy) refuse("Wait for the current request to finish.")
        val observed = dj.room
        val before = expected.optJSONObject("current")
        val now = observed?.optJSONObject("current")
        if (observed == null || observed.str("state") != expected.str("state") ||
            observed.str("outputID") != expected.str("outputID") ||
            !(before?.sameRecording(now) ?: (now == null))
        ) refuse("Playback changed. I left the queue alone.")
        finish(turn)
        remember(fresh, turn.room)
    }

    private fun remember(fresh: DirectorRules.Brief, room: String) {
        brief = fresh
        briefRoom = room
    }

    /**
     * Real rows for the model's suggestions: exact title, credited artist, right edition.
     * With a count, ask again for the shortfall until a round finds nothing new.
     */
    private suspend fun selections(
        turn: Turn,
        plan: DirectorRules.Interpretation,
        fresh: DirectorRules.Brief,
        named: Recording?,
        target: Int?,
        current: JSONObject?,
        profile: String,
    ): List<JSONObject> {
        val chosen = mutableListOf<JSONObject>()
        val tried = HashSet<String>()
        val used = mutableListOf<Recording>()
        val wanted = target ?: Int.MAX_VALUE

        suspend fun take(recordings: List<Recording>) {
            for (recording in recordings) {
                if (chosen.size >= wanted) return
                if (!tried.add(recording.key)) continue
                used += recording
                val hit = resolve(turn, recording, fresh, named != null, current) ?: continue
                if (chosen.none { DirectorRules.sameSong(it, hit) }) chosen += hit
            }
        }

        if (named != null) {
            take(listOf(named))
            return chosen
        }
        if (fresh.theme.isNotEmpty()) {
            val rows = searchRows(turn, DirectorRules.seedQuery(fresh), fresh.artist)
            for (row in rows) {
                if (DirectorRules.excluded(row, fresh.exclusions) ||
                    current != null && DirectorRules.sameSong(row, current) ||
                    chosen.any { DirectorRules.sameSong(it, row) }
                ) continue
                chosen += row
                if (chosen.size == wanted) break
            }
            return chosen
        }
        if (DirectorRules.suggestionsMatchDirection(plan.direction, fresh)) take(plan.songs)
        while (chosen.size < (target ?: 1)) {
            val before = chosen.size
            val reply = dj.models.generate(
                DirectorRules.morePrompt(fresh, current, used, (target ?: 1) - chosen.size, profile),
            )
            check(turn)
            take(DirectorRules.songs(DirectorRules.extractObject(reply)))
            if (chosen.size == before) break
        }
        return chosen
    }

    private suspend fun resolve(
        turn: Turn,
        recording: Recording,
        fresh: DirectorRules.Brief,
        named: Boolean,
        current: JSONObject?,
    ): JSONObject? {
        if (!named && DirectorRules.excludedRecording(recording, fresh.exclusions)) return null
        for (query in DirectorRules.searchTerms(listOf("${recording.artist} ${recording.title}", recording.title))) {
            for (row in searchRows(turn, query)) {
                if (DirectorRules.rejection(row, recording, fresh.exclusions, named, current, fresh.artist) == null) return row
            }
        }
        return null
    }
}
