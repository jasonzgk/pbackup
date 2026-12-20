package app.backupduck

import java.io.File
import java.io.RandomAccessFile

/** Only edit the fixed-width creation fields in a private publication copy. */
internal object MovieClock {
    fun setCreation(copy: File, millis: Long) {
        val seconds = millis / 1000 + 2082844800L
        RandomAccessFile(copy, "rw").use { file ->
            var found = false
            var remaining = 100000
            fun walk(start: Long, end: Long, parent: String) {
                var pos = start
                while (pos < end) {
                    require(--remaining >= 0 && end - pos >= 8)
                    file.seek(pos)
                    val size = file.readInt().toLong() and 0xffffffffL
                    val type = String(ByteArray(4).also { file.readFully(it) }, Charsets.ISO_8859_1)
                    val length = when (size) {
                        0L -> end - pos
                        1L -> file.readLong()
                        else -> size
                    }
                    val body = file.filePointer
                    require(length in (body - pos)..(end - pos))
                    val next = pos + length
                    when (parent to type) {
                        "" to "moov", "moov" to "trak", "trak" to "mdia" -> walk(body, next, type)
                        "moov" to "mvhd", "trak" to "tkhd", "mdia" to "mdhd" -> {
                            require(next - body >= 8)
                            val version = file.readUnsignedByte()
                            file.seek(body + 4)
                            when (version) {
                                0 -> {
                                    require(seconds in 1..0xffffffffL)
                                    file.writeInt(seconds.toInt())
                                }
                                1 -> {
                                    require(next - body >= 12)
                                    file.writeLong(seconds)
                                }
                                else -> error("Unsupported movie time version")
                            }
                            if (type == "mvhd") found = true
                        }
                    }
                    pos = next
                }
            }
            walk(0, file.length(), "")
            check(found) { "publication_date_failed" }
        }
    }
}
