use backupduck_core::{digest_reader, Error, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyHistoryFile {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub entries: Vec<LegacyHistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyHistoryEntry {
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_changed_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyHistoryStatus {
    pub path: String,
    pub exists: bool,
    pub entry_count: usize,
    pub unique_hashes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exported_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LoadedLegacyHistory {
    pub hashes: HashSet<String>,
    pub entry_count: usize,
    pub exported_at: Option<String>,
    pub source: Option<String>,
}

struct CachedHistory {
    len: u64,
    modified: Option<SystemTime>,
    loaded: Arc<LoadedLegacyHistory>,
}

static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedHistory>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<PathBuf, CachedHistory>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn normalize_sha256(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

pub fn has_trip_override(metadata: &BTreeMap<String, String>) -> bool {
    metadata.contains_key("trip_location")
        || metadata.contains_key("trip_photo_offset")
        || metadata.contains_key("camera_corrected_ms")
        || metadata.contains_key("camera_original_ms")
        || metadata.keys().any(|k| k.starts_with("trip_"))
}

pub fn load_cached(path: &Path) -> Result<Arc<LoadedLegacyHistory>> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Ok(mut map) = cache().lock() {
                map.remove(path);
            }
            return Ok(Arc::new(LoadedLegacyHistory::default()));
        }
        Err(e) => return Err(e.into()),
    };
    let len = meta.len();
    let modified = meta.modified().ok();
    if let Ok(map) = cache().lock() {
        if let Some(hit) = map.get(path) {
            if hit.len == len && hit.modified == modified {
                return Ok(Arc::clone(&hit.loaded));
            }
        }
    }
    let text = fs::read_to_string(path)?;
    let parsed: LegacyHistoryFile = serde_json::from_str(&text)
        .map_err(|e| Error::Invalid(format!("legacy history json: {e}")))?;
    let mut hashes = HashSet::with_capacity(parsed.entries.len());
    let mut entry_count = 0usize;
    for entry in parsed.entries {
        if let Some(hash) = normalize_sha256(&entry.sha256) {
            hashes.insert(hash);
            entry_count += 1;
        }
    }
    let loaded = Arc::new(LoadedLegacyHistory {
        hashes,
        entry_count,
        exported_at: parsed.exported_at,
        source: parsed.source,
    });
    if let Ok(mut map) = cache().lock() {
        map.insert(
            path.to_path_buf(),
            CachedHistory {
                len,
                modified,
                loaded: Arc::clone(&loaded),
            },
        );
    }
    Ok(loaded)
}

#[allow(dead_code)]
pub fn matches_file(history_path: &Path, file_path: &Path) -> Result<bool> {
    let loaded = load_cached(history_path)?;
    if loaded.hashes.is_empty() {
        return Ok(false);
    }
    let file = File::open(file_path)?;
    let hash = digest_reader(file)?;
    Ok(loaded.hashes.contains(&hash))
}

pub fn status(history_path: &Path) -> Result<LegacyHistoryStatus> {
    let exists = history_path.exists();
    let loaded = load_cached(history_path)?;
    Ok(LegacyHistoryStatus {
        path: history_path.display().to_string(),
        exists,
        entry_count: loaded.entry_count,
        unique_hashes: loaded.hashes.len(),
        exported_at: loaded.exported_at.clone(),
        source: loaded.source.clone(),
    })
}

fn is_sqlite_file(path: &Path) -> Result<bool> {
    let mut file = File::open(path)?;
    let mut header = [0u8; 16];
    let n = file.read(&mut header)?;
    Ok(n == 16 && &header == b"SQLite format 3\0")
}

fn parse_sqlite_legacy(path: &Path) -> Result<LegacyHistoryFile> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| Error::Invalid(format!("open legacy sqlite: {e}")))?;
    let mut stmt = conn
        .prepare(
            "SELECT manifest, state_changed_at_ms FROM jobs WHERE state = 'received' ORDER BY id",
        )
        .map_err(|e| Error::Invalid(format!("query legacy sqlite: {e}")))?;
    let rows = stmt
        .query_map([], |row| {
            let manifest: String = row.get(0)?;
            let changed_ms: Option<i64> = row.get(1)?;
            Ok((manifest, changed_ms))
        })
        .map_err(|e| Error::Invalid(format!("read legacy sqlite: {e}")))?;

    let mut entries = Vec::new();
    for row in rows {
        let (manifest_str, state_changed_at_ms) =
            row.map_err(|e| Error::Invalid(format!("row legacy sqlite: {e}")))?;
        let Ok(manifest) = serde_json::from_str::<Value>(&manifest_str) else {
            continue;
        };
        let Some(r0) = manifest
            .get("resources")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
        else {
            continue;
        };
        let Some(sha) = r0
            .get("sha256")
            .and_then(|v| v.as_str())
            .and_then(normalize_sha256)
        else {
            continue;
        };
        let metadata = manifest.get("metadata");
        entries.push(LegacyHistoryEntry {
            sha256: sha,
            filename: r0
                .get("filename")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            size: r0.get("size").and_then(|v| v.as_u64()),
            created_at_ms: metadata.and_then(|m| m.get("created_at_ms")).cloned(),
            source_name: metadata
                .and_then(|m| m.get("source_name"))
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            state_changed_at_ms,
        });
    }
    let exported_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| format!("unix:{}", d.as_secs()))
        .ok();
    Ok(LegacyHistoryFile {
        version: 1,
        exported_at,
        source: Some("app.backupduck".into()),
        entries,
    })
}

fn parse_json_legacy(path: &Path) -> Result<LegacyHistoryFile> {
    let text = fs::read_to_string(path)?;
    let parsed: LegacyHistoryFile = serde_json::from_str(&text)
        .map_err(|e| Error::Invalid(format!("legacy history json: {e}")))?;
    let mut entries = Vec::with_capacity(parsed.entries.len());
    for mut entry in parsed.entries {
        if let Some(hash) = normalize_sha256(&entry.sha256) {
            entry.sha256 = hash;
            entries.push(entry);
        }
    }
    Ok(LegacyHistoryFile {
        version: if parsed.version == 0 {
            1
        } else {
            parsed.version
        },
        exported_at: parsed.exported_at,
        source: parsed.source,
        entries,
    })
}

fn write_atomic(dest: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("json.tmp");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, dest)?;
    Ok(())
}

pub fn import_from_path(dest_path: &Path, src_path: &Path) -> Result<LegacyHistoryStatus> {
    let file = if is_sqlite_file(src_path)? {
        parse_sqlite_legacy(src_path)?
    } else {
        parse_json_legacy(src_path)?
    };
    let encoded = serde_json::to_vec(&file)
        .map_err(|e| Error::Invalid(format!("serialize legacy history: {e}")))?;
    write_atomic(dest_path, &encoded)?;
    if let Ok(mut map) = cache().lock() {
        map.remove(dest_path);
    }
    status(dest_path)
}

pub fn export_to_path(src_path: &Path, dest_path: &Path) -> Result<LegacyHistoryStatus> {
    if src_path.exists() {
        let parsed = parse_json_legacy(src_path)?;
        let encoded = serde_json::to_vec(&parsed)
            .map_err(|e| Error::Invalid(format!("serialize legacy history: {e}")))?;
        write_atomic(dest_path, &encoded)?;
    } else {
        let empty = LegacyHistoryFile {
            version: 1,
            exported_at: None,
            source: Some("app.backupduck".into()),
            entries: Vec::new(),
        };
        let encoded = serde_json::to_vec(&empty)
            .map_err(|e| Error::Invalid(format!("serialize legacy history: {e}")))?;
        write_atomic(dest_path, &encoded)?;
    }
    status(src_path)
}

/// Pixel SHA-256 ledger mirrored by the ledger sync into the queue folder.
#[derive(Debug, Deserialize)]
struct PixelLedgerFile {
    #[serde(default)]
    sha256: Vec<String>,
}

static PIXEL_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedPixelLedger>>> = OnceLock::new();

struct CachedPixelLedger {
    len: u64,
    modified: Option<SystemTime>,
    hashes: Arc<HashSet<String>>,
}

pub fn load_pixel_ledger(path: &Path) -> Result<Arc<HashSet<String>>> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Arc::new(HashSet::new())),
        Err(e) => return Err(e.into()),
    };
    let cache = PIXEL_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(map) = cache.lock() {
        if let Some(hit) = map.get(path) {
            if hit.len == meta.len() && hit.modified == meta.modified().ok() {
                return Ok(Arc::clone(&hit.hashes));
            }
        }
    }
    let parsed: PixelLedgerFile = serde_json::from_slice(&fs::read(path)?)
        .map_err(|e| Error::Invalid(format!("pixel ledger json: {e}")))?;
    let hashes: HashSet<String> = parsed
        .sha256
        .iter()
        .filter_map(|h| normalize_sha256(h))
        .collect();
    let hashes = Arc::new(hashes);
    if let Ok(mut map) = cache.lock() {
        map.insert(
            path.to_path_buf(),
            CachedPixelLedger {
                len: meta.len(),
                modified: meta.modified().ok(),
                hashes: Arc::clone(&hashes),
            },
        );
    }
    Ok(hashes)
}

/// True when the file's SHA-256 is already on the Pixel (ledger) or in the
/// imported legacy history. Reads the file once.
pub fn matches_known_backup(
    legacy_path: &Path,
    pixel_ledger_path: &Path,
    file_path: &Path,
) -> Result<bool> {
    let legacy = load_cached(legacy_path)?;
    let pixel = load_pixel_ledger(pixel_ledger_path)?;
    if legacy.hashes.is_empty() && pixel.is_empty() {
        return Ok(false);
    }
    let hash = digest_reader(File::open(file_path)?)?;
    Ok(legacy.hashes.contains(&hash) || pixel.contains(&hash))
}
