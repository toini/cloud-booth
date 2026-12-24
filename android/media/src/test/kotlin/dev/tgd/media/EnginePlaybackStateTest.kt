package dev.tgd.media

import androidx.media3.common.Player
import org.junit.Assert.assertEquals
import org.junit.Test

class EnginePlaybackStateTest {
    private fun state(
        empty: Boolean = false,
        prepared: Boolean = true,
        failed: Boolean = false,
        ended: Boolean = false,
        loaded: Boolean = false,
    ) = playbackState(empty, prepared, failed, ended, loaded)

    /**
     * The car's first call on a fresh install. As BUFFERING it crashed the service, so the car had no Sign in button; as ENDED
     * the car drew an empty player bar.
     */
    @Test
    fun preparingAnEmptyQueueIsIdle() {
        assertEquals(Player.STATE_IDLE, state(empty = true))
    }

    @Test
    fun followsTheEngine() {
        assertEquals(Player.STATE_IDLE, state(empty = true, prepared = false))
        assertEquals(Player.STATE_IDLE, state(prepared = false))
        assertEquals(Player.STATE_BUFFERING, state())
        assertEquals(Player.STATE_READY, state(loaded = true))
        assertEquals(Player.STATE_ENDED, state(ended = true))
    }

    /** Media3 accepts a player error only in IDLE. */
    @Test
    fun anErrorIsAlwaysIdle() {
        val both = listOf(false, true)
        for (empty in both) for (prepared in both) for (ended in both) for (loaded in both) {
            assertEquals(Player.STATE_IDLE, state(empty, prepared, failed = true, ended, loaded))
        }
    }
}
