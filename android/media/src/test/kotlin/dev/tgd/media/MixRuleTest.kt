package dev.tgd.media

import android.os.Bundle
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class MixRuleTest {
    private fun item(id: String, mix: Boolean = false) = MediaItem.Builder()
        .setMediaId(id)
        .setMediaMetadata(MediaMetadata.Builder().setExtras(Bundle().apply { putBoolean(BrowseTree.EXTRA_MIX, mix) }).build())
        .build()

    @Test
    fun `the app says which track is mixed into`() {
        assertTrue(MixRule.mixes(item("file|a"), item("file|b", mix = true)))
        assertFalse(MixRule.mixes(item("file|a", mix = true), item("file|b")))
    }

    @Test
    fun `the car does not mix a playlist`() {
        assertFalse(MixRule.mixes(item("entry|p|1"), item("entry|p|2")))
    }

    @Test
    fun `with the switch on, the car mixes a playlist but not recorded sets`() {
        fun mixes(from: String, to: String) = MixRule.mixes(item(from), item(to), mixInCar = true)
        assertTrue(mixes("entry|p|1", "entry|p|2"))
        assertFalse(mixes("set|1", "entry|p|2"))
        assertFalse(mixes("entry|p|1", "set|1"))
        assertFalse("the app decides for its own queue", mixes("file|a", "file|b"))
    }
}
