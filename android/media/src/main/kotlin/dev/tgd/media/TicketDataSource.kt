package dev.tgd.media

import android.net.Uri
import androidx.media3.common.C
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.BaseDataSource
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.HttpDataSource
import java.io.IOException
import kotlin.math.min

/**
 * Plays `tgd://stream/<driveFileId>` through the server's cast relay (ADR 20261220-52 §5):
 *
 * - mints a cast-ticket URL when it opens, so a Google token never sits in a media URL;
 * - mints a fresh one and retries once when the relay answers `401` with `X-Cast-Ticket: no-token` (the token
 *   behind the ticket is gone, e.g. after a server restart) or `403` (the ticket expired);
 * - asks for a range on every open, `bytes=0-` included, as Chrome does for the web player: an unranged read
 *   would be one response as long as the set, past Cloud Run's limit, and the player would get no length;
 * - stitches the relay's ranged answers back into one stream. A ranged read is capped at 8 MiB per answer
 *   (Cloud Run's response limit, `proxy.rs`), with the file's true size in `Content-Range`; without this the
 *   player would take the end of the first slice for the end of a 1-2 GB set after any seek.
 *
 * [Uri.toString] of this source is always the `tgd://` address, never the ticket URL.
 */
@UnstableApi
class TicketDataSource(
    private val upstream: HttpDataSource,
    private val streamUrl: (fileId: String, fresh: Boolean) -> String,
) : BaseDataSource(/* isNetwork = */ true) {

    private var spec: DataSpec? = null
    private var fileId = ""
    private var url = ""
    private var position = 0L
    private var end = C.LENGTH_UNSET.toLong()
    private var bytesRemaining = C.LENGTH_UNSET.toLong()
    private var opened = false

    override fun open(dataSpec: DataSpec): Long {
        require(dataSpec.uri.scheme == SCHEME) { "not a $SCHEME: address" }
        transferInitializing(dataSpec)
        spec = dataSpec
        fileId = fileIdOf(dataSpec.uri) ?: throw IllegalArgumentException("no file id")
        position = dataSpec.position
        end = if (dataSpec.length == C.LENGTH_UNSET.toLong()) C.LENGTH_UNSET.toLong() else position + dataSpec.length
        url = mint(fresh = false)
        val total = openSlice()
        if (end == C.LENGTH_UNSET.toLong() && total != null) end = total
        bytesRemaining = if (end == C.LENGTH_UNSET.toLong()) C.LENGTH_UNSET.toLong() else end - position
        opened = true
        transferStarted(dataSpec)
        return bytesRemaining
    }

    /** Opens the relay at [position]; returns the file's total size when the answer was ranged. */
    private fun openSlice(): Long? {
        val base = spec ?: error("not open")
        fun at(u: String) = base.buildUpon()
            .setUri(Uri.parse(u))
            .setPosition(position)
            .setLength(if (end == C.LENGTH_UNSET.toLong()) C.LENGTH_UNSET.toLong() else end - position)
            // DefaultHttpDataSource sends no Range for an open-ended read from 0; ask for one anyway.
            .setHttpRequestHeaders(
                if (end == C.LENGTH_UNSET.toLong()) base.httpRequestHeaders + ("Range" to "bytes=$position-")
                else base.httpRequestHeaders,
            )
            .build()
        try {
            upstream.open(at(url))
        } catch (e: HttpDataSource.InvalidResponseCodeException) {
            if (!isTicketRefused(e)) throw e
            upstream.close()
            url = mint(fresh = true)
            upstream.open(at(url))
        }
        return totalSize(upstream.responseHeaders)
    }

    /** ExoPlayer retries an [IOException] and gives up on anything else, so a failed mint is one. */
    private fun mint(fresh: Boolean): String = try {
        streamUrl(fileId, fresh)
    } catch (e: IOException) {
        throw e
    } catch (e: Exception) {
        throw IOException("could not mint a stream ticket", e)
    }

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        if (length == 0) return 0
        if (bytesRemaining == 0L) return C.RESULT_END_OF_INPUT
        while (true) {
            val wanted = if (bytesRemaining == C.LENGTH_UNSET.toLong()) length else min(length.toLong(), bytesRemaining).toInt()
            val n = upstream.read(buffer, offset, wanted)
            if (n != C.RESULT_END_OF_INPUT) {
                position += n
                if (bytesRemaining != C.LENGTH_UNSET.toLong()) bytesRemaining -= n
                bytesTransferred(n)
                return n
            }
            // The end of one slice; the next one starts where it stopped.
            if (end == C.LENGTH_UNSET.toLong() || position >= end) return C.RESULT_END_OF_INPUT
            upstream.close()
            openSlice()
        }
    }

    override fun getUri(): Uri? = spec?.uri

    override fun getResponseHeaders(): Map<String, List<String>> = upstream.responseHeaders

    override fun close() {
        spec = null
        try {
            upstream.close()
        } finally {
            if (opened) {
                opened = false
                transferEnded()
            }
        }
    }

    class Factory(
        private val upstream: HttpDataSource.Factory,
        private val streamUrl: (fileId: String, fresh: Boolean) -> String,
    ) : DataSource.Factory {
        override fun createDataSource(): DataSource = TicketDataSource(upstream.createDataSource(), streamUrl)
    }

    companion object {
        const val SCHEME = "tgd"

        fun uriFor(fileId: String): Uri = Uri.Builder().scheme(SCHEME).authority("stream").appendPath(fileId).build()

        fun fileIdOf(uri: Uri): String? = uri.lastPathSegment?.takeIf { it.isNotEmpty() }

        internal fun isTicketRefused(e: HttpDataSource.InvalidResponseCodeException): Boolean {
            if (e.responseCode == 403) return true
            if (e.responseCode != 401) return false
            // HttpURLConnection puts the status line under a null key, so keys are nullable here.
            return e.headerFields.entries.any { entry ->
                val key: String? = entry.key
                key.equals("X-Cast-Ticket", ignoreCase = true) &&
                    entry.value.orEmpty().any { it.equals("no-token", ignoreCase = true) }
            }
        }

        /** `bytes 0-8388607/1234567890` → 1234567890. */
        internal fun totalSize(headers: Map<String, List<String>>): Long? {
            val value = headers.entries.firstOrNull { (it.key as String?).equals("Content-Range", ignoreCase = true) }
                ?.value?.firstOrNull() ?: return null
            return value.substringAfterLast('/', "").trim().toLongOrNull()
        }
    }
}
