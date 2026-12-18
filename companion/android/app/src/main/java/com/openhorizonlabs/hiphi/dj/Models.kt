package com.openhorizonlabs.hiphi.dj

import android.app.ActivityManager
import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.google.mlkit.genai.common.DownloadStatus
import com.google.mlkit.genai.common.FeatureStatus
import com.google.mlkit.genai.common.GenAiException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.joinAll
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONException

/**
 * Hosts the one model option the listener chose. Every option is explicit: nothing falls back to another
 * option, and a remote option sends nothing until its key and its consent for the current address exist.
 * State is Compose-observable and changes on the main thread; requests run off it.
 */
class Models(context: Context, private val vault: Vault) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val nano = NanoRunner()
    private val gemma = GemmaRunner(context.applicationContext)
    private val requests = ModelRequests()
    private var nanoJob: Job? = null
    private var gemmaJob: Job? = null

    var choice by mutableStateOf(ModelChoice.Nano)
        private set
    var nanoState: NanoState by mutableStateOf(NanoState.Checking)
        private set
    var gemmaState: GemmaState by mutableStateOf(GemmaState.Missing)
        private set
    var gemmaLoading by mutableStateOf(false)
        private set
    var endpoint by mutableStateOf(Endpoint.OPENAI)
        private set
    var hasKey by mutableStateOf(false)
        private set
    var savingSettings by mutableStateOf(true)
        private set
    private var consents by mutableStateOf(emptySet<String>())

    /** A turn that has already received a reply can also reject it after a settings change. */
    var revision by mutableLongStateOf(0L)
        private set

    /** The last settings problem, such as a failed save. Empty when there is none. */
    var problem by mutableStateOf("")
        private set

    /** Total device memory, for the Gemma 4 guidance. */
    val memory: Long = (context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager)
        .let { manager -> ActivityManager.MemoryInfo().also(manager::getMemoryInfo).totalMem }

    // Keep the saved preference if device support changes. Never substitute another model.
    private var gemmaSupported by mutableStateOf(true)
    fun supports(option: ModelChoice): Boolean = when (option) {
        ModelChoice.Nano -> nanoState != NanoState.Unsupported
        ModelChoice.Gemma -> gemmaSupported
        ModelChoice.Luna, ModelChoice.Sol -> true
    }
    val label: String get() = if (supports(choice)) choice.label else "None selected"
    val available: Boolean get() = readiness().available
    val status: String get() = readiness().status

    init {
        scope.launch {
            try {
                val saved = withContext(Dispatchers.IO) {
                    val address = vault.read(ENDPOINT)
                    // Never fall back to another remote service if a stored address is invalid.
                    val target = if (address == null) Endpoint.OPENAI else Endpoint.parse(address)
                        ?: throw ModelFailure("The saved model service address was invalid. Choose a model again.")
                    SavedSettings(
                        ModelChoice.of(vault.read(CHOICE)), target,
                        !vault.read(Endpoint.credentialSlot(target)).isNullOrEmpty(),
                        vault.read(CONSENTS)?.let(::consentSet).orEmpty(),
                    )
                }
                choice = saved.choice
                endpoint = saved.endpoint
                hasKey = saved.hasKey
                consents = saved.consents
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                problem = (e as? ModelFailure)?.message ?: "Couldn’t read saved model settings. Choose a model again."
            } finally {
                savingSettings = false
            }
        }
        gemmaJob = scope.launch { gemmaState = withContext(Dispatchers.IO) { onDisk() } }
        refresh()
    }

    fun consented(option: ModelChoice): Boolean = consentKey(option, endpoint) in consents

    private fun readiness() = when {
        savingSettings -> Readiness(false, "Updating model settings…")
        choice == ModelChoice.Gemma && !gemmaSupported -> Readiness(false, "Gemma 4 isn’t available on this phone.")
        else -> readiness(choice, nanoState, gemmaState, gemmaLoading, hasKey, consented(choice), endpoint)
    }

    /**
     * Answers [prompt] with the chosen option. Throws [ModelFailure] with a message safe to show when the
     * option isn't ready, fails, or changes before the answer arrives.
     */
    suspend fun generate(prompt: String): String = withContext(Dispatchers.Main.immediate) {
        val ready = readiness()
        if (!ready.available) throw ModelFailure(ready.status)
        val picked = choice
        val target = endpoint
        requests.run(picked) {
            try {
                when (picked) {
                    ModelChoice.Nano -> try {
                        nano.generate(prompt)
                    } catch (e: GenAiException) {
                        val failure = nanoFailure(e.errorCode)
                        if (failure == NanoState.Unsupported) withContext(Dispatchers.Main.immediate) {
                            nanoState = failure
                        }
                        throw ModelFailure(failure.text)
                    }
                    ModelChoice.Gemma -> try {
                        gemma.generate(prompt) { busy ->
                            withContext(Dispatchers.Main.immediate + NonCancellable) { gemmaLoading = busy }
                        }
                    } catch (_: LinkageError) {
                        withContext(Dispatchers.Main.immediate) { gemmaSupported = false }
                        throw ModelFailure("Gemma 4 isn’t available on this phone.")
                    }
                    ModelChoice.Luna, ModelChoice.Sol -> {
                        val key = vault.read(Endpoint.credentialSlot(target))?.takeIf(String::isNotEmpty)
                            ?: throw ModelFailure("Add an API key for ${Endpoint.host(target)}.")
                        ensureActive() // The settings or lifecycle may have changed while Keystore was blocked.
                        RemoteRunner.generate(picked, target, key, prompt)
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: ModelFailure) {
                throw e
            } catch (_: Exception) {
                // Library messages can carry paths or provider text; show a plain one instead.
                throw ModelFailure("${picked.label} couldn’t answer. Try again.")
            }
        }
    }

    fun select(option: ModelChoice) {
        if (option == choice || savingSettings) return
        val previous = choice
        updateSettings("Couldn’t save the model choice.", "The model changed. Ask again.",
            write = { vault.save(CHOICE, option.key) },
            apply = {
                choice = option
                if (previous == ModelChoice.Gemma) scope.launch { gemma.release() }
                refresh()
            },
        )
    }

    fun refresh() {
        if (nanoJob?.isCompleted == false) return
        nanoJob = scope.launch {
            try {
                when (withContext(Dispatchers.IO) { nano.status() }) {
                    FeatureStatus.AVAILABLE -> nanoState = NanoState.Ready
                    FeatureStatus.DOWNLOADABLE -> nanoState = NanoState.Downloadable
                    FeatureStatus.DOWNLOADING -> NanoState.AndroidDownloading
                    else -> nanoState = NanoState.Unsupported
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: GenAiException) {
                nanoState = nanoFailure(e.errorCode)
            } catch (_: Exception) {
                nanoState = NanoState.Problem("Couldn’t check Gemini Nano. Try again.")
            }
        }
    }

    /** Asks Android to download Gemini Nano and follows its progress. Android may finish it later on its own. */
    fun downloadNano() {
        if (nanoJob?.isCompleted == false || nanoState != NanoState.Downloadable) return
        nanoJob = scope.launch { followNanoDownload() }
    }

    private suspend fun followNanoDownload() {
        nanoState = NanoState.Downloading(0, 0)
        var total = 0L
        try {
            withContext(Dispatchers.IO) { nano.download() }.flowOn(Dispatchers.IO).collect { step ->
                when (step) {
                    is DownloadStatus.DownloadStarted -> {
                        total = step.bytesToDownload
                        nanoState = NanoState.Downloading(0, total)
                    }
                    is DownloadStatus.DownloadProgress -> nanoState = NanoState.Downloading(step.totalBytesDownloaded, total)
                    is DownloadStatus.DownloadCompleted -> nanoState = NanoState.Ready
                    is DownloadStatus.DownloadFailed -> nanoState = nanoFailure(step.e.errorCode)
                }
            }
            if (nanoState is NanoState.Downloading) {
                nanoState = NanoState.Problem("Android stopped reporting the Gemini Nano download. Check again.")
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: GenAiException) {
            nanoState = nanoFailure(e.errorCode)
        } catch (_: Exception) {
            nanoState = NanoState.Problem("Gemini Nano couldn’t download. Try again later.")
        }
    }

    /** Downloads Gemma 4 only when the listener asks, continuing a paused download. */
    fun downloadGemma() {
        if (gemmaJob?.isCompleted == false || gemmaState == GemmaState.Installed) return
        gemmaState = GemmaState.Downloading((gemmaState as? GemmaState.Paused)?.bytes ?: 0)
        gemmaJob = scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                gemma.download { bytes, verifying ->
                    withContext(Dispatchers.Main.immediate) {
                        gemmaState = if (verifying) GemmaState.Verifying else GemmaState.Downloading(bytes)
                    }
                }
                gemmaState = GemmaState.Installed
            } catch (e: CancellationException) {
                val disk = withContext(Dispatchers.IO + NonCancellable) { onDisk() }
                if (gemmaState != GemmaState.Removing) gemmaState = disk
                throw e
            } catch (e: Exception) {
                gemmaState = GemmaState.Problem(
                    (e as? ModelFailure)?.message ?: "Gemma 4 couldn’t download. Try again.",
                    withContext(Dispatchers.IO) { gemma.partial() },
                )
            }
        }
    }

    /** Stops the Gemma 4 download and keeps what arrived so it can continue. */
    fun pauseGemma() {
        if (gemmaState is GemmaState.Downloading) gemmaJob?.cancel()
    }

    fun removeGemma() {
        if (gemmaState == GemmaState.Removing) return
        val download = gemmaJob
        gemmaState = GemmaState.Removing
        download?.cancel()
        if (choice == ModelChoice.Gemma) revision++
        requests.stop("Gemma 4 was removed.") { it == ModelChoice.Gemma }
        // Holding the job slot keeps a new download from starting while files are deleted.
        gemmaJob = scope.launch {
            download?.join()
            try {
                gemma.remove()
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                problem = "Couldn’t remove Gemma 4. Try again."
            }
            gemmaState = withContext(Dispatchers.IO) { onDisk() }
        }
    }

    fun saveKey(address: String, text: String) {
        if (savingSettings || address != endpoint) return
        val key = text.trim()
        if (key.isEmpty() || key.any { it !in '!'..'~' }) {
            problem = "Paste the whole API key without spaces."
            return
        }
        updateSettings("Couldn’t save the API key.", "The API key changed. Ask again.", remote = true,
            write = { vault.save(Endpoint.credentialSlot(address), key) },
            apply = { hasKey = true },
        )
    }

    fun removeKey(address: String) {
        if (savingSettings || address != endpoint) return
        // Stop using the key immediately, even if encrypted storage fails.
        hasKey = false
        updateSettings("Couldn’t remove the saved API key from this phone.", "The API key was removed.", remote = true,
            write = { vault.save(Endpoint.credentialSlot(address), null) },
            apply = {},
        )
    }

    /** Uses another HTTPS service without carrying keys or consent to a different address. */
    fun useEndpoint(text: String, onSaved: () -> Unit = {}) {
        if (savingSettings) return
        val base = Endpoint.parse(text)
        if (base == null) {
            problem = "Enter an https:// address without a password, query or fragment."
            return
        }
        if (base == endpoint) {
            onSaved()
            return
        }
        updateSettings("Couldn’t save the service address.", "The service address changed. Ask again.", remote = true,
            write = {
                val newHasKey = !vault.read(Endpoint.credentialSlot(base)).isNullOrEmpty()
                vault.save(ENDPOINT, base.takeIf { it != Endpoint.OPENAI })
                newHasKey
            },
            apply = { stored ->
                endpoint = base
                hasKey = stored
                onSaved()
            },
        )
    }

    fun consent(option: ModelChoice, address: String, allowed: Boolean) {
        if (savingSettings || address != endpoint || option != choice) return
        val key = consentKey(option, address)
        val next = if (allowed) consents + key else consents - key
        if (next == consents) return
        // Withdrawal takes effect before writing and stays effective if the save fails.
        if (!allowed) consents = next
        val failure = if (allowed) "Couldn’t save your permission to send requests."
            else "Sending is off now, but HiPhi couldn’t save that change for next time."
        updateSettings(failure, "Your permission to send requests changed. Ask again.", remote = true,
            write = { vault.save(CONSENTS, JSONArray(next.toList()).toString()) },
            apply = { consents = next },
        )
    }

    /** Stops on-device and remote answers and unloads Gemma 4, e.g. when HiPhi leaves the screen. */
    fun suspendInference() {
        revision++
        requests.stop("HiPhi stopped the request when it left the screen. Ask again.")
        scope.launch { gemma.release() }
    }

    fun close() {
        revision++
        val stopped = requests.close()
        scope.cancel()
        CoroutineScope(Dispatchers.IO).launch {
            stopped.joinAll()
            scope.coroutineContext[Job]?.join()
            try {
                gemma.release()
            } finally {
                nano.close()
            }
        }
    }

    private fun onDisk(): GemmaState {
        if (gemma.installed()) return GemmaState.Installed
        val bytes = gemma.partial()
        return if (bytes > 0) GemmaState.Paused(bytes) else GemmaState.Missing
    }

    private fun <T> updateSettings(
        failure: String,
        interruption: String,
        remote: Boolean = false,
        write: () -> T,
        apply: (T) -> Unit,
    ) {
        savingSettings = true
        if (!remote || choice.remote) revision++
        requests.stop(interruption) { !remote || it.remote }
        scope.launch {
            try {
                val saved = withContext(Dispatchers.IO) { write() }
                problem = ""
                apply(saved)
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                problem = failure
            } finally {
                savingSettings = false
            }
        }
    }

    private fun consentSet(text: String): Set<String> = try {
        val list = JSONArray(text)
        (0 until list.length()).mapNotNull { list.opt(it) as? String }.toSet()
    } catch (_: JSONException) {
        emptySet()
    }

    private data class SavedSettings(val choice: ModelChoice, val endpoint: String, val hasKey: Boolean, val consents: Set<String>)

    private companion object {
        const val CHOICE = "model.choice"
        const val ENDPOINT = "model.endpoint"
        const val CONSENTS = "model.consents"
    }
}
