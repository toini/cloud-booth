package dev.tgd.media

import android.app.Activity
import android.app.UiModeManager
import android.content.ComponentName
import android.content.Context
import android.content.pm.ApplicationInfo
import android.content.res.Configuration
import android.os.Bundle
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.session.LibraryResult
import androidx.media3.session.MediaBrowser
import androidx.media3.session.MediaController
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionError
import androidx.media3.session.SessionResult
import androidx.media3.session.SessionToken
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.SettableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.json.JSONArray
import org.json.JSONObject

/**
 * The Dioxus phone/tablet/TV app's handle on the media service, called from Rust as a manganis FFI plugin
 * (`#[manganis::ffi("../../android/media")] extern "Kotlin" { pub type MediaBridge; … }` in
 * `crates/app/src/android/bridge.rs`, ADR 20261220-17 "Spike findings"). manganis constructs it with the
 * activity; every function is an instance method taking and returning strings (or a `Long`).
 *
 * It drives the same [PlaybackService] the car uses, through a [MediaBrowser], so the phone and TV get
 * the system media controls, the TV remote's media keys and playback with the screen off. The service runs
 * in its own process (`:playback`): this activity's process ends whenever the activity is destroyed (with
 * tao's event loop), and playback outlives it. So nothing here touches the credentials
 * or the Rust client: the UI browses the service's [BrowseTree] through the library session and signs in
 * and out with [PlaybackService]'s custom commands.
 *
 * Rules for the Rust side:
 * - Nothing here throws: a JNI call that throws would leave an exception pending in Rust's JNI env.
 *   Failures come back as JSON `{"ok":false,"message":…}`.
 * - [isSignedIn], [signInForDevelopment], [startupSignIn], [startPairing], [pollPairing], [signOut], [children],
 *   [restoredUiState], [environment] and [accessToken] block (on the service, and through it on the network): call them
 *   off the UI thread.
 * - The rest returns at once. A [MediaBrowser] lives on the main thread, so commands are posted there
 *   and [state] reads a snapshot a [Player.Listener] keeps current.
 */
class MediaBridge(private val activity: Activity) {
    private var controller: ListenableFuture<MediaBrowser>? = null
    private var back: OnBackPressedCallback? = null

    @Volatile private var snapshot = Snapshot()

    /** The UI's own state (the page's route), kept across the system dropping the activity. */
    @Volatile private var uiState = ""
    @Volatile private var restored: String? = null
    private val started = CountDownLatch(1)

    init {
        activity.runOnUiThread {
            try {
                connect()
                keepClearOfSystemBars()
                followFontScale()
                keepUiState()
                focusWebView(FOCUS_TRIES)
            } finally {
                started.countDown()
            }
        }
    }

    /**
     * The page's text follows the system font size, as `sp` does in a native app: the WebView's text zoom.
     * The WebView takes the font size only when it is created, and the activity keeps font-size changes itself
     * (configChanges), so every change is passed on here.
     */
    private fun followFontScale() {
        applyFontScale(activity.resources.configuration.fontScale)
        (activity as? ComponentActivity)?.addOnConfigurationChangedListener { applyFontScale(it.fontScale) }
    }

    private fun applyFontScale(scale: Float) {
        val zoom = if (scale.isFinite() && scale > 0f) Math.round(scale * 100) else 100
        findWebView(activity.window.decorView)?.settings?.textZoom = zoom
    }

    /**
     * Gives the WebView the window's focus once it exists: else the first D-pad key on a TV only moves Android's
     * focus onto it, and the page sees nothing.
     */
    private fun focusWebView(triesLeft: Int) {
        val view = findWebView(activity.window.decorView)
        if (view != null && (view.hasFocus() || view.requestFocus())) return
        if (triesLeft > 0) activity.window.decorView.postDelayed({ focusWebView(triesLeft - 1) }, FOCUS_RETRY_MS)
    }

    /** Saves [uiState] with the activity's state, and takes the state saved before the system dropped it. */
    private fun keepUiState() {
        val registry = (activity as? ComponentActivity)?.savedStateRegistry ?: return
        runCatching {
            restored = registry.consumeRestoredStateForKey(UI_STATE)?.getString(UI_STATE)
            registry.registerSavedStateProvider(UI_STATE) { Bundle().apply { putString(UI_STATE, uiState) } }
        }
    }

    /** The UI's state to keep (JSON, the Rust side's business). Returns at once. */
    fun saveUiState(state: String): String {
        uiState = state
        OneActivityApp.lastUiState = state
        return "ok"
    }

    /**
     * The state [saveUiState] kept before the system dropped the activity, once; "" on a fresh start.
     * Blocks until the bridge has started.
     */
    fun restoredUiState(): String = guard {
        started.await(5, TimeUnit.SECONDS)
        val state = restored ?: activity.intent?.getStringExtra(OneActivityApp.EXTRA_UI_STATE).orEmpty()
        restored = null
        activity.intent?.removeExtra(OneActivityApp.EXTRA_UI_STATE)
        state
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

    /** Whether the media service has a sign-in to play with. Blocks. */
    fun isSignedIn(): String = guard {
        appCommand(PlaybackService.COMMAND_STATUS).getBoolean(PlaybackService.KEY_SIGNED_IN).toString()
    }

    /** "true" when Android runs this as a TV app (Google TV): the UI switches to its 10-foot layout. */
    fun isTelevision(): String = guard {
        val ui = activity.getSystemService(Context.UI_MODE_SERVICE) as UiModeManager
        (ui.currentModeType == Configuration.UI_MODE_TYPE_TELEVISION).toString()
    }

    /** Whether this is a debug build: only those offer the development sign-in (as the car app does). */
    fun isDebugBuild(): String = isDebuggable().toString()

    /**
     * The development sign-in, beside pairing: a Development server with `RemoteAuth__FakeUsers`, the token is one of its keys, and an
     * optional Drive API base for `tests/e2e/fake-drive.mjs`. Debug builds only. Blocks.
     */
    fun signInForDevelopment(server: String, token: String, drive: String): String = json {
        if (!isDebuggable()) return@json fail("The development sign-in is only in debug builds.")
        if (server.isBlank() || token.isBlank()) return@json fail("Server URL and token are both needed.")
        val args = Bundle().apply {
            putString(PlaybackService.KEY_SERVER, server)
            putString(PlaybackService.KEY_TOKEN, token)
            putString(PlaybackService.KEY_DRIVE, drive)
        }
        reply(appCommand(PlaybackService.COMMAND_SIGN_IN_FOR_DEVELOPMENT, args))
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

    /**
     * Starts pairing this device from a signed-in browser (ADR 20261220-52, amendment 2026-12-21):
     * `{"ok":true,"code","url","qr":[rows of 0/1],"interval"}`. [server] empty means production; another
     * server (and [drive], a fake Drive) is for debug builds. The poll secret stays in the media service. Blocks.
     */
    fun startPairing(server: String, drive: String): String = json {
        val args = Bundle().apply {
            putString(PlaybackService.KEY_SERVER, server)
            putString(PlaybackService.KEY_DRIVE, drive)
            putString(PlaybackService.KEY_NAME, deviceName())
        }
        val r = appCommand(PlaybackService.COMMAND_PAIR_START, args)
        val out = reply(r)
        if (out.getBoolean("ok")) {
            out.put("code", r.getString(PlaybackService.KEY_CODE))
                .put("url", r.getString(PlaybackService.KEY_URL))
                .put("qr", JSONArray(r.getStringArrayList(PlaybackService.KEY_QR) ?: arrayListOf<String>()))
                .put("interval", r.getLong(PlaybackService.KEY_INTERVAL, 3))
        }
        out
    }

    /** One poll of the pairing: `{"ok":true,"status":"pending"|"signed_in"|"expired","message"}`. Blocks. */
    fun pollPairing(): String = json {
        val r = appCommand(PlaybackService.COMMAND_PAIR_POLL)
        reply(r).put("status", r.getString(PlaybackService.KEY_STATUS).orEmpty())
    }

    /** What the approve page calls this device. */
    private fun deviceName(): String {
        val ui = activity.getSystemService(Context.UI_MODE_SERVICE) as UiModeManager
        val kind = if (ui.currentModeType == Configuration.UI_MODE_TYPE_TELEVISION) "TV" else "phone"
        return "Cloud Booth on ${android.os.Build.MODEL} ($kind)"
    }

    /** Forgets this device's sign-in and stops playback. Blocks (the server revokes a device session). */
    fun signOut(): String = json { reply(appCommand(PlaybackService.COMMAND_SIGN_OUT)) }

    /**
     * A browse node's children as `{"ok":true,"items":[{id,title,subtitle,browsable,playable,durationMs}]}`.
     * Ids are [BrowseTree]'s (`root`, `sets`, `playlists`, `folder|<i>`, `playlist|<uuid>`, `entry|…`, `set|…`).
     * `{"ok":false,"signedOut":true}` when there is no usable sign-in. Blocks on the first load of the collection.
     */
    fun children(parentId: String): String = json {
        val result: LibraryResult<com.google.common.collect.ImmutableList<MediaItem>> =
            onBrowser(LIBRARY_TIMEOUT_S) { it.getChildren(parentId, 0, Int.MAX_VALUE, null) }
        if (result.resultCode == SessionError.ERROR_SESSION_AUTHENTICATION_EXPIRED) {
            return@json fail("Not signed in.").put("signedOut", true)
        }
        val items = result.value
        if (result.resultCode != LibraryResult.RESULT_SUCCESS || items == null) {
            return@json fail(result.sessionError?.message ?: "Nothing at $parentId.")
        }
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

    /**
     * Where the app's shared pages (the web UI's, on Android) keep their data and reach the API:
     * `{"server","drive","filesDir","cacheDir"}`. `server` is "" when signed out.
     */
    fun environment(): String = json {
        val env = appCommand(PlaybackService.COMMAND_ENVIRONMENT)
        ok()
            .put("server", env.getString(PlaybackService.KEY_SERVER).orEmpty())
            .put("drive", env.getString(PlaybackService.KEY_DRIVE).orEmpty())
            .put("filesDir", activity.filesDir.absolutePath)
            .put("cacheDir", activity.cacheDir.absolutePath)
    }

    /**
     * A current Google access token for the Drive API and the server's API, `{"ok":true,"token":…}`, refreshed
     * from the device session when [force] is "true" or it is about to expire. Blocks. Never logged.
     */
    fun accessToken(force: String): String = json {
        val reply = appCommand(
            PlaybackService.COMMAND_ACCESS_TOKEN,
            Bundle().apply { putBoolean(PlaybackService.KEY_FORCE, force == "true") },
        )
        if (!reply.getBoolean(PlaybackService.KEY_OK)) return@json reply(reply)
        ok().put("token", reply.getString(PlaybackService.KEY_TOKEN).orEmpty())
    }

    /** A log line from Rust, to logcat under `CloudBooth`. Never a token. */
    fun log(line: String): String {
        android.util.Log.i("CloudBooth", line)
        return "ok"
    }

    /**
     * Queues Drive files and starts at one of them: `{"items":[{"id","preview","title","artist"}],"index","startMs","play"}`.
     * Each becomes `file|<id>` ([BrowseTree.fileItem]); one with `preview` streams from that route instead of Drive; `play` false only loads (a restored track, paused).
     */
    fun playFiles(request: String): String = guard {
        val o = JSONObject(request)
        val items = fileItems(o.optJSONArray("items"))
        val index = o.optInt("index", 0).coerceIn(0, (items.size - 1).coerceAtLeast(0))
        val startMs = o.optLong("startMs", 0L).coerceAtLeast(0L)
        val play = o.optBoolean("play", true)
        command {
            it.setMediaItems(items, index, startMs)
            it.prepare()
            it.playWhenReady = play
        }
    }

    /**
     * What follows the current item, so the service plays on with the screen off: replaces every item after
     * the current one with these (`{"items":[…]}`, none to end there).
     */
    fun setNext(request: String): String = guard {
        val items = fileItems(JSONObject(request).optJSONArray("items"))
        command {
            val after = it.currentMediaItemIndex + 1
            if (after < it.mediaItemCount) it.removeMediaItems(after, it.mediaItemCount)
            if (items.isNotEmpty()) it.addMediaItems(items)
        }
    }

    /** Where the playing file stops (`{"id","endMs"}`, null for its own end), as when a preview set starts or ends. */
    fun setEnd(request: String): String = guard {
        val o = JSONObject(request)
        val id = BrowseTree.FILE_PREFIX + o.optString("id")
        command {
            val item = it.currentMediaItem?.takeIf { playing -> playing.mediaId == id } ?: return@command
            val extras = Bundle(item.mediaMetadata.extras ?: Bundle.EMPTY)
            extras.remove(BrowseTree.EXTRA_END_MS)
            if (!o.isNull("endMs")) extras.putLong(BrowseTree.EXTRA_END_MS, o.getLong("endMs"))
            val metadata = item.mediaMetadata.buildUpon().setExtras(extras).build()
            it.replaceMediaItem(it.currentMediaItemIndex, item.buildUpon().setMediaMetadata(metadata).build())
        }
    }

    /** Opens an http(s) page (a store's) in the system's browser. */
    fun openUrl(url: String): String = guard {
        if (!url.startsWith("https://") && !url.startsWith("http://")) return@guard "error: not a web address"
        val intent = android.content.Intent(android.content.Intent.ACTION_VIEW, android.net.Uri.parse(url))
            .addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
        activity.runOnUiThread { runCatching { activity.startActivity(intent) } }
        "ok"
    }

    /** Stops and empties the queue. */
    fun stop(): String = command {
        it.stop()
        it.clearMediaItems()
    }

    /** Plays a browse-tree media id; an entry queues its playlist from there (the service decides). */
    fun play(mediaId: String): String = command {
        it.setMediaItem(MediaItem.Builder().setMediaId(mediaId).build())
        it.prepare()
        it.play()
    }

    fun pause(): String = command { it.pause() }

    fun resume(): String = command(::start)

    /** Media3's `play()` does nothing on a player that has ended; the web's `<audio>` starts over, and so does this. */
    private fun start(player: Player) {
        when (player.playbackState) {
            Player.STATE_IDLE -> player.prepare()
            Player.STATE_ENDED -> player.seekToDefaultPosition()
        }
        player.play()
    }

    /** Play/pause, as the TV remote's centre-of-media key does. */
    fun toggle(): String = command {
        if (it.isPlaying) {
            it.pause()
        } else {
            start(it)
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
        // Another controller (a headset, the lock screen) may have moved it: read the position again for the next call.
        if (s.playing) activity.runOnUiThread { controller?.takeIf { it.isDone }?.let { f -> runCatching { capture(f.get()) } } }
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
            .put("ended", s.ended)
            .put("idle", s.idle)
            .put("index", s.index)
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

    /** What the player needs to know of a queued file: when it plays, which part of it, and how it is mixed. */
    private fun extrasOf(item: JSONObject) = Bundle().apply {
        putBoolean(BrowseTree.EXTRA_WAITS, item.optBoolean("waits"))
        putBoolean(BrowseTree.EXTRA_MIX, item.optBoolean("mix"))
        if (!item.isNull("bpm")) putDouble(BrowseTree.EXTRA_BPM, item.getDouble("bpm"))
        if (!item.isNull("gridMs")) putDouble(BrowseTree.EXTRA_GRID_MS, item.getDouble("gridMs"))
        if (!item.isNull("startMs")) putLong(BrowseTree.EXTRA_START_MS, item.getLong("startMs"))
        if (!item.isNull("endMs")) putLong(BrowseTree.EXTRA_END_MS, item.getLong("endMs"))
    }

    private fun fileItems(array: JSONArray?): List<MediaItem> {
        if (array == null) return emptyList()
        return (0 until array.length()).mapNotNull { i ->
            val item = array.optJSONObject(i) ?: return@mapNotNull null
            val id = item.optString("id").takeIf { it.isNotEmpty() } ?: return@mapNotNull null
            val title = item.optString("title").ifEmpty { null }
            val artist = item.optString("artist").ifEmpty { null }
            val preview = if (item.isNull("preview")) null else item.optString("preview").ifEmpty { null }
            MediaItem.Builder()
                .setMediaId(BrowseTree.FILE_PREFIX + id)
                .setRequestMetadata(
                    MediaItem.RequestMetadata.Builder().setMediaUri(preview?.let(android.net.Uri::parse)).build(),
                )
                .setMediaMetadata(
                    androidx.media3.common.MediaMetadata.Builder()
                        .setTitle(title)
                        .setDisplayTitle(title)
                        .setArtist(artist)
                        .setSubtitle(artist)
                        .setExtras(extrasOf(item))
                        .build(),
                )
                .build()
        }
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
        val ended: Boolean = false,
        val idle: Boolean = true,
        val index: Int = -1,
        val at: Long = 0,
    )

    /** Main thread only. */
    private fun connect(): ListenableFuture<MediaBrowser> {
        controller?.let { current ->
            // A browser whose service went away (its process died) is useless: connect again.
            val gone = current.isDone && runCatching { !current.get().isConnected }.getOrDefault(true)
            if (!gone) return current
            MediaController.releaseFuture(current)
        }
        val future = MediaBrowser.Builder(
            activity,
            SessionToken(activity, ComponentName(activity, PlaybackService::class.java)),
        ).setListener(object : MediaBrowser.Listener {
            override fun onDisconnected(controller: MediaController) {
                snapshot = snapshot.copy(connected = false, playing = false)
            }
        }).buildAsync()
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
            error = error?.let { it.message ?: activity.getString(R.string.tgd_something_failed) },
            ended = p.playbackState == Player.STATE_ENDED,
            idle = p.playbackState == Player.STATE_IDLE,
            index = if (item == null) -1 else p.currentMediaItemIndex,
            at = SystemClock.elapsedRealtime(),
        )
    }

    /**
     * Calls the browser on the main thread, once it is connected, and waits here for the answer. Not on the
     * main thread: the answer arrives there.
     */
    private fun <T> onBrowser(timeoutS: Long, call: (MediaBrowser) -> ListenableFuture<T>): T {
        val pending = SettableFuture.create<ListenableFuture<T>>()
        activity.runOnUiThread {
            try {
                val future = connect()
                future.addListener({
                    try {
                        pending.set(call(future.get()))
                    } catch (e: Throwable) {
                        pending.setException(e)
                    }
                }, activity.mainExecutor)
            } catch (e: Throwable) {
                pending.setException(e)
            }
        }
        return pending.get(CONNECT_TIMEOUT_S, TimeUnit.SECONDS).get(timeoutS, TimeUnit.SECONDS)
    }

    /** Sends one of [PlaybackService.APP_COMMANDS] and waits for its reply's extras. */
    private fun appCommand(action: String, args: Bundle = Bundle.EMPTY): Bundle {
        val result = onBrowser(LIBRARY_TIMEOUT_S) { it.sendCustomCommand(SessionCommand(action, Bundle.EMPTY), args) }
        if (result.resultCode != SessionResult.RESULT_SUCCESS) {
            return Bundle().apply {
                putBoolean(PlaybackService.KEY_OK, false)
                putString(PlaybackService.KEY_MESSAGE, result.sessionError?.message ?: "The media service refused ($action).")
            }
        }
        return result.extras
    }

    /** A command's reply as the JSON the Rust side reads. */
    private fun reply(extras: Bundle): JSONObject {
        val ok = extras.getBoolean(PlaybackService.KEY_OK)
        val message = extras.getString(PlaybackService.KEY_MESSAGE).orEmpty()
        return JSONObject().put("ok", ok).put("message", message).put("signedOut", !ok && message == "Not signed in.")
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

    private companion object {
        const val UI_STATE = "dev.tgd.media.ui_state"
        const val FOCUS_TRIES = 20
        const val FOCUS_RETRY_MS = 250L
        const val CONNECT_TIMEOUT_S = 15L
        // The first load of the collection reads it from Drive.
        const val LIBRARY_TIMEOUT_S = 120L
    }

    private fun fail(message: String) = JSONObject().put("ok", false).put("message", message)

    private inline fun json(block: () -> JSONObject): String = try {
        block().toString()
    } catch (e: SignedOutException) {
        fail("Not signed in.").put("signedOut", true).toString()
    } catch (e: Throwable) {
        fail(Failures.readable(activity, "a command", e)).toString()
    }

    private inline fun guard(block: () -> String): String = try {
        block()
    } catch (e: Throwable) {
        "error: ${e.javaClass.simpleName}"
    }
}
