use crate::config::{AppConfig, CacheConfig, VideoProcessConfig};
use crate::db::{normalize_video_key, Database};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Notify;
use tracing::{info, warn};

const FFPROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
pub const PROC_ALGO_VERSION: &str = "proc:v3";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyOutcome {
    Valid,
    Invalid,
    Unavailable,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct CacheStatsSnapshot {
    pub orig_hits: u64,
    pub orig_misses: u64,
    pub proc_hits: u64,
    pub proc_misses: u64,
    pub reserved_disk_bytes: u64,
}

#[derive(Clone, Default)]
pub struct CacheCoordinator {
    waiters: Arc<Mutex<HashMap<String, Arc<Notify>>>>,
    active_readers: Arc<Mutex<HashMap<String, usize>>>,
    orig_hits: Arc<AtomicU64>,
    orig_misses: Arc<AtomicU64>,
    proc_hits: Arc<AtomicU64>,
    proc_misses: Arc<AtomicU64>,
    reserved_disk_bytes: Arc<AtomicU64>,
    disk_lock: Arc<Mutex<()>>,
}

impl CacheCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_hit(&self, kind: &str) {
        if kind == "processed" {
            self.proc_hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.orig_hits.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_miss(&self, kind: &str) {
        if kind == "processed" {
            self.proc_misses.fetch_add(1, Ordering::Relaxed);
        } else {
            self.orig_misses.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn stats_snapshot(&self) -> CacheStatsSnapshot {
        CacheStatsSnapshot {
            orig_hits: self.orig_hits.load(Ordering::Relaxed),
            orig_misses: self.orig_misses.load(Ordering::Relaxed),
            proc_hits: self.proc_hits.load(Ordering::Relaxed),
            proc_misses: self.proc_misses.load(Ordering::Relaxed),
            reserved_disk_bytes: self.reserved_disk_bytes.load(Ordering::Relaxed),
        }
    }

    pub fn reserved_disk_bytes(&self) -> u64 {
        self.reserved_disk_bytes.load(Ordering::Relaxed)
    }

    pub fn reserve_disk_space(&self, bytes: u64) -> DiskReservationGuard {
        self.reserved_disk_bytes.fetch_add(bytes, Ordering::Relaxed);
        DiskReservationGuard {
            bytes,
            reserved: Arc::clone(&self.reserved_disk_bytes),
        }
    }

    /// Kiểm tra và cấp reservation nguyên tử dưới `disk_lock` để tránh race condition khi nhiều worker chạy song song.
    pub fn try_reserve_disk_atomic(
        &self,
        required_bytes: u64,
        available_free_bytes: u64,
        min_free_disk_bytes: u64,
    ) -> Option<DiskReservationGuard> {
        let _lock = self.disk_lock.lock().unwrap();
        let cur_reserved = self.reserved_disk_bytes.load(Ordering::Acquire);
        let effective_free = available_free_bytes.saturating_sub(cur_reserved);
        if effective_free < min_free_disk_bytes.saturating_add(required_bytes) {
            return None;
        }
        self.reserved_disk_bytes.fetch_add(required_bytes, Ordering::AcqRel);
        Some(DiskReservationGuard {
            bytes: required_bytes,
            reserved: Arc::clone(&self.reserved_disk_bytes),
        })
    }

    /// Lấy `Notify` để chờ kết quả singleflight cho `key` (không giữ semaphore slot).
    pub fn get_or_create_notify(&self, key: &str) -> Arc<Notify> {
        let mut map = self.waiters.lock().unwrap();
        map.entry(key.to_string())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    /// Đánh thức toàn bộ job đang chờ `key` sau khi build xong hoặc lỗi.
    pub fn finish_notify(&self, key: &str) {
        let notify = self.waiters.lock().unwrap().remove(key);
        if let Some(n) = notify {
            n.notify_waiters();
        }
    }

    /// Đánh dấu có worker đang đọc file cache `key` để không bị dọn nhầm.
    pub fn acquire_reader(&self, key: &str) -> ReaderGuard {
        {
            let mut map = self.active_readers.lock().unwrap();
            *map.entry(key.to_string()).or_insert(0) += 1;
        }
        ReaderGuard {
            key: key.to_string(),
            active_readers: Arc::clone(&self.active_readers),
        }
    }

    pub fn is_reading(&self, key: &str) -> bool {
        self.active_readers
            .lock()
            .unwrap()
            .get(key)
            .copied()
            .unwrap_or(0)
            > 0
    }
}

pub struct ReaderGuard {
    key: String,
    active_readers: Arc<Mutex<HashMap<String, usize>>>,
}

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        let mut map = self.active_readers.lock().unwrap();
        if let Some(cnt) = map.get_mut(&self.key) {
            if *cnt <= 1 {
                map.remove(&self.key);
            } else {
                *cnt -= 1;
            }
        }
    }
}

pub struct DiskReservationGuard {
    bytes: u64,
    reserved: Arc<AtomicU64>,
}

impl DiskReservationGuard {
    /// Điều chỉnh lại phần dung lượng còn dự trữ (ví dụ trừ đi phần đã ghi xuống đĩa để không tính trùng).
    pub fn adjust_remaining(&mut self, new_bytes: u64) {
        if new_bytes == self.bytes {
            return;
        }
        if new_bytes < self.bytes {
            let diff = self.bytes - new_bytes;
            let _ = self.reserved.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                Some(cur.saturating_sub(diff))
            });
        } else {
            let diff = new_bytes - self.bytes;
            self.reserved.fetch_add(diff, Ordering::AcqRel);
        }
        self.bytes = new_bytes;
    }

    pub fn reserved_bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for DiskReservationGuard {
    fn drop(&mut self) {
        let _ = self.reserved.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            Some(cur.saturating_sub(self.bytes))
        });
    }
}

pub fn data_base_dir(cfg: &AppConfig) -> PathBuf {
    cfg.db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("data"))
        .to_path_buf()
}

pub fn original_cache_dir(cfg: &AppConfig) -> PathBuf {
    data_base_dir(cfg).join("cache").join("original")
}

pub fn processed_cache_dir(cfg: &AppConfig) -> PathBuf {
    data_base_dir(cfg).join("cache").join("processed")
}

pub fn job_temp_dir(cfg: &AppConfig, job_id: i64) -> PathBuf {
    data_base_dir(cfg).join("temp").join(format!("job_{job_id}"))
}

pub fn original_cache_key(url: &str) -> String {
    let norm = normalize_video_key(url);
    let mut hasher = Sha256::new();
    hasher.update(b"orig:v1|");
    hasher.update(norm.as_bytes());
    hasher.update(b"|1080p_mp4");
    hex_encode(&hasher.finalize())
}

pub async fn sha256_file_streaming(path: &Path) -> Result<String> {
    let mut file = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("Không thể mở file để tính SHA-256: {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_encode(&hasher.finalize()))
}

pub fn file_mtime_ns(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
}

pub fn processed_cache_key(
    original_content_hash: &str,
    cfg: &VideoProcessConfig,
    logo_path: Option<&Path>,
) -> Result<String> {
    let logo_hash = match logo_path {
        Some(p) => {
            let bytes = std::fs::read(p)
                .with_context(|| format!("Không thể đọc file logo: {}", p.display()))?;
            let mut h = Sha256::new();
            h.update(&bytes);
            hex_encode(&h.finalize())
        }
        None => "none".to_string(),
    };

    let speed = cfg.speed.clamp(0.5, 2.0);
    let crop = cfg.crop_percent.clamp(0.0, 30.0);
    let blur_fg = cfg.blur_fg_scale.clamp(0.5, 0.98);
    let logo_scale = cfg.logo_scale.clamp(0.03, 0.6);
    let logo_opacity = cfg.logo_opacity.clamp(0.05, 1.0);
    let crf = cfg.crf.clamp(14, 35);
    let preset = if cfg.preset.trim().is_empty() {
        "fast"
    } else {
        cfg.preset.trim()
    };

    let spec = format!(
        "{PROC_ALGO_VERSION}|orig_sha256={original_content_hash}|logo={logo_hash}|reencode={}|max_fps={}|speed={speed:.4}|crop={crop:.4}|blur={}|blur_fg={blur_fg:.4}|lscale={logo_scale:.4}|lpos={}|lopa={logo_opacity:.2}|lmar={}|crf={crf}|preset={preset}|strip={}",
        cfg.reencode,
        cfg.max_fps,
        cfg.blur_frame,
        cfg.logo_position.trim().to_ascii_lowercase(),
        cfg.logo_margin,
        cfg.strip_metadata,
    );

    let mut hasher = Sha256::new();
    hasher.update(spec.as_bytes());
    Ok(hex_encode(&hasher.finalize()))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn configure_isolated_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
}

/// Thu hồi toàn bộ cây tiến trình con (trên Unix gửi SIGKILL tới process group `-pid`, trên Windows dùng `taskkill /T /F`).
pub async fn kill_child_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        #[cfg(unix)]
        {
            let pgid = format!("-{pid}");
            let _ = Command::new("kill")
                .args(["-KILL", &pgid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// Kiểm tra file video và phân biệt rõ: hợp lệ (`Valid`), hỏng/thiếu (`Invalid`), hay công cụ FFprobe lỗi/timeout (`Unavailable`).
pub async fn verify_video_file_outcome(ffprobe_path: &str, path: &Path) -> VerifyOutcome {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return VerifyOutcome::Invalid;
    };
    if !meta.is_file() || meta.len() < 1024 {
        return VerifyOutcome::Invalid;
    }

    let mut cmd = Command::new(ffprobe_path);
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v",
        "-show_entries",
        "stream=index",
        "-of",
        "csv=p=0",
    ])
    .arg(path)
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);

    let Ok(child) = cmd.spawn() else {
        return VerifyOutcome::Unavailable;
    };
    match tokio::time::timeout(FFPROBE_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(o)) if o.status.success() => {
            if String::from_utf8_lossy(&o.stdout).trim().is_empty() {
                VerifyOutcome::Invalid
            } else {
                VerifyOutcome::Valid
            }
        }
        Ok(Ok(_)) => VerifyOutcome::Invalid,
        Ok(Err(_)) | Err(_) => VerifyOutcome::Unavailable,
    }
}

/// Xác minh nhanh cho cache bất biến: nếu metadata DB (`file_size`, `file_mtime_ns`, `verified_at`) khớp với file trên đĩa, bỏ qua gọi FFprobe.
pub async fn verify_cached_video_fast(
    ffprobe_path: &str,
    path: &Path,
    db: &Database,
    cache_key: Option<&str>,
) -> VerifyOutcome {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return VerifyOutcome::Invalid;
    };
    if !meta.is_file() || meta.len() < 1024 {
        return VerifyOutcome::Invalid;
    }
    let mtime = file_mtime_ns(&meta);
    if let Some(key) = cache_key {
        if let Ok(Some(rec)) = db.get_cache_entry(key) {
            if rec.status == "ready"
                && rec.verified_at.is_some()
                && rec.file_size == meta.len()
                && rec.file_mtime_ns == mtime
            {
                return VerifyOutcome::Valid;
            }
        }
    }

    let outcome = verify_video_file_outcome(ffprobe_path, path).await;
    if outcome == VerifyOutcome::Valid {
        if let Some(key) = cache_key {
            let now = Utc::now().to_rfc3339();
            let _ = db.update_cache_verification(key, meta.len(), mtime, None, &now);
        }
    }
    outcome
}

/// Kiểm tra file video có tồn tại, kích thước > 1KB và có video stream hợp lệ qua ffprobe.
pub async fn verify_video_file(ffprobe_path: &str, path: &Path) -> bool {
    verify_video_file_outcome(ffprobe_path, path).await == VerifyOutcome::Valid
}

/// Kiểm tra dung lượng ổ cứng trống tại `dir` (bytes).
pub async fn available_disk_bytes(dir: &Path) -> Option<u64> {
    let target = if dir.exists() {
        dir.to_path_buf()
    } else {
        dir.parent()
            .filter(|p| p.exists())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    };

    let out = Command::new("stat")
        .args(["-f", "-c", "%a %S"])
        .arg(&target)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let txt = String::from_utf8_lossy(&out.stdout);
    let mut parts = txt.split_whitespace();
    let avail_blocks: u64 = parts.next()?.parse().ok()?;
    let block_size: u64 = parts.next()?.parse().ok()?;
    Some(avail_blocks.saturating_mul(block_size))
}

/// Khởi tạo thư mục cache/temp và đối chiếu DB với file thực tế khi khởi động lại.
pub async fn reconcile_on_startup(cfg: &AppConfig, db: &Database) -> Result<()> {
    tokio::fs::create_dir_all(original_cache_dir(cfg))
        .await
        .context("Không thể tạo thư mục original cache")?;
    tokio::fs::create_dir_all(processed_cache_dir(cfg))
        .await
        .context("Không thể tạo thư mục processed cache")?;
    tokio::fs::create_dir_all(data_base_dir(cfg).join("temp"))
        .await
        .context("Không thể tạo thư mục temp")?;

    let reconciled = db.reconcile_cache_on_startup()?;
    if reconciled > 0 {
        info!("Đã đối chiếu & dọn {reconciled} mục cache gián đoạn/thiếu file.");
    }

    // Dọn file .tmp và .tmp.mp4 bỏ dở trong thư mục cache
    for dir in [original_cache_dir(cfg), processed_cache_dir(cfg)] {
        if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
            while let Ok(Some(entry)) = rd.next_entry().await {
                let p = entry.path();
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if p.extension().and_then(|e| e.to_str()) == Some("tmp") || name.ends_with(".tmp.mp4") {
                    let _ = tokio::fs::remove_file(&p).await;
                }
            }
        }
    }

    let orphan_removed = cleanup_orphan_files(cfg, db, true).await;
    if orphan_removed > 0 {
        info!("Đã dọn {orphan_removed} file/thư mục tạm mồ côi khi khởi động.");
    }

    Ok(())
}

/// Dọn file cache không còn trong DB và thư mục `data/temp/job_<id>` của các job không còn hoạt động.
pub async fn cleanup_orphan_files(cfg: &AppConfig, db: &Database, startup: bool) -> usize {
    let mut removed = 0usize;
    let known: HashSet<PathBuf> = db
        .list_all_cache_paths()
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect();

    let min_age = if startup {
        std::time::Duration::from_secs(0)
    } else {
        std::time::Duration::from_secs(300)
    };
    let now_sys = std::time::SystemTime::now();

    for dir in [original_cache_dir(cfg), processed_cache_dir(cfg)] {
        if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
            while let Ok(Some(entry)) = rd.next_entry().await {
                let p = entry.path();
                if !p.is_file() || known.contains(&p) {
                    continue;
                }
                if !startup {
                    if let Ok(meta) = entry.metadata().await {
                        if let Ok(mtime) = meta.modified() {
                            if now_sys.duration_since(mtime).unwrap_or_default() < min_age {
                                continue;
                            }
                        }
                    }
                }
                if tokio::fs::remove_file(&p).await.is_ok() {
                    removed += 1;
                }
            }
        }
    }

    let temp_root = data_base_dir(cfg).join("temp");
    if let Ok(mut rd) = tokio::fs::read_dir(&temp_root).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(id_str) = name.strip_prefix("job_") else {
                continue;
            };
            let Ok(job_id) = id_str.parse::<i64>() else {
                continue;
            };
            if !db.is_job_active(job_id).unwrap_or(true) {
                if tokio::fs::remove_dir_all(&p).await.is_ok() {
                    removed += 1;
                }
            }
        }
    }

    removed
}

/// Dọn cache theo TTL (LRU trước) và giới hạn dung lượng tổng / dung lượng ổ cứng trống.
/// Không bao giờ xóa file cache đang được job tham chiếu hoặc worker đang đọc.
pub async fn run_cache_cleanup_once(
    cfg: &AppConfig,
    cache_cfg: &CacheConfig,
    db: &Database,
    coord: &CacheCoordinator,
) -> Result<()> {
    let evictable = db.list_evictable_cache()?;
    if evictable.is_empty() {
        return Ok(());
    }

    let now = Utc::now();
    let ttl_cutoff = now - Duration::hours(cache_cfg.ttl_hours.max(1) as i64);
    let mut total_bytes = db.total_cache_bytes()?;
    let mut free_bytes = available_disk_bytes(&data_base_dir(cfg)).await;
    let mut removed_count = 0usize;

    for entry in evictable {
        if coord.is_reading(&entry.cache_key) {
            continue;
        }

        let is_expired = DateTime::parse_from_rfc3339(&entry.last_accessed_at)
            .map(|dt| dt.with_timezone(&Utc) < ttl_cutoff)
            .unwrap_or(false);
        let over_size = total_bytes > cache_cfg.max_cache_bytes;
        let low_disk = free_bytes.is_some_and(|f| f < cache_cfg.min_free_disk_bytes);

        if !is_expired && !over_size && !low_disk {
            break;
        }

        if !db.try_mark_cache_evicting(&entry.cache_key).unwrap_or(false) {
            continue;
        }
        if coord.is_reading(&entry.cache_key) {
            let _ = db.revert_cache_evicting(&entry.cache_key);
            continue;
        }

        if let Err(e) = tokio::fs::remove_file(&entry.file_path).await {
            if e.kind() != std::io::ErrorKind::NotFound {
                warn!("Không thể xóa file cache {}: {e}", entry.file_path);
                let _ = db.revert_cache_evicting(&entry.cache_key);
                continue;
            }
        }
        if let Err(e) = db.delete_cache_entry(&entry.cache_key) {
            warn!("Không thể xóa metadata cache {}: {e}", entry.cache_key);
            continue;
        }
        total_bytes = total_bytes.saturating_sub(entry.file_size);
        if let Some(ref mut f) = free_bytes {
            *f = f.saturating_add(entry.file_size);
        }
        removed_count += 1;
    }

    let orphan_removed = cleanup_orphan_files(cfg, db, false).await;
    if removed_count > 0 || orphan_removed > 0 {
        info!(
            "Đã dọn {removed_count} mục cache cũ/vượt ngưỡng và {orphan_removed} file mồ côi (tổng cache còn: {:.2} MB).",
            total_bytes as f64 / (1024.0 * 1024.0)
        );
    }

    Ok(())
}

/// Kiểm tra và cấp reservation nguyên tử cho dung lượng ước lượng; nếu thiếu thì dọn cache rồi thử lại.
pub async fn ensure_and_reserve_disk_space(
    cfg: &AppConfig,
    cache_cfg: &CacheConfig,
    db: &Database,
    coord: &CacheCoordinator,
    required_bytes: u64,
) -> Option<DiskReservationGuard> {
    let base = data_base_dir(cfg);
    let Some(free) = available_disk_bytes(&base).await else {
        return Some(coord.reserve_disk_space(required_bytes));
    };
    if let Some(guard) = coord.try_reserve_disk_atomic(required_bytes, free, cache_cfg.min_free_disk_bytes) {
        return Some(guard);
    }
    let _ = run_cache_cleanup_once(cfg, cache_cfg, db, coord).await;
    match available_disk_bytes(&base).await {
        Some(after) => coord.try_reserve_disk_atomic(required_bytes, after, cache_cfg.min_free_disk_bytes),
        None => Some(coord.reserve_disk_space(required_bytes)),
    }
}

/// Ước lượng dung lượng đỉnh khi tải + ghép video (tính cả audio/video riêng + file merge).
pub fn estimate_download_peak_bytes(duration_secs: Option<f64>, default_reserve_bytes: u64) -> u64 {
    let base = match duration_secs {
        Some(d) if d > 0.0 => {
            // Ước lượng ~1.5 MB/s cho video 1080p, tối thiểu 50 MiB
            ((d * 1.5 * 1024.0 * 1024.0) as u64).max(50 * 1024 * 1024)
        }
        _ => default_reserve_bytes.max(50 * 1024 * 1024),
    };
    // Đỉnh tạm khi yt-dlp tải stream riêng + merge thành mp4 (~2x)
    base.saturating_mul(2)
}

/// Ước lượng dung lượng đỉnh khi encode (output có thể lớn hơn input).
pub fn estimate_encode_peak_bytes(orig_size: u64) -> u64 {
    orig_size.max(50 * 1024 * 1024).saturating_mul(3) / 2
}

/// Tính tổng dung lượng các file hiện có trong thư mục (không đệ quy sâu).
pub async fn dir_files_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(mut rd) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            if let Ok(meta) = entry.metadata().await {
                if meta.is_file() {
                    total = total.saturating_add(meta.len());
                }
            }
        }
    }
    total
}

/// Kiểm tra xem có đủ dung lượng ổ cứng trống (đã trừ dung lượng dự trữ cho tác vụ đồng thời) hay không; nếu thiếu thì thử dọn cache trước.
pub async fn ensure_disk_space_or_cleanup(
    cfg: &AppConfig,
    cache_cfg: &CacheConfig,
    db: &Database,
    coord: &CacheCoordinator,
) -> bool {
    let base = data_base_dir(cfg);
    let Some(free) = available_disk_bytes(&base).await else {
        return true;
    };
    let effective_free = free.saturating_sub(coord.reserved_disk_bytes());
    if effective_free >= cache_cfg.min_free_disk_bytes {
        return true;
    }
    let _ = run_cache_cleanup_once(cfg, cache_cfg, db, coord).await;
    match available_disk_bytes(&base).await {
        Some(after) => after.saturating_sub(coord.reserved_disk_bytes()) >= cache_cfg.min_free_disk_bytes,
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_cache_key_ignores_tracking_params() {
        let k1 = original_cache_key("https://www.tiktok.com/@user/video/7400123456789012345?is_from_webapp=1");
        let k2 = original_cache_key("https://www.tiktok.com/@user/video/7400123456789012345?sender_device=pc");
        assert_eq!(k1, k2);
    }

    #[test]
    fn processed_cache_key_changes_with_logo_content_not_page_id() {
        let mut p1 = std::env::temp_dir();
        p1.push(format!("logo_a_{}.png", std::process::id()));
        let mut p2 = std::env::temp_dir();
        p2.push(format!("logo_b_{}.png", std::process::id()));
        std::fs::write(&p1, b"logo-bytes-A").unwrap();
        std::fs::write(&p2, b"logo-bytes-B").unwrap();

        let cfg = VideoProcessConfig {
            enabled: true,
            ..Default::default()
        };
        let k_a1 = processed_cache_key("orig_sha_123", &cfg, Some(&p1)).unwrap();
        let k_a2 = processed_cache_key("orig_sha_123", &cfg, Some(&p1)).unwrap();
        let k_b = processed_cache_key("orig_sha_123", &cfg, Some(&p2)).unwrap();
        let k_diff_content = processed_cache_key("orig_sha_456", &cfg, Some(&p1)).unwrap();

        assert_eq!(k_a1, k_a2);
        assert_ne!(k_a1, k_b);
        assert_ne!(k_a1, k_diff_content);
        assert!(processed_cache_key("orig_sha_123", &cfg, Some(Path::new("/nonexistent_logo_xyz.png"))).is_err());

        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
    }

    #[test]
    fn disk_reservation_guard_and_stats_work() {
        let coord = CacheCoordinator::new();
        coord.record_hit("original");
        coord.record_miss("processed");
        {
            let _g1 = coord.reserve_disk_space(100);
            let _g2 = coord.reserve_disk_space(50);
            assert_eq!(coord.reserved_disk_bytes(), 150);
        }
        assert_eq!(coord.reserved_disk_bytes(), 0);
        let snap = coord.stats_snapshot();
        assert_eq!(snap.orig_hits, 1);
        assert_eq!(snap.proc_misses, 1);
    }

    #[test]
    fn atomic_disk_reservation_prevents_overcommit_and_adjusts_written() {
        let coord = CacheCoordinator::new();
        // 3000 bytes free, min_free 500, each job needs 1000 -> at most 2 can reserve
        let mut g1 = coord
            .try_reserve_disk_atomic(1000, 3000, 500)
            .expect("first 1000 fits");
        let g2 = coord
            .try_reserve_disk_atomic(1000, 3000, 500)
            .expect("second 1000 fits");
        assert!(
            coord.try_reserve_disk_atomic(1000, 3000, 500).is_none(),
            "third 1000 must fail to avoid exceeding min_free"
        );
        // Simulate 600 bytes written to disk for g1 (adjust remaining down to 400)
        g1.adjust_remaining(400);
        assert_eq!(coord.reserved_disk_bytes(), 1400);
        drop(g1);
        drop(g2);
        assert_eq!(coord.reserved_disk_bytes(), 0);
    }

    #[tokio::test]
    async fn streaming_sha256_and_verify_outcome_distinguish_unavailable() {
        let mut tmp = std::env::temp_dir();
        tmp.push(format!("sha_verify_{}.mp4", std::process::id()));
        std::fs::write(&tmp, vec![1u8; 4096]).unwrap();

        let h1 = sha256_file_streaming(&tmp).await.unwrap();
        std::fs::write(&tmp, vec![2u8; 4096]).unwrap();
        let h2 = sha256_file_streaming(&tmp).await.unwrap();
        assert_ne!(h1, h2);

        // Missing ffprobe binary must return Unavailable, NOT Valid
        let outcome = verify_video_file_outcome("/nonexistent_ffprobe_binary_xyz", &tmp).await;
        assert_eq!(outcome, VerifyOutcome::Unavailable);

        // Nonexistent file must return Invalid
        let outcome_missing =
            verify_video_file_outcome("ffprobe", Path::new("/nonexistent_video_file_xyz.mp4")).await;
        assert_eq!(outcome_missing, VerifyOutcome::Invalid);

        let _ = std::fs::remove_file(&tmp);
    }
}
