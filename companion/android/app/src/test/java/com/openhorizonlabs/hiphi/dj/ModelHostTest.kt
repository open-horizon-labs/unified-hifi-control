package com.openhorizonlabs.hiphi.dj

import com.google.mlkit.genai.common.GenAiException
import com.google.mlkit.genai.prompt.Candidate
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.security.MessageDigest
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

class ModelHostTest {
    private fun failure(block: () -> Unit): String {
        try {
            block()
        } catch (e: ModelFailure) {
            return e.message.orEmpty()
        }
        fail("Expected a ModelFailure")
        return ""
    }

    @Test
    fun unknownSavedChoiceStartsOnDeviceNeverRemote() {
        assertEquals(ModelChoice.Nano, ModelChoice.of(null))
        assertEquals(ModelChoice.Nano, ModelChoice.of("gpt-6-luna"))
        assertEquals(ModelChoice.Sol, ModelChoice.of("sol"))
        assertFalse(ModelChoice.of("").remote)
    }

    @Test
    fun endpointAcceptsOnlyPlainHttps() {
        assertEquals(Endpoint.OPENAI, Endpoint.parse(" HTTPS://API.OpenAI.com:443/v1/responses/ "))
        assertEquals(Endpoint.OPENAI, Endpoint.parse("https://api.openai.com/"))
        assertEquals("https://llm.example.net:8443/openai/v1", Endpoint.parse("https://llm.example.net:8443/openai/v1"))
        assertNull(Endpoint.parse("http://api.openai.com/v1"))
        assertNull(Endpoint.parse("api.openai.com/v1"))
        assertNull(Endpoint.parse("https://user:secret@api.openai.com/v1"))
        assertNull(Endpoint.parse("https://api.openai.com/v1?key=sk-1"))
        assertNull(Endpoint.parse("https://api.openai.com/v1#frag"))
        assertNull(Endpoint.parse("https:///v1"))
        assertNull(Endpoint.parse("https://llm.example.net:65536/v1"))
        assertNull(Endpoint.parse("https://llm.example.net/v1/%2e%2e/v2"))
        assertNull(Endpoint.parse("https://llm.example.net/v1/responses/responses"))
        assertNull(Endpoint.parse(""))
        assertEquals("llm.example.net:8443", Endpoint.host("https://llm.example.net:8443/openai/v1"))
    }

    @Test
    fun consentBelongsToOneTierAndOneAddress() {
        val openai = consentKey(ModelChoice.Luna, Endpoint.OPENAI)
        assertNotEquals(openai, consentKey(ModelChoice.Sol, Endpoint.OPENAI))
        assertNotEquals(openai, consentKey(ModelChoice.Luna, "https://api.openai.com/v2"))
        assertNotEquals(openai, consentKey(ModelChoice.Luna, "https://llm.example.net/v1"))
    }

    @Test
    fun switchingServicesNeverReadsTheOriginalCredential() {
        val openai = Endpoint.credentialSlot(Endpoint.OPENAI)
        val alternate = Endpoint.parse(" HTTPS://API.OpenAI.com:443/v1/responses/ ")!!
        assertEquals("saved", mapOf(openai to "saved")[Endpoint.credentialSlot(alternate)])
        val keys = mapOf(openai to "saved")
        assertNull(keys[Endpoint.credentialSlot("https://api.openai.com/v2")])
        assertNull(keys[Endpoint.credentialSlot("https://llm.example.net/v1")])
    }

    @Test
    fun remoteNeedsBothKeyAndConsent() {
        fun remote(key: Boolean, consent: Boolean) = readiness(
            ModelChoice.Luna, NanoState.Ready, GemmaState.Installed, false, key, consent, "https://llm.example.net/v1",
        )
        assertFalse(remote(key = true, consent = false).available)
        assertTrue(remote(key = true, consent = false).status.contains("llm.example.net"))
        assertFalse(remote(key = false, consent = true).available)
        assertTrue(remote(key = true, consent = true).available)
    }

    @Test
    fun unavailableChoiceNeverBorrowsAnotherOption() {
        // Gemma is installed and a remote tier is fully set up, but Nano is chosen and unsupported.
        val nano = readiness(ModelChoice.Nano, NanoState.Unsupported, GemmaState.Installed, false, true, true, Endpoint.OPENAI)
        assertFalse(nano.available)
        val gemma = readiness(ModelChoice.Gemma, NanoState.Ready, GemmaState.Paused(10), false, true, true, Endpoint.OPENAI)
        assertFalse(gemma.available)
        assertFalse(readiness(ModelChoice.Gemma, NanoState.Ready, GemmaState.Verifying, false, true, true, Endpoint.OPENAI).available)
        assertTrue(readiness(ModelChoice.Gemma, NanoState.Unsupported, GemmaState.Installed, true, false, false, Endpoint.OPENAI).available)
    }

    @Test
    fun unsupportedNanoIsDistinctFromRecoverableSetupErrors() {
        for (code in listOf(GenAiException.ErrorCode.NOT_AVAILABLE, GenAiException.ErrorCode.NOT_SUPPORTED,
            GenAiException.ErrorCode.FEATURE_NOT_FOUND)) {
            assertEquals(NanoState.Unsupported, nanoFailure(code))
        }
        for (code in listOf(GenAiException.ErrorCode.BUSY, GenAiException.ErrorCode.NOT_ENOUGH_DISK_SPACE,
            GenAiException.ErrorCode.NEEDS_SYSTEM_UPDATE)) {
            assertTrue(nanoFailure(code) is NanoState.Problem)
        }
    }

    @Test
    fun nanoDoesNotDeliverIncompleteSuggestionsEvenWhenTheyParse() {
        val proposal = """{"intent":"play","query":"Teardrop"}"""
        assertEquals(proposal, nanoAnswer(proposal, Candidate.FinishReason.STOP))
        assertTrue(failure { nanoAnswer(proposal, Candidate.FinishReason.MAX_TOKENS) }.contains("shorter request"))
        assertFalse(failure { nanoAnswer(proposal, Candidate.FinishReason.OTHER) }.contains(proposal))
    }

    @Test
    fun requestNamesTheChosenTierAndIsNotStored() {
        val luna = Responses.request(ModelChoice.Luna, "Play something warm", Endpoint.OPENAI)
        assertEquals("gpt-6-luna", luna.getString("model"))
        assertEquals("Play something warm", luna.getString("input"))
        assertFalse(luna.getBoolean("store"))
        val sol = Responses.request(ModelChoice.Sol, "x", Endpoint.OPENAI)
        assertEquals("gpt-6.2-sol", sol.getString("model"))
        assertEquals("low", luna.getJSONObject("reasoning").getString("effort"))
        assertEquals("medium", sol.getJSONObject("reasoning").getString("effort"))
    }

    @Test
    fun compatibleServiceGetsTheSameModelWithoutOptionalReasoningControls() {
        val body = Responses.request(ModelChoice.Sol, "x", "https://models.example.org/v1")
        assertEquals("gpt-6.2-sol", body.getString("model"))
        assertFalse(body.getBoolean("store"))
        assertFalse(body.has("reasoning"))
        assertEquals("answer", Responses.text("""{"output_text":"answer"}""", "GPT-6.2 Sol"))
    }

    @Test
    fun replyTextSkipsReasoningAndJoinsOutputText() {
        val body = JSONObject()
            .put("status", "completed")
            .put("output", JSONArray()
                .put(JSONObject().put("type", "reasoning").put("summary", JSONArray()))
                .put(JSONObject().put("type", "message").put("content", JSONArray()
                    .put(JSONObject().put("type", "output_text").put("text", "{\"title\":"))
                    .put(JSONObject().put("type", "output_text").put("text", "\"Teardrop\"}")))))
        assertEquals("{\"title\":\"Teardrop\"}", Responses.text(body.toString(), "GPT-6 Luna"))
    }

    @Test
    fun nullOrMissingTextIsNoAnswerNotTheWordNull() {
        val body = JSONObject().put("status", "completed").put("output", JSONArray()
            .put(JSONObject().put("type", "message").put("content", JSONArray()
                .put(JSONObject().put("type", "output_text").put("text", JSONObject.NULL)))))
            .put("output_text", JSONObject.NULL)
        val message = failure { Responses.text(body.toString(), "GPT-6 Luna") }
        assertFalse(message.contains("null"))
    }

    @Test
    fun refusalAndIncompleteRepliesFail() {
        val refusal = JSONObject().put("status", "completed").put("output", JSONArray()
            .put(JSONObject().put("type", "message").put("content", JSONArray()
                .put(JSONObject().put("type", "output_text").put("text", """{"intent":"play"}"""))
                .put(JSONObject().put("type", "refusal").put("refusal", "No.")))))
        assertTrue(failure { Responses.text(refusal.toString(), "GPT-6.2 Sol") }.contains("declined"))
        val cut = JSONObject().put("status", "incomplete")
            .put("incomplete_details", JSONObject().put("reason", "max_output_tokens"))
            .put("output", JSONArray().put(JSONObject().put("type", "message").put("content", JSONArray()
                .put(JSONObject().put("type", "output_text").put("text", "{\"songs\":[")))))
        assertTrue(failure { Responses.text(cut.toString(), "GPT-6.2 Sol") }.contains("ran out"))
        assertTrue(failure { Responses.text("""{"status":"in_progress","output_text":"partial"}""", "GPT-6.2 Sol") }
            .contains("didn’t finish"))
    }

    @Test
    fun providerErrorTextNeverReachesTheMessage() {
        val failed = JSONObject().put("status", "failed")
            .put("error", JSONObject().put("code", "server_error").put("message", "key sk-live-123 at /srv/secret"))
        val message = failure { Responses.text(failed.toString(), "GPT-6 Luna") }
        assertFalse(message.contains("sk-live") || message.contains("/srv"))
        val garbled = failure { Responses.text("<html>proxy sk-live-123</html>", "GPT-6 Luna") }
        assertFalse(garbled.contains("sk-live"))
        assertTrue(Responses.problem(307, "GPT-6 Luna").isNotBlank())
    }

    @Test
    fun resumeOnlyWhenTheServerHonorsTheExactRange() {
        val total = GemmaAsset.SIZE
        assertEquals(GemmaAsset.Start.Fresh, GemmaAsset.start(0, 200, null))
        // The server ignored the range: start over so the hash covers the whole file.
        assertEquals(GemmaAsset.Start.Fresh, GemmaAsset.start(1000, 200, null))
        assertEquals(GemmaAsset.Start.Continue, GemmaAsset.start(1000, 206, "bytes 1000-${total - 1}/$total"))
        assertEquals(GemmaAsset.Start.Continue, GemmaAsset.start(1000, 206, "bytes 1000-${total - 1}/*"))
        assertTrue(GemmaAsset.start(1000, 206, "bytes 0-${total - 1}/$total") is GemmaAsset.Start.Refused)
        assertTrue(GemmaAsset.start(1000, 206, "bytes 1000-${total - 1}/2000") is GemmaAsset.Start.Refused)
        assertTrue(GemmaAsset.start(1000, 206, "bytes 1000-1999/$total") is GemmaAsset.Start.Refused)
        assertTrue(GemmaAsset.start(1000, 206, null) is GemmaAsset.Start.Refused)
        assertTrue(GemmaAsset.start(0, 206, "bytes 0-${total - 1}/$total") is GemmaAsset.Start.Refused)
        assertTrue(GemmaAsset.start(1000, 416, null) is GemmaAsset.Start.Refused)
    }

    @Test
    fun hexMatchesTheSha256Format() {
        val digest = MessageDigest.getInstance("SHA-256").digest("abc".toByteArray())
        assertEquals("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", GemmaAsset.hex(digest))
        assertEquals(64, GemmaAsset.SHA256.length)
    }

    @Test
    fun withdrawingPermissionDuringCredentialReadPreventsTheSend() = runBlocking {
        val requests = ModelRequests()
        val reading = CompletableDeferred<Unit>()
        val finishRead = CompletableDeferred<Unit>()
        val sent = AtomicBoolean(false)
        val reply = async {
            runCatching {
                requests.run(ModelChoice.Sol) {
                    withContext(NonCancellable) {
                        reading.complete(Unit)
                        finishRead.await()
                    }
                    ensureActive()
                    sent.set(true)
                    "answer"
                }
            }.exceptionOrNull()?.message
        }
        try {
            withTimeout(5_000) { reading.await() }
            requests.stop("Permission withdrawn.") { it.remote }
        } finally {
            finishRead.complete(Unit)
        }
        assertEquals("Permission withdrawn.", withTimeout(5_000) { reply.await() })
        assertFalse(sent.get())
    }

    @Test
    fun providerChangeDiscardsAnAnswerAlreadyQueuedForDelivery() = runBlocking {
        val requests = ModelRequests()
        val release = CompletableDeferred<Unit>()
        val completed = CountDownLatch(1)
        val reply = async(start = CoroutineStart.UNDISPATCHED) {
            runCatching {
                requests.run(ModelChoice.Gemma) {
                    coroutineContext[Job]!!.invokeOnCompletion { completed.countDown() }
                    release.await()
                    "answer"
                }
            }.exceptionOrNull()?.message
        }
        // UNDISPATCHED has suspended in work.await(). Only now may the worker finish.
        release.complete(Unit)
        assertTrue(completed.await(5, TimeUnit.SECONDS))
        requests.stop("The model changed.")
        assertEquals("The model changed.", withTimeout(5_000) { reply.await() })
    }

    @Test
    fun withdrawingPermissionDiscardsAProviderFailureQueuedForDelivery() = runBlocking {
        val requests = ModelRequests()
        val release = CompletableDeferred<Unit>()
        val completed = CountDownLatch(1)
        val error = async(start = CoroutineStart.UNDISPATCHED) {
            runCatching {
                requests.run(ModelChoice.Sol) {
                    coroutineContext[Job]!!.invokeOnCompletion { completed.countDown() }
                    release.await()
                    throw ModelFailure("Original service error.")
                }
            }.exceptionOrNull()?.message
        }
        release.complete(Unit)
        assertTrue(completed.await(5, TimeUnit.SECONDS))
        requests.stop("Permission withdrawn.") { it.remote }
        assertEquals("Permission withdrawn.", withTimeout(5_000) { error.await() })
    }

    @Test
    fun cancellingTheCallerInterruptsTheBlockingCall() = runBlocking {
        val started = CountDownLatch(1)
        val interrupted = CountDownLatch(1)
        val job = launch(Dispatchers.Default) {
            blocking(cancel = { interrupted.countDown() }) {
                started.countDown()
                interrupted.await(5, TimeUnit.SECONDS)
                "late"
            }
        }
        assertTrue(started.await(5, TimeUnit.SECONDS))
        job.cancel()
        withTimeout(10_000) { job.join() }
        assertEquals("The cancel hook must interrupt the blocked call", 0L, interrupted.count)
    }

    @Test
    fun blockingFailureSurfacesWithoutCancelling() = runBlocking {
        val cancelled = AtomicBoolean(false)
        try {
            blocking(cancel = { cancelled.set(true) }) { throw ModelFailure("Gemma 4 returned no answer.") }
            fail("Expected a ModelFailure")
        } catch (e: ModelFailure) {
            assertEquals("Gemma 4 returned no answer.", e.message)
        }
        assertFalse(cancelled.get())
    }
}
