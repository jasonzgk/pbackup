import AppKit
import AVFoundation
import CoreServices
import ImageIO
import SwiftUI
import UserNotifications

struct FolderRuleError: LocalizedError {
  let detail: String
  var errorDescription: String? { detail }
}

struct FolderOverlapError: LocalizedError {
  var errorDescription: String? { NSLocalizedString("folders_already_included", comment: "") }
}

struct FolderIssue: Codable {
  let reason: String
  let detail: String?
}
struct FolderPendingControl: Codable, Equatable {
  var id: String = UUID().uuidString
  var action: String
  var relative: String? = nil
  var revision: String? = nil
}
struct FolderSource: Codable, Identifiable {
  let id: String
  var name: String
  var bookmark: Data
  var automatic: Bool
  var enabled: Bool
  var receiver: String?
  var lastCheck: Date?
  var issues: [String: String] = [:]
  var baselinePending: Bool = false
  // Optional additions preserve decoding of sources saved by earlier versions.
  var issueDetails: [String: FolderIssue]?
  var retryPaths: [String]?
  var includePatterns: [String]?
  var excludePatterns: [String]?
  var lastKnownPath: String?
  var manualCutoffMS: UInt64? = nil
  var baselineCutoffMS: UInt64? = nil
  var pendingControl: FolderPendingControl? = nil
  var automaticPaused: Bool? = nil
  var tripClock: TripClock?
  var tripLocations: [String: String]?
  static func tripKey(_ source: String, _ revision: String) -> String {
    source + "|" + revision
  }
  var followsAutoBackup: Bool { automaticPaused != true }
  var automaticActive: Bool { followsAutoBackup && automatic && enabled }
  var manualActive: Bool { enabled && !automatic }
}
struct FolderSummary: Decodable, Equatable {
  let files: UInt64
  var media_kinds: FolderMediaCounts? = nil
  let bytes: UInt64
  let unsupported: UInt64
  let scanning: Bool
}

struct FolderDeliveryRequest: Equatable {
  struct Scope: Equatable {
    let source: String
    let cutoff: UInt64?
  }
  let receiver: String
  let scopes: [Scope]
}

struct FolderDeliveryProgress: Decodable, Equatable {
  let delivered: UInt64
  let total: UInt64
  var uploaded: UInt64? = nil
  var skipped: UInt64? = nil
  var remaining: UInt64? = nil
  var remaining_bytes: UInt64? = nil
  var fraction: Double? {
    guard total > 0 else { return nil }
    return Double(delivered) / Double(total)
  }
}

@MainActor final class FolderSources: ObservableObject {
  static let shared = FolderSources(backup: .shared)
  // Catalog adapters never open the owner's folder configuration or indexes.
  static var catalog: FolderSources?
  static var active: FolderSources { catalog ?? shared }
  @Published var sources: [FolderSource] = []
  @Published private(set) var loadFailed = false
  @Published private(set) var loaded = false
  @Published var selectedSourceID: String?
  var previewSummary: FolderSummary?
  @Published var summaries: [String: FolderSummary] = [:]
  @Published var phases: [String: String] = [:]
  @Published var error: String?
  @Published var actionMessages: [String: String] = [:]
  @Published var starting = Set<String>()
  @Published var recoveringControls = Set<String>()
  @Published var revision = 0
  @Published var indexRevision = 0
  @Published var facts: [String: FolderFacts] = [:]
  @Published var activeCompressionFilename: String? = nil
  @Published var activeCompressionPercent: Int? = nil
  @Published var compressionFailures: [CompressionFailureEntry] = []
  @Published var pendingDropCount: Int = 0
  private var compressionMonitorLoop: Task<Void, Never>?
  @Published private(set) var drainingPendingDrops = false
  private static let notifiedFailuresKey = "pbackup.notifiedCompressionFailures.v1"
  private var notifiedCompressionFailures: Set<String> = Set(
    UserDefaults.standard.stringArray(forKey: "pbackup.notifiedCompressionFailures.v1") ?? []
  )
  var previewImage: ((String) -> NSImage?)? = nil
  var previewRows: [FolderPhoto]? = nil
  lazy var browser = FolderBrowser()
  var previewSettings = false
  var initialSheet: String? = nil
  var initialFilter: LibraryBackupView = .all
  var initialSettingsFolder: String? = nil
  var isPreview: Bool { previewRows != nil }
  var hubStatus: BackupHubStatus {
    let status = backup.hubStatus
    switch status {
    case .backingUp, .caughtUp, .empty:
      guard let receiver = backup.pairing?.receiverID else { return status }
      if activeCompressionFilename != nil || pendingDropCount > 0 || drainingPendingDrops {
        return .backingUpWithoutTotal
      }
      let preparing = sources.contains { source in
        hasActiveFolderWork(source, receiver: receiver)
      }
      return preparing ? .backingUpWithoutTotal : status
    default: return status
    }
  }
  var compressionActivityLine: String? {
    guard let name = activeCompressionFilename, !name.isEmpty else { return nil }
    if let pct = activeCompressionPercent {
      return "Compressing \(name) (\(pct)%)…"
    }
    return "Compressing \(name)…"
  }
  var betweenBatchesActivityLine: String {
    if pendingDropCount > 0 || drainingPendingDrops {
      return "Preparing next batch…"
    }
    let receiver = backup.pairing?.receiverID
    let activeSources = sources.filter { source in
      source.receiver == receiver && source.pendingControl == nil
    }
    if activeSources.contains(where: { phases[$0.id] == "folder_cache_wait" }) {
      return "Waiting for staging space…"
    }
    if activeSources.contains(where: { phases[$0.id] == "folder_scanning" || scan == $0.id }) {
      return "Scanning folders…"
    }
    return "Preparing next batch…"
  }
  var hubDeliveryRequest: FolderDeliveryRequest? {
    guard let receiver = backup.pairing?.receiverID else { return nil }
    let scopes = sources.compactMap { source -> FolderDeliveryRequest.Scope? in
      guard source.receiver == receiver, source.pendingControl == nil, !source.baselinePending,
        source.lastCheck != nil, phases[source.id] != "folder_offline" else { return nil }
      let finishingManual = phases[source.id] == "folder_up_to_date" && !source.automatic && source.manualCutoffMS != nil
      guard source.manualActive || finishingManual || (source.automaticActive && backup.autoBackup) else { return nil }
      return .init(source: source.id, cutoff: source.automatic ? nil : source.manualCutoffMS)
    }
    return scopes.isEmpty ? nil : .init(receiver: receiver, scopes: scopes)
  }
  func hubDeliveryProgress(_ request: FolderDeliveryRequest) async throws -> FolderDeliveryProgress? {
    let scopes: [[String: Any]] = request.scopes.map {
      var scope: [String: Any] = ["source": $0.source]
      if let cutoff = $0.cutoff { scope["max_created_ms"] = cutoff }
      return scope
    }
    let data = try await call(["action": "delivery_progress", "receiver": request.receiver, "scopes": scopes])
    return try JSONDecoder().decode(FolderDeliveryProgress?.self, from: data)
  }
  private var observedGlobalAutoBackup: Bool?
  private var watches: [String: FolderWatch] = [:]
  private var access: [String: URL] = [:]
  private var dirty = Set<String>()
  private var scan: String?
  private var fullChecks = Set<String>()
  private var changedFolders: [String: Set<String>] = [:]
  private var loop: Task<Void, Never>?
  private var lastTurn = 0
  private var retryTurn: [String: Int] = [:]
  private var controlRevision: [String: Int] = [:]
  private var savingRules = Set<String>()
  private var debounce: [String: Date] = [:]
  private var lastActivationRefresh = Date.distantPast
  private var precheckLoop: Task<Void, Never>?
  /// Bumped whenever the background ledger pre-check marks files skipped.
  @Published private(set) var precheckRevision = 0
  private let backup: BackupModel
  private var file: URL { backup.root.appendingPathComponent("folder-sources.json") }
  private let writeConfiguration: (Data, URL) throws -> Void
  init(backup: BackupModel, writeConfiguration: @escaping (Data, URL) throws -> Void = { data, url in
    try data.write(to: url, options: .atomic)
  }) { self.backup = backup; self.writeConfiguration = writeConfiguration }
  private func persist(_ values: [FolderSource]) throws {
    try writeConfiguration(JSONEncoder().encode(values), file)
  }
  private func call(_ command: [String: Any]) async throws -> Data {
    try await Bridge.call(["op": "folder", "command": command])
  }
  func open() async {
    guard loop == nil, !isPreview else { return }
    while !backup.ready { try? await Task.sleep(nanoseconds: 500_000_000); if Task.isCancelled { return } }
    do {
      loadFailed = false; error = nil
      if FileManager.default.fileExists(atPath: file.path) {
        sources = try JSONDecoder().decode([FolderSource].self, from: Data(contentsOf: file))
      }
      // Older versions could leave automatic on while the source was paused.
      // Preserve that pause as an off switch in the unified controls.
      let migrated = sources.contains { $0.automatic && !$0.enabled }
      for i in sources.indices where !sources[i].enabled { sources[i].automatic = false }
      // Older manual runs had no saved boundary. Freeze them at upgrade time.
      let cutoff = UInt64(Date().timeIntervalSince1970 * 1000)
      var boundedLegacy = false
      for i in sources.indices where sources[i].manualActive && sources[i].manualCutoffMS == nil {
        sources[i].manualCutoffMS = cutoff; boundedLegacy = true
      }
      for i in sources.indices where sources[i].baselinePending && sources[i].baselineCutoffMS == nil {
        sources[i].baselineCutoffMS = cutoff; boundedLegacy = true
      }
      if migrated || boundedLegacy { save() }
      for source in sources where source.pendingControl != nil { _ = await recoverPendingControl(source.id) }
      for source in sources where source.pendingControl == nil {
        if source.includePatterns != nil || source.excludePatterns != nil {
          _ = try await call(["action": "rules", "source": source.id, "include": source.includePatterns ?? [], "exclude": source.excludePatterns ?? []])
        }
        check(source.id)
      }
      loaded = true
      startLedgerPrecheck()
      startCompressionAndDropMonitor()
      observedGlobalAutoBackup = backup.autoBackup
      loop = Task { [weak self] in
        while !Task.isCancelled {
          let active = await self?.tick() ?? false
          try? await Task.sleep(nanoseconds: active ? 150_000_000 : 1_000_000_000)
        }
      }
    } catch { loaded = true; loadFailed = true; self.error = error.localizedDescription }
  }
  /// Background look-ahead against the local SHA-256 ledgers (Pixel ledger and
  /// legacy history). It only marks files that are already backed up as skipped
  /// (job 0), the same way prepare does, so it never starts an upload itself.
  /// It runs only while a folder is actively backing up, at background priority,
  /// and reads external/removable volumes gently so it never starves the upload.
  private func startLedgerPrecheck() {
    guard precheckLoop == nil, !isPreview else { return }
    precheckLoop = Task(priority: .background) { [weak self] in
      while !Task.isCancelled {
        let worked = await self?.ledgerPrecheckPass() ?? false
        try? await Task.sleep(nanoseconds: worked ? 1_500_000_000 : 5_000_000_000)
      }
    }
  }
  private struct LedgerPrecheckResult: Decodable { let checked: Int; let skipped: Int }
  private func ledgerPrecheckPass() async -> Bool {
    guard loaded, !loadFailed, backup.ready, !backup.executionBlocked,
      let receiver = backup.pairing?.receiverID else { return false }
    let active = sources.filter { source in
      source.pendingControl == nil && source.tripClock == nil && (source.tripLocations ?? [:]).isEmpty
        && (source.receiver == nil || source.receiver == receiver)
        && (source.manualActive || source.automaticActive && backup.autoBackup)
    }
    guard !active.isEmpty else { return false }
    var anyChecked = false
    for source in active {
      guard let root = try? url(source) else { continue }
      let values = try? root.resourceValues(forKeys: [.volumeIsInternalKey, .volumeIsRemovableKey, .volumeIsLocalKey])
      let external = values?.volumeIsInternal == false || values?.volumeIsRemovable == true || values?.volumeIsLocal == false
      var command: [String: Any] = ["action": "precheck_ledger", "source": source.id, "receiver": receiver, "root": root.path]
      if !source.automatic, let cutoff = source.manualCutoffMS { command["max_created_ms"] = cutoff }
      if external {
        // External media (SD card, DJI Pocket, USB disk): hash one small file at a
        // time, and pause while a large file is being read from the same volume.
        let largeReadActive = backup.jobs.contains { $0.state == "running" && $0.totalBytes > 64 * 1024 * 1024 }
        if largeReadActive { continue }
        let receiverBlocked = backup.receiverReadings?.transfer_block != nil
          || backup.jobs.contains { $0.state == "waiting" && $0.errorCode == "busy" }
        let uploadReading = backup.jobs.contains { $0.state == "running" }
        if receiverBlocked && !uploadReading {
          // Pixel is cooling down / paused / busy, so nothing is reading the
          // drive: check every remaining file, including large videos.
          command["limit"] = 4
        } else {
          command["limit"] = 1
          command["max_file_bytes"] = 64 * 1024 * 1024
        }
      } else {
        command["limit"] = 6
      }
      guard let data = try? await call(command),
        let result = try? JSONDecoder().decode(LedgerPrecheckResult.self, from: data) else { continue }
      if result.checked > 0 { anyChecked = true }
      if result.skipped > 0 { precheckRevision += 1; revision += 1 }
      if external { try? await Task.sleep(nanoseconds: 1_000_000_000) }
    }
    return anyChecked
  }
  private func save() {
    do { try persist(sources) }
    catch { self.error = error.localizedDescription }
  }
  // Reject known persistence faults before mutating the native index. This
  // does not claim a cross-store transaction: native SQLite and this derived
  // source configuration remain separate durable stores.
  private func preflightPersistence() throws {
    guard !loadFailed else { throw Bridge.Failure(code: "storage") }
    try persist(sources)
  }
  func add(_ url: URL, automatic: Bool, existing: Bool, include: [String] = [], exclude: [String] = []) async throws {
    guard !loadFailed else { throw Bridge.Failure(code: "storage") }
    let cutoff = UInt64(Date().timeIntervalSince1970 * 1000)
    let path = url.resolvingSymlinksInPath().standardizedFileURL.path
    let managed = backup.root.resolvingSymlinksInPath().path
    guard !path.hasPrefix(managed + "/"), !managed.hasPrefix(path + "/"), path != managed else {
      throw Bridge.Failure(code: "invalid")
    }
    for source in sources {
      var stale = false
      if let other = try? URL(resolvingBookmarkData: source.bookmark, options: [.withSecurityScope, .withoutUI, .withoutMounting], relativeTo: nil, bookmarkDataIsStale: &stale) {
        let otherPath = other.resolvingSymlinksInPath().standardizedFileURL.path
        guard path != otherPath, !path.hasPrefix(otherPath + "/"), !otherPath.hasPrefix(path + "/") else {
          throw FolderOverlapError()
        }
      }
    }
    try await validateRules(include: include, exclude: exclude)
    let bookmark = try url.resolvingSymlinksInPath().bookmarkData(options: [.withSecurityScope, .securityScopeAllowOnlyReadAccess], includingResourceValuesForKeys: nil, relativeTo: nil)
    let source = FolderSource(id: UUID().uuidString, name: url.lastPathComponent, bookmark: bookmark,
      automatic: automatic, enabled: existing || automatic, receiver: backup.pairing?.receiverID, lastCheck: nil, baselinePending: !existing, includePatterns: include, excludePatterns: exclude, lastKnownPath: url.path,
      manualCutoffMS: !automatic && existing ? cutoff : nil,
      baselineCutoffMS: !existing ? cutoff : nil)
    try preflightPersistence()
    _ = try await call(["action": "rules", "source": source.id, "include": include, "exclude": exclude])
    let next = sources + [source]
    do { try persist(next) }
    catch {
      _ = try? await call(["action": "forget", "source": source.id])
      self.error = error.localizedDescription
      throw error
    }
    sources = next; check(source.id)
  }
  func check(_ id: String, userInitiated: Bool = false) {
    guard let source = sources.first(where: { $0.id == id }) else { return }
    dirty.insert(id); fullChecks.insert(id); debounce[id] = .distantPast
    if userInitiated { error = nil }
    guard (try? url(source)) != nil else { markOffline(id); return }
    if userInitiated { actionMessages[id] = "folder_check_requested" }
  }
  /// Refresh button / Cmd+R: rescan one folder, or every folder when none is
  /// in view. Scanning only updates the index and the grid; it never starts,
  /// enables, or changes the backup mode of a folder.
  func refresh(source id: String?) {
    guard loaded, !loadFailed, !isPreview else { return }
    let ids = id.map { [$0] } ?? sources.filter { $0.pendingControl?.action != "remove" }.map(\.id)
    for id in ids { check(id, userInitiated: true) }
  }

  /// Returning to the app: pick up files added while it was in the background.
  /// Throttled so quick app switches do not rescan repeatedly. No timer polls.
  func refreshOnActivation() {
    guard loaded, !loadFailed, !isPreview, Date().timeIntervalSince(lastActivationRefresh) >= 10 else { return }
    lastActivationRefresh = Date()
    for source in sources where source.pendingControl == nil && !dirty.contains(source.id) {
      dirty.insert(source.id); fullChecks.insert(source.id); debounce[source.id] = .distantPast
    }
  }

  func sourceURL(_ source: FolderSource) -> URL? {
    var stale = false
    return try? URL(resolvingBookmarkData: source.bookmark,
      options: [.withSecurityScope, .withoutUI, .withoutMounting], relativeTo: nil,
      bookmarkDataIsStale: &stale)
  }
  func displayName(_ source: FolderSource) -> String {
    guard let url = sourceURL(source) else { return source.name }
    return url.lastPathComponent
  }
  /// Exact full filesystem path, for hover tooltips (e.g. /Volumes/EOS_DIGITAL/DCIM).
  func fullPath(_ source: FolderSource) -> String {
    sourceURL(source)?.path ?? source.lastKnownPath ?? source.name
  }
  func displayPath(_ source: FolderSource) -> String {
    let path = sourceURL(source)?.path ?? source.lastKnownPath ?? source.name
    return (path as NSString).abbreviatingWithTildeInPath
  }
  func wake() {
    watches.removeAll()
    for (id, url) in access { url.stopAccessingSecurityScopedResource(); dirty.insert(id) }
    access.removeAll()
    for source in sources { check(source.id) }
  }
  func setTripClock(_ id: String, _ clock: TripClock?) -> Bool {
    guard !loadFailed, let i = sources.firstIndex(where: { $0.id == id }),
      sources[i].pendingControl == nil else { return false }
    var next = sources
    next[i].tripClock = clock
    if clock?.fillLocation == true { next[i].tripLocations = nil }
    do {
      try persist(next)
      sources = next
      return true
    } catch { self.error = error.localizedDescription; return false }
  }
  @discardableResult func setFolderAutoBackup(_ id: String, _ follows: Bool) -> Bool {
    setAutomatic(id, follows && backup.autoBackup, follows: follows)
  }
  @discardableResult func setAutomatic(_ id: String, _ value: Bool, follows: Bool? = nil) -> Bool {
    guard let index = sources.firstIndex(where: { $0.id == id }), !loadFailed, sources[index].pendingControl == nil else { return false }
    error = nil
    var next = sources
    if let follows { next[index].automaticPaused = !follows }
    // Changing participation while global discovery is off must not cancel a manual run.
    if follows == nil || !next[index].manualActive || value {
      next[index].automatic = value; next[index].enabled = value
    }
    if !value { next[index].retryPaths = nil }
    do {
      try persist(next)
      sources = next; controlRevision[id, default: 0] += 1
      if value { check(id) } else { phases[id] = "folder_manual_idle" }
      actionMessages[id] = value ? "folder_automatic_on" : "folder_automatic_off"
      return true
    } catch { self.error = error.localizedDescription; actionMessages[id] = "folder_action_failed"; return false }
  }
  @discardableResult func start(_ id: String) async -> Bool {
    guard !starting.contains(id), !loadFailed,
      let i = sources.firstIndex(where: { $0.id == id }), sources[i].pendingControl == nil else { return false }
    guard backup.ready, let target = backup.pairing else { actionMessages[id] = "folder_pair_first"; return false }
    error = nil
    let cutoff = UInt64(Date().timeIntervalSince1970 * 1000)
    var next = sources
    if !next[i].automaticActive { next[i].automatic = false }
    next[i].enabled = true; next[i].receiver = target.receiverID
    if !next[i].automatic { next[i].manualCutoffMS = cutoff }
    next[i].retryPaths = next[i].issues.keys.sorted(); next[i].baselinePending = false
    next[i].pendingControl = FolderPendingControl(action: "start")
    do { try persist(next); sources = next; controlRevision[id, default: 0] += 1 }
    catch { self.error = error.localizedDescription; actionMessages[id] = "folder_action_failed"; return false }
    return await recoverPendingControl(id)
  }
  @discardableResult func pause(_ id: String) -> Bool {
    guard let i = sources.firstIndex(where: { $0.id == id }), !loadFailed, sources[i].pendingControl == nil else { return false }
    error = nil
    var next = sources
    next[i].enabled = false; next[i].automatic = false; next[i].retryPaths = nil
    do {
      try persist(next)
      sources = next; controlRevision[id, default: 0] += 1
      phases[id] = "folder_paused"; actionMessages[id] = "folder_pause_explanation"
      return true
    } catch { self.error = error.localizedDescription; actionMessages[id] = "folder_action_failed"; return false }
  }
  @discardableResult func retry(_ id: String, relative: String) async -> Bool {
    guard !loadFailed, let i = sources.firstIndex(where: { $0.id == id }),
      sources[i].pendingControl == nil, sources[i].issues[relative] != nil,
      !(sources[i].retryPaths ?? []).contains(relative) else { return false }
    guard backup.ready, let receiver = backup.pairing?.receiverID else { actionMessages[id] = "folder_pair_first"; return false }
    guard sources[i].receiver == nil || sources[i].receiver == receiver else { actionMessages[id] = "folder_receiver_changed"; return false }
    error = nil
    var next = sources
    next[i].receiver = receiver
    next[i].retryPaths = Array(Set((next[i].retryPaths ?? []) + [relative])).sorted()
    next[i].pendingControl = FolderPendingControl(action: "retry", relative: relative)
    do { try persist(next); sources = next; controlRevision[id, default: 0] += 1 }
    catch { self.error = error.localizedDescription; actionMessages[id] = "folder_action_failed"; return false }
    return await recoverPendingControl(id)
  }

  private func validateRules(include: [String], exclude: [String]) async throws {
    let data = try await call(["action": "validate_rules", "include": include, "exclude": exclude])
    let result = try JSONSerialization.jsonObject(with: data) as? [String: Any]
    if let detail = result?["error"] as? String { throw FolderRuleError(detail: detail) }
  }
  func saveRules(_ id: String, include: [String], exclude: [String]) async throws {
    guard !loadFailed, let i = sources.firstIndex(where: { $0.id == id }),
      sources[i].pendingControl == nil, !savingRules.contains(id) else { throw Bridge.Failure(code: "conflict") }
    savingRules.insert(id)
    defer { savingRules.remove(id) }
    try await validateRules(include: include, exclude: exclude)
    guard let current = sources.firstIndex(where: { $0.id == id }), sources[current].pendingControl == nil else { throw Bridge.Failure(code: "conflict") }
    var next = sources
    next[current].includePatterns = include; next[current].excludePatterns = exclude; next[current].retryPaths = nil
    next[current].pendingControl = FolderPendingControl(action: "rules")
    try persist(next); sources = next; controlRevision[id, default: 0] += 1
    guard await recoverPendingControl(id) else {
      throw FolderRuleError(detail: error ?? NSLocalizedString("mac_folder_operation_recovery", comment: ""))
    }
  }
  @discardableResult func dismissIssue(_ id: String, relative: String) async -> Bool {
    guard !loadFailed, let i = sources.firstIndex(where: { $0.id == id }), sources[i].pendingControl == nil else { return false }
    guard let version = sources[i].issues[relative] else { return true }
    error = nil
    var next = sources
    next[i].pendingControl = FolderPendingControl(action: "dismiss", relative: relative, revision: version)
    do { try persist(next); sources = next; controlRevision[id, default: 0] += 1 }
    catch { self.error = error.localizedDescription; return false }
    return await recoverPendingControl(id)
  }

  /// A durable intent blocks sending until native idempotent work and the final
  /// JSON acknowledgement both succeed. Replaying never expands a start cutoff
  /// or changes the target frozen in the saved plan.
  @discardableResult func recoverPendingControl(_ id: String) async -> Bool {
    guard !loadFailed, !recoveringControls.contains(id),
      let original = sources.first(where: { $0.id == id }), let pending = original.pendingControl else { return false }
    recoveringControls.insert(id); starting.insert(id)
    defer { recoveringControls.remove(id); starting.remove(id) }
    error = nil
    var applied = false
    do {
      if scan == id { _ = try await call(["action": "cancel"]); scan = nil; dirty.insert(id); fullChecks.insert(id) }
      switch pending.action {
      case "start":
        _ = try await call(["action": "include_existing", "source": id])
        _ = try await call(["action": "retry_ignored", "source": id])
      case "retry":
        guard let relative = pending.relative else { throw Bridge.Failure(code: "invalid") }
        _ = try await call(["action": "retry_ignored", "source": id, "relative": relative])
      case "rules":
        _ = try await call(["action": "rules", "source": id,
          "include": original.includePatterns ?? [], "exclude": original.excludePatterns ?? []])
      case "dismiss":
        guard let relative = pending.relative, let version = pending.revision else { throw Bridge.Failure(code: "invalid") }
        _ = try await call(["action": "dismiss", "source": id, "relative": relative, "revision": version])
      case "remove": _ = try await call(["action": "forget", "source": id])
      default: throw Bridge.Failure(code: "invalid")
      }
      applied = true
      guard let i = sources.firstIndex(where: { $0.id == id }), sources[i].pendingControl?.id == pending.id else { throw Bridge.Failure(code: "conflict") }
      var next = sources
      if pending.action == "dismiss", let relative = pending.relative {
        // The native version tombstone is already durable. This issue list is
        // only a UI cache; even if its JSON save fails we must show the truth.
        if next[i].issues[relative] == pending.revision {
          next[i].issues.removeValue(forKey: relative); next[i].issueDetails?.removeValue(forKey: relative)
          next[i].retryPaths?.removeAll { $0 == relative }
        }
        sources = next
      }
      if pending.action == "remove" { next.remove(at: i) }
      else { next[i].pendingControl = nil }
      try persist(next); sources = next
      if pending.action == "remove" {
        if selectedSourceID == id { selectedSourceID = nil }
        dirty.remove(id); fullChecks.remove(id); watches[id] = nil
        facts[id] = nil
        summaries[id] = nil; phases[id] = nil; retryTurn[id] = nil; controlRevision[id] = nil
        access.removeValue(forKey: id)?.stopAccessingSecurityScopedResource()
        actionMessages[id] = nil
      } else {
        check(id); indexRevision += 1
        if ["start", "retry"].contains(pending.action) {
          if original.receiver != backup.pairing?.receiverID {
            actionMessages[id] = "folder_receiver_changed"; phases[id] = "folder_receiver_changed"
          } else {
            actionMessages[id] = backup.executionBlocked ? "folder_global_wait" : pending.action == "start" ? "folder_backup_requested" : "folder_retry_requested"
          }
        } else { actionMessages[id] = nil }
      }
      revision += 1
      return true
    } catch {
      let key = applied && pending.action == "dismiss" ? "mac_folder_ignore_applied_recovery" : "mac_folder_operation_recovery"
      self.error = NSLocalizedString(key, comment: "") + " " + error.localizedDescription
      actionMessages[id] = key
      return false
    }
  }

  func reveal(_ source: FolderSource, relative: String? = nil) {
    guard !isPreview else { return }
    guard let root = try? url(source) else { error = NSLocalizedString("folder_offline", comment: ""); return }
    var target = root
    if let relative {
      guard !relative.hasPrefix("/"), relative.split(separator: "/").allSatisfy({ $0 != ".." && $0 != "." }) else { return }
      target = root.appendingPathComponent(relative).standardizedFileURL
      guard target.path.hasPrefix(root.path + "/"), target.resolvingSymlinksInPath().path == target.path else {
        error = NSLocalizedString("folder_issue_missing", comment: ""); return
      }
      guard FileManager.default.fileExists(atPath: target.path), FileManager.default.isReadableFile(atPath: target.path) else {
        error = NSLocalizedString("folder_issue_missing", comment: ""); return
      }
    }
    error = nil
    NSWorkspace.shared.activateFileViewerSelecting([target])
  }
  private func clearIssue(_ id: String, _ relative: String) {
    guard let i = sources.firstIndex(where: { $0.id == id }) else { return }
    sources[i].issues.removeValue(forKey: relative)
    sources[i].issueDetails?.removeValue(forKey: relative)
    sources[i].retryPaths?.removeAll { $0 == relative }
    if sources[i].retryPaths?.isEmpty != false,
      ["folder_retry_requested", "folder_global_wait"].contains(actionMessages[id] ?? "") { actionMessages[id] = nil }
  }
  @discardableResult func remove(_ id: String) async -> Bool {
    guard !loadFailed else { return false }
    guard let i = sources.firstIndex(where: { $0.id == id }) else { return true }
    if sources[i].pendingControl?.action == "remove" { return await recoverPendingControl(id) }
    guard sources[i].pendingControl == nil else { return false }
    error = nil
    var next = sources
    next[i].pendingControl = FolderPendingControl(action: "remove")
    do { try persist(next); sources = next; controlRevision[id, default: 0] += 1 }
    catch { self.error = error.localizedDescription; return false }
    return await recoverPendingControl(id)
  }

  private func available(_ url: URL) -> Bool {
    var directory: ObjCBool = false
    return FileManager.default.fileExists(atPath: url.path, isDirectory: &directory)
      && directory.boolValue && FileManager.default.isReadableFile(atPath: url.path)
  }
  private func url(_ source: FolderSource) throws -> URL {
    if let value = access[source.id], available(value) { return value }
    var stale = false
    let value: URL
    do {
      value = try URL(resolvingBookmarkData: source.bookmark, options: [.withSecurityScope, .withoutUI, .withoutMounting], relativeTo: nil, bookmarkDataIsStale: &stale)
    } catch { throw Bridge.Failure(code: "source_unavailable") }
    _ = value.startAccessingSecurityScopedResource()
    guard available(value) else {
      value.stopAccessingSecurityScopedResource(); throw Bridge.Failure(code: "source_unavailable")
    }
    access[source.id]?.stopAccessingSecurityScopedResource(); access[source.id] = value
    watches[source.id] = FolderWatch(url: value) { [weak self] paths, full in
      Task { @MainActor in
        // Manual-mode folders are watched too, so their list stays current.
        // Marking a folder dirty only schedules an index rescan (see tick()).
        guard let self, let current = self.sources.first(where: { $0.id == source.id }) else { return }
        self.dirty.insert(source.id)
        if full { self.fullChecks.insert(source.id) }
        for path in paths {
          let parent = URL(fileURLWithPath: path).deletingLastPathComponent().path
          if parent == value.path { self.fullChecks.insert(source.id) }
          else if parent.hasPrefix(value.path + "/") { self.changedFolders[source.id, default: []].insert(String(parent.dropFirst(value.path.count + 1))) }
          else { self.fullChecks.insert(source.id) }
        }
        // Manual folders wait a little longer so bulk copies settle first.
        self.debounce[source.id] = Date().addingTimeInterval(current.automatic ? 3 : 5)
      }
    }
    if let i = sources.firstIndex(where: { $0.id == source.id }), stale || sources[i].lastKnownPath != value.path {
      if stale { sources[i].bookmark = try value.bookmarkData(options: [.withSecurityScope, .securityScopeAllowOnlyReadAccess], includingResourceValuesForKeys: nil, relativeTo: nil) }
      sources[i].lastKnownPath = value.path; save()
    }
    return value
  }
  private func setPhase(_ id: String, _ phase: String) {
    if phases[id] != phase { phases[id] = phase }
  }
  private func hasPendingPreparation(_ id: String) -> Bool {
    switch phases[id] {
    case "folder_preparing", "folder_cache_wait", "folder_queue_wait", "folder_settling":
      return true
    default:
      return false
    }
  }
  private func hasActiveFolderWork(_ source: FolderSource, receiver: String) -> Bool {
    guard source.receiver == receiver, source.pendingControl == nil else { return false }
    if hasPendingPreparation(source.id) { return true }
    let activeScope = source.manualActive || (source.automaticActive && backup.autoBackup)
    guard activeScope else { return false }
    if phases[source.id] == "folder_scanning" || scan == source.id {
      return source.manualActive || (facts[source.id]?.not_backed_up ?? 0) > 0
    }
    let terminalOrBlocked: Set<String> = [
      "folder_up_to_date", "folder_attention", "folder_offline",
      "folder_manual_idle", "folder_paused", "backup_paused",
      "waiting_for_wifi", "folder_scan_failed", "folder_action_failed",
      "folder_pair_first", "folder_receiver_changed",
    ]
    if let phase = phases[source.id], terminalOrBlocked.contains(phase) {
      return false
    }
    return (facts[source.id]?.not_backed_up ?? 0) > 0
  }
  private func markOffline(_ id: String) {
    setPhase(id, "folder_offline")
    Task { _ = try? await call(["action": "availability", "source": id, "available": false]); await refreshFacts() }
    // A failed root lookup is not an individual file failure. Keep inventory and receipts.
    dirty.insert(id); fullChecks.insert(id)
    access.removeValue(forKey: id)?.stopAccessingSecurityScopedResource()
    watches[id] = nil
    if actionMessages[id] != nil { actionMessages[id] = nil }
  }
  /// Pipelined folder preparation: one tick prepares up to this many files so
  /// the upload queue is refilled in batches instead of one file per loop.
  private static let prepareBatchSize = 32
  /// Keep up to this many jobs queued/running/waiting on the Mac before pausing
  /// preparation. With a batch of 32, the next batch is prepared once the queue
  /// drops below 64 (while ~32 items are still waiting), so uploads never stall
  /// between batches. This only sizes the Mac-side queue; Pixel concurrency is
  /// unchanged. Staging capacity limits still apply per file.
  private static let queueWatermark = 64
  private var lastTickPrepared = false

  @discardableResult private func tick() async -> Bool {
    var any = false
    var prepared = 0
    while true {
      lastTickPrepared = false
      let worked = await tickOnce()
      any = any || worked
      guard lastTickPrepared else { break }
      prepared += 1
      if prepared >= Self.prepareBatchSize || Task.isCancelled { break }
    }
    return any
  }

  @discardableResult private func tickOnce() async -> Bool {
    guard backup.ready else { return false }
    var didWork = false
    if let id = scan {
      do {
        if sources.first(where: { $0.id == id })?.pendingControl != nil { return false }
        guard let source = sources.first(where: { $0.id == id }), (try? url(source)) != nil else {
          throw Bridge.Failure(code: "source_unavailable")
        }
        for _ in 0..<4 {
          didWork = true
          let summary = try JSONDecoder().decode(FolderSummary.self, from: await call(["action": "step"]))
          if summaries[id] != summary { summaries[id] = summary }
          if !summary.scanning {
            scan = nil; revision += 1; indexRevision += 1
            if actionMessages[id] == "folder_check_requested" || actionMessages[id] == "folder_check_running" {
              actionMessages[id] = "folder_check_finished"
            }
            if let i = sources.firstIndex(where: { $0.id == id }) {
              sources[i].lastCheck = Date()
              if sources[i].baselinePending {
                var command: [String: Any] = ["action": "baseline", "source": id, "receiver": "@baseline"]
                if let cutoff = sources[i].baselineCutoffMS { command["max_created_ms"] = cutoff }
                _ = try await call(command)
                if let current = sources.firstIndex(where: { $0.id == id }) { sources[current].baselinePending = false }
              }
              save()
            }
            break
          }
        }
      } catch {
        _ = try? await call(["action": "cancel"])
        scan = nil; dirty.insert(id); fullChecks.insert(id)
        if let source = sources.first(where: { $0.id == id }), (try? url(source)) == nil {
          markOffline(id)
        } else {
          setPhase(id, "folder_scan_failed"); debounce[id] = Date().addingTimeInterval(60)
          if ["folder_check_requested", "folder_check_running"].contains(actionMessages[id] ?? "") { actionMessages[id] = "folder_scan_failed" }
        }
      }
    }
    guard !sources.isEmpty else { return didWork }
    var chosen: FolderSource?
    for _ in 0..<sources.count {
      lastTurn = (lastTurn + 1) % sources.count
      let candidate = sources[lastTurn]
      guard !savingRules.contains(candidate.id), candidate.pendingControl == nil else { continue }
      let dueScan = dirty.contains(candidate.id) || (candidate.automatic && Date().timeIntervalSince(candidate.lastCheck ?? .distantPast) > (watches[candidate.id]?.active == true ? 3600 : 60))
      let enabled = candidate.manualActive || (candidate.automaticActive && backup.autoBackup)
      let hasRetries = !(candidate.retryPaths ?? []).isEmpty
      if enabled || dueScan || hasRetries {
        chosen = candidate
        break
      }
      if phases[candidate.id] != "folder_manual_idle" && phases[candidate.id] != "folder_offline" {
        chosen = candidate
        break
      }
    }
    guard let source = chosen else { return didWork }
    var currentEntry: FolderEntry?
    var companionEntry: FolderEntry?
    do {
      let root = try url(source)
      _ = try await call(["action": "availability", "source": source.id, "available": true])
      if scan == nil, dirty.contains(source.id) || (source.automatic && Date().timeIntervalSince(source.lastCheck ?? .distantPast) > (watches[source.id]?.active == true ? 3600 : 60)) {
        if Date() >= (debounce[source.id] ?? .distantPast) {
          let scopes = fullChecks.contains(source.id) || (changedFolders[source.id]?.count ?? 0) > 256 ? [] : Array(changedFolders[source.id] ?? [])
          _ = try await call(["action": "begin", "source": source.id, "root": root.path, "directories": scopes])
          fullChecks.remove(source.id); changedFolders[source.id] = nil
          scan = source.id; dirty.remove(source.id); setPhase(source.id, "folder_scanning")
          if actionMessages[source.id] == "folder_check_requested" { actionMessages[source.id] = "folder_check_running" }
        }
      }
      if scan == source.id { return true }
      await readDates(source, root: root)
      let targetReceiver = backup.pairing?.receiverID ?? ""
      let selectedPending = (try? JSONDecoder().decode(Bool.self, from: await call(["action": "selected_pending", "source": source.id, "receiver": targetReceiver]))) ?? false
      let retries = source.retryPaths ?? []
      let retryPath = retries.isEmpty ? nil : retries[(retryTurn[source.id] ?? 0) % retries.count]
      if retryPath != nil { retryTurn[source.id] = (retryTurn[source.id] ?? 0) + 1 }
      let enabled = source.manualActive || source.automaticActive && backup.autoBackup
      guard enabled || retryPath != nil || selectedPending else { setPhase(source.id, "folder_manual_idle"); return didWork }
      guard let receiver = backup.pairing?.receiverID else { setPhase(source.id, "folder_pair_first"); return didWork }
      guard source.receiver == receiver || source.receiver == nil else { setPhase(source.id, "folder_receiver_changed"); return didWork }
      if source.receiver == nil, let i = sources.firstIndex(where: { $0.id == source.id }) { sources[i].receiver = receiver; save() }
      if source.baselinePending {
        guard source.lastCheck != nil else { return didWork }
        var command: [String: Any] = ["action": "baseline", "source": source.id, "receiver": "@baseline"]
        if let cutoff = source.baselineCutoffMS { command["max_created_ms"] = cutoff }
        _ = try await call(command)
        if let i = sources.firstIndex(where: { $0.id == source.id }) { sources[i].baselinePending = false; save() }
        return true
      }
      guard !backup.executionBlocked else { setPhase(source.id, "backup_paused"); return didWork }
      guard backup.summary.queued + backup.summary.running + backup.summary.waiting < Self.queueWatermark else {
        // The queue limit does not invalidate work already observed at the source.
        if !hasPendingPreparation(source.id) { setPhase(source.id, "folder_queue_wait") }
        return didWork
      }
      guard await backup.canPrepareForReceiver() else { setPhase(source.id, "waiting_for_wifi"); return didWork }
      var candidateCommand: [String: Any] = ["action": "candidates", "source": source.id, "receiver": receiver]
      if let retryPath { candidateCommand["relative"] = retryPath }
      let manualCutoff = source.automatic ? nil : source.manualCutoffMS
      let candidateCutoff = retryPath == nil ? manualCutoff : nil
      if let candidateCutoff { candidateCommand["max_created_ms"] = candidateCutoff }
      var entries = try JSONDecoder().decode([FolderEntry].self, from: await call(candidateCommand))
      var selectedPaths = Set<String>()
      if selectedPending {
        let selected = try JSONDecoder().decode([FolderEntry].self, from: await call(["action": "selected_candidates", "source": source.id, "receiver": receiver]))
        selectedPaths = Set(selected.map(\.relative))
        entries = selected + (enabled ? entries.filter { row in !selected.contains { $0.relative == row.relative } } : [])
      }
      if let retryPath, entries.isEmpty {
        if let states = try? await states(source.id, relatives: [retryPath]), states[retryPath] != nil, states[retryPath] != "excluded" {
          clearIssue(source.id, retryPath); save(); return true
        }
        do { _ = try await call(["action": "entry", "source": source.id, "relative": retryPath]) }
        catch let failure as Bridge.Failure where failure.code == "not_found" {
          if let i = sources.firstIndex(where: { $0.id == source.id }) {
            sources[i].retryPaths?.removeAll { $0 == retryPath }
            sources[i].issueDetails = (sources[i].issueDetails ?? [:]).merging([retryPath: FolderIssue(reason: "missing", detail: nil)]) { _, new in new }
            save()
          }
        }
        if enabled {
          candidateCommand.removeValue(forKey: "relative")
          if let manualCutoff { candidateCommand["max_created_ms"] = manualCutoff }
          entries = try JSONDecoder().decode([FolderEntry].self, from: await call(candidateCommand))
        } else { setPhase(source.id, "folder_settling"); return didWork }
      }
      if entries.isEmpty, Date().timeIntervalSince(source.lastCheck ?? .distantPast) < 12 { setPhase(source.id, "folder_settling"); return didWork }
      guard let entry = entries.first(where: { selectedPaths.contains($0.relative) || retries.contains($0.relative) || source.issues[$0.relative] != $0.revision }) else {
        var pendingCommand: [String: Any] = ["action": "pending", "source": source.id, "receiver": receiver]
        if let manualCutoff { pendingCommand["max_created_ms"] = manualCutoff }
        let pendingData = try await call(pendingCommand)
        let pending = (try JSONSerialization.jsonObject(with: pendingData) as? [String: Int])?["count"] ?? 0
        if pending > 0 { setPhase(source.id, "folder_cache_wait"); return didWork }
        setPhase(source.id, source.issues.isEmpty ? "folder_up_to_date" : "folder_attention")
        if entries.isEmpty, !source.automatic, Date().timeIntervalSince(source.lastCheck ?? .distantPast) > 12, let i = sources.firstIndex(where: { $0.id == source.id }) { sources[i].enabled = false; save() }
        return didWork
      }
      currentEntry = entry
      setPhase(source.id, "folder_preparing")
      let entryCutoff = entry.relative == retryPath || selectedPaths.contains(entry.relative) ? nil : manualCutoff
      guard !backup.executionBlocked else { setPhase(source.id, "backup_paused"); return didWork }
      let prepared = try await FolderMedia.prepare(root: root, entry: entry) { relative in
        guard !self.backup.executionBlocked else { return false }
        var eligibility: [String: Any] = ["action": "eligible", "source": source.id, "relative": relative]
        if let entryCutoff { eligibility["max_created_ms"] = entryCutoff }
        guard let data = try? await self.call(eligibility) else { return false }
        return (try? JSONDecoder().decode(Bool.self, from: data)) ?? false
      }
      var primary = entry
      if prepared.primary != entry.relative {
        primary = try JSONDecoder().decode(FolderEntry.self, from: await call(["action": "entry", "source": source.id, "relative": prepared.primary]))
      }
      currentEntry = primary
      var command: [String: Any] = ["action": "prepare", "source": source.id, "name": source.name,
        "root": root.path, "relative": primary.relative, "source_id": primary.source_id,
        "revision": primary.revision, "receiver": receiver, "metadata": prepared.metadata]
      if let paired = prepared.paired {
        let companion = try JSONDecoder().decode(FolderEntry.self, from: await call(["action": "entry", "source": source.id, "relative": paired]))
        companionEntry = companion
        command["paired"] = [companion.relative, companion.revision]
      }
      // Recheck global/source pause and target after asynchronous media inspection.
      guard !backup.executionBlocked, backup.pairing?.receiverID == receiver,
        let latest = sources.first(where: { $0.id == source.id }),
        latest.pendingControl == nil,
        latest.manualActive || latest.automaticActive && backup.autoBackup || selectedPending || (latest.retryPaths ?? []).contains(entry.relative) else { return didWork }
      if prepared.paired == nil, TripClock.types.contains(primary.media_type) {
        var values = latest.tripClock?.adjust(prepared.metadata, relative: primary.relative,
          photo: primary.media_type == "image/jpeg", wall: prepared.wallTime, located: prepared.located) ?? prepared.metadata
        let key = FolderSource.tripKey(primary.source_id, primary.revision)
        if !prepared.located, let point = latest.tripLocations?[key] { values["trip_location"] = point }
        command["metadata"] = values
      }
      if latest.tripClock != nil || !(latest.tripLocations ?? [:]).isEmpty {
        command["trip_override"] = true
      }
      _ = try await call(command); revision += 1; lastTickPrepared = true
      await refreshCompressionStatus()
      clearIssue(source.id, primary.relative)
      if let paired = prepared.paired { clearIssue(source.id, paired) }
      save()
      await backup.refresh(); await BackgroundTransfer.shared.kick()
      return true
    } catch FolderMediaError.changed {
      guard (try? url(source)) != nil else { markOffline(source.id); return didWork }
      dirty.insert(source.id); debounce[source.id] = Date().addingTimeInterval(12)
      setPhase(source.id, "folder_settling")
    } catch let failure as Bridge.Failure {
      if backup.executionBlocked { setPhase(source.id, "backup_paused"); return didWork }
      guard failure.code != "source_unavailable", (try? url(source)) != nil else { markOffline(source.id); return didWork }
      if failure.code == "capacity" {
        for entry in [currentEntry, companionEntry].compactMap({ $0 }) {
          _ = try? await call(["action": "defer", "source": source.id, "relative": entry.relative, "revision": entry.revision])
        }
      }
      if failure.code == "conflict" {
        dirty.insert(source.id); debounce[source.id] = Date().addingTimeInterval(12)
        setPhase(source.id, "folder_settling"); return didWork
      }
      if failure.code == "unsupported" || failure.code == "invalid" { await ignore(source, entry: currentEntry, reason: "invalid_media", detail: failure.localizedDescription) }
      setPhase(source.id, failure.code == "capacity" ? "folder_cache_wait" :
        sources.first(where: { $0.id == source.id })?.issues.isEmpty == false ? "folder_attention" : "folder_action_failed")
    } catch {
      guard (try? url(source)) != nil else { markOffline(source.id); return didWork }
      let failure = error as NSError
      let permission = (failure.domain == NSCocoaErrorDomain && failure.code == NSFileReadNoPermissionError)
        || (failure.domain == NSPOSIXErrorDomain && failure.code == 13)
      await ignore(source, entry: currentEntry, reason: permission ? "permission" : "unreadable_media",
        detail: error is FolderMediaError ? nil : error.localizedDescription)
      setPhase(source.id, sources.first(where: { $0.id == source.id })?.issues.isEmpty == false ? "folder_attention" : "folder_action_failed")
    }
    return didWork
  }
  private func ignore(_ source: FolderSource, entry: FolderEntry?, reason: String, detail: String?) async {
    guard let entry, let i = sources.firstIndex(where: { $0.id == source.id }) else { return }
    sources[i].issues[entry.relative] = entry.revision
    sources[i].issueDetails = (sources[i].issueDetails ?? [:]).merging([entry.relative: FolderIssue(reason: reason, detail: detail)]) { _, new in new }
    sources[i].retryPaths?.removeAll { $0 == entry.relative }
    if ["folder_retry_requested", "folder_global_wait"].contains(actionMessages[source.id] ?? "") {
      actionMessages[source.id] = nil
    }
    save()
    _ = try? await call(["action": "ignore", "source": source.id, "relative": entry.relative, "revision": entry.revision])
  }
  func states(_ id: String, relatives: [String]) async throws -> [String: String] {
    try JSONDecoder().decode([String: String].self, from: await call(["action": "states", "source": id, "receiver": backup.pairing?.receiverID ?? "", "relatives": relatives]))
  }
  var canBackUp: Bool { backup.ready && backup.pairing != nil }
  func children(_ id: String, directory: String, offset: Int, descending: Bool = false) async throws -> FolderChildren {
    try JSONDecoder().decode(FolderChildren.self, from: await call(["action": "children", "source": id,
      "directory": directory, "offset": offset, "descending": descending, "receiver": backup.pairing?.receiverID ?? ""]))
  }
  func previewEntry(_ id: String, job: Int64, sourceID: String) async throws -> FolderEntry? {
    if let previewRows {
      return previewRows.first { $0.folder_id == id && $0.source_id == sourceID }.map {
        FolderEntry(relative: $0.relative, source_id: $0.source_id, revision: $0.revision,
          size: $0.size, media_type: $0.media_type, modified_ms: $0.modified_ms)
      }
    }
    return try JSONDecoder().decode(FolderEntry?.self, from: await call(["action": "preview_entry", "source": id, "job": job, "source_id": sourceID]))
  }
  func refreshFacts(source: String? = nil) async {
    guard !isPreview, backup.ready else { return }
    let receiver = backup.pairing?.receiverID ?? ""
    let ids = source.map { [$0] } ?? sources.map(\.id)
    for id in ids {
      guard !Task.isCancelled, (backup.pairing?.receiverID ?? "") == receiver else { return }
      do {
        let value = try JSONDecoder().decode(FolderFacts.self, from: await call(["action": "facts", "source": id, "receiver": receiver]))
        guard !Task.isCancelled, (backup.pairing?.receiverID ?? "") == receiver else { return }
        if facts[id] != value, sources.contains(where: { $0.id == id }) { facts[id] = value }
      } catch { if !Task.isCancelled { self.error = error.localizedDescription } }
    }
  }
  func fetch(_ id: String?, search: String, filter: LibraryBackupView, type: LibraryFilter) async throws -> FolderFetchResult {
    if let previewRows {
      let matches = previewRows.filter { photo in
        (id == nil || photo.folder_id == id) && (search.isEmpty || photo.relative.localizedCaseInsensitiveContains(search)) &&
        (filter == .all || filter == .notBackedUp && photo.backup == "not_backed_up") &&
        type.matches(kind: photo.media_type.hasPrefix("video/") ? "video" : "photo")
      }.sorted {
        if $0.capture_ms != $1.capture_ms { return $0.capture_ms > $1.capture_ms }
        return ($0.folder_id, $0.relative) < ($1.folder_id, $1.relative)
      }
      return FolderFetchResult(matches)
    }
    var command: [String: Any] = ["action": "browse", "receiver": backup.pairing?.receiverID ?? "",
      "search": search, "kind": type.rawValue,
      "filter": filter == .notBackedUp ? "not_backed_up" : filter.rawValue]
    if let id { command["source"] = id }
    let data = try await call(command)
    try Task.checkCancellation()
    let work = Task.detached(priority: .userInitiated) {
      let response = try JSONDecoder().decode(FolderFetchResponse.self, from: data)
      try Task.checkCancellation()
      return FolderFetchResult(response.rows)
    }
    return try await withTaskCancellationHandler(operation: { try await work.value }, onCancel: { work.cancel() })
  }
  func selectedBackupRepeatSources(_ photos: [FolderPhoto], receiver: String) async throws -> Set<String> {
    guard backup.pairing?.receiverID == receiver else { throw Bridge.Failure(code: "conflict") }
    if isPreview { return Set(photos.filter { $0.backup == "saved" }.map(\.source_id)) }
    var repeats = Set<String>()
    for (id, rows) in Dictionary(grouping: photos, by: \.folder_id) {
      for offset in stride(from: 0, to: rows.count, by: 400) {
        let data = try await call(["action": "selected_repeat_sources", "source": id, "receiver": receiver,
          "selections": rows.dropFirst(offset).prefix(400).map { [$0.relative, $0.revision] }])
        repeats.formUnion(try JSONDecoder().decode([String].self, from: data))
      }
    }
    guard backup.pairing?.receiverID == receiver else { throw Bridge.Failure(code: "conflict") }
    return repeats
  }
  func backUp(_ photos: [FolderPhoto]) async -> Bool {
    guard let receiver = backup.pairing?.receiverID else { error = NSLocalizedString("folder_pair_first", comment: ""); return false }
    return await backUp(photos, receiver: receiver)
  }
  func backUp(_ photos: [FolderPhoto], receiver: String, repeatSources: Set<String> = []) async -> Bool {
    guard backup.pairing?.receiverID == receiver else { error = NSLocalizedString("folder_receiver_changed", comment: ""); return false }
    do {
      if isPreview { return true }
      for (id, rows) in Dictionary(grouping: photos, by: \.folder_id) {
        guard let source = sources.first(where: { $0.id == id }), source.receiver == nil || source.receiver == receiver else { throw Bridge.Failure(code: "conflict") }
        for offset in stride(from: 0, to: rows.count, by: 400) {
          guard backup.pairing?.receiverID == receiver else { throw Bridge.Failure(code: "conflict") }
          _ = try await call(["action": "request_selected", "source": id, "receiver": receiver,
            "selections": rows.dropFirst(offset).prefix(400).map { [$0.relative, $0.revision] },
            "repeat_sources": Array(repeatSources)])
        }
        if let i = sources.firstIndex(where: { $0.id == id }), sources[i].receiver == nil { sources[i].receiver = receiver; save() }
      }
      // Durable membership is already saved. Refresh and transfer execution must
      // not hold the selection action open or delay its registration feedback.
      error = nil; revision += 1
      Task {
        if backup.pairing?.receiverID == receiver { _ = await backup.setPaused(false, discoverAfterResume: false) }
        await refreshFacts(); await backup.refresh(); await BackgroundTransfer.shared.kick()
      }
      return true
    } catch { self.error = error.localizedDescription; return false }
  }
  static let dropFolderID = "@drop"
  static let dropFolderSource = FolderSource(
    id: dropFolderID,
    name: "Dropped Files",
    bookmark: Data(),
    automatic: false,
    enabled: false
  )

  func dropFileURL(for job: BackupJob) -> URL? {
    let fm = FileManager.default
    if let raw = job.asset.metadata?["source_path"], !raw.isEmpty {
      let url = URL(fileURLWithPath: raw).standardizedFileURL
      if fm.isReadableFile(atPath: url.path) { return url }
    }
    if let sourceName = job.asset.metadata?["source_name"], !sourceName.isEmpty,
      let relative = job.asset.metadata?["relative_path"], !relative.isEmpty,
      !relative.hasPrefix("/"), !relative.split(separator: "/").contains("..")
    {
      let home = fm.homeDirectoryForCurrentUser
      let candidates = [
        home.appendingPathComponent(sourceName).appendingPathComponent(relative),
        home.appendingPathComponent("Movies").appendingPathComponent(sourceName).appendingPathComponent(relative),
      ]
      for candidate in candidates {
        let url = candidate.standardizedFileURL
        guard fm.isReadableFile(atPath: url.path) else { continue }
        if job.totalBytes > 0,
          let attrs = try? fm.attributesOfItem(atPath: url.path),
          let size = attrs[.size] as? NSNumber,
          size.uint64Value == job.totalBytes
        {
          return url
        }
      }
    }
    if let staged = job.sources?.values {
      for path in staged where !path.isEmpty {
        let url = URL(fileURLWithPath: path).standardizedFileURL
        if fm.isReadableFile(atPath: url.path) { return url }
      }
    }
    return nil
  }

  static func dropMediaType(for url: URL, fallbackKind: String) -> String {
    switch url.pathExtension.lowercased() {
    case "jpg", "jpeg": return "image/jpeg"
    case "heic", "heif": return "image/heic"
    case "png": return "image/png"
    case "gif": return "image/gif"
    case "webp": return "image/webp"
    case "tif", "tiff": return "image/tiff"
    case "mov": return "video/quicktime"
    case "mp4", "m4v": return "video/mp4"
    default: return fallbackKind == "video" ? "video/mp4" : "image/jpeg"
    }
  }

  struct EnqueueFilesSummary: Decodable {
    let queued_count: Int
    let already_backed_up_count: Int
    let skipped_count: Int
    let deferred_capacity_count: Int
    var compression_failed_count: Int? = nil
    var pending_drop_count: Int? = nil
    let queued_job_ids: [Int64]
  }

  struct CompressionFailureEntry: Decodable, Identifiable, Equatable {
    let path: String
    let filename: String
    let size_bytes: UInt64
    let reason: String
    let detected_at_ms: UInt64
    var source_id: String? = nil
    var folder_source: String? = nil
    var relative_path: String? = nil
    var id: String { path }
    var formattedSize: String {
      ByteCountFormatter.string(fromByteCount: Int64(size_bytes), countStyle: .decimal)
    }
  }

  struct CompressionStatusPayload: Decodable, Equatable {
    let active: Bool
    let filename: String?
    let source_path: String?
    let percent: Int?
    let attempt: Int
    let failures: [CompressionFailureEntry]
    var pending_drop_count: Int? = nil
  }

  private struct RetryCompressionResponse: Decodable {
    let retried: Bool
    let mode: String
    var folder_source: String? = nil
    var relative_path: String? = nil
    var summary: EnqueueFilesSummary? = nil
  }

  func enqueueDroppedFiles(_ urls: [URL]) async throws -> EnqueueFilesSummary {
    guard let receiver = backup.pairing?.receiverID else {
      throw Bridge.Failure(code: "unpaired")
    }
    let fileURLs = urls.filter(\.isFileURL)
    guard !fileURLs.isEmpty else {
      return EnqueueFilesSummary(
        queued_count: 0,
        already_backed_up_count: 0,
        skipped_count: 0,
        deferred_capacity_count: 0,
        compression_failed_count: 0,
        pending_drop_count: pendingDropCount,
        queued_job_ids: []
      )
    }
    let scoped = fileURLs.filter { $0.startAccessingSecurityScopedResource() }
    defer { for url in scoped { url.stopAccessingSecurityScopedResource() } }
    let data = try await call([
      "action": "enqueue_files",
      "receiver": receiver,
      "paths": fileURLs.map(\.path),
    ])
    let summary = try JSONDecoder().decode(EnqueueFilesSummary.self, from: data)
    if let pending = summary.pending_drop_count {
      pendingDropCount = pending
    }
    await refreshCompressionStatus()
    if summary.queued_count > 0 {
      if backup.pairing?.receiverID == receiver {
        _ = await backup.setPaused(false, discoverAfterResume: false)
      }
      await backup.refresh()
      await BackgroundTransfer.shared.kick()
    }
    return summary
  }

  private func startCompressionAndDropMonitor() {
    guard compressionMonitorLoop == nil, !isPreview else { return }
    compressionMonitorLoop = Task(priority: .utility) { [weak self] in
      await self?.refreshCompressionStatus()
      while !Task.isCancelled {
        guard let self else { return }
        await self.refreshCompressionStatus()
        if self.pendingDropCount > 0 {
          await self.drainPendingDrops()
        }
        let intervalNs: UInt64 = self.activeCompressionFilename != nil ? 1_200_000_000 : 3_500_000_000
        try? await Task.sleep(nanoseconds: intervalNs)
      }
    }
  }

  func refreshCompressionStatus() async {
    guard !isPreview, backup.ready else { return }
    guard let data = try? await call(["action": "compression_status"]),
      let payload = try? JSONDecoder().decode(CompressionStatusPayload.self, from: data)
    else { return }
    activeCompressionFilename = payload.active ? payload.filename : nil
    activeCompressionPercent = payload.active ? payload.percent : nil
    pendingDropCount = payload.pending_drop_count ?? 0
    if compressionFailures != payload.failures {
      compressionFailures = payload.failures
    }
    let currentPaths = Set(payload.failures.map(\.path))
    // Drop notification memory for paths that have been resolved or dismissed.
    let pruned = notifiedCompressionFailures.intersection(currentPaths)
    if pruned != notifiedCompressionFailures {
      notifiedCompressionFailures = pruned
      UserDefaults.standard.set(Array(pruned), forKey: Self.notifiedFailuresKey)
    }
    for entry in payload.failures where !notifiedCompressionFailures.contains(entry.path) {
      notifiedCompressionFailures.insert(entry.path)
      UserDefaults.standard.set(Array(notifiedCompressionFailures), forKey: Self.notifiedFailuresKey)
      postCompressionFailureNotification(entry)
    }
  }

  private func postCompressionFailureNotification(_ entry: CompressionFailureEntry) {
    let center = UNUserNotificationCenter.current()
    Task {
      let settings = await center.notificationSettings()
      if settings.authorizationStatus == .notDetermined {
        _ = try? await center.requestAuthorization(options: [.alert, .sound])
      }
      let content = UNMutableNotificationContent()
      content.title = "Video Compression Failed"
      content.body = "\(entry.filename) (\(entry.formattedSize)) could not be compressed below 10 GB. Open Pbackup to copy its path or retry."
      content.sound = .default
      let id = "pbackup.compress.fail." + Data(entry.path.utf8).base64EncodedString().prefix(48)
      let request = UNNotificationRequest(identifier: String(id), content: content, trigger: nil)
      try? await center.add(request)
    }
  }

  func drainPendingDrops() async {
    guard !drainingPendingDrops, !isPreview, backup.ready, !backup.executionBlocked,
      let receiver = backup.pairing?.receiverID else { return }
    drainingPendingDrops = true
    defer { drainingPendingDrops = false }
    guard let data = try? await call(["action": "drain_pending_drops", "receiver": receiver]),
      let summary = try? JSONDecoder().decode(EnqueueFilesSummary.self, from: data)
    else { return }
    pendingDropCount = summary.pending_drop_count ?? 0
    if summary.queued_count > 0 {
      if backup.pairing?.receiverID == receiver {
        _ = await backup.setPaused(false, discoverAfterResume: false)
      }
      await backup.refresh()
      await BackgroundTransfer.shared.kick()
    }
    if (summary.compression_failed_count ?? 0) > 0 {
      await refreshCompressionStatus()
    }
  }

  func dismissCompressionFailure(path: String) async {
    _ = try? await call(["action": "dismiss_compression_failure", "path": path])
    notifiedCompressionFailures.remove(path)
    UserDefaults.standard.set(Array(notifiedCompressionFailures), forKey: Self.notifiedFailuresKey)
    await refreshCompressionStatus()
  }

  func clearCompressionFailures() async {
    _ = try? await call(["action": "clear_compression_failures"])
    notifiedCompressionFailures.removeAll()
    UserDefaults.standard.set([], forKey: Self.notifiedFailuresKey)
    await refreshCompressionStatus()
  }

  func retryCompressionFailure(path: String) async {
    guard let receiver = backup.pairing?.receiverID else { return }
    notifiedCompressionFailures.remove(path)
    UserDefaults.standard.set(Array(notifiedCompressionFailures), forKey: Self.notifiedFailuresKey)
    if let data = try? await call(["action": "retry_compression_failure", "receiver": receiver, "path": path]),
      let res = try? JSONDecoder().decode(RetryCompressionResponse.self, from: data)
    {
      if res.mode == "folder", let folderID = res.folder_source {
        if let relative = res.relative_path { clearIssue(folderID, relative) }
        dirty.insert(folderID)
        debounce[folderID] = nil
      } else if (res.summary?.queued_count ?? 0) > 0 {
        if backup.pairing?.receiverID == receiver {
          _ = await backup.setPaused(false, discoverAfterResume: false)
        }
        await backup.refresh()
        await BackgroundTransfer.shared.kick()
      }
    }
    await refreshCompressionStatus()
  }

  func followAutoBackup(_ enabled: Bool) {
    guard !isPreview, let previous = observedGlobalAutoBackup else { return }
    observedGlobalAutoBackup = enabled
    guard previous != enabled else { return }
    for source in sources where source.followsAutoBackup && source.automatic != enabled { _ = setAutomatic(source.id, enabled) }
  }
  private func readDates(_ source: FolderSource, root: URL) async {
    guard let entries = try? JSONDecoder().decode([FolderEntry].self, from: await call(["action": "undated", "source": source.id])) else { return }
    var browseChanged = false
    for entry in entries {
      let url = root.appendingPathComponent(entry.relative).standardizedFileURL
      guard url.path.hasPrefix(root.path + "/"), url.resolvingSymlinksInPath().path == url.path else { continue }
      let date: Date?
      if entry.media_type.hasPrefix("video/") { date = try? await FolderMedia.video(url).0 }
      else { date = try? await Task.detached(priority: .utility) { try FolderMedia.image(url).date }.value }
      let capture = date.map { UInt64(max(0, $0.timeIntervalSince1970 * 1000)) } ?? entry.modified_ms
      let recorded = try? await call(["action": "record_date", "source": source.id, "relative": entry.relative, "revision": entry.revision, "capture_ms": capture, "embedded": date != nil])
      // The inventory already projects the modification date while metadata
      // is pending. Recording that same fallback does not change a grid.
      if recorded != nil, date != nil { browseChanged = true }
    }
    if browseChanged { indexRevision += 1 }
  }
}

// Inventory child queries remain available to engineering checks; the browser has no tree UI.
struct FolderChild: Decodable, Identifiable {
  let relative: String
  let is_directory: Bool
  let entry: FolderEntry?
  var id: String { relative }
}
struct FolderChildren: Decodable { let rows: [FolderChild]; let has_more: Bool }

struct TripClock: Codable, Equatable {
  let first: Date
  let last: Date
  let minutes: Int
  static let utc = TimeZone(secondsFromGMT: 0)!
  static var calendar: Calendar {
    var value = Calendar(identifier: .gregorian)
    value.timeZone = utc
    return value
  }

  static let types = ["video/mp4", "video/quicktime", "image/jpeg"]
  var city: TripCity?
  var allDates: Bool?
  var fillLocation: Bool?
  var localClock: Bool?

  // Camera wall time is represented as UTC components until interpreted in the
  // selected city. Reject repeated and nonexistent hours across DST boundaries.
  func interpret(_ wall: Date, zone: TimeZone) -> Date? {
    let offsets = Set([-86400.0, 0, 86400].map { zone.secondsFromGMT(for: wall.addingTimeInterval($0)) })
    let matches = offsets.compactMap { offset -> Date? in
      let instant = wall.addingTimeInterval(-Double(offset))
      return zone.secondsFromGMT(for: instant) == offset ? instant : nil
    }
    return matches.count == 1 ? matches.first : nil
  }

  static func cameraTime(_ relative: String) -> Date? {
    let name = (relative as NSString).lastPathComponent
    guard name.hasPrefix("DJI_"), name.count >= 18 else { return nil }
    let formatter = DateFormatter()
    formatter.locale = Locale(identifier: "en_US_POSIX")
    formatter.timeZone = utc
    formatter.dateFormat = "yyyyMMddHHmmss"
    let text = String(name.dropFirst(4).prefix(14))
    guard let value = formatter.date(from: text), formatter.string(from: value) == text else { return nil }
    return value
  }

  func adjust(_ metadata: [String: String], relative: String = "", photo: Bool = false,
              wall: Date? = nil, located: Bool = false) -> [String: String] {
    guard metadata["camera_corrected_ms"] == nil, (-1560...1560).contains(minutes),
      let original = metadata["created_at_ms"], let ms = Int64(original),
      (1...253402300799000).contains(ms), !photo || city != nil else { return metadata }
    let embedded = metadata["date_source"] == "embedded"
    let recorded = Date(timeIntervalSince1970: Double(ms) / 1000)
    let zone = city?.zone ?? Self.utc
    let clock = wall ?? Self.cameraTime(relative)
    let local = localClock == true ? clock.flatMap { interpret($0, zone: zone) } : nil
    let date = local ?? recorded
    let day = Self.calendar.startOfDay(for: date.addingTimeInterval(Double(zone.secondsFromGMT(for: date))))
    if allDates != true {
      guard embedded || local != nil,
        day >= Self.calendar.startOfDay(for: first), day <= Self.calendar.startOfDay(for: last) else { return metadata }
    }
    var result = metadata
    if let city, fillLocation == true, !located { result["trip_location"] = city.point }
    let corrected: Int64
    if let local {
      corrected = Int64(local.timeIntervalSince1970.rounded()) * 1000 + (embedded ? ms % 1000 : 0)
    } else if embedded && minutes != 0 && localClock != true {
      corrected = ms + Int64(minutes) * 60000
    } else { return result }
    guard (1...253402300799000).contains(corrected) else { return result }
    if photo {
      let seconds = zone.secondsFromGMT(for: Date(timeIntervalSince1970: Double(corrected) / 1000))
      result["trip_photo_offset"] = String(format: "%@%02d:%02d", seconds < 0 ? "-" : "+", abs(seconds)/3600, abs(seconds)/60%60)
    }
    result["camera_original_ms"] = original
    result["camera_corrected_ms"] = String(corrected)
    result["created_at_ms"] = String(corrected)
    return result
  }
}

struct TripCity: Codable, Equatable, Identifiable, Sendable {
  let name: String
  let zoneID: String
  let point: String
  var id: String { name + "|" + zoneID }
  var zone: TimeZone { TimeZone(identifier: zoneID) ?? TripClock.utc }

  static let choices: [TripCity] = {
    // Common destinations that do not have a separate time-zone identifier.
    var cities: [TripCity] = [
      .init(name: "San Francisco · 旧金山", zoneID: "America/Los_Angeles", point: "37.7749,-122.4194"),
      .init(name: "Barcelona · 巴塞罗那", zoneID: "Europe/Madrid", point: "41.3874,2.1686"),
      .init(name: "Madrid · 马德里", zoneID: "Europe/Madrid", point: "40.4168,-3.7038"),
      .init(name: "Toronto · 多伦多", zoneID: "America/Toronto", point: "43.6532,-79.3832"),
      .init(name: "Tokyo · 东京", zoneID: "Asia/Tokyo", point: "35.6762,139.6503"),
      .init(name: "Beijing · 北京", zoneID: "Asia/Shanghai", point: "39.9042,116.4074"),
      .init(name: "Shanghai · 上海", zoneID: "Asia/Shanghai", point: "31.2304,121.4737"),
      .init(name: "Shenzhen · 深圳", zoneID: "Asia/Shanghai", point: "22.5431,114.0579"),
      .init(name: "Guangzhou · 广州", zoneID: "Asia/Shanghai", point: "23.1291,113.2644"),
      .init(name: "Seattle · 西雅图", zoneID: "America/Los_Angeles", point: "47.6062,-122.3321"),
      .init(name: "Vancouver · 温哥华", zoneID: "America/Vancouver", point: "49.2827,-123.1207"),
      .init(name: "New York · 纽约", zoneID: "America/New_York", point: "40.7128,-74.0060"),
      .init(name: "Los Angeles · 洛杉矶", zoneID: "America/Los_Angeles", point: "34.0522,-118.2437"),
      .init(name: "Paris · 巴黎", zoneID: "Europe/Paris", point: "48.8566,2.3522"),
      .init(name: "London · 伦敦", zoneID: "Europe/London", point: "51.5074,-0.1278")
    ]
    // macOS zone.tab uses signed ISO 6709 degrees/minutes[/seconds].
    func degrees(_ text: Substring, _ width: Int) -> Double? {
      let digits = text.dropFirst()
      guard [width + 2, width + 4].contains(digits.count),
        let deg = Double(digits.prefix(width)), let min = Double(digits.dropFirst(width).prefix(2)) else { return nil }
      let sec = Double(digits.dropFirst(width + 2)) ?? 0
      return (text.first == "-" ? -1 : 1) * (deg + min / 60 + sec / 3600)
    }
    let table = try? String(contentsOfFile: "/usr/share/zoneinfo/zone.tab", encoding: .utf8)
    for row in (table ?? "").split(separator: "\n") where !row.hasPrefix("#") {
      let fields = row.split(separator: "\t")
      guard fields.count >= 3, let split = fields[1].dropFirst().firstIndex(where: { "+-".contains($0) }),
        let lat = degrees(fields[1][..<split], 2), let lon = degrees(fields[1][split...], 3),
        let last = fields[2].split(separator: "/").last, TimeZone(identifier: String(fields[2])) != nil else { continue }
      let name = last.replacingOccurrences(of: "_", with: " ")
      if cities.contains(where: { $0.name.hasPrefix(name + " · ") }) { continue }
      cities.append(TripCity(name: name + " · " + fields[0], zoneID: String(fields[2]),
        point: String(format: "%.4f,%.4f", locale: Locale(identifier: "en_US_POSIX"), lat, lon)))
    }
    return cities
  }()
}

extension FolderSources {
  func previewTrip(_ source: FolderSource, rule: TripClock) async throws -> [String] {
    let root = try url(source)
    let rows = try await fetch(source.id, search: "", filter: .all, type: .all).rows
    let formatter = DateFormatter()
    formatter.dateFormat = "yyyy-MM-dd HH:mm:ss Z"
    formatter.timeZone = rule.city?.zone ?? TripClock.utc
    var results: [String] = []
    for row in rows.lazy.filter({ TripClock.types.contains($0.media_type) }).prefix(20) {
      try Task.checkCancellation()
      let entry = FolderEntry(relative: row.relative, source_id: row.source_id, revision: row.revision,
                              size: row.size, media_type: row.media_type, modified_ms: row.modified_ms)
      guard let media = try? await FolderMedia.prepare(root: root, entry: entry), media.paired == nil else { continue }
      let values = rule.adjust(media.metadata, relative: row.relative, photo: row.media_type == "image/jpeg",
                               wall: media.wallTime, located: media.located)
      var changes: [String] = []
      if values["trip_location"] != nil { changes.append(NSLocalizedString("trip_if_missing", comment: "")) }
      if let before = values["camera_original_ms"].flatMap(Double.init),
         let after = values["camera_corrected_ms"].flatMap(Double.init) {
        changes.append(formatter.string(from: Date(timeIntervalSince1970: before / 1000)) + " → " +
                       formatter.string(from: Date(timeIntervalSince1970: after / 1000)))
      }
      if changes.isEmpty { changes.append(NSLocalizedString("trip_unchanged", comment: "")) }
      results.append(row.relative + "\n" + changes.joined(separator: " · "))
    }
    return results
  }
}

struct TripCandidate: Identifiable, Sendable {
  let id: String
  let path: String
  let date: Date?
  let displayDate: Date
}

struct TripScan: Sendable {
  var files: [TripCandidate] = []
  var points: [String: String] = [:]
  var references = 0
  var unreadable = 0
}

extension FolderSources {
  func saveTripLocations(_ id: String, points: [String: String]) -> Bool {
    guard !loadFailed, let i = sources.firstIndex(where: { $0.id == id }),
          sources[i].pendingControl == nil else { return false }
    var next = sources
    next[i].tripLocations = points.isEmpty ? nil : points
    if !points.isEmpty, let clock = next[i].tripClock {
      if clock.minutes == 0 && clock.localClock != true { next[i].tripClock = nil }
      else { next[i].tripClock?.fillLocation = false }
    }
    do { try persist(next); sources = next; return true }
    catch { self.error = error.localizedDescription; return false }
  }

  func scanTrip(_ source: FolderSource) async throws -> TripScan {
    let root = try url(source)
    let rows = try await fetch(source.id, search: "", filter: .all, type: .all).rows
    var result = TripScan()
    var refs: [TripReference] = []
    for row in rows {
      try Task.checkCancellation()
      let path = root.appendingPathComponent(row.relative).standardizedFileURL
      guard path.path.hasPrefix(root.standardizedFileURL.path + "/"),
            path.resolvingSymlinksInPath().path == path.path else { continue }
      let key = FolderSource.tripKey(row.source_id, row.revision)
      var date: Date?
      if row.media_type.hasPrefix("image/") {
        do {
          let info = try await Task.detached(priority: .utility) { try FolderMedia.image(path) }.value
          if let ref = info.reference { refs.append(ref) }
          if info.located || info.identifier != nil { continue }
          if info.zoned { date = info.date }
        } catch { result.unreadable += 1; continue }
      } else if TripClock.types.contains(row.media_type) {
        do {
          let info = try await FolderMedia.video(path)
          if info.1 != nil { continue }
          date = info.0
        } catch { result.unreadable += 1; continue }
      }
      guard TripClock.types.contains(row.media_type), row.canBackUp else { continue }
      result.files.append(TripCandidate(id: key, path: row.relative, date: date, displayDate: row.date))
    }
    refs.sort { $0.date < $1.date }
    result.references = refs.count
    for file in result.files {
      if let saved = source.tripLocations?[file.id] {
        result.points[file.id] = saved
      } else if let date = file.date, source.tripClock?.localClock != true,
                (source.tripClock?.minutes ?? 0) == 0 {
        result.points[file.id] = TripReference.match(date, in: refs)
      }
    }
    return result
  }
}


struct LegacyHistoryStatus: Codable, Equatable {
  let path: String
  let exists: Bool
  let entry_count: Int
  let unique_hashes: Int
  let exported_at: String?
  let source: String?
}

extension FolderSources {
  func legacyHistoryStatus() async -> LegacyHistoryStatus? {
    guard let data = try? await call(["action": "legacy_history_status"]) else { return nil }
    return try? JSONDecoder().decode(LegacyHistoryStatus.self, from: data)
  }

  func importLegacyHistory(from url: URL) async throws -> LegacyHistoryStatus {
    let data = try await call(["action": "import_legacy_history", "path": url.path])
    return try JSONDecoder().decode(LegacyHistoryStatus.self, from: data)
  }

  func exportLegacyHistory(to url: URL) async throws -> LegacyHistoryStatus {
    let data = try await call(["action": "export_legacy_history", "path": url.path])
    return try JSONDecoder().decode(LegacyHistoryStatus.self, from: data)
  }
}
