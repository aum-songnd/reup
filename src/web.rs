use crate::analyzer;
use crate::config::{AppConfig, FacebookCredentials};
use crate::db::{Database, JobStats, JobStatus, NewJob};
use crate::facebook::{FacebookClient, FbPageItem};
use crate::scheduler::{self, CancelMap, JobEvent, JobEventTx, ProgressMap, RuntimeLimitsDto, WorkerRuntime};
use anyhow::Result;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Local, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tracing::{error, info, warn};

pub struct AppState {
    pub cfg: AppConfig,
    pub db: Arc<Database>,
    pub fb: Option<FacebookClient>,
    pub runtime: Arc<WorkerRuntime>,
    pub progress: ProgressMap,
    pub cancel_map: CancelMap,
    pub events: JobEventTx,
    pub imported_batches: Arc<Mutex<HashMap<String, Vec<ProfileVideoDto>>>>,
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
    thumbnail: Option<String>,
}

#[derive(Deserialize)]
struct AnalyzeProfileRequest {
    url: String,
    limit: Option<usize>,
    sort_by: Option<String>,
    page_id: Option<String>,
}

#[derive(Serialize)]
struct ProfileVideoDto {
    id: String,
    title: String,
    url: String,
    duration_secs: Option<f64>,
    duration_text: String,
    view_count: Option<u64>,
    like_count: Option<u64>,
    uploader: String,
    platform: String,
    thumbnail: Option<String>,
    suggested_caption: String,
    already_exists: bool,
}

#[derive(Deserialize)]
struct BatchItemRequest {
    url: String,
    title: String,
    caption: String,
    platform: String,
    duration_secs: Option<f64>,
    at: Option<String>,
}

#[derive(Serialize)]
struct PageDto {
    id: String,
    name: String,
    is_default: bool,
    paused: bool,
    pause_reason: Option<String>,
}

#[derive(Deserialize)]
struct AddPageRequest {
    page_id: String,
    access_token: String,
    #[serde(default)]
    is_default: bool,
}

#[derive(Deserialize)]
struct ImportedLinkInput {
    url: String,
    title: Option<String>,
    thumbnail: Option<String>,
}

#[derive(Deserialize)]
struct ImportLinksRequest {
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    items: Vec<ImportedLinkInput>,
    page_id: Option<String>,
}

#[derive(Serialize)]
struct ImportLinksResponse {
    import_id: String,
    count: usize,
    skipped_duplicates: usize,
}

#[derive(Deserialize)]
struct CreateBatchRequest {
    items: Vec<BatchItemRequest>,
    post_type: Option<String>,
    page_id: Option<String>,
    #[serde(default)]
    insert_logo: Option<bool>,
    #[serde(default)]
    download_only: bool,
}

#[derive(Serialize)]
struct CreateBatchResponse {
    added_count: usize,
    skipped_duplicates: usize,
    first_slot: String,
    last_slot: String,
}

#[derive(Deserialize)]
struct CreateJobRequest {
    url: String,
    title: Option<String>,
    caption: Option<String>,
    at: Option<String>,
    post_type: Option<String>,
    page_id: Option<String>,
    #[serde(default)]
    allow_repost: bool,
    #[serde(default)]
    insert_logo: Option<bool>,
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
    page_id: String,
    page_name: String,
    source_url: String,
    platform: String,
    post_type: String,
    title: String,
    caption: String,
    status: String,
    scheduled_local: String,
    fb_video_id: Option<String>,
    error_message: Option<String>,
    progress: Option<String>,
}

pub async fn serve(cfg: AppConfig, port: u16) -> Result<()> {
    let db = Arc::new(Database::open(&cfg.db_path)?);
    let runtime = Arc::new(WorkerRuntime::from_config(&cfg, &db));
    let progress: ProgressMap = Arc::new(Mutex::new(HashMap::new()));
    let cancel_map: CancelMap = Arc::new(Mutex::new(HashMap::new()));
    let fb = match FacebookCredentials::from_env() {
        Ok(creds) => {
            let client = FacebookClient::new(creds.clone(), cfg.facebook.clone());
            let page_name = match client.check_auth().await {
                Ok(info) => info.name,
                Err(_) => "Fanpage Mặc Định".to_string(),
            };
            let _ = db.seed_default_page(&creds.page_id, &page_name, &creds.access_token);
            Some(client)
        }
        Err(e) => {
            error!("Chưa cấu hình đầy đủ .env cho Facebook: {e:#}");
            None
        }
    };

    let (events, _) = tokio::sync::broadcast::channel::<JobEvent>(512);
    {
        let bg_cfg = cfg.clone();
        let bg_db = Arc::clone(&db);
        let bg_fb = fb.clone();
        let bg_runtime = Arc::clone(&runtime);
        let bg_progress = Arc::clone(&progress);
        let bg_cancel = Arc::clone(&cancel_map);
        let bg_events = events.clone();
        tokio::spawn(async move {
            if let Err(e) = scheduler::run_scheduler_loop_arc(
                bg_cfg,
                bg_db,
                bg_fb,
                bg_runtime,
                Some(bg_progress),
                Some(bg_cancel),
                Some(bg_events),
            )
            .await
            {
                error!("Scheduler nền dừng với lỗi: {e:#}");
            }
        });
    }

    let imported_batches = Arc::new(Mutex::new(HashMap::new()));
    let state = Arc::new(AppState {
        cfg,
        db,
        fb,
        runtime,
        progress,
        cancel_map,
        events,
        imported_batches,
    });

    let app = Router::new()
        .route("/", get(index_handler))
        .route("/api/events", get(events_sse_handler))
        .route("/api/monitor", get(monitor_handler))
        .route("/api/settings", get(get_settings_handler).post(update_settings_handler))
        .route("/api/status", get(status_handler))
        .route("/api/pages", get(list_pages_handler).post(add_page_handler))
        .route("/api/pages/:id/default", post(set_default_page_handler))
        .route("/api/pages/:id/pause", post(pause_page_handler))
        .route("/api/pages/:id/resume", post(resume_page_handler))
        .route("/api/pages/:id/delete", post(delete_page_handler))
        .route("/api/pages/:id/avatar", get(page_avatar_handler))
        .route("/api/pages/:id/fb-posts", get(list_fb_posts_handler))
        .route("/api/analyze", post(analyze_handler))
        .route("/api/analyze-profile", post(analyze_profile_handler))
        .route("/api/cookies/douyin", post(save_douyin_cookies_handler))
        .route("/api/cookies/instagram", post(save_instagram_cookies_handler))
        .route("/api/cookies/facebook", post(save_facebook_cookies_handler))
        .route("/api/douyin/cache", post(cache_douyin_handler))
        .route("/api/douyin/cache-batch", post(cache_douyin_batch_handler))
        .route("/api/import-links", post(create_import_links_handler))
        .route("/api/import-links/:id", get(get_import_links_handler))
        .route("/api/thumb", get(thumb_handler))
        .route("/api/jobs", get(list_jobs_handler).post(create_job_handler))
        .route("/api/jobs/batch", post(create_batch_handler))
        .route("/api/jobs/clear-history", post(clear_history_handler))
        .route("/api/jobs/retry-failed", post(retry_failed_handler))
        .route("/api/jobs/bulk-action", post(bulk_job_action_handler))
        .route("/api/jobs/:id/upload-now", post(upload_now_handler))
        .route("/api/jobs/:id/retry", post(retry_handler))
        .route("/api/jobs/:id/cancel", post(cancel_handler))
        .route("/api/jobs/:id/reset", post(reset_handler))
        .route("/api/jobs/:id/delete", post(delete_handler))
        .layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024))
        .layer(middleware::from_fn(cors_middleware))
        .with_state(Arc::clone(&state));

    let shutdown_rt = Arc::clone(&state.runtime);
    let addr = format!("0.0.0.0:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!("Giao diện Web UI đang chạy tại http://{addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            #[cfg(unix)]
            {
                if let Ok(mut sigterm) =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {}
                        _ = sigterm.recv() => {}
                    }
                    shutdown_rt.request_shutdown();
                    return;
                }
            }
            let _ = tokio::signal::ctrl_c().await;
            shutdown_rt.request_shutdown();
        })
        .await?;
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

async fn index_handler() -> Html<String> {
    let html = tokio::fs::read_to_string("src/ui.html")
        .await
        .unwrap_or_else(|_| include_str!("ui.html").to_string());
    Html(html)
}

async fn status_handler(State(state): State<Arc<AppState>>) -> Json<StatusResponse> {
    let slots = state.cfg.scheduler.slots.clone();
    if let Ok(pages) = state.db.list_pages() {
        if let Some(default_page) = pages.into_iter().next() {
            return Json(StatusResponse {
                page_id: Some(default_page.id),
                page_name: Some(default_page.name),
                auth_error: None,
                slots,
            });
        }
    }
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

#[derive(Deserialize)]
struct SaveCookiesRequest {
    content: String,
}

async fn save_cookies_to_file(path_str: &str, content: &str) -> Result<Json<serde_json::Value>, ApiError> {
    if content.trim().is_empty() {
        return Err(anyhow::anyhow!("Nội dung cookie trống").into());
    }
    let path = std::path::Path::new(path_str);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(path, content.as_bytes()).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn save_douyin_cookies_handler(
    Json(req): Json<SaveCookiesRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    save_cookies_to_file("data/douyin_cookies.txt", &req.content).await
}

async fn save_instagram_cookies_handler(
    Json(req): Json<SaveCookiesRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    save_cookies_to_file("data/instagram_cookies.txt", &req.content).await
}

async fn save_facebook_cookies_handler(
    Json(req): Json<SaveCookiesRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    save_cookies_to_file("data/facebook_cookies.txt", &req.content).await
}

#[derive(Deserialize)]
struct CacheDouyinRequest {
    url: String,
    id: Option<String>,
    title: Option<String>,
    uploader: Option<String>,
    duration_secs: Option<f64>,
    width: Option<u32>,
    height: Option<u32>,
    thumbnail: Option<String>,
    play_url: String,
    audio_url: Option<String>,
    platform: Option<String>,
}

fn build_douyin_cached_item(req: CacheDouyinRequest) -> (String, analyzer::DouyinCachedItem) {
    let normalized = analyzer::normalize_source_url(&req.url);
    let width = req.width;
    let height = req.height;
    let is_vertical = match (width, height) {
        (Some(w), Some(h)) => h >= w,
        _ => true,
    };
    let default_platform = if normalized.contains("instagram.com") {
        "Instagram"
    } else if normalized.contains("facebook.com") {
        "Facebook"
    } else {
        "Douyin"
    };
    let platform = req
        .platform
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_platform.to_string());
    let id = req
        .id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            normalized
                .rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or("video")
                .to_string()
        });
    let meta = analyzer::VideoMetadata {
        id,
        title: req
            .title
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("{platform} Video")),
        description: None,
        uploader: req
            .uploader
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| platform.clone()),
        platform,
        duration_secs: req.duration_secs,
        width,
        height,
        is_vertical,
        thumbnail: req.thumbnail,
        webpage_url: normalized.clone(),
        filesize_approx: None,
    };
    (
        normalized,
        analyzer::DouyinCachedItem {
            meta,
            play_url: req.play_url,
            audio_url: req.audio_url.filter(|s| !s.trim().is_empty()),
        },
    )
}

async fn cache_douyin_handler(
    Json(req): Json<CacheDouyinRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if req.play_url.trim().is_empty() {
        return Err(anyhow::anyhow!("Thiếu play_url").into());
    }
    let (normalized, item) = build_douyin_cached_item(req);
    analyzer::cache_douyin_item(&normalized, item);
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn cache_douyin_batch_handler(
    Json(reqs): Json<Vec<CacheDouyinRequest>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut cached = 0usize;
    for req in reqs {
        if req.play_url.trim().is_empty() {
            continue;
        }
        let (normalized, item) = build_douyin_cached_item(req);
        analyzer::cache_douyin_item(&normalized, item);
        cached += 1;
    }
    Ok(Json(serde_json::json!({ "ok": true, "cached": cached })))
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
        thumbnail: meta.thumbnail,
    }))
}

#[derive(Deserialize)]
struct ThumbQuery {
    url: String,
}

async fn thumb_handler(Query(q): Query<ThumbQuery>) -> Response {
    let url = q.url.trim();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let client = reqwest::Client::new();
    match client
        .get(url)
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("image/jpeg")
                .to_string();
            if let Ok(bytes) = resp.bytes().await {
                return ([(header::CONTENT_TYPE, ct)], bytes).into_response();
            }
            StatusCode::BAD_GATEWAY.into_response()
        }
        _ => StatusCode::BAD_GATEWAY.into_response(),
    }
}

#[derive(Deserialize)]
struct ListJobsQuery {
    page_id: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Serialize)]
struct ListJobsResponse {
    items: Vec<JobDto>,
    total: usize,
    limit: usize,
    offset: usize,
    stats: JobStats,
}

async fn events_sse_handler(
    State(state): State<Arc<AppState>>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let rx = state.events.subscribe();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let name = match &ev {
                        JobEvent::Progress { .. } => "progress",
                        JobEvent::JobsChanged { .. } => "jobs_changed",
                    };
                    let data = serde_json::to_string(&ev).unwrap_or_default();
                    return Some((Ok(Event::default().event(name).data(data)), rx));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    let sse_ev = Event::default()
                        .event("jobs_changed")
                        .data(r#"{"type":"jobs_changed","job_id":null,"status":"sync"}"#);
                    return Some((Ok(sse_ev), rx));
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn list_jobs_handler(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListJobsQuery>,
) -> Result<Json<ListJobsResponse>, ApiError> {
    let filter_page_id = query
        .page_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let limit = query.limit.unwrap_or(20).clamp(1, 200);
    let offset = query.offset.unwrap_or(0);
    let page_data = state.db.list_jobs_paginated(
        filter_page_id,
        query.status.as_deref(),
        limit,
        offset,
    )?;
    let pages = state.db.list_pages().unwrap_or_default();
    let page_names: HashMap<String, String> = pages.into_iter().map(|p| (p.id, p.name)).collect();
    let progress_snapshot = state.progress.lock().unwrap().clone();
    let items = page_data
        .jobs
        .into_iter()
        .map(|j| {
            let page_name = page_names
                .get(&j.page_id)
                .cloned()
                .unwrap_or_else(|| j.page_id.clone());
            JobDto {
                progress: progress_snapshot.get(&j.id).cloned(),
                id: j.id,
                page_id: j.page_id,
                page_name,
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
            }
        })
        .collect();
    Ok(Json(ListJobsResponse {
        items,
        total: page_data.total,
        limit,
        offset,
        stats: page_data.stats,
    }))
}

async fn create_job_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateJobRequest>,
) -> Result<Json<CreateJobResponse>, ApiError> {
    let url = analyzer::normalize_source_url(req.url.trim());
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

    let target_page_id = resolve_target_page_id(&state, req.page_id.as_deref())?;

    let is_download_only = req
        .at
        .as_deref()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("download_only"));

    if !is_download_only && !req.allow_repost {
        if let Some((dup_id, dup_status)) = state.db.find_duplicate_for_page(&target_page_id, &url)? {
            return Err(anyhow::anyhow!(
                "Video này đã có trên Fanpage (Job #{dup_id} - trạng thái: {dup_status}), bỏ qua để tránh đăng trùng!"
            )
            .into());
        }
    }

    let is_now = req
        .at
        .as_deref()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("now"));

    let scheduled_at = if is_download_only {
        Utc::now()
    } else {
        match req.at {
            Some(ref s) if !s.trim().is_empty() => scheduler::parse_schedule_time(s)?,
            _ => {
                let fb_opt = resolve_fb_client(&state, &target_page_id);
                let taken = scheduler::collect_taken_slots(&state.db, fb_opt.as_ref(), &target_page_id).await?;
                scheduler::next_available_slot(&state.cfg.scheduler.slots, &taken, Utc::now())?
            }
        }
    };

    let id = state.db.insert_job(&NewJob {
        page_id: target_page_id.clone(),
        source_url: url,
        platform: meta.platform,
        post_type: resolved_type.clone(),
        title: final_title,
        caption: final_caption,
        duration_secs: meta.duration_secs,
        scheduled_at,
        allow_repost: req.allow_repost,
        insert_logo: if is_download_only {
            false
        } else {
            req.insert_logo.unwrap_or(
                state.cfg.video_process.enabled
                    && (state.cfg.video_process.use_page_avatar || state.cfg.video_process.logo_path.is_some()),
            )
        },
        download_only: is_download_only,
    })?;

    let _ = state.events.send(JobEvent::JobsChanged {
        job_id: Some(id),
        status: "pending".to_string(),
    });
    state.runtime.pending_notify.notify_one();

    if is_now {
        if let Some(fb) = resolve_fb_client(&state, &target_page_id) {
            if let Some(job) = state.db.get_job(id)? {
                let bg_cfg = state.cfg.clone();
                let bg_db = Arc::clone(&state.db);
                let bg_rt = Arc::clone(&state.runtime);
                let bg_progress = Arc::clone(&state.progress);
                let bg_cancel = Arc::clone(&state.cancel_map);
                let bg_events = state.events.clone();
                let task_guard = bg_rt.track_task();
                tokio::spawn(async move {
                    let _task_guard = task_guard;
                    if let Err(e) = scheduler::process_single_job(
                        &bg_cfg,
                        &bg_db,
                        &fb,
                        &job,
                        Some(&bg_rt),
                        Some(&bg_progress),
                        Some(&bg_cancel),
                        Some(&bg_events),
                    )
                    .await
                    {
                        if !format!("{e:#}").contains("ALREADY_CLAIMED") {
                            error!("Lỗi đăng ngay job #{}: {e:#}", job.id);
                        }
                    }
                });
            }
        }
    }

    let scheduled_local = if is_download_only {
        "Chỉ tải về máy (không lên lịch)".to_string()
    } else {
        scheduled_at
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    };

    Ok(Json(CreateJobResponse {
        id,
        post_type: resolved_type,
        scheduled_local,
    }))
}

async fn analyze_profile_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AnalyzeProfileRequest>,
) -> Result<Json<Vec<ProfileVideoDto>>, ApiError> {
    let url = req.url.trim();
    if url.is_empty() {
        return Err(anyhow::anyhow!("URL profile/kênh không được để trống").into());
    }
    let limit = req.limit.unwrap_or(15);
    let is_top_views = req.sort_by.as_deref() == Some("top_views");
    let scan_limit = if limit == 0 || is_top_views {
        0
    } else {
        (limit * 3).max(50).min(500)
    };

    let cookie_args = state.cfg.yt_dlp_cookie_args();
    let mut entries =
        analyzer::analyze_profile(&state.cfg.yt_dlp_path, &cookie_args, url, scan_limit).await?;

    let target_page_id = resolve_target_page_id(&state, req.page_id.as_deref()).unwrap_or_default();
    if !target_page_id.is_empty() {
        entries.retain(|e| {
            state
                .db
                .find_duplicate_for_page(&target_page_id, &e.url)
                .ok()
                .flatten()
                .is_none()
        });
    }

    if is_top_views {
        entries.sort_by(|a, b| b.view_count.unwrap_or(0).cmp(&a.view_count.unwrap_or(0)));
    }
    if limit > 0 {
        entries.truncate(limit);
    }

    let dtos = entries
        .into_iter()
        .map(|e| {
            let caption = state
                .cfg
                .format_caption(&e.title, &e.uploader, &e.platform, &e.url);
            ProfileVideoDto {
                id: e.id,
                title: e.title,
                url: e.url,
                duration_secs: e.duration_secs,
                duration_text: analyzer::format_duration(e.duration_secs),
                view_count: e.view_count,
                like_count: e.like_count,
                uploader: e.uploader,
                platform: e.platform,
                thumbnail: e.thumbnail,
                suggested_caption: caption,
                already_exists: false,
            }
        })
        .collect();

    Ok(Json(dtos))
}

async fn create_import_links_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ImportLinksRequest>,
) -> Result<Json<ImportLinksResponse>, ApiError> {
    let target_page_id = resolve_target_page_id(&state, req.page_id.as_deref()).unwrap_or_default();
    let mut items = Vec::new();
    let mut skipped_duplicates = 0usize;

    let raw_inputs: Vec<ImportedLinkInput> = if !req.items.is_empty() {
        req.items
    } else {
        req.urls
            .into_iter()
            .map(|u| ImportedLinkInput {
                url: u,
                title: None,
                thumbnail: None,
            })
            .collect()
    };

    for (idx, entry) in raw_inputs.into_iter().enumerate() {
        let u = analyzer::normalize_source_url(entry.url.trim());
        if !u.starts_with("http") {
            continue;
        }
        if !target_page_id.is_empty()
            && state
                .db
                .find_duplicate_for_page(&target_page_id, &u)
                .ok()
                .flatten()
                .is_some()
        {
            skipped_duplicates += 1;
            continue;
        }
        let u_lower = u.to_ascii_lowercase();
        let platform = if u_lower.contains("facebook.com") {
            "Facebook"
        } else if u_lower.contains("instagram.com") {
            "Instagram"
        } else if u_lower.contains("tiktok.com") {
            "TikTok"
        } else if u_lower.contains("douyin.com") || u_lower.contains("iesdouyin.com") {
            "Douyin"
        } else if u_lower.contains("youtube.com") || u_lower.contains("youtu.be") {
            "Youtube"
        } else {
            "Video"
        }
        .to_string();

        let cached_dy = analyzer::get_cached_douyin_item(&u);
        let short_id = cached_dy
            .as_ref()
            .map(|c| c.meta.id.clone())
            .unwrap_or_else(|| {
                u.split('/')
                    .filter(|s| !s.is_empty())
                    .last()
                    .unwrap_or("video")
                    .to_string()
            });
        let uploader = cached_dy
            .as_ref()
            .map(|c| c.meta.uploader.clone())
            .unwrap_or_else(|| "Facebook/Web".to_string());
        let duration_secs = cached_dy
            .as_ref()
            .and_then(|c| c.meta.duration_secs)
            .or(Some(30.0));
        let duration_text = cached_dy
            .as_ref()
            .map(|c| analyzer::format_duration(c.meta.duration_secs))
            .unwrap_or_else(|| "N/A".to_string());
        let title = cached_dy
            .as_ref()
            .map(|c| c.meta.title.clone())
            .filter(|t| !t.trim().is_empty())
            .or_else(|| entry.title.filter(|t| !t.trim().is_empty()))
            .unwrap_or_else(|| format!("{platform} #{idx_plus} ({short_id})", idx_plus = idx + 1));
        let thumbnail = entry
            .thumbnail
            .or_else(|| cached_dy.and_then(|c| c.meta.thumbnail));
        let caption = state.cfg.format_caption(&title, &uploader, &platform, &u);

        items.push(ProfileVideoDto {
            id: short_id,
            title,
            url: u,
            duration_secs,
            duration_text,
            view_count: None,
            like_count: None,
            uploader,
            platform,
            thumbnail,
            suggested_caption: caption,
            already_exists: false,
        });
    }

    let import_id = format!("{}", Utc::now().timestamp_millis());
    let count = items.len();
    state
        .imported_batches
        .lock()
        .unwrap()
        .insert(import_id.clone(), items);

    Ok(Json(ImportLinksResponse {
        import_id,
        count,
        skipped_duplicates,
    }))
}

async fn get_import_links_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Vec<ProfileVideoDto>>, ApiError> {
    let items = state
        .imported_batches
        .lock()
        .unwrap()
        .remove(&id)
        .ok_or_else(|| anyhow::anyhow!("Danh sách import không tồn tại hoặc đã được mở"))?;
    Ok(Json(items))
}

async fn create_batch_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateBatchRequest>,
) -> Result<Json<CreateBatchResponse>, ApiError> {
    if req.items.is_empty() {
        return Err(anyhow::anyhow!("Chưa chọn video nào để thêm vào lịch").into());
    }

    let target_page_id = resolve_target_page_id(&state, req.page_id.as_deref())?;
    let mut taken = if req.download_only {
        Vec::new()
    } else {
        let fb_opt = resolve_fb_client(&state, &target_page_id);
        scheduler::collect_taken_slots(&state.db, fb_opt.as_ref(), &target_page_id).await?
    };
    let mut first_slot = String::new();
    let mut last_slot = String::new();
    let mut added_count = 0usize;
    let mut skipped_duplicates = 0usize;

    for item in req.items {
        if !req.download_only
            && state
                .db
                .find_duplicate_for_page(&target_page_id, &item.url)?
                .is_some()
        {
            skipped_duplicates += 1;
            continue;
        }
        let sched = if req.download_only {
            Utc::now()
        } else {
            match item.at {
                Some(ref s) if !s.trim().is_empty() => scheduler::parse_schedule_time(s)?,
                _ => scheduler::next_available_slot(&state.cfg.scheduler.slots, &taken, Utc::now())?,
            }
        };
        if !req.download_only {
            taken.push(sched);
        }

        let local_str = sched
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string();
        if first_slot.is_empty() {
            first_slot = local_str.clone();
        }
        last_slot = local_str;

        let plat_lower = item.platform.to_lowercase();
        let url_lower = item.url.to_lowercase();
        let likely_vertical = plat_lower.contains("tiktok")
            || plat_lower.contains("douyin")
            || plat_lower.contains("instagram")
            || url_lower.contains("/shorts/")
            || url_lower.contains("/reel");

        let resolved_type = scheduler::resolve_post_type(
            req.post_type.as_deref(),
            likely_vertical,
            item.duration_secs,
        );

        state.db.insert_job(&NewJob {
            page_id: target_page_id.clone(),
            source_url: item.url,
            platform: item.platform,
            post_type: resolved_type,
            title: item.title,
            caption: item.caption,
            duration_secs: item.duration_secs,
            scheduled_at: sched,
            allow_repost: false,
            insert_logo: if req.download_only {
                false
            } else {
                req.insert_logo.unwrap_or(
                    state.cfg.video_process.enabled
                        && (state.cfg.video_process.use_page_avatar || state.cfg.video_process.logo_path.is_some()),
                )
            },
            download_only: req.download_only,
        })?;
        added_count += 1;
    }

    if added_count > 0 {
        let _ = state.events.send(JobEvent::JobsChanged {
            job_id: None,
            status: "batch_created".to_string(),
        });
        state.runtime.pending_notify.notify_one();
    }

    Ok(Json(CreateBatchResponse {
        added_count,
        skipped_duplicates,
        first_slot,
        last_slot,
    }))
}

async fn upload_now_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = state
        .db
        .get_job(id)?
        .ok_or_else(|| anyhow::anyhow!("Không tìm thấy job #{id}"))?;

    if !matches!(
        job.status,
        JobStatus::Pending | JobStatus::Downloaded | JobStatus::Ready
    ) {
        return Err(anyhow::anyhow!(
            "Job #{id} đang ở trạng thái '{}' nên không thể đăng ngay.",
            job.status.as_str()
        )
        .into());
    }

    let fb = resolve_fb_client(&state, &job.page_id)
        .ok_or_else(|| anyhow::anyhow!("Chưa tìm thấy token cho Fanpage {}", job.page_id))?;

    let bg_cfg = state.cfg.clone();
    let bg_db = Arc::clone(&state.db);
    let bg_rt = Arc::clone(&state.runtime);
    let bg_progress = Arc::clone(&state.progress);
    let bg_cancel = Arc::clone(&state.cancel_map);
    let bg_events = state.events.clone();
    let task_guard = bg_rt.track_task();
    tokio::spawn(async move {
        let _task_guard = task_guard;
        if let Err(e) = scheduler::process_single_job(
            &bg_cfg,
            &bg_db,
            &fb,
            &job,
            Some(&bg_rt),
            Some(&bg_progress),
            Some(&bg_cancel),
            Some(&bg_events),
        )
        .await
        {
            if !format!("{e:#}").contains("ALREADY_CLAIMED") {
                error!("Lỗi upload-now job #{id}: {e:#}");
            }
        }
    });

    Ok(Json(serde_json::json!({
        "message": format!("Đang tải và đăng job #{id} lên Facebook...")
    })))
}

fn resolve_target_page_id(state: &AppState, requested: Option<&str>) -> Result<String> {
    if let Some(pid) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(pid.to_string());
    }
    let pages = state.db.list_pages()?;
    if let Some(first) = pages.into_iter().next() {
        return Ok(first.id);
    }
    anyhow::bail!("Chưa có Fanpage nào được cấu hình. Hãy thêm Fanpage trước.")
}

fn resolve_fb_client(state: &AppState, page_id: &str) -> Option<FacebookClient> {
    if !page_id.is_empty() {
        if let Ok(Some(page)) = state.db.get_page(page_id) {
            return Some(FacebookClient::new(
                FacebookCredentials {
                    page_id: page.id,
                    access_token: page.access_token,
                },
                state.cfg.facebook.clone(),
            ));
        }
    }
    state.fb.clone()
}

async fn list_pages_handler(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<PageDto>>, ApiError> {
    let pages = state.db.list_pages()?;
    Ok(Json(
        pages
            .into_iter()
            .map(|p| PageDto {
                id: p.id,
                name: p.name,
                is_default: p.is_default,
                paused: p.paused,
                pause_reason: p.pause_reason,
            })
            .collect(),
    ))
}

/// Đẩy thư mục dữ liệu (chứa `reup.db` và `logos/`) lên Google Drive trong nền nếu đã cấu hình `rclone`.
fn spawn_drive_push(db_path: &std::path::Path) {
    let data_dir = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("data"))
        .to_path_buf();
    let dest = std::env::var("RCLONE_DEST").unwrap_or_else(|_| "gdrive:fb-reup/data".to_string());

    tokio::spawn(async move {
        let Some(remote_name) = dest.split(':').next().filter(|s| !s.is_empty()) else {
            return;
        };

        let mut list_cmd = tokio::process::Command::new("rclone");
        list_cmd.arg("listremotes");
        #[cfg(windows)]
        list_cmd.creation_flags(0x0800_0000);
        let Ok(list_out) = list_cmd.output().await else {
            return;
        };
        if !list_out.status.success() {
            return;
        }
        let target_remote = format!("{remote_name}:");
        let remotes = String::from_utf8_lossy(&list_out.stdout);
        if !remotes.lines().any(|line| line.trim() == target_remote) {
            return;
        }

        let mut push_cmd = tokio::process::Command::new("rclone");
        push_cmd
            .arg("copy")
            .arg(&data_dir)
            .arg(&dest)
            .args(["--exclude", "*.log", "--exclude", "*.pid"]);
        #[cfg(windows)]
        push_cmd.creation_flags(0x0800_0000);

        match push_cmd.output().await {
            Ok(out) if out.status.success() => {
                info!("Đã tự động đồng bộ DB lên Google Drive ({dest}).");
            }
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                warn!("Tự động đồng bộ DB lên Google Drive thất bại: {}", err.trim());
            }
            Err(e) => {
                warn!("Không chạy được rclone để đồng bộ DB lên Google Drive: {e}");
            }
        }
    });
}

async fn add_page_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AddPageRequest>,
) -> Result<Json<PageDto>, ApiError> {
    let pid = req.page_id.trim();
    let tok = req.access_token.trim();
    if pid.is_empty() || tok.is_empty() {
        return Err(anyhow::anyhow!("Page ID và Access Token không được để trống").into());
    }
    let info = FacebookClient::resolve_page(&state.cfg.facebook.api_version, pid, tok).await?;
    let final_token = info.access_token.unwrap_or_else(|| tok.to_string());
    state
        .db
        .upsert_page(&info.id, &info.name, &final_token, req.is_default)?;
    spawn_drive_push(&state.cfg.db_path);

    Ok(Json(PageDto {
        id: info.id,
        name: info.name,
        is_default: req.is_default,
        paused: false,
        pause_reason: None,
    }))
}

async fn set_default_page_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.db.set_default_page(&id)? {
        spawn_drive_push(&state.cfg.db_path);
        Ok(Json(serde_json::json!({ "message": "Đã đặt làm Fanpage mặc định." })))
    } else {
        Err(anyhow::anyhow!("Không tìm thấy Fanpage {id}").into())
    }
}

async fn delete_page_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.db.delete_page(&id)? {
        spawn_drive_push(&state.cfg.db_path);
        Ok(Json(serde_json::json!({ "message": "Đã xóa Fanpage khỏi danh sách." })))
    } else {
        Err(anyhow::anyhow!("Không tìm thấy Fanpage {id}").into())
    }
}

async fn page_avatar_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let page_id = id.trim();
    if page_id.is_empty() || !page_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return StatusCode::BAD_REQUEST.into_response();
    }

    let base_dir = state
        .cfg
        .db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("data"));
    let avatar_path = base_dir.join("logos").join(format!("{page_id}.png"));

    if !tokio::fs::try_exists(&avatar_path).await.unwrap_or(false) {
        let token = state
            .db
            .get_page(page_id)
            .ok()
            .flatten()
            .map(|p| p.access_token)
            .or_else(|| {
                FacebookCredentials::from_env()
                    .ok()
                    .filter(|c| c.page_id == page_id)
                    .map(|c| c.access_token)
            });

        let Some(token) = token else {
            return StatusCode::NOT_FOUND.into_response();
        };

        if let Err(e) = FacebookClient::download_page_avatar(
            &state.cfg.facebook.api_version,
            page_id,
            &token,
            &state.cfg.video_process.ffmpeg_path,
            &avatar_path,
        )
        .await
        {
            warn!("Không tải được avatar cho Page {page_id}: {e:#}");
            return StatusCode::NOT_FOUND.into_response();
        }
    }

    match tokio::fs::read(&avatar_path).await {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct FbPostsQuery {
    limit: Option<usize>,
}

async fn list_fb_posts_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<FbPostsQuery>,
) -> Result<Json<Vec<FbPageItem>>, ApiError> {
    let page_id = id.trim();
    if page_id.is_empty() {
        return Err(anyhow::anyhow!("Thiếu Page ID").into());
    }
    let token = state
        .db
        .get_page(page_id)?
        .map(|p| p.access_token)
        .or_else(|| {
            FacebookCredentials::from_env()
                .ok()
                .filter(|c| c.page_id == page_id)
                .map(|c| c.access_token)
        })
        .ok_or_else(|| anyhow::anyhow!("Không tìm thấy Page {page_id} trong hệ thống"))?;

    let client = FacebookClient::new(
        FacebookCredentials {
            page_id: page_id.to_string(),
            access_token: token,
        },
        state.cfg.facebook.clone(),
    );
    let limit = q.limit.unwrap_or(25).clamp(1, 200);
    let items = client.list_page_items(limit).await?;
    Ok(Json(items))
}

async fn retry_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.db.retry_job(id, None)? {
        let _ = state.events.send(JobEvent::JobsChanged {
            job_id: Some(id),
            status: "pending".to_string(),
        });
        state.runtime.pending_notify.notify_one();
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
    let cancelled = state.db.cancel_job(id)?;
    if let Some(notify) = state.cancel_map.lock().unwrap().get(&id).cloned() {
        notify.notify_waiters();
    }
    state.progress.lock().unwrap().remove(&id);
    if cancelled {
        let _ = state.events.send(JobEvent::JobsChanged {
            job_id: Some(id),
            status: "cancelled".to_string(),
        });
        Ok(Json(serde_json::json!({
            "message": format!("Đã hủy job #{id}.")
        })))
    } else {
        Err(anyhow::anyhow!("Không thể hủy job #{id}").into())
    }
}

async fn reset_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if let Some(notify) = state.cancel_map.lock().unwrap().get(&id).cloned() {
        notify.notify_waiters();
    }
    state.progress.lock().unwrap().remove(&id);
    if state.db.reset_job(id)? {
        let _ = state.events.send(JobEvent::JobsChanged {
            job_id: Some(id),
            status: "reset".to_string(),
        });
        Ok(Json(serde_json::json!({
            "message": format!("Đã đặt lại job #{id} về hàng đợi.")
        })))
    } else {
        Err(anyhow::anyhow!("Không thể đặt lại job #{id}").into())
    }
}

async fn delete_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.db.delete_job(id)? {
        let _ = state.events.send(JobEvent::JobsChanged {
            job_id: Some(id),
            status: "deleted".to_string(),
        });
        Ok(Json(serde_json::json!({
            "message": format!("Đã xóa job #{id} khỏi lịch sử.")
        })))
    } else {
        Err(anyhow::anyhow!("Không thể xóa job #{id} (đang chạy hoặc không tồn tại)").into())
    }
}

async fn clear_history_handler(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let count = state.db.clear_history()?;
    let _ = state.events.send(JobEvent::JobsChanged {
        job_id: None,
        status: "cleared".to_string(),
    });
    Ok(Json(serde_json::json!({
        "message": format!("Đã xóa {count} mục lịch sử (đã đăng / lỗi / đã hủy).")
    })))
}

async fn retry_failed_handler(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let count = state.db.retry_all_failed()?;
    let _ = state.events.send(JobEvent::JobsChanged {
        job_id: None,
        status: "retried_all".to_string(),
    });
    if count > 0 {
        state.runtime.pending_notify.notify_one();
        state.runtime.ready_notify.notify_one();
    }
    Ok(Json(serde_json::json!({
        "message": format!("Đã đưa {count} bài bị lỗi quay lại hàng đợi.")
    })))
}

async fn get_settings_handler(
    State(state): State<Arc<AppState>>,
) -> Json<RuntimeLimitsDto> {
    Json(state.runtime.snapshot())
}

async fn update_settings_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RuntimeLimitsDto>,
) -> Result<Json<RuntimeLimitsDto>, ApiError> {
    state.runtime.update_limits(&state.db, &req)?;
    Ok(Json(state.runtime.snapshot()))
}

#[derive(Deserialize)]
struct PausePageRequest {
    reason: Option<String>,
}

async fn pause_page_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<PausePageRequest>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let reason = body
        .and_then(|b| b.0.reason)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Tạm dừng thủ công".to_string());
    if state.db.set_page_paused(&id, true, Some(&reason))? {
        Ok(Json(serde_json::json!({ "message": format!("Đã tạm dừng Fanpage {id}.") })))
    } else {
        Err(anyhow::anyhow!("Không tìm thấy Fanpage {id}").into())
    }
}

async fn resume_page_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.db.set_page_paused(&id, false, None)? {
        state.runtime.pending_notify.notify_one();
        state.runtime.ready_notify.notify_one();
        Ok(Json(serde_json::json!({ "message": format!("Đã tiếp tục Fanpage {id}.") })))
    } else {
        Err(anyhow::anyhow!("Không tìm thấy Fanpage {id}").into())
    }
}

#[derive(Deserialize)]
struct BulkJobActionRequest {
    action: String,
    job_ids: Vec<i64>,
}

async fn bulk_job_action_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BulkJobActionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if req.job_ids.len() > 200 {
        return Err(anyhow::anyhow!("Tối đa 200 job mỗi lần thao tác hàng loạt").into());
    }
    let mut affected = 0usize;
    match req.action.as_str() {
        "retry" => {
            for id in req.job_ids {
                if state.db.retry_job(id, None).unwrap_or(false) {
                    affected += 1;
                }
            }
            if affected > 0 {
                state.runtime.pending_notify.notify_one();
                state.runtime.ready_notify.notify_one();
            }
        }
        "cancel" => {
            for id in req.job_ids {
                if let Some(n) = state.cancel_map.lock().unwrap().get(&id).cloned() {
                    n.notify_waiters();
                }
                if state.db.cancel_job(id).unwrap_or(false) {
                    affected += 1;
                }
            }
        }
        other => {
            return Err(anyhow::anyhow!("Hành động không hợp lệ: {other}").into());
        }
    }
    let _ = state.events.send(JobEvent::JobsChanged {
        job_id: None,
        status: "bulk_action".to_string(),
    });
    Ok(Json(serde_json::json!({
        "affected": affected,
        "message": format!("Đã xử lý {affected} job.")
    })))
}

async fn monitor_handler(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (rss_mb, sys_total_mb, sys_avail_mb) = read_linux_mem_stats();
    let cache_bytes = state.db.total_cache_bytes().unwrap_or(0);
    let cache_stats = state.runtime.cache_coord.stats_snapshot();
    let free_disk = crate::cache::available_disk_bytes(&crate::cache::data_base_dir(&state.cfg))
        .await
        .unwrap_or(0);
    let disk_low = free_disk > 0 && free_disk < state.cfg.cache.min_free_disk_bytes;
    let dl_q = state.db.count_downloaded_and_processing().unwrap_or(0);
    let ready_q = state.db.count_ready_and_uploading().unwrap_or(0);
    let job_stats = state
        .db
        .list_jobs_paginated(None, None, 1, 0)
        .map(|p| p.stats)
        .unwrap_or_default();
    let finished = job_stats.published + job_stats.failed;
    let success_rate_pct = if finished > 0 {
        (job_stats.published as f64 / finished as f64) * 100.0
    } else {
        100.0
    };

    Ok(Json(serde_json::json!({
        "process_rss_mb": rss_mb,
        "system_mem_total_mb": sys_total_mb,
        "system_mem_avail_mb": sys_avail_mb,
        "workers": {
            "download": { "active": state.runtime.download_limiter.active(), "limit": state.runtime.download_limiter.limit() },
            "process": { "active": state.runtime.process_limiter.active(), "limit": state.runtime.process_limiter.limit() },
            "upload": { "active": state.runtime.upload_limiter.active(), "limit": state.runtime.upload_limiter.limit() },
        },
        "queues": {
            "downloaded_processing": dl_q,
            "ready_uploading": ready_q,
        },
        "cache": {
            "bytes": cache_bytes,
            "max_bytes": state.cfg.cache.max_cache_bytes,
            "stats": cache_stats,
        },
        "disk": {
            "free_bytes": free_disk,
            "min_free_bytes": state.cfg.cache.min_free_disk_bytes,
            "low_alert": disk_low,
        },
        "jobs": {
            "stats": job_stats,
            "success_rate_pct": (success_rate_pct * 10.0).round() / 10.0,
        }
    })))
}

fn read_linux_mem_stats() -> (f64, f64, f64) {
    let mut rss_kb: u64 = 0;
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(val) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                    rss_kb = val;
                }
                break;
            }
        }
    }
    let mut total_kb: u64 = 0;
    let mut avail_kb: u64 = 0;
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
            }
        }
    }
    (
        (rss_kb as f64 / 1024.0 * 10.0).round() / 10.0,
        (total_kb as f64 / 1024.0).round(),
        (avail_kb as f64 / 1024.0).round(),
    )
}
