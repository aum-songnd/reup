use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Notify;

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MUX_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const FFPROBE_TIMEOUT: Duration = Duration::from_secs(15);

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
            return tokio::time::timeout(
                DOWNLOAD_TIMEOUT,
                download_direct_mp4(
                    &cached.play_url,
                    cached.audio_url.as_deref(),
                    &cached.meta.id,
                    output_dir,
                    on_progress,
                    cancel,
                ),
            )
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "TIMEOUT: Tải video trực tiếp vượt quá {} phút",
                    DOWNLOAD_TIMEOUT.as_secs() / 60
                )
            })?;
        }
    }

    let fragments_str = concurrent_fragments.max(1).to_string();
    // TikTok thường trả 403 Forbidden khi dùng cookie trình duyệt không khớp TLS fingerprint;
    // tải không kèm cookie (kết hợp curl_cffi impersonation) ổn định hơn.
    // Douyin tự động dùng data/douyin_cookies.txt nếu chưa cấu hình cookie trong config.toml.
    let effective_cookies = crate::analyzer::effective_cookie_args(url, cookie_args);
    let mut cmd = Command::new(yt_dlp_path);
    crate::cache::configure_isolated_process_group(&mut cmd);
    let mut child = cmd
        .env("PYTHONUNBUFFERED", "1")
        .args(&effective_cookies)
        .args([
            "--no-playlist",
            "--no-warnings",
            "--no-color",
            "--continue",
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
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("Không thể chạy '{yt_dlp_path}' để tải video"))?;

    let stdout = child.stdout.take().context("Không mở được stdout của yt-dlp")?;
    let stderr = child.stderr.take().context("Không mở được stderr của yt-dlp")?;

    let stderr_handle = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut collected = std::collections::VecDeque::with_capacity(64);
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() {
                if collected.len() >= 100 {
                    collected.pop_front();
                }
                collected.push_back(line);
            }
        }
        collected.into_iter().collect::<Vec<_>>().join("\n")
    });

    let mut stdout_lines = BufReader::new(stdout).lines();
    let mut last_filepath: Option<String> = None;

    let dl_fut = async {
        loop {
            let next_line = if let Some(ref notify) = cancel {
                tokio::select! {
                    _ = notify.notified() => {
                        crate::cache::kill_child_tree(&mut child).await;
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

        let status = if let Some(ref notify) = cancel {
            tokio::select! {
                _ = notify.notified() => {
                    crate::cache::kill_child_tree(&mut child).await;
                    anyhow::bail!("CANCELLED");
                }
                res = child.wait() => res?,
            }
        } else {
            child.wait().await?
        };
        Ok::<_, anyhow::Error>(status)
    };

    let status = match tokio::time::timeout(DOWNLOAD_TIMEOUT, dl_fut).await {
        Ok(Ok(st)) => st,
        Ok(Err(e)) => {
            crate::cache::kill_child_tree(&mut child).await;
            stderr_handle.abort();
            return Err(e);
        }
        Err(_) => {
            crate::cache::kill_child_tree(&mut child).await;
            stderr_handle.abort();
            anyhow::bail!(
                "TIMEOUT: yt-dlp tải video vượt quá {} phút",
                DOWNLOAD_TIMEOUT.as_secs() / 60
            );
        }
    };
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
    audio_url: Option<&str>,
    video_id: &str,
    output_dir: &Path,
    mut on_progress: F,
    cancel: Option<Arc<Notify>>,
) -> Result<PathBuf>
where
    F: FnMut(String) + Send,
{
    let safe_id: String = video_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let filename = if safe_id.is_empty() {
        "direct_video.mp4".to_string()
    } else {
        format!("direct_{safe_id}.mp4")
    };
    let path = output_dir.join(filename);
    let referer = if play_url.contains("fbcdn.net") {
        "https://www.facebook.com/"
    } else if play_url.contains("cdninstagram.com") {
        "https://www.instagram.com/"
    } else {
        "https://www.douyin.com/"
    };

    if let Some(a_url) = audio_url.filter(|a| !a.is_empty() && *a != play_url) {
        let v_tmp = path.with_extension("v.tmp.mp4");
        let a_tmp = path.with_extension("a.tmp.mp4");
        download_single_stream(play_url, referer, &v_tmp, &mut on_progress, cancel.as_ref()).await?;
        if let Err(e) = download_single_stream(a_url, referer, &a_tmp, &mut |_| {}, cancel.as_ref()).await {
            let _ = tokio::fs::remove_file(&v_tmp).await;
            return Err(e);
        }
        let mut mux_cmd = Command::new("ffmpeg");
        mux_cmd
            .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&v_tmp)
            .arg("-i")
            .arg(&a_tmp)
            .args(["-c", "copy"])
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mux = match mux_cmd.spawn() {
            Ok(child) => match tokio::time::timeout(MUX_TIMEOUT, child.wait_with_output()).await {
                Ok(res) => res,
                Err(_) => {
                    let _ = tokio::fs::remove_file(&v_tmp).await;
                    let _ = tokio::fs::remove_file(&a_tmp).await;
                    anyhow::bail!(
                        "TIMEOUT: ffmpeg ghép audio/video vượt quá {} phút",
                        MUX_TIMEOUT.as_secs() / 60
                    );
                }
            },
            Err(e) => Err(e),
        };
        let _ = tokio::fs::remove_file(&v_tmp).await;
        let _ = tokio::fs::remove_file(&a_tmp).await;
        match mux {
            Ok(o) if o.status.success() => return Ok(path),
            Ok(o) => anyhow::bail!(
                "ffmpeg ghép audio/video thất bại: {}",
                String::from_utf8_lossy(&o.stderr)
            ),
            Err(e) => return Err(e).context("Không thể chạy ffmpeg để ghép audio/video"),
        }
    }

    download_single_stream(play_url, referer, &path, &mut on_progress, cancel.as_ref()).await?;
    if !has_video_stream(&path).await {
        let _ = tokio::fs::remove_file(&path).await;
        anyhow::bail!(
            "File tải về chỉ có âm thanh (không có hình) — Story này là ảnh ghép nhạc hoặc luồng video chưa được bắt đúng."
        );
    }
    Ok(path)
}

async fn has_video_stream(path: &Path) -> bool {
    let mut cmd = Command::new("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v",
        "-show_entries",
        "stream=index",
        "-of",
        "csv=p=0",
    ])
    .arg(path)
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);

    let Ok(child) = cmd.spawn() else {
        return true;
    };
    match tokio::time::timeout(FFPROBE_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(o)) if o.status.success() => !String::from_utf8_lossy(&o.stdout).trim().is_empty(),
        _ => true,
    }
}

async fn download_single_stream<F>(
    stream_url: &str,
    referer: &str,
    dest_path: &Path,
    on_progress: &mut F,
    cancel: Option<&Arc<Notify>>,
) -> Result<()>
where
    F: FnMut(String) + Send,
{
    use tokio::io::AsyncWriteExt;

    static DIRECT_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = DIRECT_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    });

    let mut resp = client
        .get(stream_url)
        .header("Referer", referer)
        .send()
        .await
        .context("Không thể kết nối tải video trực tiếp")?;

    if !resp.status().is_success() {
        anyhow::bail!(
            "Tải video trực tiếp thất bại (HTTP {}). Link CDN có thể đã hết hạn, hãy phân tích lại từ tab Chrome.",
            resp.status()
        );
    }

    let total_bytes = resp.content_length();
    let mut file = tokio::fs::File::create(dest_path)
        .await
        .with_context(|| format!("Không thể tạo file {}", dest_path.display()))?;
    let mut downloaded: u64 = 0;

    loop {
        let next_chunk = if let Some(notify) = cancel {
            tokio::select! {
                _ = notify.notified() => {
                    drop(file);
                    let _ = tokio::fs::remove_file(dest_path).await;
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
        let _ = tokio::fs::remove_file(dest_path).await;
        anyhow::bail!("File tải về quá nhỏ ({downloaded} bytes), có thể link đã hết hạn.");
    }

    Ok(())
}
