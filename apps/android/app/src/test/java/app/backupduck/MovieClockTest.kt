package app.backupduck

import org.junit.Assert.*
import org.junit.Test
import java.io.File
import java.nio.ByteBuffer

class MovieClockTest {
    private fun box(type: String, payload: ByteArray) = ByteBuffer.allocate(8 + payload.size)
        .putInt(8 + payload.size).put(type.toByteArray()).put(payload).array()

    @Test fun shiftsHeadersOnly() {
        val file = File.createTempFile("movie", ".mp4")
        try {
            val media = box("mdat", ByteArray(16) { 42 })
            fun movie(time: Long) = media + box("moov",
                box("mvhd", ByteBuffer.allocate(8).putInt(0).putInt(time.toInt()).array()) +
                box("trak", box("mdia", box("mdhd", ByteBuffer.allocate(12).putInt(1 shl 24).putLong(time).array()))))
            file.writeBytes(movie(0))
            MovieClock.setCreation(file, 1700000000000L)
            assertArrayEquals(movie(3782844800L), file.readBytes())
            file.writeBytes(movie(0).dropLast(1).toByteArray())
            assertTrue(runCatching { MovieClock.setCreation(file, 1000) }.isFailure)
        } finally { file.delete() }
    }
}
