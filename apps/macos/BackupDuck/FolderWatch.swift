import Foundation
import CoreServices

/// Native notifications are hints. Rust rescans persistently indexed sources.
///
/// FSEventStreamCreate can block for a long time inside the kernel (observed
/// stuck in watch_all_parents -> open). FolderSources is @MainActor, so the
/// stream is created on a background queue; the UI never waits for FSEvents.
final class FolderWatch {
  private final class Callback {
    let changed: ([String], Bool) -> Void
    init(_ changed: @escaping ([String], Bool) -> Void) { self.changed = changed }
  }
  /// Shared between the owner and the background setup. Setup never retains the owner,
  /// so releasing a watch on the main thread never waits for a blocked FSEventStreamCreate.
  private final class State: @unchecked Sendable {
    let lock = NSLock()
    var stream: FSEventStreamRef?
    var stopped = false
    var active = false
  }
  private let state = State()
  private let queue = DispatchQueue(label: "app.backupduck.folder-events")
  private static let setup = DispatchQueue(label: "app.backupduck.folder-watch-setup", qos: .utility)
  var active: Bool { state.lock.lock(); defer { state.lock.unlock() }; return state.active }

  init(url: URL, changed: @escaping ([String], Bool) -> Void) {
    let state = self.state
    let queue = self.queue
    let path = url.path
    Self.setup.async {
      let callback = Unmanaged.passRetained(Callback(changed)).toOpaque()
      var context = FSEventStreamContext(version: 0, info: callback, retain: nil, release: { info in
        if let info { Unmanaged<Callback>.fromOpaque(info).release() }
      }, copyDescription: nil)
      guard let stream = FSEventStreamCreate(nil, { _, info, count, paths, flags, _ in
        guard let info else { return }
        let values = Unmanaged<CFArray>.fromOpaque(paths).takeUnretainedValue() as! [String]
        let full = (0..<count).contains { flags[$0] & FSEventStreamEventFlags(kFSEventStreamEventFlagMustScanSubDirs | kFSEventStreamEventFlagRootChanged | kFSEventStreamEventFlagUserDropped | kFSEventStreamEventFlagKernelDropped) != 0 }
        Unmanaged<Callback>.fromOpaque(info).takeUnretainedValue().changed(values, full)
      }, &context, [path] as CFArray, FSEventStreamEventId(kFSEventStreamEventIdSinceNow), 2,
        FSEventStreamCreateFlags(kFSEventStreamCreateFlagUseCFTypes | kFSEventStreamCreateFlagWatchRoot | kFSEventStreamCreateFlagFileEvents)) else {
        Unmanaged<Callback>.fromOpaque(callback).release()
        return
      }
      FSEventStreamSetDispatchQueue(stream, queue)
      let started = FSEventStreamStart(stream)
      state.lock.lock()
      if state.stopped {
        state.lock.unlock()
        FSEventStreamStop(stream); FSEventStreamInvalidate(stream); FSEventStreamRelease(stream)
        return
      }
      state.stream = stream
      state.active = started
      state.lock.unlock()
    }
  }

  deinit {
    state.lock.lock()
    state.stopped = true
    let stream = state.stream
    state.stream = nil
    state.active = false
    state.lock.unlock()
    if let stream { FSEventStreamStop(stream); FSEventStreamInvalidate(stream); FSEventStreamRelease(stream) }
  }
}
