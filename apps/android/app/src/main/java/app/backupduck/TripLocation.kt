package app.backupduck

import java.io.File
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.util.Locale

/** Approximate coordinates are only accepted from an explicit folder rule. */
internal data class TripLocation(val lat: Double, val lon: Double) {
    companion object {
        fun parse(text: String): TripLocation? {
            val pair = text.split(',')
            if (pair.size != 2) return null
            val lat = pair[0].toDoubleOrNull() ?: return null
            val lon = pair[1].toDoubleOrNull() ?: return null
            if (lat !in -90.0..90.0 || lon !in -180.0..180.0 || lat == 0.0 && lon == 0.0) return null
            return TripLocation(lat, lon)
        }

        fun missing(point: DoubleArray?) = point == null || point.size == 2 && point.all { it == 0.0 }

        fun placeholder(value: String): Boolean =
            Regex("""[+-]0{2}(?:\.0+)?[+-]0{3}(?:\.0+)?(?:[+-][0-9.]+)?/?""").matches(value.trimEnd('\u0000'))
    }

    // Leave media and chunk offsets untouched. Replace moov with an equal-sized
    // free box, appending a new moov containing the QuickTime user-data tag.
    fun writeMovie(copy: File): Boolean = RandomAccessFile(copy, "rw").use { file ->
        var budget = 100000
        fun boxes(start: Long, end: Long, visit: (Long, Long, String) -> Unit) {
            var pos = start
            while (pos < end) {
                require(--budget >= 0 && end - pos >= 8)
                file.seek(pos)
                val size = file.readInt().toLong() and 0xffffffffL
                val type = ByteArray(4).also { file.readFully(it) }.toString(Charsets.ISO_8859_1)
                val length = if (size == 1L) file.readLong() else size
                require(length in (file.filePointer - pos)..(end - pos))
                if (type == "moov" || type == "udta" || type == "©xyz") require(size != 1L)
                visit(pos, length, type)
                pos += length
            }
        }
        var movie = -1L
        var size = 0L
        var user = -1L
        var userSize = 0L
        var tag = -1L
        var oldSize = 0L
        var preserve = false
        boxes(0, file.length()) { p, n, t ->
            if (t == "moof") preserve = true
            if (t == "moov") {
                require(movie < 0)
                movie = p
                size = n
            }
        }
        require(movie >= 0 && size <= 32L * 1024 * 1024)
        boxes(movie + 8, movie + size) { p, n, t ->
            if (t == "mvex") preserve = true
            if (t == "udta") {
                require(user < 0)
                user = p
                userSize = n
                boxes(p + 8, p + n) { q, count, name ->
                    if (name == "loci") preserve = true
                    if (name == "©xyz") {
                        require(tag < 0 && count in 13..512)
                        file.seek(q + 12)
                        val text = ByteArray(count.toInt() - 12).also { file.readFully(it) }
                        if (!placeholder(text.toString(Charsets.US_ASCII))) preserve = true
                        tag = q
                        oldSize = count
                    }
                }
            }
        }
        if (preserve) return false
        val data = ByteArray(size.toInt())
        file.seek(movie)
        file.readFully(data)
        // Keep other location representations, including Apple keyed metadata.
        if (data.toString(Charsets.ISO_8859_1).contains("com.apple.quicktime.location.ISO6709")) return false
        val point = String.format(Locale.ROOT, "%+08.4f%+09.4f/", lat, lon).toByteArray()
        val length = 12 + point.size
        val add = length + (if (user < 0) 8 else 0) - oldSize.toInt()
        val index = when {
            tag >= 0 -> tag - movie
            user >= 0 -> user + 8 - movie
            else -> size
        }.toInt()
        val header = ByteBuffer.wrap(data)
        header.putInt(0, data.size + add)
        if (user >= 0) header.putInt((user - movie).toInt(), userSize.toInt() + add)
        file.seek(file.length())
        file.write(data, 0, index)
        if (user < 0) {
            file.writeInt(length + 8)
            file.writeBytes("udta")
        }
        file.writeInt(length)
        file.writeBytes("©xyz")
        file.writeShort(point.size)
        file.writeShort(0x15c7)
        file.write(point)
        val tail = index + oldSize.toInt()
        file.write(data, tail, data.size - tail)
        file.seek(movie + 4)
        file.writeBytes("free")
        true
    }
}
