use crate::config::{FacebookConfig, FacebookCredentials};
use anyhow::{Context, Result};
use reqwest::multipart;
use serde::Deserialize;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tracing::{debug, info};

#[derive(Debug, Clone)]
pub struct FacebookClient {
    http: reqwest::Client,
    creds: FacebookCredentials,
    cfg: FacebookConfig,
}

#[derive(Debug, Deserialize)]
pub struct PageInfo {
    pub id: String,
    pub name: String,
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

impl FacebookClient {
    pub fn new(creds: FacebookCredentials, cfg: FacebookConfig) -> Self {
        Self {
            http: reqwest::Client::new(),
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

    /// Upload video lên Fanpage bằng giao thức Resumable Upload (3 bước: start -> transfer -> finish).
    pub async fn upload_video(
        &self,
        video_path: &Path,
        title: &str,
        description: &str,
    ) -> Result<String> {
        let metadata = tokio::fs::metadata(video_path)
            .await
            .with_context(|| format!("Không tìm thấy file video: {}", video_path.display()))?;
        let file_size = metadata.len();
        if file_size == 0 {
            anyhow::bail!("File video rỗng (0 bytes): {}", video_path.display());
        }

        let endpoint = self.graph_video_url(&format!("{}/videos", self.creds.page_id));

        // 1. START
        info!(
            "Bắt đầu upload video lên Fanpage {} ({} bytes)...",
            self.creds.page_id, file_size
        );
        let start_resp = self
            .http
            .post(&endpoint)
            .form(&[
                ("upload_phase", "start"),
                ("file_size", &file_size.to_string()),
                ("access_token", &self.creds.access_token),
            ])
            .send()
            .await
            .context("Lỗi khi gọi upload_phase=start")?;

        let start_status = start_resp.status();
        let start_body = start_resp.text().await?;
        if !start_status.is_success() {
            return Err(format_graph_error(start_status.as_u16(), &start_body));
        }

        let start_data: StartUploadResponse = serde_json::from_str(&start_body)
            .context("Không parse được phản hồi upload_phase=start")?;
        let session_id = start_data.upload_session_id;
        let video_id = start_data.video_id;

        let mut start_offset = parse_offset(&start_data.start_offset)?;
        let mut end_offset = parse_offset(&start_data.end_offset)?;

        // 2. TRANSFER
        let mut file = tokio::fs::File::open(video_path)
            .await
            .with_context(|| format!("Không thể mở file: {}", video_path.display()))?;

        let max_chunk = self.cfg.chunk_size_bytes.max(1024 * 1024) as u64;

        while start_offset < file_size {
            let chunk_end = end_offset.min(start_offset + max_chunk).min(file_size);
            if chunk_end <= start_offset {
                break;
            }
            let len = (chunk_end - start_offset) as usize;
            let mut buffer = vec![0u8; len];

            file.seek(std::io::SeekFrom::Start(start_offset)).await?;
            file.read_exact(&mut buffer).await?;

            debug!(
                "Đang tải chunk {}-{} / {} ({:.1}%)",
                start_offset,
                chunk_end,
                file_size,
                (chunk_end as f64 / file_size as f64) * 100.0
            );

            let part = multipart::Part::bytes(buffer)
                .file_name("chunk.mp4")
                .mime_str("video/mp4")?;

            let form = multipart::Form::new()
                .text("upload_phase", "transfer")
                .text("upload_session_id", session_id.clone())
                .text("start_offset", start_offset.to_string())
                .text("access_token", self.creds.access_token.clone())
                .part("video_file_chunk", part);

            let transfer_resp = self
                .http
                .post(&endpoint)
                .multipart(form)
                .send()
                .await
                .context("Lỗi khi gọi upload_phase=transfer")?;

            let t_status = transfer_resp.status();
            let t_body = transfer_resp.text().await?;
            if !t_status.is_success() {
                return Err(format_graph_error(t_status.as_u16(), &t_body));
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
        }

        // 3. FINISH
        info!("Đang hoàn tất đăng video (video_id={video_id})...");
        let finish_resp = self
            .http
            .post(&endpoint)
            .form(&[
                ("upload_phase", "finish"),
                ("upload_session_id", &session_id),
                ("access_token", &self.creds.access_token),
                ("title", title),
                ("description", description),
            ])
            .send()
            .await
            .context("Lỗi khi gọi upload_phase=finish")?;

        let f_status = finish_resp.status();
        let f_body = finish_resp.text().await?;
        if !f_status.is_success() {
            return Err(format_graph_error(f_status.as_u16(), &f_body));
        }

        let finish_data: FinishUploadResponse = serde_json::from_str(&f_body)
            .context("Không parse được phản hồi upload_phase=finish")?;
        if !finish_data.success {
            anyhow::bail!("Facebook trả về success=false khi hoàn tất upload");
        }

        Ok(video_id)
    }

    /// Upload video dưới dạng Facebook Reels thông qua endpoint `/{page_id}/video_reels`.
    pub async fn upload_reel(&self, video_path: &Path, description: &str) -> Result<String> {
        let metadata = tokio::fs::metadata(video_path)
            .await
            .with_context(|| format!("Không tìm thấy file video: {}", video_path.display()))?;
        let file_size = metadata.len();
        if file_size == 0 {
            anyhow::bail!("File video rỗng (0 bytes): {}", video_path.display());
        }

        let endpoint = self.graph_url(&format!("{}/video_reels", self.creds.page_id));

        // 1. START REEL UPLOAD
        info!(
            "Bắt đầu upload Facebook Reel lên Fanpage {} ({} bytes)...",
            self.creds.page_id, file_size
        );
        let start_resp = self
            .http
            .post(&endpoint)
            .form(&[
                ("upload_phase", "start"),
                ("access_token", &self.creds.access_token),
            ])
            .send()
            .await
            .context("Lỗi khi gọi video_reels upload_phase=start")?;

        let start_status = start_resp.status();
        let start_body = start_resp.text().await?;
        if !start_status.is_success() {
            return Err(format_graph_error(start_status.as_u16(), &start_body));
        }

        let start_data: StartReelResponse = serde_json::from_str(&start_body)
            .context("Không parse được phản hồi video_reels upload_phase=start")?;

        // 2. UPLOAD BINARY TO rupload.facebook.com
        let bytes = tokio::fs::read(video_path)
            .await
            .with_context(|| format!("Không thể đọc file video: {}", video_path.display()))?;

        let upload_resp = self
            .http
            .post(&start_data.upload_url)
            .header("Authorization", format!("OAuth {}", self.creds.access_token))
            .header("offset", "0")
            .header("file_size", file_size.to_string())
            .body(bytes)
            .send()
            .await
            .context("Lỗi khi gửi dữ liệu video tới upload_url của Reel")?;

        let up_status = upload_resp.status();
        let up_body = upload_resp.text().await?;
        if !up_status.is_success() {
            return Err(format_graph_error(up_status.as_u16(), &up_body));
        }

        let up_data: ReelUploadStatusResponse = serde_json::from_str(&up_body)
            .context("Không parse được phản hồi upload binary của Reel")?;
        if !up_data.success {
            anyhow::bail!("Facebook trả về success=false khi tải dữ liệu Reel: {up_body}");
        }

        // 3. FINISH & PUBLISH REEL
        info!("Đang hoàn tất đăng Facebook Reel (video_id={})...", start_data.video_id);
        let finish_resp = self
            .http
            .post(&endpoint)
            .form(&[
                ("upload_phase", "finish"),
                ("video_id", &start_data.video_id),
                ("video_state", "PUBLISHED"),
                ("description", description),
                ("access_token", &self.creds.access_token),
            ])
            .send()
            .await
            .context("Lỗi khi gọi video_reels upload_phase=finish")?;

        let f_status = finish_resp.status();
        let f_body = finish_resp.text().await?;
        if !f_status.is_success() {
            return Err(format_graph_error(f_status.as_u16(), &f_body));
        }

        let finish_data: ReelUploadStatusResponse = serde_json::from_str(&f_body)
            .context("Không parse được phản hồi video_reels upload_phase=finish")?;
        if !finish_data.success {
            anyhow::bail!("Facebook trả về success=false khi hoàn tất đăng Reel: {f_body}");
        }

        Ok(start_data.video_id)
    }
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

fn format_graph_error(status: u16, body: &str) -> anyhow::Error {
    if let Ok(parsed) = serde_json::from_str::<GraphErrorWrapper>(body) {
        anyhow::anyhow!(
            "Facebook Graph API lỗi (HTTP {}, code={:?}, subcode={:?}): {}",
            status,
            parsed.error.code,
            parsed.error.error_subcode,
            parsed.error.message
        )
    } else {
        anyhow::anyhow!("Facebook Graph API lỗi (HTTP {status}): {body}")
    }
}
