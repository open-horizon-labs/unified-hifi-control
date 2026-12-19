package com.openhorizonlabs.hiphi.dj

import org.json.JSONObject

/** One amplifier as the shared Rust inventory reports it (`devices`: device_id, name, model). */
internal data class LanAmplifier(val id: String, val name: String, val model: String)

/** The specific room, existing link and replacement the user saw. Null device unlinks. */
internal data class LanAmplifierEdit(val roomId: String, val previousDeviceId: String, val deviceId: String?)

/** Pure reading of the `devices` inventory and the `link` request. NULL-safe: org.json NULL is not text. */
internal object LanAmplifiers {
    private fun JSONObject.text(key: String): String = (opt(key) as? String).orEmpty()

    private fun JSONObject?.objects(key: String): List<JSONObject> {
        val array = this?.optJSONArray(key) ?: return emptyList()
        return (0 until array.length()).mapNotNull { array.optJSONObject(it) }
    }

    fun devices(inventory: JSONObject?): List<LanAmplifier> =
        inventory.objects("devices").mapNotNull {
            val id = it.text("device_id")
            if (id.isBlank()) null else LanAmplifier(id, it.text("name").ifBlank { "Amplifier" }, it.text("model"))
        }

    /** The device linked to [roomId], or empty. A room has at most one link. */
    fun linked(inventory: JSONObject?, roomId: String): String =
        if (roomId.isEmpty()) "" else
            inventory.objects("links").firstOrNull { it.text("zone_id") == roomId }?.text("device_id").orEmpty()

    /** Names of the other rooms [deviceId] is linked to. */
    fun elsewhere(inventory: JSONObject?, deviceId: String, roomId: String, rooms: List<JSONObject>): List<String> =
        inventory.objects("links")
            .filter { it.text("device_id") == deviceId && it.text("zone_id") != roomId }
            .map { link ->
                link.text("zone_name").ifBlank {
                    rooms.firstOrNull { it.text("id") == link.text("zone_id") }?.text("name").orEmpty()
                }.ifBlank { "another room" }
            }

    /** Don't write on behalf of a changed room or replace a link the listener didn't see. */
    fun linkFields(edit: LanAmplifierEdit, currentRoomId: String, inventory: JSONObject?): List<Pair<String, Any?>>? {
        if (inventory == null || edit.roomId.isEmpty() || edit.roomId != currentRoomId ||
            linked(inventory, edit.roomId) != edit.previousDeviceId) return null
        if (edit.deviceId != null && inventory.objects("devices").none { it.text("device_id") == edit.deviceId }) return null
        return listOf("room" to edit.roomId, "device" to (edit.deviceId ?: JSONObject.NULL))
    }
}

internal sealed interface LanHqp {
    /** No pinned room. */
    data object NoRoom : LanHqp
    /** The pinned room is HQPlayer itself. */
    data object Direct : LanHqp
    /** A source room paired with [target]. */
    data class Paired(val target: String) : LanHqp
    /** A source room that can be paired with the live HQPlayer room [instance]. */
    data class Available(val instance: String) : LanHqp
    /** HQPlayer is configured but no live HQPlayer room exists yet. */
    data object Waiting : LanHqp
}

/** HQPlayer pairing is read only from the Rust rooms projection (`hqpTarget`), never from local state. */
internal object LanHqpPairing {
    private fun JSONObject.text(key: String): String = when (val v = opt(key)) {
        is String -> v
        else -> ""
    }

    fun state(room: JSONObject?, rooms: List<JSONObject>): LanHqp {
        val id = room?.text("id").orEmpty()
        if (room == null || id.isEmpty()) return LanHqp.NoRoom
        if (id.startsWith("hqplayer:")) return LanHqp.Direct
        val target = room.text("hqpTarget")
        if (target.isNotEmpty()) return LanHqp.Paired(target)
        // Only this phone's own HQPlayer room reports itself as its target.
        val direct = rooms.firstOrNull {
            val rid = it.text("id")
            rid.startsWith("hqplayer:") && it.text("hqpTarget") == rid
        }
        return if (direct != null) LanHqp.Available(direct.text("id")) else LanHqp.Waiting
    }

    /**
     * `hqpLink` fields, bound to the room and target observed when the button was shown.
     * `instance` must be present (JSON null to unpair); `target` is present only to unpair.
     * Null if the room has changed since, so a stale button cannot edit another room's link.
     */
    fun fields(shown: LanHqp, shownRoomId: String, current: LanHqp, currentRoomId: String): List<Pair<String, Any?>>? {
        if (shownRoomId.isEmpty() || shownRoomId != currentRoomId || shown != current) return null
        return when (shown) {
            is LanHqp.Available -> listOf("room" to shownRoomId, "target" to JSONObject.NULL, "instance" to shown.instance)
            is LanHqp.Paired -> listOf("room" to shownRoomId, "target" to shown.target, "instance" to JSONObject.NULL)
            else -> null
        }
    }
}
