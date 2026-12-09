use crate::config::{AppConfig, FacebookCredentials};
use crate::db::{Database, VideoJob};
use crate::downloader;
use crate::facebook::FacebookClient;
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Local, NaiveDateTime, NaiveTime, TimeZone, Utc};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, Semaphore};
use tracing::{error, info, warn};

pub type ProgressMap = Arc<Mutex<HashMap<i64, String>>>;
pub type CancelMap = Arc<Mutex<HashMap<i64, Arc<Notify>>>>;

/// Tính khung giờ trống tiếp theo dựa trên danh sách `slots` (HH:MM) trong config.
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
                .any(|t| (*t - utc_dt).num_seconds().abs() < 60);
            if !is_taken {
                return Ok(utc_dt);
            }
        }
    }

    anyhow::bail!("Không tìm thấy khung giờ trống trong 365 ngày tới");
}

/// Parse thời gian do người dùng nhập qua `--at`:
/// - `"now"`
/// - `"HH:MM"` (hôm nay hoặc ngày mai nếu giờ đó đã qua)
/// - `"YYYY-MM-DD HH:MM"` (giờ địa phương)
/// - RFC3339 (`"2026-12-07T21:00:00+07:00"`)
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

/// Đảm bảo video của job đã được tải về local; trả về đường dẫn file.
pub async fn ensure_downloaded(
    cfg: &AppConfig,
    db: &Database,
    job: &VideoJob,
    progress: Option<&ProgressMap>,
    cancel_map: Option<&CancelMap>,
) -> Result<PathBuf> {
    if let Some(ref existing) = job.local_path {
        let path = PathBuf::from(existing);
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Ok(path);
        }
    }

    db.mark_downloading(job.id)?;
    if let Some(map) = progress {
        map.lock().unwrap().insert(job.id, "Đang bắt đầu...".to_string());
    }
    let cancel_notify = cancel_map.map(|cm| {
        let n = Arc::new(Notify::new());
        cm.lock().unwrap().insert(job.id, Arc::clone(&n));
        n
    });

    info!("Đang tải video #{} ({})...", job.id, job.source_url);
    let cookie_args = cfg.yt_dlp_cookie_args();
    let job_id = job.id;
    let progress_clone = progress.cloned();
    let res = downloader::download_video(
        &cfg.yt_dlp_path,
        &cookie_args,
        &job.source_url,
        &cfg.download_dir,
        cfg.scheduler.concurrent_fragments,
        move |p| {
            if let Some(ref map) = progress_clone {
                map.lock().unwrap().insert(job_id, p);
            }
        },
        cancel_notify.clone(),
    )
    .await;

    let res = match res {
        Ok(path) => {
            if cfg.video_process.enabled {
                if let Some(map) = progress {
                    map.lock()
                        .unwrap()
                        .insert(job.id, "Đang xử lý video (ffmpeg)...".to_string());
                }
                let page_logo = resolve_or_fetch_page_logo(cfg, db, &job.page_id).await;
                match crate::processor::process_video(
                    &cfg.video_process,
                    &path,
                    page_logo.as_deref(),
                    cancel_notify,
                )
                .await
                {
                    Ok(()) => Ok(path),
                    Err(e) => {
                        let _ = tokio::fs::remove_file(&path).await;
                        Err(e)
                    }
                }
            } else {
                Ok(path)
            }
        }
        Err(e) => Err(e),
    };

    if let Some(map) = progress {
        map.lock().unwrap().remove(&job.id);
    }
    if let Some(cm) = cancel_map {
        cm.lock().unwrap().remove(&job.id);
    }

    match res {
        Ok(path) => {
            let path_str = path.to_string_lossy().to_string();
            db.mark_ready(job.id, &path_str)?;
            info!("Đã tải xong video #{} -> {}", job.id, path_str);
            Ok(path)
        }
        Err(err) => {
            let msg = format!("{err:#}");
            if msg.contains("CANCELLED") {
                let _ = db.cancel_job(job.id);
                crate::db::cleanup_job_files(
                    job.local_path.as_deref(),
                    Some(&job.source_url),
                    &cfg.download_dir,
                );
                anyhow::bail!("Đã hủy tải video #{}", job.id);
            }
            let _ = db.mark_failed(job.id, &msg);
            Err(err)
        }
    }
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

/// Tải (nếu cần) và upload ngay một job lên Facebook Fanpage (đăng ngay lập tức).
pub async fn process_single_job(
    cfg: &AppConfig,
    db: &Database,
    fb: &FacebookClient,
    job: &VideoJob,
    progress: Option<&ProgressMap>,
    cancel_map: Option<&CancelMap>,
) -> Result<String> {
    upload_job_with_schedule(cfg, db, fb, job, None, progress, cancel_map).await
}

/// Đẩy một job lên mục "Đã lên lịch" trực tiếp trên Facebook Fanpage.
pub async fn schedule_on_fb_job(
    cfg: &AppConfig,
    db: &Database,
    fb: &FacebookClient,
    job: &VideoJob,
    progress: Option<&ProgressMap>,
    cancel_map: Option<&CancelMap>,
) -> Result<String> {
    let ts = job.scheduled_at.timestamp();
    upload_job_with_schedule(cfg, db, fb, job, Some(ts), progress, cancel_map).await
}

async fn upload_job_with_schedule(
    cfg: &AppConfig,
    db: &Database,
    fb: &FacebookClient,
    job: &VideoJob,
    scheduled_publish_time: Option<i64>,
    progress: Option<&ProgressMap>,
    cancel_map: Option<&CancelMap>,
) -> Result<String> {
    let local_path = ensure_downloaded(cfg, db, job, progress, cancel_map).await?;

    db.mark_uploading(job.id)?;
    if let Some(map) = progress {
        map.lock().unwrap().insert(job.id, "Đang kết nối Facebook...".to_string());
    }
    let cancel_notify = cancel_map.map(|cm| {
        let n = Arc::new(Notify::new());
        cm.lock().unwrap().insert(job.id, Arc::clone(&n));
        n
    });

    info!(
        "Đang {} {} #{} '{}' lên Facebook...",
        if scheduled_publish_time.is_some() { "lên lịch" } else { "đăng" },
        job.post_type, job.id, job.title
    );

    let job_id = job.id;
    let progress_clone = progress.cloned();
    let update_prog = move |p: String| {
        if let Some(ref map) = progress_clone {
            map.lock().unwrap().insert(job_id, p);
        }
    };

    let upload_fut = async {
        match job.post_type.as_str() {
            "reel" => {
                if let Some(map) = progress {
                    map.lock().unwrap().insert(job_id, "Đang upload Facebook Reel...".to_string());
                }
                fb.upload_reel(&local_path, &job.caption, scheduled_publish_time).await
            }
            "both" => {
                let existing_vid = job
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
                            &job.title,
                            &job.caption,
                            scheduled_publish_time,
                            update_prog.clone(),
                        )
                        .await;
                    if let Ok(ref v) = res {
                        let _ = db.save_partial_fb_id(job.id, &format!("video:{v}"));
                    }
                    res
                };

                match vid_res {
                    Ok(v) => {
                        if let Some(map) = progress {
                            map.lock().unwrap().insert(job_id, "Đã xong Video, đang upload Reel...".to_string());
                        }
                        match fb.upload_reel(&local_path, &job.caption, scheduled_publish_time).await {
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
                    &job.title,
                    &job.caption,
                    scheduled_publish_time,
                    update_prog,
                )
                .await
            }
        }
    };

    let upload_result = if let Some(ref notify) = cancel_notify {
        tokio::select! {
            _ = notify.notified() => {
                if let Some(map) = progress {
                    map.lock().unwrap().remove(&job.id);
                }
                if let Some(cm) = cancel_map {
                    cm.lock().unwrap().remove(&job.id);
                }
                anyhow::bail!("Upload job #{} đã bị ngắt theo yêu cầu", job.id);
            }
            res = upload_fut => res,
        }
    } else {
        upload_fut.await
    };

    if let Some(map) = progress {
        map.lock().unwrap().remove(&job.id);
    }
    if let Some(cm) = cancel_map {
        cm.lock().unwrap().remove(&job.id);
    }

    match upload_result {
        Ok(fb_video_id) => {
            if scheduled_publish_time.is_some() {
                db.mark_scheduled_fb(job.id, &fb_video_id)?;
                info!(
                    "Đã lên lịch thẳng lên Facebook cho job #{}! ID: {}",
                    job.id, fb_video_id
                );
            } else {
                db.mark_published(job.id, &fb_video_id)?;
                info!(
                    "Đăng thành công video #{}! Facebook Video ID: {}",
                    job.id, fb_video_id
                );
            }
            if cfg.scheduler.cleanup_after_upload {
                if let Err(e) = tokio::fs::remove_file(&local_path).await {
                    warn!("Không thể xóa file local {}: {e}", local_path.display());
                } else {
                    info!("Đã xóa file local {}", local_path.display());
                }
            }
            Ok(fb_video_id)
        }
        Err(err) => {
            let msg = format!("{err:#}");
            if msg.contains("code=Some(368)") || msg.contains("1390008") || msg.contains("spam") {
                let path_str = local_path.to_string_lossy().to_string();
                let _ = db.mark_ready(job.id, &path_str);
            } else {
                let _ = db.mark_failed(job.id, &msg);
            }
            Err(err)
        }
    }
}

/// Vòng lặp scheduler chạy nền: tải trước video và tự động đăng khi đến khung giờ.
pub async fn run_scheduler_loop(
    cfg: AppConfig,
    db: Database,
    fb: FacebookClient,
) -> Result<()> {
    run_scheduler_loop_arc(cfg, Arc::new(db), Some(fb), None, None).await
}

/// Phiên bản dùng `Arc<Database>` để chạy nền chung với Web UI.
/// Tách riêng luồng tải video và luồng lên lịch/đăng Facebook để chạy song song:
/// video nào tải xong (`ready`) sẽ được đánh thức để lên lịch ngay mà không phải chờ cả hàng đợi tải xong.
pub async fn run_scheduler_loop_arc(
    cfg: AppConfig,
    db: Arc<Database>,
    default_fb: Option<FacebookClient>,
    progress: Option<ProgressMap>,
    cancel_map: Option<CancelMap>,
) -> Result<()> {
    info!(
        "Scheduler đã khởi động (chu kỳ kiểm tra: {}s, song song tải & lên lịch)",
        cfg.scheduler.poll_interval_secs
    );

    let ready_notify = Arc::new(Notify::new());
    let dl_fut = run_download_worker(
        cfg.clone(),
        Arc::clone(&db),
        progress.clone(),
        cancel_map.clone(),
        Arc::clone(&ready_notify),
    );
    let upload_fut = run_upload_worker(
        cfg,
        db,
        default_fb,
        progress,
        cancel_map,
        ready_notify,
    );

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            info!("Nhận tín hiệu dừng (Ctrl+C). Đang thoát scheduler...");
        }
        _ = async { tokio::join!(dl_fut, upload_fut) } => {}
    }

    Ok(())
}

async fn run_download_worker(
    cfg: AppConfig,
    db: Arc<Database>,
    progress: Option<ProgressMap>,
    cancel_map: Option<CancelMap>,
    ready_notify: Arc<Notify>,
) {
    if !cfg.scheduler.prefetch_downloads {
        return;
    }

    let dl_semaphore = Arc::new(Semaphore::new(cfg.scheduler.max_concurrent_downloads.max(1)));
    let slot_freed = Arc::new(Notify::new());
    let poll_interval = std::time::Duration::from_secs(cfg.scheduler.poll_interval_secs.clamp(5, 10));

    loop {
        match db.find_prefetch_jobs() {
            Ok(prefetch_jobs) => {
                for job in prefetch_jobs {
                    let Ok(permit) = Arc::clone(&dl_semaphore).try_acquire_owned() else {
                        break;
                    };
                    let bg_cfg = cfg.clone();
                    let bg_db = Arc::clone(&db);
                    let bg_progress = progress.clone();
                    let bg_cancel = cancel_map.clone();
                    let bg_ready = Arc::clone(&ready_notify);
                    let bg_freed = Arc::clone(&slot_freed);
                    tokio::spawn(async move {
                        let _permit = permit;
                        match ensure_downloaded(
                            &bg_cfg,
                            &bg_db,
                            &job,
                            bg_progress.as_ref(),
                            bg_cancel.as_ref(),
                        )
                        .await
                        {
                            Ok(_) => {
                                bg_ready.notify_one();
                            }
                            Err(e) => {
                                error!("Lỗi tải trước video #{}: {e:#}", job.id);
                            }
                        }
                        bg_freed.notify_one();
                    });
                }
            }
            Err(e) => error!("Lỗi truy vấn prefetch jobs: {e:#}"),
        }

        tokio::select! {
            _ = slot_freed.notified() => {}
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }
}

async fn run_upload_worker(
    cfg: AppConfig,
    db: Arc<Database>,
    default_fb: Option<FacebookClient>,
    progress: Option<ProgressMap>,
    cancel_map: Option<CancelMap>,
    ready_notify: Arc<Notify>,
) {
    const MAX_FB_SCHEDULED_PER_PAGE: usize = 45;
    let poll_interval = std::time::Duration::from_secs(cfg.scheduler.poll_interval_secs.clamp(5, 15));
    let mut next_allowed_by_page: HashMap<String, DateTime<Utc>> = HashMap::new();

    loop {
        if cfg.scheduler.schedule_on_facebook {
            let now = Utc::now();
            let mut fb_scheduled_counts: HashMap<String, usize> = HashMap::new();
            match db.find_fb_schedulable_jobs(now + Duration::minutes(11), now + Duration::days(29)) {
                Ok(sched_jobs) => {
                    for job in sched_jobs {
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
                            progress.as_ref(),
                            cancel_map.as_ref(),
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
                                error!("Lỗi lên lịch trên Facebook cho job #{}: {msg}", job.id);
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
                for job in due_jobs {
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
                        progress.as_ref(),
                        cancel_map.as_ref(),
                    )
                    .await
                    {
                        Ok(_) => {
                            next_allowed_by_page
                                .insert(job.page_id.clone(), Utc::now() + Duration::seconds(30));
                        }
                        Err(e) => {
                            let msg = format!("{err:#}", err = e);
                            error!("Lỗi đăng video #{}: {msg}", job.id);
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
            _ = ready_notify.notified() => {}
            _ = tokio::time::sleep(poll_interval) => {}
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

    let base_dir = cfg
        .db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("data"));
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
