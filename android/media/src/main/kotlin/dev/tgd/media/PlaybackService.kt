package dev.tgd.media

import android.app.PendingIntent
import android.content.Intent
import android.os.Bundle
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.session.LibraryResult
import androidx.media3.session.MediaConstants
import androidx.media3.session.MediaLibraryService
import androidx.media3.session.MediaSession
import androidx.media3.session.MediaSession.MediaItemsWithStartPosition
import androidx.media3.session.SessionError
import com.google.common.collect.ImmutableList
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.MoreExecutors
import java.util.concurrent.Executors

/**
 * The Media3 library service (ADR 20261220-17 §5): the browse tree of [BrowseTree], ExoPlayer streaming
 * through the server's cast relay ([TicketDataSource]), and search for voice ("play X").
 *
 * It never starts playback by itself: nothing plays until a controller asks (car app quality MA-1), and
 * playback resumption after a reboot is declined.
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
        val http = DefaultHttpDataSource.Factory()
            .setUserAgent("traktor-google-drive-android")
            .setConnectTimeoutMs(15_000)
            .setReadTimeoutMs(30_000)
        val streams = TicketDataSource.Factory(http) { fileId, fresh -> repo.streamUrl(fileId, fresh) }
        val player = ExoPlayer.Builder(this)
            .setMediaSourceFactory(DefaultMediaSourceFactory(this).setDataSourceFactory(streams))
            .setAudioAttributes(
                AudioAttributes.Builder().setUsage(C.USAGE_MEDIA).setContentType(C.AUDIO_CONTENT_TYPE_MUSIC).build(),
                /* handleAudioFocus = */ true,
            )
            .setHandleAudioBecomingNoisy(true)
            .setWakeMode(C.WAKE_MODE_NETWORK)
            .build()
        player.addListener(object : Player.Listener {
            override fun onMediaItemTransition(mediaItem: MediaItem?, reason: Int) {
                val fileId = mediaItem?.let(BrowseTree::fileIdOf) ?: return
                val library = repo.library ?: return
                val track = library.sets.firstOrNull { it.fileId == fileId }
                    ?: BrowseTree.allPlayable(library).firstOrNull { it.fileId == fileId }
                    ?: return
                io.execute { repo.recent.add(track) }
            }
        })
        val builder = MediaLibrarySession.Builder(this, player, Callback())
        // The car opens its sign-in screen; the phone/TV app (no sign-in activity) opens itself from the notification.
        (signInIntent() ?: launchIntent())?.let(builder::setSessionActivity)
        session = builder.build()
        running = this
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaLibrarySession? = session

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
    private fun <V : Any> signInRequired(): LibraryResult<V> {
        val extras = Bundle()
        signInIntent()?.let {
            extras.putParcelable(MediaConstants.EXTRAS_KEY_ERROR_RESOLUTION_ACTION_INTENT_COMPAT, it)
            extras.putString(MediaConstants.EXTRAS_KEY_ERROR_RESOLUTION_ACTION_LABEL_COMPAT, getString(R.string.tgd_sign_in))
        }
        return LibraryResult.ofError<V>(
            SessionError(SessionError.ERROR_SESSION_AUTHENTICATION_EXPIRED, getString(R.string.tgd_sign_in_needed), extras),
        )
    }

    private fun <V : Any> failure(e: Throwable): LibraryResult<V> = when (e) {
        is SignedOutException -> signInRequired<V>()
        else -> LibraryResult.ofError<V>(SessionError(SessionError.ERROR_IO, e.message ?: "error"))
    }

    private fun <T> page(items: List<T>, page: Int, pageSize: Int): List<T> {
        if (pageSize <= 0 || pageSize == Int.MAX_VALUE) return items
        val from = page.toLong() * pageSize
        if (from >= items.size) return emptyList()
        return items.subList(from.toInt(), minOf(items.size, (from + pageSize).toInt()))
    }

    private inner class Callback : MediaLibrarySession.Callback {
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
                val item = BrowseTree.item(mediaId, repo.loadLibrary(), repo.recent.all())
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
                repo.loadLibrary()
                session.notifySearchResultChanged(browser, query, repo.search(query).size, params)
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
                repo.loadLibrary()
                val results = repo.search(query).map { BrowseTree.playable("track|${it.fileId}", it) }
                LibraryResult.ofItemList(page(results, page, pageSize), params)
            } catch (e: Exception) {
                failure(e)
            }
        }

        /** Controllers send bare media ids (or a voice search); give each its playable form. */
        override fun onAddMediaItems(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            mediaItems: MutableList<MediaItem>,
        ): ListenableFuture<MutableList<MediaItem>> = io.submit<MutableList<MediaItem>> {
            val library = repo.loadLibrary()
            val recent = repo.recent.all()
            mediaItems.flatMap { item ->
                val query = item.requestMetadata.searchQuery
                when {
                    query != null -> repo.search(query).map { BrowseTree.playable("track|${it.fileId}", it) }
                    else -> listOfNotNull(BrowseTree.item(item.mediaId, library, recent)?.takeIf { it.localConfiguration != null })
                }
            }.toMutableList()
        }

        /** Playing one entry queues its playlist from there; a voice search queues its matches. */
        override fun onSetMediaItems(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            mediaItems: MutableList<MediaItem>,
            startIndex: Int,
            startPositionMs: Long,
        ): ListenableFuture<MediaItemsWithStartPosition> {
            val single = mediaItems.singleOrNull()
            if (single == null || single.requestMetadata.searchQuery != null) {
                return Futures.transform(
                    onAddMediaItems(mediaSession, controller, mediaItems),
                    { items -> MediaItemsWithStartPosition(items, if (single != null) 0 else startIndex, startPositionMs) },
                    MoreExecutors.directExecutor(),
                )
            }
            return io.submit<MediaItemsWithStartPosition> {
                val (items, start) = BrowseTree.queue(single.mediaId, repo.loadLibrary(), repo.recent.all())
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

    companion object {
        /** The app's sign-in activity answers this, in its own package. */
        const val ACTION_SIGN_IN = "dev.tgd.media.action.SIGN_IN"

        @Volatile private var running: PlaybackService? = null

        /** After a sign-in or sign-out: browsers showing the tree (the car) load it again. */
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
