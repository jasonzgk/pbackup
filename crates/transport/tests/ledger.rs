use backupduck_core::*;
use backupduck_store::{Receiver, Sha256Ledger};
use backupduck_transport::{shared_router_with_readings, Client, DeviceReadings};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn ledger_endpoint_requires_auth_and_returns_union_and_register_dedups() {
    let root = std::env::temp_dir().join(format!(
        "duck-ledger-http-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let mut rec = Receiver::open(&root, 1024 * 1024).unwrap();
    let legacy_bytes = b"iphone-legacy-photo-bytes";
    let legacy_hash = digest(legacy_bytes);
    rec.import_legacy_sha256([legacy_hash.as_str()], Some("test"))
        .unwrap();

    let receiver = Arc::new(Mutex::new(rec));
    let readings = Arc::new(Mutex::new(DeviceReadings::default()));
    let token = "b".repeat(64);
    let router = shared_router_with_readings(receiver, &token, None, readings).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
            .unwrap()
    });

    // Unauthenticated request is rejected
    let http = reqwest::Client::new();
    assert_eq!(
        http.get(format!("{base}/v2/ledger"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    let client = Client::new(&base, &token).unwrap();

    // Registering an asset with a legacy SHA-256 returns Received immediately over HTTP
    let legacy_asset = Asset {
        version: PROTOCOL_VERSION,
        source_id: "iphone:old:1".into(),
        revision: "r1".into(),
        kind: AssetKind::Photo,
        metadata: BTreeMap::new(),
        resources: vec![Resource {
            role: ResourceRole::Photo,
            filename: "IMG_OLD.HEIC".into(),
            media_type: "image/heic".into(),
            size: legacy_bytes.len() as u64,
            sha256: legacy_hash.clone(),
        }],
    };
    let status = client.register(&legacy_asset).await.unwrap();
    assert_eq!(status.receipt, ReceiptState::Received);
    assert_eq!(status.processing, ProcessingState::Complete);

    // Upload a brand-new asset
    let fresh_bytes = b"fresh-mac-photo-bytes";
    let fresh_hash = digest(fresh_bytes);
    let fresh_asset = Asset {
        version: PROTOCOL_VERSION,
        source_id: "mac:new:1".into(),
        revision: "r1".into(),
        kind: AssetKind::Photo,
        metadata: BTreeMap::new(),
        resources: vec![Resource {
            role: ResourceRole::Photo,
            filename: "IMG_NEW.JPG".into(),
            media_type: "image/jpeg".into(),
            size: fresh_bytes.len() as u64,
            sha256: fresh_hash.clone(),
        }],
    };
    let reg = client.register(&fresh_asset).await.unwrap();
    assert_eq!(reg.receipt, ReceiptState::Receiving);
    client
        .append(&reg.asset_id, &fresh_hash, 0, fresh_bytes.to_vec())
        .await
        .unwrap();
    client.commit(&reg.asset_id).await.unwrap();

    // Export ledger over HTTP
    let ledger: Sha256Ledger = client.sha256_ledger().await.unwrap().unwrap();
    assert_eq!(ledger.total_unique_sha256, 2);
    assert!(ledger.sha256.contains(&legacy_hash));
    assert!(ledger.sha256.contains(&fresh_hash));

    drop(http);
    drop(client);
    stop.send(()).unwrap();
    server.await.unwrap();
    std::fs::remove_dir_all(&root).unwrap();
}
