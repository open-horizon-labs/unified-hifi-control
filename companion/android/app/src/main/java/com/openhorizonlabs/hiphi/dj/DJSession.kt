package com.openhorizonlabs.hiphi.dj

import android.app.Application
import android.os.SystemClock
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.openhorizonlabs.hiphi.DJEngine
import java.time.LocalTime
import java.time.format.DateTimeFormatter
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

private const val PLAYERS = "dj.players"
private const val PIN = "dj.pin"
private const val LISTENER = "dj.listener"
private const val PROFILE = "dj.profile"

private const val ROOM_POLL_MS = 2_000L // Quiet providers and the listening journal are sampled, not pushed.
private const val ROOM_RELOAD_MS = 120L
private const val STATUS_POLL_MS = 1_000L
private const val VOLUME_DEBOUNCE_MS = 145L
private const val VOLUME_READBACK_MS = 8_000L

private val SECRET_KEYS = listOf("lmsPassword", "maToken", "hqpPassword")
private val RESERVED = setOf(
    "start", "stop", "changes", "discoverRoon", "tools", "tool", "rooms",
    "refreshRoon", "roonConnection", "libraryStatus", "retryRoonRegistration", "useDirectRoon", "directRoonListener",
    "play", "control", "volume", "feedback", "favoriteCurrent", "clearJournal",
)
private val ROOM_WRITES = setOf("playCatalog", "hqpSet", "hqpLoad", "hqpControl", "hqpLink", "link")
private val sessionEngine = SessionEngine(DJEngine::call)
private val disk = Dispatchers.IO.limitedParallelism(1)
private val CUES = setOf("surprise", "similar", "reject", "preview", "play", "append", "afterCurrent", "accept")
private val TRANSPORT = setOf("play", "pause", "next", "previous")
private val STAMP = DateTimeFormatter.ofPattern("HH:mm:ss")

private const val UNSAVED = "Connected for now. Couldn’t save the player settings."
private const val UNREACHABLE = "Couldn’t reach Roon Server. Check that it’s running on this network, then refresh rooms."

/**
 * The one session behind every surface: the local player connection, the pinned room and its
 * Rust projection, and the shared DJ set. State lives on the main thread; each engine request
 * runs on a worker. Kotlin keeps no player state beyond presenting what Rust last reported.
 */
class DJSession(app: Application) : AndroidViewModel(app) {
    val vault = Vault(app)
    val models = Models(app, vault)

    var page by mutableStateOf(Page.Deck)
        private set
    /** Saved local player settings, secrets included. Encrypted at rest. */
    var config by mutableStateOf(JSONObject())
        private set
    var running by mutableStateOf(false)
        private set
    /** A foreground command is in flight. Volume, transport and reads never set it. */
    var busy by mutableStateOf(false)
        private set
    var notice by mutableStateOf("")
        private set
    val acknowledgements = SnackbarHostState()
    private val entries = mutableStateListOf<String>()
    val logs: List<String> get() = entries
    var rooms by mutableStateOf<List<JSONObject>>(emptyList())
        private set
    var roomId by mutableStateOf("")
        private set
    private val pinned = derivedStateOf { roomId.takeIf(String::isNotEmpty)?.let { id -> rooms.firstOrNull { it.str("id") == id } } }
    val room: JSONObject? get() = pinned.value
    /** When the pinned room's seekPosition was sampled, on the SystemClock.elapsedRealtime() clock. */
    var positionSampleMillis by mutableLongStateOf(SystemClock.elapsedRealtime())
        private set
    var connection by mutableStateOf(JSONObject())
        private set
    var libraryStatus by mutableStateOf("disabled")
        private set
    /** The listener's taste in plain text. */
    var profile by mutableStateOf("")
        private set
    /** The selected Roon profile id. */
    var listener by mutableStateOf("")
        private set
    internal var trackFeedback by mutableStateOf<TrackFeedback?>(null)
        private set
    internal var feedbackRevision by mutableStateOf(0)
        private set
    private var feedbackWrite: Job? = null
    var servers by mutableStateOf<List<JSONObject>>(emptyList())
        private set
    /** The level a volume gesture is heading for until the room reports it. */
    var pendingLevel by mutableStateOf<Double?>(null)
        private set
    var active by mutableStateOf(false)
        private set
    var confirmation by mutableStateOf("")
        private set
    var preview by mutableStateOf<List<JSONObject>>(emptyList())
        private set
    /** Advances on engine start and stop, disconnect, pin and listener changes. */
    var epoch by mutableLongStateOf(0L)
        private set
    /** A term for Search or Library to run once. Cleared on pin, listener and engine changes. */
    var searchSeed by mutableStateOf("")
    /** A play, pause, skip or seek is on its way to the player. */
    var transportPending by mutableStateOf(false)
        private set

    private val trail = PageTrail()
    private val engineOwner = Any()
    @Volatile private var engineLease: SessionEngine.Lease? = null
    @Volatile private var dispatchEpoch = 0L
    @Volatile private var foregrounded = false
    @Volatile private var foregroundRevision = 0L
    @Volatile private var switching = false
    private val acceptsWrites get() = foregrounded && !switching
    private var roonIssue = ""
    private var life = 0L

    private var ticket = 0L
    private var commandJob: Job? = null
    private var commandScoped = false
    private var reads = SupervisorJob(viewModelScope.coroutineContext[Job])

    private var scope = 0L
    private var sequence = 0L
    private var cueTurn = 0L
    private var performing = false
    private var previewing = false
    val sendingMusic: Boolean get() = busy && performing && !previewing
    private var observing = false
    private var observeAgain = false
    private var reconcile = false
    private var ending: Deferred<String?>? = null
    private var waitingWriter: Job? = null
    private var writer: Job? = null
    private var transportJob: Job? = null
    private var seenTrack: JSONObject? = null
    private var seenState = ""

    private var listening: Job? = null
    private var poll: Job? = null
    private var reload: Job? = null
    private var roomsPending = false
    private var roomsAgain = false
    private var roomsRequested = 0L
    private var roomsApplied = 0L
    private var roomsError = ""
    private var pinnedRow: JSONObject? = null
    private var seekReadback: SeekReadback? = null
    private var autoPin = true
    private var statusPending = false
    private var statusAgain = false
    private var statusRevision = 0L
    private var statusTimer: Job? = null

    private var volumeKey = ""
    private var volumeRange: VolumeRange? = null
    private var volumeTarget: Double? = null
    private var volumeSent: Double? = null
    private var volumeFrom = 0.0
    private var volumeExpected = 0.0
    private var volumeSettlesAt = 0L
    @Volatile private var volumeToken = 0L
    private var volumeDelay: Job? = null
    private var volumeReadback: Job? = null
    private var volumeWrite: Job? = null

    val director = Director(this)
    private val restored: Deferred<Unit> = viewModelScope.async { load() }

    // ---- Navigation, notices and diagnostics ----

    fun open(page: Page) {
        this.page = trail.open(this.page, page)
    }

    fun back() {
        page = trail.back()
    }

    /** Show a notice. Notices can carry provider text, so they never reach the diagnostics log. */
    fun tell(text: String) {
        notice = text
    }

    /** Brief feedback for actions whose effect isn't already visible on the deck. */
    fun acknowledge(text: String) {
        if (!foregrounded || text.isBlank()) return
        acknowledgements.currentSnackbarData?.dismiss()
        viewModelScope.launch { acknowledgements.showSnackbar(text) }
    }

    /** Diagnostics: pass fixed labels and counts only, never provider text, prompts or titles. */
    fun log(text: String) {
        val line = sanitizeLog(text, SECRET_KEYS.mapNotNull { config.str(it).takeIf(String::isNotEmpty) })
        if (line.isNotEmpty()) entries.add("${LocalTime.now().format(STAMP)} $line")
    }

    fun clearLogs() {
        entries.clear()
    }

    // ---- Engine requests ----

    /**
     * One typed request to the in-process engine, with only the fields given. Returns its data, null
     * for JSON null. Throws [EngineFailure] for a refusal and [StaleRoom] once the epoch it started in
     * (the command's or read's, else the current one) has passed. Lifecycle and steering ops belong
     * to the session; only a read-only `cue` preview passes through.
     */
    suspend fun call(op: String, vararg fields: Pair<String, Any?>): Any? {
        require(op !in RESERVED) { "The session owns $op." }
        require(fields.none { it.first == "op" }) { "Pass the operation as op." }
        val request = JSONObject().put("op", op)
        for ((key, value) in fields) request.put(key, wire(value))
        require(op != "cue" || request.opt("action") == "preview") { "Use cue() for DJ changes." }
        val expected = currentCoroutineContext()[EpochScope]?.epoch ?: epoch
        if (expected != epoch) throw StaleRoom()
        if (!running) throw EngineFailure("Connect your local players first.")
        return if (op in ROOM_WRITES || (op == "mark" && request.str("action") != "status")) {
            writeEngine(request, expected)
        } else engine(request, expected)
    }

    /** Take a Rust lineup guard before model work so a later proposal can't reclaim changed playback. */
    suspend fun lineupGuard(room: String): Long {
        val expected = currentCoroutineContext()[EpochScope]?.epoch ?: epoch
        if (expected != epoch || room != roomId || this.room == null) throw StaleRoom()
        val data = writeEngine(obj("op" to "cue", "action" to "snapshot", "room" to room), expected) as? JSONObject
        val value = data?.opt("guard")
        val guard = if (value is Int) value.toLong() else value as? Long
        return guard?.takeIf { it > 0 }
            ?: throw EngineFailure(data?.str("notice")?.takeIf(String::isNotBlank)
                ?: "Couldn’t confirm playback. Check the room and try again.")
    }

    private suspend fun writeEngine(request: JSONObject, expected: Long, visible: Long = foregroundRevision): Any? {
        val data = engine(request, expected) { acceptsWrites && visible == foregroundRevision }
        if (visible != foregroundRevision || !acceptsWrites) throw StaleRoom()
        return data
    }

    private fun wire(value: Any?): Any = when (value) {
        null -> JSONObject.NULL
        is Collection<*> -> JSONArray(value)
        is Map<*, *> -> JSONObject(value)
        else -> value
    }

    private suspend fun engine(
        request: JSONObject,
        expected: Long? = null,
        stillWanted: () -> Boolean = { true },
    ): Any? {
        val lease = engineLease ?: throw EngineFailure("Connect your local players first.")
        val reply = sessionEngine.call(lease, request) {
            if (engineLease !== lease || (expected != null && expected != dispatchEpoch) ||
                !stillWanted()
            ) throw StaleRoom()
        }
        if (engineLease !== lease) throw StaleRoom()
        if (reply == null || !sessionEngine.owns(lease)) {
            lost()
            throw StaleRoom()
        }
        if (expected != null && expected != epoch) throw StaleRoom()
        return engineData(reply)
    }

    private fun engineData(reply: JSONObject): Any? {
        if (reply.has("error")) throw EngineFailure(reply.str("error").ifBlank { "The player refused the request." })
        val data = reply.opt("data")
        return if (data == null || data == JSONObject.NULL) null else data
    }

    private suspend fun scanRoon() = (engineData(sessionEngine.discoverRoon()) as? JSONArray).rows()

    private fun describe(error: Throwable): String = when (error) {
        is JSONException -> "The player returned an unexpected reply."
        else -> error.message?.takeIf(String::isNotBlank) ?: "Something went wrong. Try again."
    }

    /** A foreground command: one at a time, notice cleared at the start and set from its failure. */
    fun command(block: suspend () -> Unit): Job? = launchCommand(true) { block(); true }

    /** A read alongside anything else. Dropped silently once the epoch moves on. */
    fun launchRead(block: suspend () -> Unit): Job {
        val expected = epoch
        return viewModelScope.launch(reads + EpochScope(expected)) {
            try {
                block()
            } catch (stop: CancellationException) {
                throw stop
            } catch (error: Exception) {
                if (expected == epoch && running) tell(describe(error))
            }
        }
    }

    private fun launchCommand(scoped: Boolean, done: (Boolean) -> Unit = {}, block: suspend () -> Boolean): Job? {
        if (busy) {
            done(false)
            return null
        }
        val mine = ++ticket
        busy = true
        notice = ""
        commandScoped = scoped
        val job = viewModelScope.launch(EpochScope(epoch), CoroutineStart.LAZY) {
            var ok = false
            try {
                ok = block()
            } catch (stop: CancellationException) {
                throw stop
            } catch (error: Exception) {
                if (mine == ticket) tell(describe(error))
            } finally {
                val owner = mine == ticket
                if (owner) {
                    busy = false
                    commandJob = null
                }
                done(ok && owner)
            }
        }
        commandJob = job
        job.start()
        return job
    }

    /** Free the UI from the running command. A write it already sent still finishes; see [settled]. */
    private fun abandon() {
        if (!busy) return
        ticket++
        commandJob?.cancel()
        commandJob = null
        busy = false
    }

    private fun bumpEpoch() {
        dropFeedback()
        dispatchEpoch++
        epoch = dispatchEpoch
        reads.cancel()
        reads = SupervisorJob(viewModelScope.coroutineContext[Job])
        if (busy && commandScoped) abandon()
    }

    // ---- Saved settings ----

    private suspend fun load() {
        val saved = withContext(disk) { listOf(PLAYERS, PIN, LISTENER, PROFILE).map { runCatching { vault.read(it) } } }
        val (players, pin, chosen, taste) = saved
        var damaged = players.isFailure
        players.getOrNull()?.let { text ->
            try {
                config = JSONObject(text)
            } catch (_: JSONException) {
                damaged = true
            }
        }
        if (config.length() > 0) {
            pin.getOrNull()?.let {
                autoPin = false
                roomId = restoredPin(it, config)
            }
            if (listener.isEmpty()) chosen.getOrNull()?.let { listener = it }
        }
        if (profile.isEmpty()) taste.getOrNull()?.let { profile = it }
        when {
            damaged -> tell("Couldn’t read saved players. Connect them again to save new settings.")
            pin.isFailure || chosen.isFailure || taste.isFailure -> tell("Couldn’t read some saved preferences.")
        }
    }

    private suspend fun store(key: String, value: String?): Boolean = try {
        withContext(disk) { vault.save(key, value) }
        true
    } catch (stop: CancellationException) {
        throw stop
    } catch (_: Exception) {
        false
    }

    private fun persist(key: String, value: String?, failure: String) {
        viewModelScope.launch { if (!store(key, value)) tell(failure) }
    }

    fun saveProfile(text: String) {
        if (text == profile) return
        profile = text
        persist(PROFILE, text.ifBlank { null }, "Couldn’t save your listening preferences.")
    }

    fun selectListener(id: String) {
        if (id == listener || switching) return
        val request = connection.directListenerRequest(id)
        if (request == null) {
            applyListener(id)
        } else {
            launchCommand(false) {
                engine(request)
                applyListener(id)
                true
            }
        }
    }

    private fun applyListener(id: String) {
        director.reset()
        listener = id
        searchSeed = ""
        stopSteering()
        preview = emptyList()
        bumpEpoch()
        observeFeedback(room)
        persist(LISTENER, id.ifEmpty { null }, "Couldn’t save the selected listener.")
    }

    // ---- Lifecycle ----

    fun foreground() {
        if (foregrounded) return
        foregrounded = true
        director.cancel()
        viewModelScope.launch {
            restored.await()
            if (!foregrounded) return@launch
            if (running) {
                reconcile = true
                listen()
                readRooms()
                updateStatus()
            } else if (config.length() > 0 && !switching) {
                launchCommand(false) { running || config.length() == 0 || restart(config, save = false) }
            }
        }
    }

    /** Leave the player's queue alone. An idle set can be checked on return; do not finish a pick offscreen. */
    fun background() {
        if (!foregrounded) return
        foregrounded = false
        acknowledgements.currentSnackbarData?.dismiss()
        foregroundRevision++
        dropFeedback()
        if (observing || (performing && !previewing) || confirmation.isNotEmpty()) stopSteering()
        if (busy && commandScoped) abandon()
        director.cancel()
        models.suspendInference()
        poll?.cancel()
        reload?.cancel()
        statusTimer?.cancel()
        // A room read already in JNI must not become the foreground reconciliation sample.
        roomsApplied = ++roomsRequested
        resetVolume()
    }

    override fun onCleared() {
        foregrounded = false
        director.reset()
        models.close()
        // A cue or an earlier End can still be in JNI after viewModelScope was cancelled.
        val end = if (running) obj("op" to "cue", "action" to "end", "sequence" to ++sequence) else null
        engineLease = null
        sessionEngine.shutdown(engineOwner, end)
        super.onCleared()
    }

    fun discover(onComplete: (Boolean) -> Unit = {}) {
        launchCommand(false, onComplete) {
            servers = emptyList()
            servers = scanRoon()
            true
        }
    }

    /**
     * Start [settings] and save them. [server] is a discoverRoon row the listener just chose; its
     * address is used for this start only, and only when its id is the requested roonServerID.
     */
    fun connect(settings: JSONObject, server: JSONObject? = null, onComplete: (Boolean) -> Unit = {}) {
        val next = JSONObject(settings.toString()).apply {
            remove("journal")
            remove("listener")
        }
        launchCommand(false, onComplete) {
            restored.await()
            if (engineLease?.let(sessionEngine::owns) == true && running && sameJson(next, config)) {
                val saved = savePlayers(next)
                if (!saved) tell(UNSAVED)
                return@launchCommand saved
            }
            director.reset()
            restart(next, save = true, server = server)
        }
    }

    /** Forget the saved players (credentials first, so a failure leaves everything retryable) and stop. */
    fun disconnect(onComplete: (Boolean) -> Unit = {}) {
        launchCommand(false, onComplete) {
            restored.await()
            switching = true
            try {
                if (!store(PLAYERS, null)) {
                    log("Saved players couldn’t be removed")
                    tell("Couldn’t remove the saved player settings. Try again.")
                    return@launchCommand false
                }
                director.reset()
                if (stopSteering()) settled()
                halt()
                config = JSONObject()
                listener = ""
                roomId = ""
                autoPin = true
                val cleared = store(LISTENER, null) and store(PIN, null)
                val error = sessionEngine.stop(engineOwner)?.takeIf { it.has("error") }?.str("error").orEmpty()
                log(if (error.isEmpty()) "Players disconnected" else "Players didn’t stop cleanly")
                tell(error.ifEmpty { if (cleared) "" else "Disconnected. Couldn’t clear the saved room and listener." })
                error.isEmpty()
            } finally {
                switching = false
            }
        }
    }

    /** Bind the tap to the handshake shown on screen, never to a newer approval request. */
    internal fun useDirectRoon(directID: String, enabled: Boolean) {
        val direct = connection.directRoon() ?: return
        if (!running || connection.str("directID") != directID || direct.optedIn == enabled) return
        launchCommand(false) {
            val request = obj("op" to "useDirectRoon", "directID" to directID, "enabled" to enabled)
            if (enabled) request.put("listener", listener)
            engine(request)
            updateStatus()
            true
        }
    }

    fun retryApproval(onComplete: (Boolean) -> Unit = {}) {
        if (!running || connection.str("state") != "authorizing" || connection.directRoon()?.optedIn == true) {
            return onComplete(false)
        }
        launchCommand(false, onComplete) {
            engine(obj("op" to "retryRoonRegistration"))
            statusRevision++
            statusPending = false
            statusAgain = false
            connection = obj("state" to "connecting")
            updateStatus()
            true
        }
    }

    /** Reconnect saved players, or ask Roon for fresh rooms. A pending or live Roon is never restarted. */
    fun refresh(onComplete: (Boolean) -> Unit = {}) {
        director.cancel()
        launchCommand(false, onComplete) {
            restored.await()
            when {
                !running && config.length() == 0 -> {
                    tell("Connect your local players first.")
                    false
                }
                !running -> {
                    director.reset()
                    restart(config, save = false)
                }
                !config.optBoolean("roon") -> {
                    sampleRooms()
                    updateStatus()
                    if (rooms.isEmpty()) tell("No rooms found. Check your players and Wi-Fi.")
                    rooms.isNotEmpty()
                }
                else -> refreshRoon()
            }
        }
    }

    private suspend fun refreshRoon(): Boolean {
        val status = engine(obj("op" to "refreshRoon")) as? String
        if (status == "offline") {
            // A manual address retries by itself. Otherwise resolve the saved server's identity
            // before touching the other players: another Core on this network is not ours.
            val saved = config.str("roonServerID")
            if (saved.isEmpty() || config.str("roonHost").isNotEmpty()) {
                log("Roon Server unreachable")
                tell(UNREACHABLE)
                return false
            }
            val found = scanRoon()
            // Discovery takes seconds. An approval or reconnect that landed meanwhile must not be torn down.
            val state = try {
                (engine(obj("op" to "roonConnection")) as? JSONObject)?.str("state").orEmpty()
            } catch (stop: CancellationException) {
                throw stop
            } catch (_: Exception) {
                ""
            }
            if (state == "authorizing" || state == "connected") {
                sampleRooms()
                updateStatus()
                return true
            }
            val server = found.firstOrNull { it.str("id") == saved } ?: run {
                log("Roon Server unreachable; ${found.size} other servers found")
                tell(UNREACHABLE)
                return false
            }
            log("Saved Roon Server found again; reconnecting")
            director.reset()
            return restart(config, save = false, server = server)
        }
        sampleRooms()
        updateStatus()
        if (status == "updated" && rooms.none { it.str("id").startsWith("roon:") }) {
            tell("No Roon rooms found. Check Settings → Audio in Roon.")
            return false
        }
        return true
    }

    /** Start [next] in place of whatever runs. A rejected new configuration falls back to the saved one. */
    private suspend fun restart(next: JSONObject, save: Boolean, server: JSONObject? = null): Boolean {
        val previous = config
        switching = true
        resetVolume()
        try {
            if (stopSteering()) settled()
            halt()
            val status = try {
                boot(next, server)
            } catch (stop: CancellationException) {
                throw stop
            } catch (failure: Exception) {
                log("Players couldn’t start")
                if (!save || previous.length() == 0) throw failure
                val reason = describe(failure)
                val back = try {
                    boot(previous, null)
                } catch (stop: CancellationException) {
                    throw stop
                } catch (second: Exception) {
                    log("Previous player settings couldn’t start either")
                    tell("$reason Couldn’t reconnect using the previous settings: ${describe(second)}")
                    return false
                }
                log("Previous player settings restored")
                up(back)
                tell(
                    if (roonIssue.isEmpty()) "$reason Reconnected using the previous player settings."
                    else "$reason Previous player settings restored: $roonIssue",
                )
                return false
            }
            if (!sameRoon(next, previous)) listener = ""
            if (roomId.isNotEmpty() && !samePinSource(roomId, previous, next)) {
                roomId = ""
                autoPin = false
            }
            config = next
            val saved = !save || savePlayers(next)
            log(if (saved) "Players connected" else "Players connected; settings not saved")
            up(status)
            tell(if (saved) roonIssue else UNSAVED)
            return saved
        } finally {
            switching = false
        }
    }

    // Save the matching pin and listener before replacing the credentials on disk.
    private suspend fun savePlayers(settings: JSONObject): Boolean =
        (autoPin || store(PIN, savedPin(roomId, settings))) &&
            store(LISTENER, listener.ifEmpty { null }) && store(PLAYERS, settings.toString())

    private suspend fun boot(settings: JSONObject, server: JSONObject?): SessionEngine.Lease =
        sessionEngine.start(engineOwner, startOptions(settings, server))

    /** Forget everything observed from the engine that is (or is about to be) stopped. */
    private fun halt() {
        engineLease = null
        running = false
        life++
        statusRevision++
        listening = null
        poll?.cancel()
        reload?.cancel()
        statusTimer?.cancel()
        roomsPending = false
        roomsAgain = false
        statusPending = false
        statusAgain = false
        roomsError = ""
        roonIssue = ""
        rooms = emptyList()
        pinnedRow = null
        seekReadback = null
        connection = JSONObject()
        libraryStatus = "disabled"
        searchSeed = ""
        resetSteering()
        resetVolume()
        volumeRange = null
        volumeKey = ""
        seenTrack = null
        seenState = ""
        bumpEpoch()
    }

    private fun up(lease: SessionEngine.Lease) {
        if (!sessionEngine.owns(lease)) throw StaleRoom()
        engineLease = lease
        roonIssue = lease.status.str("roonIssue")
        if (roonIssue.isNotEmpty()) log("Roon unavailable at start")
        running = true
        switching = false
        positionSampleMillis = SystemClock.elapsedRealtime()
        bumpEpoch()
        listen()
        readRooms()
        updateStatus()
    }

    /** The engine went away under us. Refresh (or the next foreground) starts it again. */
    private fun lost() {
        log("Player engine stopped")
        director.reset()
        halt()
        tell("Local playback stopped. Refresh to reconnect.")
    }

    // ---- Projection ----

    fun pin(id: String) {
        if (id == roomId || switching || (id.isNotEmpty() && rooms.none { it.str("id") == id })) return
        choose(id)
        if (!busy) notice = ""
    }

    /** Pin [id]. The old room's set ends first; everything observed or chosen for it is dropped. */
    private fun choose(id: String) {
        relinquishRoom()
        roomId = id
        autoPin = false
        persist(PIN, savedPin(id, config), "Couldn’t save the pinned room.")
        readRooms()
    }

    /** Drop authority on a lost projection without forgetting which room the listener pinned. */
    private fun relinquishRoom() {
        acknowledgements.currentSnackbarData?.dismiss()
        stopSteering()
        director.reset()
        searchSeed = ""
        resetSteering()
        resetVolume()
        volumeRange = null
        volumeKey = ""
        seenTrack = null
        seenState = ""
        pinnedRow = null
        seekReadback = null
        positionSampleMillis = SystemClock.elapsedRealtime()
        bumpEpoch()
    }

    /** Rust reports zone and device changes; room contents are sampled while the app is on screen. */
    private fun listen() {
        if (!running || !foregrounded || listening?.isActive == true) return
        val mine = life
        listening = viewModelScope.launch {
            while (mine == life && foregrounded) {
                val changed = try {
                    engine(obj("op" to "changes")) == true
                } catch (stop: CancellationException) {
                    throw stop
                } catch (_: Exception) {
                    // A broken event channel must not become a busy loop.
                    if (mine == life && running) lost()
                    return@launch
                }
                if (mine != life || !foregrounded) return@launch
                if (changed) {
                    if (reload?.isActive != true) reload = viewModelScope.launch {
                        delay(ROOM_RELOAD_MS)
                        readRooms()
                    }
                    updateStatus()
                }
            }
        }
    }

    /** Never abandon a read for a newer one; one more read after it covers everything since. */
    private fun readRooms() {
        if (!running || !foregrounded) return
        if (roomsPending) {
            roomsAgain = true
            return
        }
        roomsPending = true
        roomsAgain = false
        poll?.cancel()
        val mine = life
        val requested = ++roomsRequested
        viewModelScope.launch {
            val result = roomList()
            if (mine != life) return@launch
            roomsPending = false
            deliver(result, requested)
            if (mine != life || !running) return@launch
            if (roomsAgain) readRooms()
            else if (foregrounded) poll = viewModelScope.launch {
                delay(ROOM_POLL_MS)
                readRooms()
            }
        }
    }

    /** A read whose result is published before this returns. */
    private suspend fun sampleRooms() {
        if (!running) return
        val mine = life
        val requested = ++roomsRequested
        val result = roomList()
        if (mine == life) deliver(result, requested)
    }

    private suspend fun roomList(): Result<JSONArray> = try {
        val data = engine(obj("op" to "rooms")) as? JSONArray
            ?: throw EngineFailure("The player engine returned an invalid room list.")
        Result.success(data)
    } catch (stop: CancellationException) {
        throw stop
    } catch (error: Exception) {
        Result.failure(error)
    }

    private fun deliver(result: Result<JSONArray>, requested: Long) {
        if (requested < roomsApplied) return
        roomsApplied = requested
        val array = result.getOrElse { return roomsFailed(it) }
        roomsError = ""
        val fresh = reuseRows(rooms, array.rows())
        if (autoPin && !switching && fresh.size == 1) {
            fresh[0].str("id").takeIf(String::isNotEmpty)?.let(::choose)
        }
        val after = roomId.takeIf(String::isNotEmpty)?.let { id -> fresh.firstOrNull { it.str("id") == id } }
        if (after == null) {
            if (pinnedRow != null) relinquishRoom()
        } else {
            val pending = seekReadback
            val sameTrack = pending?.track?.sameRecording(after.optJSONObject("current")) == true
            val force = pending != null && sameTrack && pending.arrived(requested, pinnedRow, after)
            if (force || !sameTrack) seekReadback = null
            if (force || after !== pinnedRow) {
                val now = SystemClock.elapsedRealtime()
                val at = if (force) now else sampleAnchor(pinnedRow, positionSampleMillis, after, now)
                if (at != positionSampleMillis) positionSampleMillis = at
                pinnedRow = after
            }
        }
        if (fresh !== rooms) rooms = fresh
        observeVolume(after, volumeSettlesAt != 0L && requested >= volumeSettlesAt)
        observeFeedback(after)
        observeRecording(after)
    }

    private fun roomsFailed(error: Throwable) {
        val text = describe(error)
        if (pinnedRow != null) relinquishRoom()
        if (rooms.isNotEmpty()) rooms = emptyList()
        if (text != roomsError) {
            roomsError = text
            log("Room list unavailable")
            tell(text)
        }
    }

    private fun updateStatus() {
        if (!running || switching || !foregrounded) return
        if (!config.optBoolean("roon")) {
            if (connection.length() > 0) connection = JSONObject()
            if (libraryStatus != "disabled") libraryStatus = "disabled"
            return
        }
        if (statusPending) {
            statusAgain = true
            return
        }
        statusPending = true
        val revision = statusRevision
        viewModelScope.launch {
            val info = try {
                engine(obj("op" to "roonConnection")) as? JSONObject ?: JSONObject()
            } catch (stop: CancellationException) {
                throw stop
            } catch (_: Exception) {
                obj("state" to "offline")
            }
            val library = try {
                engine(obj("op" to "libraryStatus")) as? String ?: "unavailable"
            } catch (stop: CancellationException) {
                throw stop
            } catch (_: Exception) {
                "unavailable"
            }
            if (revision != statusRevision) return@launch
            statusPending = false
            if (!sameJson(info, connection)) {
                if (info.str("state") != connection.str("state")) log("Roon: ${info.str("state").ifEmpty { "unknown" }}")
                connection = info
            }
            if (library != libraryStatus) {
                log("Roon library: $library")
                libraryStatus = library
                observeFeedback(room)
            }
            statusTimer?.cancel()
            // Approval and the library pairing can change before any room exists. Watch until settled.
            val settledNow = info.str("state") == "connected" && library != "connecting" && library != "pairing"
            if (!settledNow && foregrounded && roonIssue.isEmpty()) statusTimer = viewModelScope.launch {
                delay(STATUS_POLL_MS)
                updateStatus()
            }
            if (statusAgain) {
                statusAgain = false
                updateStatus()
            }
        }
    }

    private fun observeRecording(current: JSONObject?) {
        if (current == null || !foregrounded) return
        val track = current.optJSONObject("current")
        val state = current.str("state")
        val signal = steering(seenTrack, seenState, track, state, active || confirmation.isNotEmpty(), performing && !previewing)
        seenTrack = track
        seenState = state
        val again = reconcile
        reconcile = false
        when {
            signal == Steering.End -> if (stopSteering()) {
                log("DJ: playback paused or stopped; set ended")
                director.reset()
                val owned = scope
                viewModelScope.launch { settled()?.let { if (owned == scope) tell(it) } }
            }
            signal == Steering.Observe || again -> observe()
        }
    }

    // ---- The DJ set ----

    private val nativeSteering get() = active || observing || (performing && !previewing) || confirmation.isNotEmpty()
    private val steeringPending get() = nativeSteering || ending != null || writer != null || waitingWriter != null

    fun showPreview(tracks: List<JSONObject>) {
        if (director.working) director.cancel()
        preview = tracks
    }

    /**
     * One request to the shared Rust DJ for the pinned room: surprise, similar, reject, preview,
     * play, append, afterCurrent, accept, end. Tracks must be rows Rust returned for this room.
     */
    fun cue(
        action: String,
        tracks: List<JSONObject> = emptyList(),
        query: String = "",
        guard: Long? = null,
        requiredArtist: String? = null,
    ) {
        when (action) {
            "end" -> return end()
            "observe" -> return observe()
        }
        if (action !in CUES) return tell("That DJ action isn’t available.")
        val id = roomId
        if (id.isEmpty() || room == null) return tell("Choose a room first.")
        if (!running || !acceptsWrites) return tell("Connect your local players first.")
        if (busy) return tell("Wait for the current request to finish.")
        if (action != "preview" && transportPending) return tell("Wait for playback to respond.")
        if (action == "accept" && confirmation.isEmpty()) return
        if (tracks.any { !it.str("id").startsWith("$id|") }) return tell("Search again in the selected room.")
        if (director.working) director.cancel()
        val readOnly = action == "preview"
        val held = if (action == "accept") confirmation else ""
        val owned = scope
        val expected = epoch
        val turn = ++cueTurn
        val taste = director.effectiveCueProfile()
        val list = if (tracks.isEmpty()) null else JSONArray(tracks)
        performing = true
        previewing = readOnly
        log("DJ: $action${if (tracks.isEmpty()) "" else " · ${tracks.size} tracks"}")
        launchCommand(true) {
            try {
                if (!readOnly) {
                    // Wait for an end or an abandoned write: nothing may overtake it at the player.
                    settled()?.let { throw EngineFailure(it) }
                    if (owned != scope) return@launchCommand false
                    if (held.isNotEmpty() && held != confirmation) {
                        throw EngineFailure("The next track changed. Review the queue and try again.")
                    }
                    observing = false
                    observeAgain = false
                    confirmation = ""
                }
                val seq = if (readOnly) sequence else ++sequence
                val request = obj("op" to "cue", "action" to action, "room" to id, "sequence" to seq, "profile" to taste)
                list?.let { request.put("tracks", it) }
                if (query.isNotBlank()) request.put("query", query)
                if (guard != null) request.put("guard", guard)
                if (!requiredArtist.isNullOrBlank()) request.put("requiredArtist", requiredArtist)
                val reply = writeEngine(request, expected) as? JSONObject ?: JSONObject()
                if (owned != scope || (!readOnly && seq != sequence)) return@launchCommand false
                if (turn == cueTurn) {
                    performing = false
                    previewing = false
                }
                applyCue(reply, writes = !readOnly, observed = false, seq = seq)
                !interrupted(reply)
            } finally {
                if (turn == cueTurn && owned == scope) {
                    performing = false
                    previewing = false
                }
                if (owned == scope && !performing && !observing && observeAgain) {
                    observeAgain = false
                    observe()
                }
            }
        }
    }

    private fun interrupted(reply: JSONObject) = reply.optBoolean("interrupted") || reply.optBoolean("stale")

    private fun applyCue(reply: JSONObject, writes: Boolean, observed: Boolean, seq: Long) {
        if (interrupted(reply)) return
        if (writes) {
            val was = active
            active = reply.optBoolean("active")
            confirmation = reply.str("confirmation")
            if (was != active) log(if (active) "DJ: set running" else "DJ: set released")
            if (observed && was && !active) director.reset()
        }
        if (!writes) reply.optJSONArray("tracks")?.let { preview = it.rows() }
        // Stage names are fixed in Rust; details can hold titles and provider text, so they stay out.
        if (seq == sequence) for (step in reply.rows("trace")) log("DJ step: ${step.str("stage").substringBefore(" · ")}")
        if (observed && seq != sequence) return
        when (reply.str("receipt")) {
            "playing" -> Unit
            "queued" -> if (!observed) acknowledge("Added to queue")
            "finished" -> acknowledge("End of set. No more matches.")
            else -> reply.str("notice").takeIf(String::isNotBlank)?.let(::tell)
        }
    }

    /** A passive check of the running set. Rust refills, or lets go after someone else's change. */
    private fun observe() {
        if (roomId.isEmpty() || !running || switching || !foregrounded || ending != null) return
        if (performing || observing) {
            observeAgain = true
            return
        }
        if (!active || confirmation.isNotEmpty()) return
        observing = true
        val seq = ++sequence
        val owned = scope
        val expected = epoch
        val request = obj(
            "op" to "cue", "action" to "observe", "room" to roomId, "sequence" to seq,
            "profile" to director.effectiveCueProfile(),
        )
        viewModelScope.launch {
            val reply = try {
                writeEngine(request, expected) as? JSONObject ?: JSONObject()
            } catch (_: StaleRoom) {
                null
            } catch (stop: CancellationException) {
                throw stop
            } catch (error: Exception) {
                if (owned == scope && seq == sequence) tell(describe(error))
                null
            }
            if (owned != scope || seq != sequence) return@launch
            observing = false
            reply?.let { applyCue(it, writes = true, observed = true, seq = seq) }
            if (!performing && observeAgain) {
                observeAgain = false
                observe()
            }
        }
    }

    /** Send `end` for the pinned room once. Rust replies only after any write it had in flight. */
    private fun drainNative(announce: Boolean = false) {
        if (!running || ending != null || !nativeSteering) return
        active = false
        observing = false
        observeAgain = false
        if (!previewing) performing = false
        confirmation = ""
        val request = obj("op" to "cue", "action" to "end", "room" to roomId, "sequence" to ++sequence)
        val owned = scope
        val job = viewModelScope.async {
            val reply = try {
                engine(request) as? JSONObject
            } catch (stop: CancellationException) {
                throw stop
            } catch (error: Exception) {
                return@async describe(error)
            }
            if (reply != null && interrupted(reply)) return@async "Playback changed before the DJ could stop."
            if (announce && owned == scope) reply?.str("notice")?.let(::acknowledge)
            null
        }
        ending = job
        job.invokeOnCompletion { if (ending === job) ending = null }
    }

    /** Stop steering and release the UI from a cue or write it was waiting on. False when nothing was. */
    private fun stopSteering(announce: Boolean = false): Boolean {
        if (!steeringPending) return false
        val cancel = (performing && !previewing) ||
            (commandJob != null && (writer === commandJob || waitingWriter === commandJob))
        drainNative(announce)
        if (cancel) abandon()
        return true
    }

    /** Wait until the end and any earlier playback write have left the player. Returns the end's failure. */
    private suspend fun settled(): String? {
        val error = ending?.await()
        val self = currentCoroutineContext()[Job]
        writer?.takeIf { it !== self }?.join()
        return error
    }

    /**
     * Call inside a command before a playback write that isn't a cue (Library, HQPlayer). Ends the
     * set, waits until Rust confirms nothing more will be written, then marks this command as the
     * room's writer. Never advances the epoch; throws [StaleRoom] if it moved while waiting.
     */
    suspend fun drain() {
        val expected = currentCoroutineContext()[EpochScope]?.epoch ?: epoch
        val self = currentCoroutineContext()[Job]
        if (self != null && writer === self) return
        if (director.working) director.cancel()
        stopSteering()
        if (self != null && self === commandJob) waitingWriter = self
        try {
            settled()?.let { throw EngineFailure(it) }
            transportJob?.join()
            if (expected != epoch || !acceptsWrites) throw StaleRoom()
            if (self != null && self === commandJob) {
                writer = self
                self.invokeOnCompletion { if (writer === self) writer = null }
            }
        } finally {
            if (waitingWriter === self) waitingWriter = null
        }
    }

    /** End the set: no new picks, queued tracks stay. Also declines a pending confirmation. */
    fun end() {
        val drained = stopSteering(announce = true)
        director.reset()
        if (!drained) return
        log("DJ: end")
        val owned = scope
        viewModelScope.launch { settled()?.let { if (owned == scope) tell(it) } }
    }

    fun clearHistory(): Job? {
        if (!running) {
            tell("Connect your local players first.")
            return null
        }
        if (busy) {
            tell("Wait for the current request to finish.")
            return null
        }
        director.cancel()
        preview = emptyList()
        val expected = epoch
        return launchCommand(true) {
            drain()
            writeEngine(obj("op" to "clearJournal"), expected)
            log("Listening history cleared")
            acknowledge("Listening history cleared.")
            true
        }
    }

    private fun dropFeedback() {
        trackFeedback?.retire()
        trackFeedback = null
    }

    private fun observeFeedback(current: JSONObject?) {
        if (!acceptsWrites || current == null || current.str("state") == "stopped" ||
            current.optJSONObject("current")?.str("title").isNullOrBlank()
        ) return dropFeedback()
        if (trackFeedback?.matches(current, libraryStatus, listener) == true) return
        dropFeedback()
        val target = TrackFeedback(current, libraryStatus, listener)
        trackFeedback = target
        if (target.favorite != null) checkFavorite(target)
    }

    private fun checkFavorite(target: TrackFeedback) {
        val expected = epoch
        val visible = foregroundRevision
        launchRead {
            // A cancelled command can still be inside JNI when the app returns to the foreground.
            feedbackWrite?.join()
            target.check { request ->
                engine(request, expected) { target.active && acceptsWrites && visible == foregroundRevision }
            }
        }
    }

    internal fun feedback(target: TrackFeedback, shown: Favorite?, value: String) {
        if (busy || !acceptsWrites || trackFeedback !== target || target.favorite !== shown) return
        when (value) {
            "profile" -> return open(Page.Library)
            "retry" -> return checkFavorite(target)
        }
        val expected = epoch
        val visible = foregroundRevision
        val previous = feedbackWrite
        feedbackWrite = command {
            previous?.join()
            val message = target.vote(value) { request ->
                engine(request, expected) { target.active && acceptsWrites && visible == foregroundRevision }
            }
            feedbackRevision++
            tell(message)
        }
    }

    private fun resetSteering() {
        scope++
        active = false
        performing = false
        previewing = false
        observing = false
        observeAgain = false
        reconcile = false
        confirmation = ""
        preview = emptyList()
    }

    // ---- Transport ----

    /** Play, pause, next or previous. A running set or write is drained first, so these always interrupt. */
    fun transport(action: String) {
        if (action !in TRANSPORT) return
        val current = room ?: return tell("Choose a room first.")
        if (!running) return tell("Connect your local players first.")
        if ((action == "next" || action == "previous") && !current.optBoolean("canSkip")) {
            return tell("${current.str("name").ifBlank { "This room" }} can’t skip tracks.")
        }
        sendTransport(action, "Transport $action")
    }

    /** Seek within [track], which must still be the room's recording. */
    fun seek(track: JSONObject, seconds: Int) {
        val current = room ?: return
        if (!running || seconds < 0 || !current.optBoolean("canSeek")) return
        val playing = current.optJSONObject("current")
        if (playing == null || !track.sameRecording(playing)) return tell("The track changed. Check what’s playing and try again.")
        track.num("duration")?.let { if (it > 0 && seconds > it) return }
        val action = obj("seek" to obj("seconds" to seconds, "track" to recordingGuard(track)))
        sendTransport(action, "Seek", track, seconds)
    }

    private fun sendTransport(action: Any, label: String, track: JSONObject? = null, seconds: Int = 0) {
        if (transportPending || !acceptsWrites) return
        val id = roomId
        val drained = track == null && stopSteering()
        if (drained) director.reset() else director.cancel()
        transportPending = true
        val expected = epoch
        val visible = foregroundRevision
        val request = obj("op" to "control", "room" to id, "action" to action)
        val job = viewModelScope.launch(start = CoroutineStart.LAZY) {
            try {
                val error = if (drained) settled() else null
                if (expected != epoch) return@launch
                if (error != null) return@launch tell(error)
                writeEngine(request, expected, visible)
                if (track != null) seekReadback = SeekReadback(track, seconds, roomsRequested + 1)
                readRooms()
            } catch (stop: CancellationException) {
                throw stop
            } catch (error: Exception) {
                log("$label refused")
                if (expected == epoch) tell(describe(error))
            } finally {
                transportPending = false
                transportJob = null
            }
        }
        transportJob = job
        job.start()
    }

    // ---- Volume ----

    /** Step the pinned room's volume. Rapid steps are batched into one write at a time. */
    fun volume(steps: Int) {
        if (steps == 0 || !running || !acceptsWrites) return
        val current = room ?: return
        val range = VolumeRange.of(current) ?: return
        adopt(current, range)
        retarget(range, range.clamp((volumeTarget ?: range.value) + steps * range.step))
    }

    /** Head for an absolute level (a released slider). */
    fun level(value: Double) {
        if (!running || !acceptsWrites || !value.isFinite()) return
        val current = room ?: return
        val range = VolumeRange.of(current) ?: return
        adopt(current, range)
        retarget(range, range.snap(range.clamp(value)))
    }

    private fun adopt(room: JSONObject, range: VolumeRange) {
        val id = room.str("id")
        val known = volumeRange
        if (id != volumeKey || known == null || !known.sameOutput(range)) {
            resetVolume()
            volumeKey = id
        }
        volumeRange = range
    }

    private fun aim(value: Double?) {
        volumeTarget = value
        pendingLevel = value
    }

    private fun retarget(range: VolumeRange, value: Double) {
        if (value == (volumeTarget ?: range.value)) return
        if (volumeSent == null && range.reached(value)) {
            volumeDelay?.cancel()
            aim(null)
            return
        }
        aim(value)
        if (volumeSent == null && volumeDelay?.isActive != true) volumeDelay = viewModelScope.launch {
            delay(VOLUME_DEBOUNCE_MS)
            sendVolume()
        }
    }

    /** One relative write in flight, computed from a level the room has reported, never from a guess. */
    private fun sendVolume() {
        val goal = volumeTarget ?: return
        if (volumeSent != null || volumeWrite?.isActive == true) return
        val current = room ?: return resetVolume()
        val range = VolumeRange.of(current) ?: return resetVolume()
        if (current.str("id") != volumeKey) return resetVolume()
        val steps = range.steps(goal)
        if (steps == 0L) return aim(null)
        if (steps !in Int.MIN_VALUE..Int.MAX_VALUE) return failVolume("The requested volume change is outside the player’s range.")
        volumeFrom = range.value
        volumeExpected = range.after(steps)
        volumeSent = goal
        val token = volumeToken
        val request = obj("op" to "volume", "room" to volumeKey, "steps" to steps.toInt(), "expectedVolume" to range.value)
        range.output?.let { request.put("outputID", it) }
        volumeWrite = viewModelScope.launch {
            val failure = try {
                engine(request) { token == volumeToken && acceptsWrites }
                null
            } catch (_: StaleRoom) {
                null
            } catch (stop: CancellationException) {
                throw stop
            } catch (error: Exception) {
                describe(error)
            }
            if (volumeWrite === currentCoroutineContext()[Job]) volumeWrite = null
            if (token != volumeToken) {
                // A newer gesture waited behind this write.
                if (volumeTarget != null && volumeSent == null) sendVolume()
                return@launch
            }
            if (failure != null) return@launch failVolume(failure)
            volumeSettlesAt = roomsRequested + 1
            volumeReadback?.cancel()
            volumeReadback = viewModelScope.launch {
                delay(VOLUME_READBACK_MS)
                if (token == volumeToken && volumeSent != null) {
                    // Never send another relative write from a level the player never showed.
                    log("Volume change not confirmed")
                    resetVolume()
                    tell("Volume change not confirmed. Check the room level.")
                }
            }
            readRooms()
        }
    }

    private fun observeVolume(current: JSONObject?, readback: Boolean) {
        current ?: return
        val range = VolumeRange.of(current)
        if (range == null) {
            if (volumeTarget != null || volumeSent != null) resetVolume()
            volumeRange = null
            return
        }
        val known = volumeRange
        if (known != null && !known.sameOutput(range)) resetVolume()
        volumeRange = range
        if (current.str("id") != volumeKey) return
        val sent = volumeSent ?: return
        if (volumeWrite?.isActive == true || !readback) return
        if (!VolumeRange.confirms(volumeFrom, volumeExpected, range.value, range.step)) return
        volumeReadback?.cancel()
        volumeSettlesAt = 0
        volumeSent = null
        if (sent == volumeTarget) aim(null)
        else {
            volumeDelay?.cancel()
            volumeDelay = viewModelScope.launch {
                delay(VOLUME_DEBOUNCE_MS)
                sendVolume()
            }
        }
    }

    private fun failVolume(text: String) {
        log("Volume change refused")
        resetVolume()
        readRooms()
        tell("Volume change failed. $text")
    }

    private fun resetVolume() {
        volumeToken++
        volumeDelay?.cancel()
        volumeReadback?.cancel()
        volumeSent = null
        volumeSettlesAt = 0
        aim(null)
    }
}
