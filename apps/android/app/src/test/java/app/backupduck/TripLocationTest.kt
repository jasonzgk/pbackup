package app.backupduck

import java.io.File
import java.nio.ByteBuffer
import org.junit.Assert.*
import org.junit.Test

class TripLocationTest {
    private fun box(type: String, payload: ByteArray) = ByteBuffer.allocate(8 + payload.size)
        .putInt(8 + payload.size).put(type.toByteArray(Charsets.ISO_8859_1)).put(payload).array()

    @Test fun distinguishMissingFromValidCoordinates() {
        assertTrue(TripLocation.missing(null))
        assertTrue(TripLocation.missing(doubleArrayOf(0.0, 0.0)))
        assertFalse(TripLocation.missing(doubleArrayOf(0.0, -1.0)))
        for (input in listOf("0,0", "NaN,0", "0,181", "-91,0", "1,2,3")) assertNull(TripLocation.parse(input))
    }

    @Test fun writeOnceAndKeepMediaAtOriginalOffset() {
        val file = File.createTempFile("trip", ".mp4")
        val city = TripLocation(37.7749, -122.4194)
        val media = box("mdat", ByteArray(128) { 33 })
        val zero = box("©xyz", ByteArray(4) + "+00.0000+000.0000/".toByteArray())
        try {
            for (existing in listOf(byteArrayOf(), box("udta", zero))) {
                val movie = box("moov", box("mvhd", ByteArray(24)) + existing)
                file.writeBytes(movie + media)
                assertTrue(city.writeMovie(file))
                val result = file.readBytes()
                assertArrayEquals(media, result.copyOfRange(movie.size, movie.size + media.size))
                assertTrue(result.toString(Charsets.ISO_8859_1).contains("+37.7749-122.4194/"))
                assertFalse(TripLocation(42.0, 11.0).writeMovie(file))
                assertArrayEquals(result, file.readBytes())
            }
            file.writeBytes(box("moov", box("udta", zero)).dropLast(2).toByteArray())
            assertTrue(runCatching { city.writeMovie(file) }.isFailure)
        } finally { file.delete() }
    }
}
