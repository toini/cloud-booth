package dev.tgd.media

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioAttributes as PlatformAudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.net.wifi.WifiManager
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.util.Log
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.SimpleBasePlayer
import androidx.media3.common.util.UnstableApi
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.SettableFuture
import dev.tgd.ffi.DjEvent
import dev.tgd.ffi.DjItem
import dev.tgd.ffi.DjPlayer
import dev.tgd.ffi.StreamUrls
import dev.tgd.ffi.TgdException
import java.nio.ByteBuffer
import java.util.concurrent.Executors

/**
 * The Media3 state for the engine's flags. An empty queue is IDLE, also when prepared: the car prepares the session when it
 * connects, before anything is queued, and draws a player bar for any other state. Media3 throws on an error outside IDLE,
 * and on loading in IDLE or ENDED.
 */
internal fun playbackState(empty: Boolean, prepared: Boolean, failed: Boolean, ended: Boolean, loaded: Boolean): Int = when {
    empty || !prepared || failed -> Player.STATE_IDLE
    ended -> Player.STATE_ENDED
    !loaded -> Player.STATE_BUFFERING
    else -> Player.STATE_READY
}

/**
 * The session's [Player], playing through the Rust DJ engine (ADR 20261220-83 §5): gapless hand-overs, and beat-matched
 * transitions between tracks that have a beatgrid. Recorded sets follow gaplessly.
 *
 * - State lives on the main looper. Engine calls that open a stream block on the network, so they run on [worker] and
 *   post their result back.
 * - An audio thread renders 10 ms at a time into a float [AudioTrack]; it stops writing while paused.
 * - It handles audio focus, becoming-noisy and the wake and Wi-Fi locks itself, which ExoPlayer used to do.
 */
@UnstableApi
class EnginePlayer(
    private val context: Context,
    streamUrl: (fileId: String, fresh: Boolean) -> String,
    /** The error to show for a track that failed: the service knows whether the sign-in is what is missing. */
    private val errorFor: (Throwable) -> PlaybackException,
) : SimpleBasePlayer(Looper.getMainLooper()) {

    private class Entry(val id: Long, val item: MediaItem) {
        /** Where it starts and ends when nobody says otherwise: a preview set's range. */
        val startMs = longExtra(BrowseTree.EXTRA_START_MS) ?: 0L
        val endMs = longExtra(BrowseTree.EXTRA_END_MS)

        private fun longExtra(key: String): Long? = item.mediaMetadata.extras?.takeIf { it.containsKey(key) }?.getLong(key)
    }

    private val main = Handler(Looper.getMainLooper())
    private val worker = Executors.newSingleThreadExecutor { Thread(it, "dj-control") }
    private val rate = AudioTrack.getNativeOutputSampleRate(AudioManager.STREAM_MUSIC).takeIf { it > 0 } ?: 48_000
    private val dj = DjPlayer(rate.toUInt(), object : StreamUrls {
        override fun streamUrl(fileId: String, fresh: Boolean): String = streamUrl(fileId, fresh)
    })

    private var nextId = 1L
    private var entries: List<Entry> = emptyList()
    private var index = 0
    private var playWhenReady = false
    private var prepared = false
    /** The engine plays [index]'s entry; false while it loads, and after an end, a stop or an error. */
    private var loaded = false
    private var ended = false
    private var error: PlaybackException? = null
    /** The entry queued in the engine behind the playing one. */
    private var queuedId: Long? = null
    private var lastPositionMs = 0L
    /** When Next was pressed with no item after this one, until that item comes. */
    private var nextAskedAtMs: Long? = null
    /** Where the engine stops the playing entry; null at the end of its file. */
    private var endMs: Long? = null
    /** Each entry's length from its file, once the engine has opened it; the metadata's PLAYTIME can be off. */
    private val durationsMs = HashMap<Long, Long>()
    /** Bumped by every load, so the result of an older one is ignored. */
    private var loadToken = 0

    private val audio = AudioOutput()
    private val audioManager = context.getSystemService(AudioManager::class.java)
    private val attributes = AudioAttributes.Builder().setUsage(C.USAGE_MEDIA).setContentType(C.AUDIO_CONTENT_TYPE_MUSIC).build()
    private val platformAttributes = PlatformAudioAttributes.Builder()
        .setUsage(PlatformAudioAttributes.USAGE_MEDIA)
        .setContentType(PlatformAudioAttributes.CONTENT_TYPE_MUSIC)
        .build()
    private val focusRequest = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
        .setAudioAttributes(platformAttributes)
        .setOnAudioFocusChangeListener(::onFocusChange, main)
        .build()
    private var resumeOnFocusGain = false
    private val wakeLock = context.getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "tgd:dj").apply { setReferenceCounted(false) }
    @Suppress("DEPRECATION")
    private val wifiLock = context.applicationContext.getSystemService(WifiManager::class.java)
        .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "tgd:dj").apply { setReferenceCounted(false) }
    private var noisyRegistered = false
    private val noisy = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) setPlayWhenReadyFromInside(false)
        }
    }

    init {
        audio.start()
    }

    override fun getState(): State {
        val playlist = entries.map { e ->
            val durationMs = durationsMs[e.id] ?: e.item.mediaMetadata.durationMs
            MediaItemData.Builder(e.id)
                .setMediaItem(e.item)
                .setDurationUs(if (durationMs != null && durationMs > 0) durationMs * 1000 else C.TIME_UNSET)
                .setIsSeekable(true)
                .build()
        }
        val playbackState = playbackState(entries.isEmpty(), prepared, error != null, ended, loaded)
        return State.Builder()
            .setAvailableCommands(COMMANDS)
            .setPlaylist(playlist)
            .setCurrentMediaItemIndex(if (entries.isEmpty()) C.INDEX_UNSET else index)
            .setPlayWhenReady(playWhenReady, Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST)
            .setPlaybackState(playbackState)
            .setPlayerError(error)
            .setIsLoading(playbackState == Player.STATE_BUFFERING)
            .setAudioAttributes(attributes)
            .setContentPositionMs { positionMs() }
            .build()
    }

    private fun positionMs(): Long {
        if (loaded) {
            val id = entries.getOrNull(index)?.id ?: return lastPositionMs
            dj.positionMs(id.toULong())?.let { lastPositionMs = it.toLong() }
        }
        return lastPositionMs
    }

    override fun handleSetMediaItems(mediaItems: MutableList<MediaItem>, startIndex: Int, startPositionMs: Long): ListenableFuture<*> {
        entries = mediaItems.map { Entry(nextId++, it) }
        index = if (startIndex == C.INDEX_UNSET) 0 else startIndex.coerceIn(0, (entries.size - 1).coerceAtLeast(0))
        val position = if (startPositionMs == C.TIME_UNSET) 0 else startPositionMs
        return if (prepared && entries.isNotEmpty()) load(index, position) else {
            unload(position)
            Futures.immediateVoidFuture()
        }
    }

    override fun handlePrepare(): ListenableFuture<*> {
        prepared = true
        error = null
        if (entries.isEmpty()) return Futures.immediateVoidFuture()
        return load(index, if (ended) 0 else lastPositionMs)
    }

    override fun handleSetPlayWhenReady(playWhenReady: Boolean): ListenableFuture<*> {
        this.playWhenReady = playWhenReady
        updateOutput()
        return Futures.immediateVoidFuture()
    }

    override fun handleSeek(mediaItemIndex: Int, positionMs: Long, seekCommand: Int): ListenableFuture<*> {
        // Next at the end of the queue names no item: stay, rather than start the track again. The app queues one track ahead,
        // so a second quick press can come before the track it asks for: [handleAddMediaItems] carries it out.
        val next = seekCommand == Player.COMMAND_SEEK_TO_NEXT || seekCommand == Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM
        if (next && mediaItemIndex == C.INDEX_UNSET) {
            nextAskedAtMs = SystemClock.elapsedRealtime()
            return Futures.immediateVoidFuture()
        }
        val target = if (mediaItemIndex == C.INDEX_UNSET) index else mediaItemIndex
        if (target !in entries.indices) return Futures.immediateVoidFuture()
        val position = if (positionMs == C.TIME_UNSET) entries[target].startMs else positionMs
        if (!prepared) {
            index = target
            lastPositionMs = position
            return Futures.immediateVoidFuture()
        }
        if (target == index && loaded && !ended) {
            lastPositionMs = position
            Log.i(TAG, "seek to $position ms")
            // Past the end of a preview: the listener wants to hear the rest.
            val pastEnd = endMs?.let { position >= it } == true
            if (pastEnd) endMs = null
            return onWorker {
                if (pastEnd) dj.setEnd(null)
                dj.seek(position.toULong())
            }
        }
        // The track played to its end and stopped there: another one, asked for, plays.
        if (ended && target != index) playWhenReady = true
        return load(target, position)
    }

    override fun handleStop(): ListenableFuture<*> {
        prepared = false
        error = null
        unload(lastPositionMs)
        return onWorker { dj.stop() }
    }

    override fun handleRelease(): ListenableFuture<*> {
        prepared = false
        loaded = false
        audio.finish()
        abandonFocus()
        releaseLocks()
        worker.execute { dj.close() }
        worker.shutdown()
        return Futures.immediateVoidFuture()
    }

    override fun handleAddMediaItems(index: Int, mediaItems: MutableList<MediaItem>): ListenableFuture<*> {
        entries = entries.toMutableList().apply { addAll(index, mediaItems.map { Entry(nextId++, it) }) }
        if (index <= this.index && entries.size > mediaItems.size) this.index += mediaItems.size
        val asked = nextAskedAtMs
        nextAskedAtMs = null
        if (prepared && asked != null && SystemClock.elapsedRealtime() - asked < NEXT_WAITS_MS && this.index + 1 in entries.indices) {
            if (ended) playWhenReady = true
            return load(this.index + 1, entries[this.index + 1].startMs)
        }
        return syncQueued()
    }

    override fun handleRemoveMediaItems(fromIndex: Int, toIndex: Int): ListenableFuture<*> {
        val playingRemoved = index in fromIndex until toIndex
        entries = entries.toMutableList().apply { subList(fromIndex, toIndex).clear() }
        if (index >= toIndex) index -= toIndex - fromIndex
        if (entries.isEmpty()) {
            index = 0
            unload(0)
            return onWorker { dj.stop() }
        }
        if (playingRemoved) {
            index = fromIndex.coerceAtMost(entries.size - 1)
            return if (prepared) load(index, 0) else Futures.immediateVoidFuture()
        }
        return syncQueued()
    }

    override fun handleMoveMediaItems(fromIndex: Int, toIndex: Int, newIndex: Int): ListenableFuture<*> {
        val playing = entries.getOrNull(index)
        val list = entries.toMutableList()
        val moved = list.subList(fromIndex, toIndex).toList()
        list.subList(fromIndex, toIndex).clear()
        list.addAll(newIndex.coerceAtMost(list.size), moved)
        entries = list
        index = playing?.let { entries.indexOf(it) }?.takeIf { it >= 0 } ?: 0
        return syncQueued()
    }

    override fun handleReplaceMediaItems(fromIndex: Int, toIndex: Int, mediaItems: MutableList<MediaItem>): ListenableFuture<*> {
        val playing = entries.getOrNull(index)
        val same = mediaItems.singleOrNull()?.takeIf { it.mediaId == playing?.item?.mediaId }
        if (playing != null && same != null && fromIndex == index && toIndex == index + 1) {
            // The playing track, with another end: it plays on.
            val entry = Entry(playing.id, same)
            entries = entries.toMutableList().apply { set(index, entry) }
            if (!loaded || endMs == entry.endMs) return Futures.immediateVoidFuture()
            val end = entry.endMs?.takeIf { it > positionMs() }
            endMs = end
            return onWorker { dj.setEnd(end?.toULong()) }
        }
        handleRemoveMediaItems(fromIndex, toIndex)
        return handleAddMediaItems(fromIndex.coerceAtMost(entries.size), mediaItems)
    }

    /** The entry that plays by itself after entry [at]: none when it waits to be asked for ([BrowseTree.EXTRA_WAITS]). */
    private fun following(at: Int): Entry? = entries.getOrNull(at + 1)?.takeUnless { BrowseTree.waits(it.item) }

    /** Plays entry [at] from [positionMs], then queues the one after it. */
    private fun load(at: Int, positionMs: Long): ListenableFuture<*> {
        val token = ++loadToken
        nextAskedAtMs = null
        index = at
        loaded = false
        ended = false
        error = null
        queuedId = null
        lastPositionMs = positionMs
        val entry = entries[at]
        val end = entry.endMs?.takeIf { it > positionMs }
        endMs = end
        val next = following(at)
        val done = SettableFuture.create<Unit>()
        updateOutput()
        worker.execute {
            val failure = runCatching { dj.play(djItem(entry, positionMs, end, mix = false)) }.exceptionOrNull()
            val queued = if (failure == null && next != null) enqueue(entry, next) else null
            val durations = listOfNotNull(entry, next).mapNotNull { e -> dj.durationMs(e.id.toULong())?.let { e.id to it.toLong() } }
            main.post {
                durationsMs.putAll(durations)
                if (token == loadToken) {
                    if (failure != null) {
                        error = errorFor(failure)
                    } else {
                        loaded = true
                        queuedId = queued
                        // What follows may have changed while this loaded: with Continuous on, the page names the
                        // next track right after it starts this one.
                        syncQueued()
                    }
                    updateOutput()
                }
                done.set(Unit)
            }
        }
        return done
    }

    private fun unload(positionMs: Long) {
        loadToken++
        loaded = false
        ended = false
        queuedId = null
        lastPositionMs = positionMs
        updateOutput()
    }

    /** After a playlist change: the engine's queued entry follows the playing one again. */
    private fun syncQueued(): ListenableFuture<*> {
        if (!loaded) return Futures.immediateVoidFuture()
        val next = following(index)
        if (next?.id == queuedId) return Futures.immediateVoidFuture()
        val playing = entries[index]
        queuedId = next?.id
        val token = loadToken
        return onWorker {
            if (next == null) {
                runCatching { dj.clearNext() }
            } else {
                val queued = enqueue(playing, next)
                val duration = dj.durationMs(next.id.toULong())?.toLong()
                main.post {
                    duration?.let { durationsMs[next.id] = it }
                    if (queued == null && token == loadToken && queuedId == next.id) queuedId = null
                }
            }
        }
    }

    /** On [worker]: queues [entry] behind [after]; its id, or null when the engine refused (mid-crossfade) or it failed. */
    private fun enqueue(after: Entry, entry: Entry): Long? = runCatching {
        dj.enqueue(djItem(entry, entry.startMs, entry.endMs, MixRule.mixes(after.item, entry.item)))
    }
        .onSuccess { Log.i(TAG, "queued ${entry.id}: $it") }
        .onFailure { Log.i(TAG, "could not queue ${entry.id} yet: ${it.message}") }
        .getOrNull()?.let { entry.id }

    private fun onEvents(events: List<DjEvent>) {
        for (event in events) {
            when (event) {
                is DjEvent.Started -> {
                    Log.i(TAG, "started ${event.id}")
                    val at = entries.indexOfFirst { it.id == event.id.toLong() }
                    if (at >= 0 && at != index && event.id.toLong() == queuedId) {
                        index = at
                        lastPositionMs = entries[at].startMs
                        endMs = entries[at].endMs
                        queuedId = null
                        syncQueued()
                    }
                }
                is DjEvent.Ended -> when {
                    event.id.toLong() == entries.getOrNull(index)?.id && queuedId == null -> {
                        ended = true
                        loaded = false
                        playWhenReady = false
                        updateOutput()
                    }
                    // The outgoing item of a crossfade: the engine takes a new queued item only now.
                    event.id.toLong() != entries.getOrNull(index)?.id && queuedId == null -> syncQueued()
                }
                is DjEvent.Failed -> {
                    Log.w(TAG, "item ${event.id} failed: ${event.detail}")
                    if (event.id.toLong() == entries.getOrNull(index)?.id) {
                        error = errorFor(TgdException.Playback(event.detail))
                        loaded = false
                        updateOutput()
                    } else if (event.id.toLong() == queuedId) {
                        // Skip the item that failed to load; queue the one after it.
                        queuedId = null
                        entries = entries.filterNot { it.id == event.id.toLong() }
                        syncQueued()
                    }
                }
                is DjEvent.Starved -> Log.i(TAG, "item ${event.id} ran out of audio (network)")
                is DjEvent.FadeStarted -> Log.i(TAG, "${event.kind} from ${event.from} to ${event.to}")
            }
        }
        invalidateState()
    }

    private fun djItem(entry: Entry, startMs: Long, endMs: Long?, mix: Boolean): DjItem {
        val item = entry.item
        val extras = item.mediaMetadata.extras
        val bpm = extras?.getDouble(BrowseTree.EXTRA_BPM, Double.NaN)?.takeUnless { it.isNaN() }
        val grid = extras?.getDouble(BrowseTree.EXTRA_GRID_MS, Double.NaN)?.takeUnless { it.isNaN() }
        return DjItem(
            id = entry.id.toULong(),
            fileId = BrowseTree.fileIdOf(item) ?: throw IllegalArgumentException("not a Drive item"),
            mimeType = item.localConfiguration?.mimeType ?: "",
            startMs = startMs.coerceAtLeast(0).toULong(),
            endMs = endMs?.toULong(),
            bpm = bpm,
            gridMs = grid,
            mix = mix,
        )
    }

    private fun onWorker(block: () -> Unit): ListenableFuture<*> {
        val done = SettableFuture.create<Unit>()
        worker.execute {
            runCatching(block).onFailure { Log.w(TAG, "engine command failed: ${it.message}") }
            main.post { done.set(Unit) }
        }
        return done
    }

    private fun onRenderFailed(e: Exception) {
        error = errorFor(e)
        loaded = false
        onWorker { dj.stop() }
        updateOutput()
        invalidateState()
    }

    /** Starts or stops the audio thread's writing, focus, the noisy receiver and the locks, from the state. */
    private fun updateOutput() {
        val playing = playWhenReady && prepared && loaded && error == null && !ended
        audio.setPlaying(playing)
        if (playWhenReady && prepared) requestFocus()
        if (playing) {
            if (!noisyRegistered) {
                context.registerReceiver(noisy, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY))
                noisyRegistered = true
            }
            wakeLock.acquire()
            wifiLock.acquire()
        } else {
            if (noisyRegistered) {
                context.unregisterReceiver(noisy)
                noisyRegistered = false
            }
            releaseLocks()
        }
    }

    private fun setPlayWhenReadyFromInside(value: Boolean) {
        playWhenReady = value
        updateOutput()
        invalidateState()
    }

    private fun requestFocus() {
        audioManager.requestAudioFocus(focusRequest)
    }

    private fun abandonFocus() {
        audioManager.abandonAudioFocusRequest(focusRequest)
    }

    private fun onFocusChange(change: Int) {
        when (change) {
            AudioManager.AUDIOFOCUS_GAIN -> {
                audio.setVolume(1f)
                if (resumeOnFocusGain) setPlayWhenReadyFromInside(true)
                resumeOnFocusGain = false
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> audio.setVolume(0.2f)
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                resumeOnFocusGain = playWhenReady
                setPlayWhenReadyFromInside(false)
            }
            AudioManager.AUDIOFOCUS_LOSS -> {
                resumeOnFocusGain = false
                setPlayWhenReadyFromInside(false)
                abandonFocus()
            }
        }
    }

    private fun releaseLocks() {
        if (wakeLock.isHeld) wakeLock.release()
        if (wifiLock.isHeld) wifiLock.release()
    }

    /** The audio thread: renders 10 ms at a time while playing, and reports the engine's events to the main looper. */
    private inner class AudioOutput : Thread("dj-audio") {
        private val lock = Object()
        @Volatile private var playing = false
        @Volatile private var running = true
        @Volatile private var volume = 1f
        private var renders = 0L
        private var renderNanos = 0L
        private var worstNanos = 0L

        fun setPlaying(value: Boolean) = synchronized(lock) {
            playing = value
            lock.notifyAll()
        }

        fun setVolume(value: Float) {
            volume = value
        }

        fun finish() = synchronized(lock) {
            running = false
            lock.notifyAll()
        }

        override fun run() {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
            val frames = rate / 100
            val minBuffer = AudioTrack.getMinBufferSize(rate, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_FLOAT)
            val track = AudioTrack.Builder()
                .setAudioAttributes(platformAttributes)
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_FLOAT)
                        .setSampleRate(rate)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                        .build(),
                )
                // At least 200 ms, so a busy device doesn't underrun between two renders.
                .setBufferSizeInBytes(maxOf(minBuffer, rate / 5 * 8))
                .setTransferMode(AudioTrack.MODE_STREAM)
                .build()
            var trackVolume = 1f
            // The first call loads the native library and JNA's bindings: do it before the track starts, not mid-stream.
            dj.render(frames.toUInt())
            try {
                while (running) {
                    synchronized(lock) {
                        if (!playing && running) {
                            if (track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                                track.pause()
                                report(track)
                            }
                            while (!playing && running) lock.wait()
                        }
                    }
                    if (!running) break
                    if (track.playState != AudioTrack.PLAYSTATE_PLAYING) track.play()
                    if (volume != trackVolume) {
                        trackVolume = volume
                        track.setVolume(trackVolume)
                    }
                    val started = SystemClock.elapsedRealtimeNanos()
                    val pcm = try {
                        dj.render(frames.toUInt())
                    } catch (e: Exception) {
                        // A bug in the engine: stop with an error rather than take the playback process down.
                        Log.e(TAG, "render failed", e)
                        synchronized(lock) { playing = false }
                        main.post { onRenderFailed(e) }
                        continue
                    }
                    val took = SystemClock.elapsedRealtimeNanos() - started
                    renders++
                    renderNanos += took
                    if (took > worstNanos) worstNanos = took
                    track.write(ByteBuffer.wrap(pcm), pcm.size, AudioTrack.WRITE_BLOCKING)
                    val events = dj.events()
                    if (events.isNotEmpty()) main.post { onEvents(events) }
                    if (renders % 6000 == 0L) report(track)
                }
            } finally {
                report(track)
                track.release()
            }
        }

        /** The proof that the engine keeps up on this device: underruns and render times (no URLs, no ids). */
        private fun report(track: AudioTrack) {
            if (renders == 0L) return
            Log.i(
                TAG,
                "audio: $rate Hz, underruns ${track.underrunCount}, " +
                    "render avg ${renderNanos / renders / 1000} µs, worst ${worstNanos / 1000} µs over $renders renders",
            )
        }
    }

    companion object {
        private const val TAG = "EnginePlayer"

        /** How long a Next waits for its track. The app adds one within a second; later it is a new list, not an answer. */
        private const val NEXT_WAITS_MS = 3_000L

        private val COMMANDS = Player.Commands.Builder()
            .addAll(
                Player.COMMAND_PLAY_PAUSE,
                Player.COMMAND_PREPARE,
                Player.COMMAND_STOP,
                Player.COMMAND_RELEASE,
                Player.COMMAND_SEEK_TO_DEFAULT_POSITION,
                Player.COMMAND_SEEK_IN_CURRENT_MEDIA_ITEM,
                Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM,
                Player.COMMAND_SEEK_TO_PREVIOUS,
                Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM,
                Player.COMMAND_SEEK_TO_NEXT,
                Player.COMMAND_SEEK_TO_MEDIA_ITEM,
                Player.COMMAND_SEEK_BACK,
                Player.COMMAND_SEEK_FORWARD,
                Player.COMMAND_SET_MEDIA_ITEM,
                Player.COMMAND_CHANGE_MEDIA_ITEMS,
                Player.COMMAND_GET_CURRENT_MEDIA_ITEM,
                Player.COMMAND_GET_TIMELINE,
                Player.COMMAND_GET_METADATA,
                Player.COMMAND_GET_AUDIO_ATTRIBUTES,
            )
            .build()
    }
}
