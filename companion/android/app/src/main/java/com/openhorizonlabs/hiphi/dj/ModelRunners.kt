package com.openhorizonlabs.hiphi.dj

import android.content.Context
import com.google.ai.edge.litertlm.Backend
import com.google.ai.edge.litertlm.Content
import com.google.ai.edge.litertlm.ConversationConfig
import com.google.ai.edge.litertlm.Engine
import com.google.ai.edge.litertlm.EngineConfig
import com.google.ai.edge.litertlm.Message
import com.google.ai.edge.litertlm.SamplerConfig
import com.google.mlkit.genai.common.DownloadStatus
import com.google.mlkit.genai.common.GenAiException
import com.google.mlkit.genai.prompt.Generation
import com.google.mlkit.genai.prompt.GenerativeModel
import com.google.mlkit.genai.prompt.TextPart
import com.google.mlkit.genai.prompt.generateContentRequest
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.net.HttpURLConnection
import java.net.SocketTimeoutException
import java.net.URL
import java.net.UnknownHostException
import java.security.MessageDigest
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLException

/** Gemini Nano through ML Kit GenAI Prompt API and Android AICore. */
internal class NanoRunner {
    private val client: Lazy<GenerativeModel> = lazy { Generation.getClient() }

    suspend fun status(): Int = client.value.checkStatus()

    fun download(): Flow<DownloadStatus> = client.value.download()

    suspend fun generate(prompt: String): String {
        val reply = try {
            client.value.generateContent(generateContentRequest(TextPart(prompt)) { temperature = 0.2f })
        } catch (e: GenAiException) {
            throw ModelFailure(nanoProblem(e.errorCode))
        }
        val candidate = reply.candidates.firstOrNull()
        return nanoAnswer(candidate?.text, candidate?.finishReason)
    }

    fun close() {
        if (client.isInitialized()) client.value.close()
    }
}

/** Gemma 4 on the CPU through LiteRT-LM. One generation at a time; the engine stays loaded until released. */
internal class GemmaRunner(context: Context) {
    private val dir = File(context.noBackupFilesDir, "models")
    private val file = File(dir, GemmaAsset.FILE)
    private val part = File(dir, GemmaAsset.FILE + ".part")
    private val cache = File(context.cacheDir, "gemma")
    private val lock = Mutex()
    private var engine: Engine? = null

    /** Only a verified download is ever renamed into place, so its size identifies it. */
    fun installed(): Boolean = file.length() == GemmaAsset.SIZE

    fun partial(): Long = part.length()

    suspend fun generate(prompt: String, loading: suspend (Boolean) -> Unit): String = lock.withLock {
        val reply = try {
            val ready = engine ?: load(loading)
            currentCoroutineContext().ensureActive()
            val config = ConversationConfig(samplerConfig = SamplerConfig(topK = 40, topP = 0.95, temperature = 0.3))
            ready.createConversation(config).use { conversation ->
                blocking(cancel = { conversation.cancelProcess() }) { conversation.sendMessage(prompt) }
            }
        } catch (e: ModelFailure) {
            throw e
        } catch (e: CancellationException) {
            throw e
        } catch (_: LinkageError) {
            throw ModelFailure("Gemma 4’s runtime isn’t available on this phone. Choose another model.")
        } catch (e: Exception) {
            // LiteRT reports context exhaustion as text, which may also quote the prompt.
            if (gemmaContextOverflow(e.message)) throw ModelFailure("This request is too long for Gemma 4. Try a shorter one.")
            throw ModelFailure("Gemma 4 couldn’t answer. Try again.")
        }
        reply.text().trim().ifEmpty { throw ModelFailure("Gemma 4 returned no answer.") }
    }

    private suspend fun load(loading: suspend (Boolean) -> Unit): Engine {
        if (!installed()) throw ModelFailure("Download Gemma 4 first.")
        try {
            loading(true)
            currentCoroutineContext().ensureActive()
            cache.mkdirs()
            val created = Engine(
                EngineConfig(modelPath = file.path, backend = Backend.CPU(), maxNumTokens = CONTEXT_TOKENS, cacheDir = cache.path),
            )
            try {
                created.initialize()
                currentCoroutineContext().ensureActive()
            } catch (e: Exception) {
                runCatching { created.close() }
                if (e is CancellationException) throw e
                throw ModelFailure("Gemma 4 couldn’t start. Close other apps to free memory, then try again.")
            }
            engine = created
            return created
        } finally {
            loading(false)
        }
    }

    suspend fun release() = lock.withLock { unload() }

    private suspend fun unload() {
        val loaded = engine ?: return
        engine = null
        withContext(Dispatchers.IO + NonCancellable) { loaded.close() }
    }

    suspend fun remove(): Unit = lock.withLock {
        unload()
        withContext(Dispatchers.IO) {
            val modelRemoved = !file.exists() || file.delete()
            val partialRemoved = !part.exists() || part.delete()
            if (!cache.deleteRecursively() || !modelRemoved || !partialRemoved) throw IOException()
        }
    }

    /**
     * Downloads to a partial file, continuing an earlier one when the server allows it, and moves it into
     * place only after the size and SHA-256 match. [progress] gets bytes on disk and whether it is verifying.
     */
    suspend fun download(progress: suspend (Long, Boolean) -> Unit) = withContext(Dispatchers.IO) {
        dir.mkdirs()
        val digest = MessageDigest.getInstance("SHA-256")
        var have = part.length()
        if (have > GemmaAsset.SIZE) {
            part.delete()
            have = 0
        }
        val short = GemmaAsset.SIZE - have - dir.usableSpace
        if (short > 0) throw ModelFailure("Free ${gigabytes(short)} more storage to download Gemma 4.")
        if (have > 0) {
            progress(have, false)
            FileInputStream(part).use { input ->
                val buffer = ByteArray(CHUNK)
                while (true) {
                    ensureActive()
                    val read = input.read(buffer)
                    if (read < 0) break
                    digest.update(buffer, 0, read)
                }
            }
        }
        if (have < GemmaAsset.SIZE) {
            val connection = URL(GemmaAsset.URL).openConnection() as HttpURLConnection
            connection.connectTimeout = 20_000
            connection.readTimeout = 30_000
            connection.setRequestProperty("Accept-Encoding", "identity")
            if (have > 0) connection.setRequestProperty("Range", "bytes=$have-")
            try {
                blocking(cancel = { connection.disconnect() }) {
                    when (val start = GemmaAsset.start(have, connection.responseCode, connection.getHeaderField("Content-Range"))) {
                        GemmaAsset.Start.Fresh -> {
                            digest.reset()
                            have = 0
                        }
                        GemmaAsset.Start.Continue -> Unit
                        is GemmaAsset.Start.Refused -> throw ModelFailure("The download server refused the request (${start.code}). Try again later.")
                    }
                    connection.inputStream.use { input ->
                        FileOutputStream(part, have > 0).use { output ->
                            val buffer = ByteArray(CHUNK)
                            var reported = have
                            while (true) {
                                ensureActive()
                                val read = input.read(buffer)
                                if (read < 0) break
                                if (have + read > GemmaAsset.SIZE) throw ModelFailure("The download was larger than expected, so it stopped.")
                                output.write(buffer, 0, read)
                                digest.update(buffer, 0, read)
                                have += read
                                if (have - reported >= REPORT || have == GemmaAsset.SIZE) {
                                    reported = have
                                    progress(have, false)
                                }
                            }
                        }
                    }
                }
            } catch (_: UnknownHostException) {
                throw ModelFailure("Couldn’t reach the download server. Check your connection, then continue.")
            } catch (_: SSLException) {
                throw ModelFailure("Couldn’t make a secure connection to the download server.")
            } catch (_: IOException) {
                throw ModelFailure("The download stopped. Check your connection, then continue.")
            } finally {
                connection.disconnect()
            }
            if (have != GemmaAsset.SIZE) {
                throw ModelFailure("The download stopped early. Check your connection, then continue.")
            }
        }
        progress(have, true)
        ensureActive()
        if (GemmaAsset.hex(digest.digest()) != GemmaAsset.SHA256) {
            part.delete()
            throw ModelFailure("The download didn’t match Gemma 4, so it was removed. Try again.")
        }
        file.delete()
        if (!part.renameTo(file)) throw ModelFailure("Couldn’t save Gemma 4. Check device storage.")
    }

    private fun Message.text(): String = contents.contents.filterIsInstance<Content.Text>().joinToString("") { it.text }

    private companion object {
        // Match the iPhone host's on-device prompt + reply KV-cache budget.
        const val CONTEXT_TOKENS = 4096
        const val CHUNK = 256 * 1024
        const val REPORT = 16L * 1024 * 1024
    }
}

/** GPT-6 Luna and GPT-6.2 Sol through an OpenAI Responses API endpoint the user chose. */
internal object RemoteRunner {
    suspend fun generate(choice: ModelChoice, endpoint: String, key: String, prompt: String): String {
        currentCoroutineContext().ensureActive()
        val body = Responses.request(choice, prompt, endpoint).toString().toByteArray()
        val host = Endpoint.host(endpoint)
        val connection = URL(Endpoint.responses(endpoint)).openConnection() as HttpsURLConnection
        connection.requestMethod = "POST"
        connection.doOutput = true
        // A redirect would carry the key to an address the user never approved.
        connection.instanceFollowRedirects = false
        connection.connectTimeout = 20_000
        connection.readTimeout = 180_000
        connection.setRequestProperty("Authorization", "Bearer $key")
        connection.setRequestProperty("Content-Type", "application/json")
        connection.setRequestProperty("Accept", "application/json")
        connection.setFixedLengthStreamingMode(body.size)
        try {
            return blocking(cancel = { connection.disconnect() }) {
                connection.outputStream.use {
                    ensureActive()
                    it.write(body)
                }
                ensureActive()
                val code = connection.responseCode
                if (code !in 200..299) throw ModelFailure(Responses.problem(code, choice.label))
                Responses.text(connection.inputStream.bufferedReader().use { it.readText() }, choice.label)
            }
        } catch (_: UnknownHostException) {
            throw ModelFailure("Couldn’t find $host. Check your connection or the service address.")
        } catch (_: SSLException) {
            throw ModelFailure("Couldn’t make a secure connection to $host.")
        } catch (_: SocketTimeoutException) {
            throw ModelFailure("${choice.label} took too long to reply. Try again.")
        } catch (_: IOException) {
            throw ModelFailure("Couldn’t reach $host. Check your connection.")
        } finally {
            connection.disconnect()
        }
    }
}
