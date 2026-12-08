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
        cancel_notify,
    )
    .await;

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
pub async fn run_scheduler_loop_arc(
    cfg: AppConfig,
    db: Arc<Database>,
    default_fb: Option<FacebookClient>,
    progress: Option<ProgressMap>,
    cancel_map: Option<CancelMap>,
) -> Result<()> {
    info!(
        "Scheduler đã khởi động (chu kỳ kiểm tra: {}s)",
        cfg.scheduler.poll_interval_secs
    );

    let interval = std::time::Duration::from_secs(cfg.scheduler.poll_interval_secs.max(5));
    let dl_semaphore = Arc::new(Semaphore::new(cfg.scheduler.max_concurrent_downloads.max(1)));
    let mut cooldown_by_page: HashMap<String, DateTime<Utc>> = HashMap::new();

    loop {
        if cfg.scheduler.prefetch_downloads {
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
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Err(e) = ensure_downloaded(
                                &bg_cfg,
                                &bg_db,
                                &job,
                                bg_progress.as_ref(),
                                bg_cancel.as_ref(),
                            )
                            .await
                            {
                                error!("Lỗi tải trước video #{}: {e:#}", job.id);
                            }
                        });
                    }
                }
                Err(e) => error!("Lỗi truy vấn prefetch jobs: {e:#}"),
            }
        }

        if cfg.scheduler.schedule_on_facebook {
            let now = Utc::now();
            match db.find_fb_schedulable_jobs(now + Duration::minutes(11), now + Duration::days(29)) {
                Ok(sched_jobs) => {
                    for job in sched_jobs {
                        if cooldown_by_page
                            .get(&job.page_id)
                            .is_some_and(|until| Utc::now() < *until)
                        {
                            continue;
                        }
                        let Some(fb) = resolve_fb_for_job(&cfg, &db, &job, default_fb.as_ref()) else {
                            continue;
                        };
                        match schedule_on_fb_job(&cfg, &db, &fb, &job, progress.as_ref(), cancel_map.as_ref()).await {
                            Ok(_) => {
                                tokio::select! {
                                    _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
                                    _ = tokio::signal::ctrl_c() => return Ok(()),
                                }
                            }
                            Err(e) => {
                                let msg = format!("{e:#}");
                                error!("Lỗi lên lịch trên Facebook cho job #{}: {msg}", job.id);
                                if msg.contains("code=Some(368)") || msg.contains("1390008") || msg.contains("spam") {
                                    warn!("Page {} đang bị giới hạn tần suất (code 368). Tạm nghỉ 15 phút...", job.page_id);
                                    cooldown_by_page.insert(job.page_id.clone(), Utc::now() + Duration::minutes(15));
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
                    if cooldown_by_page
                        .get(&job.page_id)
                        .is_some_and(|until| Utc::now() < *until)
                    {
                        continue;
                    }
                    let Some(fb) = resolve_fb_for_job(&cfg, &db, &job, default_fb.as_ref()) else {
                        continue;
                    };
                    match process_single_job(&cfg, &db, &fb, &job, progress.as_ref(), cancel_map.as_ref()).await {
                        Ok(_) => {
                            tokio::select! {
                                _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                                _ = tokio::signal::ctrl_c() => return Ok(()),
                            }
                        }
                        Err(e) => {
                            let msg = format!("{e:#}");
                            error!("Lỗi đăng video #{}: {msg}", job.id);
                            if msg.contains("code=Some(368)") || msg.contains("1390008") || msg.contains("spam") {
                                warn!("Page {} đang bị giới hạn tần suất (code 368). Tạm nghỉ 15 phút...", job.page_id);
                                cooldown_by_page.insert(job.page_id.clone(), Utc::now() + Duration::minutes(15));
                            }
                        }
                    }
                }
            }
            Err(e) => error!("Lỗi truy vấn due jobs: {e:#}"),
        }

        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = tokio::signal::ctrl_c() => {
                info!("Nhận tín hiệu dừng (Ctrl+C). Đang thoát scheduler...");
                break;
            }
        }
    }

    Ok(())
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
