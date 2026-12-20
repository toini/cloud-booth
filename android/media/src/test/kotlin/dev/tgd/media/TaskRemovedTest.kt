package dev.tgd.media

import android.os.Looper
import androidx.media3.common.MediaItem
import androidx.media3.common.Player
import androidx.media3.common.SimpleBasePlayer
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

/** A player in a fixed state: whether the service plays on once its app's task is swiped away. */
private class StatePlayer(playWhenReady: Boolean, playbackState: Int, items: Int) : SimpleBasePlayer(Looper.getMainLooper()) {
    private val fixed = State.Builder()
        .setAvailableCommands(Player.Commands.Builder().addAllCommands().build())
        .setPlayWhenReady(playWhenReady, Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST)
        .setPlaybackState(if (items == 0) Player.STATE_IDLE else playbackState)
        .setPlaylist((0 until items).map { MediaItemData.Builder("item$it").setMediaItem(MediaItem.fromUri("https://x/$it")).build() })
        .build()

    override fun getState(): State = fixed

    override fun handleSetPlayWhenReady(playWhenReady: Boolean): ListenableFuture<*> = Futures.immediateVoidFuture()
}

@RunWith(RobolectricTestRunner::class)
class TaskRemovedTest {
    @Test
    fun playsOnWhilePlayingOrBuffering() {
        assertTrue(PlaybackService.keepsPlayingWithoutTask(StatePlayer(true, Player.STATE_READY, 3)))
        assertTrue(PlaybackService.keepsPlayingWithoutTask(StatePlayer(true, Player.STATE_BUFFERING, 1)))
    }

    @Test
    fun stopsWhenPausedEndedOrEmpty() {
        assertFalse(PlaybackService.keepsPlayingWithoutTask(StatePlayer(false, Player.STATE_READY, 3)))
        assertFalse(PlaybackService.keepsPlayingWithoutTask(StatePlayer(true, Player.STATE_ENDED, 3)))
        assertFalse(PlaybackService.keepsPlayingWithoutTask(StatePlayer(true, Player.STATE_IDLE, 0)))
        assertFalse(PlaybackService.keepsPlayingWithoutTask(StatePlayer(false, Player.STATE_IDLE, 2)))
    }
}
