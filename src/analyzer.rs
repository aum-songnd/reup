use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DouyinCachedItem {
    pub meta: VideoMetadata,
    pub play_url: String,
    #[serde(default)]
    pub audio_url: Option<String>,
}

static DOUYIN_CACHE: OnceLock<Mutex<HashMap<String, DouyinCachedItem>>> = OnceLock::new();

fn douyin_cache_file() -> &'static Path {
    Path::new("data/douyin_cache.json")
}

fn with_douyin_cache<R>(f: impl FnOnce(&mut HashMap<String, DouyinCachedItem>) -> R) -> R {
    let lock = DOUYIN_CACHE.get_or_init(|| {
        let initial = std::fs::read_to_string(douyin_cache_file())
            .ok()
            .and_then(|s| serde_json::from_str::<HashMap<String, DouyinCachedItem>>(&s).ok())
            .unwrap_or_default();
        Mutex::new(initial)
    });
    let mut map = lock.lock().unwrap();
    f(&mut map)
}

pub fn cache_douyin_item(url: &str, item: DouyinCachedItem) {
    let key = normalize_source_url(url);
    with_douyin_cache(|map| {
        map.insert(key, item);
        if let Some(parent) = douyin_cache_file().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(map) {
            let _ = std::fs::write(douyin_cache_file(), json);
        }
    });
}

pub fn get_cached_douyin_item(url: &str) -> Option<DouyinCachedItem> {
    let key = normalize_source_url(url);
    with_douyin_cache(|map| map.get(&key).cloned())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoMetadata {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub uploader: String,
    pub platform: String,
    pub duration_secs: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_vertical: bool,
    pub thumbnail: Option<String>,
    pub webpage_url: String,
    pub filesize_approx: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct YtDlpRawJson {
    id: Option<String>,
    title: Option<String>,
    description: Option<String>,
    uploader: Option<String>,
    channel: Option<String>,
    extractor_key: Option<String>,
    extractor: Option<String>,
    duration: Option<f64>,
    width: Option<u32>,
    height: Option<u32>,
    thumbnail: Option<String>,
    webpage_url: Option<String>,
    filesize_approx: Option<u64>,
    filesize: Option<u64>,
}

/// Chuẩn hóa URL nguồn trước khi đưa cho yt-dlp (ví dụ: link Douyin dạng `?modal_id=...` -> `/video/<id>`).
pub fn normalize_source_url(url: &str) -> String {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("douyin.com") {
        if let Some(pos) = lower.find("modal_id=") {
            let after = &trimmed[pos + "modal_id=".len()..];
            let id: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !id.is_empty() {
                return format!("https://www.douyin.com/video/{id}");
            }
        }
    }
    trimmed.to_string()
}

pub(crate) fn effective_cookie_args(url: &str, cookie_args: &[String]) -> Vec<String> {
    let lower = url.to_ascii_lowercase();
    if lower.contains("tiktok.com") {
        return Vec::new();
    }
    if lower.contains("instagram.com") {
        let ig_cookies = std::path::Path::new("data/instagram_cookies.txt");
        if ig_cookies.exists() {
            return vec![
                "--cookies".to_string(),
                ig_cookies.to_string_lossy().into_owned(),
            ];
        }
    }
    if lower.contains("facebook.com") {
        let fb_cookies = std::path::Path::new("data/facebook_cookies.txt");
        if fb_cookies.exists() {
            return vec![
                "--cookies".to_string(),
                fb_cookies.to_string_lossy().into_owned(),
            ];
        }
    }
    if cookie_args.is_empty() && (lower.contains("douyin.com") || lower.contains("iesdouyin.com")) {
        let douyin_cookies = std::path::Path::new("data/douyin_cookies.txt");
        if douyin_cookies.exists() {
            return vec![
                "--cookies".to_string(),
                douyin_cookies.to_string_lossy().into_owned(),
            ];
        }
    }
    cookie_args.to_vec()
}

pub(crate) fn douyin_cookie_hint() -> &'static str {
    "Douyin đang chặn yt-dlp (403). Hãy mở video Douyin đó trên Chrome rồi bấm nút 'Phân tích link' hoặc 'Reup ngay' ngay trong Extension 'FB Reup Studio' để lấy video trực tiếp từ trình duyệt!"
}

/// Phân tích link video (YouTube, TikTok, Douyin, Facebook, Instagram...) bằng yt-dlp mà không tải file.
pub async fn analyze_url(
    yt_dlp_path: &str,
    cookie_args: &[String],
    url: &str,
) -> Result<VideoMetadata> {
    let normalized_url = normalize_source_url(url);
    let url = normalized_url.as_str();
    if let Some(cached) = get_cached_douyin_item(url) {
        return Ok(cached.meta);
    }

    static URL_META_CACHE: OnceLock<Mutex<HashMap<String, (std::time::Instant, VideoMetadata)>>> =
        OnceLock::new();
    let meta_cache = URL_META_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((ts, cached_meta)) = meta_cache.lock().unwrap().get(url).cloned() {
        if ts.elapsed() < std::time::Duration::from_secs(600) {
            return Ok(cached_meta);
        }
    }

    let effective_cookies = effective_cookie_args(url, cookie_args);
    let mut cmd = Command::new(yt_dlp_path);
    cmd.args(&effective_cookies)
        .args([
            "--dump-single-json",
            "--no-playlist",
            "--no-warnings",
            "--skip-download",
            url,
        ])
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(45), cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("TIMEOUT: yt-dlp phân tích link vượt quá 45 giây"))?
        .with_context(|| format!("Không thể chạy '{yt_dlp_path}'. Hãy đảm bảo yt-dlp đã được cài đặt."))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("Fresh cookies")
            || (url.to_ascii_lowercase().contains("douyin")
                && (stderr.contains("403") || stderr.to_ascii_lowercase().contains("cookie")))
        {
            anyhow::bail!("{}", douyin_cookie_hint());
        }
        anyhow::bail!("yt-dlp phân tích link thất bại: {}", stderr.trim());
    }

    let raw_json = String::from_utf8(output.stdout)
        .context("Output JSON từ yt-dlp không phải UTF-8 hợp lệ")?;

    let parsed: YtDlpRawJson = serde_json::from_str(&raw_json)
        .context("Không thể parse metadata JSON từ yt-dlp")?;

    let width = parsed.width;
    let height = parsed.height;
    let is_vertical = match (width, height) {
        (Some(w), Some(h)) => h > w,
        _ => false,
    };

    let uploader = parsed
        .uploader
        .or(parsed.channel)
        .unwrap_or_else(|| "Unknown".to_string());

    let platform = parsed
        .extractor_key
        .or(parsed.extractor)
        .unwrap_or_else(|| "Unknown".to_string());

    let meta = VideoMetadata {
        id: parsed.id.unwrap_or_else(|| "video".to_string()),
        title: parsed.title.unwrap_or_else(|| "Untitled Video".to_string()),
        description: parsed.description,
        uploader,
        platform,
        duration_secs: parsed.duration,
        width,
        height,
        is_vertical,
        thumbnail: parsed.thumbnail,
        webpage_url: parsed.webpage_url.unwrap_or_else(|| url.to_string()),
        filesize_approx: parsed.filesize.or(parsed.filesize_approx),
    };
    {
        let mut map = meta_cache.lock().unwrap();
        if map.len() >= 500 {
            map.retain(|_, (t, _)| t.elapsed() < std::time::Duration::from_secs(600));
            if map.len() >= 500 {
                map.clear();
            }
        }
        map.insert(url.to_string(), (std::time::Instant::now(), meta.clone()));
    }
    Ok(meta)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub id: String,
    pub title: String,
    pub url: String,
    pub duration_secs: Option<f64>,
    pub view_count: Option<u64>,
    pub like_count: Option<u64>,
    pub uploader: String,
    pub platform: String,
    pub thumbnail: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FlatPlaylistJson {
    id: Option<String>,
    title: Option<String>,
    uploader: Option<String>,
    channel: Option<String>,
    extractor_key: Option<String>,
    extractor: Option<String>,
    webpage_url: Option<String>,
    entries: Option<Vec<FlatEntryJson>>,
}

#[derive(Debug, Deserialize)]
struct FlatEntryJson {
    id: Option<String>,
    title: Option<String>,
    url: Option<String>,
    webpage_url: Option<String>,
    duration: Option<f64>,
    view_count: Option<u64>,
    like_count: Option<u64>,
    uploader: Option<String>,
    channel: Option<String>,
    thumbnail: Option<String>,
    thumbnails: Option<Vec<ThumbItem>>,
}

#[derive(Debug, Deserialize)]
struct ThumbItem {
    url: Option<String>,
}

/// Quét danh sách video từ một Profile/Kênh/Playlist (TikTok, YouTube, Instagram, Facebook, Douyin...).
/// Nếu `limit == 0`, sẽ quét tất cả video có thể lấy được.
pub async fn analyze_profile(
    yt_dlp_path: &str,
    cookie_args: &[String],
    url: &str,
    limit: usize,
) -> Result<Vec<PlaylistEntry>> {
    let normalized_url = normalize_source_url(url);
    let url = normalized_url.as_str();
    let effective_cookies = effective_cookie_args(url, cookie_args);
    let mut cmd = Command::new(yt_dlp_path);
    cmd.args(&effective_cookies).args([
        "--flat-playlist",
        "--dump-single-json",
        "--no-warnings",
    ]);
    if limit > 0 {
        let limit_str = limit.min(1000).to_string();
        cmd.args(["--playlist-end", &limit_str]);
    }
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        cmd.arg(url).kill_on_drop(true).output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("TIMEOUT: yt-dlp quét profile vượt quá 120 giây"))?
    .with_context(|| format!("Không thể chạy '{yt_dlp_path}' để quét profile"))?;

    let output = if !output.status.success() && !cookie_args.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("secondary user ID") || url.contains("tiktok.com") {
            let mut retry_cmd = Command::new(yt_dlp_path);
            retry_cmd.args(["--flat-playlist", "--dump-single-json", "--no-warnings"]);
            if limit > 0 {
                let limit_str = limit.min(1000).to_string();
                retry_cmd.args(["--playlist-end", &limit_str]);
            }
            tokio::time::timeout(
                std::time::Duration::from_secs(120),
                retry_cmd.arg(url).kill_on_drop(true).output(),
            )
            .await
            .map_err(|_| anyhow::anyhow!("TIMEOUT: yt-dlp quét profile vượt quá 120 giây"))?
            .with_context(|| format!("Không thể chạy '{yt_dlp_path}' để quét profile"))?
        } else {
            output
        }
    } else {
        output
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let url_lower = url.to_ascii_lowercase();
        if stderr.contains("Unsupported URL") && url_lower.contains("facebook.com") {
            anyhow::bail!(
                "yt-dlp chưa hỗ trợ quét trực tiếp tab Reels/Profile của Facebook. Bạn hãy mở trang Facebook Reels đó trên Chrome, bấm icon Extension 'FB Reup Studio' → bấm 'Quét tất cả Reels/Video đang mở trên tab này' để lấy toàn bộ link nhé!"
            );
        }
        if stderr.contains("Unsupported URL") && url_lower.contains("douyin.com") {
            anyhow::bail!(
                "yt-dlp chưa hỗ trợ quét trực tiếp trang Profile/Kênh của Douyin. Bạn hãy mở trang Douyin đó trên Chrome, bấm icon Extension 'FB Reup Studio' → bấm 'Quét tất cả Reels/Video đang mở trên tab này' để lấy toàn bộ link nhé!"
            );
        }
        if stderr.contains("Fresh cookies")
            || (url_lower.contains("douyin")
                && (stderr.contains("403") || stderr.to_ascii_lowercase().contains("cookie")))
        {
            anyhow::bail!("{}", douyin_cookie_hint());
        }
        anyhow::bail!("yt-dlp quét profile thất bại: {}", stderr.trim());
    }

    let raw_json = String::from_utf8(output.stdout)
        .context("Output JSON từ yt-dlp không phải UTF-8 hợp lệ")?;

    let parsed: FlatPlaylistJson = serde_json::from_str(&raw_json)
        .context("Không thể parse danh sách video từ yt-dlp")?;

    let default_uploader = parsed
        .uploader
        .or(parsed.channel)
        .or(parsed.title.clone())
        .unwrap_or_else(|| "Unknown".to_string());

    let platform = parsed
        .extractor_key
        .or(parsed.extractor)
        .unwrap_or_else(|| "Unknown".to_string());

    let entries = parsed.entries.unwrap_or_default();
    if entries.is_empty() {
        // Nếu URL là 1 video đơn lẻ thay vì playlist
        if let Some(id) = parsed.id {
            return Ok(vec![PlaylistEntry {
                id,
                title: parsed.title.unwrap_or_else(|| "Untitled Video".to_string()),
                url: parsed.webpage_url.unwrap_or_else(|| url.to_string()),
                duration_secs: None,
                view_count: None,
                like_count: None,
                uploader: default_uploader,
                platform,
                thumbnail: None,
            }]);
        }
        anyhow::bail!("Không tìm thấy video nào từ link này.");
    }

    let mut out = Vec::new();
    for entry in entries {
        let id = entry.id.unwrap_or_default();
        let raw_url = entry.webpage_url.or(entry.url).unwrap_or_default();
        let video_url = if raw_url.starts_with("http") {
            raw_url
        } else if platform.to_lowercase().contains("youtube") && !id.is_empty() {
            format!("https://www.youtube.com/watch?v={id}")
        } else if !raw_url.is_empty() {
            raw_url
        } else {
            continue;
        };

        let thumb = entry.thumbnail.or_else(|| {
            entry
                .thumbnails
                .and_then(|list| list.into_iter().last())
                .and_then(|t| t.url)
        });

        out.push(PlaylistEntry {
            id,
            title: entry
                .title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "Untitled Video".to_string()),
            url: video_url,
            duration_secs: entry.duration,
            view_count: entry.view_count,
            like_count: entry.like_count,
            uploader: entry
                .uploader
                .or(entry.channel)
                .unwrap_or_else(|| default_uploader.clone()),
            platform: platform.clone(),
            thumbnail: thumb,
        });
    }

    Ok(out)
}

pub fn format_duration(secs: Option<f64>) -> String {
    match secs {
        Some(s) if s >= 0.0 => {
            let total = s.round() as u64;
            let h = total / 3600;
            let m = (total % 3600) / 60;
            let sec = total % 60;
            if h > 0 {
                format!("{h:02}:{m:02}:{sec:02}")
            } else {
                format!("{m:02}:{sec:02}")
            }
        }
        _ => "N/A".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_source_url;

    #[test]
    fn normalizes_douyin_modal_id_urls() {
        assert_eq!(
            normalize_source_url("https://www.douyin.com/user/MS4wLjABAAAA?modal_id=7400123456789012345"),
            "https://www.douyin.com/video/7400123456789012345"
        );
        assert_eq!(
            normalize_source_url("https://www.douyin.com/discover?foo=bar&modal_id=7400123456789012345&tab=1"),
            "https://www.douyin.com/video/7400123456789012345"
        );
        assert_eq!(
            normalize_source_url("https://v.douyin.com/iRNBho5R/"),
            "https://v.douyin.com/iRNBho5R/"
        );
    }
}
