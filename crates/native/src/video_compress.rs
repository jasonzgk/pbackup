//! Automatic macOS hardware HEVC compression for >10 GB videos (Google Photos cap)
//! plus persistent compression-failure tracking.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

/// Google Photos single-video upload cap (10 GB decimal).
pub const MAX_VIDEO_BYTES: u64 = 10_000_000_000;
/// Target compressed size (~9.50 GB) to safely clear the 10 GB cap with maximum quality.
pub const TARGET_VIDEO_BYTES: u64 = 9_500_000_000;
/// Export cache space reserved for a compressed output file (10 GB).
pub const COMPRESSION_ALLOWANCE_BYTES: u64 = 10_000_000_000;

const CONTAINER_OVERHEAD_RATIO: f64 = 0.005;
const MIN_VIDEO_BITRATE_BPS: u64 = 500_000;
const MAX_VIDEO_BITRATE_BPS: u64 = 150_000_000;
const DEFAULT_AUDIO_BITRATE_BPS: u64 = 256_000;
const RETRY_BITRATE_FACTOR: f64 = 0.85;

static ACTIVE_COMPRESSION: OnceLock<Mutex<Option<ActiveCompressionState>>> = OnceLock::new();
static FAILURES_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveCompressionState {
    pub filename: String,
    pub source_path: String,
    pub percent: Option<u8>,
    pub attempt: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompressionStatusResponse {
    pub active: bool,
    pub filename: Option<String>,
    pub source_path: Option<String>,
    pub percent: Option<u8>,
    pub attempt: u8,
    pub failures: Vec<CompressionFailure>,
    #[serde(default)]
    pub pending_drop_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompressionFailure {
    pub path: String,
    pub filename: String,
    pub size_bytes: u64,
    pub reason: String,
    pub detected_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoProbe {
    pub duration_secs: f64,
    pub audio_bps: u64,
    pub has_audio: bool,
    pub pix_fmt: Option<String>,
    pub color_range: Option<String>,
    pub color_primaries: Option<String>,
    pub color_trc: Option<String>,
    pub colorspace: Option<String>,
}

impl VideoProbe {
    pub fn is_10bit(&self) -> bool {
        let Some(fmt) = self.pix_fmt.as_deref() else {
            return false;
        };
        let lower = fmt.to_ascii_lowercase();
        lower.contains("10le")
            || lower.contains("10be")
            || lower.contains("p010")
            || lower.contains("p210")
            || lower.contains("10bit")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompressionResult {
    pub output_bytes: u64,
    pub video_bps: u64,
    pub is_10bit: bool,
    pub attempts: u8,
}

/// Returns true iff the media is a video strictly larger than Google Photos' 10 GB cap.
pub fn needs_compression(mime: &str, size_bytes: u64) -> bool {
    mime.starts_with("video/") && size_bytes > MAX_VIDEO_BYTES
}

/// Keeps .mp4/.MP4 names intact and rewrites other containers (e.g. .MOV) to .mp4.
pub fn compressed_filename(original_filename: &str) -> String {
    let path = Path::new(original_filename);
    if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
        if ext.eq_ignore_ascii_case("mp4") {
            return original_filename.to_owned();
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            if !stem.is_empty() {
                return format!("{stem}.mp4");
            }
        }
    }
    format!("{original_filename}.mp4")
}

/// Computes target HEVC video bitrate (bps) to land near target_bytes after
/// container overhead (~0.5%) and audio stream bitrate.
pub fn compute_target_video_bitrate_bps(
    duration_secs: f64,
    audio_bps: u64,
    target_bytes: u64,
) -> Result<u64> {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err(Error::Invalid("Invalid video duration".into()));
    }
    if target_bytes == 0 {
        return Err(Error::Invalid("Invalid target size".into()));
    }
    let usable_bytes = (target_bytes as f64) * (1.0 - CONTAINER_OVERHEAD_RATIO);
    let total_bps = (usable_bytes * 8.0) / duration_secs;
    let video_bps = (total_bps - (audio_bps as f64))
        .round()
        .clamp(MIN_VIDEO_BITRATE_BPS as f64, MAX_VIDEO_BITRATE_BPS as f64);
    Ok(video_bps as u64)
}

/// Scales the bitrate down to 85% for a single retry if pass 1 exceeded 10 GB.
pub fn retry_bitrate_bps(previous_bps: u64) -> u64 {
    ((previous_bps as f64) * RETRY_BITRATE_FACTOR)
        .round()
        .clamp(MIN_VIDEO_BITRATE_BPS as f64, MAX_VIDEO_BITRATE_BPS as f64) as u64
}

pub fn find_binary(name: &str) -> Option<PathBuf> {
    let fixed = [
        PathBuf::from("/opt/homebrew/bin").join(name),
        PathBuf::from("/usr/local/bin").join(name),
    ];
    for candidate in fixed {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn clean_color_tag(value: Option<&str>) -> Option<String> {
    let v = value?.trim();
    if v.is_empty() || v.eq_ignore_ascii_case("unknown") || v.eq_ignore_ascii_case("reserved") {
        return None;
    }
    Some(v.to_owned())
}

pub fn parse_ffprobe_json(raw: &str) -> Result<VideoProbe> {
    let parsed: Value =
        serde_json::from_str(raw).map_err(|e| Error::Invalid(format!("ffprobe JSON error: {e}")))?;
    let streams = parsed
        .get("streams")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Invalid("ffprobe missing streams".into()))?;

    let video_stream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(Value::as_str) == Some("video"))
        .ok_or_else(|| Error::Invalid("No video stream found".into()))?;

    let duration_str = parsed
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(Value::as_str)
        .or_else(|| video_stream.get("duration").and_then(Value::as_str))
        .ok_or_else(|| Error::Invalid("Missing video duration".into()))?;
    let duration_secs: f64 = duration_str
        .parse()
        .map_err(|_| Error::Invalid("Unreadable video duration".into()))?;
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err(Error::Invalid("Non-positive video duration".into()));
    }

    let mut has_audio = false;
    let mut audio_bps: u64 = 0;
    for s in streams {
        if s.get("codec_type").and_then(Value::as_str) == Some("audio") {
            has_audio = true;
            let bps = s
                .get("bit_rate")
                .and_then(Value::as_str)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(DEFAULT_AUDIO_BITRATE_BPS);
            audio_bps = audio_bps.saturating_add(bps);
        }
    }

    Ok(VideoProbe {
        duration_secs,
        audio_bps,
        has_audio,
        pix_fmt: video_stream
            .get("pix_fmt")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        color_range: clean_color_tag(video_stream.get("color_range").and_then(Value::as_str)),
        color_primaries: clean_color_tag(
            video_stream.get("color_primaries").and_then(Value::as_str),
        ),
        color_trc: clean_color_tag(video_stream.get("color_transfer").and_then(Value::as_str)),
        colorspace: clean_color_tag(video_stream.get("color_space").and_then(Value::as_str)),
    })
}

pub fn probe_video(ffprobe_bin: &Path, input: &Path) -> Result<VideoProbe> {
    let output = Command::new(ffprobe_bin)
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(input)
        .output()
        .map_err(|e| Error::Storage(format!("Failed to run ffprobe: {e}")))?;
    if !output.status.success() {
        return Err(Error::Invalid("ffprobe could not read video metadata".into()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ffprobe_json(&stdout)
}

pub fn build_ffmpeg_args(
    input: &Path,
    output: &Path,
    probe: &VideoProbe,
    video_bps: u64,
    copy_audio: bool,
) -> Vec<String> {
    let mut args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-nostdin".into(),
        "-progress".into(),
        "pipe:1".into(),
        "-i".into(),
        input.to_string_lossy().into_owned(),
        "-map".into(),
        "0:v:0".into(),
    ];
    if probe.has_audio {
        args.push("-map".into());
        args.push("0:a?".into());
    }
    args.extend([
        "-c:v".into(),
        "hevc_videotoolbox".into(),
        "-constant_bit_rate".into(),
        "1".into(),
        "-b:v".into(),
        video_bps.to_string(),
        "-profile:v".into(),
        if probe.is_10bit() {
            "main10".into()
        } else {
            "main".into()
        },
        "-tag:v".into(),
        "hvc1".into(),
    ]);
    if let Some(ref range) = probe.color_range {
        args.push("-color_range".into());
        args.push(range.clone());
    }
    if let Some(ref primaries) = probe.color_primaries {
        args.push("-color_primaries".into());
        args.push(primaries.clone());
    }
    if let Some(ref trc) = probe.color_trc {
        args.push("-color_trc".into());
        args.push(trc.clone());
    }
    if let Some(ref cs) = probe.colorspace {
        args.push("-colorspace".into());
        args.push(cs.clone());
    }
    if probe.has_audio {
        if copy_audio {
            args.extend(["-c:a".into(), "copy".into()]);
        } else {
            args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "256k".into()]);
        }
    }
    args.extend([
        "-map_metadata".into(),
        "0".into(),
        "-movflags".into(),
        "+faststart".into(),
        output.to_string_lossy().into_owned(),
    ]);
    args
}

struct ActiveGuard;
impl ActiveGuard {
    fn set(state: ActiveCompressionState) -> Self {
        let cell = ACTIVE_COMPRESSION.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = cell.lock() {
            *guard = Some(state);
        }
        Self
    }
    fn update_progress(&self, percent: u8, attempt: u8) {
        let cell = ACTIVE_COMPRESSION.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = cell.lock() {
            if let Some(ref mut s) = *guard {
                s.percent = Some(percent.min(99));
                s.attempt = attempt;
            }
        }
    }
}
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let cell = ACTIVE_COMPRESSION.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = cell.lock() {
            *guard = None;
        }
    }
}

pub fn active_compression() -> Option<ActiveCompressionState> {
    let cell = ACTIVE_COMPRESSION.get_or_init(|| Mutex::new(None));
    cell.lock().ok().and_then(|g| g.clone())
}

fn run_ffmpeg_once(
    ffmpeg_bin: &Path,
    args: &[String],
    duration_secs: f64,
    attempt: u8,
    guard: &ActiveGuard,
) -> Result<()> {
    let mut child = Command::new(ffmpeg_bin)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Storage(format!("Failed to launch ffmpeg: {e}")))?;

    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(std::result::Result::ok) {
            let trimmed = line.trim();
            if let Some(us_str) = trimmed
                .strip_prefix("out_time_us=")
                .or_else(|| trimmed.strip_prefix("out_time_ms="))
            {
                if let Ok(us) = us_str.parse::<i64>() {
                    if us > 0 && duration_secs > 0.0 {
                        let secs = (us as f64) / 1_000_000.0;
                        let pct = ((secs / duration_secs) * 100.0).clamp(0.0, 99.0) as u8;
                        guard.update_progress(pct, attempt);
                    }
                }
            }
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|e| Error::Storage(format!("Failed waiting for ffmpeg: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let snippet = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("ffmpeg encoding failed")
            .trim();
        let short: String = snippet.chars().take(180).collect();
        return Err(Error::Storage(short));
    }
    Ok(())
}

/// Compresses input into output using macOS hardware HEVC (hevc_videotoolbox)
/// targeting ~9.5 GB and strictly verifying < 10_000_000_000 bytes (with one 85% retry).
pub fn compress_video_to_limit(
    input: &Path,
    output: &Path,
    original_filename: &str,
) -> Result<CompressionResult> {
    let ffmpeg_bin = find_binary("ffmpeg")
        .ok_or_else(|| Error::Storage("ffmpeg not found (install via Homebrew)".into()))?;
    let ffprobe_bin = find_binary("ffprobe")
        .ok_or_else(|| Error::Storage("ffprobe not found (install via Homebrew)".into()))?;

    let orig_mtime = fs::metadata(input).ok().and_then(|m| m.modified().ok());
    let probe = probe_video(&ffprobe_bin, input)?;
    let mut video_bps =
        compute_target_video_bitrate_bps(probe.duration_secs, probe.audio_bps, TARGET_VIDEO_BYTES)?;

    let guard = ActiveGuard::set(ActiveCompressionState {
        filename: original_filename.to_owned(),
        source_path: input.to_string_lossy().into_owned(),
        percent: Some(0),
        attempt: 1,
    });

    for attempt in 1..=2u8 {
        let _ = fs::remove_file(output);
        guard.update_progress(0, attempt);

        let args_copy = build_ffmpeg_args(input, output, &probe, video_bps, true);
        let run_res = run_ffmpeg_once(&ffmpeg_bin, &args_copy, probe.duration_secs, attempt, &guard);
        if let Err(copy_err) = run_res {
            let _ = fs::remove_file(output);
            if probe.has_audio {
                // Retry with AAC 256k for non-MP4-compatible audio streams (e.g. PCM).
                let args_aac = build_ffmpeg_args(input, output, &probe, video_bps, false);
                if let Err(aac_err) =
                    run_ffmpeg_once(&ffmpeg_bin, &args_aac, probe.duration_secs, attempt, &guard)
                {
                    let _ = fs::remove_file(output);
                    return Err(aac_err);
                }
            } else {
                return Err(copy_err);
            }
        }

        let out_bytes = fs::metadata(output).map(|m| m.len()).unwrap_or(0);
        if out_bytes > 0 && out_bytes < MAX_VIDEO_BYTES {
            if let Some(mtime) = orig_mtime {
                if let Ok(file) = File::options().write(true).open(output) {
                    let _ = file.set_modified(mtime);
                }
            }
            return Ok(CompressionResult {
                output_bytes: out_bytes,
                video_bps,
                is_10bit: probe.is_10bit(),
                attempts: attempt,
            });
        }

        let _ = fs::remove_file(output);
        if attempt == 1 {
            video_bps = retry_bitrate_bps(video_bps);
        }
    }

    Err(Error::Storage(
        "Compressed video still exceeded 10 GB after retry".into(),
    ))
}

// MARK: - Persistent Failure Store

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn failures_path(app_root: &Path) -> PathBuf {
    app_root.join("compression-failures.json")
}

pub fn load_failures(path: &Path) -> Vec<CompressionFailure> {
    let lock = FAILURES_LOCK.get_or_init(|| Mutex::new(()));
    let _g = lock.lock();
    load_failures_unlocked(path)
}

fn load_failures_unlocked(path: &Path) -> Vec<CompressionFailure> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn write_failures_unlocked(path: &Path, items: &[CompressionFailure]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_vec_pretty(items)?;
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn record_failure(path: &Path, failure: CompressionFailure) -> Result<Vec<CompressionFailure>> {
    let lock = FAILURES_LOCK.get_or_init(|| Mutex::new(()));
    let _g = lock.lock().map_err(|_| Error::Storage("failures lock".into()))?;
    let mut items = load_failures_unlocked(path);
    if let Some(existing) = items.iter_mut().find(|item| item.path == failure.path) {
        *existing = failure;
    } else {
        items.push(failure);
    }
    write_failures_unlocked(path, &items)?;
    Ok(items)
}

pub fn dismiss_failure(path: &Path, target_file_path: &str) -> Result<Vec<CompressionFailure>> {
    let lock = FAILURES_LOCK.get_or_init(|| Mutex::new(()));
    let _g = lock.lock().map_err(|_| Error::Storage("failures lock".into()))?;
    let mut items = load_failures_unlocked(path);
    let before = items.len();
    items.retain(|item| item.path != target_file_path);
    if items.len() != before {
        write_failures_unlocked(path, &items)?;
    }
    Ok(items)
}

pub fn clear_failures(path: &Path) -> Result<()> {
    let lock = FAILURES_LOCK.get_or_init(|| Mutex::new(()));
    let _g = lock.lock().map_err(|_| Error::Storage("failures lock".into()))?;
    write_failures_unlocked(path, &[])
}

pub fn status_snapshot(
    failures_file: &Path,
    pending_drop_count: usize,
) -> CompressionStatusResponse {
    let active = active_compression();
    let failures = load_failures(failures_file);
    CompressionStatusResponse {
        active: active.is_some(),
        filename: active.as_ref().map(|a| a.filename.clone()),
        source_path: active.as_ref().map(|a| a.source_path.clone()),
        percent: active.as_ref().and_then(|a| a.percent),
        attempt: active.as_ref().map(|a| a.attempt).unwrap_or(0),
        failures,
        pending_drop_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_detection_matches_10gb_decimal_cap() {
        assert!(!needs_compression("video/mp4", 9_999_999_999));
        assert!(!needs_compression("video/mp4", 10_000_000_000));
        assert!(needs_compression("video/mp4", 10_000_000_001));
        assert!(needs_compression("video/quicktime", 15_000_000_000));
        assert!(!needs_compression("image/jpeg", 15_000_000_000));
    }

    #[test]
    fn compressed_filename_keeps_mp4_and_rewrites_mov() {
        assert_eq!(
            compressed_filename("DJI_20250227162804_0067_D.MP4"),
            "DJI_20250227162804_0067_D.MP4"
        );
        assert_eq!(compressed_filename("clip.mp4"), "clip.mp4");
        assert_eq!(compressed_filename("IMG_1234.MOV"), "IMG_1234.mp4");
        assert_eq!(compressed_filename("rawclip"), "rawclip.mp4");
    }

    #[test]
    fn bitrate_calculation_handles_8bit_10bit_short_long_and_retry() {
        // 15 minute DJI clip (900s) with 192 kbps audio -> ~83.8 Mbps
        let bps_15m =
            compute_target_video_bitrate_bps(900.0, 192_000, TARGET_VIDEO_BYTES).unwrap();
        assert!(
            (82_000_000..=85_000_000).contains(&bps_15m),
            "unexpected 15m bitrate: {bps_15m}"
        );

        // Very short clip (10s) clamps at MAX_VIDEO_BITRATE_BPS (150 Mbps)
        let bps_short =
            compute_target_video_bitrate_bps(10.0, 256_000, TARGET_VIDEO_BYTES).unwrap();
        assert_eq!(bps_short, MAX_VIDEO_BITRATE_BPS);

        // Very long 48-hour clip (172800s) clamps at MIN_VIDEO_BITRATE_BPS (500 kbps)
        let bps_long =
            compute_target_video_bitrate_bps(172_800.0, 256_000, TARGET_VIDEO_BYTES).unwrap();
        assert_eq!(bps_long, MIN_VIDEO_BITRATE_BPS);

        // Retry scales to 85%
        let retry = retry_bitrate_bps(80_000_000);
        assert_eq!(retry, 68_000_000);
        assert_eq!(retry_bitrate_bps(MIN_VIDEO_BITRATE_BPS), MIN_VIDEO_BITRATE_BPS);

        // Invalid duration rejected
        assert!(compute_target_video_bitrate_bps(0.0, 0, TARGET_VIDEO_BYTES).is_err());
        assert!(compute_target_video_bitrate_bps(-5.0, 0, TARGET_VIDEO_BYTES).is_err());
    }

    #[test]
    fn parse_ffprobe_and_build_args_for_8bit_and_10bit() {
        let json_10bit = r#"{
            "format": { "duration": "900.5" },
            "streams": [
                {
                    "codec_type": "video",
                    "pix_fmt": "yuv420p10le",
                    "color_range": "tv",
                    "color_primaries": "bt709",
                    "color_transfer": "bt709",
                    "color_space": "bt709"
                },
                { "codec_type": "audio", "bit_rate": "192000" }
            ]
        }"#;
        let probe10 = parse_ffprobe_json(json_10bit).unwrap();
        assert!(probe10.is_10bit());
        assert!(probe10.has_audio);
        assert_eq!(probe10.audio_bps, 192_000);

        let args10 = build_ffmpeg_args(
            Path::new("/in.MP4"),
            Path::new("/out.mp4"),
            &probe10,
            84_000_000,
            true,
        );
        assert!(args10.windows(2).any(|w| w == ["-c:v", "hevc_videotoolbox"]));
        assert!(args10.windows(2).any(|w| w == ["-constant_bit_rate", "1"]));
        assert!(args10.windows(2).any(|w| w == ["-profile:v", "main10"]));
        assert!(args10.windows(2).any(|w| w == ["-tag:v", "hvc1"]));
        assert!(args10.windows(2).any(|w| w == ["-c:a", "copy"]));
        assert!(args10.windows(2).any(|w| w == ["-color_primaries", "bt709"]));
        assert!(args10.windows(2).any(|w| w == ["-movflags", "+faststart"]));

        let json_8bit = r#"{
            "format": { "duration": "1200.0" },
            "streams": [
                { "codec_type": "video", "pix_fmt": "yuv420p", "color_range": "unknown" },
                { "codec_type": "audio" }
            ]
        }"#;
        let probe8 = parse_ffprobe_json(json_8bit).unwrap();
        assert!(!probe8.is_10bit());
        assert_eq!(probe8.audio_bps, DEFAULT_AUDIO_BITRATE_BPS);
        assert_eq!(probe8.color_range, None);

        let args8 = build_ffmpeg_args(
            Path::new("/in.MOV"),
            Path::new("/out.mp4"),
            &probe8,
            60_000_000,
            false,
        );
        assert!(args8.windows(2).any(|w| w == ["-profile:v", "main"]));
        assert!(args8.windows(2).any(|w| w == ["-c:a", "aac"]));
    }

    #[test]
    fn failure_persistence_deduplicates_dismisses_and_clears() {
        let dir = std::env::temp_dir().join(format!(
            "backupduck-compress-fail-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = failures_path(&dir);

        let f1 = CompressionFailure {
            path: "/Volumes/SD/A.MP4".into(),
            filename: "A.MP4".into(),
            size_bytes: 14_300_000_000,
            reason: "Corrupt stream".into(),
            detected_at_ms: 1000,
            source_id: Some("src1".into()),
            folder_source: None,
            relative_path: None,
        };
        let list = record_failure(&file, f1.clone()).unwrap();
        assert_eq!(list.len(), 1);

        // Recording same path again updates instead of duplicating.
        let mut f1_updated = f1.clone();
        f1_updated.reason = "ffmpeg failed".into();
        f1_updated.detected_at_ms = 2000;
        let list = record_failure(&file, f1_updated).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].reason, "ffmpeg failed");

        let f2 = CompressionFailure {
            path: "/Volumes/SD/B.MP4".into(),
            filename: "B.MP4".into(),
            size_bytes: 15_000_000_000,
            reason: "Disk full".into(),
            detected_at_ms: 3000,
            source_id: None,
            folder_source: Some("folder-1".into()),
            relative_path: Some("B.MP4".into()),
        };
        let list = record_failure(&file, f2).unwrap();
        assert_eq!(list.len(), 2);

        let list = dismiss_failure(&file, "/Volumes/SD/A.MP4").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].filename, "B.MP4");

        clear_failures(&file).unwrap();
        assert!(load_failures(&file).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}

