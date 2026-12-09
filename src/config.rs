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
    #[serde(default)]
    pub video_process: VideoProcessConfig,
    #[serde(default)]
    pub cache: CacheConfig,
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
    /// Số video được xử lý FFmpeg đồng thời
    #[serde(default = "default_max_concurrent_processes")]
    pub max_concurrent_processes: usize,
    /// Số video được upload lên Facebook đồng thời
    #[serde(default = "default_max_concurrent_uploads")]
    pub max_concurrent_uploads: usize,
    /// Số job tối đa đang ở trạng thái đã tải / đang xử lý trước khi áp dụng backpressure
    #[serde(default = "default_max_downloaded_queue")]
    pub max_downloaded_queue: usize,
    /// Số job tối đa đang ở trạng thái sẵn sàng / đang đăng trước khi áp dụng backpressure
    #[serde(default = "default_max_ready_queue")]
    pub max_ready_queue: usize,
    /// Tự động đẩy bài hẹn giờ lên mục "Đã lên lịch" của Facebook ngay khi tải xong (nếu giờ hẹn từ +11 phút đến +29 ngày)
    #[serde(default = "default_true")]
    pub schedule_on_facebook: bool,
    /// Thời gian chờ tối đa (giây) để worker hoàn tất an toàn khi shutdown trước khi thu hồi tiến trình con
    #[serde(default = "default_shutdown_timeout_secs")]
    pub shutdown_timeout_secs: u64,
    /// Giới hạn số task tải được tiếp nhận tối đa (0 = tự động = 2x max_concurrent_downloads)
    #[serde(default)]
    pub max_admitted_downloads: usize,
    /// Giới hạn số task encode được tiếp nhận tối đa (0 = tự động = 2x max_concurrent_processes)
    #[serde(default)]
    pub max_admitted_processes: usize,
    /// Giới hạn số task upload được tiếp nhận tối đa (0 = tự động = 2x max_concurrent_uploads)
    #[serde(default)]
    pub max_admitted_uploads: usize,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
pub struct CacheConfig {
    /// Dung lượng cache tối đa (bytes), mặc định 10 GB
    #[serde(default = "default_max_cache_bytes")]
    pub max_cache_bytes: u64,
    /// Dung lượng ổ cứng trống tối thiểu (bytes), mặc định 5 GB
    #[serde(default = "default_min_free_disk_bytes")]
    pub min_free_disk_bytes: u64,
    /// Thời gian giữ cache không sử dụng (giờ), mặc định 48 giờ
    #[serde(default = "default_cache_ttl_hours")]
    pub ttl_hours: u64,
    /// Chu kỳ dọn cache (giây), mặc định 30 phút
    #[serde(default = "default_cache_cleanup_interval_secs")]
    pub cleanup_interval_secs: u64,
    /// Dung lượng dự trữ mặc định khi tải video nếu thiếu metadata (bytes, mặc định 200 MiB)
    #[serde(default = "default_download_reserve_bytes")]
    pub default_download_reserve_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VideoProcessConfig {
    /// Bật/tắt bước xử lý video bằng ffmpeg sau khi tải về
    #[serde(default)]
    pub enabled: bool,
    /// Đường dẫn binary ffmpeg
    #[serde(default = "default_ffmpeg_path")]
    pub ffmpeg_path: String,
    /// Đường dẫn binary ffprobe
    #[serde(default = "default_ffprobe_path")]
    pub ffprobe_path: String,
    /// Xóa toàn bộ metadata/chapters gốc của video
    #[serde(default = "default_true")]
    pub strip_metadata: bool,
    /// Re-encode lại video/audio (giữ lại để tương thích ngược với config cũ; tool tự động bỏ qua encode nếu không chỉnh sửa video)
    #[serde(default = "default_true")]
    #[allow(dead_code)]
    pub reencode: bool,
    /// Chỉ số chất lượng libx264 (thấp hơn = nét hơn, mặc định 23)
    #[serde(default = "default_crf")]
    pub crf: u8,
    /// Preset tốc độ encode của libx264 (ultrafast, superfast, veryfast, faster, fast, medium)
    #[serde(default = "default_preset")]
    pub preset: String,
    /// Tốc độ phát video & âm thanh (1.0 = giữ nguyên; ví dụ 1.04 = nhanh hơn 4%)
    #[serde(default = "default_speed")]
    pub speed: f64,
    /// Cắt nhẹ viền mỗi chiều theo % (0.0 = tắt; ví dụ 2.0 = cắt 2% chiều rộng & cao)
    #[serde(default)]
    pub crop_percent: f64,
    /// Đóng khung nền mờ (blur background) bao quanh video
    #[serde(default)]
    pub blur_frame: bool,
    /// Tỷ lệ thu nhỏ video chính bên trong khung nền mờ (mặc định 0.92)
    #[serde(default = "default_blur_fg_scale")]
    pub blur_fg_scale: f64,
    /// Đường dẫn file ảnh logo Page (PNG/WebP) để đóng dấu lên video (để trống = tự lấy avatar Page nếu bật use_page_avatar)
    #[serde(default)]
    pub logo_path: Option<PathBuf>,
    /// Tự động tải avatar Facebook của từng Page làm logo khi `logo_path` để trống
    #[serde(default = "default_true")]
    pub use_page_avatar: bool,
    /// Tỷ lệ chiều rộng logo so với chiều rộng video (mặc định 0.15 = 15%)
    #[serde(default = "default_logo_scale")]
    pub logo_scale: f64,
    /// Vị trí logo: top-left, top-right, bottom-left, bottom-right, center
    #[serde(default = "default_logo_position")]
    pub logo_position: String,
    /// Độ mờ logo (0.0..=1.0, mặc định 0.85)
    #[serde(default = "default_logo_opacity")]
    pub logo_opacity: f64,
    /// Khoảng cách lề (pixel) cho logo
    #[serde(default = "default_logo_margin")]
    pub logo_margin: u32,
    /// Số luồng FFmpeg CPU tối đa (0 = tự động giới hạn hợp lý)
    #[serde(default)]
    pub ffmpeg_threads: usize,
    /// Số phiên encode GPU đồng thời tối đa
    #[serde(default = "default_one")]
    pub max_concurrent_gpu_encodes: usize,
    /// Số phiên fallback CPU đồng thời tối đa khi GPU lỗi
    #[serde(default = "default_one")]
    pub max_concurrent_cpu_fallbacks: usize,
    /// Giới hạn FPS tối đa đầu ra (0 = giữ nguyên FPS gốc; ví dụ 30 = hạ video 60fps xuống 30fps)
    #[serde(default)]
    pub max_fps: u32,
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
            video_process: VideoProcessConfig::default(),
            cache: CacheConfig::default(),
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
            max_concurrent_processes: default_max_concurrent_processes(),
            max_concurrent_uploads: default_max_concurrent_uploads(),
            max_downloaded_queue: default_max_downloaded_queue(),
            max_ready_queue: default_max_ready_queue(),
            schedule_on_facebook: true,
            shutdown_timeout_secs: default_shutdown_timeout_secs(),
            max_admitted_downloads: 0,
            max_admitted_processes: 0,
            max_admitted_uploads: 0,
        }
    }
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            max_cache_bytes: default_max_cache_bytes(),
            min_free_disk_bytes: default_min_free_disk_bytes(),
            ttl_hours: default_cache_ttl_hours(),
            cleanup_interval_secs: default_cache_cleanup_interval_secs(),
            default_download_reserve_bytes: default_download_reserve_bytes(),
        }
    }
}

impl Default for VideoProcessConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ffmpeg_path: default_ffmpeg_path(),
            ffprobe_path: default_ffprobe_path(),
            strip_metadata: true,
            reencode: true,
            crf: default_crf(),
            preset: default_preset(),
            speed: default_speed(),
            crop_percent: 0.0,
            blur_frame: false,
            blur_fg_scale: default_blur_fg_scale(),
            logo_path: None,
            use_page_avatar: true,
            logo_scale: default_logo_scale(),
            logo_position: default_logo_position(),
            logo_opacity: default_logo_opacity(),
            logo_margin: default_logo_margin(),
            ffmpeg_threads: 0,
            max_concurrent_gpu_encodes: 1,
            max_concurrent_cpu_fallbacks: 1,
            max_fps: 0,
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

fn default_max_concurrent_processes() -> usize {
    1
}

fn default_max_concurrent_uploads() -> usize {
    2
}

fn default_max_downloaded_queue() -> usize {
    10
}

fn default_max_ready_queue() -> usize {
    20
}

fn default_max_cache_bytes() -> u64 {
    10 * 1024 * 1024 * 1024
}

fn default_min_free_disk_bytes() -> u64 {
    5 * 1024 * 1024 * 1024
}

fn default_cache_ttl_hours() -> u64 {
    48
}

fn default_cache_cleanup_interval_secs() -> u64 {
    30 * 60
}

fn default_shutdown_timeout_secs() -> u64 {
    15
}

fn default_download_reserve_bytes() -> u64 {
    200 * 1024 * 1024
}

fn default_ffmpeg_path() -> String {
    "ffmpeg".to_string()
}

fn default_ffprobe_path() -> String {
    "ffprobe".to_string()
}

fn default_crf() -> u8 {
    23
}

fn default_preset() -> String {
    "fast".to_string()
}

fn default_speed() -> f64 {
    1.0
}

fn default_blur_fg_scale() -> f64 {
    0.92
}

fn default_logo_scale() -> f64 {
    0.15
}

fn default_logo_position() -> String {
    "top-right".to_string()
}

fn default_logo_opacity() -> f64 {
    0.85
}

fn default_logo_margin() -> u32 {
    20
}

fn default_one() -> usize {
    1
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
