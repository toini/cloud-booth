package dev.tgd.media

import java.io.File
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class LibraryStoreTest {
    @get:Rule val folder = TemporaryFolder()

    @Test
    fun `keeps the newest copy, and nothing after a delete`() {
        val store = LibraryStore(File(folder.root, "library.json"))
        assertNull(store.read())
        store.write(byteArrayOf(1))
        store.write(byteArrayOf(2, 3))
        assertArrayEquals(byteArrayOf(2, 3), store.read())
        store.delete()
        assertNull(store.read())
        assertEquals(0, folder.root.list()?.size)
    }

    @Test
    fun `a folder that cannot be written is only a miss`() {
        val store = LibraryStore(File(folder.root, "missing/library.json"))
        store.write(byteArrayOf(1))
        assertNull(store.read())
    }
}
