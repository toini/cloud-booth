package dev.tgd.media

import android.content.Context
import android.os.SystemClock
import android.util.Log
import dev.tgd.ffi.LibrarySearch
import dev.tgd.ffi.MediaLibrary
import dev.tgd.ffi.MediaTrack
import dev.tgd.ffi.Pairing
import dev.tgd.ffi.PairingStatus
import dev.tgd.ffi.TgdClient
import dev.tgd.ffi.TgdException
import dev.tgd.ffi.decodeLibrary
import dev.tgd.ffi.decodeSearch
import dev.tgd.ffi.encodeLibrary
import java.io.File
import kotlin.concurrent.thread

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

    /** Called, on a background thread, when a refresh found another library than the device's copy, or a sign-out. */
    @Volatile var onLibraryChanged: (() -> Unit)? = null

    private val store = LibraryStore(File(context.applicationContext.noBackupFilesDir, "library.json"))
    /** What a search looks at, apart from the library: a start does not read it, the first search does. */
    private val searchStore = LibraryStore(File(context.applicationContext.noBackupFilesDir, "search.json"))
    @Volatile private var search: LibrarySearch? = null
    private val searching = Any()
    private var searchFailure: Pair<Exception, Long>? = null
    private val loading = Any()
    /** Counts sign-ins and sign-outs, so a load that outlives one keeps nothing. */
    @Volatile private var generation = 0

    private val tickets = HashMap<String, Pair<String, Long>>()

    private var pairing: Pairing? = null
    private var pairingServer: String? = null
    private var pairingDrive: String? = null

    /** Where a pairing stands after [pollPairing]. */
    enum class PairingResult { PENDING, SIGNED_IN, EXPIRED }

    /**
     * Starts pairing this device from a signed-in browser (ADR 20261220-52, amendment 2026-12-21): show the
     * returned code and a QR code of its url, then [pollPairing]. Replaces a pairing in progress. Blocks.
     */
    @Synchronized
    fun startPairing(server: String, name: String, driveApiBase: String? = null): Pairing {
        clearPairing()
        val started = TgdClient(server, null).use { it.startPairing(name) }
        pairing = started
        pairingServer = server
        pairingDrive = driveApiBase
        return started
    }

    /** One poll of the pairing in progress. On approval this device is signed in with its own device session. Blocks. */
    fun pollPairing(): PairingResult {
        val (current, server, drive) = synchronized(this) {
            val p = pairing ?: return PairingResult.EXPIRED
            Triple(p, pairingServer ?: return PairingResult.EXPIRED, pairingDrive)
        }
        return when (val status = TgdClient(server, null).use { it.pollPairing(current) }) {
            is PairingStatus.Pending -> PairingResult.PENDING
            is PairingStatus.Expired -> {
                synchronized(this) { clearPairing() }
                PairingResult.EXPIRED
            }
            is PairingStatus.Approved -> status.signIn.use { signIn ->
                credentials.signInWithDeviceSession(server, signIn.deviceSession(), drive)
                synchronized(this) { clearPairing() }
                reset()
                PairingResult.SIGNED_IN
            }
        }
    }

    private fun clearPairing() {
        pairing?.close()
        pairing = null
        pairingServer = null
        pairingDrive = null
    }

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

    /**
     * The library: from memory, else the copy this device kept (at once, and then read from Drive again in the
     * background), else from Drive. [force] always reads Drive. One load runs at a time: the car asks for
     * several lists at once, and each would otherwise list the whole Drive.
     */
    fun loadLibrary(force: Boolean = false): MediaLibrary {
        if (!force) library?.let { return it }
        synchronized(loading) {
            if (!force) {
                library?.let { return it }
                readStored()?.let { return it }
            }
            return readDrive()
        }
    }

    private fun readStored(): MediaLibrary? {
        val since = generation
        if (!credentials.isSignedIn) throw SignedOutException()
        val started = SystemClock.elapsedRealtime()
        val stored = store.read()?.let(::decodeLibrary) ?: return null
        synchronized(this) {
            if (since != generation) return null
            library = stored
        }
        Log.i(TAG, "library: device copy in ${SystemClock.elapsedRealtime() - started} ms")
        thread(name = "library-refresh") {
            try {
                val fresh = synchronized(loading) { if (since == generation) readDrive() else return@thread }
                if (fresh != stored) onLibraryChanged?.invoke()
            } catch (e: SignedOutException) {
                onLibraryChanged?.invoke()
            } catch (e: Exception) {
                // Offline, or Drive is slow: the device's copy stays. The class only, never a message.
                Log.w(TAG, "library: refresh failed (${e.javaClass.simpleName})")
            }
        }
        return stored
    }

    /** Under [loading]. Keeps the result only if nobody signed in or out meanwhile. */
    private fun readDrive(): MediaLibrary {
        val since = generation
        val loaded = withToken { client().loadLibrary(it) }
        Log.i(TAG, "library: " + loaded.steps.joinToString { "${it.name} ${it.ms} ms (${it.count})" })
        val bytes = encodeLibrary(loaded.library)
        val searchBytes = loaded.search.encode()
        synchronized(this) {
            if (since == generation) {
                library = loaded.library
                search = loaded.search
                bytes?.let(store::write)
                searchBytes?.let(searchStore::write)
            }
        }
        return loaded.library
    }

    /** Under this object's lock: nothing of the account that was signed in stays, on disk either. */
    private fun forgetLibrary() {
        generation++
        library = null
        search = null
        searchFailure = null
        store.delete()
        searchStore.delete()
    }

    /**
     * A cast-ticket stream URL for a Drive file (ADR 20261220-52 §5). Cached per file until shortly before
     * the ticket's own expiry; [fresh] mints a new one (after the relay answered `X-Cast-Ticket: no-token`).
     * A store preview's route instead of an id gives the store's own address, asked for each time.
     */
    fun streamUrl(fileId: String, fresh: Boolean = false): String {
        if (fileId.startsWith(BrowseTree.PREVIEW_PATH)) {
            return withToken { token -> client().previewUrl(token, fileId) }
        }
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

    /**
     * The search over every playable track, its index built: by the first search, never by a start. Its data comes from
     * memory, else from this device's copy, else (an app updated from before it kept one) from Drive. Blocks.
     */
    fun librarySearch(): LibrarySearch {
        loadLibrary()
        synchronized(searching) {
            val since = generation
            val started = SystemClock.elapsedRealtime()
            val ready = search ?: searchStore.read()?.let(::decodeSearch)?.also { stored ->
                // A refresh may have brought a newer one meanwhile.
                synchronized(this) { if (since == generation && search == null) search = stored }
            } ?: searchFromDrive()
            val tracks = ready.prepare()
            val ms = SystemClock.elapsedRealtime() - started
            if (ms > 5) Log.i(TAG, "search: ready in $ms ms ($tracks tracks)")
            return ready
        }
    }

    /** Every letter typed asks again, so after a failure Drive is left alone for a while. */
    private fun searchFromDrive(): LibrarySearch = synchronized(loading) {
        search?.let { return it }
        searchFailure?.let { (e, at) -> if (SystemClock.elapsedRealtime() - at < 30_000) throw e }
        try {
            readDrive()
        } catch (e: Exception) {
            searchFailure = e to SystemClock.elapsedRealtime()
            throw e
        }
        search ?: throw SignedOutException()
    }

    /** Runs one search and logs how long it took: counts only, never what was searched for. */
    fun <T> timedSearch(count: (T) -> Int, run: (LibrarySearch) -> T): T {
        val ready = librarySearch()
        val started = SystemClock.elapsedRealtimeNanos()
        return run(ready).also {
            Log.i(TAG, "search: ${(SystemClock.elapsedRealtimeNanos() - started) / 1000} us (${count(it)} found)")
        }
    }

    /** A track that only a search has shown: it is in no playlist. Only what is in memory; [findTrack] also looks further. */
    fun foundTrack(fileId: String): MediaTrack? = search?.track(fileId)

    /** As [foundTrack], also after a restart with the results still on the screen. Blocks. */
    fun findTrack(fileId: String): MediaTrack? = librarySearch().track(fileId)

    /** Forgets this device's sign-in (the server revokes it at Google unless it shares the browser's grant). */
    fun signOut() {
        val session = credentials.deviceSession
        val c = runCatching { client() }.getOrNull()
        credentials.signOut()
        synchronized(this) {
            accessToken = null
            forgetLibrary()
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
        forgetLibrary()
        synchronized(tickets) { tickets.clear() }
    }

    companion object {
        private const val TAG = "TgdLibrary"

        /** The production server: where the release builds pair and play. */
        const val PROD_SERVER = "https://traktor-google-drive-194132977379.europe-north1.run.app"

        @Volatile private var instance: TgdRepository? = null

        fun get(context: Context): TgdRepository =
            instance ?: synchronized(this) { instance ?: TgdRepository(context).also { instance = it } }
    }
}
