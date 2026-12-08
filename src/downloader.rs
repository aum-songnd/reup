use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Notify;

/// Tải video từ URL về thư mục `output_dir` dưới dạng MP4 và trả về đường dẫn file thực tế.
/// Hỗ trợ callback tiến trình tải (`on_progress`) và hủy ngang qua `cancel`.
pub async fn download_video<F>(
    yt_dlp_path: &str,
    cookie_args: &[String],
    url: &str,
    output_dir: &Path,
    concurrent_fragments: u32,
    mut on_progress: F,
    cancel: Option<Arc<Notify>>,
) -> Result<PathBuf>
where
    F: FnMut(String) + Send,
{
    tokio::fs::create_dir_all(output_dir)
        .await
        .with_context(|| format!("Không thể tạo thư mục tải về: {}", output_dir.display()))?;

    let template = output_dir.join("%(extractor)s_%(id)s.%(ext)s");
    let template_str = template
        .to_str()
        .context("Đường dẫn thư mục tải về chứa ký tự không hợp lệ")?;

    let normalized_url = crate::analyzer::normalize_source_url(url);
    let url = normalized_url.as_str();

    if let Some(cached) = crate::analyzer::get_cached_douyin_item(url) {
        if !cached.play_url.is_empty() {
            return download_direct_mp4(
                &cached.play_url,
                &cached.meta.id,
                output_dir,
                on_progress,
                cancel,
            )
            .await;
        }
    }

    let fragments_str = concurrent_fragments.max(1).to_string();
    // TikTok thường trả 403 Forbidden khi dùng cookie trình duyệt không khớp TLS fingerprint;
    // tải không kèm cookie (kết hợp curl_cffi impersonation) ổn định hơn.
    // Douyin tự động dùng data/douyin_cookies.txt nếu chưa cấu hình cookie trong config.toml.
    let effective_cookies = crate::analyzer::effective_cookie_args(url, cookie_args);
    let mut child = Command::new(yt_dlp_path)
        .env("PYTHONUNBUFFERED", "1")
        .args(&effective_cookies)
        .args([
            "--no-playlist",
            "--no-warnings",
            "--no-color",
            "--newline",
            "--progress",
            "-N",
            &fragments_str,
            "--retries",
            "5",
            "--fragment-retries",
            "5",
            "--retry-sleep",
            "fragment:exp=1:10",
            "--progress-template",
            "download:PROGRESS:%(progress._percent_str)s|%(progress._speed_str)s|%(progress._eta_str)s|%(progress._downloaded_bytes_str)s|%(progress._total_bytes_str)s",
            "-f",
            "bv*[height<=1080][ext=mp4]+ba[ext=m4a]/bv*[height<=1080]+ba/b[ext=mp4][vcodec!=none]/b[vcodec!=none]",
            "--merge-output-format",
            "mp4",
            "--print",
            "after_move:filepath",
            "-o",
            template_str,
            url,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Không thể chạy '{yt_dlp_path}' để tải video"))?;

    let stdout = child.stdout.take().context("Không mở được stdout của yt-dlp")?;
    let stderr = child.stderr.take().context("Không mở được stderr của yt-dlp")?;

    let stderr_handle = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut collected = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() {
                collected.push(line);
            }
        }
        collected.join("\n")
    });

    let mut stdout_lines = BufReader::new(stdout).lines();
    let mut last_filepath: Option<String> = None;

    loop {
        let next_line = if let Some(ref notify) = cancel {
            tokio::select! {
                _ = notify.notified() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    anyhow::bail!("CANCELLED");
                }
                res = stdout_lines.next_line() => res?,
            }
        } else {
            stdout_lines.next_line().await?
        };

        let Some(line) = next_line else {
            break;
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("PROGRESS:") {
            let parts: Vec<&str> = rest.split('|').map(str::trim).collect();
            let pct = parts.first().copied().unwrap_or("...");
            let speed = parts.get(1).copied().unwrap_or("");
            let eta = parts.get(2).copied().unwrap_or("");
            let dl = parts.get(3).copied().unwrap_or("");
            let total = parts.get(4).copied().unwrap_or("");

            let mut segs = vec![pct.to_string()];
            if !dl.is_empty() && dl != "N/A" && !total.is_empty() && total != "N/A" {
                segs.push(format!("{dl} / {total}"));
            }
            if !speed.is_empty() && speed != "N/A" && speed != "Unknown" {
                segs.push(format!("Tốc độ: {speed}"));
            }
            if !eta.is_empty() && eta != "N/A" && eta != "Unknown" {
                segs.push(format!("Còn {eta}"));
            }
            on_progress(segs.join(" · "));
        } else {
            last_filepath = Some(trimmed.to_string());
        }
    }

    let status = child.wait().await?;
    let stderr_text = stderr_handle.await.unwrap_or_default();

    if !status.success() {
        let err_msg = stderr_text.trim();
        if err_msg.contains("Fresh cookies")
            || (url.to_ascii_lowercase().contains("douyin")
                && (err_msg.contains("403") || err_msg.to_ascii_lowercase().contains("cookie")))
        {
            anyhow::bail!("{}", crate::analyzer::douyin_cookie_hint());
        }
        if err_msg.contains("Requested format is not available") {
            anyhow::bail!(
                "Bài viết không có video để tải (thường là bài ảnh trượt / chỉ có âm thanh trên TikTok/Douyin)"
            );
        }
        anyhow::bail!("yt-dlp tải video thất bại: {err_msg}");
    }

    let filepath_line = last_filepath
        .context("yt-dlp không trả về đường dẫn file sau khi tải")?;

    let path = PathBuf::from(filepath_line);
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        anyhow::bail!("File video sau khi tải không tồn tại tại: {}", path.display());
    }

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if matches!(
            ext.to_ascii_lowercase().as_str(),
            "mp3" | "m4a" | "aac" | "ogg" | "opus" | "wav" | "flac"
        ) {
            let _ = tokio::fs::remove_file(&path).await;
            anyhow::bail!(
                "Nội dung chỉ có âm thanh (.{ext}), không phải video (ví dụ bài ảnh trượt TikTok) — đã bỏ qua để tránh lỗi khi đăng Facebook"
            );
        }
    }

    Ok(path)
}

async fn download_direct_mp4<F>(
    play_url: &str,
    video_id: &str,
    output_dir: &Path,
    mut on_progress: F,
    cancel: Option<Arc<Notify>>,
) -> Result<PathBuf>
where
    F: FnMut(String) + Send,
{
    use tokio::io::AsyncWriteExt;

    let safe_id: String = video_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let filename = if safe_id.is_empty() {
        "douyin_video.mp4".to_string()
    } else {
        format!("douyin_{safe_id}.mp4")
    };
    let path = output_dir.join(filename);

    let client = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .build()?;

    let mut resp = client
        .get(play_url)
        .header("Referer", "https://www.douyin.com/")
        .send()
        .await
        .context("Không thể kết nối tải video Douyin trực tiếp")?;

    if !resp.status().is_success() {
        anyhow::bail!(
            "Tải video Douyin trực tiếp thất bại (HTTP {}). Link CDN có thể đã hết hạn, hãy phân tích lại từ tab Chrome.",
            resp.status()
        );
    }

    let total_bytes = resp.content_length();
    let mut file = tokio::fs::File::create(&path)
        .await
        .with_context(|| format!("Không thể tạo file {}", path.display()))?;
    let mut downloaded: u64 = 0;

    loop {
        let next_chunk = if let Some(ref notify) = cancel {
            tokio::select! {
                _ = notify.notified() => {
                    drop(file);
                    let _ = tokio::fs::remove_file(&path).await;
                    anyhow::bail!("CANCELLED");
                }
                chunk = resp.chunk() => chunk?,
            }
        } else {
            resp.chunk().await?
        };

        let Some(chunk) = next_chunk else {
            break;
        };

        file.write_all(&chunk).await?;
        downloaded += chunk.len() as u64;

        if let Some(total) = total_bytes {
            if total > 0 {
                let pct = (downloaded as f64 / total as f64) * 100.0;
                on_progress(format!(
                    "{pct:.1}% · {:.2} MiB / {:.2} MiB",
                    downloaded as f64 / (1024.0 * 1024.0),
                    total as f64 / (1024.0 * 1024.0)
                ));
            }
        } else {
            on_progress(format!("{:.2} MiB", downloaded as f64 / (1024.0 * 1024.0)));
        }
    }

    file.flush().await?;
    if downloaded < 1024 {
        let _ = tokio::fs::remove_file(&path).await;
        anyhow::bail!("File Douyin tải về quá nhỏ ({downloaded} bytes), có thể link đã hết hạn.");
    }

    Ok(path)
}
