use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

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

/// Phân tích link video (YouTube, TikTok, Facebook, Instagram...) bằng yt-dlp mà không tải file.
pub async fn analyze_url(
    yt_dlp_path: &str,
    cookie_args: &[String],
    url: &str,
) -> Result<VideoMetadata> {
    let effective_cookies: &[String] = if url.to_ascii_lowercase().contains("tiktok.com") {
        &[]
    } else {
        cookie_args
    };
    let output = Command::new(yt_dlp_path)
        .args(effective_cookies)
        .args([
            "--dump-single-json",
            "--no-playlist",
            "--no-warnings",
            "--skip-download",
            url,
        ])
        .output()
        .await
        .with_context(|| format!("Không thể chạy '{yt_dlp_path}'. Hãy đảm bảo yt-dlp đã được cài đặt."))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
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

    Ok(VideoMetadata {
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
    })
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

/// Quét danh sách video từ một Profile/Kênh/Playlist (TikTok, YouTube, Instagram, Facebook...).
/// Nếu `limit == 0`, sẽ quét tất cả video có thể lấy được.
pub async fn analyze_profile(
    yt_dlp_path: &str,
    cookie_args: &[String],
    url: &str,
    limit: usize,
) -> Result<Vec<PlaylistEntry>> {
    let mut cmd = Command::new(yt_dlp_path);
    cmd.args(cookie_args).args([
        "--flat-playlist",
        "--dump-single-json",
        "--no-warnings",
    ]);
    if limit > 0 {
        let limit_str = limit.min(1000).to_string();
        cmd.args(["--playlist-end", &limit_str]);
    }
    let output = cmd
        .arg(url)
        .output()
        .await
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
            retry_cmd
                .arg(url)
                .output()
                .await
                .with_context(|| format!("Không thể chạy '{yt_dlp_path}' để quét profile"))?
        } else {
            output
        }
    } else {
        output
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("Unsupported URL") && url.contains("facebook.com") {
            anyhow::bail!(
                "yt-dlp chưa hỗ trợ quét trực tiếp tab Reels/Profile của Facebook. Bạn hãy mở trang Facebook Reels đó trên Chrome, bấm icon Extension 'FB Reup Studio' → bấm 'Quét tất cả Reels/Video đang mở trên tab này' để lấy toàn bộ link nhé!"
            );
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
