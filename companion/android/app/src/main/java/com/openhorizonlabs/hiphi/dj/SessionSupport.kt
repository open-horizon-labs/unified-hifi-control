package com.openhorizonlabs.hiphi.dj

import java.util.concurrent.locks.ReentrantReadWriteLock
import kotlin.concurrent.read
import kotlin.concurrent.write
import kotlin.coroutines.AbstractCoroutineContextElement
import kotlin.coroutines.CoroutineContext
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.sign
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/** A refusal or failure reported by the Rust engine. Its text is already written for the listener. */
class EngineFailure(message: String) : Exception(message)

/** The room, listener or player connection changed while a request was in flight. Drops its result. */
class StaleRoom : CancellationException("The selected room changed. Try again.")

/** The session epoch a command or read started in. `DJSession.call` refuses work from an older one. */
internal class EpochScope(val epoch: Long) : AbstractCoroutineContextElement(EpochScope) {
    companion object Key : CoroutineContext.Key<EpochScope>
}

/**
 * The Rust engine is process-wide, but each successful boot grants a different lease. Hold
 * admission through JNI so a request admitted for an old runtime can't enter its replacement.
 * Calls on the same lease stay concurrent: End and volume must not queue behind a slow read.
 */
internal class SessionEngine(private val request: (JSONObject) -> JSONObject) {
    class Lease internal constructor(internal val owner: Any, val status: JSONObject)

    private val lifecycle = Mutex()
    private val admission = ReentrantReadWriteLock(true)
    private val process = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    @Volatile private var current: Lease? = null

    fun owns(lease: Lease): Boolean = current === lease

    suspend fun call(lease: Lease, operation: JSONObject, check: () -> Unit = {}): JSONObject? =
        withContext(Dispatchers.IO) {
            admission.read {
                if (!owns(lease)) return@read null
                ensureActive()
                check()
                request(operation)
            }
        }

    // Discovery has its own short-lived Rust runtime and doesn't borrow the player engine.
    suspend fun discoverRoon(): JSONObject = withContext(Dispatchers.IO) {
        request(obj("op" to "discoverRoon"))
    }

    /** Replaces whatever runtime is left (a failed or abandoned one included) with a new one. */
    suspend fun start(owner: Any, config: JSONObject): Lease = lifecycle.withLock {
        withContext(Dispatchers.IO) {
            current = null
            admission.write {
                val stopped = request(obj("op" to "stop"))
                if (stopped.has("error")) throw EngineFailure(stopped.str("error").ifBlank { "Couldn’t stop the previous player connection." })
                val reply = request(obj("op" to "start", "config" to config))
                if (reply.has("error")) throw EngineFailure(reply.str("error").ifBlank { "Check your player settings." })
                val status = reply.optJSONObject("data") ?: throw EngineFailure("The player returned an unexpected reply.")
                Lease(owner, status).also { current = it }
            }
        }
    }

    /** Ends the owner's set first, if asked, then stops its runtime. Null when it owns none. */
    suspend fun stop(owner: Any, end: JSONObject? = null): JSONObject? = lifecycle.withLock {
        if (current?.owner !== owner) return@withLock null
        withContext(Dispatchers.IO) {
            current = null
            // A sequenced End may cancel a cue already inside JNI, before the exclusive drain.
            if (end != null) runCatching { request(end) }
            admission.write { request(obj("op" to "stop")) }
        }
    }

    /** For onCleared: the lock is requested before this returns, so a later start waits for it. */
    fun shutdown(owner: Any, end: JSONObject?) {
        process.launch(start = CoroutineStart.UNDISPATCHED) { runCatching { stop(owner, end) } }
    }
}

/** A room's usable volume range from the Rust projection, or none when the player reports none. */
internal class VolumeRange private constructor(
    val value: Double,
    val low: Double,
    val high: Double,
    val step: Double,
    val scale: String,
    val output: String?,
) {
    fun clamp(level: Double) = level.coerceIn(low, high)

    /** The nearest whole step from the floor. The ceiling stays reachable when it is off the grid. */
    fun snap(level: Double): Double = if (level >= high) high else clamp(low + halfAway((level - low) / step) * step)

    /** Near enough to the observed level that no write is needed. The bounds always are written. */
    fun reached(target: Double) = target == value || (target != low && target != high && abs(target - value) < step / 2)

    /** Relative steps from the observed level. A bound rounds outward so it is actually reached. */
    fun steps(target: Double): Long {
        val distance = (target - value) / step
        return if (target == low || target == high) (sign(distance) * ceil(abs(distance))).toLong()
        else halfAway(distance).toLong()
    }

    fun after(steps: Long) = clamp(value + steps * step)

    /** The same output and range: a gesture may continue across a projection refresh. */
    fun sameOutput(other: VolumeRange) =
        low == other.low && high == other.high && step == other.step && scale == other.scale && output == other.output

    companion object {
        fun of(room: JSONObject?): VolumeRange? {
            room ?: return null
            val value = room.num("volume") ?: return null
            val low = room.num("volumeMin") ?: return null
            val high = room.num("volumeMax") ?: return null
            val step = room.num("volumeStep") ?: return null
            if (high <= low || step <= 0) return null
            return VolumeRange(value, low, high, step, room.str("volumeScale"), room.str("outputID").ifEmpty { null })
        }

        /**
         * Whether a readback shows the relative write that moved [from] toward [expected]. Some players
         * quantize differently (LMS rounds a 2.5% delta), so accept a changed level within half a step.
         */
        fun confirms(from: Double, expected: Double, observed: Double, step: Double): Boolean {
            val delta = abs(expected - observed)
            return delta <= step * 0.001 || (observed != from && delta < step / 2)
        }
    }
}

private fun halfAway(x: Double) = if (x >= 0) floor(x + 0.5) else -floor(-x + 0.5)

/** Back navigation that returns to an earlier visit rather than stacking a loop. */
internal class PageTrail {
    private val visited = ArrayList<Page>()

    fun open(from: Page, to: Page): Page {
        if (to == from) return from
        if (to == Page.Deck) {
            visited.clear()
            return to
        }
        val earlier = visited.indexOf(to)
        if (earlier >= 0) visited.subList(earlier, visited.size).clear() else visited.add(from)
        return to
    }

    fun back(): Page = visited.removeLastOrNull() ?: Page.Deck
}

internal enum class Steering { Hold, Observe, End }

/**
 * What a new projection of the pinned room means for a running set. A pause or stop releases it
 * on the observed edge (a later look can miss a quick pause and resume). A new recording or state
 * asks Rust to check its lease, which refills or lets go. A cue in flight proves its own writes.
 */
internal fun steering(
    before: JSONObject?,
    beforeState: String,
    after: JSONObject?,
    state: String,
    active: Boolean,
    performing: Boolean,
): Steering {
    val changed = state != beforeState
    if (active && !performing && changed && (state == "paused" || state == "stopped")) return Steering.End
    if (after == null || after.str("title").isBlank()) return Steering.Hold
    return if (changed || !after.sameRecording(before)) Steering.Observe else Steering.Hold
}

/**
 * When the pinned room's seek position was sampled, on the monotonic clock. A provider can repeat
 * one cached sample, so an unchanged sample keeps its time. A slightly older sample of the same
 * playing recording keeps the displayed clock continuous instead of jumping back. The result is
 * never later than [now].
 */
internal fun sampleAnchor(before: JSONObject?, beforeAt: Long, after: JSONObject, now: Long): Long {
    if (before == null || before.str("id") != after.str("id")) return now
    val track = after.optJSONObject("current")
    val sameItem = track?.sameRecording(before.optJSONObject("current")) ?: (before.optJSONObject("current") == null)
    val playing = after.optBoolean("playing")
    if (!sameItem || playing != before.optBoolean("playing") || after.str("state") != before.str("state")) return now
    val seek = after.num("seekPosition")
    val previous = before.num("seekPosition")
    if (seek == previous) return beforeAt
    if (seek == null || previous == null || !playing) return now
    val drift = previous + (now - beforeAt) / 1000.0 - seek
    return if (drift in 0.0..1.5) now - (drift * 1000).toLong() else now
}

/** Reanchor a seek when a later sample moves, including a seek back to the exact cached second. */
internal class SeekReadback(val track: JSONObject, private val seconds: Int, private val firstRequest: Long) {
    fun arrived(requested: Long, before: JSONObject?, after: JSONObject): Boolean {
        if (requested < firstRequest) return false
        val seek = after.num("seekPosition") ?: return false
        return seek == seconds.toDouble() || seek != before?.num("seekPosition")
    }
}

/** Keep unchanged rows as the same instances, and the same list when nothing changed at all. */
internal fun reuseRows(old: List<JSONObject>, fresh: List<JSONObject>): List<JSONObject> {
    if (old.isEmpty() && fresh.isEmpty()) return old
    val known = HashMap<String, JSONObject>(old.size * 2)
    for (row in old) known.putIfAbsent(row.toString(), row)
    val rows = fresh.map { known[it.toString()] ?: it }
    return if (rows.size == old.size && rows.indices.all { rows[it] === old[it] }) old else rows
}

/** Structural JSON equality, independent of key order and of integer or decimal spelling. */
internal fun sameJson(a: Any?, b: Any?): Boolean = when {
    a is JSONObject && b is JSONObject -> a.length() == b.length() &&
        a.keys().asSequence().all { b.has(it) && sameJson(a.opt(it), b.opt(it)) }
    a is JSONArray && b is JSONArray -> a.length() == b.length() &&
        (0 until a.length()).all { sameJson(a.opt(it), b.opt(it)) }
    a is Number && b is Number -> a.toDouble() == b.toDouble()
    else -> a == b || (a == null && b == JSONObject.NULL) || (a == JSONObject.NULL && b == null)
}

private val roonIdentity = listOf("roon", "roonServerID", "roonCoreID", "roonBrokerID", "roonHost", "roonPort")

/** The same Roon Server and Core, so a selected Roon profile still belongs to it. */
internal fun sameRoon(a: JSONObject, b: JSONObject): Boolean = roonIdentity.all {
    fun plain(value: Any?) = when (value) {
        null, JSONObject.NULL, false, "" -> null
        is Number -> value.toDouble()
        else -> value
    }
    plain(a.opt(it)) == plain(b.opt(it))
}

// Music Assistant's zone ID contains its raw player ID, not the configured server.
// Do not carry the pin to a replacement server reporting the same raw ID.
private fun pinSource(id: String, config: JSONObject): List<Any> {
    if (!id.startsWith("musicassistant:")) return emptyList()
    val settings = LanSettings.draft(config)
    return listOf(settings.maHost.trim().lowercase(), LanSettings.port(settings.maPort) ?: 0, settings.maTLS)
}

internal fun samePinSource(id: String, before: JSONObject, after: JSONObject): Boolean =
    pinSource(id, before) == pinSource(id, after)

internal fun savedPin(id: String, config: JSONObject): String =
    obj("id" to id, "source" to JSONArray(pinSource(id, config))).toString()

internal fun restoredPin(value: String, config: JSONObject): String {
    // Earlier Android installs kept the bare ID alongside these same player settings.
    if (!value.startsWith('{')) return value
    val pin = try {
        JSONObject(value)
    } catch (_: JSONException) {
        return ""
    }
    val id = pin.str("id")
    return id.takeIf { sameJson(pin.optJSONArray("source"), JSONArray(pinSource(id, config))) }.orEmpty()
}

/**
 * The Rust `start` configuration: the saved settings plus the shared journal. A discovered server's
 * address is used only for this start, and only when it is the saved server, never another Core.
 */
internal fun startOptions(config: JSONObject, server: JSONObject?): JSONObject {
    val options = JSONObject(config.toString()).put("journal", true)
    val saved = config.str("roonServerID")
    if (server != null && config.optBoolean("roon") && config.str("roonHost").isEmpty() &&
        saved.isNotEmpty() && server.str("id") == saved
    ) {
        val host = server.str("host")
        val port = server.num("port")
        if (host.isNotEmpty() && port != null) options.put("roonHost", host).put("roonPort", port.toInt())
    }
    return options
}

/** The recording a seek is meant for, as phone::playing::check_recording compares it. */
internal fun recordingGuard(track: JSONObject): JSONObject = JSONObject().apply {
    for (key in listOf("title", "artist", "album", "duration", "artworkKey")) {
        val value = track.opt(key)
        if (value != null && value != JSONObject.NULL) put(key, value)
    }
}

private val bearer = Regex("""(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]+""")
private val keyed = Regex(
    """(?i)(["']?\b(?:api[_-]?key|access[_-]?token|refresh[_-]?token|token|password|passwd|secret|authorization)\b["']?\s*[:=]\s*)("[^"]*"|'[^']*'|[^\s,;&}]+)""",
)
private val apiKey = Regex("""\b(?:sk|rk)-[A-Za-z0-9_-]{8,}""")
private val userInfo = Regex("""(?i)\b([a-z][a-z0-9+.-]*://)[^/\s@]+@""")
private val query = Regex("""(?i)(\bhttps?://[^\s?#]+)\?[^\s#]*""")
private val space = Regex("""\s+""")

/** Longest diagnostics line. Longer text is a provider body, which is never kept. */
internal const val LOG_LINE_LIMIT = 300

/** One diagnostics line without credentials, tokens, URL secrets or a raw provider body. */
internal fun sanitizeLog(text: String, secrets: Collection<String>): String {
    var line = text
    for (secret in secrets) if (secret.length >= 4) line = line.replace(secret, "•••")
    line = bearer.replace(line) { "${it.groupValues[1]} •••" }
    line = keyed.replace(line) { "${it.groupValues[1]}•••" }
    line = apiKey.replace(line) { "•••" }
    line = userInfo.replace(line) { it.groupValues[1] }
    line = query.replace(line) { it.groupValues[1] }
    line = space.replace(line, " ").trim()
    return if (line.length > LOG_LINE_LIMIT) line.take(LOG_LINE_LIMIT - 1).trimEnd() + "…" else line
}
