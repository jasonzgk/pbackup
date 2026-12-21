<p align="center">
  <img src="assets/pbackup-icon-1024.png" width="128" height="128" alt="Pbackup logo" />
</p>

<h1 align="center">Pbackup</h1>

<p align="center">
  Private, local-network photo and video backup from macOS to your Pixel / Android receiver.
</p>

<p align="center">
  <a href="https://jasonzgk.github.io/pbackup/">Website</a> ·
  <a href="https://github.com/jasonzgk/pbackup/issues">Issues</a> ·
  <a href="LICENSE">License</a>
</p>

---

## Overview

**Pbackup** is a fast, private, LAN-only photo and video backup suite built for macOS and Android (optimized for Pixel receivers). Your media transfers directly over your local Wi-Fi network — no cloud relay, no telemetry, and full preservation of original files and metadata.

## Key Features

- **Private LAN Transfer (Mac → Pixel / Android)**: Discover your paired receiver automatically over mDNS (`_backupduck._tcp`) and stream photos and videos directly over local Wi-Fi with resumable chunked transfers and SHA-256 verification.
- **Automatic >10 GB Video Compression**: Videos larger than 10 GB are automatically transcoded to high-efficiency HEVC using hardware-accelerated **Apple VideoToolbox** before upload, keeping quality high while fitting within receiver limits.
- **Drag-and-Drop One-Off Uploads**: Drop single or multiple files directly into Pbackup for immediate backup alongside watched folders, complete with local previews/thumbnails and persistent multi-file queue handling when receiver storage is temporarily full.
- **Live Pixel Receiver Status Sync**: macOS stays in sync with your Pixel receiver's storage capacity, thermal guard, and blocking state, pre-checking duplicates even while transfers are paused.
- **Watched Folders & Photos Library**: Back up both your Apple Photos library and arbitrary macOS folders with a clean, minimalist English interface and menu bar companion.
- **Local Web Dashboard**: Optional opt-in receiver management page hosted directly on your Android device over LAN.

## Architecture

- **`crates/`**: Shared Rust core (`core`, `store`, `sender`, `pixel`, `native`) handling transfer protocol, SQLite ledger, chunked streaming, media hashing, and local web dashboard.
- **`apps/macos/` & `apps/apple/`**: Native Swift / SwiftUI macOS sender app with Apple VideoToolbox HEVC transcoding and Photos/folder integration.
- **`apps/android/`**: Native Kotlin Android receiver app (`pbackup` flavor, `app.backupduck.plus`) with MediaStore integration (`DCIM/BackupDuck/`), thermal protection, and local HTTP receiver.

## Building from Source

### Prerequisites

- **Rust** toolchain (`rust-toolchain.toml`) + `cargo-ndk` (for Android JNI builds)
- **macOS 15+** with Xcode 16+ (for the macOS app)
- **Android SDK & NDK** + JDK 17 (for the Android receiver APK)

### Run Rust Workspace Tests

```bash
cargo test --workspace
```

### Build macOS App (`Pbackup.app`)

```bash
cargo build --release --target aarch64-apple-darwin -p backupduck-native
xcodebuild -project apps/macos/BackupDuck.xcodeproj \
  -scheme Pbackup \
  -configuration Release \
  -derivedDataPath build/pbackup-release \
  build
```

### Build Android Receiver (`pbackup` flavor)

```bash
cd apps/android
./gradlew assemblePbackupRelease
```

## Companion: Pixel Power

If you keep a rooted Pixel 1 (`sailfish`) plugged in 24/7 as a backup receiver, [Pixel Power](https://github.com/jasonzgk/pixel-power) helps keep it healthy. It holds the battery inside a 45%–55% charge window, pauses charging when the phone gets warm, and brings Wi-Fi back on its own after a silent drop.

## License & Attribution

This project is licensed under the **PolyForm Noncommercial License 1.0.0** — see [LICENSE](LICENSE) for full terms.

> **Required Notice**: Copyright (c) 2026 BackupDuck contributors

Pbackup is a derivative work based on the open-source BackupDuck project, retaining full PolyForm Noncommercial 1.0.0 license compliance and attribution.
