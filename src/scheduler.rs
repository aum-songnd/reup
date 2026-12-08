use crate::config::AppConfig;
use crate::db::{Database, VideoJob};
use crate::downloader;
use crate::facebook::FacebookClient;
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Local, NaiveDateTime, NaiveTime, TimeZone, Utc};
use std::path::PathBuf;
use tracing::{error, info, warn};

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

    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M") {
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
) -> Result<PathBuf> {
    if let Some(ref existing) = job.local_path {
        let path = PathBuf::from(existing);
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Ok(path);
        }
    }

    db.mark_downloading(job.id)?;
    info!("Đang tải video #{} ({})...", job.id, job.source_url);
    let cookie_args = cfg.yt_dlp_cookie_args();
    match downloader::download_video(
        &cfg.yt_dlp_path,
        &cookie_args,
        &job.source_url,
        &cfg.download_dir,
    )
    .await {
        Ok(path) => {
            let path_str = path.to_string_lossy().to_string();
            db.mark_ready(job.id, &path_str)?;
            info!("Đã tải xong video #{} -> {}", job.id, path_str);
            Ok(path)
        }
        Err(err) => {
            let msg = format!("{err:#}");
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

/// Tải (nếu cần) và upload ngay một job lên Facebook Fanpage.
pub async fn process_single_job(
    cfg: &AppConfig,
    db: &Database,
    fb: &FacebookClient,
    job: &VideoJob,
) -> Result<String> {
    let local_path = ensure_downloaded(cfg, db, job).await?;

    db.mark_uploading(job.id)?;
    info!(
        "Đang đăng {} #{} '{}' lên Facebook...",
        job.post_type, job.id, job.title
    );

    let upload_result = match job.post_type.as_str() {
        "reel" => fb.upload_reel(&local_path, &job.caption).await,
        "both" => {
            let vid = fb.upload_video(&local_path, &job.title, &job.caption).await;
            match vid {
                Ok(v) => match fb.upload_reel(&local_path, &job.caption).await {
                    Ok(r) => Ok(format!("video:{v},reel:{r}")),
                    Err(e) => Err(anyhow::anyhow!(
                        "Đã đăng Video ({v}) nhưng đăng Reel thất bại: {e:#}"
                    )),
                },
                Err(e) => Err(e),
            }
        }
        _ => fb.upload_video(&local_path, &job.title, &job.caption).await,
    };

    match upload_result {
        Ok(fb_video_id) => {
            db.mark_published(job.id, &fb_video_id)?;
            info!(
                "Đăng thành công video #{}! Facebook Video ID: {}",
                job.id, fb_video_id
            );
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
            let _ = db.mark_failed(job.id, &msg);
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
    run_scheduler_loop_arc(cfg, std::sync::Arc::new(db), fb).await
}

/// Phiên bản dùng `Arc<Database>` để chạy nền chung với Web UI.
pub async fn run_scheduler_loop_arc(
    cfg: AppConfig,
    db: std::sync::Arc<Database>,
    fb: FacebookClient,
) -> Result<()> {
    let page = fb.check_auth().await?;
    info!(
        "Scheduler đã khởi động cho Fanpage: {} (ID: {}). Chu kỳ kiểm tra: {}s",
        page.name, page.id, cfg.scheduler.poll_interval_secs
    );

    let interval = std::time::Duration::from_secs(cfg.scheduler.poll_interval_secs.max(5));

    loop {
        if cfg.scheduler.prefetch_downloads {
            match db.find_prefetch_jobs() {
                Ok(prefetch_jobs) => {
                    for job in prefetch_jobs {
                        if let Err(e) = ensure_downloaded(&cfg, &db, &job).await {
                            error!("Lỗi tải trước video #{}: {e:#}", job.id);
                        }
                    }
                }
                Err(e) => error!("Lỗi truy vấn prefetch jobs: {e:#}"),
            }
        }

        match db.find_due_jobs(Utc::now()) {
            Ok(due_jobs) => {
                for job in due_jobs {
                    if let Err(e) = process_single_job(&cfg, &db, &fb, &job).await {
                        error!("Lỗi đăng video #{}: {e:#}", job.id);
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
