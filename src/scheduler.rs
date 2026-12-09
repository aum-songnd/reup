use crate::cache::{self, CacheCoordinator};
use crate::config::{AppConfig, CacheConfig, FacebookCredentials};
use crate::db::{CacheClaimOutcome, Database, JobStatus, VideoJob};
use crate::downloader;
use crate::facebook::FacebookClient;
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Local, NaiveDateTime, NaiveTime, TimeZone, Utc};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tracing::{error, info, warn};

pub type ProgressMap = Arc<Mutex<HashMap<i64, String>>>;
pub type CancelMap = Arc<Mutex<HashMap<i64, Arc<Notify>>>>;

#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobEvent {
    Progress { job_id: i64, progress: String },
    JobsChanged { job_id: Option<i64>, status: String },
}

pub type JobEventTx = tokio::sync::broadcast::Sender<JobEvent>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RuntimeLimitsDto {
    pub max_concurrent_downloads: usize,
    pub max_concurrent_processes: usize,
    pub max_concurrent_uploads: usize,
    pub max_downloaded_queue: usize,
    pub max_ready_queue: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcquireStop {
    Cancelled,
    Shutdown,
}

/// Bộ giới hạn đồng thời động, cho phép điều chỉnh từ Web UI mà không cần khởi động lại.
pub struct DynamicLimiter {
    limit: AtomicUsize,
    active: AtomicUsize,
    notify: Notify,
}

impl DynamicLimiter {
    pub fn new(limit: usize) -> Self {
        Self {
            limit: AtomicUsize::new(limit.max(1)),
            active: AtomicUsize::new(0),
            notify: Notify::new(),
        }
    }

    pub fn limit(&self) -> usize {
        self.limit.load(Ordering::Relaxed)
    }

    pub fn active(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }

    pub fn set_limit(&self, new_limit: usize) {
        self.limit.store(new_limit.max(1), Ordering::Relaxed);
        self.notify.notify_waiters();
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<LimiterGuard> {
        loop {
            let cur = self.active.load(Ordering::Acquire);
            let lim = self.limit.load(Ordering::Relaxed);
            if cur >= lim {
                return None;
            }
            if self
                .active
                .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(LimiterGuard {
                    limiter: Arc::clone(self),
                });
            }
        }
    }

    pub async fn acquire(self: &Arc<Self>) -> LimiterGuard {
        loop {
            if let Some(g) = self.try_acquire() {
                return g;
            }
            self.notify.notified().await;
        }
    }

    /// Chờ nhận slot có hỗ trợ hủy và shutdown mà không làm mất tín hiệu nếu phát trước khi chờ.
    pub async fn acquire_cancellable(
        self: &Arc<Self>,
        cancel_notify: Option<&Arc<Notify>>,
        db_check: Option<(&Database, i64)>,
        shutting_down: &std::sync::atomic::AtomicBool,
        shutdown_notify: &Notify,
    ) -> std::result::Result<LimiterGuard, AcquireStop> {
        loop {
            if shutting_down.load(Ordering::Acquire) {
                return Err(AcquireStop::Shutdown);
            }
            if let Some((db, job_id)) = db_check {
                if is_job_cancelled(db, job_id) {
                    return Err(AcquireStop::Cancelled);
                }
            }
            if let Some(g) = self.try_acquire() {
                return Ok(g);
            }
            tokio::select! {
                _ = self.notify.notified() => {}
                _ = shutdown_notify.notified() => return Err(AcquireStop::Shutdown),
                _ = async {
                    match cancel_notify {
                        Some(n) => n.notified().await,
                        None => std::future::pending::<()>().await,
                    }
                } => return Err(AcquireStop::Cancelled),
                _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
            }
        }
    }
}

pub struct LimiterGuard {
    limiter: Arc<DynamicLimiter>,
}

impl Drop for LimiterGuard {
    fn drop(&mut self) {
        self.limiter.active.fetch_sub(1, Ordering::AcqRel);
        self.limiter.notify.notify_one();
    }
}

/// Guard giữ quyền tiếp nhận task và đánh thức worker loop ngay cả khi task bị panic.
pub struct AdmissionGuard {
    _limiter_guard: LimiterGuard,
    wake_on_drop: Option<Arc<Notify>>,
}

impl AdmissionGuard {
    pub fn new(guard: LimiterGuard, wake_on_drop: Option<Arc<Notify>>) -> Self {
        Self {
            _limiter_guard: guard,
            wake_on_drop,
        }
    }
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        if let Some(ref n) = self.wake_on_drop {
            n.notify_one();
        }
    }
}

/// Guard đếm toàn bộ task đang chạy (kể cả task đang chờ slot/cache hoặc chạy thủ công) phục vụ graceful shutdown.
pub struct TaskGuard {
    counter: Arc<AtomicUsize>,
    done_notify: Arc<Notify>,
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if self.counter.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.done_notify.notify_waiters();
        }
    }
}

/// Tài nguyên dùng chung giữa Scheduler nền và các tác vụ thủ công (Đăng ngay).
#[derive(Clone)]
pub struct WorkerRuntime {
    pub download_limiter: Arc<DynamicLimiter>,
    pub process_limiter: Arc<DynamicLimiter>,
    pub upload_limiter: Arc<DynamicLimiter>,
    pub download_admission: Arc<DynamicLimiter>,
    pub process_admission: Arc<DynamicLimiter>,
    pub upload_admission: Arc<DynamicLimiter>,
    pub max_downloaded_queue: Arc<AtomicUsize>,
    pub max_ready_queue: Arc<AtomicUsize>,
    pub cache_coord: CacheCoordinator,
    pub pending_notify: Arc<Notify>,
    pub downloaded_notify: Arc<Notify>,
    pub ready_notify: Arc<Notify>,
    pub shutting_down: Arc<std::sync::atomic::AtomicBool>,
    pub shutdown_notify: Arc<Notify>,
    pub force_kill_notify: Arc<Notify>,
    pub spawned_tasks: Arc<AtomicUsize>,
    pub tasks_done_notify: Arc<Notify>,
}

impl WorkerRuntime {
    pub fn from_config(cfg: &AppConfig, db: &Database) -> Self {
        let dl = load_usize_setting(db, "max_concurrent_downloads", cfg.scheduler.max_concurrent_downloads);
        let pr = load_usize_setting(db, "max_concurrent_processes", cfg.scheduler.max_concurrent_processes);
        let up = load_usize_setting(db, "max_concurrent_uploads", cfg.scheduler.max_concurrent_uploads);
        let dq = load_usize_setting(db, "max_downloaded_queue", cfg.scheduler.max_downloaded_queue);
        let rq = load_usize_setting(db, "max_ready_queue", cfg.scheduler.max_ready_queue);

        let dl_admit = if cfg.scheduler.max_admitted_downloads > 0 {
            cfg.scheduler.max_admitted_downloads
        } else {
            (dl * 2).max(2)
        };
        let pr_admit = if cfg.scheduler.max_admitted_processes > 0 {
            cfg.scheduler.max_admitted_processes
        } else {
            (pr * 2).max(2)
        };
        let up_admit = if cfg.scheduler.max_admitted_uploads > 0 {
            cfg.scheduler.max_admitted_uploads
        } else {
            (up * 2).max(2)
        };

        Self {
            download_limiter: Arc::new(DynamicLimiter::new(dl)),
            process_limiter: Arc::new(DynamicLimiter::new(pr)),
            upload_limiter: Arc::new(DynamicLimiter::new(up)),
            download_admission: Arc::new(DynamicLimiter::new(dl_admit)),
            process_admission: Arc::new(DynamicLimiter::new(pr_admit)),
            upload_admission: Arc::new(DynamicLimiter::new(up_admit)),
            max_downloaded_queue: Arc::new(AtomicUsize::new(dq.max(1))),
            max_ready_queue: Arc::new(AtomicUsize::new(rq.max(1))),
            cache_coord: CacheCoordinator::new(),
            pending_notify: Arc::new(Notify::new()),
            downloaded_notify: Arc::new(Notify::new()),
            ready_notify: Arc::new(Notify::new()),
            shutting_down: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            shutdown_notify: Arc::new(Notify::new()),
            force_kill_notify: Arc::new(Notify::new()),
            spawned_tasks: Arc::new(AtomicUsize::new(0)),
            tasks_done_notify: Arc::new(Notify::new()),
        }
    }

    pub fn track_task(&self) -> TaskGuard {
        self.spawned_tasks.fetch_add(1, Ordering::AcqRel);
        TaskGuard {
            counter: Arc::clone(&self.spawned_tasks),
            done_notify: Arc::clone(&self.tasks_done_notify),
        }
    }

    pub fn spawned_tasks_count(&self) -> usize {
        self.spawned_tasks.load(Ordering::Acquire)
    }

    pub fn request_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        self.shutdown_notify.notify_waiters();
        self.pending_notify.notify_waiters();
        self.downloaded_notify.notify_waiters();
        self.ready_notify.notify_waiters();
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    pub fn active_workers_total(&self) -> usize {
        self.download_limiter.active() + self.process_limiter.active() + self.upload_limiter.active()
    }

    pub fn snapshot(&self) -> RuntimeLimitsDto {
        RuntimeLimitsDto {
            max_concurrent_downloads: self.download_limiter.limit(),
            max_concurrent_processes: self.process_limiter.limit(),
            max_concurrent_uploads: self.upload_limiter.limit(),
            max_downloaded_queue: self.max_downloaded_queue.load(Ordering::Relaxed),
            max_ready_queue: self.max_ready_queue.load(Ordering::Relaxed),
        }
    }

    pub fn update_limits(&self, db: &Database, dto: &RuntimeLimitsDto) -> Result<()> {
        let dl = dto.max_concurrent_downloads.clamp(1, 16);
        let pr = dto.max_concurrent_processes.clamp(1, 8);
        let up = dto.max_concurrent_uploads.clamp(1, 16);
        let dq = dto.max_downloaded_queue.clamp(1, 200);
        let rq = dto.max_ready_queue.clamp(1, 200);

        self.download_limiter.set_limit(dl);
        self.process_limiter.set_limit(pr);
        self.upload_limiter.set_limit(up);
        self.download_admission.set_limit((dl * 2).max(2));
        self.process_admission.set_limit((pr * 2).max(2));
        self.upload_admission.set_limit((up * 2).max(2));
        self.max_downloaded_queue.store(dq, Ordering::Relaxed);
        self.max_ready_queue.store(rq, Ordering::Relaxed);

        db.set_runtime_setting("max_concurrent_downloads", &dl.to_string())?;
        db.set_runtime_setting("max_concurrent_processes", &pr.to_string())?;
        db.set_runtime_setting("max_concurrent_uploads", &up.to_string())?;
        db.set_runtime_setting("max_downloaded_queue", &dq.to_string())?;
        db.set_runtime_setting("max_ready_queue", &rq.to_string())?;
        Ok(())
    }
}

fn load_usize_setting(db: &Database, key: &str, default_val: usize) -> usize {
    db.get_runtime_setting(key)
        .ok()
        .flatten()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(default_val.max(1))
}

fn emit_progress(progress: Option<&ProgressMap>, events: Option<&JobEventTx>, job_id: i64, text: String) {
    if let Some(map) = progress {
        map.lock().unwrap().insert(job_id, text.clone());
    }
    if let Some(tx) = events {
        let _ = tx.send(JobEvent::Progress { job_id, progress: text });
    }
}

fn emit_status_changed(events: Option<&JobEventTx>, job_id: Option<i64>, status: &str) {
    if let Some(tx) = events {
        let _ = tx.send(JobEvent::JobsChanged {
            job_id,
            status: status.to_string(),
        });
    }
}

/// Tính khung giờ trống tiếp theo dựa trên danh sách `slots` (HH:MM) trong config.
/// Lấy danh sách các mốc thời gian đã có lịch (từ DB nội bộ + các bài đang lên lịch trực tiếp trên Facebook Page).
pub async fn collect_taken_slots(
    db: &Database,
    fb: Option<&FacebookClient>,
    page_id: &str,
) -> Result<Vec<DateTime<Utc>>> {
    let mut taken = db.find_taken_slots(page_id)?;
    let Some(client) = fb else {
        return Ok(taken);
    };

    match tokio::time::timeout(std::time::Duration::from_secs(6), client.list_page_items(100)).await {
        Ok(Ok(items)) => {
            let now = Utc::now();
            for item in items {
                let Some(ref time_str) = item.time else {
                    continue;
                };
                let parsed = DateTime::parse_from_rfc3339(time_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .ok()
                    .or_else(|| {
                        DateTime::parse_from_str(time_str, "%Y-%m-%dT%H:%M:%S%z")
                            .map(|dt| dt.with_timezone(&Utc))
                            .ok()
                    });
                let Some(dt) = parsed else {
                    continue;
                };
                // Tính mọi bài đang lên lịch trên FB, hoặc bài đã đăng trong vòng 4 tiếng gần đây
                if item.status == "Đang lên lịch" || dt >= now - Duration::hours(4) {
                    taken.push(dt);
                }
            }
        }
        Ok(Err(e)) => {
            warn!("Không thể lấy lịch đã đặt trên Facebook cho Page {page_id}: {e:#}");
        }
        Err(_) => {
            warn!("Timeout khi kiểm tra lịch đã đặt trên Facebook cho Page {page_id}");
        }
    }

    Ok(taken)
}

pub fn next_available_slot(
    slots: &[String],
    taken: &[DateTime<Utc>],
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>> {
    if slots.is_empty() {
        anyhow::bail!("Danh sách scheduler.slots đang trống trong config.toml");
    }

    let mut parsed_times: Vec<NaiveTime> = slots
        .iter()
        .map(|s| {
            NaiveTime::parse_from_str(s.trim(), "%H:%M")
                .with_context(|| format!("Khung giờ không hợp lệ '{s}' (cần định dạng HH:MM)"))
        })
        .collect::<Result<Vec<_>>>()?;
    parsed_times.sort();
    parsed_times.dedup();

    // Tính khoảng cách tối thiểu giữa các khung giờ (ví dụ slots cách 4 tiếng -> min_gap = 3h59m = 14340s)
    // để đảm bảo không xếp đè vào lịch đã đặt sẵn trên Facebook hoặc quá sát nhau (< 4 tiếng).
    let min_gap_secs: i64 = if parsed_times.len() >= 2 {
        let mut smallest = i64::MAX;
        for w in parsed_times.windows(2) {
            let diff = (w[1] - w[0]).num_seconds();
            if diff > 0 && diff < smallest {
                smallest = diff;
            }
        }
        let wrap_diff = 86_400 - (*parsed_times.last().unwrap() - parsed_times[0]).num_seconds();
        if wrap_diff > 0 && wrap_diff < smallest {
            smallest = wrap_diff;
        }
        (smallest - 60).clamp(60, 4 * 3600 - 60)
    } else {
        4 * 3600 - 60
    };

    let local_after = after.with_timezone(&Local);
    let start_date = local_after.date_naive();

    for day_offset in 0..365 {
        let date = start_date + Duration::days(day_offset);
        for &time in &parsed_times {
            let naive_dt = date.and_time(time);
            let Some(local_dt) = Local.from_local_datetime(&naive_dt).earliest() else {
                continue;
            };
            let utc_dt = local_dt.with_timezone(&Utc);
            if utc_dt <= after {
                continue;
            }
            let is_taken = taken
                .iter()
                .any(|t| (*t - utc_dt).num_seconds().abs() < min_gap_secs);
            if !is_taken {
                return Ok(utc_dt);
            }
        }
    }

    anyhow::bail!("Không tìm thấy khung giờ trống trong 365 ngày tới");
}

/// Parse thời gian do người dùng nhập qua `--at`.
pub fn parse_schedule_time(input: &str) -> Result<DateTime<Utc>> {
    let trimmed = input.trim();
    if trimmed.eq_ignore_ascii_case("now") {
        return Ok(Utc::now());
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }

    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M"))
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S"))
    {
        let local_dt = Local
            .from_local_datetime(&naive)
            .earliest()
            .context("Không thể chuyển đổi thời gian địa phương")?;
        return Ok(local_dt.with_timezone(&Utc));
    }

    if let Ok(time) = NaiveTime::parse_from_str(trimmed, "%H:%M") {
        let now_local = Local::now();
        let mut naive = now_local.date_naive().and_time(time);
        if let Some(candidate) = Local.from_local_datetime(&naive).earliest() {
            if candidate <= now_local {
                naive = (now_local.date_naive() + Duration::days(1)).and_time(time);
            }
        }
        let local_dt = Local
            .from_local_datetime(&naive)
            .earliest()
            .context("Không thể chuyển đổi thời gian địa phương")?;
        return Ok(local_dt.with_timezone(&Utc));
    }

    anyhow::bail!(
        "Định dạng thời gian không hợp lệ '{input}'. Hỗ trợ: 'now', 'HH:MM', 'YYYY-MM-DD HH:MM', hoặc RFC3339"
    )
}

/// Xác định loại bài đăng ('reel', 'video', hoặc 'both') dựa trên lựa chọn hoặc metadata video.
pub fn resolve_post_type(
    requested: Option<&str>,
    is_vertical: bool,
    duration_secs: Option<f64>,
) -> String {
    match requested.map(str::trim) {
        Some("reel") => "reel".to_string(),
        Some("video") => "video".to_string(),
        Some("both") => "both".to_string(),
        _ => {
            if is_vertical && duration_secs.unwrap_or(0.0) <= 90.0 {
                "reel".to_string()
            } else {
                "video".to_string()
            }
        }
    }
}

/// Công đoạn 1 (Download Worker): kiểm tra Original Cache (singleflight), tải bằng yt-dlp nếu chưa có,
fn register_cancel_notify(cancel_map: Option<&CancelMap>, job_id: i64) -> Arc<Notify> {
    if let Some(cm) = cancel_map {
        let mut map = cm.lock().unwrap();
        map.entry(job_id)
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    } else {
        Arc::new(Notify::new())
    }
}

fn unregister_cancel_notify(cancel_map: Option<&CancelMap>, job_id: i64) {
    if let Some(cm) = cancel_map {
        cm.lock().unwrap().remove(&job_id);
    }
}

/// Công đoạn 1 (Download Worker): tải video vào Original Cache (singleflight theo URL chuẩn hóa),
/// xác minh file hợp lệ và chuyển job sang `Downloaded` (giải phóng slot tải ngay, không chờ FFmpeg).
pub async fn download_job_stage(
    cfg: &AppConfig,
    db: &Database,
    job: &VideoJob,
    runtime: &WorkerRuntime,
    progress: Option<&ProgressMap>,
    cancel_map: Option<&CancelMap>,
    events: Option<&JobEventTx>,
) -> Result<PathBuf> {
    if runtime.is_shutting_down() {
        anyhow::bail!("SHUTDOWN");
    }
    if is_job_cancelled(db, job.id) {
        anyhow::bail!("CANCELLED");
    }

    if let Some(ref existing) = job.local_path {
        let p = PathBuf::from(existing);
        match cache::verify_cached_video_fast(
            &cfg.video_process.ffprobe_path,
            &p,
            db,
            job.original_cache_key.as_deref(),
        )
        .await
        {
            cache::VerifyOutcome::Valid => return Ok(p),
            cache::VerifyOutcome::Unavailable => {
                anyhow::bail!("FFprobe không khả dụng hoặc timeout khi xác minh file gốc");
            }
            cache::VerifyOutcome::Invalid => {}
        }
    }

    let cancel_notify = register_cancel_notify(cancel_map, job.id);
    if is_job_cancelled(db, job.id) {
        unregister_cancel_notify(cancel_map, job.id);
        anyhow::bail!("CANCELLED");
    }

    if !db.claim_for_download(job.id)? {
        unregister_cancel_notify(cancel_map, job.id);
        anyhow::bail!("ALREADY_CLAIMED");
    }
    emit_status_changed(events, Some(job.id), "downloading");

    let orig_key = cache::original_cache_key(&job.source_url);
    let orig_dir = cache::original_cache_dir(cfg);
    let orig_path = orig_dir.join(format!("{orig_key}.mp4"));
    let orig_path_str = orig_path.to_string_lossy().to_string();

    let result: Result<PathBuf> = loop {
        if runtime.is_shutting_down() {
            break Err(anyhow::anyhow!("SHUTDOWN"));
        }
        if is_job_cancelled(db, job.id) {
            break Err(anyhow::anyhow!("CANCELLED"));
        }

        match db.claim_cache_for_job(job.id, &orig_key, "original", &orig_path_str)? {
            CacheClaimOutcome::Ready(cached_path) => {
                let p = PathBuf::from(&cached_path);
                let _reader = runtime.cache_coord.acquire_reader(&orig_key);
                match cache::verify_cached_video_fast(
                    &cfg.video_process.ffprobe_path,
                    &p,
                    db,
                    Some(&orig_key),
                )
                .await
                {
                    cache::VerifyOutcome::Valid => {
                        runtime.cache_coord.record_hit("original");
                        emit_progress(
                            progress,
                            events,
                            job.id,
                            "Dùng cache video gốc (bỏ qua tải)".to_string(),
                        );
                        break Ok(p);
                    }
                    cache::VerifyOutcome::Unavailable => {
                        let _ = db.release_job_cache_refs(job.id);
                        break Err(anyhow::anyhow!(
                            "FFprobe tạm thời không khả dụng khi xác minh cache gốc"
                        ));
                    }
                    cache::VerifyOutcome::Invalid => {
                        let _ = db.release_job_cache_refs(job.id);
                        let _ = db.fail_cache_build(&orig_key, "File cache gốc không hợp lệ");
                        continue;
                    }
                }
            }
            CacheClaimOutcome::Building => {
                emit_progress(
                    progress,
                    events,
                    job.id,
                    "Đang chờ job khác tải cùng video...".to_string(),
                );
                let notify = runtime.cache_coord.get_or_create_notify(&orig_key);
                tokio::select! {
                    _ = cancel_notify.notified() => break Err(anyhow::anyhow!("CANCELLED")),
                    _ = runtime.shutdown_notify.notified() => break Err(anyhow::anyhow!("SHUTDOWN")),
                    _ = notify.notified() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                }
                continue;
            }
            CacheClaimOutcome::Claimed => {
                let _dl_guard = match runtime
                    .download_limiter
                    .acquire_cancellable(
                        Some(&cancel_notify),
                        Some((db, job.id)),
                        &runtime.shutting_down,
                        &runtime.shutdown_notify,
                    )
                    .await
                {
                    Ok(g) => g,
                    Err(AcquireStop::Cancelled) => {
                        let _ = db.release_job_cache_refs(job.id);
                        let _ = db.fail_cache_build(&orig_key, "Job đã bị hủy khi chờ slot tải");
                        runtime.cache_coord.finish_notify(&orig_key);
                        break Err(anyhow::anyhow!("CANCELLED"));
                    }
                    Err(AcquireStop::Shutdown) => {
                        let _ = db.release_job_cache_refs(job.id);
                        let _ = db.fail_cache_build(&orig_key, "Tạm dừng do tắt tool");
                        runtime.cache_coord.finish_notify(&orig_key);
                        break Err(anyhow::anyhow!("SHUTDOWN"));
                    }
                };

                if is_job_cancelled(db, job.id) {
                    let _ = db.release_job_cache_refs(job.id);
                    let _ = db.fail_cache_build(&orig_key, "Job đã bị hủy khi chờ slot tải");
                    runtime.cache_coord.finish_notify(&orig_key);
                    break Err(anyhow::anyhow!("CANCELLED"));
                }

                let est_peak = cache::estimate_download_peak_bytes(
                    job.duration_secs,
                    cfg.cache.default_download_reserve_bytes,
                );
                let Some(disk_guard) = cache::ensure_and_reserve_disk_space(
                    cfg,
                    &cfg.cache,
                    db,
                    &runtime.cache_coord,
                    est_peak,
                )
                .await
                else {
                    let msg = "Ổ cứng không đủ dung lượng trống tối thiểu để tải video mới";
                    let _ = db.release_job_cache_refs(job.id);
                    let _ = db.fail_cache_build(&orig_key, msg);
                    runtime.cache_coord.finish_notify(&orig_key);
                    break Err(anyhow::anyhow!("DISK_FULL_WAIT: {msg}"));
                };

                runtime.cache_coord.record_miss("original");
                let disk_guard = Arc::new(tokio::sync::Mutex::new(disk_guard));

                emit_progress(progress, events, job.id, "Đang bắt đầu tải...".to_string());
                let temp_dir = cache::job_temp_dir(cfg, job.id);
                let cookie_args = cfg.yt_dlp_cookie_args();
                let job_id = job.id;
                let progress_clone = progress.cloned();
                let events_clone = events.cloned();
                let last_emit = Arc::new(Mutex::new(
                    std::time::Instant::now() - std::time::Duration::from_secs(1),
                ));

                // Cho phép force_kill_notify ngắt tiến trình con khi hết thời gian chờ shutdown
                let proc_cancel = Arc::new(Notify::new());
                let proc_cancel_fwd = Arc::clone(&proc_cancel);
                let job_cancel_fwd = Arc::clone(&cancel_notify);
                let force_kill_fwd = Arc::clone(&runtime.force_kill_notify);
                let fwd_handle = tokio::spawn(async move {
                    tokio::select! {
                        _ = job_cancel_fwd.notified() => { proc_cancel_fwd.notify_waiters(); }
                        _ = force_kill_fwd.notified() => { proc_cancel_fwd.notify_waiters(); }
                    }
                });

                // Theo dõi dung lượng ghi xuống temp_dir để giảm reservation (tránh tính trùng)
                let disk_guard_mon = Arc::clone(&disk_guard);
                let temp_dir_mon = temp_dir.clone();
                let mon_handle = tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        let written = cache::dir_files_bytes(&temp_dir_mon).await;
                        let remaining = est_peak.saturating_sub(written);
                        disk_guard_mon.lock().await.adjust_remaining(remaining);
                    }
                });

                let dl_res = downloader::download_video(
                    &cfg.yt_dlp_path,
                    &cookie_args,
                    &job.source_url,
                    &temp_dir,
                    cfg.scheduler.concurrent_fragments,
                    move |p| {
                        if let Some(ref map) = progress_clone {
                            map.lock().unwrap().insert(job_id, p.clone());
                        }
                        if let Some(ref tx) = events_clone {
                            let mut prev = last_emit.lock().unwrap();
                            if prev.elapsed() >= std::time::Duration::from_millis(250) {
                                *prev = std::time::Instant::now();
                                let _ = tx.send(JobEvent::Progress { job_id, progress: p });
                            }
                        }
                    },
                    Some(proc_cancel),
                )
                .await;

                mon_handle.abort();
                fwd_handle.abort();
                drop(disk_guard);

                match dl_res {
                    Ok(temp_file) => {
                        match cache::verify_video_file_outcome(&cfg.video_process.ffprobe_path, &temp_file).await {
                            cache::VerifyOutcome::Valid => {}
                            cache::VerifyOutcome::Unavailable => {
                                let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                                let msg = "FFprobe không khả dụng để xác minh file tải về";
                                let _ = db.release_job_cache_refs(job.id);
                                let _ = db.fail_cache_build(&orig_key, msg);
                                runtime.cache_coord.finish_notify(&orig_key);
                                break Err(anyhow::anyhow!("{msg}"));
                            }
                            cache::VerifyOutcome::Invalid => {
                                let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                                let msg = "File tải về không hợp lệ hoặc không có luồng video";
                                let _ = db.release_job_cache_refs(job.id);
                                let _ = db.fail_cache_build(&orig_key, msg);
                                runtime.cache_coord.finish_notify(&orig_key);
                                break Err(anyhow::anyhow!("{msg}"));
                            }
                        }

                        let _ = tokio::fs::create_dir_all(&orig_dir).await;
                        let staging = orig_path.with_extension("tmp.mp4");
                        let _ = tokio::fs::remove_file(&staging).await;
                        let move_res = match tokio::fs::rename(&temp_file, &staging).await {
                            Ok(()) => tokio::fs::rename(&staging, &orig_path).await,
                            Err(_) => {
                                if let Err(e) = tokio::fs::copy(&temp_file, &staging).await {
                                    Err(e)
                                } else {
                                    tokio::fs::rename(&staging, &orig_path).await
                                }
                            }
                        };
                        let _ = tokio::fs::remove_dir_all(&temp_dir).await;

                        match move_res {
                            Ok(()) => {
                                let meta = tokio::fs::metadata(&orig_path).await.ok();
                                let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                                let mtime_ns = tokio::fs::symlink_metadata(&orig_path)
                                    .await
                                    .ok()
                                    .and_then(|m| cache::file_mtime_ns(&m));
                                let content_hash = cache::sha256_file_streaming(&orig_path).await.ok();
                                let verified_at = Utc::now().to_rfc3339();

                                if let Err(e) = db.complete_cache_build_with_meta(
                                    &orig_key,
                                    &orig_path_str,
                                    size,
                                    content_hash.as_deref(),
                                    mtime_ns,
                                    Some(&verified_at),
                                ) {
                                    warn!("Không thể cập nhật cache DB cho {orig_key}: {e:#}");
                                    let _ = db.release_job_cache_refs(job.id);
                                    let _ = db.fail_cache_build(&orig_key, &format!("Lỗi DB: {e}"));
                                    runtime.cache_coord.finish_notify(&orig_key);
                                    break Err(e);
                                }
                                runtime.cache_coord.finish_notify(&orig_key);
                                break Ok(orig_path.clone());
                            }
                            Err(e) => {
                                let _ = tokio::fs::remove_file(&staging).await;
                                let msg = format!("Không thể lưu file vào original cache: {e}");
                                let _ = db.release_job_cache_refs(job.id);
                                let _ = db.fail_cache_build(&orig_key, &msg);
                                runtime.cache_coord.finish_notify(&orig_key);
                                break Err(anyhow::anyhow!("{msg}"));
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                        let msg = if runtime.is_shutting_down() {
                            "SHUTDOWN".to_string()
                        } else {
                            format!("{e:#}")
                        };
                        let _ = db.release_job_cache_refs(job.id);
                        let _ = db.fail_cache_build(&orig_key, &msg);
                        runtime.cache_coord.finish_notify(&orig_key);
                        break Err(anyhow::anyhow!("{msg}"));
                    }
                }
            }
        }
    };

    if let Some(map) = progress {
        map.lock().unwrap().remove(&job.id);
    }
    unregister_cancel_notify(cancel_map, job.id);

    match result {
        Ok(path) => {
            if job.download_only {
                let _ = tokio::fs::create_dir_all(&cfg.download_dir).await;
                let safe_title: String = job
                    .title
                    .chars()
                    .map(|c| {
                        if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .take(80)
                    .collect::<String>()
                    .trim()
                    .replace(' ', "_");
                let base_name = if safe_title.is_empty() {
                    format!("video_{}", job.id)
                } else {
                    format!("{safe_title}_{}", job.id)
                };
                let dest_path = cfg.download_dir.join(format!("{base_name}.mp4"));
                tokio::fs::copy(&path, &dest_path)
                    .await
                    .with_context(|| format!("Không thể lưu file tải về tới {}", dest_path.display()))?;
                let _ = db.release_job_cache_refs(job.id);
                let dest_str = dest_path.to_string_lossy().to_string();
                if db.mark_downloaded_only(job.id, &dest_str)? {
                    emit_status_changed(events, Some(job.id), "downloaded_only");
                    info!("Đã tải xong video (chỉ tải về) #{} -> {}", job.id, dest_str);
                }
                return Ok(dest_path);
            }
            let path_str = path.to_string_lossy().to_string();
            if db.mark_downloaded_conditional(job.id, &path_str, Some(&orig_key))? {
                emit_status_changed(events, Some(job.id), "downloaded");
                runtime.downloaded_notify.notify_one();
                info!("Đã tải xong video #{} -> {} (chuyển sang Downloaded)", job.id, path_str);
            }
            Ok(path)
        }
        Err(err) => {
            let msg = format!("{err:#}");
            if msg.contains("CANCELLED") || is_job_cancelled(db, job.id) {
                let _ = db.cancel_job(job.id);
                emit_status_changed(events, Some(job.id), "cancelled");
                anyhow::bail!("Đã hủy tải video #{}", job.id);
            }
            if msg.contains("SHUTDOWN") || runtime.is_shutting_down() {
                let _ = db.reset_job(job.id);
                anyhow::bail!("Tạm dừng tải video #{} do shutdown", job.id);
            }
            if msg.contains("DISK_FULL_WAIT") {
                let _ = db.schedule_retry(
                    job.id,
                    job.retry_count,
                    Utc::now() + Duration::seconds(60),
                    &msg,
                    JobStatus::Pending,
                );
                emit_status_changed(events, Some(job.id), "pending");
                return Err(err);
            }
            let _ = db.mark_failed(job.id, &msg);
            emit_status_changed(events, Some(job.id), "failed");
            Err(err)
        }
    }
}

/// Công đoạn 2 (Process Worker): kiểm tra cấu hình Fanpage & Processed Cache.
/// - Nếu không cần chỉnh sửa -> chuyển thẳng sang `Ready` (không chiếm slot encode).
/// - Nếu cần chỉnh sửa -> kiểm tra Processed Cache (singleflight), chạy FFmpeg từ Original (chỉ đọc) sang file riêng.
pub async fn process_job_stage(
    cfg: &AppConfig,
    db: &Database,
    job: &VideoJob,
    runtime: &WorkerRuntime,
    progress: Option<&ProgressMap>,
    cancel_map: Option<&CancelMap>,
    events: Option<&JobEventTx>,
) -> Result<PathBuf> {
    if runtime.is_shutting_down() {
        anyhow::bail!("SHUTDOWN");
    }
    if is_job_cancelled(db, job.id) {
        anyhow::bail!("CANCELLED");
    }

    let orig_path_str = job
        .local_path
        .as_deref()
        .context("Job chưa có đường dẫn file gốc để xử lý")?;
    let orig_path = PathBuf::from(orig_path_str);
    let orig_key = job
        .original_cache_key
        .clone()
        .unwrap_or_else(|| cache::original_cache_key(&job.source_url));

    match cache::verify_cached_video_fast(
        &cfg.video_process.ffprobe_path,
        &orig_path,
        db,
        Some(&orig_key),
    )
    .await
    {
        cache::VerifyOutcome::Valid => {}
        cache::VerifyOutcome::Unavailable => {
            anyhow::bail!(
                "FFprobe tạm thời không khả dụng để xác minh file gốc của job #{}",
                job.id
            );
        }
        cache::VerifyOutcome::Invalid => {
            let _ = db.mark_failed(job.id, "File video gốc bị thiếu hoặc hỏng");
            emit_status_changed(events, Some(job.id), "failed");
            anyhow::bail!("File video gốc của job #{} không tồn tại hoặc bị hỏng", job.id);
        }
    }

    let cancel_notify = register_cancel_notify(cancel_map, job.id);
    if is_job_cancelled(db, job.id) {
        unregister_cancel_notify(cancel_map, job.id);
        anyhow::bail!("CANCELLED");
    }

    if !db.claim_for_process(job.id)? {
        unregister_cancel_notify(cancel_map, job.id);
        anyhow::bail!("ALREADY_CLAIMED");
    }
    emit_status_changed(events, Some(job.id), "processing");

    let mut effective_proc_cfg = cfg.video_process.clone();
    let page_logo = if job.insert_logo {
        effective_proc_cfg.crf = 18;
        resolve_or_fetch_page_logo(cfg, db, &job.page_id).await
    } else {
        effective_proc_cfg.logo_path = None;
        effective_proc_cfg.use_page_avatar = false;
        None
    };
    if !crate::processor::needs_video_processing(&effective_proc_cfg, page_logo.as_deref()) {
        unregister_cancel_notify(cancel_map, job.id);
        if db.mark_ready_conditional(job.id, orig_path_str, None)? {
            emit_status_changed(events, Some(job.id), "ready");
            runtime.ready_notify.notify_one();
            info!("Job #{} không cần chỉnh sửa -> Ready ngay (dùng video gốc)", job.id);
        }
        return Ok(orig_path);
    }

    // Lấy SHA-256 nội dung file gốc từ DB (nếu file không đổi) hoặc tính streaming để tránh dùng nhầm processed cache cũ
    let orig_meta = tokio::fs::metadata(&orig_path).await.ok();
    let orig_size = orig_meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let orig_mtime_ns = tokio::fs::symlink_metadata(&orig_path)
        .await
        .ok()
        .and_then(|m| cache::file_mtime_ns(&m));
    let cached_orig_hash = db
        .get_cache_entry(&orig_key)
        .ok()
        .flatten()
        .filter(|rec| rec.file_size == orig_size && rec.file_mtime_ns == orig_mtime_ns)
        .and_then(|rec| rec.content_hash);
    let orig_content_hash = match cached_orig_hash {
        Some(h) if !h.is_empty() => h,
        _ => {
            let h = cache::sha256_file_streaming(&orig_path).await?;
            let now_str = Utc::now().to_rfc3339();
            let _ = db.update_cache_verification(&orig_key, orig_size, orig_mtime_ns, Some(&h), &now_str);
            h
        }
    };

    let logo_path = if job.insert_logo {
        crate::processor::resolve_logo_path(&effective_proc_cfg, page_logo.as_deref())
    } else {
        None
    };
    let proc_key = match cache::processed_cache_key(&orig_content_hash, &effective_proc_cfg, logo_path.as_deref()) {
        Ok(k) => k,
        Err(e) => {
            unregister_cancel_notify(cancel_map, job.id);
            let msg = format!("Lỗi đọc file logo: {e:#}");
            let _ = db.mark_failed(job.id, &msg);
            emit_status_changed(events, Some(job.id), "failed");
            return Err(e);
        }
    };
    let proc_dir = cache::processed_cache_dir(cfg);
    let proc_path = proc_dir.join(format!("{proc_key}.mp4"));
    let proc_path_str = proc_path.to_string_lossy().to_string();

    let result: Result<PathBuf> = loop {
        if runtime.is_shutting_down() {
            break Err(anyhow::anyhow!("SHUTDOWN"));
        }
        if is_job_cancelled(db, job.id) {
            break Err(anyhow::anyhow!("CANCELLED"));
        }

        match db.claim_cache_for_job(job.id, &proc_key, "processed", &proc_path_str)? {
            CacheClaimOutcome::Ready(cached_path) => {
                let p = PathBuf::from(&cached_path);
                let _reader = runtime.cache_coord.acquire_reader(&proc_key);
                match cache::verify_cached_video_fast(
                    &cfg.video_process.ffprobe_path,
                    &p,
                    db,
                    Some(&proc_key),
                )
                .await
                {
                    cache::VerifyOutcome::Valid => {
                        runtime.cache_coord.record_hit("processed");
                        emit_progress(
                            progress,
                            events,
                            job.id,
                            "Dùng cache video đã xử lý".to_string(),
                        );
                        break Ok(p);
                    }
                    cache::VerifyOutcome::Unavailable => {
                        let _ = db.release_job_cache_refs(job.id);
                        break Err(anyhow::anyhow!(
                            "FFprobe tạm thời không khả dụng khi xác minh processed cache"
                        ));
                    }
                    cache::VerifyOutcome::Invalid => {
                        let _ = db.release_job_cache_refs(job.id);
                        let _ = db.fail_cache_build(&proc_key, "File processed cache không hợp lệ");
                        continue;
                    }
                }
            }
            CacheClaimOutcome::Building => {
                emit_progress(
                    progress,
                    events,
                    job.id,
                    "Đang chờ encode cùng cấu hình...".to_string(),
                );
                let notify = runtime.cache_coord.get_or_create_notify(&proc_key);
                tokio::select! {
                    _ = cancel_notify.notified() => break Err(anyhow::anyhow!("CANCELLED")),
                    _ = runtime.shutdown_notify.notified() => break Err(anyhow::anyhow!("SHUTDOWN")),
                    _ = notify.notified() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                }
                continue;
            }
            CacheClaimOutcome::Claimed => {
                let _proc_guard = match runtime
                    .process_limiter
                    .acquire_cancellable(
                        Some(&cancel_notify),
                        Some((db, job.id)),
                        &runtime.shutting_down,
                        &runtime.shutdown_notify,
                    )
                    .await
                {
                    Ok(g) => g,
                    Err(AcquireStop::Cancelled) => {
                        let _ = db.release_job_cache_refs(job.id);
                        let _ = db.fail_cache_build(&proc_key, "Job đã bị hủy khi chờ slot xử lý");
                        runtime.cache_coord.finish_notify(&proc_key);
                        break Err(anyhow::anyhow!("CANCELLED"));
                    }
                    Err(AcquireStop::Shutdown) => {
                        let _ = db.release_job_cache_refs(job.id);
                        let _ = db.fail_cache_build(&proc_key, "Tạm dừng do tắt tool");
                        runtime.cache_coord.finish_notify(&proc_key);
                        break Err(anyhow::anyhow!("SHUTDOWN"));
                    }
                };

                if is_job_cancelled(db, job.id) {
                    let _ = db.release_job_cache_refs(job.id);
                    let _ = db.fail_cache_build(&proc_key, "Job đã bị hủy khi chờ slot xử lý");
                    runtime.cache_coord.finish_notify(&proc_key);
                    break Err(anyhow::anyhow!("CANCELLED"));
                }

                let est_peak = cache::estimate_encode_peak_bytes(orig_size);
                let Some(disk_guard) = cache::ensure_and_reserve_disk_space(
                    cfg,
                    &cfg.cache,
                    db,
                    &runtime.cache_coord,
                    est_peak,
                )
                .await
                else {
                    let msg = "Ổ cứng không đủ dung lượng trống tối thiểu để xử lý video";
                    let _ = db.release_job_cache_refs(job.id);
                    let _ = db.fail_cache_build(&proc_key, msg);
                    runtime.cache_coord.finish_notify(&proc_key);
                    break Err(anyhow::anyhow!("DISK_FULL_WAIT: {msg}"));
                };

                runtime.cache_coord.record_miss("processed");
                let disk_guard = Arc::new(tokio::sync::Mutex::new(disk_guard));
                let _reader_guard = runtime.cache_coord.acquire_reader(&orig_key);

                emit_progress(
                    progress,
                    events,
                    job.id,
                    "Đang xử lý video (FFmpeg)...".to_string(),
                );

                let _ = tokio::fs::create_dir_all(&proc_dir).await;
                let proc_tmp = proc_path.with_extension("tmp.mp4");
                let _ = tokio::fs::remove_file(&proc_tmp).await;

                let proc_cancel = Arc::new(Notify::new());
                let proc_cancel_fwd = Arc::clone(&proc_cancel);
                let job_cancel_fwd = Arc::clone(&cancel_notify);
                let force_kill_fwd = Arc::clone(&runtime.force_kill_notify);
                let fwd_handle = tokio::spawn(async move {
                    tokio::select! {
                        _ = job_cancel_fwd.notified() => { proc_cancel_fwd.notify_waiters(); }
                        _ = force_kill_fwd.notified() => { proc_cancel_fwd.notify_waiters(); }
                    }
                });

                let disk_guard_mon = Arc::clone(&disk_guard);
                let proc_tmp_mon = proc_tmp.clone();
                let mon_handle = tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        let written = tokio::fs::metadata(&proc_tmp_mon)
                            .await
                            .map(|m| m.len())
                            .unwrap_or(0);
                        let remaining = est_peak.saturating_sub(written);
                        disk_guard_mon.lock().await.adjust_remaining(remaining);
                    }
                });

                let proc_res = crate::processor::process_video_to(
                    &effective_proc_cfg,
                    &orig_path,
                    &proc_tmp,
                    page_logo.as_deref(),
                    Some(proc_cancel),
                )
                .await;

                mon_handle.abort();
                fwd_handle.abort();
                drop(disk_guard);

                match proc_res {
                    Ok(()) => {
                        match cache::verify_video_file_outcome(&cfg.video_process.ffprobe_path, &proc_tmp).await {
                            cache::VerifyOutcome::Valid => {}
                            cache::VerifyOutcome::Unavailable => {
                                let _ = tokio::fs::remove_file(&proc_tmp).await;
                                let msg = "FFprobe không khả dụng để xác minh file đầu ra FFmpeg";
                                let _ = db.release_job_cache_refs(job.id);
                                let _ = db.fail_cache_build(&proc_key, msg);
                                runtime.cache_coord.finish_notify(&proc_key);
                                break Err(anyhow::anyhow!("{msg}"));
                            }
                            cache::VerifyOutcome::Invalid => {
                                let _ = tokio::fs::remove_file(&proc_tmp).await;
                                let msg = "File đầu ra FFmpeg không hợp lệ";
                                let _ = db.release_job_cache_refs(job.id);
                                let _ = db.fail_cache_build(&proc_key, msg);
                                runtime.cache_coord.finish_notify(&proc_key);
                                break Err(anyhow::anyhow!("{msg}"));
                            }
                        }

                        if let Err(e) = tokio::fs::rename(&proc_tmp, &proc_path).await {
                            let _ = tokio::fs::remove_file(&proc_tmp).await;
                            let msg = format!("Không thể lưu file vào processed cache: {e}");
                            let _ = db.release_job_cache_refs(job.id);
                            let _ = db.fail_cache_build(&proc_key, &msg);
                            runtime.cache_coord.finish_notify(&proc_key);
                            break Err(anyhow::anyhow!("{msg}"));
                        }

                        let meta = tokio::fs::metadata(&proc_path).await.ok();
                        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                        let mtime_ns = tokio::fs::symlink_metadata(&proc_path)
                            .await
                            .ok()
                            .and_then(|m| cache::file_mtime_ns(&m));
                        let verified_at = Utc::now().to_rfc3339();

                        if let Err(e) = db.complete_cache_build_with_meta(
                            &proc_key,
                            &proc_path_str,
                            size,
                            None,
                            mtime_ns,
                            Some(&verified_at),
                        ) {
                            warn!("Không thể cập nhật processed cache DB cho {proc_key}: {e:#}");
                            let _ = tokio::fs::remove_file(&proc_path).await;
                            let _ = db.release_job_cache_refs(job.id);
                            let _ = db.fail_cache_build(&proc_key, &format!("Lỗi DB: {e}"));
                            runtime.cache_coord.finish_notify(&proc_key);
                            break Err(e);
                        }
                        runtime.cache_coord.finish_notify(&proc_key);
                        break Ok(proc_path.clone());
                    }
                    Err(e) => {
                        let _ = tokio::fs::remove_file(&proc_tmp).await;
                        let msg = if runtime.is_shutting_down() {
                            "SHUTDOWN".to_string()
                        } else {
                            format!("{e:#}")
                        };
                        let _ = db.release_job_cache_refs(job.id);
                        let _ = db.fail_cache_build(&proc_key, &msg);
                        runtime.cache_coord.finish_notify(&proc_key);
                        break Err(anyhow::anyhow!("{msg}"));
                    }
                }
            }
        }
    };

    if let Some(map) = progress {
        map.lock().unwrap().remove(&job.id);
    }
    unregister_cancel_notify(cancel_map, job.id);

    match result {
        Ok(path) => {
            let path_str = path.to_string_lossy().to_string();
            if db.mark_ready_conditional(job.id, &path_str, Some(&proc_key))? {
                emit_status_changed(events, Some(job.id), "ready");
                runtime.ready_notify.notify_one();
                info!("Đã xử lý xong video #{} -> {} (Ready)", job.id, path_str);
            }
            Ok(path)
        }
        Err(err) => {
            let msg = format!("{err:#}");
            if msg.contains("CANCELLED") || is_job_cancelled(db, job.id) {
                let _ = db.cancel_job(job.id);
                emit_status_changed(events, Some(job.id), "cancelled");
                anyhow::bail!("Đã hủy xử lý video #{}", job.id);
            }
            if msg.contains("SHUTDOWN") || runtime.is_shutting_down() {
                let _ = db.reset_job(job.id);
                anyhow::bail!("Tạm dừng xử lý video #{} do shutdown", job.id);
            }
            if msg.contains("DISK_FULL_WAIT") {
                let _ = db.schedule_retry(
                    job.id,
                    job.retry_count,
                    Utc::now() + Duration::seconds(60),
                    &msg,
                    JobStatus::Downloaded,
                );
                emit_status_changed(events, Some(job.id), "downloaded");
                return Err(err);
            }
            let _ = db.mark_failed(job.id, &msg);
            emit_status_changed(events, Some(job.id), "failed");
            Err(err)
        }
    }
}

fn is_job_cancelled(db: &Database, id: i64) -> bool {
    db.get_job(id)
        .ok()
        .flatten()
        .is_some_and(|j| j.status == JobStatus::Cancelled)
}

/// Tải (nếu cần), xử lý (nếu cần) và upload ngay một job lên Facebook Fanpage (đăng ngay lập tức).
pub async fn process_single_job(
    cfg: &AppConfig,
    db: &Database,
    fb: &FacebookClient,
    job: &VideoJob,
    runtime: Option<&WorkerRuntime>,
    progress: Option<&ProgressMap>,
    cancel_map: Option<&CancelMap>,
    events: Option<&JobEventTx>,
) -> Result<String> {
    let owned_rt;
    let rt = match runtime {
        Some(r) => r,
        None => {
            owned_rt = WorkerRuntime::from_config(cfg, db);
            &owned_rt
        }
    };
    upload_job_with_schedule(cfg, db, fb, job, None, rt, progress, cancel_map, events).await
}

/// Đẩy một job lên mục "Đã lên lịch" trực tiếp trên Facebook Fanpage.
pub async fn schedule_on_fb_job(
    cfg: &AppConfig,
    db: &Database,
    fb: &FacebookClient,
    job: &VideoJob,
    runtime: &WorkerRuntime,
    progress: Option<&ProgressMap>,
    cancel_map: Option<&CancelMap>,
    events: Option<&JobEventTx>,
) -> Result<String> {
    let ts = job.scheduled_at.timestamp();
    upload_job_with_schedule(cfg, db, fb, job, Some(ts), runtime, progress, cancel_map, events).await
}

enum VerifyUploadAction {
    AlreadyDone(String),
    ProceedUpload,
    DeferVerifying(String),
}

async fn verify_existing_fb_upload(
    fb: &FacebookClient,
    db: &Database,
    job: &VideoJob,
    events: Option<&JobEventTx>,
) -> Result<VerifyUploadAction> {
    let Some(ref raw_id) = job.fb_video_id else {
        return Ok(VerifyUploadAction::ProceedUpload);
    };
    let raw_id = raw_id.trim();
    if raw_id.is_empty() {
        return Ok(VerifyUploadAction::ProceedUpload);
    }

    // Trong chế độ `both`, nếu đã xong Video (`video:123`) và chưa bắt đầu Reel (chưa có `reel_pending:` / `reel:`),
    // chỉ cần tiếp tục bước Reel mà không tạo lại Video.
    if raw_id.starts_with("video:") && !raw_id.contains(",reel") && !job.fb_finish_attempted {
        return Ok(VerifyUploadAction::ProceedUpload);
    }

    let (check_vid, final_id, partial_video_prefix) = if let Some((v_part, r_part)) = raw_id.split_once(",reel_pending:") {
        let r_id = r_part.trim();
        (r_id.to_string(), format!("{v_part},reel:{r_id}"), Some(v_part.to_string()))
    } else if let Some((_, r_part)) = raw_id.split_once(",reel:") {
        (r_part.trim().to_string(), raw_id.to_string(), None)
    } else if let Some(v_id) = raw_id.strip_prefix("video:") {
        (v_id.trim().to_string(), raw_id.to_string(), None)
    } else {
        (raw_id.to_string(), raw_id.to_string(), None)
    };

    if check_vid.is_empty() {
        return Ok(VerifyUploadAction::ProceedUpload);
    }

    match fb.check_video_status(&check_vid).await {
        Ok(st) if st.published => {
            db.mark_published(job.id, &final_id)?;
            emit_status_changed(events, Some(job.id), "published");
            if let Err(e) = db.release_job_cache_refs(job.id) {
                warn!("Không thể giải phóng cache ref cho job #{}: {e:#}", job.id);
            }
            Ok(VerifyUploadAction::AlreadyDone(final_id))
        }
        Ok(st) if st.scheduled => {
            db.mark_scheduled_fb(job.id, &final_id)?;
            emit_status_changed(events, Some(job.id), "scheduled_fb");
            if let Err(e) = db.release_job_cache_refs(job.id) {
                warn!("Không thể giải phóng cache ref cho job #{}: {e:#}", job.id);
            }
            Ok(VerifyUploadAction::AlreadyDone(final_id))
        }
        Ok(st) if st.processing => Ok(VerifyUploadAction::DeferVerifying(format!(
            "Video {check_vid} đang được Facebook xử lý, chờ xác minh lại trước khi tạo phiên mới"
        ))),
        Ok(st) if !st.exists || st.errored => {
            if let Some(v_prefix) = partial_video_prefix {
                db.save_partial_fb_id(job.id, &v_prefix)?;
            } else {
                db.clear_upload_session(job.id)?;
            }
            Ok(VerifyUploadAction::ProceedUpload)
        }
        Ok(_) => {
            if job.fb_finish_attempted {
                Ok(VerifyUploadAction::DeferVerifying(format!(
                    "Phiên trước ({check_vid}) đã gửi bước finish nhưng chưa rõ trạng thái trên Facebook; giữ trạng thái verifying để tránh đăng trùng"
                )))
            } else {
                Ok(VerifyUploadAction::ProceedUpload)
            }
        }
        Err(e) => Ok(VerifyUploadAction::DeferVerifying(format!(
            "Chờ xác minh trạng thái video {check_vid} trên Facebook: {e:#}"
        ))),
    }
}

async fn upload_job_with_schedule(
    cfg: &AppConfig,
    db: &Database,
    fb: &FacebookClient,
    job: &VideoJob,
    scheduled_publish_time: Option<i64>,
    runtime: &WorkerRuntime,
    progress: Option<&ProgressMap>,
    cancel_map: Option<&CancelMap>,
    events: Option<&JobEventTx>,
) -> Result<String> {
    if runtime.is_shutting_down() {
        anyhow::bail!("SHUTDOWN");
    }
    if is_job_cancelled(db, job.id) {
        anyhow::bail!("CANCELLED");
    }

    let mut current_job = db.get_job(job.id)?.unwrap_or_else(|| job.clone());

    if current_job.status == JobStatus::Pending {
        download_job_stage(cfg, db, &current_job, runtime, progress, cancel_map, events).await?;
        current_job = db.get_job(job.id)?.unwrap_or(current_job);
    }

    if current_job.status == JobStatus::Downloaded {
        process_job_stage(cfg, db, &current_job, runtime, progress, cancel_map, events).await?;
        current_job = db.get_job(job.id)?.unwrap_or(current_job);
    }

    let local_path = PathBuf::from(
        current_job
            .local_path
            .as_deref()
            .context("Job chưa có file local để upload")?,
    );

    let active_cache_key = current_job
        .processed_cache_key
        .as_deref()
        .or(current_job.original_cache_key.as_deref());
    match cache::verify_cached_video_fast(
        &cfg.video_process.ffprobe_path,
        &local_path,
        db,
        active_cache_key,
    )
    .await
    {
        cache::VerifyOutcome::Valid => {}
        cache::VerifyOutcome::Unavailable => {
            anyhow::bail!(
                "FFprobe tạm thời không khả dụng để xác minh file trước upload: {}",
                local_path.display()
            );
        }
        cache::VerifyOutcome::Invalid => {
            let _ = db.mark_failed(job.id, "File video không tồn tại hoặc bị hỏng trước khi upload");
            emit_status_changed(events, Some(job.id), "failed");
            anyhow::bail!("File video không hợp lệ trước khi upload: {}", local_path.display());
        }
    }

    let cancel_notify = register_cancel_notify(cancel_map, job.id);

    let _upload_guard = match runtime
        .upload_limiter
        .acquire_cancellable(
            Some(&cancel_notify),
            Some((db, job.id)),
            &runtime.shutting_down,
            &runtime.shutdown_notify,
        )
        .await
    {
        Ok(g) => g,
        Err(AcquireStop::Cancelled) => {
            unregister_cancel_notify(cancel_map, job.id);
            let _ = db.cancel_job(job.id);
            emit_status_changed(events, Some(job.id), "cancelled");
            anyhow::bail!("CANCELLED");
        }
        Err(AcquireStop::Shutdown) => {
            unregister_cancel_notify(cancel_map, job.id);
            anyhow::bail!("SHUTDOWN");
        }
    };

    if is_job_cancelled(db, job.id) {
        unregister_cancel_notify(cancel_map, job.id);
        let _ = db.cancel_job(job.id);
        emit_status_changed(events, Some(job.id), "cancelled");
        anyhow::bail!("CANCELLED");
    }
    if !db.claim_for_upload(job.id)? {
        unregister_cancel_notify(cancel_map, job.id);
        anyhow::bail!("ALREADY_CLAIMED");
    }

    // Xác minh trước với Facebook nếu job đã từng có fb_video_id / session (tránh đăng trùng khi retry)
    match verify_existing_fb_upload(fb, db, &current_job, events).await {
        Ok(VerifyUploadAction::AlreadyDone(vid)) => {
            unregister_cancel_notify(cancel_map, job.id);
            return Ok(vid);
        }
        Ok(VerifyUploadAction::DeferVerifying(msg)) => {
            unregister_cancel_notify(cancel_map, job.id);
            let _ = db.mark_verifying(job.id, Utc::now() + Duration::seconds(60), &msg);
            emit_status_changed(events, Some(job.id), "verifying");
            anyhow::bail!("{msg}");
        }
        Ok(VerifyUploadAction::ProceedUpload) => {
            current_job = db.get_job(job.id)?.unwrap_or(current_job);
        }
        Err(e) => {
            unregister_cancel_notify(cancel_map, job.id);
            let msg = format!("Lỗi xác minh upload trước đó cho job #{}: {e:#}", job.id);
            let _ = db.mark_verifying(job.id, Utc::now() + Duration::seconds(60), &msg);
            emit_status_changed(events, Some(job.id), "verifying");
            anyhow::bail!("{msg}");
        }
    }

    // Giữ reader guard trên cache key đang dùng để dọn cache không xóa file khi đang stream upload
    let _reader_guard = current_job
        .processed_cache_key
        .as_deref()
        .or(current_job.original_cache_key.as_deref())
        .map(|k| runtime.cache_coord.acquire_reader(k));

    emit_status_changed(events, Some(job.id), "uploading");
    emit_progress(
        progress,
        events,
        job.id,
        "Đang kết nối Facebook...".to_string(),
    );

    info!(
        "Đang {} {} #{} '{}' lên Facebook...",
        if scheduled_publish_time.is_some() { "lên lịch" } else { "đăng" },
        current_job.post_type, current_job.id, current_job.title
    );

    let job_id = current_job.id;
    let post_type_str = current_job.post_type.clone();
    let progress_clone = progress.cloned();
    let events_clone = events.cloned();
    let last_emit = Arc::new(Mutex::new(
        std::time::Instant::now() - std::time::Duration::from_secs(1),
    ));
    let update_prog = move |p: String| {
        if let Some(ref map) = progress_clone {
            map.lock().unwrap().insert(job_id, p.clone());
        }
        if let Some(ref tx) = events_clone {
            let mut prev = last_emit.lock().unwrap();
            if prev.elapsed() >= std::time::Duration::from_millis(250) {
                *prev = std::time::Instant::now();
                let _ = tx.send(JobEvent::Progress {
                    job_id,
                    progress: p,
                });
            }
        }
    };

    let resume_pair = current_job
        .fb_video_id
        .as_deref()
        .map(|id| {
            id.split(",reel_pending:")
                .nth(1)
                .unwrap_or(id)
        })
        .zip(current_job.fb_upload_session.as_deref());

    let upload_fut = async {
        match current_job.post_type.as_str() {
            "reel" => {
                if let Some(map) = progress {
                    map.lock()
                        .unwrap()
                        .insert(job_id, "Đang stream Facebook Reel...".to_string());
                }
                let prog_cb = update_prog.clone();
                fb.upload_reel(
                    &local_path,
                    &current_job.caption,
                    scheduled_publish_time,
                    resume_pair,
                    prog_cb,
                    |vid, sess| db.save_upload_session_typed(job_id, vid, sess, Some("reel")),
                    || db.mark_upload_finish_attempted(job_id, Some("reel")),
                )
                .await
            }
            "both" => {
                let existing_vid = current_job
                    .fb_video_id
                    .as_deref()
                    .and_then(|s| s.strip_prefix("video:"))
                    .and_then(|s| s.split(',').next())
                    .map(str::to_string);

                let vid_res = if let Some(v) = existing_vid {
                    info!("Job #{} đã có Video ({v}) từ trước, bỏ qua upload Video và tiếp tục upload Reel...", job.id);
                    Ok(v)
                } else {
                    let res = fb
                        .upload_video(
                            &local_path,
                            &current_job.title,
                            &current_job.caption,
                            scheduled_publish_time,
                            resume_pair,
                            update_prog.clone(),
                            |vid, sess| db.save_upload_session_typed(job_id, vid, sess, Some("video")),
                            || db.mark_upload_finish_attempted(job_id, Some("video")),
                        )
                        .await;
                    if let Ok(ref v) = res {
                        db.save_partial_fb_id(job.id, &format!("video:{v}"))?;
                    }
                    res
                };

                match vid_res {
                    Ok(v) => {
                        emit_progress(
                            progress,
                            events,
                            job_id,
                            "Đã xong Video, đang stream Reel...".to_string(),
                        );
                        let reel_resume = current_job
                            .fb_video_id
                            .as_deref()
                            .and_then(|s| s.split(",reel_pending:").nth(1))
                            .zip(current_job.fb_upload_session.as_deref());
                        match fb
                            .upload_reel(
                                &local_path,
                                &current_job.caption,
                                scheduled_publish_time,
                                reel_resume,
                                update_prog,
                                |vid, sess| db.save_upload_session_typed(job_id, vid, sess, Some("reel")),
                                || db.mark_upload_finish_attempted(job_id, Some("reel")),
                            )
                            .await
                        {
                            Ok(r) => Ok(format!("video:{v},reel:{r}")),
                            Err(e) => Err(anyhow::anyhow!(
                                "Đã đăng Video ({v}) nhưng đăng Reel thất bại: {e:#}"
                            )),
                        }
                    }
                    Err(e) => Err(e),
                }
            }
            _ => {
                fb.upload_video(
                    &local_path,
                    &current_job.title,
                    &current_job.caption,
                    scheduled_publish_time,
                    resume_pair,
                    update_prog,
                    |vid, sess| db.save_upload_session_typed(job_id, vid, sess, Some(&post_type_str)),
                    || db.mark_upload_finish_attempted(job_id, Some(&post_type_str)),
                )
                .await
            }
        }
    };

    let upload_result = tokio::select! {
        _ = cancel_notify.notified() => {
            if let Some(map) = progress {
                map.lock().unwrap().remove(&job.id);
            }
            unregister_cancel_notify(cancel_map, job.id);
            let _ = db.cancel_job(job.id);
            emit_status_changed(events, Some(job.id), "cancelled");
            anyhow::bail!("Upload job #{} đã bị ngắt theo yêu cầu", job.id);
        }
        _ = runtime.force_kill_notify.notified() => {
            if let Some(map) = progress {
                map.lock().unwrap().remove(&job.id);
            }
            unregister_cancel_notify(cancel_map, job.id);
            anyhow::bail!("SHUTDOWN");
        }
        res = upload_fut => res,
    };

    if let Some(map) = progress {
        map.lock().unwrap().remove(&job.id);
    }
    unregister_cancel_notify(cancel_map, job.id);

    match upload_result {
        Ok(fb_video_id) => {
            let db_res = if scheduled_publish_time.is_some() {
                db.mark_scheduled_fb(job.id, &fb_video_id)
            } else {
                db.mark_published(job.id, &fb_video_id)
            };
            if let Err(e) = db_res {
                error!(
                    "[job={} stage=upload fb_id={}] Facebook đã thành công nhưng lỗi ghi DB: {e:#}. Chuyển sang verifying để đối chiếu.",
                    job.id, fb_video_id
                );
                let _ = db.mark_verifying(
                    job.id,
                    Utc::now() + Duration::seconds(15),
                    &format!("Facebook đã nhận ({fb_video_id}) nhưng lỗi ghi DB: {e}"),
                );
                return Err(e);
            }

            if scheduled_publish_time.is_some() {
                emit_status_changed(events, Some(job.id), "scheduled_fb");
                info!(
                    "Đã lên lịch thẳng lên Facebook cho job #{}! ID: {}",
                    job.id, fb_video_id
                );
            } else {
                emit_status_changed(events, Some(job.id), "published");
                info!(
                    "Đăng thành công video #{}! Facebook Video ID: {}",
                    job.id, fb_video_id
                );
            }
            if let Err(e) = db.release_job_cache_refs(job.id) {
                warn!("[job={} stage=upload] Không thể giải phóng cache ref sau khi đăng: {e:#}", job.id);
            }
            Ok(fb_video_id)
        }
        Err(err) => {
            let msg = format!("{err:#}");
            if msg.contains("SHUTDOWN") || runtime.is_shutting_down() {
                let latest = db.get_job(job.id).ok().flatten();
                if latest.as_ref().is_some_and(|j| j.fb_finish_attempted) {
                    let _ = db.mark_verifying(
                        job.id,
                        Utc::now() + Duration::seconds(30),
                        "Tạm dừng khi đang xác nhận finish trên Facebook",
                    );
                } else if latest.as_ref().is_none_or(|j| j.fb_video_id.is_none()) {
                    let _ = db.reset_job(job.id);
                }
                return Err(err);
            }

            // Nếu đã gửi bước `finish` nhưng mất phản hồi/timeout/lỗi tạm thời -> chuyển `verifying` thay vì retry upload!
            let finish_attempted = db
                .get_job(job.id)
                .ok()
                .flatten()
                .is_some_and(|j| j.fb_finish_attempted);
            let err_kind = crate::facebook::classify_fb_error(&msg);

            if finish_attempted && matches!(err_kind, crate::facebook::FbErrorKind::Transient | crate::facebook::FbErrorKind::RateLimit { .. }) {
                let verify_msg = format!("Mất phản hồi sau bước finish, chuyển sang xác minh Facebook: {msg}");
                let _ = db.mark_verifying(job.id, Utc::now() + Duration::seconds(30), &verify_msg);
                emit_status_changed(events, Some(job.id), "verifying");
                return Err(err);
            }

            match err_kind {
                crate::facebook::FbErrorKind::TokenExpired => {
                    warn!("Token Fanpage {} đã hết hạn! Tạm dừng Fanpage.", job.page_id);
                    let _ = db.set_page_paused(
                        &job.page_id,
                        true,
                        Some("Token Fanpage hết hạn hoặc không hợp lệ — vui lòng cập nhật token."),
                    );
                    let _ = db.mark_failed(job.id, &msg);
                    emit_status_changed(events, Some(job.id), "failed");
                }
                crate::facebook::FbErrorKind::RateLimit { retry_after_secs } => {
                    let wait_secs = retry_after_secs.unwrap_or(15 * 60).max(60) as i64;
                    let retry_at = Utc::now() + Duration::seconds(wait_secs);
                    let _ = db.schedule_retry(
                        job.id,
                        current_job.retry_count + 1,
                        retry_at,
                        &msg,
                        JobStatus::Ready,
                    );
                    emit_status_changed(events, Some(job.id), "ready");
                }
                crate::facebook::FbErrorKind::Transient if current_job.retry_count < 5 => {
                    let delay = compute_backoff_secs(current_job.retry_count, job.id);
                    let retry_at = Utc::now() + Duration::seconds(delay);
                    warn!(
                        "Upload job #{} gặp lỗi tạm thời (lần {}/5), tự thử lại sau {}s: {}",
                        job.id,
                        current_job.retry_count + 1,
                        delay,
                        msg
                    );
                    let _ = db.schedule_retry(
                        job.id,
                        current_job.retry_count + 1,
                        retry_at,
                        &msg,
                        JobStatus::Ready,
                    );
                    emit_status_changed(events, Some(job.id), "ready");
                }
                _ => {
                    let _ = db.mark_failed(job.id, &msg);
                    emit_status_changed(events, Some(job.id), "failed");
                }
            }
            Err(err)
        }
    }
}

/// Khôi phục trạng thái job & cache khi khởi động lại, đối chiếu các job `uploading` với Facebook.
pub async fn recover_on_startup(
    cfg: &AppConfig,
    db: &Database,
    default_fb: Option<&FacebookClient>,
) {
    if let Err(e) = cache::reconcile_on_startup(cfg, db).await {
        warn!("Lỗi đối chiếu cache khi khởi động: {e:#}");
    }

    let stuck_uploading = db.find_interrupted_uploading_jobs().unwrap_or_default();
    for job in stuck_uploading {
        let Some(ref vid) = job.fb_video_id else {
            if job.fb_finish_attempted {
                let _ = db.mark_verifying(
                    job.id,
                    Utc::now() + Duration::seconds(30),
                    "Gián đoạn khi đang hoàn tất upload Facebook (chưa có video_id)",
                );
            } else {
                let _ = db.mark_ready(job.id, job.local_path.as_deref().unwrap_or(""));
            }
            continue;
        };

        if let Some(fb) = resolve_fb_for_job(cfg, db, &job, default_fb) {
            match verify_existing_fb_upload(&fb, db, &job, None).await {
                Ok(VerifyUploadAction::AlreadyDone(confirmed_id)) => {
                    info!("Khôi phục job #{}: Facebook xác nhận đã đăng/lên lịch ({confirmed_id})", job.id);
                    continue;
                }
                Ok(VerifyUploadAction::DeferVerifying(msg)) => {
                    let _ = db.mark_verifying(job.id, Utc::now() + Duration::seconds(30), &msg);
                    continue;
                }
                Ok(VerifyUploadAction::ProceedUpload) => {
                    if !job.fb_finish_attempted {
                        let _ = db.mark_ready(job.id, job.local_path.as_deref().unwrap_or(""));
                        continue;
                    }
                }
                Err(e) => {
                    let _ = db.mark_verifying(
                        job.id,
                        Utc::now() + Duration::seconds(60),
                        &format!("Chờ đối chiếu sau khi khởi động lại ({vid}): {e:#}"),
                    );
                    continue;
                }
            }
        }
        // Không xác nhận được khi khởi động lại -> giữ trạng thái verifying/failed an toàn, không tự đăng lại mù quáng
        if job.fb_finish_attempted {
            let _ = db.mark_verifying(
                job.id,
                Utc::now() + Duration::seconds(60),
                "Gián đoạn khi đang hoàn tất upload Facebook (chờ xác minh trước khi thử lại)",
            );
        } else {
            let _ = db.mark_failed(
                job.id,
                "Gián đoạn khi đang upload Facebook (đã giữ file & video_id để kiểm tra trước khi thử lại)",
            );
        }
    }

    if let Ok(n) = db.reset_stuck_jobs() {
        if n > 0 {
            info!("Đã khôi phục {n} job bị gián đoạn về trạng thái chờ hợp lệ.");
        }
    }
}

/// Vòng lặp scheduler chạy nền: tách riêng 3 Worker (Download, Process, Upload) + dọn Cache định kỳ.
pub async fn run_scheduler_loop(
    cfg: AppConfig,
    db: Database,
    fb: FacebookClient,
) -> Result<()> {
    let db = Arc::new(db);
    let runtime = Arc::new(WorkerRuntime::from_config(&cfg, &db));
    run_scheduler_loop_arc(cfg, db, Some(fb), runtime, None, None, None).await
}

/// Phiên bản dùng `Arc<Database>` + `Arc<WorkerRuntime>` dùng chung với Web UI.
pub async fn run_scheduler_loop_arc(
    cfg: AppConfig,
    db: Arc<Database>,
    default_fb: Option<FacebookClient>,
    runtime: Arc<WorkerRuntime>,
    progress: Option<ProgressMap>,
    cancel_map: Option<CancelMap>,
    events: Option<JobEventTx>,
) -> Result<()> {
    recover_on_startup(&cfg, &db, default_fb.as_ref()).await;

    info!(
        "Scheduler 3-Worker đã khởi động (DL={}, Proc={}, UL={}, chu kỳ={}s)",
        runtime.download_limiter.limit(),
        runtime.process_limiter.limit(),
        runtime.upload_limiter.limit(),
        cfg.scheduler.poll_interval_secs
    );

    let dl_fut = run_download_worker(
        cfg.clone(),
        Arc::clone(&db),
        Arc::clone(&runtime),
        progress.clone(),
        cancel_map.clone(),
        events.clone(),
    );
    let proc_fut = run_process_worker(
        cfg.clone(),
        Arc::clone(&db),
        Arc::clone(&runtime),
        progress.clone(),
        cancel_map.clone(),
        events.clone(),
    );
    let upload_fut = run_upload_worker(
        cfg.clone(),
        Arc::clone(&db),
        default_fb,
        Arc::clone(&runtime),
        progress,
        cancel_map,
        events,
    );
    let shutdown_timeout = std::time::Duration::from_secs(cfg.scheduler.shutdown_timeout_secs.max(3));
    let cache_fut = run_cache_cleanup_worker(cfg, db, Arc::clone(&runtime));

    tokio::select! {
        _ = wait_for_shutdown_signal() => {
            info!("Nhận tín hiệu dừng. Đang ngừng nhận job mới và chờ worker hoàn tất...");
            runtime.request_shutdown();
        }
        _ = runtime.shutdown_notify.notified() => {
            info!("Đang ngừng nhận job mới và chờ worker hoàn tất...");
        }
        _ = async { tokio::join!(dl_fut, proc_fut, upload_fut, cache_fut) } => {}
    }

    let deadline = tokio::time::Instant::now() + shutdown_timeout;
    while runtime.spawned_tasks_count() > 0 && tokio::time::Instant::now() < deadline {
        tokio::select! {
            _ = runtime.tasks_done_notify.notified() => {}
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {}
        }
    }
    if runtime.spawned_tasks_count() > 0 {
        warn!(
            "Hết thời gian chờ shutdown ({}s) khi còn {} task đang chạy. Đang thu hồi tiến trình con...",
            shutdown_timeout.as_secs(),
            runtime.spawned_tasks_count()
        );
        runtime.force_kill_notify.notify_waiters();
        let kill_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while runtime.spawned_tasks_count() > 0 && tokio::time::Instant::now() < kill_deadline {
            tokio::select! {
                _ = runtime.tasks_done_notify.notified() => {}
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
            }
        }
    }

    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut sigterm) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = sigterm.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn run_download_worker(
    cfg: AppConfig,
    db: Arc<Database>,
    runtime: Arc<WorkerRuntime>,
    progress: Option<ProgressMap>,
    cancel_map: Option<CancelMap>,
    events: Option<JobEventTx>,
) {
    if !cfg.scheduler.prefetch_downloads {
        return;
    }

    let slot_freed = Arc::new(Notify::new());
    let poll_interval = std::time::Duration::from_secs(cfg.scheduler.poll_interval_secs.clamp(5, 10));

    loop {
        if runtime.is_shutting_down() {
            break;
        }
        if !cache::ensure_disk_space_or_cleanup(&cfg, &cfg.cache, &db, &runtime.cache_coord).await {
            warn!("Ổ cứng gần đầy (< {} MB trống). Tạm dừng nhận job tải mới trong 30s...", cfg.cache.min_free_disk_bytes / (1024 * 1024));
            tokio::select! {
                _ = runtime.shutdown_notify.notified() => break,
                _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => continue,
            }
        }
        let max_dq = runtime.max_downloaded_queue.load(Ordering::Relaxed);
        let cur_dq = db.count_downloaded_and_processing().unwrap_or(0);
        let admitted_now = runtime.download_admission.active();

        if cur_dq + admitted_now < max_dq {
            let batch_limit = (runtime.download_admission.limit().saturating_sub(admitted_now) * 3).max(8);
            match db.find_prefetch_jobs_limited(Some(batch_limit)) {
                Ok(prefetch_jobs) => {
                    for job in interleave_by_page(prefetch_jobs) {
                        if runtime.is_shutting_down() {
                            break;
                        }
                        let Some(admit) = runtime.download_admission.try_acquire() else {
                            break;
                        };
                        let cur_dq = db.count_downloaded_and_processing().unwrap_or(0);
                        let in_flight_before = runtime.download_admission.active().saturating_sub(1);
                        if cur_dq + in_flight_before >= runtime.max_downloaded_queue.load(Ordering::Relaxed) {
                            drop(admit);
                            break;
                        }
                        let admit_guard = AdmissionGuard::new(admit, Some(Arc::clone(&slot_freed)));
                        let task_guard = runtime.track_task();
                        let bg_cfg = cfg.clone();
                        let bg_db = Arc::clone(&db);
                        let bg_rt = Arc::clone(&runtime);
                        let bg_progress = progress.clone();
                        let bg_cancel = cancel_map.clone();
                        let bg_events = events.clone();
                        tokio::spawn(async move {
                            let _task_guard = task_guard;
                            let _admit_guard = admit_guard;
                            if let Err(e) = download_job_stage(
                                &bg_cfg,
                                &bg_db,
                                &job,
                                &bg_rt,
                                bg_progress.as_ref(),
                                bg_cancel.as_ref(),
                                bg_events.as_ref(),
                            )
                            .await
                            {
                                let msg = format!("{e:#}");
                                if !msg.contains("ALREADY_CLAIMED") && !msg.contains("SHUTDOWN") {
                                    error!("Lỗi tải video #{}: {msg}", job.id);
                                }
                            }
                        });
                    }
                }
                Err(e) => error!("Lỗi truy vấn prefetch jobs: {e:#}"),
            }
        }

        tokio::select! {
            _ = runtime.shutdown_notify.notified() => break,
            _ = runtime.pending_notify.notified() => {}
            _ = slot_freed.notified() => {}
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }
}

async fn run_process_worker(
    cfg: AppConfig,
    db: Arc<Database>,
    runtime: Arc<WorkerRuntime>,
    progress: Option<ProgressMap>,
    cancel_map: Option<CancelMap>,
    events: Option<JobEventTx>,
) {
    let slot_freed = Arc::new(Notify::new());
    let poll_interval = std::time::Duration::from_secs(cfg.scheduler.poll_interval_secs.clamp(5, 10));

    loop {
        if runtime.is_shutting_down() {
            break;
        }
        if !cache::ensure_disk_space_or_cleanup(&cfg, &cfg.cache, &db, &runtime.cache_coord).await {
            warn!("Ổ cứng gần đầy (< {} MB trống). Tạm dừng nhận job encode mới trong 30s...", cfg.cache.min_free_disk_bytes / (1024 * 1024));
            tokio::select! {
                _ = runtime.shutdown_notify.notified() => break,
                _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => continue,
            }
        }
        let max_rq = runtime.max_ready_queue.load(Ordering::Relaxed);
        let cur_rq = db.count_ready_and_uploading().unwrap_or(0);
        let admitted_now = runtime.process_admission.active();

        if cur_rq + admitted_now < max_rq {
            let batch_limit = (runtime.process_admission.limit().saturating_sub(admitted_now) * 3).max(8);
            match db.find_downloaded_jobs_limited(Some(batch_limit)) {
                Ok(downloaded_jobs) => {
                    for job in interleave_by_page(downloaded_jobs) {
                        if runtime.is_shutting_down() {
                            break;
                        }
                        let Some(admit) = runtime.process_admission.try_acquire() else {
                            break;
                        };
                        let cur_rq = db.count_ready_and_uploading().unwrap_or(0);
                        let in_flight_before = runtime.process_admission.active().saturating_sub(1);
                        if cur_rq + in_flight_before >= runtime.max_ready_queue.load(Ordering::Relaxed) {
                            drop(admit);
                            break;
                        }
                        let admit_guard = AdmissionGuard::new(admit, Some(Arc::clone(&slot_freed)));
                        let task_guard = runtime.track_task();
                        let bg_cfg = cfg.clone();
                        let bg_db = Arc::clone(&db);
                        let bg_rt = Arc::clone(&runtime);
                        let bg_progress = progress.clone();
                        let bg_cancel = cancel_map.clone();
                        let bg_events = events.clone();
                        tokio::spawn(async move {
                            let _task_guard = task_guard;
                            let _admit_guard = admit_guard;
                            if let Err(e) = process_job_stage(
                                &bg_cfg,
                                &bg_db,
                                &job,
                                &bg_rt,
                                bg_progress.as_ref(),
                                bg_cancel.as_ref(),
                                bg_events.as_ref(),
                            )
                            .await
                            {
                                let msg = format!("{e:#}");
                                if !msg.contains("ALREADY_CLAIMED") && !msg.contains("SHUTDOWN") {
                                    error!("Lỗi xử lý video #{}: {msg}", job.id);
                                }
                            }
                        });
                    }
                }
                Err(e) => error!("Lỗi truy vấn downloaded jobs: {e:#}"),
            }
        }

        tokio::select! {
            _ = runtime.shutdown_notify.notified() => break,
            _ = runtime.downloaded_notify.notified() => {}
            _ = slot_freed.notified() => {}
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }
}

async fn run_upload_worker(
    cfg: AppConfig,
    db: Arc<Database>,
    default_fb: Option<FacebookClient>,
    runtime: Arc<WorkerRuntime>,
    progress: Option<ProgressMap>,
    cancel_map: Option<CancelMap>,
    events: Option<JobEventTx>,
) {
    const MAX_FB_SCHEDULED_PER_PAGE: usize = 45;
    let poll_interval = std::time::Duration::from_secs(cfg.scheduler.poll_interval_secs.clamp(5, 15));
    let mut next_allowed_by_page: HashMap<String, DateTime<Utc>> = HashMap::new();

    loop {
        if runtime.is_shutting_down() {
            break;
        }
        if let Ok(verifying_jobs) = db.find_verifying_jobs(Utc::now()) {
            for job in verifying_jobs {
                if runtime.is_shutting_down() {
                    break;
                }
                let Some(fb) = resolve_fb_for_job(&cfg, &db, &job, default_fb.as_ref()) else {
                    continue;
                };
                match verify_existing_fb_upload(&fb, &db, &job, events.as_ref()).await {
                    Ok(VerifyUploadAction::AlreadyDone(_)) => {}
                    Ok(VerifyUploadAction::ProceedUpload) => {
                        if !job.fb_finish_attempted {
                            let _ = db.mark_ready(job.id, job.local_path.as_deref().unwrap_or(""));
                            emit_status_changed(events.as_ref(), Some(job.id), "ready");
                        } else {
                            let _ = db.mark_failed(
                                job.id,
                                "Phiên upload trước không tồn tại hoặc đã hết hạn; vui lòng kiểm tra Facebook trước khi thử lại",
                            );
                            emit_status_changed(events.as_ref(), Some(job.id), "failed");
                        }
                    }
                    Ok(VerifyUploadAction::DeferVerifying(msg)) => {
                        if job.retry_count >= 10 {
                            let _ = db.mark_failed(
                                job.id,
                                &format!("Không thể xác minh trạng thái trên Facebook sau nhiều lần thử (giữ nguyên video_id để tránh đăng trùng): {msg}"),
                            );
                            emit_status_changed(events.as_ref(), Some(job.id), "failed");
                        } else {
                            let _ = db.schedule_retry(
                                job.id,
                                job.retry_count + 1,
                                Utc::now() + Duration::seconds(120),
                                &msg,
                                JobStatus::Verifying,
                            );
                        }
                    }
                    Err(e) => {
                        let msg = format!("Chờ xác minh trên Facebook: {e:#}");
                        let _ = db.mark_verifying(job.id, Utc::now() + Duration::seconds(120), &msg);
                    }
                }
            }
        }

        if cfg.scheduler.schedule_on_facebook {
            let now = Utc::now();
            let mut fb_scheduled_counts: HashMap<String, usize> = HashMap::new();
            match db.find_fb_schedulable_jobs(now + Duration::minutes(11), now + Duration::days(29)) {
                Ok(sched_jobs) => {
                    for job in interleave_by_page(sched_jobs) {
                        if next_allowed_by_page
                            .get(&job.page_id)
                            .is_some_and(|until| Utc::now() < *until)
                        {
                            continue;
                        }
                        let count = match fb_scheduled_counts.get(&job.page_id) {
                            Some(&c) => c,
                            None => {
                                let c = db
                                    .count_future_fb_scheduled(&job.page_id, Utc::now())
                                    .unwrap_or(0);
                                fb_scheduled_counts.insert(job.page_id.clone(), c);
                                c
                            }
                        };
                        if count >= MAX_FB_SCHEDULED_PER_PAGE {
                            continue;
                        }
                        let Some(fb) = resolve_fb_for_job(&cfg, &db, &job, default_fb.as_ref()) else {
                            continue;
                        };
                        match schedule_on_fb_job(
                            &cfg,
                            &db,
                            &fb,
                            &job,
                            &runtime,
                            progress.as_ref(),
                            cancel_map.as_ref(),
                            events.as_ref(),
                        )
                        .await
                        {
                            Ok(_) => {
                                *fb_scheduled_counts.entry(job.page_id.clone()).or_insert(0) += 1;
                                next_allowed_by_page
                                    .insert(job.page_id.clone(), Utc::now() + Duration::seconds(180));
                            }
                            Err(e) => {
                                let msg = format!("{e:#}");
                                if !msg.contains("ALREADY_CLAIMED") {
                                    error!("Lỗi lên lịch trên Facebook cho job #{}: {msg}", job.id);
                                }
                                if msg.contains("code=Some(368)")
                                    || msg.contains("1390008")
                                    || msg.contains("spam")
                                {
                                    warn!(
                                        "Page {} đang bị giới hạn tần suất (code 368). Tạm nghỉ 15 phút...",
                                        job.page_id
                                    );
                                    next_allowed_by_page
                                        .insert(job.page_id.clone(), Utc::now() + Duration::minutes(15));
                                }
                            }
                        }
                    }
                }
                Err(e) => error!("Lỗi truy vấn fb schedulable jobs: {e:#}"),
            }
        }

        match db.find_due_jobs(Utc::now()) {
            Ok(due_jobs) => {
                for job in interleave_by_page(due_jobs) {
                    if next_allowed_by_page
                        .get(&job.page_id)
                        .is_some_and(|until| Utc::now() < *until)
                    {
                        continue;
                    }
                    let Some(fb) = resolve_fb_for_job(&cfg, &db, &job, default_fb.as_ref()) else {
                        continue;
                    };
                    match process_single_job(
                        &cfg,
                        &db,
                        &fb,
                        &job,
                        Some(&runtime),
                        progress.as_ref(),
                        cancel_map.as_ref(),
                        events.as_ref(),
                    )
                    .await
                    {
                        Ok(_) => {
                            next_allowed_by_page
                                .insert(job.page_id.clone(), Utc::now() + Duration::seconds(30));
                        }
                        Err(e) => {
                            let msg = format!("{err:#}", err = e);
                            if !msg.contains("ALREADY_CLAIMED") {
                                error!("Lỗi đăng video #{}: {msg}", job.id);
                            }
                            if msg.contains("code=Some(368)")
                                || msg.contains("1390008")
                                || msg.contains("spam")
                            {
                                warn!(
                                    "Page {} đang bị giới hạn tần suất (code 368). Tạm nghỉ 15 phút...",
                                    job.page_id
                                );
                                next_allowed_by_page
                                    .insert(job.page_id.clone(), Utc::now() + Duration::minutes(15));
                            }
                        }
                    }
                }
            }
            Err(e) => error!("Lỗi truy vấn due jobs: {e:#}"),
        }

        tokio::select! {
            _ = runtime.shutdown_notify.notified() => break,
            _ = runtime.ready_notify.notified() => {}
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }
}

async fn run_cache_cleanup_worker(
    cfg: AppConfig,
    db: Arc<Database>,
    runtime: Arc<WorkerRuntime>,
) {
    let cache_cfg: CacheConfig = cfg.cache.clone();
    let interval = std::time::Duration::from_secs(cache_cfg.cleanup_interval_secs.max(60));
    loop {
        if runtime.is_shutting_down() {
            break;
        }
        if let Err(e) = cache::run_cache_cleanup_once(&cfg, &cache_cfg, &db, &runtime.cache_coord).await {
            warn!("Lỗi dọn cache định kỳ: {e:#}");
        }
        tokio::select! {
            _ = runtime.shutdown_notify.notified() => break,
            _ = tokio::time::sleep(interval) => {}
        }
    }
}

fn resolve_fb_for_job(
    cfg: &AppConfig,
    db: &Database,
    job: &VideoJob,
    default_fb: Option<&FacebookClient>,
) -> Option<FacebookClient> {
    if !job.page_id.is_empty() {
        if let Ok(Some(page)) = db.get_page(&job.page_id) {
            return Some(FacebookClient::new(
                FacebookCredentials {
                    page_id: page.id,
                    access_token: page.access_token,
                },
                cfg.facebook.clone(),
            ));
        }
    }
    default_fb.cloned()
}

async fn resolve_or_fetch_page_logo(
    cfg: &AppConfig,
    db: &Database,
    page_id: &str,
) -> Option<PathBuf> {
    if !cfg.video_process.use_page_avatar || page_id.trim().is_empty() {
        return None;
    }
    if let Some(ref custom) = cfg.video_process.logo_path {
        if !custom.to_string_lossy().trim().is_empty() && custom.is_file() {
            return None;
        }
    }

    let base_dir = cache::data_base_dir(cfg);
    let avatar_path = base_dir.join("logos").join(format!("{page_id}.png"));
    if tokio::fs::try_exists(&avatar_path).await.unwrap_or(false) {
        return Some(avatar_path);
    }

    let token = db
        .get_page(page_id)
        .ok()
        .flatten()
        .map(|p| p.access_token)
        .or_else(|| {
            FacebookCredentials::from_env()
                .ok()
                .filter(|c| c.page_id == page_id)
                .map(|c| c.access_token)
        })?;

    match FacebookClient::download_page_avatar(
        &cfg.facebook.api_version,
        page_id,
        &token,
        &cfg.video_process.ffmpeg_path,
        &avatar_path,
    )
    .await
    {
        Ok(()) => Some(avatar_path),
        Err(e) => {
            warn!("Không thể lấy avatar Page {page_id} làm logo: {e:#}");
            None
        }
    }
}

/// Exponential backoff (30s * 2^retry_count, tối đa 30 phút) kèm jitter ±20%.
pub fn compute_backoff_secs(retry_count: i64, job_id: i64) -> i64 {
    let exp = (retry_count.max(0) as u32).min(6);
    let base = (30_i64.saturating_mul(1_i64 << exp)).min(1800);
    let nanos = Utc::now().timestamp_subsec_nanos() as i64;
    let seed = (nanos ^ job_id.wrapping_mul(2654435761)) & 0xfff;
    // jitter trong khoảng [-20%, +20%]
    let jitter_pct = (seed % 41) - 20;
    (base + (base * jitter_pct) / 100).max(10)
}

/// Xen kẽ job theo từng Fanpage (round-robin), giữ nguyên thứ tự `scheduled_at` nội bộ của mỗi Page.
/// Các Page được xếp theo job sớm nhất của Page đó để vừa ưu tiên giờ đăng vừa không để Page nhiều bài chiếm hết slot.
pub fn interleave_by_page(jobs: Vec<VideoJob>) -> Vec<VideoJob> {
    if jobs.len() <= 1 {
        return jobs;
    }
    let mut page_order: Vec<String> = Vec::new();
    let mut buckets: HashMap<String, std::collections::VecDeque<VideoJob>> = HashMap::new();
    for job in jobs {
        let key = job.page_id.clone();
        if !buckets.contains_key(&key) {
            page_order.push(key.clone());
        }
        buckets.entry(key).or_default().push_back(job);
    }
    if page_order.len() <= 1 {
        return page_order
            .into_iter()
            .flat_map(|k| buckets.remove(&k).unwrap_or_default())
            .collect();
    }
    let mut out = Vec::with_capacity(buckets.values().map(|q| q.len()).sum());
    loop {
        let mut progressed = false;
        for pid in &page_order {
            if let Some(q) = buckets.get_mut(pid) {
                if let Some(job) = q.pop_front() {
                    out.push(job);
                    progressed = true;
                }
            }
        }
        if !progressed {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_job(id: i64, page_id: &str) -> VideoJob {
        VideoJob {
            id,
            page_id: page_id.to_string(),
            source_url: format!("https://example.com/{id}"),
            platform: "tiktok".to_string(),
            post_type: "video".to_string(),
            title: format!("Job {id}"),
            caption: String::new(),
            duration_secs: None,
            local_path: None,
            status: JobStatus::Pending,
            scheduled_at: Utc::now(),
            fb_video_id: None,
            error_message: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            original_cache_key: None,
            processed_cache_key: None,
            fb_upload_session: None,
            retry_count: 0,
            retry_at: None,
            allow_repost: false,
            fb_finish_attempted: false,
            fb_upload_type: None,
            insert_logo: true,
            download_only: false,
        }
    }

    #[test]
    fn backoff_increases_exponentially_with_jitter() {
        let d0 = compute_backoff_secs(0, 1);
        let d1 = compute_backoff_secs(1, 1);
        let d2 = compute_backoff_secs(2, 1);
        assert!((24..=36).contains(&d0));
        assert!((48..=72).contains(&d1));
        assert!((96..=144).contains(&d2));
    }

    #[test]
    fn interleave_by_page_balances_pages_preserving_order() {
        let jobs = vec![
            dummy_job(1, "pageA"),
            dummy_job(2, "pageA"),
            dummy_job(3, "pageA"),
            dummy_job(4, "pageB"),
            dummy_job(5, "pageB"),
            dummy_job(6, "pageC"),
        ];
        let interleaved: Vec<(i64, String)> = interleave_by_page(jobs)
            .into_iter()
            .map(|j| (j.id, j.page_id))
            .collect();
        assert_eq!(
            interleaved,
            vec![
                (1, "pageA".to_string()),
                (4, "pageB".to_string()),
                (6, "pageC".to_string()),
                (2, "pageA".to_string()),
                (5, "pageB".to_string()),
                (3, "pageA".to_string()),
            ]
        );
    }

    #[test]
    fn admission_limiter_bounds_tasks_and_dynamic_reduce_preserves_running() {
        let lim = Arc::new(DynamicLimiter::new(2));
        let g1 = lim.try_acquire().expect("first slot");
        let g2 = lim.try_acquire().expect("second slot");
        assert!(lim.try_acquire().is_none(), "must not exceed limit");
        assert_eq!(lim.active(), 2);

        // Reducing limit at runtime does not stop already-running guards, only blocks new ones
        lim.set_limit(1);
        assert_eq!(lim.active(), 2);
        drop(g1);
        assert_eq!(lim.active(), 1);
        assert!(lim.try_acquire().is_none(), "still at reduced limit 1");
        drop(g2);
        assert_eq!(lim.active(), 0);
        assert!(lim.try_acquire().is_some());
    }

    #[tokio::test]
    async fn acquire_cancellable_exits_on_cancel_and_shutdown() {
        let lim = Arc::new(DynamicLimiter::new(1));
        let _held = lim.try_acquire().unwrap();
        let cancel_notify = Arc::new(Notify::new());
        let shutdown = std::sync::atomic::AtomicBool::new(false);
        let shutdown_notify = Notify::new();

        let lim_c = Arc::clone(&lim);
        let cancel_c = Arc::clone(&cancel_notify);
        let h = tokio::spawn(async move {
            lim_c
                .acquire_cancellable(Some(&cancel_c), None, &shutdown, &shutdown_notify)
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        cancel_notify.notify_waiters();
        let res = h.await.unwrap();
        assert!(matches!(res, Err(AcquireStop::Cancelled)));

        // Shutdown flag set before waiting must not lose signal
        let shutdown2 = std::sync::atomic::AtomicBool::new(true);
        let shutdown_notify2 = Notify::new();
        let res2 = lim
            .acquire_cancellable(None, None, &shutdown2, &shutdown_notify2)
            .await;
        assert!(matches!(res2, Err(AcquireStop::Shutdown)));
    }

    #[tokio::test]
    async fn worker_runtime_tracks_spawned_tasks_until_completion() {
        let cfg = AppConfig::default();
        let db = Database::open(std::path::Path::new(":memory:")).unwrap();
        let rt = WorkerRuntime::from_config(&cfg, &db);
        assert_eq!(rt.spawned_tasks_count(), 0);
        let g1 = rt.track_task();
        let g2 = rt.track_task();
        assert_eq!(rt.spawned_tasks_count(), 2);
        drop(g1);
        assert_eq!(rt.spawned_tasks_count(), 1);
        drop(g2);
        assert_eq!(rt.spawned_tasks_count(), 0);
    }

    #[test]
    fn next_available_slot_respects_four_hour_gap_against_fb_scheduled_posts() {
        let slots = vec![
            "00:00".to_string(),
            "04:00".to_string(),
            "08:00".to_string(),
            "12:00".to_string(),
            "16:00".to_string(),
            "20:00".to_string(),
        ];
        // Local 2026-12-09 14:10 -> Facebook already has posts at 18:00, 20:00, 21:00
        let local_now = Local
            .with_ymd_and_hms(2026, 12, 9, 14, 10, 0)
            .unwrap()
            .with_timezone(&Utc);
        let taken = vec![
            Local.with_ymd_and_hms(2026, 12, 9, 18, 0, 0).unwrap().with_timezone(&Utc),
            Local.with_ymd_and_hms(2026, 12, 9, 20, 0, 0).unwrap().with_timezone(&Utc),
            Local.with_ymd_and_hms(2026, 12, 9, 21, 0, 0).unwrap().with_timezone(&Utc),
        ];

        let picked = next_available_slot(&slots, &taken, local_now)
            .unwrap()
            .with_timezone(&Local);
        // 16:00 is 2h from 18:00 (skip), 20:00 is taken (skip), 00:00 next day is 3h from 21:00 (skip)
        // -> must pick 2026-12-10 04:00!
        assert_eq!(picked.format("%Y-%m-%d %H:%M").to_string(), "2026-12-10 04:00");
    }
}
