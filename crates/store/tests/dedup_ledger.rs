use backupduck_core::*;
use backupduck_store::Receiver;
use std::collections::BTreeMap;

fn make_asset(source_id: &str, filename: &str, payload: &[u8]) -> Asset {
    Asset {
        version: PROTOCOL_VERSION,
        source_id: source_id.into(),
        revision: "rev-1".into(),
        kind: AssetKind::Photo,
        metadata: BTreeMap::new(),
        resources: vec![Resource {
            role: ResourceRole::Photo,
            filename: filename.into(),
            media_type: "image/jpeg".into(),
            size: payload.len() as u64,
            sha256: digest(payload),
        }],
    }
}

#[test]
fn duplicate_sha256_and_legacy_ledger_skip_at_register() {
    let root = std::env::temp_dir().join(format!(
        "duck-dedup-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);

    let payload_a = b"photo-bytes-alpha";
    let payload_legacy = b"photo-bytes-from-iphone-legacy";
    let payload_new = b"photo-bytes-brand-new";

    // Seed a legacy-sha256-ledger.json before opening Receiver
    std::fs::create_dir_all(&root).unwrap();
    let seed = serde_json::json!({
        "version": 1,
        "source": "test-seed",
        "sha256": [digest(payload_legacy)]
    });
    std::fs::write(
        root.join("legacy-sha256-ledger.json"),
        serde_json::to_vec(&seed).unwrap(),
    )
    .unwrap();

    let mut receiver = Receiver::open(&root, 1024 * 1024).unwrap();

    // (a) Upload asset A normally
    let asset_a = make_asset("mac:photo:1", "IMG_0001.JPG", payload_a);
    let id_a = asset_a.id().unwrap();
    let reg_a = receiver.register(asset_a.clone()).unwrap();
    assert_eq!(reg_a.receipt, ReceiptState::Receiving);
    receiver
        .append(&id_a, &digest(payload_a), 0, payload_a, &digest(payload_a))
        .unwrap();
    let committed_a = receiver.commit(&id_a).unwrap();
    assert_eq!(committed_a.receipt, ReceiptState::Received);
    receiver.set_processing(&id_a, ProcessingState::Pending).unwrap();
    receiver.set_processing(&id_a, ProcessingState::Complete).unwrap();
    let proof: std::collections::BTreeSet<String> = [digest(payload_a)].into_iter().collect();
    receiver.release_archived(&[id_a.clone()], &proof).unwrap();

    // Duplicate SHA-256 under a brand-new asset_id (e.g. different sender/source_id) skips immediately
    let asset_a_dup = make_asset("iphone:photo:99", "IMG_0001_COPY.JPG", payload_a);
    let id_a_dup = asset_a_dup.id().unwrap();
    assert_ne!(id_a, id_a_dup);
    let reg_dup = receiver.register(asset_a_dup).unwrap();
    assert_eq!(reg_dup.receipt, ReceiptState::Received);
    assert_eq!(reg_dup.processing, ProcessingState::Complete);
    assert!(reg_dup.resources.iter().all(|r| r.complete && r.offset == payload_a.len() as u64));
    // Must not queue a duplicate gallery publication
    let pubs = receiver.publications("", 100).unwrap();
    assert!(!pubs.iter().any(|p| p.id == id_a_dup));

    // (b) Seeded legacy SHA-256 skips immediately at register with zero bytes uploaded
    let asset_legacy = make_asset("iphone:photo:legacy", "IMG_OLD.JPG", payload_legacy);
    let id_legacy = asset_legacy.id().unwrap();
    let reg_legacy = receiver.register(asset_legacy).unwrap();
    assert_eq!(reg_legacy.receipt, ReceiptState::Received);
    assert_eq!(reg_legacy.processing, ProcessingState::Complete);
    assert!(reg_legacy.resources.iter().all(|r| r.complete));
    let pubs = receiver.publications("", 100).unwrap();
    assert!(!pubs.iter().any(|p| p.id == id_legacy));

    // (c) Genuinely new SHA-256 registers normally as Receiving
    let asset_new = make_asset("mac:photo:new", "IMG_NEW.JPG", payload_new);
    let reg_new = receiver.register(asset_new).unwrap();
    assert_eq!(reg_new.receipt, ReceiptState::Receiving);
    assert!(reg_new.resources.iter().all(|r| !r.complete && r.offset == 0));

    // (d) Ledger export returns union of received + legacy SHA-256s (excluding unreceived asset_new)
    let ledger = receiver.export_sha256_ledger().unwrap();
    assert_eq!(ledger.total_unique_sha256, 2);
    assert_eq!(ledger.legacy_sha256_count, 1);
    assert!(ledger.sha256.contains(&digest(payload_a)));
    assert!(ledger.sha256.contains(&digest(payload_legacy)));
    assert!(!ledger.sha256.contains(&digest(payload_new)));

    drop(receiver);
    std::fs::remove_dir_all(&root).unwrap();
}
