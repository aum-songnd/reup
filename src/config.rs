use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_download_dir")]
    pub download_dir: PathBuf,
    #[serde(default = "default_db_path")]
    pub db_path: PathBuf,
    /// Đường dẫn tới binary yt-dlp (để mặc định "yt-dlp" nếu đã có trong PATH)
    #[serde(default = "default_yt_dlp_path")]
    pub yt_dlp_path: String,
    /// Đọc cookie từ trình duyệt cho yt-dlp (ví dụ: "chrome", "firefox", "edge")
    #[serde(default)]
    pub cookies_from_browser: Option<String>,
    /// Hoặc đường dẫn tới file cookies.txt (định dạng Netscape)
    #[serde(default)]
    pub cookies_file: Option<PathBuf>,
    #[serde(default = "default_caption_template")]
    pub caption_template: String,
    #[serde(default)]
    pub facebook: FacebookConfig,
    #[serde(default)]
    pub scheduler: SchedulerConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FacebookConfig {
    #[serde(default = "default_api_version")]
    pub api_version: String,
    #[serde(default = "default_chunk_size")]
    pub chunk_size_bytes: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SchedulerConfig {
    #[serde(default = "default_slots")]
    pub slots: Vec<String>,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_true")]
    pub prefetch_downloads: bool,
    #[serde(default)]
    pub cleanup_after_upload: bool,
    /// Số luồng tải song song cho các mảnh của mỗi video (`yt-dlp -N`)
    #[serde(default = "default_concurrent_fragments")]
    pub concurrent_fragments: u32,
    /// Số video được tải trước cùng lúc trong hàng đợi
    #[serde(default = "default_max_concurrent_downloads")]
    pub max_concurrent_downloads: usize,
    /// Tự động đẩy bài hẹn giờ lên mục "Đã lên lịch" của Facebook ngay khi tải xong (nếu giờ hẹn từ +11 phút đến +29 ngày)
    #[serde(default = "default_true")]
    pub schedule_on_facebook: bool,
}

#[derive(Debug, Clone)]
pub struct FacebookCredentials {
    pub page_id: String,
    pub access_token: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            db_path: default_db_path(),
            yt_dlp_path: default_yt_dlp_path(),
            cookies_from_browser: None,
            cookies_file: None,
            caption_template: default_caption_template(),
            facebook: FacebookConfig::default(),
            scheduler: SchedulerConfig::default(),
        }
    }
}

impl Default for FacebookConfig {
    fn default() -> Self {
        Self {
            api_version: default_api_version(),
            chunk_size_bytes: default_chunk_size(),
        }
    }
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            slots: default_slots(),
            poll_interval_secs: default_poll_interval(),
            prefetch_downloads: true,
            cleanup_after_upload: false,
            concurrent_fragments: default_concurrent_fragments(),
            max_concurrent_downloads: default_max_concurrent_downloads(),
            schedule_on_facebook: true,
        }
    }
}

fn default_download_dir() -> PathBuf {
    PathBuf::from("downloads")
}

fn default_db_path() -> PathBuf {
    PathBuf::from("data/reup.db")
}

fn default_yt_dlp_path() -> String {
    "yt-dlp".to_string()
}

fn default_caption_template() -> String {
    "{title}\n\nNguồn: {uploader} ({platform})".to_string()
}

fn default_api_version() -> String {
    "v21.0".to_string()
}

fn default_chunk_size() -> usize {
    10 * 1024 * 1024 // 10 MB
}

fn default_slots() -> Vec<String> {
    vec![
        "09:00".to_string(),
        "12:30".to_string(),
        "18:00".to_string(),
        "21:00".to_string(),
    ]
}

fn default_poll_interval() -> u64 {
    30
}

fn default_true() -> bool {
    true
}

fn default_concurrent_fragments() -> u32 {
    8
}

fn default_max_concurrent_downloads() -> usize {
    3
}

impl AppConfig {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("Không thể đọc file cấu hình: {}", path.display()))?;
        let cfg: AppConfig = toml::from_str(&raw)
            .with_context(|| format!("Lỗi cú pháp TOML trong {}", path.display()))?;
        Ok(cfg)
    }

    pub fn format_caption(&self, title: &str, uploader: &str, platform: &str, url: &str) -> String {
        self.caption_template
            .replace("{title}", title)
            .replace("{uploader}", uploader)
            .replace("{platform}", platform)
            .replace("{url}", url)
    }

    pub fn yt_dlp_cookie_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(ref browser) = self.cookies_from_browser {
            let b = browser.trim();
            if !b.is_empty() {
                args.push("--cookies-from-browser".to_string());
                args.push(b.to_string());
            }
        }
        if let Some(ref file) = self.cookies_file {
            if let Some(s) = file.to_str() {
                if !s.trim().is_empty() {
                    args.push("--cookies".to_string());
                    args.push(s.to_string());
                }
            }
        }
        args
    }
}

impl FacebookCredentials {
    pub fn from_env() -> Result<Self> {
        let page_id = std::env::var("FB_PAGE_ID")
            .context("Thiếu biến môi trường FB_PAGE_ID (kiểm tra file .env)")?;
        let access_token = std::env::var("FB_PAGE_ACCESS_TOKEN")
            .context("Thiếu biến môi trường FB_PAGE_ACCESS_TOKEN (kiểm tra file .env)")?;

        if page_id.trim().is_empty() || access_token.trim().is_empty() {
            anyhow::bail!("FB_PAGE_ID hoặc FB_PAGE_ACCESS_TOKEN đang bị để trống");
        }

        Ok(Self {
            page_id: page_id.trim().to_string(),
            access_token: access_token.trim().to_string(),
        })
    }
}
