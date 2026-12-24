package dev.tgd.media

import androidx.media3.common.MediaItem

/**
 * Which tracks are mixed into each other; the others follow without a gap (ADR 20261220-83, amendment "one mixing rule on every
 * device"). The app says it per track: only a preview set mixes. The car has no preview set, so it never mixes unless
 * [MIX_IN_CAR] is on.
 */
object MixRule {
    /** Mixes the tracks of every playlist in the car, except into and out of recorded sets. */
    const val MIX_IN_CAR = false

    fun mixes(from: MediaItem?, to: MediaItem, mixInCar: Boolean = MIX_IN_CAR): Boolean {
        if (to.mediaMetadata.extras?.getBoolean(BrowseTree.EXTRA_MIX) == true) return true
        val fromApp = to.mediaId.startsWith(BrowseTree.FILE_PREFIX)
        return mixInCar && !fromApp && from != null && !isSet(from) && !isSet(to)
    }

    private fun isSet(item: MediaItem) = item.mediaId.startsWith("set|")
}
