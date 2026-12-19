package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject

internal enum class DirectRoon {
    Available, Connecting, Ready, Unavailable;

    val optedIn get() = this != Available
}

internal fun JSONObject.directRoon(): DirectRoon? {
    if (str("state") != "authorizing" || str("directID").isBlank()) return null
    return when (str("direct")) {
        "available" -> DirectRoon.Available
        "connecting" -> DirectRoon.Connecting
        "ready" -> DirectRoon.Ready
        "unavailable" -> DirectRoon.Unavailable
        else -> null
    }
}

internal fun JSONObject.directListenerRequest(listener: String): JSONObject? {
    if (directRoon()?.optedIn != true) return null
    return obj("op" to "directRoonListener", "directID" to str("directID"), "listener" to listener)
}

/**
 * Editable, non-secret view of the local-player settings. Ports stay text while the
 * user types; [LanSettings.wire] is the only place they become numbers.
 */
internal data class LanDraft(
    val roon: Boolean = false,
    val manual: Boolean = false,
    val roonHost: String = "",
    val roonPort: String = "9330",
    val roonServerID: String = "",
    val roonLibrary: Boolean = false,
    val roonCoreID: String = "",
    val roonBrokerID: String = "",
    val lms: Boolean = false,
    val lmsHost: String = "",
    val lmsPort: String = "9000",
    val lmsUser: String = "",
    val musicAssistant: Boolean = false,
    val maHost: String = "",
    val maPort: String = "8095",
    val maTLS: Boolean = true,
    val openhome: Boolean = false,
    val upnp: Boolean = false,
    val devices: Boolean = false,
    val hqplayer: Boolean = false,
    val hqpHost: String = "",
    val hqpPort: String = "4321",
    val hqpWebPort: String = "8088",
    val hqpUsername: String = "",
)

/**
 * Credentials typed into this form. They never live in [LanDraft], so equality, logging
 * and saved view state cannot carry them. A blank value means "keep the saved one",
 * which [LanSettings] allows only for the endpoint the secret was saved for.
 */
internal data class LanSecrets(
    val lmsPassword: String = "",
    val maToken: String = "",
    val hqpPassword: String = "",
    val clearLmsPassword: Boolean = false,
    val clearMaToken: Boolean = false,
) {
    val empty: Boolean get() =
        lmsPassword.isEmpty() && maToken.isEmpty() && hqpPassword.isEmpty() && !clearLmsPassword && !clearMaToken
    override fun toString() = "LanSecrets(redacted)"
}

internal sealed interface LanChoice {
    data object None : LanChoice
    data class Auto(val server: JSONObject) : LanChoice
    data class Choose(val servers: List<JSONObject>) : LanChoice
}

/** Pure rules for the Local network form. Mirrors the Swift and Linux forms and Rust StandaloneConfig. */
internal object LanSettings {
    const val PORTS = "Enter a port between 1 and 65535."
    const val HOST = "Enter a host name or IP address, without http:// or a port."
    const val DEFAULT_ROON_PORT = 9330
    const val DEFAULT_LMS_PORT = 9000
    const val DEFAULT_MA_PORT = 8095
    const val DEFAULT_HQP_PORT = 4321
    const val DEFAULT_HQP_WEB_PORT = 8088

    // ---- parsing ---------------------------------------------------------

    /** 1..65535 in ASCII digits only; Unicode digits and signs are not ports. */
    fun port(text: String): Int? {
        val t = text.trim()
        if (t.isEmpty() || !t.all { it in '0'..'9' }) return null
        return t.toIntOrNull()?.takeIf { it in 1..65535 }
    }

    fun validIpv4(text: String): Boolean {
        val parts = text.split('.')
        return parts.size == 4 && parts.all {
            it.isNotEmpty() && it.length <= 3 && it.all { c -> c in '0'..'9' } &&
                (it == "0" || it[0] != '0') && it.toInt() <= 255
        }
    }

    private fun hex(c: Char) = c in '0'..'9' || c in 'a'..'f' || c in 'A'..'F'

    private fun groups(side: String, trailingV4: Boolean): Int? {
        if (side.isEmpty()) return 0
        val tokens = side.split(':')
        var count = 0
        for ((i, token) in tokens.withIndex()) {
            count += when {
                token.isEmpty() -> return null
                '.' in token -> if (trailingV4 && i == tokens.lastIndex && validIpv4(token)) 2 else return null
                token.length <= 4 && token.all(::hex) -> 1
                else -> return null
            }
        }
        return count
    }

    fun validIpv6(text: String): Boolean {
        if (text.isEmpty() || !text.all { hex(it) || it == ':' || it == '.' }) return false
        val halves = text.split("::")
        return when (halves.size) {
            1 -> groups(text, true) == 8
            2 -> {
                val head = groups(halves[0], false)
                val tail = groups(halves[1], true)
                head != null && tail != null && head + tail <= 7
            }
            else -> false
        }
    }

    /** The address Roon's Core is reached at: a literal IP, never a name, URL or port. */
    fun validIp(text: String) = validIpv4(text) || validIpv6(text)

    /** Same rule as Rust: a plain host name or IPv4 literal, or a bracketed IPv6 literal. */
    fun validHost(text: String): Boolean {
        if (text.startsWith("[") && text.endsWith("]")) return validIpv6(text.substring(1, text.length - 1))
        return text.isNotEmpty() && text.all {
            it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '.' || it == '-' || it == '_'
        }
    }

    private fun uuidText(text: String): String? {
        val t = text.trim()
        if (t.length == 32 && t.all(::hex)) return t
        val uuid = when {
            t.startsWith("urn:uuid:") -> t.substring(9)
            t.startsWith("{") && t.endsWith("}") -> t.substring(1, t.lastIndex)
            else -> t
        }
        return uuid.takeIf {
            it.length == 36 && it.withIndex().all { (i, c) ->
                if (i == 8 || i == 13 || i == 18 || i == 23) c == '-' else hex(c)
            }
        }
    }

    fun validCore(text: String): Boolean = uuidText(text) != null

    fun validBroker(text: String): Boolean {
        val t = text.trim()
        return t.length == 32 && t.all(::hex) && t.any { it != '0' }
    }

    private fun usableCoreId(text: String): Boolean =
        text.isNotEmpty() && text != "undefined" && uuidText(text)?.all { it == '0' || it == '-' } != true

    /** The separate native library connection is limited to LAN or loopback by Rust. */
    private fun nativeRoonHost(host: String): Boolean {
        if (':' in host) {
            val first = host.substringBefore(':').toIntOrNull(16) ?: 0
            return (first and 0xfe00) == 0xfc00 ||
                (host.substringAfterLast(':').toIntOrNull(16) == 1 && host.substringBeforeLast(':').all { it == '0' || it == ':' })
        }
        val bytes = host.split('.')
        return when (bytes[0]) {
            "10", "127" -> true
            "172" -> bytes[1].toInt() in 16..31
            "192" -> bytes[1] == "168"
            else -> false
        }
    }

    /** A library pin is only meaningful at its manual endpoint; a broker ID belongs to one Core. */
    fun editedIdentity(before: LanDraft, after: LanDraft): LanDraft {
        if (!before.manual || !after.manual) return after
        if (before.roonHost.trim() != after.roonHost.trim() || port(before.roonPort) != port(after.roonPort)) {
            return after.copy(roonCoreID = "", roonBrokerID = "")
        }
        return if (before.roonCoreID.trim() != after.roonCoreID.trim()) after.copy(roonBrokerID = "") else after
    }

    // ---- saved settings --------------------------------------------------

    private fun JSONObject.text(key: String): String = when (val v = opt(key)) {
        null, JSONObject.NULL -> ""
        is String -> v
        is Number -> v.toString()
        else -> ""
    }

    private fun JSONObject.flag(key: String, fallback: Boolean = false): Boolean =
        when (val v = opt(key)) {
            is Boolean -> v
            else -> fallback
        }

    private fun JSONObject.portText(key: String, fallback: Int): String = when (val v = opt(key)) {
        is Number -> v.toString()
        is String -> v.trim().ifEmpty { fallback.toString() }
        else -> fallback.toString()
    }

    /** The form for what is saved. A manual address and a library pin are recognised by their fields. */
    fun draft(saved: JSONObject): LanDraft {
        val core = saved.text("roonCoreID").trim()
        return LanDraft(
            roon = saved.flag("roon"),
            manual = saved.text("roonHost").isNotBlank(),
            roonHost = saved.text("roonHost"),
            roonPort = saved.portText("roonPort", DEFAULT_ROON_PORT),
            roonServerID = saved.text("roonServerID"),
            roonLibrary = core.isNotEmpty(),
            roonCoreID = core,
            roonBrokerID = saved.text("roonBrokerID"),
            lms = saved.flag("lms"),
            lmsHost = saved.text("lmsHost"),
            lmsPort = saved.portText("lmsPort", DEFAULT_LMS_PORT),
            lmsUser = saved.text("lmsUser"),
            musicAssistant = saved.flag("musicAssistant"),
            maHost = saved.text("maHost"),
            maPort = saved.portText("maPort", DEFAULT_MA_PORT),
            maTLS = saved.flag("maTLS", true),
            openhome = saved.flag("openhome"),
            upnp = saved.flag("upnp"),
            devices = saved.flag("devices"),
            hqplayer = saved.flag("hqplayer"),
            hqpHost = saved.text("hqpHost"),
            hqpPort = saved.portText("hqpPort", DEFAULT_HQP_PORT),
            hqpWebPort = saved.portText("hqpWebPort", DEFAULT_HQP_WEB_PORT),
            hqpUsername = saved.text("hqpUsername"),
        )
    }

    private fun savedPort(saved: JSONObject, key: String, fallback: Int) =
        port(saved.portText(key, fallback))

    // ---- credential custody ---------------------------------------------
    // A saved secret belongs to the endpoint and account it was saved for. A blank field
    // keeps it only while every one of those is unchanged and its provider is still on.

    /** Typed secrets also belong to the destination shown when entered. */
    fun secretsAfterEdit(before: LanDraft, after: LanDraft, secrets: LanSecrets): LanSecrets {
        var kept = secrets
        if (kept.lmsPassword.isNotEmpty() && (!after.lms || before.lmsHost.trim() != after.lmsHost.trim() ||
                port(before.lmsPort) != port(after.lmsPort) || before.lmsUser.trim() != after.lmsUser.trim())) {
            kept = kept.copy(lmsPassword = "")
        }
        if (kept.maToken.isNotEmpty() && (!after.musicAssistant || before.maHost.trim() != after.maHost.trim() ||
                port(before.maPort) != port(after.maPort) || before.maTLS != after.maTLS)) {
            kept = kept.copy(maToken = "")
        }
        if (kept.hqpPassword.isNotEmpty() && (!after.hqplayer || before.hqpHost.trim() != after.hqpHost.trim() ||
                port(before.hqpPort) != port(after.hqpPort) || webPort(before) != webPort(after) ||
                before.hqpUsername.trim() != after.hqpUsername.trim())) {
            kept = kept.copy(hqpPassword = "")
        }
        return kept
    }

    private fun webPort(d: LanDraft): Int? =
        if (d.hqpWebPort.isBlank()) DEFAULT_HQP_WEB_PORT else port(d.hqpWebPort)

    private fun lmsKept(d: LanDraft, saved: JSONObject): Boolean =
        d.lms && saved.flag("lms") && saved.text("lmsPassword").isNotEmpty() &&
            saved.text("lmsHost").trim() == d.lmsHost.trim() &&
            savedPort(saved, "lmsPort", DEFAULT_LMS_PORT) == port(d.lmsPort) &&
            saved.text("lmsUser").trim() == d.lmsUser.trim()

    private fun maKept(d: LanDraft, saved: JSONObject): Boolean =
        d.musicAssistant && saved.flag("musicAssistant") && saved.text("maToken").isNotEmpty() &&
            saved.text("maHost").trim() == d.maHost.trim() &&
            savedPort(saved, "maPort", DEFAULT_MA_PORT) == port(d.maPort) &&
            saved.flag("maTLS", true) == d.maTLS

    private fun hqpKept(d: LanDraft, saved: JSONObject): Boolean =
        d.hqplayer && saved.flag("hqplayer") && saved.text("hqpPassword").isNotEmpty() &&
            d.hqpUsername.isNotBlank() &&
            saved.text("hqpUsername").trim() == d.hqpUsername.trim() &&
            saved.text("hqpHost").trim() == d.hqpHost.trim() &&
            savedPort(saved, "hqpPort", DEFAULT_HQP_PORT) == port(d.hqpPort) &&
            savedPort(saved, "hqpWebPort", DEFAULT_HQP_WEB_PORT) == webPort(d)

    /** A saved password exists and would be sent as the form now stands. */
    fun lmsKeeps(d: LanDraft, s: LanSecrets, saved: JSONObject) =
        !s.clearLmsPassword && s.lmsPassword.isEmpty() && lmsKept(d, saved)

    fun maKeeps(d: LanDraft, s: LanSecrets, saved: JSONObject) =
        !s.clearMaToken && s.maToken.isEmpty() && maKept(d, saved)

    fun hqpKeeps(d: LanDraft, s: LanSecrets, saved: JSONObject) =
        s.hqpPassword.isEmpty() && hqpKept(d, saved)

    /** A secret saved for the provider's endpoint exists, even if the form moved elsewhere. */
    fun lmsSaved(saved: JSONObject) = saved.flag("lms") && saved.text("lmsPassword").isNotEmpty()
    fun maSaved(saved: JSONObject) = saved.flag("musicAssistant") && saved.text("maToken").isNotEmpty()
    fun hqpSaved(saved: JSONObject) =
        saved.flag("hqplayer") && saved.text("hqpUsername").isNotBlank() && saved.text("hqpPassword").isNotEmpty()

    fun dropsCredential(saved: JSONObject, next: JSONObject): Boolean =
        (lmsSaved(saved) && !lmsSaved(next)) || (maSaved(saved) && !maSaved(next)) ||
            (hqpSaved(saved) && !hqpSaved(next))

    private fun lmsPassword(d: LanDraft, s: LanSecrets, saved: JSONObject): String = when {
        !d.lms || s.clearLmsPassword -> ""
        s.lmsPassword.isNotEmpty() -> s.lmsPassword
        lmsKept(d, saved) -> saved.text("lmsPassword")
        else -> ""
    }

    private fun maToken(d: LanDraft, s: LanSecrets, saved: JSONObject): String = when {
        !d.musicAssistant || s.clearMaToken -> ""
        s.maToken.trim().isNotEmpty() -> s.maToken.trim()
        maKept(d, saved) -> saved.text("maToken")
        else -> ""
    }

    private fun hqpPassword(d: LanDraft, s: LanSecrets, saved: JSONObject): String = when {
        !d.hqplayer || d.hqpUsername.isBlank() -> ""
        s.hqpPassword.isNotEmpty() -> s.hqpPassword
        hqpKept(d, saved) -> saved.text("hqpPassword")
        else -> ""
    }

    // ---- validation ------------------------------------------------------

    /** Field key to message, in form order. Empty means the form can be sent. */
    fun issues(d: LanDraft, s: LanSecrets, saved: JSONObject): Map<String, String> {
        val found = LinkedHashMap<String, String>()
        if (d.roon) {
            if (d.manual) {
                val host = d.roonHost.trim()
                if (host.isEmpty()) found["roonHost"] = "Enter the Roon Server's IP address."
                else if (!validIp(host)) {
                    found["roonHost"] = "Enter an IP address such as 192.168.1.20, without http:// or a port."
                } else if (d.roonLibrary && !nativeRoonHost(host)) {
                    found["roonHost"] = "Roon library needs a local IP address."
                }
                if (port(d.roonPort) == null) found["roonPort"] = PORTS
                if (d.roonLibrary) {
                    val core = d.roonCoreID.trim()
                    if (!usableCoreId(core)) found["roonCoreID"] = "Enter the paired Core ID."
                    else if (!validCore(core) && !validBroker(d.roonBrokerID)) {
                        found["roonBrokerID"] = "Enter the 32-digit hexadecimal broker ID."
                    }
                }
            } else {
                val id = d.roonServerID.trim()
                if (id.isEmpty()) found["roonServer"] = "Find and choose your Roon Server."
                else if (d.roonLibrary && !usableCoreId(id)) {
                    found["roonServer"] = "This server didn't report a Core ID usable for Roon library. Turn off Roon library or choose a different server."
                } else if (d.roonLibrary && !validCore(id) && !validBroker(d.roonBrokerID)) {
                    found["roonBrokerID"] = "Enter the 32-digit hexadecimal broker ID."
                }
            }
        }
        if (d.lms) {
            if (!validHost(d.lmsHost.trim())) found["lmsHost"] = HOST
            if (port(d.lmsPort) == null) found["lmsPort"] = PORTS
            if (d.lmsUser.isBlank() && lmsPassword(d, s, saved).isNotEmpty()) {
                found["lmsUser"] = "Enter the username for this password."
            }
        }
        if (d.musicAssistant) {
            if (!validHost(d.maHost.trim())) found["maHost"] = HOST
            if (port(d.maPort) == null) found["maPort"] = PORTS
        }
        if (d.hqplayer) {
            if (!validHost(d.hqpHost.trim())) found["hqpHost"] = HOST
            if (port(d.hqpPort) == null) found["hqpPort"] = PORTS
            if (d.hqpWebPort.isNotBlank() && port(d.hqpWebPort) == null) found["hqpWebPort"] = PORTS
            if (d.hqpUsername.isNotBlank() && hqpPassword(d, s, saved).isEmpty()) {
                found["hqpPassword"] = "Enter the password for this username."
            }
        }
        if (!d.roon && !d.lms && !d.musicAssistant && !d.openhome && !d.upnp && !d.hqplayer && !d.devices) {
            found["providers"] = "Turn on at least one player."
        }
        return found
    }

    // ---- wire ------------------------------------------------------------

    /**
     * The exact `start` configuration for Rust (StandaloneConfig, camelCase, numeric ports),
     * or null while [issues] is not empty. Only enabled providers contribute fields, so no
     * address or secret of one provider can reach another, and a switch from a manual Roon
     * address to discovery leaves no stale host behind.
     */
    fun wire(d: LanDraft, s: LanSecrets, saved: JSONObject): JSONObject? {
        if (issues(d, s, saved).isNotEmpty()) return null
        val out = JSONObject()
            .put("roon", d.roon).put("lms", d.lms).put("musicAssistant", d.musicAssistant)
            .put("openhome", d.openhome).put("upnp", d.upnp).put("hqplayer", d.hqplayer)
            .put("devices", d.devices)
        if (d.roon) {
            val identity: String
            if (d.manual) {
                out.put("roonHost", d.roonHost.trim()).put("roonPort", port(d.roonPort))
                identity = d.roonCoreID.trim()
            } else {
                identity = d.roonServerID.trim()
                out.put("roonServerID", identity)
            }
            if (d.roonLibrary) {
                out.put("roonCoreID", identity)
                if (!validCore(identity)) out.put("roonBrokerID", d.roonBrokerID.trim())
            }
        }
        if (d.lms) {
            out.put("lmsHost", d.lmsHost.trim()).put("lmsPort", port(d.lmsPort)).put("lmsUser", d.lmsUser.trim())
            lmsPassword(d, s, saved).takeIf { it.isNotEmpty() }?.let { out.put("lmsPassword", it) }
        }
        if (d.musicAssistant) {
            out.put("maHost", d.maHost.trim()).put("maPort", port(d.maPort)).put("maTLS", d.maTLS)
            maToken(d, s, saved).takeIf { it.isNotEmpty() }?.let { out.put("maToken", it) }
        }
        if (d.hqplayer) {
            out.put("hqpHost", d.hqpHost.trim()).put("hqpPort", port(d.hqpPort))
                .put("hqpWebPort", webPort(d))
            val password = hqpPassword(d, s, saved)
            if (d.hqpUsername.isNotBlank() && password.isNotEmpty()) {
                out.put("hqpUsername", d.hqpUsername.trim()).put("hqpPassword", password)
            }
        }
        return out
    }

    // ---- presentation helpers -------------------------------------------

    /** Names of the enabled providers in the saved settings. */
    fun providers(saved: JSONObject): List<String> = buildList {
        if (saved.flag("roon")) add("Roon")
        if (saved.flag("lms")) add("Lyrion")
        if (saved.flag("musicAssistant")) add("Music Assistant")
        if (saved.flag("hqplayer")) add("HQPlayer")
        if (saved.flag("openhome")) add("OpenHome")
        if (saved.flag("upnp")) add("UPnP")
        if (saved.flag("devices")) add("Amplifiers")
    }

    fun serverLabel(server: JSONObject): String {
        val name = server.text("name").trim().ifEmpty { "Roon Server" }
        val host = server.text("host").trim()
        return if (host.isEmpty()) name else "$name · $host"
    }

    /**
     * A sole server can be picked when there is no saved choice or it matches that choice.
     * A different sole server or several servers require a choice.
     */
    fun pick(found: List<JSONObject>, chosenId: String): LanChoice {
        val servers = found.filter { serverId(it).isNotBlank() }.distinctBy(::serverId)
        val only = servers.singleOrNull()
        return when {
            servers.isEmpty() -> LanChoice.None
            only != null && (chosenId.isEmpty() || chosenId == serverId(only)) -> LanChoice.Auto(only)
            else -> LanChoice.Choose(servers)
        }
    }

    fun serverId(server: JSONObject): String = (server.opt("id") as? String).orEmpty()

    /** Broker IDs belong to one server. Keep one only for the server it was saved with. */
    fun brokerFor(serverId: String, base: LanDraft): String =
        if (!base.manual && serverId.isNotEmpty() && serverId == base.roonServerID) base.roonBrokerID else ""

    /** Text for the Roon library state, or empty when there is nothing to say. */
    fun libraryText(status: String, extension: String): String = when (status) {
        "pairing" -> "In Roon, open Settings → Extensions on this server and enable $extension."
        "connecting" -> "Connecting to the Roon library…"
        "unavailable" -> "Can't reach the Roon library. Check your network and Roon Server, then refresh."
        "readOnly" -> "Roon library connected. Favorites and Listen Later are read only."
        "ready" -> "Roon library connected."
        else -> ""
    }

    /** The authoritative Roon connection projection as a headline. */
    fun roonHeadline(connection: JSONObject, extension: String): String {
        val server = connection.text("server").trim()
        return when (connection.text("state")) {
            "connected" -> if (server.isEmpty()) "Roon is connected." else "Roon is connected to $server."
            "authorizing" -> {
                val target = server.ifEmpty { "Roon Server" }
                when (connection.directRoon()) {
                    DirectRoon.Available -> "Waiting for approval on $target."
                    DirectRoon.Connecting -> "Connecting directly to $target…"
                    DirectRoon.Ready -> "Connected directly to $target."
                    DirectRoon.Unavailable -> "Couldn’t connect directly to $target."
                    null -> if (server.isEmpty()) "In Roon, open Settings → Extensions and tap Enable next to $extension."
                        else "In Roon on $server, open Settings → Extensions and tap Enable next to $extension."
                }
            }
            "offline" -> "Can't reach Roon Server. Check your network and Roon Server, then refresh."
            "connecting" -> "Connecting to Roon…"
            else -> "Checking the Roon connection…"
        }
    }

    fun extensionName(connection: JSONObject): String =
        connection.text("extension").trim().ifEmpty { "HiPhi DJ (Android)" }
}
