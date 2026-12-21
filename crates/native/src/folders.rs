//! Optional desktop boundary. Source files are never owned caches.
use super::*;
use backupduck_folder_source::{
    resolve, revision, BrowseFilter, BrowseMediaKind, BrowseQuery, DeliveryProgress, Index,
    Observation, PageSort,
};
static PREVIEW_INDEX: Mutex<Option<Index>> = Mutex::new(None);
static INDEX: Mutex<Option<Index>> = Mutex::new(None);
/// Files already hashed by the background ledger pre-check this session.
static PRECHECKED: std::sync::OnceLock<Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Command {
    PreviewBegin {
        root: PathBuf,
    },
    PreviewStep,
    PreviewCancel,
    Facts {
        source: String,
        receiver: String,
    },
    DeliveryProgress {
        receiver: String,
        scopes: Vec<DeliveryScope>,
    },
    PrecheckLedger {
        source: String,
        receiver: String,
        root: PathBuf,
        #[serde(default)]
        max_created_ms: Option<u64>,
        #[serde(default)]
        limit: Option<usize>,
        /// Skip files larger than this in this batch (external volumes).
        #[serde(default)]
        max_file_bytes: Option<u64>,
    },
    Availability {
        source: String,
        available: bool,
    },
    Browse {
        #[serde(default)]
        source: Option<String>,
        receiver: String,
        #[serde(default)]
        search: String,
        #[serde(default)]
        filter: BrowseFilter,
        #[serde(default)]
        kind: BrowseMediaKind,
    },
    Undated {
        source: String,
    },
    RecordDate {
        source: String,
        relative: String,
        revision: String,
        capture_ms: u64,
        embedded: bool,
    },
    SelectedRepeatSources {
        source: String,
        receiver: String,
        selections: Vec<(String, String)>,
    },
    RequestSelected {
        source: String,
        receiver: String,
        selections: Vec<(String, String)>,
        #[serde(default)]
        repeat_sources: BTreeSet<String>,
    },
    SelectedPending {
        source: String,
        receiver: String,
    },
    SelectedCandidates {
        source: String,
        receiver: String,
    },
    Begin {
        source: String,
        root: PathBuf,
        #[serde(default)]
        directories: Vec<String>,
    },
    ValidateRules {
        include: Vec<String>,
        exclude: Vec<String>,
    },
    Rules {
        source: String,
        include: Vec<String>,
        exclude: Vec<String>,
    },
    Dismiss {
        source: String,
        relative: String,
        revision: String,
    },
    Baseline {
        source: String,
        receiver: String,
        #[serde(default)]
        max_created_ms: Option<u64>,
    },
    Ignore {
        source: String,
        relative: String,
        revision: String,
    },
    RetryIgnored {
        source: String,
        #[serde(default)]
        relative: Option<String>,
    },
    States {
        source: String,
        receiver: String,
        relatives: Vec<String>,
    },
    Defer {
        source: String,
        relative: String,
        revision: String,
    },
    Pending {
        source: String,
        receiver: String,
        #[serde(default)]
        max_created_ms: Option<u64>,
    },
    IncludeExisting {
        source: String,
    },
    Eligible {
        source: String,
        relative: String,
        #[serde(default)]
        max_created_ms: Option<u64>,
    },
    Step,
    Cancel,
    Summary {
        source: String,
    },
    Candidates {
        source: String,
        receiver: String,
        #[serde(default)]
        relative: Option<String>,
        #[serde(default)]
        max_created_ms: Option<u64>,
    },
    Page {
        source: String,
        offset: usize,
        receiver: String,
        #[serde(default)]
        sort: PageSort,
    },
    Children {
        source: String,
        directory: String,
        offset: usize,
        receiver: String,
        #[serde(default)]
        descending: bool,
    },
    PreviewEntry {
        source: String,
        job: i64,
        source_id: String,
    },
    Entry {
        source: String,
        relative: String,
    },
    Forget {
        source: String,
    },
    Prepare {
        source: String,
        name: String,
        root: PathBuf,
        relative: String,
        source_id: String,
        revision: String,
        receiver: String,
        metadata: BTreeMap<String, String>,
        paired: Option<(String, String)>,
        #[serde(default)]
        trip_override: bool,
    },
    LegacyHistoryStatus,
    ImportLegacyHistory {
        path: PathBuf,
    },
    ExportLegacyHistory {
        path: PathBuf,
    },
    EnqueueFiles {
        receiver: String,
        paths: Vec<PathBuf>,
    },
    CompressionStatus,
    DismissCompressionFailure {
        path: String,
    },
    ClearCompressionFailures,
    RetryCompressionFailure {
        receiver: String,
        path: String,
    },
    DrainPendingDrops {
        receiver: String,
    },
}
pub fn call(command: Command) -> Result<Value> {
    match &command {
        Command::PreviewBegin { root } => {
            let mut index = Index::open(Path::new(":memory:"))?;
            index.begin("preview", root, 1)?;
            *PREVIEW_INDEX.lock().map_err(lock)? = Some(index);
            return Ok(json!({}));
        }
        Command::PreviewStep => {
            let mut guard = PREVIEW_INDEX.lock().map_err(lock)?;
            let index = guard.as_mut().ok_or(Error::NotFound)?;
            return Ok(serde_json::to_value(index.step(
                backupduck_folder_source::millis(SystemTime::now()),
                500,
            )?)?);
        }
        Command::PreviewCancel => {
            *PREVIEW_INDEX.lock().map_err(lock)? = None;
            return Ok(json!({}));
        }
        Command::EnqueueFiles { receiver, paths } => {
            let host = sender()?;
            return Ok(serde_json::to_value(enqueue_dropped_files(
                &host, receiver, paths,
            )?)?);
        }
        Command::CompressionStatus => {
            let host = sender()?;
            let pending = load_pending_drops(&host.pending_drops_path()).len();
            return Ok(serde_json::to_value(crate::video_compress::status_snapshot(
                &host.compression_failures_path(),
                pending,
            ))?);
        }
        Command::DrainPendingDrops { receiver } => {
            let host = sender()?;
            return Ok(serde_json::to_value(drain_pending_drops(&host, receiver)?)?);
        }
        Command::DismissCompressionFailure { path } => {
            let host = sender()?;
            let remaining = crate::video_compress::dismiss_failure(
                &host.compression_failures_path(),
                path,
            )?;
            return Ok(serde_json::to_value(remaining)?);
        }
        Command::ClearCompressionFailures => {
            let host = sender()?;
            crate::video_compress::clear_failures(&host.compression_failures_path())?;
            return Ok(json!({ "cleared": true }));
        }
        Command::RetryCompressionFailure { receiver, path } => {
            let host = sender()?;
            let failures_file = host.compression_failures_path();
            let existing = crate::video_compress::load_failures(&failures_file)
                .into_iter()
                .find(|item| item.path == *path);
            let _ = crate::video_compress::dismiss_failure(&failures_file, path)?;
            if let Some(entry) = existing {
                if let (Some(folder_source), Some(relative_path)) =
                    (entry.folder_source, entry.relative_path)
                {
                    let mut guard = INDEX.lock().map_err(lock)?;
                    if guard.is_none() {
                        *guard = Some(Index::open(
                            &host
                                .request_root
                                .parent()
                                .ok_or(Error::NotFound)?
                                .join("folders.sqlite3"),
                        )?);
                    }
                    let index = guard.as_mut().unwrap();
                    index.retry_entry(&folder_source, &relative_path)?;
                    return Ok(json!({
                        "retried": true,
                        "mode": "folder",
                        "folder_source": folder_source,
                        "relative_path": relative_path
                    }));
                }
            }
            let summary = enqueue_dropped_files(&host, receiver, &[PathBuf::from(path)])?;
            return Ok(json!({
                "retried": true,
                "mode": "drop",
                "summary": summary
            }));
        }
        _ => {}
    }
    if let Command::Prepare {
        source,
        name,
        root,
        relative,
        source_id,
        revision: expected,
        receiver,
        metadata,
        paired,
        trip_override,
    } = command
    {
        let host = sender()?;
        let validated = {
            let mut guard = INDEX.lock().map_err(lock)?;
            if guard.is_none() {
                *guard = Some(Index::open(
                    &host
                        .request_root
                        .parent()
                        .ok_or(Error::NotFound)?
                        .join("folders.sqlite3"),
                )?);
            }
            let index = guard.as_mut().unwrap();
            prepare_validate(
                &host,
                index,
                &source,
                &root,
                &relative,
                &source_id,
                &expected,
                &receiver,
                paired,
            )?
        };
        let outcome = prepare_execute(
            &host,
            &source,
            name,
            &receiver,
            metadata,
            trip_override,
            &validated,
        )?;
        let mut guard = INDEX.lock().map_err(lock)?;
        let index = guard.as_mut().unwrap();
        return prepare_commit(index, &source, &receiver, &validated, outcome);
    }
    let host = sender()?;
    let mut guard = INDEX.lock().map_err(lock)?;
    if guard.is_none() {
        *guard = Some(Index::open(
            &host
                .request_root
                .parent()
                .ok_or(Error::NotFound)?
                .join("folders.sqlite3"),
        )?);
    }
    let index = guard.as_mut().unwrap();
    call_with_index(&host, index, command)
}

#[derive(Deserialize)]
pub struct DeliveryScope {
    source: String,
    max_created_ms: Option<u64>,
}

fn call_with_index(host: &SenderHost, index: &mut Index, command: Command) -> Result<Value> {
    match command {
        Command::PreviewBegin { .. } | Command::PreviewStep | Command::PreviewCancel => {
            unreachable!()
        }
        Command::Availability { source, available } => {
            index.set_available(&source, available)?;
            Ok(json!({}))
        }
        Command::Undated { source } => Ok(serde_json::to_value(index.undated(&source)?)?),
        Command::RecordDate {
            source,
            relative,
            revision,
            capture_ms,
            embedded,
        } => {
            index.record_date(&source, &relative, &revision, capture_ms, embedded)?;
            Ok(json!({}))
        }
        Command::SelectedRepeatSources {
            source,
            receiver,
            selections,
        } => {
            let queue = host.sender.lock().map_err(lock)?;
            Ok(json!(selected_repeat_sources(
                index,
                &queue,
                &source,
                &receiver,
                &selections
            )?
            .keys()
            .collect::<Vec<_>>()))
        }
        Command::RequestSelected {
            source,
            receiver,
            selections,
            repeat_sources,
        } => {
            let repeats = {
                let queue = host.sender.lock().map_err(lock)?;
                selected_repeat_sources(index, &queue, &source, &receiver, &selections)?
                    .into_iter()
                    .filter(|(id, _)| repeat_sources.contains(id))
                    .map(|(_, (relative, job))| (relative, job))
                    .collect()
            };
            index.request_selected_with_repeats(&source, &receiver, &selections, &repeats)?;
            for (relative, revision) in &selections {
                if index
                    .selected_repeat_job(&source, relative, revision, &receiver)?
                    .is_some()
                {
                    continue;
                }
                if let Some(id) = index
                    .job_id(&source, relative, &receiver)?
                    .filter(|id| *id > 0)
                {
                    host.retry(id)?;
                    index.mark(&source, relative, &receiver, revision, id)?;
                }
            }
            Ok(json!({}))
        }
        Command::SelectedPending { source, receiver } => {
            Ok(json!(index.selected_pending(&source, &receiver)?))
        }
        Command::SelectedCandidates { source, receiver } => {
            Ok(serde_json::to_value(index.selected_candidates(
                &source,
                &receiver,
                backupduck_folder_source::millis(SystemTime::now()),
            )?)?)
        }
        Command::DeliveryProgress { receiver, scopes } => {
            let queue = host.sender.lock().map_err(lock)?;
            let mut total = DeliveryProgress::default();
            for scope in scopes {
                let Some(progress) = index.delivery_progress(
                    &scope.source,
                    &receiver,
                    scope.max_created_ms,
                    |id| {
                        Ok(queue
                            .job_observation(id)?
                            .is_some_and(|job| job.state == backupduck_sender::JobState::Received))
                    },
                )?
                else {
                    return Ok(Value::Null);
                };
                total.delivered += progress.delivered;
                total.total += progress.total;
                total.uploaded += progress.uploaded;
                total.skipped += progress.skipped;
                total.remaining += progress.remaining;
                total.remaining_bytes += progress.remaining_bytes;
                // Bytes already confirmed for jobs still in flight are no longer remaining.
                for job in progress.pending_jobs {
                    if let Ok(job) = queue.job(job) {
                        total.remaining_bytes = total.remaining_bytes.saturating_sub(job.confirmed_bytes);
                    }
                }
            }
            Ok(json!(total))
        }
        Command::PrecheckLedger {
            source,
            receiver,
            root,
            max_created_ms,
            limit,
            max_file_bytes,
        } => {
            // Read-only look-ahead: hash upcoming candidates and mark ledger hits
            // as skipped (job 0), exactly like the legacy-history skip in prepare.
            let limit = limit.unwrap_or(8).clamp(1, 64);
            let entries = index.precheck_candidates(
                &source,
                &receiver,
                backupduck_folder_source::millis(SystemTime::now()),
                max_created_ms,
            )?;
            let mut checked = 0usize;
            let mut skipped = 0usize;
            let mut examined = 0usize;
            let mut seen = PRECHECKED.get_or_init(|| Mutex::new(Default::default())).lock().map_err(lock)?;
            for entry in entries {
                if examined >= limit {
                    break;
                }
                if let Some(max) = max_file_bytes {
                    if entry.size > max {
                        continue;
                    }
                }
                let path = resolve(&root, &entry.relative)?;
                // Only pre-hash files that are fully written and unchanged.
                if revision(&path).ok().as_deref() != Some(entry.revision.as_str()) {
                    continue;
                }
                let key = format!("{}|{}|{}", source, entry.relative, entry.revision);
                if !seen.insert(key) {
                    continue;
                }
                examined += 1;
                checked += 1;
                if crate::legacy_history::matches_known_backup(
                    &host.legacy_history_path(),
                    &host.pixel_ledger_path(),
                    &path,
                )? {
                    if index
                        .mark(&source, &entry.relative, &receiver, &entry.revision, 0)
                        .is_ok()
                    {
                        skipped += 1;
                    }
                }
            }
            Ok(json!({ "checked": checked, "skipped": skipped, "done": examined < limit }))
        }
        Command::Facts { source, receiver } => {
            let queue = host.sender.lock().map_err(lock)?;
            Ok(serde_json::to_value(index.facts(
                &source,
                &receiver,
                |id| folder_observation(&queue, id),
            )?)?)
        }
        Command::Browse {
            source,
            receiver,
            search,
            filter,
            kind,
        } => {
            let queue = host.sender.lock().map_err(lock)?;
            let since = backupduck_folder_source::millis(SystemTime::now())
                .saturating_sub(7 * 24 * 60 * 60 * 1000);
            let result = index.browse(
                BrowseQuery {
                    source: source.as_deref(),
                    receiver: &receiver,
                    search: &search,
                    filter,
                    kind,
                    since_ms: since,
                },
                |id| folder_observation(&queue, id),
            )?;
            drop(queue);
            Ok(serde_json::to_value(result)?)
        }
        Command::ValidateRules { include, exclude } => {
            match backupduck_folder_source::validate_rules(&include, &exclude) {
                Ok(()) => Ok(json!({"error":null})),
                Err(Error::Invalid(message)) => Ok(json!({"error":message})),
                Err(error) => Err(error),
            }
        }
        Command::Rules {
            source,
            include,
            exclude,
        } => {
            index.set_rules(&source, &include, &exclude)?;
            Ok(json!({}))
        }
        Command::Dismiss {
            source,
            relative,
            revision,
        } => {
            index.dismiss(&source, &relative, &revision)?;
            Ok(json!({}))
        }
        Command::IncludeExisting { source } => {
            index.include_existing(&source)?;
            Ok(json!({}))
        }
        Command::Defer {
            source,
            relative,
            revision,
        } => {
            index.defer(
                &source,
                &relative,
                &revision,
                backupduck_folder_source::millis(SystemTime::now()) + 60_000,
            )?;
            Ok(json!({}))
        }
        Command::Pending {
            source,
            receiver,
            max_created_ms,
        } => Ok(json!({"count":index.pending_before(&source,&receiver,max_created_ms)?})),
        Command::States {
            source,
            receiver,
            relatives,
        } => {
            if relatives.len() > 400 {
                return Err(Error::Invalid("folder visible page".into()));
            }
            let mut states = BTreeMap::new();
            let queue = host.sender.lock().map_err(lock)?;
            for relative in relatives {
                if let Ok(entry) = index.entry(&source, &relative) {
                    if index.dismissed(&source, &relative, &entry.revision)? {
                        states.insert(relative, "ignored".to_owned());
                        continue;
                    }
                }
                if let Ok(Some(id)) = index.job_id(&source, &relative, &receiver) {
                    let state = if id == 0 {
                        "excluded".to_owned()
                    } else {
                        serde_json::to_value(queue.job(id)?.state)?
                            .as_str()
                            .unwrap_or("queued")
                            .to_owned()
                    };
                    states.insert(relative, state);
                }
            }
            Ok(json!(states))
        }
        Command::Baseline {
            source,
            receiver,
            max_created_ms,
        } => {
            index.baseline_before(&source, &receiver, max_created_ms)?;
            Ok(json!({}))
        }
        Command::Ignore {
            source,
            relative,
            revision,
        } => {
            index.ignore(&source, &relative, &revision)?;
            Ok(json!({}))
        }
        Command::RetryIgnored { source, relative } => {
            if let Some(relative) = relative {
                index.retry_entry(&source, &relative)?;
            } else {
                index.retry_ignored(&source)?;
            }
            Ok(json!({}))
        }
        Command::Begin {
            source,
            root,
            directories,
        } => {
            index.begin_scoped(
                &source,
                &root,
                backupduck_folder_source::millis(SystemTime::now()),
                &directories,
            )?;
            Ok(json!({}))
        }
        Command::Eligible {
            source,
            relative,
            max_created_ms,
        } => {
            let entry = index.entry(&source, &relative)?;
            Ok(json!(index.eligible_before(
                &source,
                &relative,
                &entry.revision,
                max_created_ms,
            )?))
        }
        Command::Step => Ok(serde_json::to_value(
            index.step(backupduck_folder_source::millis(SystemTime::now()), 500)?,
        )?),
        Command::Cancel => {
            index.cancel();
            Ok(json!({}))
        }
        Command::Summary { source } => Ok(serde_json::to_value(index.summary(&source, 0)?)?),
        Command::Candidates {
            source,
            receiver,
            relative,
            max_created_ms,
        } => Ok(serde_json::to_value(index.candidates_for_cutoff(
            &source,
            &receiver,
            backupduck_folder_source::millis(SystemTime::now()),
            8,
            relative.as_deref(),
            max_created_ms,
        )?)?),
        Command::Page {
            source,
            offset,
            receiver,
            sort,
        } => {
            let entries = index.page_sorted(&source, offset, &receiver, sort)?;
            let mut rows = Vec::new();
            for e in entries {
                let mut row = serde_json::to_value(&e)?;
                if let Some(id) = e.job_id {
                    if let Ok(job) = host.sender.lock().map_err(lock)?.job(id) {
                        row["state"] = serde_json::to_value(job.state)?;
                    }
                }
                rows.push(row);
            }
            Ok(json!(rows))
        }
        Command::Children {
            source,
            directory,
            offset,
            receiver,
            descending,
        } => {
            let page = index.children_sorted(&source, &directory, offset, &receiver, descending)?;
            let mut value = serde_json::to_value(page)?;
            for child in value["rows"].as_array_mut().unwrap() {
                if let Some(id) = child["entry"]["job_id"].as_i64() {
                    if let Ok(job) = host.sender.lock().map_err(lock)?.job(id) {
                        child["entry"]["state"] = serde_json::to_value(job.state)?;
                    }
                }
            }
            Ok(value)
        }
        Command::PreviewEntry {
            source,
            job,
            source_id,
        } => Ok(serde_json::to_value(
            index.preview_entry(&source, job, &source_id)?,
        )?),
        Command::Entry { source, relative } => {
            Ok(serde_json::to_value(index.entry(&source, &relative)?)?)
        }
        Command::Forget { source } => {
            index.forget(&source)?;
            Ok(json!({}))
        }
        Command::Prepare {
            source,
            name,
            root,
            relative,
            source_id,
            revision: expected,
            receiver,
            metadata,
            paired,
            trip_override,
        } => {
            let validated = prepare_validate(
                host,
                index,
                &source,
                &root,
                &relative,
                &source_id,
                &expected,
                &receiver,
                paired,
            )?;
            let outcome = prepare_execute(
                host,
                &source,
                name,
                &receiver,
                metadata,
                trip_override,
                &validated,
            )?;
            prepare_commit(index, &source, &receiver, &validated, outcome)
        }
        Command::LegacyHistoryStatus => Ok(serde_json::to_value(crate::legacy_history::status(
            &host.legacy_history_path(),
        )?)?),
        Command::ImportLegacyHistory { path } => Ok(serde_json::to_value(
            crate::legacy_history::import_from_path(&host.legacy_history_path(), &path)?,
        )?),
        Command::ExportLegacyHistory { path } => Ok(serde_json::to_value(
            crate::legacy_history::export_to_path(&host.legacy_history_path(), &path)?,
        )?),
        Command::EnqueueFiles { receiver, paths } => Ok(serde_json::to_value(
            enqueue_dropped_files(host, &receiver, &paths)?,
        )?),
        Command::CompressionStatus => {
            let pending = load_pending_drops(&host.pending_drops_path()).len();
            Ok(serde_json::to_value(
                crate::video_compress::status_snapshot(&host.compression_failures_path(), pending),
            )?)
        }
        Command::DrainPendingDrops { receiver } => Ok(serde_json::to_value(
            drain_pending_drops(host, &receiver)?,
        )?),
        Command::DismissCompressionFailure { path } => Ok(serde_json::to_value(
            crate::video_compress::dismiss_failure(&host.compression_failures_path(), &path)?,
        )?),
        Command::ClearCompressionFailures => {
            crate::video_compress::clear_failures(&host.compression_failures_path())?;
            Ok(json!({ "cleared": true }))
        }
        Command::RetryCompressionFailure { receiver, path } => {
            let failures_file = host.compression_failures_path();
            let existing = crate::video_compress::load_failures(&failures_file)
                .into_iter()
                .find(|item| item.path == path);
            let _ = crate::video_compress::dismiss_failure(&failures_file, &path)?;
            if let Some(entry) = existing {
                if let (Some(folder_source), Some(relative_path)) =
                    (entry.folder_source, entry.relative_path)
                {
                    index.retry_entry(&folder_source, &relative_path)?;
                    return Ok(json!({
                        "retried": true,
                        "mode": "folder",
                        "folder_source": folder_source,
                        "relative_path": relative_path
                    }));
                }
            }
            let summary = enqueue_dropped_files(host, &receiver, &[PathBuf::from(&path)])?;
            Ok(json!({
                "retried": true,
                "mode": "drop",
                "summary": summary
            }))
        }
    }
}

struct ValidatedPrepare {
    source_id: String,
    combined: String,
    candidate_media_type: String,
    originals: Vec<(String, String)>,
    expected_source_ids: Vec<String>,
    paths: Vec<PathBuf>,
    repeat_job: Option<i64>,
}

enum PrepareOutcome {
    Enqueued(i64),
    SkippedKnownBackup,
    CompressionFailed(crate::video_compress::CompressionFailure),
}

#[allow(clippy::too_many_arguments)]
fn prepare_validate(
    host: &SenderHost,
    index: &Index,
    source: &str,
    root: &Path,
    relative: &str,
    source_id: &str,
    expected: &str,
    receiver: &str,
    paired: Option<(String, String)>,
) -> Result<ValidatedPrepare> {
    if host.sender.lock().map_err(lock)?.execution_blocked(now())? {
        return Err(Error::Cancelled);
    }
    // Identity/revision must come from this index, never a caller-forged asset ID.
    let candidate = index.entry(source, relative)?;
    if candidate.source_id != source_id || candidate.revision != expected {
        return Err(Error::Conflict("folder candidate changed".into()));
    }
    let mut originals = vec![(relative.to_owned(), expected.to_owned())];
    if let Some(pair) = paired {
        originals.push(pair);
    }
    let mut expected_source_ids = Vec::with_capacity(originals.len());
    for (p, r) in &originals {
        let entry = index.entry(source, p)?;
        if !index.eligible(source, p, r)? {
            return Err(Error::Conflict("folder file excluded".into()));
        }
        if entry.revision != *r
            || !index.stable(
                source,
                p,
                backupduck_folder_source::millis(SystemTime::now()),
            )?
        {
            return Err(Error::Conflict("folder source settling".into()));
        }
        expected_source_ids.push(entry.source_id);
    }
    let paths: Vec<_> = originals
        .iter()
        .map(|(p, _)| resolve(root, p))
        .collect::<Result<_>>()?;
    for (i, path) in paths.iter().enumerate() {
        if revision(path)? != originals[i].1
            || backupduck_folder_source::current_source_id(source, path, &originals[i].0)?
                != expected_source_ids[i]
        {
            return Err(Error::Conflict("folder source replaced".into()));
        }
    }
    let combined = if originals.len() == 2 {
        format!("{}|{}", expected, originals[1].1)
    } else {
        expected.to_owned()
    };
    let repeat_job = originals
        .iter()
        .map(|(path, rev)| index.selected_repeat_job(source, path, rev, receiver))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .next();

    Ok(ValidatedPrepare {
        source_id: source_id.to_owned(),
        combined,
        candidate_media_type: candidate.media_type,
        originals,
        expected_source_ids,
        paths,
        repeat_job,
    })
}

fn prepare_execute(
    host: &SenderHost,
    source: &str,
    name: String,
    receiver: &str,
    mut metadata: BTreeMap<String, String>,
    trip_override: bool,
    v: &ValidatedPrepare,
) -> Result<PrepareOutcome> {
    let require_access = || -> Result<()> {
        if host.sender.lock().map_err(lock)?.execution_blocked(now())? {
            return Err(Error::Cancelled);
        }
        Ok(())
    };
    require_access()?;

    // Dedup BEFORE checking export allowance or compressing >10 GB videos!
    let states = host
        .sender
        .lock()
        .map_err(lock)?
        .source_states(receiver, &[(v.source_id.clone(), v.combined.clone())])?;
    let latest = host
        .sender
        .lock()
        .map_err(lock)?
        .source_job_id(receiver, &v.source_id, &v.combined)?;
    let repeat = v.repeat_job.is_some()
        && v.repeat_job == latest
        && states
            .get(&v.source_id)
            .is_some_and(|state| state == "received");
    if repeat {
        metadata.insert(
            "backupduck_rebackup_id".into(),
            format!("folder:{}:{}", v.source_id, v.repeat_job.unwrap()),
        );
    }
    if !repeat
        && !trip_override
        && !crate::legacy_history::has_trip_override(&metadata)
        && !states.contains_key(&v.source_id)
        && crate::legacy_history::matches_known_backup(
            &host.legacy_history_path(),
            &host.pixel_ledger_path(),
            &v.paths[0],
        )?
    {
        return Ok(PrepareOutcome::SkippedKnownBackup);
    }

    if states.contains_key(&v.source_id) && !repeat {
        let existing_id = host
            .sender
            .lock()
            .map_err(lock)?
            .source_job_id(receiver, &v.source_id, &v.combined)?
            .ok_or(Error::NotFound)?;
        return Ok(PrepareOutcome::Enqueued(existing_id));
    }

    // Determine per-file compression need and required staging allowance.
    let mut plan: Vec<(PathBuf, String, u64, bool)> = Vec::with_capacity(v.paths.len());
    let mut required_bytes = 0u64;
    for path in &v.paths {
        let mime = backupduck_folder_source::media_type(path)
            .ok_or(Error::Unsupported("folder media".into()))?
            .to_owned();
        let orig_bytes = fs::metadata(path)?.len();
        let needs_compress = crate::video_compress::needs_compression(&mime, orig_bytes);
        required_bytes = required_bytes.saturating_add(if needs_compress {
            crate::video_compress::COMPRESSION_ALLOWANCE_BYTES
        } else {
            orig_bytes
        });
        plan.push((path.clone(), mime, orig_bytes, needs_compress));
    }

    let mut storage = host.storage_status()?;
    let mut allowance = storage["export_allowance"].as_u64().unwrap_or(0);
    if required_bytes > allowance {
        let _ = host.reclaim_received();
        storage = host.storage_status()?;
        allowance = storage["export_allowance"].as_u64().unwrap_or(0);
    }
    if required_bytes > allowance {
        let free_bytes = storage["free_bytes"].as_u64().unwrap_or(0);
        if let Some((path, _, orig_bytes, _)) = plan.iter().find(|(_, _, _, nc)| *nc) {
            if free_bytes < crate::video_compress::COMPRESSION_ALLOWANCE_BYTES + (512 << 20) {
                let filename = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("video")
                    .to_owned();
                let failure = crate::video_compress::CompressionFailure {
                    path: path.to_string_lossy().into_owned(),
                    filename,
                    size_bytes: *orig_bytes,
                    reason: "Not enough free disk space to compress below 10 GB".into(),
                    detected_at_ms: crate::video_compress::now_ms(),
                    source_id: Some(v.source_id.clone()),
                    folder_source: Some(source.to_owned()),
                    relative_path: Some(v.originals[0].0.clone()),
                };
                let _ = crate::video_compress::record_failure(
                    &host.compression_failures_path(),
                    failure.clone(),
                );
                return Ok(PrepareOutcome::CompressionFailed(failure));
            }
        }
        return Err(Error::Capacity);
    }

    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| Error::Storage("random source".into()))?;
    let folder = host.export_root.join(digest(&random));
    fs::create_dir_all(&folder)?;
    let failures_file = host.compression_failures_path();

    let result = (|| -> Result<PrepareOutcome> {
        let mut resources = Vec::new();
        for (i, (path, mime, orig_bytes, needs_compress)) in plan.into_iter().enumerate() {
            require_access()?;
            if revision(&path)? != v.originals[i].1 {
                return Err(Error::Conflict("folder source changed".into()));
            }
            let orig_filename = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or(Error::Invalid("folder filename".into()))?
                .to_owned();
            let (out_filename, out_mime, output) = if needs_compress {
                let target_name = crate::video_compress::compressed_filename(&orig_filename);
                let out_path = folder.join(format!("{i}-{target_name}"));
                match crate::video_compress::compress_video_to_limit(
                    &path,
                    &out_path,
                    &orig_filename,
                ) {
                    Ok(_) => {
                        let _ = crate::video_compress::dismiss_failure(
                            &failures_file,
                            &path.to_string_lossy(),
                        );
                        metadata.insert("compressed_from_bytes".into(), orig_bytes.to_string());
                        (target_name, "video/mp4".to_owned(), out_path)
                    }
                    Err(err) => {
                        let failure = crate::video_compress::CompressionFailure {
                            path: path.to_string_lossy().into_owned(),
                            filename: orig_filename,
                            size_bytes: orig_bytes,
                            reason: err.to_string(),
                            detected_at_ms: crate::video_compress::now_ms(),
                            source_id: Some(v.source_id.clone()),
                            folder_source: Some(source.to_owned()),
                            relative_path: Some(v.originals[i].0.clone()),
                        };
                        let _ = crate::video_compress::record_failure(
                            &failures_file,
                            failure.clone(),
                        );
                        return Ok(PrepareOutcome::CompressionFailed(failure));
                    }
                }
            } else {
                let out_path = folder.join(format!("{i}-{orig_filename}"));
                stage_file(&path, &out_path)?;
                (orig_filename, mime, out_path)
            };

            require_access()?;
            if revision(&path)? != v.originals[i].1
                || backupduck_folder_source::current_source_id(source, &path, &v.originals[i].0)?
                    != v.expected_source_ids[i]
                || (!needs_compress && fs::metadata(&output)?.len() != fs::metadata(&path)?.len())
            {
                return Err(Error::Conflict("folder source changed during copy".into()));
            }
            resources.push(ExportedResource {
                role: if i > 0 {
                    ResourceRole::PairedVideo
                } else if v.candidate_media_type.starts_with("video/") {
                    ResourceRole::Video
                } else {
                    ResourceRole::Photo
                },
                filename: out_filename,
                media_type: out_mime,
                path: output,
            });
        }
        metadata.insert("source_type".into(), "folder".into());
        metadata.insert("source_name".into(), name);
        metadata.insert("source_ref".into(), source.to_owned());
        let kind = if v.originals.len() == 2 {
            AssetKind::Motion
        } else if v.candidate_media_type.starts_with("video/") {
            AssetKind::Video
        } else {
            AssetKind::Photo
        };
        require_access()?;
        let (asset, files) = manifest(
            v.source_id.clone(),
            v.combined.clone(),
            kind,
            metadata,
            resources,
        )?;
        // Fence the final handoff under the same lock as access updates.
        let job = host.enqueue_prepared_with_gate(receiver, asset, files, None, true)?;
        if let Ok(maintenance) = host.maintenance.lock() {
            let _ = maintenance.log("transfer_queued", Some(job.id), None);
        }
        Ok(PrepareOutcome::Enqueued(job.id))
    })();

    match result {
        Ok(PrepareOutcome::Enqueued(id)) => Ok(PrepareOutcome::Enqueued(id)),
        Ok(other) => {
            let _ = fs::remove_dir_all(&folder);
            Ok(other)
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&folder);
            Err(e)
        }
    }
}

fn prepare_commit(
    index: &mut Index,
    source: &str,
    receiver: &str,
    v: &ValidatedPrepare,
    outcome: PrepareOutcome,
) -> Result<Value> {
    match outcome {
        PrepareOutcome::SkippedKnownBackup => {
            for (p, r) in &v.originals {
                index.mark(source, p, receiver, r, 0)?;
            }
            Ok(json!({ "skipped": true, "reason": "known_backup" }))
        }
        PrepareOutcome::CompressionFailed(failure) => {
            for (p, r) in &v.originals {
                let _ = index.ignore(source, p, r);
            }
            Ok(json!({
                "skipped": true,
                "reason": "compression_failed",
                "failure": failure
            }))
        }
        PrepareOutcome::Enqueued(job_id) => {
            for (p, r) in &v.originals {
                index.mark(source, p, receiver, r, job_id)?;
            }
            Ok(json!({}))
        }
    }
}

/// Consent uses the exact indexed revision and current receiver job, including
/// paired originals whose queue revision represents both files.
fn selected_repeat_sources(
    index: &Index,
    queue: &backupduck_sender::Sender,
    source: &str,
    receiver: &str,
    selections: &[(String, String)],
) -> Result<BTreeMap<String, (String, i64)>> {
    if selections.len() > 400 || receiver.is_empty() {
        return Err(Error::Invalid("folder selection".into()));
    }
    let mut repeats = BTreeMap::new();
    for (relative, revision) in selections {
        let entry = index.entry(source, relative)?;
        if entry.revision != *revision {
            return Err(Error::Conflict("folder selection changed".into()));
        }
        if index
            .selected_repeat_job(source, relative, revision, receiver)?
            .is_some()
        {
            continue;
        }
        let Some(id) = index
            .job_id(source, relative, receiver)?
            .filter(|id| *id > 0)
        else {
            continue;
        };
        let job = queue.job(id)?;
        if job.receiver_id == receiver
            && job.state == backupduck_sender::JobState::Received
            && job.processing == Some(ProcessingState::Complete)
            && queue.source_job_id(receiver, &job.asset.source_id, &job.asset.revision)? == Some(id)
        {
            repeats.insert(entry.source_id, (relative.clone(), id));
        }
    }
    Ok(repeats)
}

/// A verified receipt is still saving until the receiver confirms Photos publication.
fn folder_observation(queue: &backupduck_sender::Sender, id: i64) -> Result<Observation> {
    let Some(job) = queue.job_observation(id)? else {
        return Ok(Observation::default());
    };
    let state = if job.state == backupduck_sender::JobState::Failed
        || job.processing == Some(ProcessingState::Failed)
    {
        "needs_you"
    } else if job.state == backupduck_sender::JobState::Received
        && job.processing == Some(ProcessingState::Complete)
    {
        "saved"
    } else if job.state == backupduck_sender::JobState::Received {
        "saving"
    } else {
        "sending"
    };
    Ok(Observation {
        state: state.into(),
        saved_at_ms: job.published_at_ms,
    })
}


#[derive(Debug, Default, Serialize)]
pub struct EnqueueFilesSummary {
    pub queued_count: usize,
    pub already_backed_up_count: usize,
    pub skipped_count: usize,
    pub deferred_capacity_count: usize,
    pub compression_failed_count: usize,
    pub pending_drop_count: usize,
    pub queued_job_ids: Vec<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct PendingDrop {
    receiver: String,
    path: String,
    filename: String,
    added_at_ms: u64,
}

static PENDING_DROPS_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();

fn load_pending_drops_unlocked(file: &Path) -> Vec<PendingDrop> {
    let Ok(bytes) = fs::read(file) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn write_pending_drops_unlocked(file: &Path, items: &[PendingDrop]) -> Result<()> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = file.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(items)?)?;
    fs::rename(&tmp, file)?;
    Ok(())
}

fn load_pending_drops(file: &Path) -> Vec<PendingDrop> {
    let lock = PENDING_DROPS_LOCK.get_or_init(|| Mutex::new(()));
    let _g = lock.lock();
    load_pending_drops_unlocked(file)
}

fn add_pending_drop(file: &Path, receiver: &str, target: &Path) -> Result<()> {
    let lock = PENDING_DROPS_LOCK.get_or_init(|| Mutex::new(()));
    let _g = lock.lock().map_err(|_| Error::Storage("pending drops lock".into()))?;
    let path_str = target.to_string_lossy().into_owned();
    let filename = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_owned();
    let mut items = load_pending_drops_unlocked(file);
    if !items
        .iter()
        .any(|i| i.receiver == receiver && i.path == path_str)
    {
        items.push(PendingDrop {
            receiver: receiver.to_owned(),
            path: path_str,
            filename,
            added_at_ms: crate::video_compress::now_ms(),
        });
        write_pending_drops_unlocked(file, &items)?;
    }
    Ok(())
}

fn remove_pending_drop(file: &Path, receiver: &str, target_path: &str) -> Result<()> {
    let lock = PENDING_DROPS_LOCK.get_or_init(|| Mutex::new(()));
    let _g = lock.lock().map_err(|_| Error::Storage("pending drops lock".into()))?;
    let mut items = load_pending_drops_unlocked(file);
    let before = items.len();
    items.retain(|i| !(i.receiver == receiver && i.path == target_path));
    if items.len() != before {
        write_pending_drops_unlocked(file, &items)?;
    }
    Ok(())
}

fn pending_drops_for_receiver(file: &Path, receiver: &str) -> Vec<PendingDrop> {
    load_pending_drops(file)
        .into_iter()
        .filter(|i| i.receiver == receiver)
        .collect()
}

fn drain_pending_drops(host: &SenderHost, receiver: &str) -> Result<EnqueueFilesSummary> {
    let pending_file = host.pending_drops_path();
    let items = pending_drops_for_receiver(&pending_file, receiver);
    if items.is_empty() {
        return Ok(EnqueueFilesSummary::default());
    }
    let mut existing = Vec::new();
    for item in items {
        let p = PathBuf::from(&item.path);
        if p.is_file() {
            existing.push(p);
        } else {
            let _ = remove_pending_drop(&pending_file, receiver, &item.path);
        }
    }
    if existing.is_empty() {
        return Ok(EnqueueFilesSummary::default());
    }
    enqueue_dropped_files(host, receiver, &existing)
}

fn drop_source_id(path: &Path) -> Result<String> {
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path)?;
        if meta.ino() != 0 {
            format!("{}:{}", meta.dev(), meta.ino())
        } else {
            path.canonicalize()?.to_string_lossy().into_owned()
        }
    };
    #[cfg(not(unix))]
    let identity = path.canonicalize()?.to_string_lossy().into_owned();
    Ok(format!("drop:{}", digest(identity.as_bytes())))
}

fn collect_dropped_files(paths: &[PathBuf]) -> (Vec<(PathBuf, String, String)>, usize) {
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut skipped = 0usize;

    for input in paths {
        let Ok(sym) = fs::symlink_metadata(input) else {
            skipped += 1;
            continue;
        };
        if sym.file_type().is_symlink() {
            skipped += 1;
            continue;
        }
        if sym.is_file() {
            let Some(name) = input.file_name().and_then(|s| s.to_str()) else {
                skipped += 1;
                continue;
            };
            if name.starts_with('.')
                || sym.len() == 0
                || backupduck_folder_source::media_type(input).is_none()
            {
                skipped += 1;
                continue;
            }
            let Ok(canonical) = input.canonicalize() else {
                skipped += 1;
                continue;
            };
            if !seen.insert(canonical.clone()) {
                continue;
            }
            let source_name = canonical
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Dropped Files")
                .to_owned();
            candidates.push((canonical, source_name, name.to_owned()));
        } else if sym.is_dir() {
            let Ok(root) = input.canonicalize() else {
                skipped += 1;
                continue;
            };
            let dir_name = root
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Dropped Files")
                .to_owned();
            #[cfg(unix)]
            let root_dev = {
                use std::os::unix::fs::MetadataExt;
                fs::metadata(&root).ok().map(|m| m.dev())
            };
            let mut stack = vec![root.clone()];
            while let Some(dir) = stack.pop() {
                let Ok(read_dir) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in read_dir.flatten() {
                    let name_os = entry.file_name();
                    let name_lossy = name_os.to_string_lossy();
                    if name_lossy.starts_with('.') {
                        continue;
                    }
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() {
                        continue;
                    }
                    let path = entry.path();
                    if ft.is_dir() {
                        #[cfg(unix)]
                        if let Some(expected_dev) = root_dev {
                            use std::os::unix::fs::MetadataExt;
                            if entry.metadata().ok().map(|m| m.dev()) != Some(expected_dev) {
                                continue;
                            }
                        }
                        stack.push(path);
                    } else if ft.is_file() {
                        let Ok(meta) = entry.metadata() else {
                            skipped += 1;
                            continue;
                        };
                        if meta.len() == 0
                            || backupduck_folder_source::media_type(&path).is_none()
                        {
                            skipped += 1;
                            continue;
                        }
                        let Ok(canonical) = path.canonicalize() else {
                            skipped += 1;
                            continue;
                        };
                        if !seen.insert(canonical.clone()) {
                            continue;
                        }
                        let Ok(rel) = canonical.strip_prefix(&root) else {
                            skipped += 1;
                            continue;
                        };
                        let Some(relative_path) = rel
                            .components()
                            .map(|c| c.as_os_str().to_str())
                            .collect::<Option<Vec<_>>>()
                            .map(|parts| parts.join("/"))
                        else {
                            skipped += 1;
                            continue;
                        };
                        candidates.push((canonical, dir_name.clone(), relative_path));
                    }
                }
            }
        } else {
            skipped += 1;
        }
    }

    candidates.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
    (candidates, skipped)
}

fn enqueue_dropped_files(
    host: &SenderHost,
    receiver: &str,
    paths: &[PathBuf],
) -> Result<EnqueueFilesSummary> {
    if receiver.is_empty() || receiver.len() > 256 || receiver.chars().any(char::is_control) {
        return Err(Error::Invalid("receiver".into()));
    }
    let require_access = || -> Result<()> {
        if host.sender.lock().map_err(lock)?.execution_blocked(now())? {
            return Err(Error::Cancelled);
        }
        Ok(())
    };
    require_access()?;

    let (candidates, mut skipped_count) = collect_dropped_files(paths);
    let pending_file = host.pending_drops_path();
    let mut summary = EnqueueFilesSummary {
        skipped_count,
        ..EnqueueFilesSummary::default()
    };

    for (path, source_name, relative_path) in candidates {
        require_access()?;
        let Ok(meta) = fs::metadata(&path) else {
            skipped_count += 1;
            continue;
        };
        let bytes = meta.len();
        if bytes == 0 {
            skipped_count += 1;
            continue;
        }
        let Some(mime) = backupduck_folder_source::media_type(&path) else {
            skipped_count += 1;
            continue;
        };
        let Some(filename) = path
            .file_name()
            .and_then(|s| s.to_str())
            .map(ToOwned::to_owned)
        else {
            skipped_count += 1;
            continue;
        };
        let rev = revision(&path)?;
        let source_id = drop_source_id(&path)?;

        let states = host
            .sender
            .lock()
            .map_err(lock)?
            .source_states(receiver, &[(source_id.clone(), rev.clone())])?;
        let path_str = path.to_string_lossy().into_owned();
        if matches!(
            states.get(&source_id).map(String::as_str),
            Some("received" | "queued" | "running" | "waiting")
        ) {
            let _ = remove_pending_drop(&pending_file, receiver, &path_str);
            summary.already_backed_up_count += 1;
            continue;
        }

        if crate::legacy_history::matches_known_backup(
            &host.legacy_history_path(),
            &host.pixel_ledger_path(),
            &path,
        )? {
            let _ = remove_pending_drop(&pending_file, receiver, &path_str);
            summary.already_backed_up_count += 1;
            continue;
        }

        let needs_compress = crate::video_compress::needs_compression(mime, bytes);
        let required_bytes = if needs_compress {
            crate::video_compress::COMPRESSION_ALLOWANCE_BYTES
        } else {
            bytes
        };
        let failures_file = host.compression_failures_path();

        let mut storage = host.storage_status()?;
        let mut allowance = storage["export_allowance"].as_u64().unwrap_or(0);
        if required_bytes > allowance {
            let _ = host.reclaim_received();
            storage = host.storage_status()?;
            allowance = storage["export_allowance"].as_u64().unwrap_or(0);
        }
        if required_bytes > allowance {
            let free_bytes = storage["free_bytes"].as_u64().unwrap_or(0);
            if needs_compress
                && free_bytes < crate::video_compress::COMPRESSION_ALLOWANCE_BYTES + (512 << 20)
            {
                let _ = crate::video_compress::record_failure(
                    &failures_file,
                    crate::video_compress::CompressionFailure {
                        path: path.to_string_lossy().into_owned(),
                        filename,
                        size_bytes: bytes,
                        reason: "Not enough free disk space to compress below 10 GB".into(),
                        detected_at_ms: crate::video_compress::now_ms(),
                        source_id: Some(source_id),
                        folder_source: None,
                        relative_path: None,
                    },
                );
                let _ = remove_pending_drop(&pending_file, receiver, &path_str);
                summary.compression_failed_count += 1;
            } else {
                let _ = add_pending_drop(&pending_file, receiver, &path);
                summary.deferred_capacity_count += 1;
            }
            continue;
        }

        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|_| Error::Storage("random source".into()))?;
        let folder = host.export_root.join(digest(&random));
        fs::create_dir_all(&folder)?;
        enum DropStageOutcome {
            Queued(i64),
            CompressionFailed,
        }
        let staged = (|| -> Result<DropStageOutcome> {
            require_access()?;
            let (out_filename, out_mime, output) = if needs_compress {
                let target_name = crate::video_compress::compressed_filename(&filename);
                let out_path = folder.join(format!("0-{target_name}"));
                match crate::video_compress::compress_video_to_limit(&path, &out_path, &filename) {
                    Ok(_) => {
                        let _ = crate::video_compress::dismiss_failure(
                            &failures_file,
                            &path.to_string_lossy(),
                        );
                        (target_name, "video/mp4".to_owned(), out_path)
                    }
                    Err(err) => {
                        let _ = crate::video_compress::record_failure(
                            &failures_file,
                            crate::video_compress::CompressionFailure {
                                path: path.to_string_lossy().into_owned(),
                                filename,
                                size_bytes: bytes,
                                reason: err.to_string(),
                                detected_at_ms: crate::video_compress::now_ms(),
                                source_id: Some(source_id),
                                folder_source: None,
                                relative_path: None,
                            },
                        );
                        return Ok(DropStageOutcome::CompressionFailed);
                    }
                }
            } else {
                let out_path = folder.join(format!("0-{filename}"));
                stage_file(&path, &out_path)?;
                (filename, mime.to_owned(), out_path)
            };
            require_access()?;
            if revision(&path)? != rev
                || (!needs_compress && fs::metadata(&output)?.len() != bytes)
            {
                return Err(Error::Conflict("dropped file changed during copy".into()));
            }
            let is_video = out_mime.starts_with("video/");
            let resource = ExportedResource {
                role: if is_video {
                    ResourceRole::Video
                } else {
                    ResourceRole::Photo
                },
                filename: out_filename,
                media_type: out_mime,
                path: output,
            };
            let mut metadata = BTreeMap::new();
            metadata.insert("source_type".into(), "drop".into());
            metadata.insert("source_name".into(), source_name);
            metadata.insert("relative_path".into(), relative_path);
            metadata.insert("source_path".into(), path.to_string_lossy().into_owned());
            if needs_compress {
                metadata.insert("compressed_from_bytes".into(), bytes.to_string());
            }
            let modified_ms = backupduck_folder_source::millis(
                meta.modified().unwrap_or(std::time::UNIX_EPOCH),
            );
            metadata.insert("created_at_ms".into(), modified_ms.to_string());
            metadata.insert("date_source".into(), "file_modified".into());
            let kind = if is_video {
                AssetKind::Video
            } else {
                AssetKind::Photo
            };
            require_access()?;
            let (asset, files) = manifest(source_id, rev, kind, metadata, vec![resource])?;
            let job = host.enqueue_prepared_with_gate(receiver, asset, files, None, true)?;
            if let Ok(maintenance) = host.maintenance.lock() {
                let _ = maintenance.log("transfer_queued", Some(job.id), None);
            }
            Ok(DropStageOutcome::Queued(job.id))
        })();

        match staged {
            Ok(DropStageOutcome::Queued(job_id)) => {
                let _ = remove_pending_drop(&pending_file, receiver, &path_str);
                summary.queued_count += 1;
                summary.queued_job_ids.push(job_id);
            }
            Ok(DropStageOutcome::CompressionFailed) => {
                let _ = fs::remove_dir_all(&folder);
                let _ = remove_pending_drop(&pending_file, receiver, &path_str);
                summary.compression_failed_count += 1;
            }
            Err(Error::Conflict(_)) => {
                let _ = fs::remove_dir_all(&folder);
                skipped_count += 1;
            }
            Err(err) => {
                let _ = fs::remove_dir_all(&folder);
                return Err(err);
            }
        }
    }

    summary.skipped_count = skipped_count;
    summary.pending_drop_count = pending_drops_for_receiver(&pending_file, receiver).len();
    Ok(summary)
}


/// Stage a source file into the export area. On macOS the same-volume APFS
/// case uses a copy-on-write clonefile snapshot: it is effectively instant,
/// writes no data blocks and shares storage with the source, while still
/// freezing the staged bytes at that moment (later edits to the source do not
/// change the staged copy). Any failure (cross-volume EXDEV for SD cards or
/// external drives, ENOTSUP, EINVAL, ...) falls back transparently to the
/// regular byte copy. The staged file keeps its logical length either way, so
/// the staging cache budget accounting (directory_bytes over export_root)
/// is unchanged.
fn stage_file(src: &Path, dst: &Path) -> std::io::Result<u64> {
    #[cfg(target_os = "macos")]
    {
        if try_clone_file(src, dst) {
            return Ok(fs::metadata(dst)?.len());
        }
    }
    fs::copy(src, dst)
}

#[cfg(target_os = "macos")]
fn try_clone_file(src: &Path, dst: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn clonefile(
            src: *const std::os::raw::c_char,
            dst: *const std::os::raw::c_char,
            flags: u32,
        ) -> std::os::raw::c_int;
    }
    let (Ok(s), Ok(d)) = (
        CString::new(src.as_os_str().as_bytes()),
        CString::new(dst.as_os_str().as_bytes()),
    ) else {
        return false;
    };
    // clonefile fails with EEXIST when dst exists; staging names are fresh,
    // so refuse rather than replace anything.
    if fs::symlink_metadata(dst).is_ok() {
        return false;
    }
    // flags = 0 follows a symlinked source exactly like fs::copy does.
    let rc = unsafe { clonefile(s.as_ptr(), d.as_ptr(), 0) };
    rc == 0 && fs::symlink_metadata(dst).map(|m| m.is_file()).unwrap_or(false)
}

#[cfg(test)]
#[path = "folders_tests.rs"]
mod tests;
