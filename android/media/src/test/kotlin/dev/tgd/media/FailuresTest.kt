package dev.tgd.media

import dev.tgd.ffi.TgdException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class FailuresTest {
    private val stack = "dev.tgd.media.SignedOutException: signed out\n\tat dev.tgd.media.TgdRepository.accessToken(TgdRepository.kt:111)"

    private fun say(e: Throwable) = Failures.readable(RuntimeEnvironment.getApplication(), "testing", e)

    @Test
    fun `no failure shows its class, its detail or its stack`() {
        val failures = listOf(
            TgdException.Network(stack),
            TgdException.Playback(stack),
            TgdException.Collection(stack),
            TgdException.Config(stack),
            TgdException.Server(503u, "oops"),
            IllegalStateException(stack),
            java.io.IOException(stack),
        )
        for (e in failures) {
            val text = say(e)
            for (raw in listOf("Exception", "dev.tgd", "\n", "503", "oops")) assertFalse("$raw in: $text", text.contains(raw))
        }
    }

    @Test
    fun `a missing sign-in says so`() {
        val signIn = "Sign in to play your Traktor collection"
        assertEquals(signIn, say(SignedOutException()))
        assertEquals(signIn, say(TgdException.SignedOut()))
    }

    @Test
    fun `a network failure names the connection`() {
        assertEquals("Can’t reach Cloud Booth. Check the connection and try again.", say(TgdException.Network("dns error")))
    }
}
