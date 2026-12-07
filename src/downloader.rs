use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// Tải video từ URL về thư mục `output_dir` dưới dạng MP4 và trả về đường dẫn file thực tế.
pub async fn download_video(
    yt_dlp_path: &str,
    cookie_args: &[String],
    url: &str,
    output_dir: &Path,
) -> Result<PathBuf> {
    tokio::fs::create_dir_all(output_dir)
        .await
        .with_context(|| format!("Không thể tạo thư mục tải về: {}", output_dir.display()))?;

    let template = output_dir.join("%(extractor)s_%(id)s.%(ext)s");
    let template_str = template
        .to_str()
        .context("Đường dẫn thư mục tải về chứa ký tự không hợp lệ")?;

    let output = Command::new(yt_dlp_path)
        .args(cookie_args)
        .args([
            "--no-playlist",
            "--no-warnings",
            "-f",
            "bv*[ext=mp4]+ba[ext=m4a]/b[ext=mp4]/b",
            "--merge-output-format",
            "mp4",
            "--print",
            "after_move:filepath",
            "-o",
            template_str,
            url,
        ])
        .output()
        .await
        .with_context(|| format!("Không thể chạy '{yt_dlp_path}' để tải video"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("yt-dlp tải video thất bại: {}", stderr.trim());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let filepath_line = stdout
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .context("yt-dlp không trả về đường dẫn file sau khi tải")?;

    let path = PathBuf::from(filepath_line);
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        anyhow::bail!("File video sau khi tải không tồn tại tại: {}", path.display());
    }

    Ok(path)
}
