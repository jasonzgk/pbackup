package app.backupduck

import android.content.Context
import org.json.JSONObject
import java.time.Instant
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import java.util.Locale

internal enum class FileNaming(val label: Int) {
    ORIGINAL(R.string.naming_original),
    SUFFIX(R.string.naming_suffix),
    DATE(R.string.naming_date);

    fun save(context: Context) {
        preferences(context).edit().putString("mode", name).apply()
    }

    companion object {
        private fun preferences(context: Context) =
            context.getSharedPreferences("gallery_naming", Context.MODE_PRIVATE)

        fun current(context: Context): FileNaming {
            val saved = preferences(context).getString("mode", null)
            return values().firstOrNull { it.name == saved } ?: ORIGINAL
        }
    }
}

/** Stable, readable delivery names. The full asset identity remains in the receiver store. */
internal object GalleryNaming {
    private val dateFormat = DateTimeFormatter.ofPattern("uuuuMMdd_HHmmss'Z'", Locale.ROOT).withZone(ZoneOffset.UTC)
    private val assetID = Regex("[0-9a-f]{64}")
    private val safeExtension = Regex("[A-Za-z0-9]{1,12}")

    private fun extension(item: JSONObject, outputMime: String? = null): String {
        val asset = item.getJSONObject("asset")
        if (asset.getString("kind") == "motion") return if (outputMime == "image/heic") ".heic" else ".jpg"
        if (asset.optJSONObject("metadata")?.has("burst_group_ref") == true) return ".jpg"
        val resource = asset.getJSONArray("resources").getJSONObject(0)
        val raw = resource.getString("filename").substringAfterLast('.', "")
        if (raw.isEmpty()) return ""
        check(safeExtension.matches(raw)) { "unsupported_extension" }
        return ".$raw"
    }

    fun legacyName(item: JSONObject, outputMime: String? = null): String = "BD_${item.getString("id")}${extension(item, outputMime)}"

    fun name(item: JSONObject, suffixLength: Int = 4, outputMime: String? = null): String {
        val id = item.getString("id")
        check(assetID.matches(id)) { "invalid_asset_id" }
        check(suffixLength in listOf(4, 8, 12, 16, 32, 64)) { "invalid_suffix_length" }
        val asset = item.getJSONObject("asset")
        val captured = MediaDates.captured(asset.optJSONObject("metadata"))
        val date = captured?.let { dateFormat.format(Instant.ofEpochMilli(it)) } ?: "undated"
        // The Motion Photo format recommends an MP suffix. Readers may ignore
        // motion metadata when a delivery name does not follow that pattern.
        val motion = if (asset.getString("kind") == "motion") "_MP" else ""
        return "BD_${date}_${id.take(suffixLength)}${motion}${extension(item, outputMime)}"
    }

    // Keep generated names reserved for legacy recovery and converted media.
    fun deliveryNames(item: JSONObject, mime: String, mode: FileNaming, recovering: Boolean = false): List<String> {
        val dated = candidates(item, mime)
        val asset = item.getJSONObject("asset")
        if (asset.getString("kind") == "motion" ||
            asset.optJSONObject("metadata")?.has("burst_group_ref") == true) return dated
        val raw = asset.getJSONArray("resources").getJSONObject(0).optString("filename")
        val ext = extension(item, mime)
        if (raw.isBlank() || raw.startsWith('.') || raw != raw.trim() || raw.endsWith('.') ||
            raw.any { it.isISOControl() || it in "/\\:*?\"<>|" } ||
            GalleryInventory.isDeliveryName(raw)) return dated
        val stem = raw.removeSuffix(ext)
        val suffixed = listOf(4, 8, 12, 16, 32, 64).map { length ->
            val tail = "_"+item.getString("id").take(length)+ext
            var prefix = stem
            while ((prefix + tail).toByteArray().size > 255) {
                prefix = prefix.substring(0, prefix.offsetByCodePoints(prefix.length, -1))
            }
            prefix + tail
        }
        val original = listOf(raw).filter { it.toByteArray().size <= 255 }
        if (recovering) return (original + suffixed + dated).distinct()
        return when (mode) {
            FileNaming.ORIGINAL -> original + suffixed
            FileNaming.SUFFIX -> suffixed
            FileNaming.DATE -> dated
        }
    }

    fun candidates(item: JSONObject, outputMime: String? = null): List<String> {
        val current = listOf(4, 8, 12, 16, 32, 64).map { name(item, it, outputMime) }
        // Retain the previous names for interrupted publications. New copies
        // choose a current name first; confirmed copies use their stored URI.
        if (item.getJSONObject("asset").getString("kind") != "motion") return current
        return current + current.map { it.replace("_MP.", ".") }
    }
}
