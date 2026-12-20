package dev.tgd.media

import android.app.Activity
import android.content.ComponentName
import androidx.media3.common.MediaItem
import androidx.media3.session.MediaController
import androidx.media3.session.SessionToken
import com.google.common.util.concurrent.ListenableFuture

/**
 * The Dioxus phone/TV app's handle on playback, called from Rust as a manganis FFI plugin
 * (`#[manganis::ffi("android/media")] extern "Kotlin" { pub type MediaBridge; … }`, ADR 20261220-17
 * "Spike findings"). manganis constructs it with the activity, and every function is an instance
 * method taking and returning strings.
 *
 * It drives the same [PlaybackService] the car uses, through a [MediaController], so the phone and TV get
 * the system media controls, the TV remote's media keys and playback with the screen off.
 */
class MediaBridge(private val activity: Activity) {
    private var controller: ListenableFuture<MediaController>? = null

    private fun controller(): ListenableFuture<MediaController> =
        controller ?: MediaController.Builder(
            activity,
            SessionToken(activity, ComponentName(activity, PlaybackService::class.java)),
        ).buildAsync().also { controller = it }

    /** The spike's round trip: proves the module, the service and Media3 are wired. */
    fun ping(msg: String): String {
        controller()
        return "kotlin got: $msg, media3 ${androidx.media3.common.MediaLibraryInfo.VERSION}"
    }

    /** Whether the media service has a sign-in to play with. */
    fun isSignedIn(): String = TgdRepository.get(activity).credentials.isSignedIn.toString()

    /** Plays a browse-tree media id (`entry|<uuid>|<position>`, `set|<fileId>`, `track|<fileId>`). */
    fun play(mediaId: String): String {
        onController { c ->
            c.setMediaItem(MediaItem.Builder().setMediaId(mediaId).build())
            c.prepare()
            c.play()
        }
        return "ok"
    }

    fun pause(): String {
        onController { it.pause() }
        return "ok"
    }

    fun resume(): String {
        onController { it.play() }
        return "ok"
    }

    fun release(): String {
        controller?.let(MediaController::releaseFuture)
        controller = null
        return "ok"
    }

    /** A MediaController is used on the thread it was built on: the main thread. */
    private fun onController(action: (MediaController) -> Unit) {
        activity.runOnUiThread {
            val future = controller()
            future.addListener({ runCatching { action(future.get()) } }, activity.mainExecutor)
        }
    }
}
