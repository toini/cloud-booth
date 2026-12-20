package dev.tgd.media

import android.app.Activity
import android.app.UiModeManager
import android.content.ComponentName
import android.content.Context
import android.content.pm.ApplicationInfo
import android.content.res.Configuration
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.session.MediaController
import androidx.media3.session.SessionToken
import com.google.common.util.concurrent.ListenableFuture
import org.json.JSONArray
import org.json.JSONObject

/**
 * The Dioxus phone/tablet/TV app's handle on the media service, called from Rust as a manganis FFI plugin
 * (`#[manganis::ffi("../../android/media")] extern "Kotlin" { pub type MediaBridge; … }` in
 * `crates/app/src/android/bridge.rs`, ADR 20261220-17 "Spike findings"). manganis constructs it with the
 * activity; every function is an instance method taking and returning strings (or a `Long`).
 *
 * It drives the same [PlaybackService] the car uses, through a [MediaController], so the phone and TV get
 * the system media controls, the TV remote's media keys and playback with the screen off. The UI browses
 * the same [BrowseTree] and signs in through the same [TgdRepository], so ids and credentials are shared.
 *
 * Rules for the Rust side:
 * - Nothing here throws: a JNI call that throws would leave an exception pending in Rust's JNI env.
 *   Failures come back as JSON `{"ok":false,"message":…}`.
 * - [signInForDevelopment], [startupSignIn] and [children] block on the network: call them off the UI thread.
 * - The rest returns at once. A [MediaController] lives on the main thread, so commands are posted there
 *   and [state] reads a snapshot a [Player.Listener] keeps current.
 */
class MediaBridge(private val activity: Activity) {
    private val repo = TgdRepository.get(activity)
    private var controller: ListenableFuture<MediaController>? = null
    private var back: OnBackPressedCallback? = null

    @Volatile private var snapshot = Snapshot()

    init {
        activity.runOnUiThread {
            connect()
            keepClearOfSystemBars()
        }
    }

    /**
     * Android 15+ draws apps edge to edge; the WebView knows nothing of the status and navigation bars, and
     * adjustResize no longer shrinks it for the keyboard, so the keyboard is padded away too (else it covers the field).
     */
    private fun keepClearOfSystemBars() {
        if (android.os.Build.VERSION.SDK_INT < 30) return
        // The page is dark: so are the bars behind it, with light icons.
        activity.window.decorView.setBackgroundColor(0xFF1A1A1A.toInt())
        activity.window.insetsController?.setSystemBarsAppearance(
            0,
            android.view.WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                android.view.WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS,
        )
        val content = activity.findViewById<View>(android.R.id.content) ?: return
        content.setOnApplyWindowInsetsListener { v, insets ->
            val bars = insets.getInsets(
                android.view.WindowInsets.Type.systemBars() or android.view.WindowInsets.Type.ime(),
            )
            v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            insets
        }
        content.requestApplyInsets()
    }

    /** The spike's round trip: proves the module, the service and Media3 are wired. */
    fun ping(msg: String): String = "kotlin got: $msg, media3 ${androidx.media3.common.MediaLibraryInfo.VERSION}"

    /** Whether the media service has a sign-in to play with. */
    fun isSignedIn(): String = guard { repo.credentials.isSignedIn.toString() }

    /** "true" when Android runs this as a TV app (Google TV): the UI switches to its 10-foot layout. */
    fun isTelevision(): String = guard {
        val ui = activity.getSystemService(Context.UI_MODE_SERVICE) as UiModeManager
        (ui.currentModeType == Configuration.UI_MODE_TYPE_TELEVISION).toString()
    }

    /** Whether this is a debug build: only those offer the development sign-in (as the car app does). */
    fun isDebugBuild(): String = isDebuggable().toString()

    /**
     * The development sign-in (ADR 20261220-52 is not wired for the phone/TV yet, see `GoogleSignIn` in
     * the car app): a Development server with `RemoteAuth__FakeUsers`, the token is one of its keys, and an
     * optional Drive API base for `tests/e2e/fake-drive.mjs`. Debug builds only. Blocks.
     */
    fun signInForDevelopment(server: String, token: String, drive: String): String = json {
        if (!isDebuggable()) return@json fail("The development sign-in is only in debug builds.")
        if (server.isBlank() || token.isBlank()) return@json fail("Server URL and token are both needed.")
        repo.credentials.signInForDevelopment(server.trim(), token.trim(), drive.trim().ifEmpty { null })
        repo.reset()
        val library = repo.loadLibrary(force = true)
        PlaybackService.signInChanged()
        ok().put("message", "Signed in: ${library.sets.size} sets, ${library.playableTrackCount} playable tracks.")
    }

    /**
     * The same development sign-in from the launch intent's extras `server`, `token` and `drive`, so an emulator
     * or TV run is scriptable (`adb shell am start -n io.github.toini.cloudbooth/dev.dioxus.main.MainActivity
     * --es server … --es token … --es drive …`). `{"ok":false}` with no message when there are no extras. Blocks.
     */
    fun startupSignIn(): String {
        val intent = activity.intent
        val server = intent?.getStringExtra("server")
        val token = intent?.getStringExtra("token")
        if (server == null || token == null) return JSONObject().put("ok", false).toString()
        // Only once: a configuration change re-creates nothing here, but a second call must not sign in again.
        intent.removeExtra("token")
        return signInForDevelopment(server, token, intent.getStringExtra("drive") ?: "")
    }

    /** Forgets this device's sign-in and stops playback. Blocks (the server revokes a device session). */
    fun signOut(): String = json {
        onController { it.stop(); it.clearMediaItems() }
        repo.signOut()
        PlaybackService.signInChanged()
        ok()
    }

    /**
     * A browse node's children as `{"ok":true,"items":[{id,title,subtitle,browsable,playable,durationMs}]}`.
     * Ids are [BrowseTree]'s (`root`, `sets`, `playlists`, `folder|<i>`, `playlist|<uuid>`, `entry|…`, `set|…`).
     * `{"ok":false,"signedOut":true}` when there is no usable sign-in. Blocks on the first load of the collection.
     */
    fun children(parentId: String): String = json {
        if (!repo.credentials.isSignedIn) return@json fail("Not signed in.").put("signedOut", true)
        val items = BrowseTree.children(parentId, repo.loadLibrary(), repo.recent.all())
            ?: return@json fail("Nothing at $parentId.")
        val array = JSONArray()
        for (item in items) {
            val m = item.mediaMetadata
            array.put(
                JSONObject()
                    .put("id", item.mediaId)
                    .put("title", m.title?.toString() ?: "")
                    .put("subtitle", m.subtitle?.toString() ?: m.artist?.toString() ?: "")
                    .put("browsable", m.isBrowsable == true)
                    .put("playable", m.isPlayable == true)
                    .put("durationMs", m.durationMs ?: 0L),
            )
        }
        ok().put("items", array)
    }

    /** Plays a browse-tree media id; an entry queues its playlist from there (the service decides). */
    fun play(mediaId: String): String = command {
        it.setMediaItem(MediaItem.Builder().setMediaId(mediaId).build())
        it.prepare()
        it.play()
    }

    fun pause(): String = command { it.pause() }

    fun resume(): String = command {
        if (it.playbackState == Player.STATE_IDLE) it.prepare()
        it.play()
    }

    /** Play/pause, as the TV remote's centre-of-media key does. */
    fun toggle(): String = command {
        if (it.isPlaying) {
            it.pause()
        } else {
            if (it.playbackState == Player.STATE_IDLE) it.prepare()
            it.play()
        }
    }

    fun next(): String = command { it.seekToNextMediaItem() }

    fun previous(): String = command { it.seekToPrevious() }

    fun seekTo(positionMs: Long): String = command { it.seekTo(positionMs) }

    /**
     * What is playing, as `{"connected","playing","buffering","mediaId","title","subtitle","positionMs",
     * "durationMs","hasNext","hasPrevious","error"}`. The position runs on from the last event while playing.
     */
    fun state(): String {
        val s = snapshot
        val position = if (s.playing) s.positionMs + (SystemClock.elapsedRealtime() - s.at) else s.positionMs
        return JSONObject()
            .put("connected", s.connected)
            .put("playing", s.playing)
            .put("buffering", s.buffering)
            .put("mediaId", s.mediaId ?: "")
            .put("title", s.title)
            .put("subtitle", s.subtitle)
            .put("positionMs", if (s.durationMs > 0) minOf(position, s.durationMs) else position)
            .put("durationMs", s.durationMs)
            .put("hasNext", s.hasNext)
            .put("hasPrevious", s.hasPrevious)
            .put("error", s.error ?: "")
            .toString()
    }

    /**
     * While "true", Android's Back (the TV remote's too) goes to the UI instead of closing the app: it raises
     * `tgd-back` on the page's `window`, and the UI goes up one level. The UI turns it off at its top level.
     */
    fun setBackEnabled(enabled: String): String = guard {
        val on = enabled == "true"
        activity.runOnUiThread {
            val host = activity as? ComponentActivity ?: return@runOnUiThread
            val callback = back ?: object : OnBackPressedCallback(false) {
                override fun handleOnBackPressed() {
                    findWebView(host.window.decorView)
                        ?.evaluateJavascript("window.dispatchEvent(new Event('tgd-back'))", null)
                }
            }.also {
                back = it
                host.onBackPressedDispatcher.addCallback(host, it)
            }
            callback.isEnabled = on
        }
        "ok"
    }

    fun release(): String {
        activity.runOnUiThread {
            controller?.let(MediaController::releaseFuture)
            controller = null
        }
        return "ok"
    }

    // --- internals ---

    private data class Snapshot(
        val connected: Boolean = false,
        val playing: Boolean = false,
        val buffering: Boolean = false,
        val mediaId: String? = null,
        val title: String = "",
        val subtitle: String = "",
        val positionMs: Long = 0,
        val durationMs: Long = 0,
        val hasNext: Boolean = false,
        val hasPrevious: Boolean = false,
        val error: String? = null,
        val at: Long = 0,
    )

    /** Main thread only. */
    private fun connect(): ListenableFuture<MediaController> {
        controller?.let { return it }
        val future = MediaController.Builder(
            activity,
            SessionToken(activity, ComponentName(activity, PlaybackService::class.java)),
        ).buildAsync()
        controller = future
        future.addListener({
            val c = runCatching { future.get() }.getOrNull() ?: return@addListener
            c.addListener(object : Player.Listener {
                override fun onEvents(player: Player, events: Player.Events) = capture(player)
            })
            capture(c)
        }, activity.mainExecutor)
        return future
    }

    /** Main thread only: copies the player's state into [snapshot]. */
    private fun capture(p: Player) {
        val item = p.currentMediaItem
        val m = p.mediaMetadata
        val error: PlaybackException? = p.playerError
        snapshot = Snapshot(
            connected = true,
            playing = p.isPlaying,
            buffering = p.playbackState == Player.STATE_BUFFERING,
            mediaId = item?.mediaId,
            title = m.title?.toString() ?: "",
            subtitle = m.subtitle?.toString() ?: m.artist?.toString() ?: "",
            positionMs = p.currentPosition.coerceAtLeast(0),
            durationMs = p.duration.takeIf { it > 0 } ?: 0,
            hasNext = p.hasNextMediaItem(),
            hasPrevious = p.hasPreviousMediaItem(),
            error = error?.let { "${it.errorCodeName}: ${it.message ?: ""}" },
            at = SystemClock.elapsedRealtime(),
        )
    }

    /** Runs [action] on the controller, on the main thread, once it is connected. */
    private fun onController(action: (MediaController) -> Unit) {
        activity.runOnUiThread {
            val future = connect()
            future.addListener({
                runCatching {
                    val c = future.get()
                    action(c)
                    capture(c)
                }
            }, activity.mainExecutor)
        }
    }

    private fun command(action: (MediaController) -> Unit): String = guard {
        onController(action)
        "ok"
    }

    private fun findWebView(view: View): WebView? {
        if (view is WebView) return view
        if (view is ViewGroup) {
            for (i in 0 until view.childCount) findWebView(view.getChildAt(i))?.let { return it }
        }
        return null
    }

    private fun isDebuggable(): Boolean = (activity.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0

    private fun ok() = JSONObject().put("ok", true)

    private fun fail(message: String) = JSONObject().put("ok", false).put("message", message)

    private inline fun json(block: () -> JSONObject): String = try {
        block().toString()
    } catch (e: SignedOutException) {
        fail("Not signed in.").put("signedOut", true).toString()
    } catch (e: Throwable) {
        // The message names the failure, never a token.
        fail("${e.javaClass.simpleName}: ${e.message ?: ""}").toString()
    }

    private inline fun guard(block: () -> String): String = try {
        block()
    } catch (e: Throwable) {
        "error: ${e.javaClass.simpleName}"
    }
}
