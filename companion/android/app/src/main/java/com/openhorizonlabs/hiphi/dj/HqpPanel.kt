package com.openhorizonlabs.hiphi.dj

import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.Lifecycle
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

/** A result that belongs to a panel, scope or pairing that is no longer shown. */
private class Stale : CancellationException("stale HQPlayer result")

/**
 * One HQPlayer panel bound to the scope it opened with. It never follows a pin change.
 * Assistant and pasted proposals carry the same room/HQPlayer identity as manual
 * commands and must survive a fresh read before they are sent. All state is main-thread;
 * [DJSession.call] runs the shared Rust engine off the UI thread.
 */
@Stable
class HqpPanel(
    private val dj: DJSession,
    val scope: HqpScope,
    private val launcher: CoroutineScope,
    private val lifecycle: Lifecycle,
) {
    var snapshot by mutableStateOf<HqpSnapshot?>(null); private set
    var profiles by mutableStateOf<List<String>?>(null); private set
    var profileIssue by mutableStateOf<String?>(null); private set
    var answer by mutableStateOf<HqpAnswer?>(null); private set
    var activity by mutableStateOf<String?>(null); private set
    /** The chosen model is working on a question; [cancelAsk] stops waiting for it. */
    var thinking by mutableStateOf(false); private set
    /** [System.nanoTime] of the last accepted read, for projecting the playing position. */
    var receivedAt by mutableLongStateOf(0L); private set
    /** Changes whenever the direct room's recording changes, so a position gesture is dropped. */
    var recording by mutableIntStateOf(0); private set
    var error by mutableStateOf<String?>(null)

    private data class ShareRequest(val handoff: HqpHandoff, val epoch: Long)
    private var shareRequest by mutableStateOf<ShareRequest?>(null)
    val shared: Boolean get() = shareRequest?.epoch == dj.epoch
    var suggestion by mutableStateOf<HqpAnswer?>(null); private set
    var suggestionIssue by mutableStateOf<String?>(null); private set

    val volume = HqpVolume(launcher)
    private var revision = 0
    private var activeEpoch by mutableStateOf<Long?>(null)
    private var asking: Job? = null

    val current: Boolean
        get() {
            val room = dj.room ?: return false
            return dj.running && dj.config.opt("hqplayer") == true &&
                room.str("id") == scope.room && room.str("hqpTarget") == scope.target
        }
    private val ready: Boolean get() = current && activeEpoch == dj.epoch &&
        dj.page == Page.HQPlayer && lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
    val busy: Boolean get() = !ready || activity != null || dj.busy
    val hasWebLogin: Boolean get() =
        dj.config.str("hqpUsername").isNotEmpty() && dj.config.str("hqpPassword").isNotEmpty()

    /** Drop all active work and approvals. A share may outlive a trip to a different app. */
    fun suspend(keepShare: Boolean = false) {
        activeEpoch = null
        revision++
        asking?.cancel()
        asking = null
        volume.cancel()
        activity = null
        thinking = false
        answer = null
        snapshot = null
        profiles = null
        profileIssue = null
        error = null
        clearSuggestion()
        if (!keepShare || !shared) shareRequest = null
    }

    suspend fun open() {
        activeEpoch = dj.epoch
        refresh()
    }

    fun reload() {
        launcher.launch { refresh() }
    }

    suspend fun refresh() = perform("Reading HQPlayer…") { read(it, includeProfiles = true) }

    private fun tools(state: HqpSnapshot) = HqpTools(scope.room, scope.target, state, profiles.orEmpty())

    fun clearAnswer() {
        answer = null
    }

    fun startAsk(query: String) {
        if (busy) return
        val ticket = revision
        asking = launcher.launch {
            check(ticket)
            ask(query)
        }
    }

    /** Stop waiting for the model. Nothing it might still say can apply. */
    fun cancelAsk() {
        if (asking?.isActive != true) return
        asking?.cancel()
        asking = null
        revision++
        activity = null
        thinking = false
    }

    private suspend fun ask(query: String) = perform("Asking ${dj.models.label}…") { ticket ->
        answer = null
        if (!dj.models.available) throw HqpException("Choose an assistant in Models to ask about HQPlayer.")
        // A model settings change or suspension mid-request means the reply came from a provider
        // the listener didn't ask; never show it.
        val model = dj.models.revision
        val latest = read(ticket)
        // Never send the question to a provider selected or consented to while reading.
        if (dj.models.revision != model) throw HqpException("The assistant settings changed. Ask again.")
        val tools = tools(latest)
        val prompt = HqpAssistant.prompt(query, tools)
        thinking = true
        val reply = try {
            dj.models.generate(prompt)
        } finally {
            if (revision == ticket) thinking = false
        }
        check(ticket)
        if (dj.models.revision != model) throw HqpException("The assistant settings changed. Ask again.")
        answer = HqpAssistant.interpret(reply, tools)
    }

    /** Only a proposal still displayed for approval can be applied. */
    fun apply(proposal: HqpProposal) {
        if (busy || (proposal !== answer?.proposal && proposal !== suggestion?.proposal)) return
        submit(proposal)
    }

    /** Recheck the pairing, recording and available choices against a fresh read, then send. */
    private fun submit(proposal: HqpProposal) {
        val ticket = revision
        dj.command {
            if (!ready || revision != ticket) return@command
            activity = "Checking HQPlayer…"
            error = null
            answer = null
            clearSuggestion()
            try {
                val latest = read(ticket, includeProfiles = proposal.action is HqpAction.Load)
                if (proposal.action is HqpAction.Load) profileIssue?.let { throw HqpException(it) }
                val action = tools(latest).validate(proposal)
                // A transport change or restart takes playback from the DJ only when HQPlayer
                // itself is the pinned player. A paired DSP never drains the source's set.
                if (action.steers && scope.room == scope.target) dj.drain()
                send(action, ticket, proposal.recording)
            } catch (stale: Stale) {
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (failure: Exception) {
                if (ready && revision == ticket) error = describe(failure)
            } finally {
                if (revision == ticket) activity = null
            }
        }
    }

    /** A manual change. A seek names the recording the listener scrubbed through. */
    fun change(action: HqpAction, recording: JSONObject? = null) {
        if (busy) return
        val state = snapshot ?: return
        if (action is HqpAction.Control && action.control == HqpControl.Seek &&
            (recording == null || !recording.sameRecording(state.current))
        ) {
            error = "The recording changed. Choose a position in the new track."
            return
        }
        try {
            submit(tools(state).propose(action))
        } catch (failure: HqpException) {
            error = failure.message
        }
    }

    /** Volume taps are batched into one HQPlayer change; they never copy a source amplifier's level. */
    fun adjust(steps: Int) {
        val state = snapshot ?: return
        val step = state.volumeStep ?: return
        if (steps == 0 || busy) return
        val ticket = revision
        val output = state.outputId
        volume.tap(steps, state.room, send = { id, count ->
            val latest = snapshot
            if (latest != null && latest.roomId == id && latest.volumeStep == step && latest.outputId == output) {
                val level = latest.volume
                val low = latest.volumeMin
                val high = latest.volumeMax
                val amount = if (level == null || low == null || high == null) null
                    else hqpVolumeAmount(count, step, level, low, high)
                if (amount != null) {
                    val control = if (count > 0) HqpControl.VolumeUp else HqpControl.VolumeDown
                    send(tools(latest).propose(HqpAction.Control(control, amount)).action, ticket, null)
                }
            }
        }, onFailure = { failure ->
            if (failure !is CancellationException && ready && revision == ticket) error = describe(failure)
        })
    }

    /** Only re-read when the room projections show a change; never reload the web profile list. */
    suspend fun followPlayback() {
        val state = snapshot ?: return
        if (busy) return
        val direct = dj.rooms.firstOrNull { it.str("id") == scope.target } ?: return
        val changed = !sameTrack(state.current, direct.optJSONObject("current")) ||
            state.playing != (direct.opt("playing") == true) ||
            (state.outputId == direct.str("outputID") && state.volume != direct.num("volume"))
        if (!changed) return
        val ticket = revision
        val lastRead = receivedAt
        try {
            val fresh = status()
            check(ticket)
            if (lastRead != receivedAt || busy) return
            accept(fresh)
        } catch (stale: Stale) {
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (failure: Exception) {
            if (lastRead == receivedAt && !busy && ticket == revision) {
                snapshot = null
                answer = null
                clearSuggestion()
            }
        }
    }

    /** Build the text to share with another assistant. Room ids and login details stay here. */
    fun share(): String? {
        if (busy) return null
        val state = snapshot ?: return null
        clearSuggestion()
        return try {
            val handoff = HqpHandoff(tools(state))
            val prompt = handoff.prompt()
            shareRequest = ShareRequest(handoff, dj.epoch)
            prompt
        } catch (failure: HqpException) {
            suggestionIssue = failure.message
            null
        }
    }

    fun clearSuggestion() {
        suggestion = null
        suggestionIssue = null
    }

    /** Check a pasted reply against what was shared and again against the current read. */
    fun review(text: String) {
        if (busy) return
        clearSuggestion()
        val handoff = shareRequest?.takeIf { it.epoch == dj.epoch }?.handoff ?: run {
            suggestionIssue = "Share the settings first, then paste your assistant’s reply."
            return
        }
        val state = snapshot ?: return
        try {
            val reviewed = handoff.review(text)
            reviewed.proposal?.let { tools(state).validate(it) }
            suggestion = reviewed
        } catch (failure: HqpException) {
            suggestionIssue = failure.message
        }
    }

    private suspend fun check(ticket: Int) {
        currentCoroutineContext().ensureActive()
        if (!ready || revision != ticket) throw Stale()
    }

    private suspend fun perform(message: String, work: suspend (Int) -> Unit) {
        if (activity != null || !ready) return
        activity = message
        error = null
        val ticket = revision
        try {
            work(ticket)
        } catch (stale: Stale) {
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (failure: Exception) {
            if (ready && revision == ticket) error = describe(failure)
        } finally {
            if (revision == ticket) activity = null
        }
    }

    private suspend fun status(): HqpSnapshot {
        val data = HqpSnapshot.parse(dj.call("hqpStatus", *scope.fields()))
        if (data.roomId != scope.target) throw HqpException("Refresh to reconnect to HQPlayer.")
        return data
    }

    private suspend fun read(ticket: Int, includeProfiles: Boolean = false): HqpSnapshot {
        check(ticket)
        val data = try {
            status()
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (failure: Exception) {
            check(ticket)
            snapshot = null
            answer = null
            clearSuggestion()
            throw failure
        }
        check(ticket)
        accept(data)
        if (includeProfiles) {
            profiles = null
            profileIssue = null
            if (data.status.connected && hasWebLogin) {
                try {
                    val names = dj.call("hqpProfiles", *scope.fields()) as? JSONArray
                        ?: throw HqpException("HQPlayer didn’t return its saved profiles. Refresh to try again.")
                    check(ticket)
                    profiles = hqpStrings(names)
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (failure: Exception) {
                    check(ticket)
                    profileIssue = describe(failure)
                }
            }
        }
        return data
    }

    private fun accept(data: HqpSnapshot) {
        val before = snapshot
        if (before != null && !sameTrack(before.current, data.current)) {
            recording++
            answer = null
            if (suggestion?.proposal?.recording != null) clearSuggestion()
        }
        snapshot = data
        receivedAt = System.nanoTime()
    }

    private suspend fun send(action: HqpAction, ticket: Int, recording: JSONObject?) {
        check(ticket)
        answer = null
        if (action.replacesVolume) volume.cancel()
        when (action) {
            is HqpAction.Set -> dj.call("hqpSet", *scope.fields("setting" to action.setting.wire, "value" to action.choice))
            is HqpAction.Load -> {
                activity = "Loading HQPlayer profile…"
                snapshot = null
                profiles = null
                shareRequest = null
                dj.call("hqpLoad", *scope.fields("profile" to action.profile))
            }
            is HqpAction.Control -> {
                val fields = mutableListOf<Pair<String, Any?>>("action" to action.control.wire)
                action.value?.let { fields += "value" to it }
                if (action.control == HqpControl.Seek) {
                    val track = recording ?: throw HqpException("The recording changed. Choose a position in the new track.")
                    fields += "track" to recordingGuard(track)
                }
                dj.call("hqpControl", *scope.fields(*fields.toTypedArray()))
            }
        }
        check(ticket)
        read(ticket, includeProfiles = action is HqpAction.Load)
    }

    private fun describe(failure: Throwable): String =
        failure.message?.takeIf { it.isNotBlank() } ?: "HQPlayer didn’t respond. Try again."
}

private fun sameTrack(a: JSONObject?, b: JSONObject?): Boolean = if (a == null) b == null else a.sameRecording(b)

/**
 * Batches volume taps into one net change. The projection shows the pending level at once,
 * and a write already sent is never cancelled or replayed by a later tap.
 */
@Stable
class HqpVolume(private val launcher: CoroutineScope, private val debounceMs: Long = 180) {
    private var roomId: String? = null
    private var outputId: String? = null
    private var pending by mutableIntStateOf(0)
    private var base by mutableStateOf<Double?>(null)
    private var waiting: Job? = null
    private var sending: Job? = null

    fun projected(room: JSONObject): Double? {
        val steps = pending
        val from = base
        val level = room.num("volume")
        if (room.str("id") != roomId || room.str("outputID") != outputId || (steps == 0 && from == null)) return level
        val range = HqpLevel.of(room) ?: return level
        // A refreshed room can already include the in-flight change. Never add it twice.
        return range.project(steps, from)
    }

    fun tap(steps: Int, room: JSONObject, send: suspend (String, Int) -> Unit, onFailure: (Throwable) -> Unit) {
        val id = room.str("id")
        val output = room.str("outputID")
        if (id != roomId || output != outputId) cancel()
        val level = HqpLevel.of(room) ?: run { cancel(); return }
        roomId = id
        outputId = output
        pending += steps
        waiting?.cancel()
        if (pending == 0) {
            waiting = null
            if (sending == null) base = null
            return
        }
        waiting = launcher.launch {
            delay(debounceMs)
            sending?.join()
            currentCoroutineContext().ensureActive()
            // Leave the debounce slot before the write: later taps restart their own timer
            // but can't cancel or replay this one.
            val self = currentCoroutineContext()[Job]
            sending = self
            waiting = null
            val count = pending
            pending = 0
            base = level.project(count, base)
            try {
                send(id, count)
            } catch (cancel: CancellationException) {
                base = null
                throw cancel
            } catch (failure: Exception) {
                base = null
                onFailure(failure)
            } finally {
                // A queued tap may have captured the room before this write was acknowledged.
                if (pending == 0) base = null
                if (sending === self) sending = null
            }
        }
    }

    fun cancel() {
        waiting?.cancel()
        waiting = null
        // The engine may already have dispatched. Keep the barrier until that write ends.
        sending?.cancel()
        base = null
        pending = 0
        roomId = null
        outputId = null
    }
}

/** A usable device volume range. */
data class HqpLevel(val value: Double, val low: Double, val high: Double, val step: Double) {
    fun project(steps: Int, from: Double? = null) = hqpProject(value, low, high, step, steps, from)

    companion object {
        fun of(room: JSONObject): HqpLevel? {
            val value = room.num("volume") ?: return null
            val low = room.num("volumeMin") ?: return null
            val high = room.num("volumeMax") ?: return null
            val step = room.num("volumeStep") ?: return null
            return if (low < high && step > 0) HqpLevel(value, low, high, step) else null
        }
    }
}
