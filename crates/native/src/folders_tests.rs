use super::*;

static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
struct Fixture {
    root: PathBuf,
    host: SenderHost,
    index: Index,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "backupduck-folder-repeat-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("originals")).unwrap();
        fs::write(root.join("originals/a.jpg"), b"synthetic photo").unwrap();
        let host = SenderHost::open(&root.join("sender")).unwrap();
        let mut index = Index::open(&root.join("folders.sqlite3")).unwrap();
        index.begin("folder", &root.join("originals"), 1).unwrap();
        while index.step(1, 100).unwrap().scanning {}
        Self { root, host, index }
    }
    fn selections(&self) -> Vec<(String, String)> {
        let entry = self.index.entry("folder", "a.jpg").unwrap();
        vec![(entry.relative, entry.revision)]
    }
    fn request(&mut self, repeat: bool, receiver: &str) -> Result<Value> {
        let source = self.index.entry("folder", "a.jpg").unwrap().source_id;
        let selections = self.selections();
        call_with_index(
            &self.host,
            &mut self.index,
            Command::RequestSelected {
                source: "folder".into(),
                receiver: receiver.into(),
                selections,
                repeat_sources: if repeat {
                    BTreeSet::from([source])
                } else {
                    BTreeSet::new()
                },
            },
        )
    }
    fn prepare(&mut self) -> Result<Value> {
        let entry = self.index.entry("folder", "a.jpg").unwrap();
        call_with_index(
            &self.host,
            &mut self.index,
            Command::Prepare {
                source: "folder".into(),
                name: "Pictures".into(),
                root: self.root.join("originals"),
                relative: entry.relative,
                source_id: entry.source_id,
                revision: entry.revision,
                receiver: "pixel".into(),
                metadata: BTreeMap::new(),
                paired: None,
                trip_override: false,
            },
        )
    }
    fn receive(&self, processing: ProcessingState) -> i64 {
        let mut queue = self.host.sender.lock().unwrap();
        let running = queue.claim("pixel", 0).unwrap().unwrap();
        queue
            .acknowledge(
                &running.attempt(),
                &AssetStatus {
                    asset_id: running.asset.id().unwrap(),
                    receipt: ReceiptState::Received,
                    processing,
                    processing_error: None,
                    resources: running
                        .asset
                        .resources
                        .iter()
                        .map(|r| ResourceStatus {
                            sha256: r.sha256.clone(),
                            offset: r.size,
                            complete: true,
                        })
                        .collect(),
                },
            )
            .unwrap();
        running.id
    }
    fn repeats(&self, receiver: &str) -> BTreeMap<String, (String, i64)> {
        selected_repeat_sources(
            &self.index,
            &self.host.sender.lock().unwrap(),
            "folder",
            receiver,
            &self.selections(),
        )
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn explicit_folder_repeat_preserves_receipt_and_replays_without_duplicate_jobs() {
    let mut f = Fixture::new();
    f.request(false, "pixel").unwrap();
    f.prepare().unwrap();
    let original = f.receive(ProcessingState::Complete);
    assert_eq!(f.repeats("pixel").len(), 1);
    f.request(false, "pixel").unwrap();
    assert!(!f.index.selected_pending("folder", "pixel").unwrap());
    assert_eq!(f.host.list(0).unwrap().len(), 1);

    f.request(true, "pixel").unwrap();
    assert!(f.index.selected_pending("folder", "pixel").unwrap());
    assert_eq!(
        f.index
            .selected_candidates("folder", "pixel", 20000)
            .unwrap()
            .len(),
        1
    );
    assert!(f.repeats("pixel").is_empty());
    // Repeated clicks, an ordinary selection, and restart preserve one intent.
    f.request(true, "pixel").unwrap();
    f.request(false, "pixel").unwrap();
    f.index = Index::open(&f.root.join("folders.sqlite3")).unwrap();
    f.prepare().unwrap();
    let rows = f.host.list(0).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].state, backupduck_sender::JobState::Received);
    assert_eq!(rows[0].processing, Some(ProcessingState::Complete));
    assert_eq!(rows[0].id, original);
    assert_eq!(rows[1].state, backupduck_sender::JobState::Queued);
    assert!(rows[1]
        .asset
        .metadata
        .contains_key("backupduck_rebackup_id"));
    assert_eq!(rows[0].asset.source_id, rows[1].asset.source_id);
    assert_eq!(rows[0].asset.revision, rows[1].asset.revision);
    assert_ne!(rows[0].asset.id().unwrap(), rows[1].asset.id().unwrap());
    f.request(true, "pixel").unwrap();
    f.prepare().unwrap();
    assert_eq!(f.host.list(0).unwrap().len(), 2);

    // Simulate an interrupted index acknowledgement after the queue committed.
    let selection = f.selections();
    f.index
        .mark("folder", "a.jpg", "pixel", &selection[0].1, original)
        .unwrap();
    f.index
        .request_selected_with_repeats(
            "folder",
            "pixel",
            &selection,
            &BTreeMap::from([("a.jpg".into(), original)]),
        )
        .unwrap();
    f.prepare().unwrap();
    assert_eq!(f.host.list(0).unwrap().len(), 2);
    assert!(!f.index.selected_pending("folder", "pixel").unwrap());
    assert_eq!(
        f.index.job_id("folder", "a.jpg", "pixel").unwrap(),
        Some(rows[1].id)
    );
}

#[test]
fn folder_repeat_requires_saved_publication_matching_revision_and_receiver() {
    let mut f = Fixture::new();
    f.request(false, "pixel").unwrap();
    f.prepare().unwrap();
    f.receive(ProcessingState::Pending);
    assert!(f.repeats("pixel").is_empty());
    f.request(true, "pixel").unwrap();
    assert!(!f.index.selected_pending("folder", "pixel").unwrap());
    assert!(f.repeats("other").is_empty());
    let entry = f.index.entry("folder", "a.jpg").unwrap();
    assert!(selected_repeat_sources(
        &f.index,
        &f.host.sender.lock().unwrap(),
        "folder",
        "pixel",
        &[(entry.relative.clone(), "stale".into())]
    )
    .is_err());
    assert!(f
        .index
        .request_selected_with_repeats(
            "folder",
            "other",
            &f.selections(),
            &BTreeMap::from([("a.jpg".into(), 1)])
        )
        .is_err());
    assert!(!f.index.selected_pending("folder", "other").unwrap());
    assert_eq!(f.host.list(0).unwrap().len(), 1);
}

impl Fixture {
    fn prepare_with(
        &mut self,
        metadata: BTreeMap<String, String>,
        trip_override: bool,
    ) -> Result<Value> {
        let entry = self.index.entry("folder", "a.jpg").unwrap();
        call_with_index(
            &self.host,
            &mut self.index,
            Command::Prepare {
                source: "folder".into(),
                name: "Pictures".into(),
                root: self.root.join("originals"),
                relative: entry.relative,
                source_id: entry.source_id,
                revision: entry.revision,
                receiver: "pixel".into(),
                metadata,
                paired: None,
                trip_override,
            },
        )
    }

    fn write_legacy_history(&self, hashes: &[&str]) {
        let entries: Vec<_> = hashes
            .iter()
            .map(|h| {
                json!({
                    "sha256": h,
                    "filename": "a.jpg",
                    "size": 15,
                    "source_name": "Spain photo"
                })
            })
            .collect();
        let payload = json!({
            "version": 1,
            "exported_at": "2026-12-17T23:00:00Z",
            "source": "app.backupduck",
            "entries": entries
        });
        fs::write(
            self.host.legacy_history_path(),
            serde_json::to_vec(&payload).unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn legacy_history_matching_sha256_skips_upload_without_fake_receipt() {
    let mut fixture = Fixture::new();
    let hash = digest(b"synthetic photo");
    fixture.write_legacy_history(&[&hash]);

    let result = fixture.prepare().unwrap();
    assert_eq!(result["skipped"], json!(true));
    assert_eq!(result["reason"], json!("known_backup"));

    // Must NOT insert a fake received receipt into sender.sqlite3.
    let mut queue = fixture.host.sender.lock().unwrap();
    assert!(queue.claim("pixel", 0).unwrap().is_none());
    drop(queue);

    // Must NOT reappear as a candidate (no infinite loop).
    let candidates = fixture
        .index
        .candidates_for_cutoff("folder", "pixel", u64::MAX, 10, None, None)
        .unwrap();
    assert!(candidates.is_empty());

    // States reports "excluded", not "received".
    let states = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::States {
            source: "folder".into(),
            receiver: "pixel".into(),
            relatives: vec!["a.jpg".into()],
        },
    )
    .unwrap();
    assert_eq!(states["a.jpg"], json!("excluded"));
}

#[test]
fn legacy_history_non_matching_sha256_uploads_normally() {
    let mut fixture = Fixture::new();
    let other_hash = digest(b"different photo bytes");
    fixture.write_legacy_history(&[&other_hash]);

    let result = fixture.prepare().unwrap();
    assert!(result.get("skipped").is_none());

    let mut queue = fixture.host.sender.lock().unwrap();
    let job = queue.claim("pixel", 0).unwrap();
    assert!(job.is_some());
}

#[test]
fn legacy_history_matching_sha256_with_trip_override_is_not_skipped() {
    // 1. Metadata trip_location override
    let mut fixture = Fixture::new();
    let hash = digest(b"synthetic photo");
    fixture.write_legacy_history(&[&hash]);

    let mut meta = BTreeMap::new();
    meta.insert("trip_location".into(), "37.7749,-122.4194".into());
    let result = fixture.prepare_with(meta, false).unwrap();
    assert!(result.get("skipped").is_none());
    assert!(fixture
        .host
        .sender
        .lock()
        .unwrap()
        .claim("pixel", 0)
        .unwrap()
        .is_some());

    // 2. Metadata trip_photo_offset override
    let mut fixture2 = Fixture::new();
    fixture2.write_legacy_history(&[&hash]);
    let mut meta2 = BTreeMap::new();
    meta2.insert("trip_photo_offset".into(), "-08:00".into());
    let result2 = fixture2.prepare_with(meta2, false).unwrap();
    assert!(result2.get("skipped").is_none());
    assert!(fixture2
        .host
        .sender
        .lock()
        .unwrap()
        .claim("pixel", 0)
        .unwrap()
        .is_some());

    // 3. Explicit folder-level trip_override flag
    let mut fixture3 = Fixture::new();
    fixture3.write_legacy_history(&[&hash]);
    let result3 = fixture3.prepare_with(BTreeMap::new(), true).unwrap();
    assert!(result3.get("skipped").is_none());
    assert!(fixture3
        .host
        .sender
        .lock()
        .unwrap()
        .claim("pixel", 0)
        .unwrap()
        .is_some());
}

#[test]
fn legacy_history_json_loading_and_import_export() {
    let mut fixture = Fixture::new();
    let status_empty = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::LegacyHistoryStatus,
    )
    .unwrap();
    assert_eq!(status_empty["exists"], json!(false));
    assert_eq!(status_empty["unique_hashes"], json!(0));

    // Import JSON with mixed-case valid hash, duplicate hash, and invalid hash
    let hash = digest(b"synthetic photo");
    let src_json = fixture.root.join("import-source.json");
    let payload = json!({
        "version": 1,
        "exported_at": "2026-12-17T23:00:00Z",
        "source": "app.backupduck",
        "entries": [
            { "sha256": hash.to_uppercase(), "filename": "a.jpg" },
            { "sha256": hash.clone(), "filename": "a_copy.jpg" },
            { "sha256": "not-a-valid-hash", "filename": "bad.jpg" }
        ]
    });
    fs::write(&src_json, serde_json::to_vec(&payload).unwrap()).unwrap();

    let imported = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::ImportLegacyHistory { path: src_json },
    )
    .unwrap();
    assert_eq!(imported["exists"], json!(true));
    assert_eq!(imported["entry_count"], json!(2));
    assert_eq!(imported["unique_hashes"], json!(1));

    // Export to a portable copy and verify it parses back
    let exported_path = fixture.root.join("exported.json");
    let _ = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::ExportLegacyHistory {
            path: exported_path.clone(),
        },
    )
    .unwrap();
    let exported_val: Value =
        serde_json::from_str(&fs::read_to_string(&exported_path).unwrap()).unwrap();
    assert_eq!(exported_val["version"], json!(1));
    assert_eq!(exported_val["entries"].as_array().unwrap().len(), 2);
}


#[test]
fn enqueue_files_single_and_multiple_leaves_watched_folders_untouched() {
    let mut fixture = Fixture::new();
    let drop_dir = fixture.root.join("one_off_drops");
    fs::create_dir_all(&drop_dir).unwrap();
    let photo = drop_dir.join("IMG_0001.JPG");
    let video = drop_dir.join("MVI_0599.MP4");
    fs::write(&photo, b"fake jpeg bytes").unwrap();
    fs::write(&video, b"fake mp4 video bytes").unwrap();

    // Single file drop
    let single = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::EnqueueFiles {
            receiver: "pixel".into(),
            paths: vec![photo.clone()],
        },
    )
    .unwrap();
    assert_eq!(single["queued_count"], json!(1));
    assert_eq!(single["already_backed_up_count"], json!(0));
    assert_eq!(single["skipped_count"], json!(0));
    assert_eq!(single["deferred_capacity_count"], json!(0));
    let first_id = single["queued_job_ids"][0].as_i64().unwrap();

    // Verify metadata and asset kind
    let job = fixture.host.sender.lock().unwrap().job(first_id).unwrap();
    assert_eq!(job.asset.kind, AssetKind::Photo);
    assert_eq!(
        job.asset.metadata.get("source_type").map(String::as_str),
        Some("drop")
    );
    assert_eq!(
        job.asset.metadata.get("source_name").map(String::as_str),
        Some("one_off_drops")
    );
    assert_eq!(
        job.asset.metadata.get("relative_path").map(String::as_str),
        Some("IMG_0001.JPG")
    );
    assert_eq!(
        job.asset.metadata.get("source_path").map(String::as_str),
        Some(photo.canonicalize().unwrap().to_string_lossy().as_ref())
    );
    assert!(job.asset.metadata.get("source_ref").is_none());

    // Dropping both photo (already queued) and video (new) deduplicates photo and queues video
    let multi = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::EnqueueFiles {
            receiver: "pixel".into(),
            paths: vec![photo.clone(), video.clone()],
        },
    )
    .unwrap();
    assert_eq!(multi["queued_count"], json!(1));
    assert_eq!(multi["already_backed_up_count"], json!(1));
    assert_eq!(multi["skipped_count"], json!(0));
    let second_id = multi["queued_job_ids"][0].as_i64().unwrap();
    let video_job = fixture.host.sender.lock().unwrap().job(second_id).unwrap();
    assert_eq!(video_job.asset.kind, AssetKind::Video);

    // Watched folder index must remain completely untouched (only original fixture "folder" has a.jpg)
    let summary = fixture.index.summary("folder", 0).unwrap();
    assert_eq!(summary.files, 1);
    assert!(fixture.index.entry("one_off_drops", "IMG_0001.JPG").is_err());
}

#[test]
fn enqueue_files_dropped_directory_collects_recursively_and_skips_unsupported() {
    let mut fixture = Fixture::new();
    let dropped_folder = fixture.root.join("TripDrop");
    let nested = dropped_folder.join("Day2");
    fs::create_dir_all(&nested).unwrap();
    fs::write(dropped_folder.join("cover.heic"), b"heic content").unwrap();
    fs::write(nested.join("clip.mov"), b"mov content").unwrap();
    fs::write(dropped_folder.join(".DS_Store"), b"finder junk").unwrap();
    fs::write(nested.join("notes.txt"), b"not media").unwrap();
    fs::write(nested.join("empty.jpg"), b"").unwrap();

    let res = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::EnqueueFiles {
            receiver: "pixel".into(),
            paths: vec![dropped_folder.clone()],
        },
    )
    .unwrap();
    assert_eq!(res["queued_count"], json!(2));
    assert_eq!(res["already_backed_up_count"], json!(0));
    // notes.txt + empty.jpg = 2 skipped (.DS_Store silently ignored inside directory)
    assert_eq!(res["skipped_count"], json!(2));

    // Original watched folder index unaffected
    assert_eq!(fixture.index.summary("folder", 0).unwrap().files, 1);
    assert_eq!(fixture.index.summary("TripDrop", 0).unwrap().files, 0);
}

#[test]
fn enqueue_files_dedups_received_and_legacy_history_and_skips_unsupported_top_level() {
    let mut fixture = Fixture::new();
    let drop_dir = fixture.root.join("dedup_drops");
    fs::create_dir_all(&drop_dir).unwrap();

    let known_bytes = b"already in pixel ledger or legacy history";
    let known_file = drop_dir.join("known.mp4");
    fs::write(&known_file, known_bytes).unwrap();
    fixture.write_legacy_history(&[&digest(known_bytes)]);

    let received_file = drop_dir.join("received.jpg");
    fs::write(&received_file, b"will be received first").unwrap();

    let txt_file = drop_dir.join("readme.txt");
    fs::write(&txt_file, b"hello").unwrap();

    let hidden_file = drop_dir.join(".hidden.jpg");
    fs::write(&hidden_file, b"hidden image").unwrap();

    let missing_file = drop_dir.join("does_not_exist.mp4");

    // First drop of received_file queues it
    let first = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::EnqueueFiles {
            receiver: "pixel".into(),
            paths: vec![received_file.clone()],
        },
    )
    .unwrap();
    assert_eq!(first["queued_count"], json!(1));
    let job_id = first["queued_job_ids"][0].as_i64().unwrap();

    // Mark job as received
    {
        let mut queue = fixture.host.sender.lock().unwrap();
        let running = queue.claim("pixel", 0).unwrap().unwrap();
        assert_eq!(running.id, job_id);
        queue
            .acknowledge(
                &running.attempt(),
                &AssetStatus {
                    asset_id: running.asset.id().unwrap(),
                    receipt: ReceiptState::Received,
                    processing: ProcessingState::Complete,
                    processing_error: None,
                    resources: running
                        .asset
                        .resources
                        .iter()
                        .map(|r| ResourceStatus {
                            sha256: r.sha256.clone(),
                            offset: r.size,
                            complete: true,
                        })
                        .collect(),
                },
            )
            .unwrap();
    }

    // Re-drop received_file + known_file + unsupported/hidden/missing
    let second = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::EnqueueFiles {
            receiver: "pixel".into(),
            paths: vec![
                received_file.clone(),
                known_file.clone(),
                txt_file,
                hidden_file,
                missing_file,
            ],
        },
    )
    .unwrap();
    assert_eq!(second["queued_count"], json!(0));
    assert_eq!(second["already_backed_up_count"], json!(2));
    assert_eq!(second["skipped_count"], json!(3));

    // Maintenance reclaim_received works cleanly on one-off jobs and preserves original file
    let reclaimed = fixture.host.reclaim_received().unwrap();
    assert!(reclaimed > 0);
    assert!(received_file.exists());

    // Summary / status query works cleanly with one-off jobs
    let summary = fixture
        .host
        .sender
        .lock()
        .unwrap()
        .summary("pixel")
        .unwrap();
    assert_eq!(summary["received"], json!(1));
}

#[test]
fn over_10gb_dropped_video_never_enqueues_raw_and_records_failure() {
    let mut fixture = Fixture::new();
    let drop_dir = fixture.root.join("big_drop");
    fs::create_dir_all(&drop_dir).unwrap();

    // Create a sparse >10 GB file (0 disk blocks on APFS, unreadable by ffprobe).
    let big_file = drop_dir.join("HUGE_CLIP.MP4");
    let f = fs::File::create(&big_file).unwrap();
    f.set_len(crate::video_compress::MAX_VIDEO_BYTES + 500).unwrap();
    drop(f);

    let res = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::EnqueueFiles {
            receiver: "pixel".into(),
            paths: vec![big_file.clone()],
        },
    )
    .unwrap();
    assert_eq!(res["queued_count"], json!(0));
    assert_eq!(res["compression_failed_count"], json!(1));

    // Must NEVER enqueue a >10 GB raw video into sender queue.
    let summary = fixture
        .host
        .sender
        .lock()
        .unwrap()
        .summary("pixel")
        .unwrap();
    assert_eq!(summary["queued"], json!(0), "over-10GB video must never be enqueued raw");
    assert_eq!(summary["running"], json!(0));
    assert_eq!(summary["received"], json!(0));

    // Failure persisted and visible via CompressionStatus.
    let status = call_with_index(&fixture.host, &mut fixture.index, Command::CompressionStatus)
        .unwrap();
    assert_eq!(status["active"], json!(false));
    let failures = status["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["filename"], json!("HUGE_CLIP.MP4"));
    assert_eq!(
        failures[0]["size_bytes"],
        json!(crate::video_compress::MAX_VIDEO_BYTES + 500)
    );
    let recorded_path = failures[0]["path"].as_str().unwrap().to_owned();

    // Dismissing removes it cleanly.
    let remaining = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::DismissCompressionFailure {
            path: recorded_path,
        },
    )
    .unwrap();
    assert_eq!(remaining.as_array().unwrap().len(), 0);
}

#[test]
fn over_10gb_dropped_video_already_received_dedups_before_compression() {
    let mut fixture = Fixture::new();
    let drop_dir = fixture.root.join("big_dedup");
    fs::create_dir_all(&drop_dir).unwrap();

    let big_file = drop_dir.join("ALREADY_COMPRESSED.MP4");
    let f = fs::File::create(&big_file).unwrap();
    f.set_len(crate::video_compress::MAX_VIDEO_BYTES + 1234).unwrap();
    drop(f);

    let canonical = big_file.canonicalize().unwrap();
    let src_id = drop_source_id(&canonical).unwrap();
    let rev = revision(&canonical).unwrap();

    // Seed a tiny received job under the original >10 GB file's (source_id, revision).
    let staged_dir = fixture.host.export_root.join("seeded-compressed");
    fs::create_dir_all(&staged_dir).unwrap();
    let staged_file = staged_dir.join("0-ALREADY_COMPRESSED.MP4");
    fs::write(&staged_file, b"simulated compressed bytes").unwrap();
    let (asset, files) = manifest(
        src_id,
        rev,
        AssetKind::Video,
        BTreeMap::new(),
        vec![ExportedResource {
            role: ResourceRole::Video,
            filename: "ALREADY_COMPRESSED.MP4".into(),
            media_type: "video/mp4".into(),
            path: staged_file,
        }],
    )
    .unwrap();
    let job = fixture
        .host
        .enqueue_prepared_with_gate("pixel", asset, files, None, true)
        .unwrap();
    {
        let mut queue = fixture.host.sender.lock().unwrap();
        let running = queue.claim("pixel", 0).unwrap().unwrap();
        assert_eq!(running.id, job.id);
        queue
            .acknowledge(
                &running.attempt(),
                &AssetStatus {
                    asset_id: running.asset.id().unwrap(),
                    receipt: ReceiptState::Received,
                    processing: ProcessingState::Complete,
                    processing_error: None,
                    resources: running
                        .asset
                        .resources
                        .iter()
                        .map(|r| ResourceStatus {
                            sha256: r.sha256.clone(),
                            offset: r.size,
                            complete: true,
                        })
                        .collect(),
                },
            )
            .unwrap();
    }

    // Re-dropping the >10 GB file must dedup BEFORE attempting compression (0 failures!).
    let res = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::EnqueueFiles {
            receiver: "pixel".into(),
            paths: vec![big_file],
        },
    )
    .unwrap();
    assert_eq!(res["queued_count"], json!(0));
    assert_eq!(res["already_backed_up_count"], json!(1));
    assert_eq!(res["compression_failed_count"], json!(0));

    let status = call_with_index(&fixture.host, &mut fixture.index, Command::CompressionStatus)
        .unwrap();
    assert!(status["failures"].as_array().unwrap().is_empty());
}

#[test]
fn over_10gb_watched_folder_video_never_enqueues_raw_and_supports_retry() {
    let mut fixture = Fixture::new();
    let watched = fixture.root.join("watched_over_10gb");
    fs::create_dir_all(&watched).unwrap();
    let big_file = watched.join("SD_OVER_10GB.MP4");
    let f = fs::File::create(&big_file).unwrap();
    f.set_len(crate::video_compress::MAX_VIDEO_BYTES + 2048).unwrap();
    drop(f);

    fixture.index.begin("folder", &watched, 100).unwrap();
    fixture.index.step(100, 100).unwrap();
    fixture.index.begin("folder", &watched, 10_000).unwrap();
    fixture.index.step(10_000, 100).unwrap();
    let entry = fixture.index.entry("folder", "SD_OVER_10GB.MP4").unwrap();

    let res = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::Prepare {
            source: "folder".into(),
            name: "SD Card".into(),
            root: watched.clone(),
            relative: entry.relative.clone(),
            source_id: entry.source_id.clone(),
            revision: entry.revision.clone(),
            receiver: "pixel".into(),
            metadata: BTreeMap::new(),
            paired: None,
            trip_override: false,
        },
    )
    .unwrap();
    assert_eq!(res["skipped"], json!(true));
    assert_eq!(res["reason"], json!("compression_failed"));

    // Must NEVER enqueue raw >10 GB video.
    let summary = fixture
        .host
        .sender
        .lock()
        .unwrap()
        .summary("pixel")
        .unwrap();
    assert_eq!(summary["queued"], json!(0));
    assert_eq!(summary["running"], json!(0));
    assert_eq!(summary["received"], json!(0));

    // Failure recorded with folder_source & relative_path.
    let status = call_with_index(&fixture.host, &mut fixture.index, Command::CompressionStatus)
        .unwrap();
    let failures = status["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["folder_source"], json!("folder"));
    assert_eq!(failures[0]["relative_path"], json!("SD_OVER_10GB.MP4"));
    let recorded_path = failures[0]["path"].as_str().unwrap().to_owned();

    // RetryCompressionFailure clears the failure and un-ignores the folder entry.
    let retry_res = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::RetryCompressionFailure {
            receiver: "pixel".into(),
            path: recorded_path,
        },
    )
    .unwrap();
    assert_eq!(retry_res["retried"], json!(true));
    assert_eq!(retry_res["mode"], json!("folder"));

    let after = call_with_index(&fixture.host, &mut fixture.index, Command::CompressionStatus)
        .unwrap();
    assert!(after["failures"].as_array().unwrap().is_empty());
}


#[test]
fn enqueue_files_multi_file_drop_stages_all_distinct_files() {
    let mut fixture = Fixture::new();
    let drop_dir = fixture.root.join("multi_drop");
    fs::create_dir_all(&drop_dir).unwrap();

    let f1 = drop_dir.join("clip_a.mp4");
    let f2 = drop_dir.join("clip_b.mp4");
    let f3 = drop_dir.join("photo_c.jpg");
    fs::write(&f1, b"video alpha bytes").unwrap();
    fs::write(&f2, b"video beta bytes").unwrap();
    fs::write(&f3, b"photo gamma bytes").unwrap();

    let res = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::EnqueueFiles {
            receiver: "pixel".into(),
            paths: vec![f1, f2, f3],
        },
    )
    .unwrap();
    assert_eq!(res["queued_count"], json!(3));
    assert_eq!(res["deferred_capacity_count"], json!(0));
    assert_eq!(res["pending_drop_count"], json!(0));
    assert_eq!(res["queued_job_ids"].as_array().unwrap().len(), 3);
}

#[test]
fn enqueue_files_persists_capacity_deferred_drop_and_drains_after_reclaim() {
    let mut fixture = Fixture::new();
    let drop_dir = fixture.root.join("cap_drop");
    fs::create_dir_all(&drop_dir).unwrap();

    // Two 6 MiB files; set cache_budget_bytes = 18 MiB (storage_status subtracts 8 MiB headroom -> ~10 MiB allowance).
    // File 1 (6 MiB) fits (~4 MiB left), File 2 (6 MiB) is deferred and persisted to pending-drops.json!
    let six_mib = 6 * 1024 * 1024;
    let f1 = drop_dir.join("first.mp4");
    let f2 = drop_dir.join("second.mp4");
    fs::write(&f1, vec![0x11u8; six_mib]).unwrap();
    fs::write(&f2, vec![0x22u8; six_mib]).unwrap();

    {
        let mut m = fixture.host.maintenance.lock().unwrap();
        m.settings.cache_budget_bytes = 18 * 1024 * 1024;
    }

    let first_drop = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::EnqueueFiles {
            receiver: "pixel".into(),
            paths: vec![f1.clone(), f2.clone()],
        },
    )
    .unwrap();
    assert_eq!(first_drop["queued_count"], json!(1));
    assert_eq!(first_drop["deferred_capacity_count"], json!(1));
    assert_eq!(first_drop["pending_drop_count"], json!(1));
    let job1_id = first_drop["queued_job_ids"][0].as_i64().unwrap();

    // CompressionStatus also exposes pending_drop_count == 1.
    let status = call_with_index(&fixture.host, &mut fixture.index, Command::CompressionStatus)
        .unwrap();
    assert_eq!(status["pending_drop_count"], json!(1));

    // Draining before job 1 finishes keeps file 2 pending without losing it.
    let early_drain = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::DrainPendingDrops {
            receiver: "pixel".into(),
        },
    )
    .unwrap();
    assert_eq!(early_drain["queued_count"], json!(0));
    assert_eq!(early_drain["pending_drop_count"], json!(1));

    // Mark job 1 as received; DrainPendingDrops triggers reclaim_received() and stages file 2!
    {
        let mut queue = fixture.host.sender.lock().unwrap();
        let running = queue.claim("pixel", 0).unwrap().unwrap();
        assert_eq!(running.id, job1_id);
        queue
            .acknowledge(
                &running.attempt(),
                &AssetStatus {
                    asset_id: running.asset.id().unwrap(),
                    receipt: ReceiptState::Received,
                    processing: ProcessingState::Complete,
                    processing_error: None,
                    resources: running
                        .asset
                        .resources
                        .iter()
                        .map(|r| ResourceStatus {
                            sha256: r.sha256.clone(),
                            offset: r.size,
                            complete: true,
                        })
                        .collect(),
                },
            )
            .unwrap();
    }

    let drained = call_with_index(
        &fixture.host,
        &mut fixture.index,
        Command::DrainPendingDrops {
            receiver: "pixel".into(),
        },
    )
    .unwrap();
    assert_eq!(drained["queued_count"], json!(1));
    assert_eq!(drained["deferred_capacity_count"], json!(0));
    assert_eq!(drained["pending_drop_count"], json!(0));

    let summary = fixture
        .host
        .sender
        .lock()
        .unwrap()
        .summary("pixel")
        .unwrap();
    assert_eq!(summary["received"], json!(1));
    assert_eq!(summary["queued"], json!(1));
}


#[cfg(target_os = "macos")]
#[test]
fn apfs_clonefile_staging_freezes_snapshot_and_matches_sha256() {
    let root = std::env::temp_dir().join(format!(
        "pbackup-clonefile-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).unwrap();
    let src = root.join("IMG_0001.JPG");
    let dst = root.join("0-IMG_0001.JPG");
    let original: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(&src, &original).unwrap();

    // Same-volume APFS: the clone itself must succeed (not just the fallback).
    assert!(try_clone_file(&src, &dst), "clonefile should succeed on APFS");
    assert_eq!(fs::read(&dst).unwrap(), original);
    assert_eq!(
        digest_reader(File::open(&dst).unwrap()).unwrap(),
        digest(&original)
    );
    // clonefile refuses an existing destination, and staging still works via copy.
    assert!(!try_clone_file(&src, &dst));

    // Editing the source in place after staging must not change the staged copy.
    fs::write(&src, b"modified after staging").unwrap();
    assert_eq!(fs::read(&dst).unwrap(), original);
    assert_eq!(
        digest_reader(File::open(&dst).unwrap()).unwrap(),
        digest(&original)
    );

    // stage_file on a fresh destination produces identical bytes too.
    let dst2 = root.join("1-IMG_0001.JPG");
    fs::write(&src, &original).unwrap();
    stage_file(&src, &dst2).unwrap();
    assert_eq!(fs::read(&dst2).unwrap(), original);
    let _ = fs::remove_dir_all(&root);
}

#[cfg(target_os = "macos")]
#[test]
fn cross_volume_staging_falls_back_to_regular_copy() {
    // Optional: only runs when an external non-APFS volume is mounted.
    let Some(volume) = ["/Volumes/EDILOCA_2TB"]
        .iter()
        .map(PathBuf::from)
        .find(|v| v.is_dir() && fs::write(v.join(".pbackup-clone-probe"), b"x").is_ok())
    else {
        return;
    };
    let _ = fs::remove_file(volume.join(".pbackup-clone-probe"));
    let ext = volume.join(format!(
        ".pbackup-clone-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&ext).unwrap();
    let local = std::env::temp_dir().join(format!(
        "pbackup-clone-xvol-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&local).unwrap();
    let src = ext.join("clip.MP4");
    let bytes = b"external volume bytes".repeat(1000);
    fs::write(&src, &bytes).unwrap();
    let dst = local.join("0-clip.MP4");
    assert!(!try_clone_file(&src, &dst), "cross-volume clonefile must fail");
    assert!(!dst.exists());
    stage_file(&src, &dst).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), bytes);
    let _ = fs::remove_dir_all(&ext);
    let _ = fs::remove_dir_all(&local);
}
