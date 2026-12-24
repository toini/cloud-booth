package dev.tgd.media

import android.os.Bundle
import android.provider.MediaStore
import dev.tgd.ffi.SpokenSearch

/** A voice request as the assistant sends it: the phrase, and in the extras the names it recognised in it. */
internal object SpokenRequest {
    fun of(phrase: String, extras: Bundle?): SpokenSearch {
        fun name(key: String) = extras?.getString(key).orEmpty()
        return SpokenSearch(
            phrase = phrase,
            title = name(MediaStore.EXTRA_MEDIA_TITLE),
            artist = name(MediaStore.EXTRA_MEDIA_ARTIST),
            album = name(MediaStore.EXTRA_MEDIA_ALBUM),
            playlist = @Suppress("DEPRECATION") name(MediaStore.EXTRA_MEDIA_PLAYLIST),
        )
    }
}
