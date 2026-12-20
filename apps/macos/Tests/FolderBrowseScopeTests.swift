import AppKit
import XCTest
#if canImport(BackupDuckCatalog)
@testable import BackupDuckCatalog
#else
@testable import BackupDuck
#endif

@MainActor final class FolderBrowseScopeTests: XCTestCase {
  func testTripClock() throws {
    let first = Date(timeIntervalSince1970: 172800)
    let clock = TripClock(first: first, last: first, minutes: -60)
    for ms in [172799999, 172800000, 259199999, 259200000] {
      let input = ["date_source": "embedded", "created_at_ms": String(ms)]
      let result = clock.adjust(input)
      XCTAssertEqual(result["created_at_ms"], String((172800000..<259200000).contains(ms) ? ms - 3600000 : ms))
      XCTAssertEqual(clock.adjust(result), result)
      XCTAssertNil(clock.adjust(["date_source": "file_modified", "created_at_ms": String(ms)])["camera_corrected_ms"])
    }
    XCTAssertEqual(try JSONDecoder().decode(TripClock.self, from: JSONEncoder().encode(clock)), clock)
  }

  func testFolderParticipationSurvivesGlobalChangesAndReload() throws {
    let model = BackupModel(root: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
    var saved = Data()
    let folders = FolderSources(backup: model, writeConfiguration: { data, _ in saved = data })
    folders.sources = ["camera", "other"].map {
      FolderSource(id: $0, name: $0, bookmark: Data(), automatic: true, enabled: true, lastCheck: nil)
    }
    XCTAssertTrue(folders.setFolderAutoBackup("camera", false))
    XCTAssertFalse(folders.sources[0].automaticActive)
    XCTAssertTrue(folders.sources[1].automaticActive)
    folders.sources = try JSONDecoder().decode([FolderSource].self, from: saved)
    XCTAssertFalse(folders.sources[0].followsAutoBackup)
    XCTAssertTrue(folders.sources[1].followsAutoBackup)
    XCTAssertTrue(folders.setFolderAutoBackup("camera", true))
    XCTAssertTrue(folders.sources[0].followsAutoBackup)
    XCTAssertEqual(folders.sources[0].automaticActive, model.autoBackup)
  }

  func testBackupStatusStaysWorkingBetweenFolderTransfers() {
    let restoresNetwork = BackupEnvironment.restoresSenderNetwork
    BackupEnvironment.restoresSenderNetwork = { false }
    defer { BackupEnvironment.restoresSenderNetwork = restoresNetwork }
    let model = BackupModel(root: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
    model.pairing = Pairing(version: 1, receiverID: "receiver", endpoint: "", certificate: "", token: "")
    model.ready = true; model.paused = false; model.receiverConnection = .ready
    let folders = FolderSources(backup: model)
    folders.sources = [FolderSource(id: "folder", name: "Fixture", bookmark: Data(),
      automatic: false, enabled: true, receiver: "receiver", lastCheck: nil)]
    folders.phases["folder"] = "folder_preparing"

    model.summary.queued = 1
    let working = folders.hubStatus
    XCTAssertEqual(working, .backingUpWithoutTotal)
    model.summary.queued = 0
    model.summary.received = 1
    XCTAssertEqual(model.hubStatus, .caughtUp(lastSaved: nil, saving: 1), "Reproduce the empty transfer queue between originals")
    XCTAssertEqual(folders.hubStatus, working)
    XCTAssertTrue(MacMenuStatus(model: model, folders: folders).isBackingUp)
    model.summary.running = 1
    XCTAssertEqual(folders.hubStatus, working)
    folders.sources[0].lastCheck = Date()
    folders.sources[0].manualCutoffMS = 123
    XCTAssertEqual(folders.hubDeliveryRequest?.scopes, [.init(source: "folder", cutoff: 123)])
    XCTAssertEqual(FolderDeliveryProgress(delivered: 60, total: 240).fraction, 0.25)
    XCTAssertNil(FolderDeliveryProgress(delivered: 0, total: 0).fraction)
    model.paused = true
    XCTAssertEqual(folders.hubStatus, .paused)
    model.paused = false; model.receiverConnection = .network
    XCTAssertEqual(folders.hubStatus, .problem(.receiverUnreachable))
    model.receiverConnection = .ready
    model.summary.running = 0
    folders.sources[0].receiver = "other-receiver"
    XCTAssertEqual(folders.hubStatus, .caughtUp(lastSaved: nil, saving: 1))
    folders.sources[0].receiver = "receiver"
    folders.phases["folder"] = "folder_up_to_date"
    XCTAssertEqual(folders.hubStatus, .caughtUp(lastSaved: nil, saving: 1))
    XCTAssertFalse(MacMenuStatus(model: model, folders: folders).isBackingUp)
  }

  func testScopesRestoreIndependentSearchFiltersAndSelections() {
    let browser = FolderBrowser()
    browser.search = "camera"
    browser.scope = .folder("a")
    browser.search = "holiday"; browser.filter = .notBackedUp; browser.type = .video
    browser.searchExpanded = true; browser.selection = ["a|one"]
    browser.scope = .folder("b")
    XCTAssertEqual(browser.search, "")
    XCTAssertEqual(browser.filter, .all)
    browser.selection = ["b|two"]
    browser.scope = .folder("a")
    XCTAssertEqual(browser.search, "holiday")
    XCTAssertEqual(browser.filter, .notBackedUp)
    XCTAssertEqual(browser.type, .video)
    XCTAssertTrue(browser.searchExpanded)
    XCTAssertEqual(browser.selection, ["a|one"])
    browser.scope = .all
    XCTAssertEqual(browser.search, "camera")
    browser.scope = .folder("b")
    XCTAssertEqual(browser.selection, ["b|two"])
  }

  func testVisibleDateOwnerReturnsWithItsScope() {
    let browser = FolderBrowser()
    browser.scope = .folder("a")
    let first = browser.visibleRange
    first.title = "January"
    browser.scope = .folder("b")
    XCTAssertFalse(browser.visibleRange === first)
    XCTAssertEqual(browser.visibleRange.title, "")
    browser.visibleRange.title = "February"
    browser.scope = .folder("a")
    XCTAssertTrue(browser.visibleRange === first)
    XCTAssertEqual(browser.visibleRange.title, "January")
    browser.scope = .folder("b")
    XCTAssertEqual(browser.visibleRange.title, "February")
  }

  func testFolderQueryDoesNotMixSources() async {
    let folders = FolderSources(backup: BackupModel.shared)
    folders.previewRows = ["a", "b"].map { id in
      FolderPhoto(relative: "photo.jpg", source_id: "photo", revision: "1", size: 1,
        media_type: "image/jpeg", modified_ms: 0, folder_id: id, capture_ms: 1,
        date_source: "metadata", backup: "not_backed_up", saved_at_ms: nil)
    }
    let browser = FolderBrowser()
    browser.scope = .folder("a"); await browser.reload(folders)
    XCTAssertEqual(browser.visiblePhotos.map(\.folder_id), ["a"])
    browser.scope = .all; await browser.reload(folders)
    XCTAssertEqual(Set(browser.visiblePhotos.map(\.folder_id)), ["a", "b"])
    browser.scope = .folder("a")
    XCTAssertEqual(browser.visiblePhotos.map(\.folder_id), ["a"])
  }
  func testFullResultAndScrollSurviveScopeChanges() async {
    let folders = FolderSources(backup: BackupModel.shared)
    folders.previewRows = (0..<2_400).map { photo($0, video: $0.isMultiple(of: 2)) }
    let browser = FolderBrowser()
    browser.scope = .folder("a"); await browser.reload(folders)
    XCTAssertEqual(browser.result?.grid.totals, MacGridTotals(total: 2_400, photos: 1_200, videos: 1_200))
    let savedKey = browser.key
    browser.offsets[savedKey] = CGPoint(x: 0, y: 420)
    browser.scope = .all; await browser.reload(folders)
    browser.scope = .folder("a")
    XCTAssertEqual(browser.visiblePhotos.count, 2_400)
    XCTAssertEqual(browser.offsets[browser.key]?.y, 420)
    await browser.reload(folders)
    XCTAssertEqual(browser.visiblePhotos.count, 2_400)
  }

  func testEmptyMediaFiltersUseTheSameVisibleMembershipAsTheGrid() async {
    let folders = FolderSources(backup: BackupModel.shared)
    folders.previewRows = [photo(0)]
    let browser = FolderBrowser(); browser.scope = .folder("a")
    for type: LibraryFilter in [.burst, .motion, .video] {
      browser.type = type
      XCTAssertEqual(browser.contentState, .loading, "A new filter has not resolved its membership")
      await browser.reload(folders)
      XCTAssertTrue(browser.visiblePhotos.isEmpty)
      XCTAssertTrue(browser.visiblePhotos.isEmpty)
      XCTAssertTrue(MacFolderGridSource(folders: folders, browser: browser).identifiers.isEmpty)
      XCTAssertEqual(browser.contentState, .filterEmpty, "Raw JPEG rows do not fill a filtered grid")
    }
    browser.search = "photo"; browser.filter = .notBackedUp
    await browser.reload(folders)
    browser.clearFilters()
    XCTAssertEqual(browser.scope, .folder("a"), "Clearing filters must retain the current folder")
    XCTAssertEqual(browser.type, .all)
    XCTAssertEqual(browser.filter, .all)
    XCTAssertEqual(browser.search, "")
    await browser.reload(folders)
    XCTAssertEqual(browser.contentState, .photos)
    XCTAssertEqual(MacFolderGridSource(folders: folders, browser: browser).identifiers, browser.visiblePhotos.map(\.id))
  }

  func testSparseTypeFilterReturnsCompleteMembership() async {
    let folders = FolderSources(backup: BackupModel.shared)
    // The core returns newest first, so all videos are beyond its first page.
    folders.previewRows = (0..<150).map { photo($0, video: $0 < 50) }
    let browser = FolderBrowser(); browser.scope = .folder("a"); browser.type = .video
    await browser.reload(folders)
    XCTAssertEqual(browser.contentState, .photos)
    XCTAssertEqual(browser.visiblePhotos.count, 50)
    let result = MacFolderGridSource(folders: folders, browser: browser).fetchResult
    XCTAssertEqual(result.totals, MacGridTotals(total: 50, photos: 0, videos: 50))
    XCTAssertEqual(result.mediaKind(at: 49), .video)
    XCTAssertEqual(MacFolderGridSource(folders: folders, browser: browser).identifiers, browser.visiblePhotos.map(\.id))
  }

  func testEmptyTypeFilterAndFailureKeepDistinctRecovery() async {
    let folders = FolderSources(backup: BackupModel.shared)
    folders.previewRows = (0..<150).map { photo($0) }
    let browser = FolderBrowser(); browser.scope = .folder("a"); browser.type = .burst
    await browser.reload(folders)
    XCTAssertEqual(browser.contentState, .filterEmpty)
    browser.error = "Unable to read folder"
    XCTAssertEqual(browser.contentState, .failed, "A failed query is distinct from an empty result")
    browser.error = nil
    XCTAssertTrue(browser.visiblePhotos.isEmpty)
    XCTAssertEqual(browser.contentState, .filterEmpty)
    browser.type = .all
    await browser.reload(folders)
    XCTAssertEqual(browser.contentState, .photos)
    folders.previewRows = []
    await browser.reload(folders)
    XCTAssertEqual(browser.contentState, .empty, "An unfiltered empty folder has its own explanation")
  }

  func testRefetchReplacesMembershipAfterAnInsert() async {
    let folders = FolderSources(backup: BackupModel.shared)
    folders.previewRows = (0..<150).map { photo($0) }
    let browser = FolderBrowser()
    browser.scope = .folder("a")
    await browser.reload(folders)
    folders.previewRows?.append(photo(150))
    await browser.reload(folders)
    XCTAssertEqual(browser.identifiers.count, 151)
    XCTAssertEqual(Set(browser.identifiers).count, browser.identifiers.count)
    XCTAssertEqual(browser.identifiers.first, photo(0).id)
    XCTAssertEqual(browser.identifiers.last, photo(150).id)
    XCTAssertTrue(MacFolderGridSource(folders: folders, browser: browser).startsAtEnd)
  }

  private func photo(_ index: Int, video: Bool = false) -> FolderPhoto {
    FolderPhoto(relative: "photo-\(index).\(video ? "mp4" : "jpg")", source_id: "\(index)", revision: "1", size: 1,
      media_type: video ? "video/mp4" : "image/jpeg", modified_ms: 0, folder_id: "a",
      capture_ms: UInt64(index + 1), date_source: "metadata", backup: "not_backed_up", saved_at_ms: nil)
  }
}

extension FolderBrowseScopeTests {
  func testTripCityPreservesCoordinatesAndDefaultsToNoClockChange() throws {
    let city = try XCTUnwrap(TripCity.choices.first { $0.name.hasPrefix("Barcelona") })
    let day = Date(timeIntervalSince1970: 0)
    var rule = TripClock(first: day, last: day, minutes: 0, city: city, allDates: true, fillLocation: true)
    let original = ["date_source": "embedded", "created_at_ms": "1735689600000"]
    XCTAssertEqual(rule.adjust(original, photo: true, located: true), original)
    let copy = rule.adjust(original, photo: true)
    XCTAssertEqual(copy["trip_location"], city.point)
    XCTAssertEqual(copy["created_at_ms"], original["created_at_ms"])
    XCTAssertNil(copy["camera_corrected_ms"])
    rule.allDates = false
    XCTAssertEqual(rule.adjust(original), original)
    XCTAssertEqual(try JSONDecoder().decode(TripClock.self, from: JSONEncoder().encode(rule)), rule)
    XCTAssertEqual(Set(TripCity.choices.map(\.id)).count, TripCity.choices.count)
  }

  func testDestinationClockUsesHistoricalOffsetsAndSkipsDSTTransitions() throws {
    let city = try XCTUnwrap(TripCity.choices.first { $0.name.hasPrefix("San Francisco") })
    let day = Date(timeIntervalSince1970: 0)
    let rule = TripClock(first: day, last: day, minutes: 0, city: city, allDates: true, localClock: true)
    let input = ["date_source": "embedded", "created_at_ms": "1735689600000"]
    for (stamp, offset) in [("20260101120000", "-08:00"), ("20260701120000", "-07:00")] {
      let name = "DCIM/DJI_" + stamp + "_001.JPG"
      let result = rule.adjust(input, relative: name, photo: true)
      XCTAssertEqual(result["trip_photo_offset"], offset)
      XCTAssertNotNil(result["camera_corrected_ms"])
      XCTAssertEqual(rule.adjust(result, relative: name, photo: true), result)
    }
    for name in ["DJI_20260308023000.MP4", "DJI_20261101013000.MP4", "other.mp4"] {
      XCTAssertEqual(rule.adjust(input, relative: name), input)
    }
  }
}

extension FolderBrowseScopeTests {
  func testMixedTripNeedsTwoCloseUnambiguousReferences() {
    let t = Date(timeIntervalSince1970: 900000)
    func reference(_ seconds: Double, _ lat: Double = 37.774) -> TripReference {
      TripReference(date: t.addingTimeInterval(seconds), lat: lat, lon: -122.419)
    }
    XCTAssertEqual(TripReference.match(t, in: [reference(-30), reference(40)]), "37.77,-122.42")
    XCTAssertNil(TripReference.match(t, in: [reference(-30)]))
    XCTAssertNil(TripReference.match(t, in: [reference(-30), reference(300)]))
    XCTAssertNil(TripReference.match(t, in: [reference(-30), reference(30, 38)]))
    XCTAssertNil(TripReference.match(t, in: [reference(-30), reference(-30), reference(60)]))
    XCTAssertNil(TripReference.match(t, in: []))
  }

  func testTripActionsApplyOnlyToSelectedRevisions() throws {
    let model = BackupModel(root: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
    var saved = Data()
    let folders = FolderSources(backup: model, writeConfiguration: { data, _ in saved = data })
    folders.sources = [FolderSource(id: "cam", name: "camera", bookmark: Data(), automatic: false, enabled: false, lastCheck: nil)]
    let day = Date()
    let clock = TripClock(first: day, last: day, minutes: 60, city: TripCity.choices.first, fillLocation: true)
    XCTAssertTrue(folders.setTripClock("cam", clock))
    let key = FolderSource.tripKey("photo", "1")
    XCTAssertTrue(folders.saveTripLocations("cam", points: [key: "42,1"]))
    let restored = try JSONDecoder().decode([FolderSource].self, from: saved)[0]
    XCTAssertEqual(restored.tripLocations?[key], "42,1")
    XCTAssertNil(restored.tripLocations?[FolderSource.tripKey("photo", "2")])
    XCTAssertEqual(restored.tripClock?.fillLocation, false)
    XCTAssertEqual(restored.tripClock?.minutes, 60)
    XCTAssertTrue(folders.setTripClock("cam", clock))
    XCTAssertNil(folders.sources[0].tripLocations)
  }
}
