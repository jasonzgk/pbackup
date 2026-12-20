import Foundation

/// Volatile transport progress never changes durable receiver acknowledgements.
struct TransferProgress: Equatable {
  var sent: Int64
  var expected: Int64
  var baseline: UInt64
  var phase: String
  var waitingForNetwork: Bool = false

  /// Only show a bar while media bytes are actively being sent.
  func activeFraction(confirmed: UInt64, total: UInt64) -> Double? {
    guard ["bundle", "upload"].contains(phase), !waitingForNetwork,
      sent > 0, expected > 0, sent < expected, total > 0 else { return nil }
    let bytes = displayedBytes(confirmed: confirmed, total: total)
    guard bytes > 0, bytes < total else { return nil }
    return Double(bytes) / Double(total)
  }

  func displayedBytes(confirmed: UInt64, total: UInt64) -> UInt64 {
    let sent = UInt64(max(0, sent))
    let estimate: UInt64
    if phase == "bundle", expected > 0 {
      // Multipart framing is included in URLSession's byte count.
      estimate = UInt64(Double(total) * min(1, Double(sent) / Double(expected)))
    } else if phase == "upload" {
      estimate = baseline + min(sent, total > baseline ? total - baseline : 0)
    } else { estimate = confirmed }
    return min(total, max(confirmed, estimate))
  }
}

enum TransferSpeedFormatter {
  static func speed(_ bytesPerSecond: Double) -> String {
    guard bytesPerSecond.isFinite, bytesPerSecond >= 1024 else { return "" }
    if bytesPerSecond >= 1_000_000 {
      let mbps = bytesPerSecond / 1_000_000
      return String(format: "%.1f MB/s", mbps)
    }
    let kbps = bytesPerSecond / 1_000
    return String(format: "%.0f KB/s", kbps)
  }

  static func eta(_ seconds: TimeInterval) -> String {
    guard seconds.isFinite, seconds >= 0, seconds < 86_400 * 7 else { return "" }
    let total = max(1, Int(seconds.rounded()))
    if total < 60 {
      return "\(total)s"
    }
    let minutes = total / 60
    let remSeconds = total % 60
    if minutes < 60 {
      return remSeconds == 0 ? "\(minutes)m" : "\(minutes)m \(remSeconds)s"
    }
    let hours = minutes / 60
    let remMinutes = minutes % 60
    return remMinutes == 0 ? "\(hours)h" : "\(hours)h \(remMinutes)m"
  }
}

struct TaskProgressTracker {
  struct Entry {
    var jobID: Int64
    var generation: Int64
    var progress: TransferProgress
  }
  private struct Sample {
    let at: Date
    let bytes: Int64
  }
  private(set) var entries: [Int: Entry] = [:]
  private var samples: [Sample] = []
  private var smoothedBytesPerSecond: Double?
  private var lastSampleAt: Date?
  private let windowSeconds: TimeInterval = 5.0
  private let staleSeconds: TimeInterval = 4.0

  mutating func update(taskID: Int, attempt: NativeAttempt, sent: Int64, expected: Int64,
    phase: String, baseline: UInt64, now: Date = Date()) {
    let previous = entries[taskID]
    let same = previous?.generation == attempt.generation && previous?.jobID == attempt.jobID
    let prevSent = same ? (previous?.progress.sent ?? 0) : 0
    let clampedSent = max(prevSent, sent)
    if ["bundle", "upload"].contains(phase) {
      let delta = clampedSent - prevSent
      if delta > 0 {
        record(deltaBytes: delta, now: now)
      }
    }
    entries[taskID] = Entry(jobID: attempt.jobID, generation: attempt.generation,
      progress: TransferProgress(sent: clampedSent,
        expected: expected, baseline: same ? previous?.progress.baseline ?? baseline : baseline,
        phase: phase, waitingForNetwork: same && sent <= (previous?.progress.sent ?? 0)
          ? previous?.progress.waitingForNetwork ?? false : false))
  }

  private mutating func record(deltaBytes: Int64, now: Date) {
    samples.append(Sample(at: now, bytes: deltaBytes))
    lastSampleAt = now
    let cutoff = now.addingTimeInterval(-windowSeconds)
    samples.removeAll { $0.at < cutoff }
    guard let first = samples.first else { return }
    let span = max(0.35, now.timeIntervalSince(first.at))
    let totalBytes = samples.reduce(Int64(0)) { $0 + $1.bytes }
    let instant = Double(totalBytes) / span
    if let current = smoothedBytesPerSecond {
      smoothedBytesPerSecond = 0.25 * instant + 0.75 * current
    } else {
      smoothedBytesPerSecond = instant
    }
  }

  mutating func waiting(taskID: Int) { entries[taskID]?.progress.waitingForNetwork = true }

  mutating func remove(taskID: Int) {
    entries.removeValue(forKey: taskID)
    if entries.isEmpty {
      samples.removeAll()
      smoothedBytesPerSecond = nil
      lastSampleAt = nil
    }
  }

  func bytesPerSecond(now: Date = Date()) -> Double? {
    guard !entries.isEmpty, let last = lastSampleAt,
      now.timeIntervalSince(last) <= staleSeconds,
      let rate = smoothedBytesPerSecond, rate >= 1024 else { return nil }
    return rate
  }

  var jobs: [Int64: TransferProgress] {
    var result: [Int64: TransferProgress] = [:]
    for entry in entries.values { result[entry.jobID] = entry.progress }
    return result
  }
}
