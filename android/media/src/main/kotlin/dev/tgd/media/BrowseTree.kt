package dev.tgd.media

import android.os.Bundle
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.session.MediaConstants
import dev.tgd.ffi.Found
import dev.tgd.ffi.FoundPlaylist
import dev.tgd.ffi.MediaLibrary
import dev.tgd.ffi.MediaEntryKind
import dev.tgd.ffi.MediaPlaylist
import dev.tgd.ffi.MediaTrack

/**
 * The media browse tree the car (and any MediaBrowser) shows:
 *
 * ```
 * root
 * ├── Sets          recorded DJ sets, each playable            set|<fileId>
 * ├── Playlists     Traktor's folders, then $ROOT's playlists  folder|<i>, playlist|<uuid>
 * │   └── <playlist>  its playable entries, in Traktor order   entry|<uuid>|<position>
 * └── Recent        the last tracks played                     track|<fileId>
 * ```
 *
 * Search results are `track|<fileId>` and `playlist|<uuid>` ([found]). Playing an entry queues the rest of its playlist after it.
 *
 * The phone/tablet/TV app's own pages queue Drive files directly as `file|<fileId>`, with the title and artist
 * in the item's metadata ([fileItem]); those are not part of the tree.
 */
object BrowseTree {
    const val ROOT = "root"
    const val SETS = "sets"
    const val PLAYLISTS = "playlists"
    const val RECENT = "recent"

    /** A playable item's beatgrid in its metadata extras, for [EnginePlayer]. */
    const val EXTRA_BPM = "dev.tgd.bpm"
    const val EXTRA_GRID_MS = "dev.tgd.grid_ms"

    /** Where a preview set plays a track from and to; without them, the whole of it. */
    const val EXTRA_START_MS = "dev.tgd.start_ms"
    const val EXTRA_END_MS = "dev.tgd.end_ms"

    /** On an item of the app's own queue that the track before it is mixed into: a preview set's (ADR 20261220-83). */
    const val EXTRA_MIX = "dev.tgd.mix"

    /** On an item the player stops before: Next goes to it, the end of the one before it does not (Continuous off). */
    const val EXTRA_WAITS = "dev.tgd.waits"

    fun root(): MediaItem = folder(ROOT, "Cloud Booth", MediaMetadata.MEDIA_TYPE_FOLDER_MIXED)

    private fun categories() = listOf(
        folder(SETS, "Sets", MediaMetadata.MEDIA_TYPE_FOLDER_MIXED),
        folder(PLAYLISTS, "Playlists", MediaMetadata.MEDIA_TYPE_FOLDER_PLAYLISTS),
        folder(RECENT, "Recent", MediaMetadata.MEDIA_TYPE_FOLDER_MIXED),
    )

    /** How many tracks a search shows, and a voice request queues. */
    const val MOST_FOUND = 100u
    private const val FIRST_PLAYLISTS = 4
    private const val MORE_PLAYLISTS = 20

    /**
     * Search results under headings, in the search box's order: a few playlists found by name, the tracks, then the
     * other playlists (more by name, and those that hold these tracks).
     */
    fun found(found: Found): List<MediaItem> {
        val (byName, holding) = found.playlists.partition { it.byName }
        val more = (byName.drop(FIRST_PLAYLISTS) + holding).take(MORE_PLAYLISTS)
        return byName.take(FIRST_PLAYLISTS).map { under("Playlists", foundPlaylist(it)) } +
            found.tracks.map { under("Tracks", playable("track|${it.fileId}", it)) } +
            more.map { under("More playlists", foundPlaylist(it)) }
    }

    private fun foundPlaylist(p: FoundPlaylist): MediaItem =
        folder("playlist|${p.uuid}", p.name, MediaMetadata.MEDIA_TYPE_PLAYLIST, count(p.playable.toInt(), "track"))

    /** The car shows items with the same heading as one group. */
    private fun under(heading: String, item: MediaItem): MediaItem {
        val extras = Bundle(item.mediaMetadata.extras ?: Bundle.EMPTY)
        extras.putString(MediaConstants.EXTRAS_KEY_CONTENT_STYLE_GROUP_TITLE, heading)
        return item.buildUpon().setMediaMetadata(item.mediaMetadata.buildUpon().setExtras(extras).build()).build()
    }

    fun children(parentId: String, library: MediaLibrary, recent: List<MediaTrack>): List<MediaItem>? {
        val parts = parentId.split('|')
        return when (parts[0]) {
            ROOT -> categories()
            SETS -> library.sets.map { playable("set|${it.fileId}", it) }
            RECENT -> recent.map { playable("track|${it.fileId}", it) }
            PLAYLISTS ->
                library.folders.mapIndexed { i, f ->
                    folder("folder|$i", f.name, MediaMetadata.MEDIA_TYPE_FOLDER_PLAYLISTS, count(f.playlists.size, "playlist"))
                } + library.rootPlaylists.map(::playlistItem)
            "folder" -> parts.getOrNull(1)?.toIntOrNull()?.let { library.folders.getOrNull(it) }?.playlists?.map(::playlistItem)
            "playlist" -> parts.getOrNull(1)?.let { playlist(library, it) }?.let(::entries)
            else -> null
        }
    }

    fun item(mediaId: String, library: MediaLibrary, recent: List<MediaTrack>, found: (String) -> MediaTrack?): MediaItem? {
        if (mediaId == ROOT) return root()
        categories().firstOrNull { it.mediaId == mediaId }?.let { return it }
        val parts = mediaId.split('|')
        return when (parts[0]) {
            "folder" -> parts.getOrNull(1)?.toIntOrNull()?.let { i ->
                library.folders.getOrNull(i)?.let { folder(mediaId, it.name, MediaMetadata.MEDIA_TYPE_FOLDER_PLAYLISTS) }
            }
            "playlist" -> parts.getOrNull(1)?.let { playlist(library, it) }?.let(::playlistItem)
            else -> queue(mediaId, library, recent, found)?.let { (items, start) -> items[start] }
        }
    }

    /**
     * What playing [mediaId] queues, and where in it to start: an entry queues its playlist from that
     * entry on; a set or a single track queues itself. `null` for an id that names nothing playable.
     * [found] looks up a track no playlist holds.
     */
    fun queue(
        mediaId: String,
        library: MediaLibrary,
        recent: List<MediaTrack>,
        found: (String) -> MediaTrack?,
    ): Pair<List<MediaItem>, Int>? {
        val parts = mediaId.split('|')
        return when (parts[0]) {
            "entry" -> {
                val list = parts.getOrNull(1)?.let { playlist(library, it) } ?: return null
                val position = parts.getOrNull(2)?.toIntOrNull() ?: return null
                val items = entries(list)
                val start = items.indexOfFirst { it.mediaId == mediaId }
                if (start < 0) null else items to start
            }
            "set", "track" -> {
                val fileId = parts.getOrNull(1) ?: return null
                val track = library.sets.firstOrNull { it.fileId == fileId }
                    ?: recent.firstOrNull { it.fileId == fileId }
                    ?: allPlayable(library).firstOrNull { it.fileId == fileId }
                    ?: found(fileId)
                    ?: return null
                listOf(playable(mediaId, track)) to 0
            }
            else -> null
        }
    }

    /** The playable form of a track, with the `tgd://` address [TicketDataSource] opens. */
    fun playable(mediaId: String, track: MediaTrack): MediaItem {
        val subtitle = listOfNotNull(track.artist, track.album).joinToString(" · ").ifEmpty { null }
        val metadata = MediaMetadata.Builder()
            .setTitle(track.title)
            .setDisplayTitle(track.title)
            .setArtist(track.artist)
            .setSubtitle(subtitle)
            .setAlbumTitle(track.album)
            .setGenre(track.genre)
            .setDurationMs(track.durationMs?.toLong())
            .setIsBrowsable(false)
            .setIsPlayable(true)
            .setMediaType(MediaMetadata.MEDIA_TYPE_MUSIC)
            .setExtras(
                Bundle().apply {
                    track.bpm?.let { putDouble(EXTRA_BPM, it.toDouble()) }
                    track.gridMs?.let { putDouble(EXTRA_GRID_MS, it) }
                },
            )
            .build()
        return MediaItem.Builder()
            .setMediaId(mediaId)
            .setUri(TicketDataSource.uriFor(track.fileId))
            .setMimeType(track.mimeType)
            .setMediaMetadata(metadata)
            .build()
    }

    const val FILE_PREFIX = "file|"

    /** The server's routes for store previews. */
    const val PREVIEW_PATH = "/api/proxy/discover/"

    /**
     * A `file|<fileId>` item a controller sent, made playable; its metadata is the controller's own. A store preview's
     * address carries the server's route for it in place of a file id ([TgdRepository.streamUrl] tells them apart).
     */
    fun fileItem(requested: MediaItem): MediaItem? {
        val fileId = requested.mediaId.removePrefix(FILE_PREFIX).takeIf {
            requested.mediaId.startsWith(FILE_PREFIX) && it.isNotEmpty()
        } ?: return null
        val preview = requested.requestMetadata.mediaUri?.toString()?.takeIf { it.startsWith(PREVIEW_PATH) }
        val metadata = requested.mediaMetadata.buildUpon()
            .setIsBrowsable(false)
            .setIsPlayable(true)
            .setMediaType(MediaMetadata.MEDIA_TYPE_MUSIC)
            .build()
        return MediaItem.Builder()
            .setMediaId(requested.mediaId)
            .setUri(TicketDataSource.uriFor(preview ?: fileId))
            .setMediaMetadata(metadata)
            .build()
    }

    fun waits(item: MediaItem): Boolean = item.mediaMetadata.extras?.getBoolean(EXTRA_WAITS) == true

    /** The Drive file behind a queued item, or a store preview's route. */
    fun fileIdOf(item: MediaItem): String? =
        item.localConfiguration?.uri?.let(TicketDataSource::fileIdOf)

    fun allPlayable(library: MediaLibrary): List<MediaTrack> =
        (library.rootPlaylists + library.folders.flatMap { it.playlists })
            .flatMap { it.entries }
            .filter { it.kind == MediaEntryKind.PLAYABLE }
            .mapNotNull { it.track }

    private fun playlist(library: MediaLibrary, uuid: String): MediaPlaylist? =
        (library.rootPlaylists + library.folders.flatMap { it.playlists }).firstOrNull { it.uuid == uuid }

    private fun entries(list: MediaPlaylist): List<MediaItem> =
        list.entries.filter { it.kind == MediaEntryKind.PLAYABLE }.mapNotNull { e ->
            e.track?.let { playable("entry|${list.uuid}|${e.position}", it) }
        }

    private fun playlistItem(p: MediaPlaylist): MediaItem {
        val playable = p.entries.count { it.kind == MediaEntryKind.PLAYABLE }
        return folder("playlist|${p.uuid}", p.name, MediaMetadata.MEDIA_TYPE_PLAYLIST, count(playable, "track"))
    }

    private fun count(n: Int, noun: String) = if (n == 1) "1 $noun" else "$n ${noun}s"

    private fun folder(id: String, title: String, type: Int, subtitle: String? = null): MediaItem =
        MediaItem.Builder()
            .setMediaId(id)
            .setMediaMetadata(
                MediaMetadata.Builder()
                    .setTitle(title)
                    .setDisplayTitle(title)
                    .setSubtitle(subtitle)
                    .setIsBrowsable(true)
                    .setIsPlayable(false)
                    .setMediaType(type)
                    .build(),
            )
            .build()
}
