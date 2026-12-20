package dev.tgd.media

import android.net.Uri
import androidx.media3.common.C
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.HttpDataSource
import androidx.media3.datasource.TransferListener
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.io.ByteArrayOutputStream

/**
 * The relay as `proxy.rs` answers: an unranged read streams the whole file with no length, a ranged read
 * answers at most [slice] bytes with the true total in `Content-Range`, and a ticket whose token is gone
 * answers 401 `X-Cast-Ticket: no-token`.
 */
private class FakeRelay(private val file: ByteArray, private val slice: Int) : HttpDataSource {
    val opened = mutableListOf<Pair<String, Long>>()
    var refuseTickets = mutableSetOf<String>()
    val ranges = mutableListOf<String?>()
    private var data = ByteArray(0)
    private var at = 0
    private var headers: Map<String, List<String>> = emptyMap()

    override fun open(dataSpec: DataSpec): Long {
        val ticket = dataSpec.uri.getQueryParameter("ticket") ?: ""
        opened += ticket to dataSpec.position
        if (ticket in refuseTickets) {
            throw HttpDataSource.InvalidResponseCodeException(
                // As HttpURLConnection reports them: the status line under a null key.
                401, "Unauthorized", null,
                @Suppress("UNCHECKED_CAST")
                (hashMapOf<String?, List<String>>(null to listOf("HTTP/1.1 401 Unauthorized"), "x-cast-ticket" to listOf("no-token"))
                    as Map<String, List<String>>),
                dataSpec, ByteArray(0),
            )
        }
        val start = dataSpec.position.toInt()
        val ranged = dataSpec.httpRequestHeaders.keys.any { it.equals("Range", ignoreCase = true) }
        ranges += dataSpec.httpRequestHeaders["Range"]
        if (start == 0 && dataSpec.length == C.LENGTH_UNSET.toLong() && !ranged) {
            data = file
            headers = emptyMap()
            at = 0
            return C.LENGTH_UNSET.toLong()
        }
        val requestedEnd = if (dataSpec.length == C.LENGTH_UNSET.toLong()) file.size else start + dataSpec.length.toInt()
        val endExclusive = minOf(requestedEnd, start + slice, file.size)
        data = file.copyOfRange(start, endExclusive)
        headers = mapOf("Content-Range" to listOf("bytes $start-${endExclusive - 1}/${file.size}"))
        at = 0
        return data.size.toLong()
    }

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        if (at >= data.size) return C.RESULT_END_OF_INPUT
        val n = minOf(length, data.size - at)
        System.arraycopy(data, at, buffer, offset, n)
        at += n
        return n
    }

    override fun close() {}
    override fun getUri(): Uri? = null
    override fun getResponseHeaders() = headers
    override fun addTransferListener(transferListener: TransferListener) {}
    override fun setRequestProperty(name: String, value: String) {}
    override fun clearRequestProperty(name: String) {}
    override fun clearAllRequestProperties() {}
    override fun getResponseCode() = 200
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class TicketDataSourceTest {
    private val file = ByteArray(10_000) { (it % 251).toByte() }

    private fun readAll(source: TicketDataSource, spec: DataSpec): ByteArray {
        source.open(spec)
        val out = ByteArrayOutputStream()
        val buf = ByteArray(777)
        while (true) {
            val n = source.read(buf, 0, buf.size)
            if (n == C.RESULT_END_OF_INPUT) break
            out.write(buf, 0, n)
        }
        source.close()
        return out.toByteArray()
    }

    private fun minting(): Pair<MutableList<Boolean>, (String, Boolean) -> String> {
        val calls = mutableListOf<Boolean>()
        return calls to { id, fresh ->
            calls += fresh
            "http://10.0.2.2:8080/api/proxy/cast/$id?ticket=t${calls.size}"
        }
    }

    @Test
    fun `a seek reads past the relay's slice limit to the true end of the file`() {
        val relay = FakeRelay(file, slice = 3_000)
        val (_, mint) = minting()
        val source = TicketDataSource(relay, mint)
        val spec = DataSpec.Builder().setUri(TicketDataSource.uriFor("drive-z11-3")).setPosition(1_234).build()

        assertEquals(10_000L - 1_234, source.open(spec))
        source.close()
        val bytes = readAll(source, spec)

        assertArrayEquals(file.copyOfRange(1_234, 10_000), bytes)
        assertEquals(listOf(1_234L, 4_234L, 7_234L), relay.opened.drop(1).map { it.second })
    }

    @Test
    fun `a read from the start is ranged too, and knows the file's length`() {
        val relay = FakeRelay(file, slice = 3_000)
        val (_, mint) = minting()
        val source = TicketDataSource(relay, mint)
        assertEquals(10_000L, source.open(DataSpec(TicketDataSource.uriFor("f"))))
        source.close()
        relay.ranges.clear()
        val bytes = readAll(source, DataSpec(TicketDataSource.uriFor("f")))
        assertArrayEquals(file, bytes)
        assertEquals("bytes=0-", relay.ranges.first())
    }

    @Test
    fun `a failed mint is an IOException, which the player retries`() {
        val source = TicketDataSource(FakeRelay(file, slice = 3_000)) { _, _ -> throw IllegalStateException("offline") }
        val e = runCatching { source.open(DataSpec(TicketDataSource.uriFor("f"))) }.exceptionOrNull()
        assertTrue(e is java.io.IOException)
    }

    @Test
    fun `a bounded read stops at its length`() {
        val relay = FakeRelay(file, slice = 3_000)
        val (_, mint) = minting()
        val spec = DataSpec.Builder().setUri(TicketDataSource.uriFor("f")).setPosition(100).setLength(5_000).build()
        assertArrayEquals(file.copyOfRange(100, 5_100), readAll(TicketDataSource(relay, mint), spec))
    }

    @Test
    fun `a ticket with no token behind it is minted again once`() {
        val relay = FakeRelay(file, slice = 3_000).apply { refuseTickets += "t1" }
        val (calls, mint) = minting()
        val bytes = readAll(TicketDataSource(relay, mint), DataSpec(TicketDataSource.uriFor("f")))
        assertArrayEquals(file, bytes)
        assertEquals(listOf(false, true), calls)
        assertEquals(listOf("t1", "t2"), relay.opened.map { it.first }.distinct())
    }

    @Test
    fun `the source's uri is the tgd address, never the ticket url`() {
        val relay = FakeRelay(file, slice = 3_000)
        val (_, mint) = minting()
        val source = TicketDataSource(relay, mint)
        source.open(DataSpec(TicketDataSource.uriFor("drive-gig-one")))
        assertEquals("tgd://stream/drive-gig-one", source.uri.toString())
        assertFalse(source.uri.toString().contains("ticket"))
        source.close()
    }

    @Test
    fun `refused tickets are told apart from other failures`() {
        fun e(code: Int, headers: Map<String, List<String>>) = HttpDataSource.InvalidResponseCodeException(
            code, null, null, headers, DataSpec(Uri.parse("http://x")), ByteArray(0),
        )
        assertTrue(TicketDataSource.isTicketRefused(e(401, mapOf("X-Cast-Ticket" to listOf("no-token")))))
        assertTrue(TicketDataSource.isTicketRefused(e(403, emptyMap())))
        assertFalse(TicketDataSource.isTicketRefused(e(401, emptyMap())))
        assertFalse(TicketDataSource.isTicketRefused(e(404, emptyMap())))
    }
}
