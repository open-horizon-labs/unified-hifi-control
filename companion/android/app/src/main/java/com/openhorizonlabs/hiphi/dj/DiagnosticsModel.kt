package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject

/** What a user may see and share about the app's health. Never credentials, prompts or provider replies. */
object DiagnosticsModel {

    fun connectionLabel(connection: JSONObject?): String = when (connection?.str("state")) {
        "connecting" -> "Connecting to Roon…"
        "authorizing" -> when (connection.directRoon()) {
            DirectRoon.Ready -> "Connected directly to Roon"
            DirectRoon.Connecting -> "Connecting directly to Roon…"
            DirectRoon.Unavailable -> "Direct connection unavailable. Waiting for approval in Roon"
            else -> "Waiting for approval in Roon"
        }
        "connected" -> "Connected to Roon"
        "offline" -> "Roon is offline"
        else -> "No Roon connection"
    }

    fun libraryLabel(status: String): String = when (status) {
        "ready" -> "Roon library ready"
        "readOnly" -> "Roon library connected, read only"
        "disabled" -> "Roon library is off"
        "pairing" -> "Waiting for the HiPhi DJ extension to be enabled in Roon"
        "connecting" -> "Connecting to the Roon library…"
        "unavailable" -> "Roon library unreachable"
        "" -> "Roon library not checked"
        else -> "Roon library status unknown"
    }

    fun roomLines(room: JSONObject?): List<String> {
        if (room == null) return listOf("No room chosen")
        val source = when (room.str("provider")) {
            "roon" -> "Roon"
            "lms" -> "Lyrion"
            "hqplayer" -> "HQPlayer"
            "musicassistant" -> "Music Assistant"
            "openhome" -> "OpenHome"
            "upnp" -> "UPnP"
            "spotify" -> "Spotify"
            else -> "unknown"
        }
        val state = when (val state = room.str("state")) {
            "playing", "paused", "stopped", "loading", "buffering" -> state
            else -> "unknown"
        }
        val abilities = listOf(
            "seek" to room.optBoolean("canSeek", false),
            "search" to room.optBoolean("canSearch", false),
            "queue read" to room.optBoolean("canReadQueue", false),
            "queue add" to room.optBoolean("canQueue", false),
            "skip" to room.optBoolean("canSkip", false),
            "volume" to (room.num("volume") != null),
        ).filter { it.second }.joinToString(", ") { it.first }
        return listOf(
            "Source: $source",
            "State: $state",
            if (abilities.isEmpty()) "No additional controls reported" else "Can: $abilities",
        )
    }

    /** Events are fixed app notes, sanitized at insertion by the session. Never export raw projections. */
    fun report(
        connection: JSONObject,
        library: String,
        room: JSONObject?,
        model: ModelChoice,
        modelReady: Boolean,
        running: Boolean,
        logs: List<String>,
    ): String = buildString {
        appendLine("HiPhi DJ diagnostics")
        appendLine("Engine: ${if (running) "running" else "stopped"}")
        appendLine(connectionLabel(connection))
        appendLine(libraryLabel(library))
        appendLine("Model: ${model.label} · ${if (modelReady) "ready" else "unavailable"}")
        appendLine()
        appendLine("Room")
        roomLines(room).forEach { appendLine(it) }
        appendLine()
        appendLine("Recent activity")
        if (logs.isEmpty()) appendLine("None") else logs.forEach { appendLine(it) }
        appendLine()
        append("Room names, addresses, credentials, prompts and provider replies are not included.")
    }
}
