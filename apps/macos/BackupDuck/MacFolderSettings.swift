import AppKit
import SwiftUI

/// A6: canonical management destination, reached from Settings or a folder's
/// menu. A folder's page opens below the list inside the Settings pane.
struct MacFolderSettings: View {
  @ObservedObject var folders: FolderSources
  @ObservedObject var backup: BackupModel
  @Environment(\.duckSettingsNavigator) private var navigator
  @State private var adding: URL?
  var body: some View {
    Group {
      if folders.loadFailed {
        ContentUnavailableView {
          Label("mac_folder_settings_unavailable", systemImage: "exclamationmark.folder")
        } actions: { Button("retry_task") { Task { await folders.open() } } }
        .duckOpticalCenter()
      } else if !folders.loaded && !folders.isPreview {
        ProgressView("folders_counting").frame(maxWidth: .infinity, maxHeight: .infinity)
      } else if folders.sources.isEmpty {
        // The same empty state as the Folders position.
        ContentUnavailableView {
          DuckIllustration(pose: .empty, size: 112)
          Text("folders_empty_title")
        } description: { Text("folders_empty_note") } actions: {
          Button("folders_add_button", action: choose).duckPrimaryButton().disabled(!backup.ready)
        }
        .duckOpticalCenter()
      } else {
        Form {
          Section {
            ForEach(folders.sources) { source in
              Button { open(source.id) } label: {
                HStack {
                  Image(systemName: "folder").foregroundStyle(.secondary)
                  VStack(alignment: .leading, spacing: DuckSpacing.xxSmall) {
                    Text(folders.displayName(source)).foregroundStyle(.primary)
                    Text(folders.location(source)).font(.callout).foregroundStyle(.secondary)
                    Text(folderSentence(folders.facts[source.id])).font(.callout).foregroundStyle(.secondary)
                  }
                  Spacer()
                  Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(.tertiary)
                }.frame(maxWidth: .infinity, minHeight: DuckSettingsMetrics.rowHeight, alignment: .leading)
                  .fixedSize(horizontal: false, vertical: true)
                  .contentShape(Rectangle())
              }.buttonStyle(.plain)
            }
          } footer: {
            VStack(alignment: .leading, spacing: DuckSpacing.small) {
              Button("folders_add_button", action: choose).disabled(!backup.ready)
              Text("folders_settings_note").font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }.padding(.top, DuckSpacing.small)
          }
        }.formStyle(.grouped)
      }
    }
    .overlay(alignment: .bottom) {
      if let error = folders.error { Text(error).font(.callout).padding(DuckSpacing.medium).background(DuckRole.elevatedSurface) }
    }
    .task(id: "\(folders.indexRevision)|\(backup.queueRevision)|\(backup.pairing?.receiverID ?? "")") { await folders.refreshFacts() }
    .task {
      // A start route (a folder's menu or the catalog) is consumed once.
      if let id = folders.initialSettingsFolder { folders.initialSettingsFolder = nil; open(id) }
      if folders.initialSheet == "add" { choose() }
    }
    .onReceive(NotificationCenter.default.publisher(for: Notification.Name("BackupDuckFolderSettings"))) { note in
      if let id = note.object as? String { folders.initialSettingsFolder = nil; open(id) }
    }
    .sheet(isPresented: Binding(get: { adding != nil }, set: { if !$0 { adding = nil } })) {
      if let adding { AddFolderSheet(url: adding, folders: folders, backup: backup) { self.adding = nil } }
    }
  }
  private func open(_ id: String) {
    guard let navigator, let source = folders.sources.first(where: { $0.id == id }) else { return }
    navigator.open(DuckSettingsPage(title: Text(verbatim: folders.displayName(source)),
      content: AnyView(MacFolderDetail(folders: folders, backup: backup, sourceID: id))))
  }
  private func choose() {
    if folders.isPreview { adding = URL(fileURLWithPath: "/Synthetic/\(folders.sources.first.map { folders.displayName($0) } ?? "Camera Exports")"); return }
    let panel = NSOpenPanel(); panel.canChooseDirectories = true; panel.canChooseFiles = false
    panel.allowsMultipleSelection = false
    panel.begin { result in if result == .OK { adding = panel.url } }
  }
}

/// One folder: where it is, what was backed up, its rules and stopping.
private struct MacFolderDetail: View {
  @ObservedObject var folders: FolderSources
  @ObservedObject var backup: BackupModel
  let sourceID: String
  @Environment(\.duckSettingsNavigator) private var navigator
  @State private var clockSource: FolderSource?
  @State private var matchSource: FolderSource?
  @State private var rules: FolderSource?
  @State private var stopping: FolderSource?
  var body: some View {
    Group {
      if let selected = folders.sources.first(where: { $0.id == sourceID }) {
        Form {
          Section {
            HStack(alignment: .top, spacing: DuckSpacing.small) {
              Image(systemName: "folder").font(.largeTitle).foregroundStyle(.secondary)
              VStack(alignment: .leading, spacing: DuckSpacing.xSmall) {
                Text(folders.displayName(selected)).font(.headline)
                Text(folders.location(selected)).foregroundStyle(.secondary)
                Text(folderSentence(folders.facts[selected.id])).font(.callout).foregroundStyle(.secondary)
              }
            }.padding(.vertical, DuckSpacing.xSmall)
          }
          Section {
            Toggle("mac_folder_follow_auto", isOn: Binding(
              get: { selected.followsAutoBackup },
              set: { _ = folders.setFolderAutoBackup(selected.id, $0) }
            ))
            .toggleStyle(.switch)
            .disabled(selected.pendingControl != nil || backup.changingAutoBackup)
          } footer: {
            Text(backup.autoBackup ? "mac_folder_follow_note" : "mac_folder_global_off")
          }
          Section {
            LabeledContent("folders_location") {
              Button("folder_reveal") { folders.reveal(selected) }.controlSize(.small)
            }
            LabeledContent("trip_mixed") {
              if let count = selected.tripLocations?.count { Text("trip_saved \(count)") }
              Button("trip_scan") { matchSource = selected }.controlSize(.small)
            }
            LabeledContent("trip_clock") {
              if let clock = selected.tripClock {
                if let city = clock.city { Text(city.name) } else { Text("trip_minutes \(clock.minutes)") }
              }
              Button("settings_edit") { clockSource = selected }.controlSize(.small)
            }
            LabeledContent("folders_file_rules") {
              HStack(spacing: DuckSpacing.small) {
                Text(ruleSummary(selected)).foregroundStyle(.secondary)
                Button("settings_edit") { rules = selected }.controlSize(.small)
              }
            }
          }
          if selected.pendingControl != nil && !folders.recoveringControls.contains(selected.id) {
            Section {
              actionRow("mac_folder_recover_operation") {
                Task { if await folders.recoverPendingControl(selected.id), !folders.sources.contains(where: { $0.id == selected.id }) { navigator?.back() } }
              }
            }
          }
          Section {
            LabeledContent("settings_folders") {
              FolderStopButton(source: selected, folders: folders) { source in
                Task { if await folders.remove(source.id) { navigator?.back() } }
              }.fixedSize()
            }
          }
        }.formStyle(.grouped)
      } else { Color.clear }
    }
    .task {
      if folders.initialSheet == "rules" { rules = folders.sources.first { $0.id == sourceID } }
      if folders.initialSheet == "stop" { stopping = folders.sources.first { $0.id == sourceID } }
    }
    .sheet(item: $matchSource) { source in
      TripMatchSheet(folders: folders, source: source)
    }
    .sheet(item: $clockSource) { source in
      TripClockSheet(folders: folders, source: source) { folders.setTripClock(source.id, $0) }
    }
    .sheet(item: $rules) { source in FolderRulesSheet(folders: folders, source: source) { rules = nil } }
    .background {
      FolderStopAlert(source: $stopping, folders: folders) { source in
        Task { if await folders.remove(source.id) { navigator?.back() } }
      }.frame(width: 0, height: 0)
    }
  }
  private func ruleSummary(_ source: FolderSource) -> String {
    let included = source.includePatterns ?? []
    let excluded = source.excludePatterns ?? []
    if included.isEmpty && excluded.isEmpty { return NSLocalizedString("folders_rules_all", comment: "") }
    return String(format: NSLocalizedString("folders_rules_count", comment: ""), included.count, excluded.count)
  }
  private func actionRow(_ title: LocalizedStringKey, action: @escaping () -> Void) -> some View {
    HStack {
      Button(title, action: action).buttonStyle(.bordered).controlSize(.small)
      Spacer(minLength: 0)
    }.frame(minHeight: DuckSettingsMetrics.formContentHeight)
  }
}

struct FolderRulesSheet: View {
  @ObservedObject var folders: FolderSources
  let source: FolderSource
  var close: () -> Void
  @State private var include: [String]
  @State private var exclude: [String]
  @State private var saving = false
  @State private var error: String?
  init(folders: FolderSources, source: FolderSource, close: @escaping () -> Void) {
    self.folders = folders; self.source = source; self.close = close
    _include = State(initialValue: source.includePatterns ?? [])
    _exclude = State(initialValue: source.excludePatterns ?? [])
  }
  var body: some View {
    DuckSheetLayout(title: "folders_file_rules", busy: saving, error: error, desktopFitsContent: true, form: true) {
      Text(folders.displayName(source)).font(.headline)
      VStack(alignment: .leading, spacing: DuckSpacing.xSmall) {
        Text("folders_skip")
        FolderTokens(tokens: $exclude, placeholder: "Drafts/", title: "folders_skip").frame(minHeight: DuckSettingsMetrics.rowHeight)
      }
      VStack(alignment: .leading, spacing: DuckSpacing.xSmall) {
        Text("folders_only")
        FolderTokens(tokens: $include, placeholder: "IMG_*", title: "folders_only").frame(minHeight: DuckSettingsMetrics.rowHeight)
      }
      Text("folders_rules_note").font(.callout).foregroundStyle(.secondary)
    } actions: {
      Button("cancel", action: close).keyboardShortcut(.cancelAction).disabled(saving)
      Button("device_save") {
        NSApp.keyWindow?.makeFirstResponder(nil)
        saving = true
        Task {
          do {
            if !folders.isPreview { try await folders.saveRules(source.id, include: include, exclude: exclude) }
            close()
          } catch { self.error = NSLocalizedString("folders_rules_error", comment: "") }
          saving = false
        }
      }.buttonStyle(.borderedProminent).keyboardShortcut(.defaultAction).disabled(saving)
    }
  }
}

/// System token fields preserve each pattern as one editable token.
private struct FolderTokens: NSViewRepresentable {
  @Binding var tokens: [String]
  let placeholder: String
  let title: String
  func makeCoordinator() -> Coordinator { Coordinator(self) }
  func makeNSView(context: Context) -> NSTokenField {
    let field = NSTokenField()
    field.delegate = context.coordinator
    field.tokenizingCharacterSet = CharacterSet(charactersIn: ",\n")
    field.placeholderString = placeholder
    field.setAccessibilityLabel(NSLocalizedString(title, comment: ""))
    return field
  }
  func updateNSView(_ field: NSTokenField, context: Context) {
    context.coordinator.parent = self
    if field.currentEditor() == nil, (field.objectValue as? [String] ?? []) != tokens { field.objectValue = tokens }
  }
  func sizeThatFits(_ proposal: ProposedViewSize, nsView: NSTokenField, context: Context) -> CGSize? {
    // Token fields have an unbounded intrinsic width inside a grouped Form.
    // Use the form's proposed width to keep AppKit and SwiftUI layout convergent.
    CGSize(width: proposal.width ?? 320, height: max(DuckSettingsMetrics.rowHeight, nsView.intrinsicContentSize.height))
  }
  final class Coordinator: NSObject, NSTokenFieldDelegate {
    var parent: FolderTokens
    init(_ parent: FolderTokens) { self.parent = parent }
    func controlTextDidChange(_ notification: Notification) {
      guard let field = notification.object as? NSTokenField else { return }
      parent.tokens = (field.objectValue as? [String] ?? []).filter { !$0.isEmpty }
    }
    func controlTextDidEndEditing(_ notification: Notification) { controlTextDidChange(notification) }
  }
}

private struct TripClockSheet: View {
  @Environment(\.dismiss) private var dismiss
  let folders: FolderSources
  let source: FolderSource
  @State private var first: Date
  @State private var last: Date
  @State private var offset: String
  @State private var city: TripCity?
  @State private var allDates: Bool
  @State private var fill: Bool
  @State private var correct: Bool
  @State private var automatic: Bool
  @State private var picking = false
  @State private var failed = false
  @State private var preview: TripClock?
  @State private var samples: [String]?
  let save: (TripClock?) -> Bool

  init(folders: FolderSources, source: FolderSource, save: @escaping (TripClock?) -> Bool) {
    self.folders = folders
    self.source = source
    let clock = source.tripClock
    let today = Date()
    _first = State(initialValue: clock?.first ?? today)
    _last = State(initialValue: clock?.last ?? today)
    _offset = State(initialValue: String(clock?.minutes ?? 0))
    _city = State(initialValue: clock?.city)
    _allDates = State(initialValue: clock?.allDates == true)
    _fill = State(initialValue: clock?.fillLocation ?? (clock == nil))
    _correct = State(initialValue: clock?.localClock == true || (clock?.minutes ?? 0) != 0)
    _automatic = State(initialValue: clock?.localClock ?? (clock == nil))
    self.save = save
  }
  private var rule: TripClock? {
    let minutes = correct && !automatic ? Int(offset) ?? 0 : 0
    guard fill || correct, city != nil || (!fill && !automatic),
      allDates || TripClock.calendar.startOfDay(for: first) <= TripClock.calendar.startOfDay(for: last),
      !correct || automatic || (minutes != 0 && (-1560...1560).contains(minutes)) else { return nil }
    return TripClock(first: first, last: last, minutes: minutes, city: city, allDates: allDates,
                     fillLocation: fill, localClock: correct && automatic)
  }
  private func apply(_ clock: TripClock?) {
    if save(clock) { dismiss() } else { failed = true }
  }
  private var picker: some View {
    TripCityPicker { city = $0 }
  }
  private var controls: some View {
    Form {
      LabeledContent("trip_city") {
        Button { picking = true } label: {
          if let city { Text(city.name) } else { Text("trip_select") }
        }
      }
      if let city { Text(city.zoneID + "  ·  " + city.point).foregroundStyle(.secondary) }
      Toggle("trip_all", isOn: $allDates)
      if !allDates {
        DatePicker("trip_first", selection: $first, displayedComponents: .date)
        DatePicker("trip_last", selection: $last, displayedComponents: .date)
      }
      Toggle("trip_fill", isOn: $fill)
      Toggle("trip_correct", isOn: $correct)
      if correct {
        Toggle("trip_local", isOn: $automatic)
        if automatic {
          Text("trip_local_help").fixedSize(horizontal: false, vertical: true)
        } else {
          TextField("trip_delta", text: $offset)
        }
      }
    }.toggleStyle(.switch).environment(\.timeZone, TripClock.utc).environment(\.calendar, TripClock.calendar)
  }
  var body: some View {
    VStack(alignment: .leading, spacing: DuckSpacing.small) {
      Text("trip_clock").font(.headline)
      controls
      if fill && source.tripLocations != nil { Text("trip_replace_files").foregroundStyle(.secondary) }
      Text("trip_note").font(.callout).fixedSize(horizontal: false, vertical: true)
      if preview != nil {
        if let samples {
          Text("trip_sample").font(.headline)
          if samples.isEmpty { Text("trip_empty") }
          else {
            List(samples.indices, id: \.self) { i in
              Text(samples[i]).lineLimit(3).textSelection(.enabled)
            }.frame(height: 132)
          }
        } else if !failed { ProgressView() }
      }
      if failed { Text("folder_action_failed") }
      HStack {
        if source.tripClock != nil { Button("trip_clear") { apply(nil) } }
        Spacer()
        Button("trip_cancel") { dismiss() }.keyboardShortcut(.cancelAction)
        Button("trip_preview") { failed = false; samples = nil; preview = rule }
          .disabled(rule == nil || preview != nil && preview == rule)
        Button("trip_save") { apply(rule) }
          .disabled(rule == nil || rule != preview || samples == nil)
          .keyboardShortcut(.defaultAction)
      }
    }.padding().frame(width: 530)
    .sheet(isPresented: $picking) { picker }
    .onChange(of: rule) { _, _ in preview = nil; samples = nil; failed = false }
    .task(id: preview) {
      guard let preview else { return }
      do {
        let result = try await folders.previewTrip(source, rule: preview)
        try Task.checkCancellation()
        samples = result
      } catch {
        if !Task.isCancelled { self.preview = nil; failed = true }
      }
    }
  }
}

private struct TripCityPicker: View {
  @Environment(\.dismiss) private var dismiss
  @State private var query = ""
  let choose: (TripCity) -> Void
  var body: some View {
    VStack {
      TextField("trip_search", text: $query)
      List(TripCity.choices.filter {
        query.isEmpty || $0.name.localizedStandardContains(query) || $0.zoneID.localizedStandardContains(query)
      }) { item in
        Button { choose(item); dismiss() } label: {
          HStack {
            Text(item.name)
            Spacer()
            Text(item.zoneID).foregroundStyle(.secondary)
          }.contentShape(Rectangle())
        }.buttonStyle(.plain)
      }
      Button("trip_cancel") { dismiss() }.keyboardShortcut(.cancelAction)
    }.padding().frame(width: 440, height: 400)
  }
}

private struct TripMatchSheet: View {
  @Environment(\.dismiss) private var dismiss
  let folders: FolderSources
  let source: FolderSource
  @State private var scan: TripScan?
  @State private var points: [String: String] = [:]
  @State private var selected: Set<String> = []
  @State private var picking = false
  @State private var failed = false
  @State private var query = ""
  @State private var missingOnly = false

  private func save(_ values: [String: String]) {
    if folders.saveTripLocations(source.id, points: values) { dismiss() } else { failed = true }
  }
  private func files(_ data: TripScan) -> some View {
    let visible = data.files.filter { (!missingOnly || points[$0.id] == nil) &&
      (query.isEmpty || $0.path.localizedStandardContains(query)) }
    return VStack(alignment: .leading, spacing: DuckSpacing.small) {
      Text("trip_stats \(data.references) \(points.count) \(data.files.count - points.count)")
      if data.unreadable > 0 { Text("trip_unreadable \(data.unreadable)") }
      HStack {
        TextField("trip_filter", text: $query)
        Toggle("trip_unmatched", isOn: $missingOnly).toggleStyle(.switch)
      }
      List(visible, selection: $selected) { item in
        HStack {
          VStack(alignment: .leading) {
            Text(item.path).lineLimit(1).truncationMode(.middle)
            Text(item.displayDate, format: .dateTime.year().month().day().hour().minute())
              .font(.caption).foregroundStyle(.secondary)
          }
          Spacer()
          if let point = points[item.id] { Text(point).monospacedDigit() }
          else { Text("trip_blank").foregroundStyle(.secondary) }
        }.tag(item.id)
      }.frame(height: 240)
      HStack {
        Button("trip_select_visible") { selected = Set(visible.map(\.id)) }
        Button("trip_assign \(selected.count)") { picking = true }.disabled(selected.isEmpty)
        Button("trip_skip") {
          for key in selected { points[key] = nil }
          selected.removeAll()
        }.disabled(selected.isEmpty)
      }
    }
    .onChange(of: query) { _, _ in selected.removeAll() }
    .onChange(of: missingOnly) { _, _ in selected.removeAll() }
  }
  var body: some View {
    VStack(alignment: .leading, spacing: DuckSpacing.small) {
      Text("trip_mixed").font(.headline)
      Text("trip_scan_help").fixedSize(horizontal: false, vertical: true)
      if source.tripClock?.fillLocation == true { Text("trip_replace_city") }
      if source.tripClock?.localClock == true || (source.tripClock?.minutes ?? 0) != 0 { Text("trip_no_match_clock") }
      if let scan {
        if scan.files.isEmpty { Text("trip_no_files") } else { files(scan) }
      } else if !failed { ProgressView("trip_scanning") }
      if failed { Text("folder_action_failed") }
      HStack {
        if source.tripLocations != nil { Button("trip_clear_all") { save([:]) } }
        Spacer()
        Button("trip_cancel") { dismiss() }.keyboardShortcut(.cancelAction)
        Button("trip_save") { save(points) }.disabled(points.isEmpty || scan == nil)
      }
    }.padding().frame(width: 630)
    .sheet(isPresented: $picking) {
      TripCityPicker { city in
        for key in selected { points[key] = city.point }
        selected.removeAll()
      }
    }
    .task {
      do {
        let result = try await folders.scanTrip(source)
        try Task.checkCancellation()
        points = result.points
        scan = result
      } catch { if !Task.isCancelled { failed = true } }
    }
  }
}
