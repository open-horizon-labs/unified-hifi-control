package com.openhorizonlabs.hiphi.dj

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionEngineTest {
    @Test fun queuedPlaybackCannotReachAnotherBootOfTheSameSession() = runBlocking {
        var player = ""
        val played = mutableListOf<String>()
        val engine = SessionEngine { request ->
            when (request.getString("op")) {
                "start" -> player = request.getJSONObject("config").getString("player")
                "stop" -> player = ""
                "control" -> played.add(player)
                else -> error("Unexpected request: $request")
            }
            obj("data" to JSONObject())
        }
        val owner = Any()
        val first = engine.start(owner, obj("player" to "Original"))
        val second = engine.start(owner, obj("player" to "Replacement"))
        val play = obj("op" to "control", "action" to "play")

        assertNull(engine.call(first, play))
        engine.call(second, play)
        assertEquals(listOf("Replacement"), played)
    }

    @Test fun aPreviousViewModelCannotStopItsReplacement() = runBlocking {
        var playing = false
        val engine = SessionEngine { request ->
            when (request.getString("op")) {
                "start" -> {
                    playing = true
                    obj("data" to JSONObject())
                }
                "stop" -> {
                    playing = false
                    obj("data" to null)
                }
                "rooms" -> obj("data" to playing)
                else -> error("Unexpected request: $request")
            }
        }
        val previous = Any()
        engine.start(previous, JSONObject())
        val current = engine.start(Any(), JSONObject())

        engine.stop(previous)

        assertEquals(true, engine.call(current, obj("op" to "rooms"))?.getBoolean("data"))
    }

    @Test fun retiringCueDoesNotBlockVolumeOrWaitToSendEnd() = runBlocking {
        val entered = CompletableDeferred<Unit>()
        val release = CountDownLatch(1)
        val finished = CountDownLatch(1)
        val engine = SessionEngine { request ->
            when (request.getString("op")) {
                "start" -> obj("data" to JSONObject())
                "stop" -> obj("data" to (finished.count == 0L))
                "volume" -> obj("data" to -30)
                "cue" -> if (request.str("action") == "end") {
                    release.countDown()
                    obj("data" to true)
                } else {
                    entered.complete(Unit)
                    try {
                        assertTrue("End must reach Rust while the cue is still waiting", release.await(2, TimeUnit.SECONDS))
                        obj("data" to "ended")
                    } finally {
                        finished.countDown()
                    }
                }
                else -> error("Unexpected request: $request")
            }
        }
        val owner = Any()
        val lease = engine.start(owner, JSONObject())
        val cue = async { engine.call(lease, obj("op" to "cue", "action" to "surprise")) }

        try {
            withTimeout(2_000) { entered.await() }
            assertEquals(-30, engine.call(lease, obj("op" to "volume"))?.getInt("data"))
            val stopped = engine.stop(owner, obj("op" to "cue", "action" to "end"))
            assertEquals("ended", cue.await()?.getString("data"))
            assertEquals(true, stopped?.getBoolean("data"))
        } finally {
            release.countDown()
        }
    }
}
