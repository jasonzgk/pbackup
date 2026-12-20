use backupduck_core::*;
use backupduck_store::{retention::GalleryCopy, Receiver};
use std::collections::BTreeMap;

#[test]
fn independent_receipts_can_share_verified_folder_delivery_only() {
    let root = std::env::temp_dir().join(format!(
        "backupduck-camera-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut store = Receiver::open(&root, 1024 * 1024).unwrap();
    let bytes = b"test camera bytes";
    let hash = digest(bytes);
    let mut a = Asset {
        version: PROTOCOL_VERSION,
        source_id: "first".into(),
        revision: "1".into(),
        kind: AssetKind::Video,
        metadata: BTreeMap::from([("source_type".into(), "folder".into())]),
        resources: vec![Resource {
            role: ResourceRole::Video,
            filename: "clip.mp4".into(),
            media_type: "video/mp4".into(),
            size: bytes.len() as u64,
            sha256: hash.clone(),
        }],
    };
    let first = store.register(a.clone()).unwrap().asset_id;
    store.append(&first, &hash, 0, bytes, &hash).unwrap();
    store.commit(&first).unwrap();
    a.source_id = "second".into();
    a.resources[0].filename = "renamed.mp4".into();
    let second = store.register(a.clone()).unwrap().asset_id;
    assert_ne!(first, second);
    store.commit(&second).unwrap();
    assert!(store.matching_folder_copies(&second).unwrap().is_empty());
    let copy = GalleryCopy {
        locator: "content://media/7".into(),
        sha256: hash.clone(),
        size: bytes.len() as u64,
        display_name: Some("clip.mp4".into()),
    };
    store.record_gallery_copy(&first, &copy).unwrap();
    assert_eq!(
        store.matching_folder_copies(&second).unwrap(),
        vec![copy.clone()]
    );
    store.record_gallery_copy(&second, &copy).unwrap();
    assert!(store.matching_folder_copies(&second).unwrap().is_empty());
    for key in [
        "camera_corrected_ms",
        "trip_location",
        "trip_photo_offset",
        "source_type",
    ] {
        let mut changed = a.clone();
        changed.metadata.insert(key.into(), "changed".into());
        let id = store.register(changed).unwrap().asset_id;
        store.commit(&id).unwrap();
        assert!(store.matching_folder_copies(&id).unwrap().is_empty());
    }
    a.resources[0].sha256 = digest(b"other camera data");
    let changed = store.register(a).unwrap().asset_id;
    assert!(store.matching_folder_copies(&changed).unwrap().is_empty());
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}
