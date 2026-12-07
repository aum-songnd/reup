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
    let output = Command::new(yt_dlp_path)
        .args(cookie_args)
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
