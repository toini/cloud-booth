package dev.tgd.media

import android.util.Log
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.MediaSession
import androidx.media3.session.legacy.MediaMetadataCompat
import androidx.media3.session.legacy.MediaSessionCompat

/**
 * Once something has played, Media3 1.8 describes an empty queue to the system as a track with an empty id and no
 * title, and the car shows a player bar with "No Title" for it. A session that never played has no metadata; this
 * puts an emptied one back to that. Media3 publishes metadata again with the next track.
 */
@UnstableApi
internal object EmptyQueue {
    private const val TAG = "EmptyQueue"

    /** On the session's thread. Media3 has no call for this, so it goes through private fields, which consumer-rules.pro keeps. */
    fun withdrawMetadata(session: MediaSession) {
        try {
            val legacy = listOf("impl", "sessionLegacyStub", "sessionCompat").fold(session as Any, ::field) as? MediaSessionCompat
                ?: throw NoSuchFieldException("sessionCompat")
            legacy.setMetadata(null as MediaMetadataCompat?)
        } catch (e: ReflectiveOperationException) {
            // Another Media3: the bar is back, and the car's sign-out test says so.
            Log.w(TAG, "metadata not withdrawn (${e.javaClass.simpleName})")
        }
    }

    private fun field(owner: Any, name: String): Any =
        generateSequence<Class<*>>(owner.javaClass) { it.superclass }
            .firstNotNullOfOrNull { c -> c.declaredFields.firstOrNull { it.name == name } }
            ?.apply { isAccessible = true }?.get(owner)
            ?: throw NoSuchFieldException(name)
}
