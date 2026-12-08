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

    let fragments_str = concurrent_fragments.max(1).to_string();
    let mut child = Command::new(yt_dlp_path)
        .env("PYTHONUNBUFFERED", "1")
        .args(cookie_args)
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
            "bv*[height<=1080][ext=mp4]+ba[ext=m4a]/bv*[height<=1080]+ba/b[ext=mp4]/b",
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
        anyhow::bail!("yt-dlp tải video thất bại: {}", stderr_text.trim());
    }

    let filepath_line = last_filepath
        .context("yt-dlp không trả về đường dẫn file sau khi tải")?;

    let path = PathBuf::from(filepath_line);
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        anyhow::bail!("File video sau khi tải không tồn tại tại: {}", path.display());
    }

    Ok(path)
}
