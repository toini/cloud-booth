package dev.tgd.media

import android.app.PendingIntent
import android.content.Intent
import android.os.Bundle
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.Timeline
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.LibraryResult
import androidx.media3.session.MediaConstants
import androidx.media3.session.MediaLibraryService
import androidx.media3.session.MediaSession
import androidx.media3.session.MediaSession.ConnectionResult
import androidx.media3.session.MediaSession.MediaItemsWithStartPosition
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionError
import androidx.media3.session.SessionResult
import com.google.common.collect.ImmutableList
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.MoreExecutors
import dev.tgd.ffi.MediaLibrary
import dev.tgd.ffi.MediaTrack
import dev.tgd.ffi.SpokenAnswer
import dev.tgd.ffi.SpokenSearch
import java.util.concurrent.Executors

/**
 * The Media3 library service (ADR 20261220-17 §5): the browse tree of [BrowseTree], the Rust DJ engine streaming
 * through the server's cast relay ([EnginePlayer], ADR 20261220-83 §5), and search for voice ("play X").
 *
 * It never starts playback by itself: nothing plays until a controller asks (car app quality MA-1), and
 * playback resumption after a reboot is declined.
 *
 * In the phone/TV app it runs in a process of its own (`:playback`, crates/app/android/AndroidManifest.xml):
 * the Dioxus UI's process exits whenever its activity is destroyed (swiped from Recents, dropped by the
 * system), and playback must outlive it. So the credentials and the Rust client live only here: that app's
 * [MediaBridge] signs in and out through the custom commands below ([COMMAND_SIGN_IN_FOR_DEVELOPMENT],
 * [COMMAND_SIGN_OUT], [COMMAND_STATUS]), which only this app's own controllers (same uid) may send, and browses
 * through the library session. The shared pages (the web UI on Android) also ask it where the server is
 * ([COMMAND_ENVIRONMENT]) and for a current access token ([COMMAND_ACCESS_TOKEN]): only this app's own
 * controllers get them, and the token never goes to a log.
 */
@UnstableApi
class PlaybackService : MediaLibraryService() {
    private lateinit var repo: TgdRepository
    private var session: MediaLibrarySession? = null
    // The Rust client blocks on the network; never on the main thread.
    private val io = MoreExecutors.listeningDecorator(Executors.newFixedThreadPool(3))

    override fun onCreate() {
        super.onCreate()
        repo = TgdRepository.get(this)
        // The Rust DJ engine plays (ADR 20261220-83 §5); it reads the same cast-relay URLs ExoPlayer did.
        val player = EnginePlayer(this, { fileId, fresh -> repo.streamUrl(fileId, fresh) }, ::playbackError)
        player.addListener(object : Player.Listener {
            override fun onMediaItemTransition(mediaItem: MediaItem?, reason: Int) {
                val fileId = mediaItem?.let(BrowseTree::fileIdOf) ?: return
                val library = repo.library ?: return
                val track = library.sets.firstOrNull { it.fileId == fileId }
                    ?: BrowseTree.allPlayable(library).firstOrNull { it.fileId == fileId }
                    ?: repo.foundTrack(fileId)
                    ?: return
                io.execute { repo.recent.add(track) }
            }

            override fun onTimelineChanged(timeline: Timeline, reason: Int) {
                // Posted: Media3 publishes the empty queue after this listener has run.
                if (timeline.isEmpty) mainExecutor.execute { session?.takeIf { player.mediaItemCount == 0 }?.let(EmptyQueue::withdrawMetadata) }
            }
        })
        val builder = MediaLibrarySession.Builder(this, player, Callback())
        // The car opens its sign-in screen; the phone/TV app (no sign-in activity) opens itself from the notification.
        (signInIntent() ?: launchIntent())?.let(builder::setSessionActivity)
        session = builder.build()
        running = this
        repo.onLibraryChanged = ::signInChanged
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaLibrarySession? = session

    /**
     * The app's task was swiped away from Recents. Playing on goes on (the notification stays to stop it);
     * anything else stops the service, so a paused player does not linger without a UI.
     */
    override fun onTaskRemoved(rootIntent: Intent?) {
        val player = session?.player
        if (player == null || !keepsPlayingWithoutTask(player)) {
            pauseAllPlayersAndStopSelf()
        }
    }

    override fun onDestroy() {
        running = null
        session?.run {
            player.release()
            release()
        }
        session = null
        io.shutdown()
        super.onDestroy()
    }

    /** The app's sign-in screen, if it has one (the car app does; the phone/TV app signs in in its own UI). */
    private fun signInIntent(): PendingIntent? {
        val intent = Intent(ACTION_SIGN_IN).setPackage(packageName)
        if (packageManager.resolveActivity(intent, 0) == null) return null
        return PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    private fun launchIntent(): PendingIntent? {
        val intent = packageManager.getLaunchIntentForPackage(packageName) ?: return null
        return PendingIntent.getActivity(this, 1, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    /** The error that makes the car show a "Sign in" button that opens [ACTION_SIGN_IN]. */
    private fun <V : Any> signInRequired(): LibraryResult<V> = LibraryResult.ofError<V>(
        SessionError(SessionError.ERROR_SESSION_AUTHENTICATION_EXPIRED, getString(R.string.tgd_sign_in_needed), signInExtras()),
    )

    private fun signInExtras() = Bundle().apply {
        signInIntent()?.let {
            putParcelable(MediaConstants.EXTRAS_KEY_ERROR_RESOLUTION_ACTION_INTENT_COMPAT, it)
            putString(MediaConstants.EXTRAS_KEY_ERROR_RESOLUTION_ACTION_LABEL_COMPAT, getString(R.string.tgd_sign_in))
        }
    }

    /**
     * A track that failed, as the player shows it. The engine asks for stream addresses through Rust, which keeps only the text of a
     * [SignedOutException], so the credentials say whether the sign-in is gone.
     */
    private fun playbackError(e: Throwable): PlaybackException {
        val text = Failures.readable(this, "playing a track", e)
        if (repo.credentials.isSignedIn) return PlaybackException(text, e, PlaybackException.ERROR_CODE_IO_UNSPECIFIED)
        return PlaybackException(
            getString(R.string.tgd_sign_in_needed), e, PlaybackException.ERROR_CODE_AUTHENTICATION_EXPIRED, signInExtras(),
        )
    }

    private fun <V : Any> failure(e: Throwable): LibraryResult<V> = when (e) {
        is SignedOutException -> signInRequired<V>()
        else -> LibraryResult.ofError<V>(SessionError(SessionError.ERROR_IO, Failures.readable(this, "browsing", e)))
    }

    private fun <T> page(items: List<T>, page: Int, pageSize: Int): List<T> {
        if (pageSize <= 0 || pageSize == Int.MAX_VALUE) return items
        val from = page.toLong() * pageSize
        if (from >= items.size) return emptyList()
        return items.subList(from.toInt(), minOf(items.size, (from + pageSize).toInt()))
    }

    private inner class Callback : MediaLibrarySession.Callback {
        /** Every controller gets the usual commands; only this app's own ([isOwnApp]) also get the sign-in commands. */
        override fun onConnect(session: MediaSession, controller: MediaSession.ControllerInfo): ConnectionResult {
            if (!isOwnApp(controller)) return super.onConnect(session, controller)
            val commands = ConnectionResult.DEFAULT_SESSION_AND_LIBRARY_COMMANDS.buildUpon()
            APP_COMMANDS.forEach { commands.add(SessionCommand(it, Bundle.EMPTY)) }
            return ConnectionResult.AcceptedResultBuilder(session).setAvailableSessionCommands(commands.build()).build()
        }

        override fun onCustomCommand(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
            customCommand: SessionCommand,
            args: Bundle,
        ): ListenableFuture<SessionResult> {
            if (!isOwnApp(controller) || customCommand.customAction !in APP_COMMANDS) {
                return Futures.immediateFuture(SessionResult(SessionError.ERROR_NOT_SUPPORTED))
            }
            return io.submit<SessionResult> { SessionResult(SessionResult.RESULT_SUCCESS, appCommand(customCommand.customAction, args)) }
        }
        override fun onGetLibraryRoot(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<MediaItem>> {
            val extras = Bundle().apply {
                putInt(MediaConstants.EXTRAS_KEY_CONTENT_STYLE_BROWSABLE, MediaConstants.EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM)
                putInt(MediaConstants.EXTRAS_KEY_CONTENT_STYLE_PLAYABLE, MediaConstants.EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM)
                // MediaBrowserServiceCompat's BROWSER_SERVICE_EXTRAS_KEY_SEARCH_SUPPORTED: the car offers search.
                putBoolean("android.media.browse.SEARCH_SUPPORTED", true)
            }
            return Futures.immediateFuture(
                LibraryResult.ofItem(BrowseTree.root(), LibraryParams.Builder().setExtras(extras).build()),
            )
        }

        override fun onGetChildren(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            parentId: String,
            page: Int,
            pageSize: Int,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<ImmutableList<MediaItem>>> = io.submit<LibraryResult<ImmutableList<MediaItem>>> {
            try {
                if (!repo.credentials.isSignedIn) throw SignedOutException()
                val children = BrowseTree.children(parentId, repo.loadLibrary(), repo.recent.all())
                    ?: return@submit LibraryResult.ofError(SessionError.ERROR_BAD_VALUE)
                LibraryResult.ofItemList(page(children, page, pageSize), params)
            } catch (e: Exception) {
                failure(e)
            }
        }

        override fun onGetItem(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            mediaId: String,
        ): ListenableFuture<LibraryResult<MediaItem>> = io.submit<LibraryResult<MediaItem>> {
            try {
                if (mediaId == BrowseTree.ROOT) return@submit LibraryResult.ofItem(BrowseTree.root(), null)
                val item = BrowseTree.item(mediaId, repo.loadLibrary(), repo.recent.all(), repo::findTrack)
                    ?: return@submit LibraryResult.ofError(SessionError.ERROR_BAD_VALUE)
                LibraryResult.ofItem(item, null)
            } catch (e: Exception) {
                failure(e)
            }
        }

        override fun onSearch(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            query: String,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<Void>> = io.submit<LibraryResult<Void>> {
            try {
                session.notifySearchResultChanged(browser, query, search(query).size, params)
                LibraryResult.ofVoid()
            } catch (e: Exception) {
                failure(e)
            }
        }

        override fun onGetSearchResult(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            query: String,
            page: Int,
            pageSize: Int,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<ImmutableList<MediaItem>>> = io.submit<LibraryResult<ImmutableList<MediaItem>>> {
            try {
                LibraryResult.ofItemList(page(search(query), page, pageSize), params)
            } catch (e: Exception) {
                failure(e)
            }
        }

        private fun search(query: String): List<MediaItem> =
            BrowseTree.found(
                repo.timedSearch({ it.tracks.size + it.playlists.size }) { it.find(query, BrowseTree.MOST_FOUND) },
                repo.loadLibrary(),
            )

        /** The phrase of a voice request. "Play music" can come with none: such an item names nothing at all. */
        private fun spokenQuery(item: MediaItem): String? = item.requestMetadata.searchQuery
            ?: "".takeIf { item.mediaId == MediaItem.DEFAULT_MEDIA_ID && item.requestMetadata.mediaUri == null }

        /**
         * What a voice request plays. "Play some music" plays the last tracks again, or the recorded sets. Nothing found
         * is a failure: Media3 then leaves alone what is playing, where an empty queue would stop it.
         */
        private fun spoken(request: SpokenSearch, library: MediaLibrary, recent: List<MediaTrack>): List<MediaItem> {
            val answer = repo.timedSearch({ (it as? SpokenAnswer.Tracks)?.tracks?.size ?: 1 }) { it.spoken(request, BrowseTree.MOST_FOUND) }
            val items = when (answer) {
                is SpokenAnswer.Anything -> recent.ifEmpty { library.sets }.map { BrowseTree.playable("track|${it.fileId}", it) }
                is SpokenAnswer.Playlist -> BrowseTree.children("playlist|${answer.uuid}", library, recent).orEmpty()
                is SpokenAnswer.Tracks -> answer.tracks.map { BrowseTree.playable("track|${it.fileId}", it) }
            }
            return items.ifEmpty { throw NoSuchElementException("nothing found") }
        }

        /** Controllers send bare media ids (or a voice search); give each its playable form. */
        override fun onAddMediaItems(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            mediaItems: MutableList<MediaItem>,
        ): ListenableFuture<MutableList<MediaItem>> {
            pageItems(mediaItems)?.let { return Futures.immediateFuture(it) }
            return io.submit<MutableList<MediaItem>> {
                val library = repo.loadLibrary()
                val recent = repo.recent.all()
                mediaItems.flatMap { item ->
                    val query = spokenQuery(item)
                    when {
                        query != null -> spoken(SpokenRequest.of(query, item.requestMetadata.extras), library, recent)
                        item.mediaId.startsWith(BrowseTree.FILE_PREFIX) -> listOfNotNull(BrowseTree.fileItem(item))
                        else -> listOfNotNull(BrowseTree.item(item.mediaId, library, recent, repo::findTrack)?.takeIf { it.localConfiguration != null })
                    }
                }.toMutableList()
            }
        }

        /**
         * The app's pages send their own queue (`file|` items): no library lookup, no network. Media3 runs a
         * controller's commands in order, so a collection download here would hold up play and seek behind it.
         */
        private fun pageItems(items: List<MediaItem>): MutableList<MediaItem>? = items
            .takeIf { it.isNotEmpty() && it.all { item -> item.mediaId.startsWith(BrowseTree.FILE_PREFIX) } }
            ?.mapNotNull(BrowseTree::fileItem)?.toMutableList()

        /** Playing one entry queues its playlist from there; a voice search queues its matches. */
        override fun onSetMediaItems(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            mediaItems: MutableList<MediaItem>,
            startIndex: Int,
            startPositionMs: Long,
        ): ListenableFuture<MediaItemsWithStartPosition> {
            val single = mediaItems.singleOrNull()
            pageItems(mediaItems)?.let {
                return Futures.immediateFuture(MediaItemsWithStartPosition(it, startIndex, startPositionMs))
            }
            if (single == null || spokenQuery(single) != null) {
                return Futures.transform(
                    onAddMediaItems(mediaSession, controller, mediaItems),
                    { items -> MediaItemsWithStartPosition(items, if (single != null) 0 else startIndex, startPositionMs) },
                    MoreExecutors.directExecutor(),
                )
            }
            return io.submit<MediaItemsWithStartPosition> {
                val (items, start) = BrowseTree.queue(single.mediaId, repo.loadLibrary(), repo.recent.all(), repo::findTrack)
                    ?: (emptyList<MediaItem>() to 0)
                MediaItemsWithStartPosition(items, start, startPositionMs)
            }
        }

        override fun onPlaybackResumption(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
        ): ListenableFuture<MediaItemsWithStartPosition> =
            Futures.immediateFailedFuture(UnsupportedOperationException("no playback resumption"))
    }

    /**
     * Runs one of [APP_COMMANDS] on the io pool. Answers `ok` and `message`; never throws. Only
     * [COMMAND_ACCESS_TOKEN] answers with a token, to this app's own process; no message carries one.
     */
    private fun appCommand(action: String, args: Bundle): Bundle {
        val reply = Bundle()
        try {
            when (action) {
                COMMAND_STATUS -> reply.putBoolean(KEY_SIGNED_IN, repo.credentials.isSignedIn)
                COMMAND_ENVIRONMENT -> {
                    reply.putString(KEY_SERVER, repo.credentials.serverUrl.orEmpty())
                    reply.putString(KEY_DRIVE, repo.credentials.driveApiBase.orEmpty())
                }
                COMMAND_ACCESS_TOKEN ->
                    reply.putString(KEY_TOKEN, repo.accessToken(forceRefresh = args.getBoolean(KEY_FORCE)))
                COMMAND_SIGN_IN_FOR_DEVELOPMENT -> {
                    val server = args.getString(KEY_SERVER).orEmpty().trim()
                    val token = args.getString(KEY_TOKEN).orEmpty().trim()
                    val drive = args.getString(KEY_DRIVE).orEmpty().trim()
                    if (!isDebuggable()) return reply.fail("The development sign-in is only in debug builds.")
                    if (server.isEmpty() || token.isEmpty()) return reply.fail("Server URL and token are both needed.")
                    repo.credentials.signInForDevelopment(server, token, drive.ifEmpty { null })
                    repo.reset()
                    signInChanged()
                    reply.putString(KEY_MESSAGE, "Signed in.")
                }
                COMMAND_PAIR_START -> {
                    val server = args.getString(KEY_SERVER).orEmpty().trim().ifEmpty { TgdRepository.PROD_SERVER }
                    if (server != TgdRepository.PROD_SERVER && !isDebuggable()) {
                        return reply.fail("Release builds pair with the production server only.")
                    }
                    // A fake Drive only for a debug run against a local server.
                    val drive = args.getString(KEY_DRIVE).orEmpty().trim().takeIf { it.isNotEmpty() && server != TgdRepository.PROD_SERVER }
                    val pairing = repo.startPairing(server, args.getString(KEY_NAME).orEmpty(), drive)
                    reply.putString(KEY_CODE, pairing.code())
                    reply.putString(KEY_URL, pairing.url())
                    reply.putStringArrayList(KEY_QR, ArrayList(pairing.qrRows()))
                    reply.putLong(KEY_INTERVAL, pairing.intervalSeconds())
                }
                COMMAND_PAIR_POLL -> {
                    val result = repo.pollPairing()
                    reply.putString(KEY_STATUS, result.name.lowercase())
                    // Answers before the collection is downloaded (up to a minute): the pages show their own loading
                    // state, and the browse tree loads it when a client asks.
                    if (result == TgdRepository.PairingResult.SIGNED_IN) signInChanged()
                }
                COMMAND_SIGN_OUT -> {
                    stopPlayback()
                    repo.signOut()
                    signInChanged()
                }
            }
            reply.putBoolean(KEY_OK, true)
        } catch (e: SignedOutException) {
            reply.fail("Not signed in.")
        } catch (e: Exception) {
            reply.fail(Failures.readable(this, action, e))
        }
        return reply
    }

    /**
     * A controller of this app (either of its processes): checked by uid, which the system vouches for. The package
     * name a controller gives is not verified for every kind of controller.
     */
    private fun isOwnApp(controller: MediaSession.ControllerInfo): Boolean = controller.uid == android.os.Process.myUid()

    private fun Bundle.fail(message: String): Bundle = apply {
        putBoolean(KEY_OK, false)
        putString(KEY_MESSAGE, message)
    }

    private fun isDebuggable(): Boolean = (applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) != 0

    companion object {
        /** The app's sign-in activity answers this, in its own package. */
        const val ACTION_SIGN_IN = "dev.tgd.media.action.SIGN_IN"

        /** Custom commands for this app's own controllers ([MediaBridge]). Args and replies use the KEY_ names. */
        const val COMMAND_STATUS = "dev.tgd.media.STATUS"
        const val COMMAND_SIGN_IN_FOR_DEVELOPMENT = "dev.tgd.media.SIGN_IN_FOR_DEVELOPMENT"
        const val COMMAND_SIGN_OUT = "dev.tgd.media.SIGN_OUT"
        const val COMMAND_PAIR_START = "dev.tgd.media.PAIR_START"
        const val COMMAND_PAIR_POLL = "dev.tgd.media.PAIR_POLL"
        const val COMMAND_ENVIRONMENT = "dev.tgd.media.ENVIRONMENT"
        const val COMMAND_ACCESS_TOKEN = "dev.tgd.media.ACCESS_TOKEN"
        val APP_COMMANDS = setOf(
            COMMAND_STATUS,
            COMMAND_SIGN_IN_FOR_DEVELOPMENT,
            COMMAND_SIGN_OUT,
            COMMAND_PAIR_START,
            COMMAND_PAIR_POLL,
            COMMAND_ENVIRONMENT,
            COMMAND_ACCESS_TOKEN,
        )
        const val KEY_FORCE = "force"
        const val KEY_OK = "ok"
        const val KEY_MESSAGE = "message"
        const val KEY_SIGNED_IN = "signedIn"
        const val KEY_SERVER = "server"
        const val KEY_TOKEN = "token"
        const val KEY_DRIVE = "drive"
        const val KEY_NAME = "name"
        const val KEY_CODE = "code"
        const val KEY_URL = "url"
        const val KEY_QR = "qr"
        const val KEY_INTERVAL = "interval"
        const val KEY_STATUS = "status"

        /**
         * Whether the service plays on once its app's task is gone: only while it is playing or about to
         * (buffering with play requested). Paused, ended, idle or empty: it stops.
         */
        fun keepsPlayingWithoutTask(player: Player): Boolean =
            player.playWhenReady &&
                player.mediaItemCount > 0 &&
                player.playbackState != Player.STATE_IDLE &&
                player.playbackState != Player.STATE_ENDED

        @Volatile private var running: PlaybackService? = null

        /** For a sign-out: stops the music and empties the queue. */
        fun stopPlayback() {
            val service = running ?: return
            service.mainExecutor.execute {
                service.session?.player?.run {
                    stop()
                    clearMediaItems()
                }
            }
        }

        /** After a sign-in, a sign-out or a changed library: browsers showing the tree (the car) load it again. */
        fun signInChanged() {
            val service = running ?: return
            service.mainExecutor.execute {
                val session = service.session ?: return@execute
                // Media3 copies a library error into the legacy playback state, where the car keeps showing its
                // "Sign in" dialog until it is cleared.
                session.clearReplicatedLibraryError()
                for (id in listOf(BrowseTree.ROOT, BrowseTree.SETS, BrowseTree.PLAYLISTS, BrowseTree.RECENT)) {
                    session.notifyChildrenChanged(id, 1, null)
                }
            }
        }
    }
}
