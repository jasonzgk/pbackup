import Foundation
import AVFoundation
import ImageIO

enum FolderMediaError: LocalizedError {
  case unsupported, changed
  var errorDescription: String? {
    NSLocalizedString(self == .changed ? "folder_file_changed" : "folder_unsupported_media", comment: "")
  }
}

struct FolderEntry: Decodable, Identifiable {
  let relative: String
  let source_id: String
  let revision: String
  let size: UInt64
  let media_type: String
  let modified_ms: UInt64
  var state: String?
  var id: String { relative }
}
enum FolderMedia {
  struct Prepared { let primary: String; let paired: String?; let metadata: [String: String]; var wallTime: Date? = nil; var located = false }
  struct ImageInfo {
    let date: Date?
    let identifier: String?
    var wallTime: Date? = nil
    var located = false
    var reference: TripReference? = nil
    var zoned = false
  }
  static func image(_ url: URL) throws -> ImageInfo {
    guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
      let fields = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [String: Any] else { throw FolderMediaError.unsupported }
    let exif = fields[kCGImagePropertyExifDictionary as String] as? [String: Any] ?? [:]
    let apple = fields[kCGImagePropertyMakerAppleDictionary as String] as? [String: Any]
    let formatter = DateFormatter(); formatter.locale = Locale(identifier: "en_US_POSIX")
    formatter.dateFormat = "yyyy:MM:dd HH:mm:ss"
    let text = exif[kCGImagePropertyExifDateTimeOriginal as String] as? String
    let gps = fields[kCGImagePropertyGPSDictionary as String] as? [String: Any]
    let lat = gps?[kCGImagePropertyGPSLatitude as String] as? Double
    let lon = gps?[kCGImagePropertyGPSLongitude as String] as? Double
    let located = (lat ?? 0) != 0 || (lon ?? 0) != 0
    var zoned = false
    if let offset = exif["OffsetTimeOriginal"] as? String,
       offset.range(of: #"^[+-][0-9]{2}:[0-5][0-9]$"#, options: .regularExpression) != nil,
       let h = Int(offset.prefix(3)), let m = Int(offset.suffix(2)), abs(h) <= 14,
       let zone = TimeZone(secondsFromGMT: h * 3600 + (offset.hasPrefix("-") ? -m : m) * 60) {
      formatter.timeZone = zone
      zoned = true
    }
    let date = text.flatMap(formatter.date(from:))
    formatter.timeZone = TimeZone(secondsFromGMT: 0)
    var reference: TripReference?
    if zoned, let date, located, let lat, let lon, (0...90).contains(lat), (0...180).contains(lon),
       let ns = gps?[kCGImagePropertyGPSLatitudeRef as String] as? String, ["N", "S"].contains(ns),
       let ew = gps?[kCGImagePropertyGPSLongitudeRef as String] as? String, ["E", "W"].contains(ew) {
      reference = TripReference(date: date, lat: ns == "S" ? -lat : lat, lon: ew == "W" ? -lon : lon)
    }
    return ImageInfo(date: date, identifier: apple?["17"] as? String,
      wallTime: text.flatMap(formatter.date(from:)), located: located, reference: reference, zoned: zoned)
  }
  static func video(_ url: URL) async throws -> (Date?, String?) {
    let asset = AVURLAsset(url: url)
    let metadata = try await asset.load(.metadata)
    var identifier: String?
    for item in metadata where item.identifier?.rawValue == "mdta/com.apple.quicktime.content.identifier" {
      identifier = try await item.load(.stringValue)
    }
    let creation = try await asset.load(.creationDate)
    var date = try await creation?.load(.dateValue)
    if date == nil, let text = try await creation?.load(.stringValue) { date = ISO8601DateFormatter().date(from: text) }
    return (date, identifier)
  }
  static func prepare(root: URL, entry: FolderEntry, allows: (String) async -> Bool = { _ in true }) async throws -> Prepared {
    let url = root.appendingPathComponent(entry.relative).standardizedFileURL
    guard url.resolvingSymlinksInPath().path == url.path else { throw FolderMediaError.unsupported }
    guard FileManager.default.fileExists(atPath: url.path) else { throw FolderMediaError.changed }
    guard FileManager.default.isReadableFile(atPath: url.path) else { throw CocoaError(.fileReadNoPermission) }
    let isVideo = entry.media_type.hasPrefix("video/")
    let info: ImageInfo
    let videoInfo: (Date?, String?)
    if isVideo { info = ImageInfo(date: nil, identifier: nil); videoInfo = try await video(url) }
    else {
      info = try await Task.detached(priority: .utility) { try image(url) }.value
      videoInfo = (nil, nil)
    }
    let stem = url.deletingPathExtension()
    var primary = entry.relative; var paired: String?
    var date = isVideo ? videoInfo.0 : info.date
    // Same basename is only a candidate; Apple pairing identifiers must agree.
    if let identifier = isVideo ? videoInfo.1 : info.identifier {
      let extensions = isVideo ? ["HEIC", "heic", "JPG", "jpg", "JPEG", "jpeg"] : ["MOV", "mov"]
      for ext in extensions {
        let sibling = stem.appendingPathExtension(ext)
        guard FileManager.default.fileExists(atPath: sibling.path), sibling.resolvingSymlinksInPath().path == sibling.path else { continue }
        let relative = String(sibling.path.dropFirst(root.path.count + 1))
        guard await allows(relative) else { continue }
        if isVideo {
          let imageInfo = try? await Task.detached(priority: .utility) { try image(sibling) }.value
          if imageInfo?.identifier == identifier {
            primary = String(sibling.path.dropFirst(root.path.count + 1)); paired = entry.relative; date = imageInfo?.date; break
          }
        } else if let companion = try? await video(sibling), companion.1 == identifier {
          paired = String(sibling.path.dropFirst(root.path.count + 1)); break
        }
      }
    }
    // Fallback is explicit, never the upload date. Originals remain unchanged.
    let capture = date ?? Date(timeIntervalSince1970: Double(entry.modified_ms) / 1000)
    return Prepared(primary: primary, paired: paired, metadata: ["created_at_ms": String(Int64(capture.timeIntervalSince1970 * 1000)), "date_source": date == nil ? "file_modified" : "embedded"],
      wallTime: info.wallTime, located: info.located)
  }
}

struct TripReference: Sendable {
  let date: Date
  let lat: Double
  let lon: Double

  // Sorted, original GPS references only. Never chain through a suggestion.
  static func match(_ date: Date, in refs: [TripReference]) -> String? {
    var low = 0, high = refs.count
    while low < high {
      let mid = (low + high) / 2
      if refs[mid].date < date { low = mid + 1 } else { high = mid }
    }
    guard low > 0, low < refs.count else { return nil }
    let a = refs[low - 1], b = refs[low]
    guard b.date > date, b.date.timeIntervalSince(a.date) <= 300,
      low < 2 || refs[low - 2].date != a.date,
      low + 1 == refs.count || refs[low + 1].date != b.date else { return nil }
    let dy = (a.lat - b.lat) * 111_320
    let dx = (a.lon - b.lon) * 111_320 * cos((a.lat + b.lat) * .pi / 360)
    guard hypot(dx, dy) <= 500 else { return nil }
    // Round to an approximate area, not the exact location of either photo.
    let lat = ((a.lat + b.lat) * 50).rounded() / 100
    let lon = ((a.lon + b.lon) * 50).rounded() / 100
    guard lat != 0 || lon != 0 else { return nil }
    return String(format: "%.2f,%.2f", locale: Locale(identifier: "en_US_POSIX"), lat, lon)
  }
}
