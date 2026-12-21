package dev.tgd.media

import android.content.Context
import dev.tgd.ffi.MediaTrack
import org.json.JSONArray
import org.json.JSONObject

/** The last tracks played, newest first, for the browse tree's "Recent" node. Track metadata only. */
class RecentTracks(context: Context) {
    private val prefs = context.getSharedPreferences("tgd_recent", Context.MODE_PRIVATE)

    @Synchronized
    fun all(): List<MediaTrack> {
        val raw = prefs.getString(KEY, null) ?: return emptyList()
        return runCatching {
            val array = JSONArray(raw)
            (0 until array.length()).map { fromJson(array.getJSONObject(it)) }
        }.getOrDefault(emptyList())
    }

    @Synchronized
    fun add(track: MediaTrack) {
        val list = listOf(track) + all().filter { it.fileId != track.fileId }
        val array = JSONArray()
        list.take(MAX).forEach { array.put(toJson(it)) }
        prefs.edit().putString(KEY, array.toString()).apply()
    }

    private fun toJson(t: MediaTrack) = JSONObject().apply {
        put("fileId", t.fileId)
        put("title", t.title)
        put("artist", t.artist)
        put("album", t.album)
        put("genre", t.genre)
        put("mimeType", t.mimeType)
        t.durationMs?.let { put("durationMs", it.toLong()) }
        // The beatgrid, so a queue played from Recent still beat-matches (ADR 20261220-83 §5).
        t.bpm?.let { put("bpm", it.toDouble()) }
        t.gridMs?.let { put("gridMs", it) }
    }

    private fun fromJson(o: JSONObject) = MediaTrack(
        fileId = o.getString("fileId"),
        title = o.optString("title"),
        artist = o.optStringOrNull("artist"),
        album = o.optStringOrNull("album"),
        genre = o.optStringOrNull("genre"),
        mimeType = o.optString("mimeType"),
        durationMs = if (o.has("durationMs")) o.getLong("durationMs").toULong() else null,
        bpm = if (o.has("bpm")) o.getDouble("bpm").toFloat() else null,
        gridMs = if (o.has("gridMs")) o.getDouble("gridMs") else null,
        musicalKey = null,
    )

    private fun JSONObject.optStringOrNull(name: String): String? =
        if (isNull(name)) null else optString(name).takeIf { it.isNotEmpty() }

    private companion object {
        const val KEY = "recent"
        const val MAX = 30
    }
}
