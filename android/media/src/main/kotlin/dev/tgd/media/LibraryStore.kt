package dev.tgd.media

import java.io.File
import java.io.IOException

/**
 * The device's copy of the library (ADR 20261220-17, amendment 2026-12-22), in the app's private files and out of
 * backups. Only an optimisation: whatever goes wrong here is a miss, and the library is read from Drive.
 */
class LibraryStore(private val file: File) {
    fun read(): ByteArray? = try {
        file.takeIf { it.isFile }?.readBytes()
    } catch (e: IOException) {
        null
    }

    /** Through a second file, so a process that dies while writing leaves the old copy whole. */
    fun write(bytes: ByteArray) {
        val next = File(file.path + ".new")
        try {
            next.writeBytes(bytes)
            if (!next.renameTo(file)) next.delete()
        } catch (e: IOException) {
            next.delete()
        }
    }

    fun delete() {
        file.delete()
        File(file.path + ".new").delete()
    }
}
