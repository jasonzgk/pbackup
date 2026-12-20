package app.backupduck

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [33])
class GalleryNamingTest {
    private fun item(filename: String, kind: String = "video") = JSONObject()
        .put("id", "abcd" + "1".repeat(60))
        .put("asset", JSONObject().put("kind", kind).put("resources",
            JSONArray().put(JSONObject().put("filename", filename))))

    @Test fun preferenceAndRecovery() {
        val context: Context = RuntimeEnvironment.getApplication()
        val video = item("Meeting 会议.mp4")
        assertEquals(FileNaming.ORIGINAL, FileNaming.current(context))
        val names = GalleryNaming.deliveryNames(video, "video/mp4", FileNaming.ORIGINAL)
        assertEquals("Meeting 会议.mp4", names.first())
        assertEquals("Meeting 会议_abcd.mp4", names[1])
        FileNaming.SUFFIX.save(context)
        assertEquals(names.drop(1), GalleryNaming.deliveryNames(video, "video/mp4", FileNaming.current(context)))
        val dated = GalleryNaming.deliveryNames(video, "video/mp4", FileNaming.DATE)
        assertEquals("BD_undated_abcd.mp4", dated.first())
        for (mode in FileNaming.values()) {
            val recover = GalleryNaming.deliveryNames(video, "video/mp4", mode, recovering = true)
            assertTrue(recover.containsAll(names + dated))
        }
    }

    @Test fun protectsPathsAndConvertedFormats() {
        for (bad in listOf("../bad.mp4", "bad\\file.mp4", ".hidden.mp4", "BD_undated_abcd.mp4")) {
            assertEquals("BD_undated_abcd.mp4", GalleryNaming.deliveryNames(item(bad), "video/mp4", FileNaming.ORIGINAL).first())
        }
        val longNames = GalleryNaming.deliveryNames(item("🌊".repeat(90) + ".mp4"), "video/mp4", FileNaming.ORIGINAL)
        assertTrue(longNames.all { it.toByteArray().size <= 255 && it.endsWith(".mp4") && !it.contains('?') })
        assertEquals("BD_undated_abcd_MP.jpg",
            GalleryNaming.deliveryNames(item("photo.heic", "motion"), "image/jpeg", FileNaming.ORIGINAL).first())
    }
}
