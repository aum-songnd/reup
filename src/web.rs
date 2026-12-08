use crate::analyzer;
use crate::config::{AppConfig, FacebookCredentials};
use crate::db::{Database, NewJob};
use crate::facebook::FacebookClient;
use crate::scheduler;
use anyhow::Result;
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Local, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{error, info};

pub struct AppState {
    pub cfg: AppConfig,
    pub db: Arc<Database>,
    pub fb: Option<FacebookClient>,
}

struct ApiError(anyhow::Error);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = serde_json::json!({ "error": format!("{:#}", self.0) });
        (StatusCode::BAD_REQUEST, Json(body)).into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(err: E) -> Self {
        Self(err.into())
    }
}

#[derive(Serialize)]
struct StatusResponse {
    page_id: Option<String>,
    page_name: Option<String>,
    auth_error: Option<String>,
    slots: Vec<String>,
}

#[derive(Deserialize)]
struct AnalyzeRequest {
    url: String,
}

#[derive(Serialize)]
struct AnalyzeResponse {
    id: String,
    title: String,
    uploader: String,
    platform: String,
    duration_text: String,
    resolution_text: String,
    size_text: String,
    suggested_caption: String,
    recommended_post_type: String,
}

#[derive(Deserialize)]
struct CreateJobRequest {
    url: String,
    title: Option<String>,
    caption: Option<String>,
    at: Option<String>,
    post_type: Option<String>,
}

#[derive(Serialize)]
struct CreateJobResponse {
    id: i64,
    post_type: String,
    scheduled_local: String,
}

#[derive(Serialize)]
struct JobDto {
    id: i64,
    source_url: String,
    platform: String,
    post_type: String,
    title: String,
    caption: String,
    status: String,
    scheduled_local: String,
    fb_video_id: Option<String>,
    error_message: Option<String>,
}

pub async fn serve(cfg: AppConfig, port: u16) -> Result<()> {
    let db = Arc::new(Database::open(&cfg.db_path)?);
    let fb = match FacebookCredentials::from_env() {
        Ok(creds) => Some(FacebookClient::new(creds, cfg.facebook.clone())),
        Err(e) => {
            error!("Chưa cấu hình đầy đủ .env cho Facebook: {e:#}");
            None
        }
    };

    if let Some(ref fb_client) = fb {
        let bg_cfg = cfg.clone();
        let bg_db = Arc::clone(&db);
        let bg_fb = fb_client.clone();
        tokio::spawn(async move {
            if let Err(e) = scheduler::run_scheduler_loop_arc(bg_cfg, bg_db, bg_fb).await {
                error!("Scheduler nền dừng với lỗi: {e:#}");
            }
        });
    }

    let state = Arc::new(AppState { cfg, db, fb });

    let app = Router::new()
        .route("/", get(index_handler))
        .route("/api/status", get(status_handler))
        .route("/api/analyze", post(analyze_handler))
        .route("/api/jobs", get(list_jobs_handler).post(create_job_handler))
        .route("/api/jobs/:id/upload-now", post(upload_now_handler))
        .route("/api/jobs/:id/retry", post(retry_handler))
        .route("/api/jobs/:id/cancel", post(cancel_handler))
        .layer(middleware::from_fn(cors_middleware))
        .with_state(state);

    let addr = format!("127.0.0.1:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!("Giao diện Web UI đang chạy tại http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn cors_middleware(req: Request, next: Next) -> Response {
    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        add_cors_headers(resp.headers_mut());
        return resp;
    }
    let mut resp = next.run(req).await;
    add_cors_headers(resp.headers_mut());
    resp
}

fn add_cors_headers(headers: &mut axum::http::HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type"),
    );
}

async fn index_handler() -> Html<&'static str> {
    Html(include_str!("ui.html"))
}

async fn status_handler(State(state): State<Arc<AppState>>) -> Json<StatusResponse> {
    let slots = state.cfg.scheduler.slots.clone();
    match state.fb {
        Some(ref fb) => match fb.check_auth().await {
            Ok(page) => Json(StatusResponse {
                page_id: Some(page.id),
                page_name: Some(page.name),
                auth_error: None,
                slots,
            }),
            Err(e) => Json(StatusResponse {
                page_id: None,
                page_name: None,
                auth_error: Some(format!("{e:#}")),
                slots,
            }),
        },
        None => Json(StatusResponse {
            page_id: None,
            page_name: None,
            auth_error: Some("Thiếu FB_PAGE_ID hoặc FB_PAGE_ACCESS_TOKEN trong .env".to_string()),
            slots,
        }),
    }
}

async fn analyze_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AnalyzeRequest>,
) -> Result<Json<AnalyzeResponse>, ApiError> {
    let cookie_args = state.cfg.yt_dlp_cookie_args();
    let meta = analyzer::analyze_url(&state.cfg.yt_dlp_path, &cookie_args, req.url.trim()).await?;
    let resolution_text = match (meta.width, meta.height) {
        (Some(w), Some(h)) => {
            let orient = if meta.is_vertical { "Dọc" } else { "Ngang" };
            format!("{w}x{h} ({orient})")
        }
        _ => "N/A".to_string(),
    };
    let size_text = match meta.filesize_approx {
        Some(b) => format!("~{:.2} MB", b as f64 / (1024.0 * 1024.0)),
        None => "N/A".to_string(),
    };
    let suggested_caption = state.cfg.format_caption(
        &meta.title,
        &meta.uploader,
        &meta.platform,
        &meta.webpage_url,
    );
    let recommended_post_type =
        scheduler::resolve_post_type(None, meta.is_vertical, meta.duration_secs);

    Ok(Json(AnalyzeResponse {
        id: meta.id,
        title: meta.title,
        uploader: meta.uploader,
        platform: meta.platform,
        duration_text: analyzer::format_duration(meta.duration_secs),
        resolution_text,
        size_text,
        suggested_caption,
        recommended_post_type,
    }))
}

async fn list_jobs_handler(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<JobDto>>, ApiError> {
    let jobs = state.db.list_jobs(None)?;
    let dtos = jobs
        .into_iter()
        .rev()
        .map(|j| JobDto {
            id: j.id,
            source_url: j.source_url,
            platform: j.platform,
            post_type: j.post_type,
            title: j.title,
            caption: j.caption,
            status: j.status.as_str().to_string(),
            scheduled_local: j
                .scheduled_at
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string(),
            fb_video_id: j.fb_video_id,
            error_message: j.error_message,
        })
        .collect();
    Ok(Json(dtos))
}

async fn create_job_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateJobRequest>,
) -> Result<Json<CreateJobResponse>, ApiError> {
    let url = req.url.trim().to_string();
    if url.is_empty() {
        return Err(anyhow::anyhow!("URL không được để trống").into());
    }

    let cookie_args = state.cfg.yt_dlp_cookie_args();
    let meta = analyzer::analyze_url(&state.cfg.yt_dlp_path, &cookie_args, &url).await?;
    let final_title = req
        .title
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| meta.title.clone());
    let final_caption = req.caption.unwrap_or_else(|| {
        state.cfg.format_caption(
            &final_title,
            &meta.uploader,
            &meta.platform,
            &meta.webpage_url,
        )
    });

    let resolved_type = scheduler::resolve_post_type(
        req.post_type.as_deref(),
        meta.is_vertical,
        meta.duration_secs,
    );

    let is_now = req
        .at
        .as_deref()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("now"));

    let scheduled_at = match req.at {
        Some(ref s) if !s.trim().is_empty() => scheduler::parse_schedule_time(s)?,
        _ => {
            let taken = state.db.find_taken_slots()?;
            scheduler::next_available_slot(&state.cfg.scheduler.slots, &taken, Utc::now())?
        }
    };

    let id = state.db.insert_job(&NewJob {
        source_url: url,
        platform: meta.platform,
        post_type: resolved_type.clone(),
        title: final_title,
        caption: final_caption,
        duration_secs: meta.duration_secs,
        scheduled_at,
    })?;

    if is_now {
        if let Some(ref fb) = state.fb {
            if let Some(job) = state.db.get_job(id)? {
                let bg_cfg = state.cfg.clone();
                let bg_db = Arc::clone(&state.db);
                let bg_fb = fb.clone();
                tokio::spawn(async move {
                    if let Err(e) = scheduler::process_single_job(&bg_cfg, &bg_db, &bg_fb, &job).await {
                        error!("Lỗi đăng ngay job #{}: {e:#}", job.id);
                    }
                });
            }
        }
    }

    let scheduled_local = scheduled_at
        .with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string();

    Ok(Json(CreateJobResponse {
        id,
        post_type: resolved_type,
        scheduled_local,
    }))
}

async fn upload_now_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let fb = state
        .fb
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Chưa cấu hình Facebook trong .env"))?
        .clone();

    let job = state
        .db
        .get_job(id)?
        .ok_or_else(|| anyhow::anyhow!("Không tìm thấy job #{id}"))?;

    let bg_cfg = state.cfg.clone();
    let bg_db = Arc::clone(&state.db);
    tokio::spawn(async move {
        if let Err(e) = scheduler::process_single_job(&bg_cfg, &bg_db, &fb, &job).await {
            error!("Lỗi upload-now job #{id}: {e:#}");
        }
    });

    Ok(Json(serde_json::json!({
        "message": format!("Đang tải và đăng job #{id} lên Facebook...")
    })))
}

async fn retry_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.db.retry_job(id, None)? {
        Ok(Json(serde_json::json!({
            "message": format!("Đã đưa job #{id} quay lại hàng đợi.")
        })))
    } else {
        Err(anyhow::anyhow!("Không thể thử lại job #{id}").into())
    }
}

async fn cancel_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.db.cancel_job(id)? {
        Ok(Json(serde_json::json!({
            "message": format!("Đã hủy job #{id}.")
        })))
    } else {
        Err(anyhow::anyhow!("Không thể hủy job #{id}").into())
    }
}
