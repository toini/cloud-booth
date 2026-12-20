package dev.tgd.media

import android.content.Context
import android.os.SystemClock
import dev.tgd.ffi.MediaLibrary
import dev.tgd.ffi.MediaEntryKind
import dev.tgd.ffi.MediaTrack
import dev.tgd.ffi.TgdClient
import dev.tgd.ffi.TgdException

/** Thrown when there is no usable sign-in: the car shows its sign-in prompt. */
class SignedOutException : Exception("signed out")

/**
 * The app's one view of the server and Drive, shared by the media service and the sign-in screen.
 * Every method blocks (the Rust client does network I/O): call them off the main thread.
 */
class TgdRepository private constructor(context: Context) {
    val credentials = CredentialStore(context.applicationContext)
    val recent = RecentTracks(context.applicationContext)

    private var client: TgdClient? = null
    private var clientKey: Pair<String, String?>? = null
    private var accessToken: String? = null
    private var accessTokenExpiresAt = 0L

    @Volatile var library: MediaLibrary? = null
        private set

    private val tickets = HashMap<String, Pair<String, Long>>()

    @Synchronized
    private fun client(): TgdClient {
        val server = credentials.serverUrl ?: throw SignedOutException()
        val key = server to credentials.driveApiBase
        client?.takeIf { clientKey == key }?.let { return it }
        return TgdClient(server, credentials.driveApiBase).also {
            client = it
            clientKey = key
        }
    }

    /** A current access token: the development token as is, or one refreshed from the device session. */
    @Synchronized
    fun accessToken(forceRefresh: Boolean = false): String {
        credentials.developmentToken?.let { return it }
        val session = credentials.deviceSession ?: throw SignedOutException()
        val now = SystemClock.elapsedRealtime()
        if (!forceRefresh && accessToken != null && now < accessTokenExpiresAt - 60_000) {
            return accessToken!!
        }
        try {
            client().refreshAccessToken(session, forceRefresh).use { grant ->
                grant.deviceSession()?.let(credentials::replaceDeviceSession)
                accessToken = grant.accessToken()
                accessTokenExpiresAt = now + grant.expiresInSeconds() * 1000
                return grant.accessToken()
            }
        } catch (e: TgdException.SignedOut) {
            signOut()
            throw SignedOutException()
        } catch (e: TgdException.NotAllowed) {
            signOut()
            throw SignedOutException()
        }
    }

    /** Runs [call] with an access token, once more with a refreshed one if the token was refused. */
    private fun <T> withToken(call: (String) -> T): T = try {
        call(accessToken())
    } catch (e: TgdException.Unauthorized) {
        call(accessToken(forceRefresh = true))
    } catch (e: TgdException.DriveUnauthorized) {
        call(accessToken(forceRefresh = true))
    }

    fun loadLibrary(force: Boolean = false): MediaLibrary {
        if (!force) library?.let { return it }
        return withToken { client().loadLibrary(it) }.also { library = it }
    }

    /**
     * A cast-ticket stream URL for a Drive file (ADR 20261220-52 §5). Cached per file until shortly before
     * the ticket's own expiry; [fresh] mints a new one (after the relay answered `X-Cast-Ticket: no-token`).
     */
    fun streamUrl(fileId: String, fresh: Boolean = false): String {
        val now = System.currentTimeMillis()
        if (!fresh) {
            synchronized(tickets) { tickets[fileId] }?.let { (url, expires) ->
                if (now < expires - 5 * 60_000) return url
            }
        }
        return withToken { token ->
            // After the token it was just handed, which withToken may have refreshed.
            val expiresAt = if (credentials.developmentToken != null) null else
                System.currentTimeMillis() + (accessTokenExpiresAt - SystemClock.elapsedRealtime())
            client().mintStreamUrl(token, fileId, expiresAt)
        }.use { ticket ->
            val url = ticket.url()
            synchronized(tickets) { tickets[fileId] = url to ticket.expiresAtMs() }
            url
        }
    }

    /** Every playable track, for search and "play X". */
    fun allTracks(): List<MediaTrack> {
        val lib = library ?: return emptyList()
        val seen = LinkedHashMap<String, MediaTrack>()
        lib.sets.forEach { seen.putIfAbsent(it.fileId, it) }
        (lib.rootPlaylists + lib.folders.flatMap { it.playlists })
            .flatMap { it.entries }
            .filter { it.kind == MediaEntryKind.PLAYABLE }
            .mapNotNull { it.track }
            .forEach { seen.putIfAbsent(it.fileId, it) }
        return seen.values.toList()
    }

    fun search(query: String): List<MediaTrack> {
        val words = query.lowercase().split(Regex("\\s+")).filter { it.isNotBlank() }
        if (words.isEmpty()) return emptyList()
        return allTracks().filter { t ->
            val text = listOfNotNull(t.title, t.artist, t.album).joinToString(" ").lowercase()
            words.all { text.contains(it) }
        }
    }

    /** Forgets this device's sign-in; the device grant is revoked at Google through the server. */
    fun signOut() {
        val session = credentials.deviceSession
        val c = runCatching { client() }.getOrNull()
        credentials.signOut()
        synchronized(this) {
            accessToken = null
            library = null
        }
        synchronized(tickets) { tickets.clear() }
        if (session != null && c != null) runCatching { c.signOut(session) }
    }

    /** After a new sign-in: drop everything cached for the previous one. */
    @Synchronized
    fun reset() {
        client = null
        clientKey = null
        accessToken = null
        library = null
        synchronized(tickets) { tickets.clear() }
    }

    companion object {
        @Volatile private var instance: TgdRepository? = null

        fun get(context: Context): TgdRepository =
            instance ?: synchronized(this) { instance ?: TgdRepository(context).also { instance = it } }
    }
}
