package com.openhorizonlabs.hiphi.dj

import org.json.JSONArray
import org.json.JSONObject

fun obj(vararg pairs: Pair<String, Any?>): JSONObject = JSONObject().apply {
    for ((key, value) in pairs) put(key, value ?: JSONObject.NULL)
}

// Android's optString also stringifies a JSON null, turning it into a real id or URL.
fun JSONObject.str(key: String, fallback: String = ""): String = opt(key) as? String ?: fallback
fun JSONObject.num(key: String): Double? = (opt(key) as? Number)?.toDouble()?.takeIf(Double::isFinite)
fun JSONArray?.rows(): List<JSONObject> {
    val array = this ?: return emptyList()
    return buildList(array.length()) {
        for (i in 0 until array.length()) array.optJSONObject(i)?.let(::add)
    }
}
fun JSONObject.rows(key: String) = optJSONArray(key).rows()

// Keep in step with phone::playing::check_recording, not title-only display equality.
fun JSONObject.sameRecording(other: JSONObject?): Boolean = other != null &&
    str("title") == other.str("title") && str("artist") == other.str("artist") &&
    str("album") == other.str("album") && str("artworkKey") == other.str("artworkKey") &&
    num("duration") == other.num("duration")

fun clock(seconds: Double): String {
    val time = seconds.toLong().coerceAtLeast(0)
    fun pad(number: Long) = number.toString().padStart(2, '0')
    val minutes = if (time >= 3600) "${time / 3600}:${pad(time / 60 % 60)}" else (time / 60).toString()
    return "$minutes:${pad(time % 60)}"
}
