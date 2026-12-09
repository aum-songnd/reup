mod analyzer;
mod cache;
mod config;
mod db;
mod downloader;
mod facebook;
mod processor;
mod scheduler;
mod web;

use anyhow::{Context, Result};
use chrono::{Local, Utc};
use clap::{Parser, Subcommand};
use config::{AppConfig, FacebookCredentials};
use db::{Database, JobStatus, NewJob};
use facebook::FacebookClient;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "fb-reup",
    version,
    about = "Chương trình phân tích link, tải video qua yt-dlp và lập lịch reup lên Facebook Fanpage qua Graph API"
)]
struct Cli {
    /// Đường dẫn tới file cấu hình TOML
    #[arg(long, default_value = "config.toml", global = true)]
    config: PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Kiểm tra kết nối Facebook Graph API và quyền của Page Access Token
    CheckAuth,

    /// Phân tích link video (YouTube, TikTok, Facebook...) mà không tải về
    Analyze {
        /// URL của video cần phân tích
        url: String,
    },

    /// Phân tích link và thêm video vào hàng đợi reup
    Add {
        /// URL của video cần reup
        url: String,
        /// Ghi đè tiêu đề video (mặc định lấy từ metadata)
        #[arg(long)]
        title: Option<String>,
        /// Ghi đè caption bài đăng (mặc định dùng caption_template trong config.toml)
        #[arg(long)]
        caption: Option<String>,
        /// Giờ đăng cụ thể ('now', 'HH:MM', 'YYYY-MM-DD HH:MM', hoặc RFC3339). Mặc định tự chọn slot trống tiếp theo.
        #[arg(long)]
        at: Option<String>,
        /// Loại bài đăng: auto (dọc <=90s -> reel), video, reel, hoặc both (cả hai)
        #[arg(long, default_value = "auto")]
        post_type: String,
    },

    /// Quét nhiều video từ một Profile/Kênh/Playlist và tự xếp lịch hàng loạt
    AddBatch {
        /// URL Profile/Kênh/Playlist (TikTok, YouTube, Instagram...)
        url: String,
        /// Số lượng video tối đa cần lấy
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Loại bài đăng: auto, video, reel, hoặc both
        #[arg(long, default_value = "auto")]
        post_type: String,
    },

    /// Liệt kê các video trong hàng đợi và lịch sử đăng
    List {
        /// Lọc theo trạng thái (pending, downloading, ready, uploading, published, failed, cancelled)
        #[arg(long)]
        status: Option<String>,
    },

    /// Chạy scheduler tự động tải và đăng video theo khung giờ
    Run,

    /// Tải (nếu chưa tải) và đăng ngay một job theo ID
    UploadNow {
        /// ID của job trong hàng đợi
        id: i64,
    },

    /// Đưa một job bị failed quay lại hàng đợi để thử lại
    Retry {
        /// ID của job bị lỗi
        id: i64,
        /// Hẹn lại giờ đăng (mặc định giữ nguyên hoặc đặt 'now' / 'HH:MM')
        #[arg(long)]
        at: Option<String>,
    },

    /// Hủy một job đang chờ trong hàng đợi
    Cancel {
        /// ID của job cần hủy
        id: i64,
    },

    /// Mở giao diện Web UI quản lý & lập lịch (kèm scheduler chạy ngầm)
    Ui {
        /// Cổng HTTP cho Web UI
        #[arg(long, default_value_t = 3000)]
        port: u16,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let cfg = AppConfig::load(&cli.config)?;
    rotate_log_if_needed(&cache::data_base_dir(&cfg).join("fb-reup.log"), 10 * 1024 * 1024);

    match cli.command {
        Commands::CheckAuth => {
            let creds = FacebookCredentials::from_env()?;
            let fb = FacebookClient::new(creds, cfg.facebook);
            let page = fb.check_auth().await?;
            println!("Kết nối thành công!");
            println!("  Page Name : {}", page.name);
            println!("  Page ID   : {}", page.id);
        }

        Commands::Analyze { url } => {
            println!("Đang phân tích link: {url} ...");
            let cookie_args = cfg.yt_dlp_cookie_args();
            let meta = analyzer::analyze_url(&cfg.yt_dlp_path, &cookie_args, &url).await?;
            let suggested_caption =
                cfg.format_caption(&meta.title, &meta.uploader, &meta.platform, &meta.webpage_url);

            println!("\n=== KẾT QUẢ PHÂN TÍCH ===");
            println!("Nền tảng    : {}", meta.platform);
            println!("Video ID    : {}", meta.id);
            println!("Tiêu đề     : {}", meta.title);
            println!("Kênh/Tác giả: {}", meta.uploader);
            println!("Thời lượng  : {}", analyzer::format_duration(meta.duration_secs));
            if let (Some(w), Some(h)) = (meta.width, meta.height) {
                let orientation = if meta.is_vertical { "Dọc (Reels/Shorts)" } else { "Ngang" };
                println!("Độ phân giải: {w}x{h} ({orientation})");
            }
            if let Some(size) = meta.filesize_approx {
                println!("Dung lượng  : ~{:.2} MB", size as f64 / (1024.0 * 1024.0));
            }
            println!("\nCaption gợi ý:\n{suggested_caption}");
        }

        Commands::Add {
            url,
            title,
            caption,
            at,
            post_type,
        } => {
            let db = Database::open(&cfg.db_path)?;
            println!("Đang phân tích link: {url} ...");
            let cookie_args = cfg.yt_dlp_cookie_args();
            let meta = analyzer::analyze_url(&cfg.yt_dlp_path, &cookie_args, &url).await?;

            let final_title = title.unwrap_or_else(|| meta.title.clone());
            let final_caption = caption.unwrap_or_else(|| {
                cfg.format_caption(&final_title, &meta.uploader, &meta.platform, &meta.webpage_url)
            });
            let resolved_type = scheduler::resolve_post_type(
                Some(&post_type),
                meta.is_vertical,
                meta.duration_secs,
            );

            let creds = FacebookCredentials::from_env()?;
            let default_page_id = creds.page_id.clone();
            let scheduled_at = match at {
                Some(ref time_str) => scheduler::parse_schedule_time(time_str)?,
                None => {
                    let fb = FacebookClient::new(creds, cfg.facebook.clone());
                    let taken = scheduler::collect_taken_slots(&db, Some(&fb), &default_page_id).await?;
                    scheduler::next_available_slot(&cfg.scheduler.slots, &taken, Utc::now())?
                }
            };

            let id = db.insert_job(&NewJob {
                page_id: default_page_id,
                source_url: url,
                platform: meta.platform.clone(),
                post_type: resolved_type.clone(),
                title: final_title.clone(),
                caption: final_caption,
                duration_secs: meta.duration_secs,
                scheduled_at,
                allow_repost: false,
                insert_logo: cfg.video_process.enabled && (cfg.video_process.use_page_avatar || cfg.video_process.logo_path.is_some()),
                download_only: false,
            })?;

            let local_sched = scheduled_at.with_timezone(&Local);
            println!("Đã thêm job #{id} ({resolved_type}) vào hàng đợi!");
            println!("  Nền tảng : {}", meta.platform);
            println!("  Tiêu đề  : {}", final_title);
            println!("  Thời lượng: {}", analyzer::format_duration(meta.duration_secs));
            println!("  Lịch đăng: {}", local_sched.format("%Y-%m-%d %H:%M:%S %:z"));
        }

        Commands::AddBatch {
            url,
            limit,
            post_type,
        } => {
            let db = Database::open(&cfg.db_path)?;
            println!("Đang quét tối đa {limit} video từ: {url} ...");
            let cookie_args = cfg.yt_dlp_cookie_args();
            let entries =
                analyzer::analyze_profile(&cfg.yt_dlp_path, &cookie_args, &url, limit).await?;
            let creds = FacebookCredentials::from_env()?;
            let default_page_id = creds.page_id.clone();
            let fb = FacebookClient::new(creds, cfg.facebook.clone());
            let mut taken = scheduler::collect_taken_slots(&db, Some(&fb), &default_page_id).await?;
            let mut count = 0usize;

            for entry in entries {
                let sched =
                    scheduler::next_available_slot(&cfg.scheduler.slots, &taken, Utc::now())?;
                taken.push(sched);

                let plat_lower = entry.platform.to_lowercase();
                let url_lower = entry.url.to_lowercase();
                let likely_vertical = plat_lower.contains("tiktok")
                    || plat_lower.contains("douyin")
                    || plat_lower.contains("instagram")
                    || url_lower.contains("/shorts/")
                    || url_lower.contains("/reel");
                let resolved_type = scheduler::resolve_post_type(
                    Some(&post_type),
                    likely_vertical,
                    entry.duration_secs,
                );
                let caption = cfg.format_caption(
                    &entry.title,
                    &entry.uploader,
                    &entry.platform,
                    &entry.url,
                );
                let id = db.insert_job(&NewJob {
                    page_id: default_page_id.clone(),
                    source_url: entry.url,
                    platform: entry.platform,
                    post_type: resolved_type.clone(),
                    title: entry.title.clone(),
                    caption,
                    duration_secs: entry.duration_secs,
                    scheduled_at: sched,
                    allow_repost: false,
                insert_logo: cfg.video_process.enabled && (cfg.video_process.use_page_avatar || cfg.video_process.logo_path.is_some()),
                download_only: false,
                })?;
                let local_sched = sched.with_timezone(&Local);
                println!(
                    "  + Job #{id} ({resolved_type}) | {} | {}",
                    local_sched.format("%Y-%m-%d %H:%M"),
                    entry.title
                );
                count += 1;
            }
            println!("Đã thêm tổng cộng {count} video vào hàng đợi!");
        }

        Commands::List { status } => {
            let db = Database::open(&cfg.db_path)?;
            let filter = match status {
                Some(ref s) => Some(JobStatus::from_str(s)?),
                None => None,
            };
            let jobs = db.list_jobs(filter)?;
            if jobs.is_empty() {
                println!("Hàng đợi trống.");
                return Ok(());
            }

            println!(
                "{:<4} | {:<11} | {:<19} | {:<10} | {}",
                "ID", "TRẠNG THÁI", "LỊCH ĐĂNG (LOCAL)", "NỀN TẢNG", "TIÊU ĐỀ"
            );
            println!("{}", "-".repeat(85));
            for job in jobs {
                let local_time = job.scheduled_at.with_timezone(&Local).format("%Y-%m-%d %H:%M");
                let short_title = truncate_chars(&job.title, 36);
                println!(
                    "{:<4} | {:<11} | {:<19} | {:<10} | {}",
                    job.id,
                    job.status.as_str(),
                    local_time,
                    truncate_chars(&job.platform, 10),
                    short_title
                );
                if let Some(ref fb_id) = job.fb_video_id {
                    println!("     -> Facebook Video ID: {fb_id}");
                }
                if let Some(ref err) = job.error_message {
                    println!("     -> Lỗi: {err}");
                }
            }
        }

        Commands::Run => {
            let _lock = acquire_instance_lock(&cfg)?;
            let creds = FacebookCredentials::from_env()?;
            let fb = FacebookClient::new(creds, cfg.facebook.clone());
            let db = Database::open(&cfg.db_path)?;
            scheduler::run_scheduler_loop(cfg, db, fb).await?;
        }

        Commands::UploadNow { id } => {
            let creds = FacebookCredentials::from_env()?;
            let fb = FacebookClient::new(creds, cfg.facebook.clone());
            let db = Database::open(&cfg.db_path)?;
            let job = db
                .get_job(id)?
                .with_context(|| format!("Không tìm thấy job #{id}"))?;
            let fb_id = scheduler::process_single_job(&cfg, &db, &fb, &job, None, None, None, None).await?;
            println!("Đã đăng thành công job #{id}! Facebook Video ID: {fb_id}");
        }

        Commands::Retry { id, at } => {
            let db = Database::open(&cfg.db_path)?;
            let new_time = match at {
                Some(ref s) => Some(scheduler::parse_schedule_time(s)?),
                None => None,
            };
            if db.retry_job(id, new_time)? {
                println!("Đã đưa job #{id} quay lại trạng thái pending.");
            } else {
                println!("Không thể retry job #{id} (không tồn tại hoặc không ở trạng thái failed).");
            }
        }

        Commands::Cancel { id } => {
            let db = Database::open(&cfg.db_path)?;
            if db.cancel_job(id)? {
                println!("Đã hủy job #{id}.");
            } else {
                println!("Không thể hủy job #{id} (không tồn tại hoặc đang chạy/đã đăng).");
            }
        }

        Commands::Ui { port } => {
            let _lock = acquire_instance_lock(&cfg)?;
            web::serve(cfg, port).await?;
        }
    }

    Ok(())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else if max_chars > 3 {
        let prefix: String = s.chars().take(max_chars - 3).collect();
        format!("{prefix}...")
    } else {
        s.chars().take(max_chars).collect()
    }
}

struct InstanceLockGuard {
    path: PathBuf,
}

impl Drop for InstanceLockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn acquire_instance_lock(cfg: &AppConfig) -> Result<InstanceLockGuard> {
    let base = cache::data_base_dir(cfg);
    std::fs::create_dir_all(&base)?;
    let lock_path = base.join("fb-reup.lock");

    if let Ok(raw) = std::fs::read_to_string(&lock_path) {
        if let Ok(pid) = raw.trim().parse::<u32>() {
            if pid != std::process::id() && is_pid_alive(pid) {
                anyhow::bail!(
                    "Đã có một tiến trình fb-reup khác (PID {pid}) đang chạy cùng dữ liệu tại {}.",
                    base.display()
                );
            }
        }
        let _ = std::fs::remove_file(&lock_path);
    }

    std::fs::write(&lock_path, std::process::id().to_string())
        .with_context(|| format!("Không thể tạo lockfile {}", lock_path.display()))?;
    Ok(InstanceLockGuard { path: lock_path })
}

fn rotate_log_if_needed(log_path: &PathBuf, max_bytes: u64) {
    if let Ok(meta) = std::fs::metadata(log_path) {
        if meta.len() > max_bytes {
            let backup = log_path.with_extension("log.1");
            let _ = std::fs::remove_file(&backup);
            let _ = std::fs::rename(log_path, &backup);
        }
    }
}

fn is_pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}
