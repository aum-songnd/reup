use crate::config::{FacebookConfig, FacebookCredentials};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use reqwest::multipart;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tracing::{debug, info, warn};

#[derive(Debug, Clone)]
pub struct FacebookClient {
    http: reqwest::Client,
    creds: FacebookCredentials,
    cfg: FacebookConfig,
}

#[derive(Debug, Clone, Serialize)]
pub struct FbPageItem {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub text: String,
    pub time: Option<String>,
    pub permalink_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PageInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub access_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GraphErrorWrapper {
    error: GraphErrorDetail,
}

#[derive(Debug, Deserialize)]
struct GraphErrorDetail {
    message: String,
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    error_subcode: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct StartUploadResponse {
    upload_session_id: String,
    video_id: String,
    start_offset: serde_json::Value,
    end_offset: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct TransferUploadResponse {
    start_offset: serde_json::Value,
    end_offset: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct FinishUploadResponse {
    success: bool,
}

#[derive(Debug, Deserialize)]
struct StartReelResponse {
    video_id: String,
    upload_url: String,
}

#[derive(Debug, Deserialize)]
struct ReelUploadStatusResponse {
    #[serde(default)]
    success: bool,
}

#[derive(Debug, Clone)]
pub struct FbVideoCheckStatus {
    pub exists: bool,
    pub published: bool,
    pub scheduled: bool,
    pub processing: bool,
    pub errored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FbErrorKind {
    TokenExpired,
    RateLimit { retry_after_secs: Option<u64> },
    Transient,
    Permanent,
}

/// Phân loại lỗi Facebook Graph API / mạng để scheduler quyết định retry, backoff hay tạm dừng Fanpage.
pub fn classify_fb_error(err_msg: &str) -> FbErrorKind {
    let lower = err_msg.to_ascii_lowercase();
    let retry_after_secs = extract_retry_after_secs(err_msg);

    if lower.contains("code=some(190)")
        || lower.contains("code=some(102)")
        || lower.contains("access token has expired")
        || lower.contains("error validating access token")
        || lower.contains("invalid oauth access token")
    {
        return FbErrorKind::TokenExpired;
    }

    if lower.contains("http 429")
        || lower.contains("code=some(4)")
        || lower.contains("code=some(17)")
        || lower.contains("code=some(32)")
        || lower.contains("code=some(368)")
        || lower.contains("code=some(613)")
        || lower.contains("1390008")
        || lower.contains("spam")
        || lower.contains("rate limit")
        || lower.contains("too many")
    {
        return FbErrorKind::RateLimit { retry_after_secs };
    }

    if lower.contains("http 5")
        || lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("stall")
        || lower.contains("connection")
        || lower.contains("reset by peer")
        || lower.contains("broken pipe")
        || lower.contains("unexpectedeof")
        || lower.contains("bị cắt ngắn")
        || lower.contains("upload_phase=transfer")
        || lower.contains("error sending request")
    {
        return FbErrorKind::Transient;
    }

    FbErrorKind::Permanent
}

fn extract_retry_after_secs(msg: &str) -> Option<u64> {
    let idx = msg.find("retry_after=")?;
    let rest = &msg[idx + "retry_after=".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}

fn shared_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(3600))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

const STREAM_CHUNK_SIZE: usize = 256 * 1024; // 256 KiB buffer
const STALL_TIMEOUT: Duration = Duration::from_secs(90);
const TOTAL_UPLOAD_TIMEOUT: Duration = Duration::from_secs(3600);

/// Tạo `reqwest::Body` đọc tuần tự từng buffer nhỏ từ ổ cứng với backpressure tự nhiên,
/// phát hiện EOF sớm và cập nhật `last_progress` để theo dõi stall timeout.
fn stream_file_range<F>(
    file: tokio::fs::File,
    remaining: u64,
    last_progress: Arc<AtomicU64>,
    on_bytes: F,
) -> reqwest::Body
where
    F: FnMut(u64) + Send + 'static,
{
    struct StreamState<F> {
        file: tokio::fs::File,
        remaining: u64,
        sent: u64,
        buf: Vec<u8>,
        last_progress: Arc<AtomicU64>,
        on_bytes: F,
    }

    let state = StreamState {
        file,
        remaining,
        sent: 0,
        buf: vec![0u8; STREAM_CHUNK_SIZE],
        last_progress,
        on_bytes,
    };

    let stream = futures_util::stream::unfold(state, |mut st| async move {
        if st.remaining == 0 {
            return None;
        }
        let to_read = (st.remaining as usize).min(st.buf.len());
        match st.file.read(&mut st.buf[..to_read]).await {
            Ok(0) => {
                let missing = st.remaining;
                st.remaining = 0;
                Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        format!("EOF sớm khi đang stream upload: thiếu {missing} bytes"),
                    )),
                    st,
                ))
            }
            Ok(n) => {
                st.remaining -= n as u64;
                st.sent += n as u64;
                st.last_progress.store(now_millis(), Ordering::Relaxed);
                (st.on_bytes)(st.sent);
                let chunk = bytes::Bytes::copy_from_slice(&st.buf[..n]);
                Some((Ok::<bytes::Bytes, std::io::Error>(chunk), st))
            }
            Err(e) => Some((Err(e), st)),
        }
    });

    reqwest::Body::wrap_stream(stream)
}

async fn send_with_stall_timeout<T, Fut>(
    fut: Fut,
    last_progress: &AtomicU64,
    stall_timeout: Duration,
    total_timeout: Duration,
) -> Result<T>
where
    Fut: std::future::Future<Output = std::result::Result<T, reqwest::Error>>,
{
    let started = tokio::time::Instant::now();
    tokio::pin!(fut);
    let mut ticker = tokio::time::interval(Duration::from_secs(5));
    ticker.tick().await;

    loop {
        tokio::select! {
            res = &mut fut => {
                return res.context("Lỗi kết nối khi gửi dữ liệu lên Facebook");
            }
            _ = ticker.tick() => {
                if started.elapsed() >= total_timeout {
                    anyhow::bail!("TIMEOUT: Tổng thời gian upload vượt quá {} giây", total_timeout.as_secs());
                }
                let last = last_progress.load(Ordering::Relaxed);
                let idle_ms = now_millis().saturating_sub(last);
                if idle_ms >= stall_timeout.as_millis() as u64 {
                    anyhow::bail!("TIMEOUT: Kết nối upload bị treo (không có tiến độ trong {} giây)", stall_timeout.as_secs());
                }
            }
        }
    }
}

impl FacebookClient {
    pub fn new(creds: FacebookCredentials, cfg: FacebookConfig) -> Self {
        Self {
            http: shared_http_client().clone(),
            creds,
            cfg,
        }
    }

    fn graph_url(&self, path: &str) -> String {
        format!("https://graph.facebook.com/{}/{}", self.cfg.api_version, path)
    }

    fn graph_video_url(&self, path: &str) -> String {
        format!(
            "https://graph-video.facebook.com/{}/{}",
            self.cfg.api_version, path
        )
    }

    /// Kiểm tra Page ID và Page Access Token có hợp lệ không.
    pub async fn check_auth(&self) -> Result<PageInfo> {
        let url = self.graph_url(&self.creds.page_id);
        let resp = self
            .http
            .get(&url)
            .query(&[
                ("fields", "id,name"),
                ("access_token", &self.creds.access_token),
            ])
            .send()
            .await
            .context("Lỗi kết nối tới Facebook Graph API")?;

        let status = resp.status();
        let body = resp.text().await.context("Không đọc được phản hồi từ Facebook")?;
        if !status.is_success() {
            return Err(format_graph_error(status.as_u16(), &body));
        }

        serde_json::from_str(&body).context("Không parse được PageInfo từ Facebook")
    }

    /// Xác thực Page ID + Token (hỗ trợ cả Page Token lẫn System User Token để tự lấy Page Token).
    pub async fn resolve_page(api_version: &str, page_id: &str, raw_token: &str) -> Result<PageInfo> {
        let http = shared_http_client();

        let url = format!("https://graph.facebook.com/{api_version}/{page_id}");
        let resp = http
            .get(&url)
            .query(&[("fields", "id,name,access_token"), ("access_token", raw_token)])
            .send()
            .await
            .context("Lỗi kết nối tới Facebook Graph API")?;

        let status = resp.status();
        let body = resp.text().await?;
        if status.is_success() {
            let info: PageInfo = serde_json::from_str(&body)
                .context("Không parse được PageInfo từ Facebook")?;
            return Ok(PageInfo {
                id: info.id,
                name: info.name,
                access_token: Some(info.access_token.unwrap_or_else(|| raw_token.to_string())),
            });
        }

        // Fallback nếu là Page Token không hỗ trợ fields=access_token
        let resp2 = http
            .get(&url)
            .query(&[("fields", "id,name"), ("access_token", raw_token)])
            .send()
            .await?;
        let s2 = resp2.status();
        let b2 = resp2.text().await?;
        if !s2.is_success() {
            return Err(format_graph_error(s2.as_u16(), &b2));
        }
        let info: PageInfo = serde_json::from_str(&b2)?;
        Ok(PageInfo {
            id: info.id,
            name: info.name,
            access_token: Some(raw_token.to_string()),
        })
    }

    /// Tải avatar của Fanpage từ Facebook Graph API và bo tròn thành PNG nền trong suốt.
    pub async fn download_page_avatar(
        api_version: &str,
        page_id: &str,
        access_token: &str,
        ffmpeg_path: &str,
        dest_png: &Path,
    ) -> Result<()> {
        if let Some(parent) = dest_png.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let http = shared_http_client();

        let url = format!("https://graph.facebook.com/{api_version}/{page_id}/picture");
        let resp = http
            .get(&url)
            .query(&[
                ("width", "400"),
                ("redirect", "1"),
                ("access_token", access_token),
            ])
            .send()
            .await
            .context("Lỗi tải avatar Fanpage từ Facebook")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Không tải được avatar Page {page_id} (HTTP {status}): {body}");
        }

        let bytes = resp.bytes().await?;
        let raw_tmp = dest_png.with_extension("raw.tmp");
        tokio::fs::write(&raw_tmp, &bytes).await?;

        let out = tokio::process::Command::new(ffmpeg_path)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
            ])
            .arg(&raw_tmp)
            .args([
                "-vf",
                "scale=256:256:force_original_aspect_ratio=increase,crop=256:256,format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(lte(hypot(X-W/2,Y-H/2),W/2-2),255,0)'",
                "-frames:v",
                "1",
                "-update",
                "1",
            ])
            .arg(dest_png)
            .kill_on_drop(true)
            .output()
            .await;

        let _ = tokio::fs::remove_file(&raw_tmp).await;

        match out {
            Ok(o) if o.status.success() => {
                info!("Đã tải & bo tròn avatar Page {} -> {}", page_id, dest_png.display());
                Ok(())
            }
            Ok(o) => {
                let err = String::from_utf8_lossy(&o.stderr);
                anyhow::bail!("ffmpeg bo tròn avatar Page {page_id} thất bại: {err}");
            }
            Err(e) => Err(e).context("Không thể chạy ffmpeg để xử lý avatar Page"),
        }
    }

    /// Kiểm tra trạng thái video/reel trên Facebook theo `video_id` để tránh đăng trùng sau sự cố.
    pub async fn check_video_status(&self, video_id: &str) -> Result<FbVideoCheckStatus> {
        let url = self.graph_url(video_id);
        let resp = self
            .http
            .get(&url)
            .query(&[
                ("fields", "published,status"),
                ("access_token", &self.creds.access_token),
            ])
            .send()
            .await
            .context("Không thể kiểm tra trạng thái video trên Facebook")?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            if status.as_u16() == 404 || body.contains("\"code\":100") || body.contains("\"code\":803") {
                return Ok(FbVideoCheckStatus {
                    exists: false,
                    published: false,
                    scheduled: false,
                    processing: false,
                    errored: false,
                });
            }
            return Err(format_graph_error(status.as_u16(), &body));
        }

        let val: serde_json::Value = resp.json().await.unwrap_or_default();
        let published = val
            .get("published")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let pub_status = val
            .get("status")
            .and_then(|s| s.get("publishing_phase"))
            .and_then(|p| p.get("publish_status"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let video_status = val
            .get("status")
            .and_then(|s| s.get("video_status"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let is_scheduled = pub_status == "scheduled";
        let is_published = !is_scheduled && (published || pub_status == "published" || video_status == "ready");
        let is_errored = pub_status == "error" || pub_status == "expired" || video_status == "error";
        let is_processing = !is_scheduled
            && !is_published
            && !is_errored
            && (pub_status == "in_progress"
                || pub_status == "uploading"
                || video_status == "processing"
                || video_status == "uploading");

        Ok(FbVideoCheckStatus {
            exists: val.get("id").is_some() || !pub_status.is_empty() || !video_status.is_empty(),
            published: is_published,
            scheduled: is_scheduled,
            processing: is_processing,
            errored: is_errored,
        })
    }

    /// Upload video lên Fanpage bằng giao thức Resumable Upload (3 bước: start -> transfer -> finish)
    /// sử dụng streaming đọc từng buffer nhỏ từ ổ cứng, hỗ trợ phục hồi phiên và timeout theo tiến độ.
    pub async fn upload_video<F, S, B>(
        &self,
        video_path: &Path,
        title: &str,
        description: &str,
        scheduled_publish_time: Option<i64>,
        resume_session: Option<(&str, &str)>,
        mut on_progress: F,
        mut on_session: S,
        mut on_before_finish: B,
    ) -> Result<String>
    where
        F: FnMut(String) + Send,
        S: FnMut(&str, &str) -> Result<()> + Send,
        B: FnMut() -> Result<()> + Send,
    {
        let metadata = tokio::fs::metadata(video_path)
            .await
            .with_context(|| format!("Không tìm thấy file video: {}", video_path.display()))?;
        let file_size = metadata.len();
        if file_size == 0 {
            anyhow::bail!("File video rỗng (0 bytes): {}", video_path.display());
        }

        let endpoint = self.graph_video_url(&format!("{}/videos", self.creds.page_id));
        let max_chunk = self.cfg.chunk_size_bytes.max(1024 * 1024) as u64;

        let mut resumed = false;
        let (mut video_id, mut session_id, mut start_offset, mut end_offset) =
            if let Some((prev_vid, prev_sess)) = resume_session {
                if let Some((sess_id, off_str)) = prev_sess.split_once('|') {
                    if let Ok(off) = off_str.parse::<u64>() {
                        if off > 0 && off <= file_size && !sess_id.is_empty() && !prev_vid.is_empty() {
                            resumed = true;
                            info!(
                                "Thử phục hồi phiên upload video {} từ offset {}/{}...",
                                prev_vid, off, file_size
                            );
                            (
                                prev_vid.to_string(),
                                sess_id.to_string(),
                                off,
                                (off + max_chunk).min(file_size),
                            )
                        } else {
                            (String::new(), String::new(), 0, 0)
                        }
                    } else {
                        (String::new(), String::new(), 0, 0)
                    }
                } else {
                    (String::new(), String::new(), 0, 0)
                }
            } else {
                (String::new(), String::new(), 0, 0)
            };

        if !resumed {
            // 1. START
            info!(
                "Bắt đầu upload video lên Fanpage {} ({} bytes)...",
                self.creds.page_id, file_size
            );
            let start_resp = self
                .http
                .post(&endpoint)
                .timeout(Duration::from_secs(60))
                .form(&[
                    ("upload_phase", "start"),
                    ("file_size", &file_size.to_string()),
                    ("access_token", &self.creds.access_token),
                ])
                .send()
                .await
                .context("Lỗi khi gọi upload_phase=start")?;

            let start_status = start_resp.status();
            let retry_after = parse_retry_after_header(start_resp.headers());
            let start_body = start_resp.text().await?;
            if !start_status.is_success() {
                return Err(format_graph_error_with_retry(start_status.as_u16(), retry_after, &start_body));
            }

            let start_data: StartUploadResponse = serde_json::from_str(&start_body)
                .context("Không parse được phản hồi upload_phase=start")?;
            session_id = start_data.upload_session_id;
            video_id = start_data.video_id;
            start_offset = parse_offset(&start_data.start_offset)?;
            end_offset = parse_offset(&start_data.end_offset)?;
            on_session(&video_id, &format!("{session_id}|{start_offset}"))?;
        }

        // 2. TRANSFER (streaming từng buffer 256 KiB cho mỗi chunk)
        while start_offset < file_size {
            let chunk_end = end_offset.min(start_offset + max_chunk).min(file_size);
            if chunk_end <= start_offset {
                break;
            }
            let len = chunk_end - start_offset;
            let mut file = tokio::fs::File::open(video_path)
                .await
                .with_context(|| format!("Không thể mở file: {}", video_path.display()))?;
            file.seek(std::io::SeekFrom::Start(start_offset)).await?;

            let send_pct = ((start_offset as f64 / file_size as f64) * 100.0).min(99.0);
            on_progress(format!(
                "Video: đang gửi {send_pct:.1}% ({:.1}MB / {:.1}MB)",
                start_offset as f64 / (1024.0 * 1024.0),
                file_size as f64 / (1024.0 * 1024.0)
            ));
            debug!(
                "Đang stream chunk {}-{} / {} ({send_pct:.1}%)",
                start_offset,
                chunk_end,
                file_size,
            );

            let last_progress = Arc::new(AtomicU64::new(now_millis()));
            let body = stream_file_range(file, len, Arc::clone(&last_progress), |_| {});
            let part = multipart::Part::stream_with_length(body, len)
                .file_name("chunk.mp4")
                .mime_str("video/mp4")?;

            let form = multipart::Form::new()
                .text("upload_phase", "transfer")
                .text("upload_session_id", session_id.clone())
                .text("start_offset", start_offset.to_string())
                .text("access_token", self.creds.access_token.clone())
                .part("video_file_chunk", part);

            let transfer_resp = send_with_stall_timeout(
                self.http.post(&endpoint).multipart(form).send(),
                &last_progress,
                STALL_TIMEOUT,
                TOTAL_UPLOAD_TIMEOUT,
            )
            .await
            .context("Lỗi khi gọi upload_phase=transfer")?;

            let t_status = transfer_resp.status();
            let retry_after = parse_retry_after_header(transfer_resp.headers());
            let t_body = transfer_resp.text().await?;
            if !t_status.is_success() {
                return Err(format_graph_error_with_retry(t_status.as_u16(), retry_after, &t_body));
            }

            let t_data: TransferUploadResponse = serde_json::from_str(&t_body)
                .context("Không parse được phản hồi upload_phase=transfer")?;

            let next_start = parse_offset(&t_data.start_offset)?;
            let next_end = parse_offset(&t_data.end_offset)?;

            // Nếu server trả về start_offset không tiến triển, tự tăng theo chunk_end
            start_offset = if next_start > start_offset {
                next_start
            } else {
                chunk_end
            };
            end_offset = if next_end > start_offset {
                next_end
            } else {
                (start_offset + max_chunk).min(file_size)
            };

            on_session(&video_id, &format!("{session_id}|{start_offset}"))?;
            let confirmed_pct = ((start_offset as f64 / file_size as f64) * 100.0).min(99.9);
            on_progress(format!(
                "Video: {confirmed_pct:.1}% đã xác nhận ({:.1}MB / {:.1}MB)",
                start_offset as f64 / (1024.0 * 1024.0),
                file_size as f64 / (1024.0 * 1024.0)
            ));
        }

        // 3. FINISH
        on_before_finish()?;
        on_progress("Đang chờ Facebook xác nhận Video...".to_string());
        info!("Đang hoàn tất đăng video (video_id={video_id})...");
        let sched_str = scheduled_publish_time.map(|ts| ts.to_string());
        let mut finish_form = vec![
            ("upload_phase", "finish"),
            ("upload_session_id", session_id.as_str()),
            ("access_token", self.creds.access_token.as_str()),
            ("title", title),
            ("description", description),
        ];
        if let Some(ref ts) = sched_str {
            finish_form.push(("published", "false"));
            finish_form.push(("unpublished_content_type", "SCHEDULED"));
            finish_form.push(("scheduled_publish_time", ts.as_str()));
        }
        let finish_resp = self
            .http
            .post(&endpoint)
            .timeout(Duration::from_secs(90))
            .form(&finish_form)
            .send()
            .await
            .context("Lỗi khi gọi upload_phase=finish")?;

        let f_status = finish_resp.status();
        let retry_after = parse_retry_after_header(finish_resp.headers());
        let f_body = finish_resp.text().await?;
        if !f_status.is_success() {
            return Err(format_graph_error_with_retry(f_status.as_u16(), retry_after, &f_body));
        }

        let finish_data: FinishUploadResponse = serde_json::from_str(&f_body)
            .context("Không parse được phản hồi upload_phase=finish")?;
        if !finish_data.success {
            anyhow::bail!("Facebook trả về success=false khi hoàn tất upload");
        }

        Ok(video_id)
    }

    /// Upload video dưới dạng Facebook Reels thông qua endpoint `/{page_id}/video_reels`
    /// bằng streaming trực tiếp từ ổ cứng, hỗ trợ phục hồi offset từ `rupload.facebook.com`.
    pub async fn upload_reel<F, S, B>(
        &self,
        video_path: &Path,
        description: &str,
        scheduled_publish_time: Option<i64>,
        resume_session: Option<(&str, &str)>,
        mut on_progress: F,
        mut on_session: S,
        mut on_before_finish: B,
    ) -> Result<String>
    where
        F: FnMut(String) + Send + 'static,
        S: FnMut(&str, &str) -> Result<()> + Send,
        B: FnMut() -> Result<()> + Send,
    {
        let metadata = tokio::fs::metadata(video_path)
            .await
            .with_context(|| format!("Không tìm thấy file video: {}", video_path.display()))?;
        let file_size = metadata.len();
        if file_size == 0 {
            anyhow::bail!("File video rỗng (0 bytes): {}", video_path.display());
        }

        let endpoint = self.graph_url(&format!("{}/video_reels", self.creds.page_id));

        // Thử phục hồi phiên upload Reel nếu có video_id + upload_url từ lần trước
        let mut start_data: Option<StartReelResponse> = None;
        let mut resume_offset: u64 = 0;
        if let Some((prev_vid, prev_url)) = resume_session {
            if !prev_vid.is_empty() && prev_url.starts_with("http") {
                if let Ok(resp) = self
                    .http
                    .get(prev_url)
                    .timeout(Duration::from_secs(15))
                    .header("Authorization", format!("OAuth {}", self.creds.access_token))
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        if let Ok(val) = resp.json::<serde_json::Value>().await {
                            if let Some(off) = val.get("offset").and_then(|v| v.as_u64()) {
                                if off <= file_size {
                                    info!(
                                        "Phục hồi phiên upload Reel {} từ offset {}/{}...",
                                        prev_vid, off, file_size
                                    );
                                    resume_offset = off;
                                    start_data = Some(StartReelResponse {
                                        video_id: prev_vid.to_string(),
                                        upload_url: prev_url.to_string(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        let start_data = match start_data {
            Some(d) => d,
            None => {
                // 1. START REEL UPLOAD
                info!(
                    "Bắt đầu upload Facebook Reel lên Fanpage {} ({} bytes)...",
                    self.creds.page_id, file_size
                );
                let start_resp = self
                    .http
                    .post(&endpoint)
                    .timeout(Duration::from_secs(60))
                    .form(&[
                        ("upload_phase", "start"),
                        ("access_token", &self.creds.access_token),
                    ])
                    .send()
                    .await
                    .context("Lỗi khi gọi video_reels upload_phase=start")?;

                let start_status = start_resp.status();
                let retry_after = parse_retry_after_header(start_resp.headers());
                let start_body = start_resp.text().await?;
                if !start_status.is_success() {
                    return Err(format_graph_error_with_retry(start_status.as_u16(), retry_after, &start_body));
                }

                let parsed: StartReelResponse = serde_json::from_str(&start_body)
                    .context("Không parse được phản hồi video_reels upload_phase=start")?;
                on_session(&parsed.video_id, &parsed.upload_url)?;
                resume_offset = 0;
                parsed
            }
        };

        // 2. STREAM BINARY TO rupload.facebook.com
        if resume_offset < file_size {
            let mut file = tokio::fs::File::open(video_path)
                .await
                .with_context(|| format!("Không thể mở file video: {}", video_path.display()))?;
            if resume_offset > 0 {
                file.seek(std::io::SeekFrom::Start(resume_offset)).await?;
            }
            let remaining = file_size - resume_offset;

            let total_mb = file_size as f64 / (1024.0 * 1024.0);
            let mut last_pct: f64 = -1.0;
            let last_progress = Arc::new(AtomicU64::new(now_millis()));
            let stream_body = stream_file_range(file, remaining, Arc::clone(&last_progress), move |sent| {
                let total_sent = resume_offset + sent;
                let pct = ((total_sent as f64 / file_size as f64) * 100.0).min(99.0);
                if pct - last_pct >= 1.0 || total_sent == file_size {
                    last_pct = pct;
                    on_progress(format!(
                        "Reel: đang gửi {pct:.1}% ({:.1}MB / {total_mb:.1}MB)",
                        total_sent as f64 / (1024.0 * 1024.0)
                    ));
                }
            });

            let upload_resp = send_with_stall_timeout(
                self.http
                    .post(&start_data.upload_url)
                    .header("Authorization", format!("OAuth {}", self.creds.access_token))
                    .header("offset", resume_offset.to_string())
                    .header("file_size", file_size.to_string())
                    .header("Content-Length", remaining.to_string())
                    .body(stream_body)
                    .send(),
                &last_progress,
                STALL_TIMEOUT,
                TOTAL_UPLOAD_TIMEOUT,
            )
            .await
            .context("Lỗi khi stream dữ liệu video tới upload_url của Reel")?;

            let up_status = upload_resp.status();
            let retry_after = parse_retry_after_header(upload_resp.headers());
            let up_body = upload_resp.text().await?;
            if !up_status.is_success() {
                return Err(format_graph_error_with_retry(up_status.as_u16(), retry_after, &up_body));
            }

            let up_data: ReelUploadStatusResponse = serde_json::from_str(&up_body)
                .context("Không parse được phản hồi upload binary của Reel")?;
            if !up_data.success {
                anyhow::bail!("Facebook trả về success=false khi tải dữ liệu Reel: {up_body}");
            }
        }

        // 3. FINISH & PUBLISH / SCHEDULE REEL
        on_before_finish()?;
        info!("Đang hoàn tất đăng Facebook Reel (video_id={})...", start_data.video_id);
        let sched_str = scheduled_publish_time.map(|ts| ts.to_string());
        let video_state = if sched_str.is_some() { "SCHEDULED" } else { "PUBLISHED" };
        let mut finish_form = vec![
            ("upload_phase", "finish"),
            ("video_id", start_data.video_id.as_str()),
            ("video_state", video_state),
            ("description", description),
            ("access_token", self.creds.access_token.as_str()),
        ];
        if let Some(ref ts) = sched_str {
            finish_form.push(("scheduled_publish_time", ts.as_str()));
        }
        let finish_resp = self
            .http
            .post(&endpoint)
            .timeout(Duration::from_secs(90))
            .form(&finish_form)
            .send()
            .await
            .context("Lỗi khi gọi video_reels upload_phase=finish")?;

        let f_status = finish_resp.status();
        let retry_after = parse_retry_after_header(finish_resp.headers());
        let f_body = finish_resp.text().await?;
        if !f_status.is_success() {
            return Err(format_graph_error_with_retry(f_status.as_u16(), retry_after, &f_body));
        }

        let finish_data: ReelUploadStatusResponse = serde_json::from_str(&f_body)
            .context("Không parse được phản hồi video_reels upload_phase=finish")?;
        if !finish_data.success {
            anyhow::bail!("Facebook trả về success=false khi hoàn tất đăng Reel: {f_body}");
        }

        Ok(start_data.video_id)
    }

    /// Lấy danh sách Reels, Video và Bài viết (đã đăng & đang lên lịch) trực tiếp từ Facebook Graph API.
    pub async fn list_page_items(&self, limit: usize) -> Result<Vec<FbPageItem>> {
        let ver = &self.cfg.api_version;
        let pid = &self.creds.page_id;
        let tok = &self.creds.access_token;
        let lim = limit.clamp(1, 200).to_string();

        let reels_url = format!("https://graph.facebook.com/{ver}/{pid}/video_reels");
        let sched_url = format!("https://graph.facebook.com/{ver}/{pid}/scheduled_posts");
        let pub_url = format!("https://graph.facebook.com/{ver}/{pid}/published_posts");
        let videos_url = format!("https://graph.facebook.com/{ver}/{pid}/videos");

        let (reels_res, sched_res, pub_res, videos_res) = tokio::join!(
            self.http
                .get(&reels_url)
                .query(&[
                    ("fields", "id,description,created_time,permalink_url,status"),
                    ("limit", &lim),
                    ("access_token", tok),
                ])
                .send(),
            self.http
                .get(&sched_url)
                .query(&[
                    ("fields", "id,message,created_time,scheduled_publish_time,permalink_url"),
                    ("limit", &lim),
                    ("access_token", tok),
                ])
                .send(),
            self.http
                .get(&pub_url)
                .query(&[
                    ("fields", "id,message,created_time,permalink_url,attachments{media_type,type}"),
                    ("limit", &lim),
                    ("access_token", tok),
                ])
                .send(),
            self.http
                .get(&videos_url)
                .query(&[
                    ("fields", "id,title,description,created_time,permalink_url,published,scheduled_publish_time"),
                    ("limit", &lim),
                    ("access_token", tok),
                ])
                .send(),
        );

        let mut items: Vec<FbPageItem> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut seen_urls: HashSet<String> = HashSet::new();

        if let Ok(resp) = reels_res {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<serde_json::Value>().await {
                    if let Some(arr) = val.get("data").and_then(|d| d.as_array()) {
                        for r in arr {
                            let id = r.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            if id.is_empty() {
                                continue;
                            }
                            seen_ids.insert(id.clone());
                            let pub_phase = r.get("status").and_then(|s| s.get("publishing_phase"));
                            let pub_status = pub_phase
                                .and_then(|p| p.get("publish_status"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("published");
                            let status = match pub_status {
                                "scheduled" => "Đang lên lịch".to_string(),
                                "published" => "Đã đăng".to_string(),
                                "draft" => "Bản nháp".to_string(),
                                other => other.to_string(),
                            };
                            let sched_ts = pub_phase
                                .and_then(|p| p.get("publish_time"))
                                .and_then(parse_fb_time);
                            let created = r.get("created_time").and_then(parse_fb_time);
                            let permalink = r
                                .get("permalink_url")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            if let Some(ref u) = permalink {
                                seen_urls.insert(u.clone());
                            }
                            let text = r
                                .get("description")
                                .and_then(|v| v.as_str())
                                .unwrap_or("(Không có mô tả)")
                                .to_string();
                            items.push(FbPageItem {
                                id,
                                kind: "Reels".to_string(),
                                status,
                                text,
                                time: sched_ts.or(created),
                                permalink_url: permalink,
                            });
                        }
                    }
                }
            } else {
                let st = resp.status();
                let body = resp.text().await.unwrap_or_default();
                warn!("video_reels lỗi ({st}): {body}");
            }
        }

        if let Ok(resp) = sched_res {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<serde_json::Value>().await {
                    if let Some(arr) = val.get("data").and_then(|d| d.as_array()) {
                        for p in arr {
                            let id = p.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            if id.is_empty() || seen_ids.contains(&id) {
                                continue;
                            }
                            let permalink = p
                                .get("permalink_url")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            if let Some(ref u) = permalink {
                                if seen_urls.contains(u) {
                                    continue;
                                }
                                seen_urls.insert(u.clone());
                            }
                            seen_ids.insert(id.clone());
                            let kind = match permalink.as_deref() {
                                Some(u) if u.contains("/reel/") => "Reels",
                                Some(u) if u.contains("/videos/") => "Video",
                                _ => "Bài viết",
                            };
                            let text = p
                                .get("message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("(Không có nội dung)")
                                .to_string();
                            let time = p
                                .get("scheduled_publish_time")
                                .and_then(parse_fb_time)
                                .or_else(|| p.get("created_time").and_then(parse_fb_time));
                            items.push(FbPageItem {
                                id,
                                kind: kind.to_string(),
                                status: "Đang lên lịch".to_string(),
                                text,
                                time,
                                permalink_url: permalink,
                            });
                        }
                    }
                }
            } else {
                let st = resp.status();
                let body = resp.text().await.unwrap_or_default();
                warn!("scheduled_posts lỗi ({st}): {body}");
            }
        }

        if let Ok(resp) = videos_res {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<serde_json::Value>().await {
                    if let Some(arr) = val.get("data").and_then(|d| d.as_array()) {
                        for v in arr {
                            let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            if id.is_empty() || seen_ids.contains(&id) {
                                continue;
                            }
                            let permalink = v
                                .get("permalink_url")
                                .and_then(|x| x.as_str())
                                .map(|s| {
                                    if s.starts_with('/') {
                                        format!("https://www.facebook.com{s}")
                                    } else {
                                        s.to_string()
                                    }
                                });
                            if let Some(ref u) = permalink {
                                if seen_urls.contains(u) || u.contains("/reel/") {
                                    continue;
                                }
                                seen_urls.insert(u.clone());
                            }
                            seen_ids.insert(id.clone());
                            let is_published = v.get("published").and_then(|x| x.as_bool()).unwrap_or(true);
                            let sched_ts = v.get("scheduled_publish_time").and_then(parse_fb_time);
                            let status = if !is_published && sched_ts.is_some() {
                                "Đang lên lịch".to_string()
                            } else if is_published {
                                "Đã đăng".to_string()
                            } else {
                                "Bản nháp".to_string()
                            };
                            let text = v
                                .get("description")
                                .and_then(|x| x.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .or_else(|| v.get("title").and_then(|x| x.as_str()))
                                .unwrap_or("(Video)")
                                .to_string();
                            let time = sched_ts.or_else(|| v.get("created_time").and_then(parse_fb_time));
                            items.push(FbPageItem {
                                id,
                                kind: "Video".to_string(),
                                status,
                                text,
                                time,
                                permalink_url: permalink,
                            });
                        }
                    }
                }
            } else {
                let st = resp.status();
                let body = resp.text().await.unwrap_or_default();
                warn!("videos lỗi ({st}): {body}");
            }
        }

        if let Ok(resp) = pub_res {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<serde_json::Value>().await {
                    if let Some(arr) = val.get("data").and_then(|d| d.as_array()) {
                        for p in arr {
                            let id = p.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            if id.is_empty() || seen_ids.contains(&id) {
                                continue;
                            }
                            let permalink = p
                                .get("permalink_url")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            if let Some(ref u) = permalink {
                                if seen_urls.contains(u) || u.contains("/reel/") {
                                    continue;
                                }
                                seen_urls.insert(u.clone());
                            }
                            seen_ids.insert(id.clone());
                            let media_type = p
                                .get("attachments")
                                .and_then(|a| a.get("data"))
                                .and_then(|d| d.as_array())
                                .and_then(|arr| arr.first())
                                .and_then(|att| att.get("media_type"))
                                .and_then(|v| v.as_str());
                            let kind = match media_type {
                                Some("video") => "Video",
                                _ => "Bài viết",
                            };
                            let text = p
                                .get("message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("(Không có nội dung)")
                                .to_string();
                            let time = p.get("created_time").and_then(parse_fb_time);
                            items.push(FbPageItem {
                                id,
                                kind: kind.to_string(),
                                status: "Đã đăng".to_string(),
                                text,
                                time,
                                permalink_url: permalink,
                            });
                        }
                    }
                }
            } else {
                let st = resp.status();
                let body = resp.text().await.unwrap_or_default();
                warn!("published_posts lỗi ({st}): {body}");
            }
        }

        items.sort_by(|a, b| b.time.cmp(&a.time));
        Ok(items)
    }
}

fn parse_fb_time(val: &serde_json::Value) -> Option<String> {
    if let Some(ts) = val.as_i64() {
        return DateTime::<Utc>::from_timestamp(ts, 0).map(|dt| dt.to_rfc3339());
    }
    val.as_str().map(|s| s.to_string())
}

fn parse_offset(val: &serde_json::Value) -> Result<u64> {
    match val {
        serde_json::Value::Number(n) => n
            .as_u64()
            .context("Offset số không hợp lệ từ Facebook"),
        serde_json::Value::String(s) => s
            .parse::<u64>()
            .with_context(|| format!("Offset chuỗi không hợp lệ từ Facebook: {s}")),
        _ => anyhow::bail!("Kiểu dữ liệu offset không hợp lệ: {val}"),
    }
}

fn parse_retry_after_header(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn format_graph_error_with_retry(status: u16, retry_after: Option<u64>, body: &str) -> anyhow::Error {
    let ra_tag = retry_after
        .map(|s| format!(" retry_after={s}"))
        .unwrap_or_default();
    if let Ok(parsed) = serde_json::from_str::<GraphErrorWrapper>(body) {
        anyhow::anyhow!(
            "Facebook Graph API lỗi (HTTP {status}{ra_tag}, code={:?}, subcode={:?}): {}",
            parsed.error.code,
            parsed.error.error_subcode,
            parsed.error.message
        )
    } else {
        anyhow::anyhow!("Facebook Graph API lỗi (HTTP {status}{ra_tag}): {body}")
    }
}

fn format_graph_error(status: u16, body: &str) -> anyhow::Error {
    format_graph_error_with_retry(status, None, body)
}
