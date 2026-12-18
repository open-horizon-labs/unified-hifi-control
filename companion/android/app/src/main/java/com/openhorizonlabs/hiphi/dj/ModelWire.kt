package com.openhorizonlabs.hiphi.dj

import com.google.mlkit.genai.common.GenAiException
import com.google.mlkit.genai.prompt.Candidate
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.supervisorScope
import kotlinx.coroutines.withContext
import org.json.JSONException
import org.json.JSONObject
import java.net.URI
import java.net.URISyntaxException
import java.security.MessageDigest
import java.util.Locale

/** The four model options. Only the remote ones carry an API model name. */
enum class ModelChoice(val key: String, val label: String, val remoteModel: String?, val effort: String?) {
    Nano("nano", "Gemini Nano", null, null),
    Gemma("gemma", "Gemma 4", null, null),
    Luna("luna", "GPT-6 Luna", "gpt-6-luna", "low"),
    Sol("sol", "GPT-6.2 Sol", "gpt-6.2-sol", "medium");

    val remote: Boolean get() = remoteModel != null

    companion object {
        /** Unknown or missing saved choices start from the on-device default, never a remote one. */
        fun of(key: String?): ModelChoice = entries.firstOrNull { it.key == key } ?: Nano
    }
}

/** A failure whose message is safe to show: no keys, prompts, paths or provider bodies. */
class ModelFailure(message: String) : Exception(message)

sealed interface NanoState {
    data object Checking : NanoState
    sealed interface Failure : NanoState { val text: String }
    data object Unsupported : Failure { override val text = "Gemini Nano isn’t available on this phone." }
    data object Downloadable : NanoState
    data object AndroidDownloading : NanoState
    data class Downloading(val done: Long, val total: Long) : NanoState
    data object Ready : NanoState
    data class Problem(override val text: String) : Failure
}

sealed interface GemmaState {
    data object Missing : GemmaState
    data class Paused(val bytes: Long) : GemmaState
    data class Downloading(val bytes: Long) : GemmaState
    data object Verifying : GemmaState
    data object Removing : GemmaState
    data object Installed : GemmaState
    data class Problem(val text: String, val bytes: Long) : GemmaState
}

data class Readiness(val available: Boolean, val status: String)

/** Whether a request can start with the selected option. Nothing here falls back to another option. */
fun readiness(
    choice: ModelChoice,
    nano: NanoState,
    gemma: GemmaState,
    gemmaLoading: Boolean,
    hasKey: Boolean,
    consented: Boolean,
    endpoint: String,
): Readiness = when (choice) {
    ModelChoice.Nano -> when (nano) {
        NanoState.Ready -> Readiness(true, "Gemini Nano runs on this phone.")
        NanoState.Checking -> Readiness(false, "Checking Gemini Nano…")
        NanoState.Downloadable -> Readiness(false, "Gemini Nano needs a one-time download.")
        NanoState.AndroidDownloading -> Readiness(false, "Android is downloading Gemini Nano…")
        is NanoState.Downloading -> Readiness(false, "Downloading Gemini Nano…" + percent(nano.done, nano.total))
        is NanoState.Failure -> Readiness(false, nano.text)
    }
    ModelChoice.Gemma -> when (gemma) {
        GemmaState.Installed -> Readiness(true, if (gemmaLoading) "Loading Gemma 4…" else "Gemma 4 is downloaded for on-device use.")
        GemmaState.Missing -> Readiness(false, "Download Gemma 4 (${gigabytes(GemmaAsset.SIZE)}) to use it on this phone.")
        is GemmaState.Paused -> Readiness(false, "Gemma 4 download paused at ${gigabytes(gemma.bytes)} of ${gigabytes(GemmaAsset.SIZE)}.")
        is GemmaState.Downloading -> Readiness(false, "Downloading Gemma 4… ${gigabytes(gemma.bytes)} of ${gigabytes(GemmaAsset.SIZE)}")
        GemmaState.Verifying -> Readiness(false, "Checking the Gemma 4 download…")
        GemmaState.Removing -> Readiness(false, "Removing Gemma 4…")
        is GemmaState.Problem -> Readiness(false, gemma.text)
    }
    ModelChoice.Luna, ModelChoice.Sol -> when {
        !hasKey -> Readiness(false, "Add an API key for ${Endpoint.host(endpoint)}.")
        !consented -> Readiness(false, "Allow ${choice.label} to send requests to ${Endpoint.host(endpoint)}.")
        else -> Readiness(true, "${choice.label} through ${Endpoint.host(endpoint)}.")
    }
}

/** Remote consent belongs to one option and one exact service address. */
fun consentKey(choice: ModelChoice, endpoint: String): String = "${choice.key}|$endpoint"

object Endpoint {
    const val OPENAI = "https://api.openai.com/v1"

    /** A normalized HTTPS base URL, or null. Credentials, queries and fragments are refused. */
    fun parse(text: String): String? {
        val trimmed = text.trim().trimEnd('/').removeSuffix("/responses").trimEnd('/')
        val uri = try { URI(trimmed) } catch (_: URISyntaxException) { return null }
        if (!uri.isAbsolute || !uri.scheme.equals("https", ignoreCase = true)) return null
        if (uri.rawUserInfo != null || uri.rawQuery != null || uri.rawFragment != null) return null
        val host = uri.host?.lowercase(Locale.ROOT)?.takeIf { it.isNotEmpty() } ?: return null
        if (uri.port != -1 && uri.port !in 1..65535) return null
        val port = if (uri.port == -1 || uri.port == 443) "" else ":${uri.port}"
        val path = uri.rawPath.orEmpty()
        if (path.endsWith("/responses") || uri.path.split('/').any { it == "." || it == ".." }) return null
        if (host == "api.openai.com" && port.isEmpty() && path.isEmpty()) return OPENAI
        return "https://$host$port$path"
    }

    fun host(base: String): String = URI(base).let { if (it.port == -1) it.host else "${it.host}:${it.port}" }

    fun responses(base: String): String = "$base/responses"

    // The exact service path matters, even when two services share one host.
    fun credentialSlot(base: String): String = "model.api-key." +
        GemmaAsset.hex(MessageDigest.getInstance("SHA-256").digest(base.toByteArray()))
}

/** OpenAI Responses API request and reply handling. Provider text never reaches errors. */
object Responses {
    fun request(choice: ModelChoice, prompt: String, endpoint: String): JSONObject = JSONObject()
        .put("model", choice.remoteModel)
        .put("input", prompt)
        .put("store", false)
        .apply {
            // Don't require the optional reasoning control from compatible services.
            if (endpoint == Endpoint.OPENAI) put("reasoning", JSONObject().put("effort", choice.effort))
        }

    fun text(body: String, label: String): String {
        val reply = try { JSONObject(body) } catch (_: JSONException) {
            throw ModelFailure("$label sent a reply HiPhi couldn’t read.")
        }
        if (reply.has("error") && !reply.isNull("error")) throw ModelFailure("$label couldn’t answer. Try again.")
        when (reply.opt("status")) {
            null, JSONObject.NULL, "completed" -> Unit
            "incomplete" -> throw ModelFailure(
                when (reply.optJSONObject("incomplete_details")?.optString("reason")) {
                    "max_output_tokens" -> "$label ran out of room for the answer. Try a shorter request."
                    "content_filter" -> "$label declined this request."
                    else -> "$label stopped before finishing. Try again."
                },
            )
            "queued", "in_progress" -> throw ModelFailure("$label didn’t finish the answer. Try again.")
            else -> throw ModelFailure("$label couldn’t answer. Try again.")
        }
        val text = StringBuilder()
        for (message in reply.optJSONArray("output").rows()) {
            if (message.optString("type") != "message") continue
            for (part in message.optJSONArray("content").rows()) {
                when (part.optString("type")) {
                    "output_text" -> (part.opt("text") as? String)?.let { text.append(it) }
                    "refusal" -> throw ModelFailure("$label declined this request.")
                }
            }
        }
        if (text.isBlank()) (reply.opt("output_text") as? String)?.let { text.append(it) }
        return text.toString().trim().ifEmpty { throw ModelFailure("$label returned no answer.") }
    }

    fun problem(code: Int, label: String): String = when (code) {
        in 300..399 -> "The model service redirected the request. Check its address in Model settings."
        400 -> "The model service rejected this request."
        401 -> "The API key was rejected. Check it in Model settings."
        403 -> "This API key can’t use $label."
        404 -> "This service doesn’t offer $label."
        408, 504 -> "$label took too long. Try again."
        413 -> "This request is too long for $label."
        429 -> "$label is rate-limited or out of credit. Try again later."
        in 500..599 -> "The model service had a problem. Try again."
        else -> "The model service returned error $code."
    }
}

/** Gemma 4 E2B for LiteRT-LM, pinned to one verified revision. */
object GemmaAsset {
    const val URL = "https://huggingface.co/litert-community/gemma-4-E2B-it-litert-lm/resolve/" +
        "c6a1202a829ddd234650c1adaebfa7215c935c8b/gemma-4-E2B-it.litertlm"
    const val SIZE = 2_481_831_936L
    const val SHA256 = "3bbd6af6e175fec302cf1a0ebbbf13a0dd15a446215e20abec980042d9f27415"
    const val FILE = "gemma-4-E2B-it.litertlm"

    sealed interface Start {
        data object Fresh : Start
        data object Continue : Start
        data class Refused(val code: Int) : Start
    }

    /** How to treat a reply to a request for bytes from [offset] onward. */
    fun start(offset: Long, code: Int, contentRange: String?): Start = when {
        code == 200 -> Start.Fresh
        code == 206 && offset in 1L until SIZE && fullRemainder(offset, contentRange) -> Start.Continue
        else -> Start.Refused(code)
    }

    private val range = Regex("""bytes (\d+)-(\d+)/(\d+|\*)""")

    private fun fullRemainder(offset: Long, header: String?): Boolean {
        val match = range.matchEntire(header?.trim() ?: return false) ?: return false
        val (first, last, total) = match.destructured
        return first.toLongOrNull() == offset && last.toLongOrNull() == SIZE - 1 &&
            (total == "*" || total.toLongOrNull() == SIZE)
    }

    fun hex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it.toInt() and 0xff) }
}

internal fun gemmaContextOverflow(message: String?): Boolean {
    val text = message?.lowercase(Locale.ROOT) ?: return false
    return "max_num_tokens" in text || "maximum number of tokens" in text || "context length" in text ||
        ("token" in text && ("capacity" in text || "too long" in text || "exceed" in text))
}

internal fun nanoAnswer(text: String?, finishReason: Int?): String {
    when (finishReason) {
        null, Candidate.FinishReason.STOP -> Unit
        Candidate.FinishReason.MAX_TOKENS -> throw ModelFailure("Gemini Nano ran out of room for the answer. Try a shorter request.")
        else -> throw ModelFailure("Gemini Nano stopped before finishing. Try again.")
    }
    return text?.trim().orEmpty().ifEmpty { throw ModelFailure("Gemini Nano returned no answer.") }
}

/** Only unsupported devices lose the option. Recoverable failures keep their retry action. */
internal fun nanoFailure(code: Int): NanoState.Failure {
    val message = when (code) {
        GenAiException.ErrorCode.NOT_AVAILABLE, GenAiException.ErrorCode.NOT_SUPPORTED,
        GenAiException.ErrorCode.FEATURE_NOT_FOUND -> return NanoState.Unsupported
        GenAiException.ErrorCode.REQUEST_TOO_LARGE -> "This request is too long for Gemini Nano. Try a shorter one."
        GenAiException.ErrorCode.BUSY, GenAiException.ErrorCode.PER_APP_BATTERY_USE_QUOTA_EXCEEDED ->
            "Gemini Nano is busy. Try again in a moment."
        GenAiException.ErrorCode.BACKGROUND_USE_BLOCKED -> "Gemini Nano works only while HiPhi is open."
        GenAiException.ErrorCode.NOT_ENOUGH_DISK_SPACE -> "Free some storage so Android can download Gemini Nano."
        GenAiException.ErrorCode.NEEDS_SYSTEM_UPDATE, GenAiException.ErrorCode.AICORE_INCOMPATIBLE ->
            "Update Android and Google AICore to use Gemini Nano."
        GenAiException.ErrorCode.CANCELLED -> "Gemini Nano stopped. Try again."
        else -> "Gemini Nano couldn’t answer. Try again."
    }
    return NanoState.Problem(message)
}

/** Main-confined ownership of every request, including its credential lookup and reply delivery. */
internal class ModelRequests {
    private class Request(val choice: ModelChoice) {
        var reason: String? = null
    }

    private val pending = mutableMapOf<Deferred<String>, Request>()
    private var closed = false

    suspend fun run(choice: ModelChoice, block: suspend CoroutineScope.() -> String): String = supervisorScope {
        if (closed) throw ModelFailure("HiPhi closed.")
        val request = Request(choice)
        val work = async(Dispatchers.IO, start = CoroutineStart.LAZY, block = block)
        pending[work] = request
        try {
            val reply = try {
                work.await()
            } catch (e: Exception) {
                ensureActive()
                request.reason?.let { throw ModelFailure(it) }
                if (e is CancellationException) throw ModelFailure("${choice.label} stopped. Try again.")
                throw e
            }
            request.reason?.let { throw ModelFailure(it) } // It may have finished just before stop().
            reply
        } finally {
            // Keep a cancelled worker visible to close() until it has finished releasing native resources.
            if (!work.isCompleted) withContext(NonCancellable) { work.join() }
            pending.remove(work)
        }
    }

    fun stop(reason: String, matches: (ModelChoice) -> Boolean = { true }) {
        // Mark all waits before cancellation can resume their owners.
        val interrupted = pending.filterValues { it.reason == null && matches(it.choice) }
        interrupted.values.forEach { it.reason = reason }
        interrupted.keys.forEach { it.cancel() }
    }

    fun close(): List<Job> {
        closed = true
        val stopped = pending.keys.toList()
        stop("HiPhi closed.")
        return stopped
    }
}

/**
 * Runs a blocking call on IO and calls [cancel] from the waiting coroutine if the caller is cancelled,
 * so a native generation or socket read is interrupted instead of finishing unseen.
 */
internal suspend fun <T> blocking(cancel: () -> Unit, block: suspend CoroutineScope.() -> T): T = supervisorScope {
    val work = async(Dispatchers.IO) {
        ensureActive()
        block()
    }
    try {
        work.await()
    } catch (e: CancellationException) {
        // Still running means the caller went away; a finished call has nothing left to interrupt.
        if (!work.isCompleted) withContext(Dispatchers.IO + NonCancellable) { cancel() }
        throw e
    }
}

fun gigabytes(bytes: Long): String = String.format(Locale.getDefault(), "%.1f GB", bytes / 1_000_000_000.0)

private fun percent(done: Long, total: Long): String =
    if (total > 0) " ${(done * 100 / total).coerceIn(0, 100)}%" else ""
