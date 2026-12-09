use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Pending,
    Downloading,
    Downloaded,
    Processing,
    Ready,
    Uploading,
    Verifying,
    ScheduledOnFb,
    Published,
    Failed,
    Cancelled,
    DownloadedOnly,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobStatus::Pending => "pending",
            JobStatus::Downloading => "downloading",
            JobStatus::Downloaded => "downloaded",
            JobStatus::Processing => "processing",
            JobStatus::Ready => "ready",
            JobStatus::Uploading => "uploading",
            JobStatus::Verifying => "verifying",
            JobStatus::ScheduledOnFb => "scheduled_fb",
            JobStatus::Published => "published",
            JobStatus::Failed => "failed",
            JobStatus::Cancelled => "cancelled",
            JobStatus::DownloadedOnly => "downloaded_only",
        }
    }

    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "pending" => Ok(JobStatus::Pending),
            "downloading" => Ok(JobStatus::Downloading),
            "downloaded" => Ok(JobStatus::Downloaded),
            "processing" => Ok(JobStatus::Processing),
            "ready" => Ok(JobStatus::Ready),
            "uploading" => Ok(JobStatus::Uploading),
            "verifying" => Ok(JobStatus::Verifying),
            "scheduled_fb" => Ok(JobStatus::ScheduledOnFb),
            "published" => Ok(JobStatus::Published),
            "failed" => Ok(JobStatus::Failed),
            "cancelled" => Ok(JobStatus::Cancelled),
            "downloaded_only" => Ok(JobStatus::DownloadedOnly),
            other => anyhow::bail!("Trạng thái job không hợp lệ: {other}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PageRecord {
    pub id: String,
    pub name: String,
    pub access_token: String,
    pub is_default: bool,
    pub paused: bool,
    pub pause_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VideoJob {
    pub id: i64,
    pub page_id: String,
    pub source_url: String,
    pub platform: String,
    pub post_type: String,
    pub title: String,
    pub caption: String,
    pub duration_secs: Option<f64>,
    pub local_path: Option<String>,
    pub status: JobStatus,
    pub scheduled_at: DateTime<Utc>,
    pub fb_video_id: Option<String>,
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub original_cache_key: Option<String>,
    pub processed_cache_key: Option<String>,
    pub fb_upload_session: Option<String>,
    pub retry_count: i64,
    pub retry_at: Option<DateTime<Utc>>,
    pub allow_repost: bool,
    pub fb_finish_attempted: bool,
    pub fb_upload_type: Option<String>,
    pub insert_logo: bool,
    pub download_only: bool,
}

const JOB_COLS: &str = "id, page_id, source_url, platform, post_type, title, caption, duration_secs,
    local_path, status, scheduled_at, fb_video_id, error_message, created_at, updated_at,
    original_cache_key, processed_cache_key, fb_upload_session, retry_count, retry_at, allow_repost,
    fb_finish_attempted, fb_upload_type, insert_logo, download_only";

#[derive(Debug, Clone)]
pub struct MediaCacheRecord {
    pub cache_key: String,
    pub kind: String,
    pub file_path: String,
    pub file_size: u64,
    pub status: String,
    pub last_accessed_at: String,
    pub content_hash: Option<String>,
    pub file_mtime_ns: Option<i64>,
    pub verified_at: Option<String>,
}

#[derive(Debug, Clone)]
pub enum CacheClaimOutcome {
    Ready(String),
    Claimed,
    Building,
}

#[derive(Debug, Clone)]
pub struct NewJob {
    pub page_id: String,
    pub source_url: String,
    pub platform: String,
    pub post_type: String,
    pub title: String,
    pub caption: String,
    pub duration_secs: Option<f64>,
    pub scheduled_at: DateTime<Utc>,
    pub allow_repost: bool,
    pub insert_logo: bool,
    pub download_only: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct JobStats {
    pub total: usize,
    pub published: usize,
    pub pending: usize,
    pub failed: usize,
}

#[derive(Debug, Clone)]
pub struct PaginatedJobs {
    pub jobs: Vec<VideoJob>,
    pub total: usize,
    pub stats: JobStats,
}

pub struct Database {
    conn: Mutex<Connection>,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("Không thể tạo thư mục chứa DB: {}", parent.display())
                })?;
            }
        }

        let conn = Connection::open(path)
            .with_context(|| format!("Không thể mở SQLite DB: {}", path.display()))?;

        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;
            PRAGMA foreign_keys = ON;
            ",
        )
        .context("Không thể cấu hình SQLite PRAGMA")?;

        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS pages (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                access_token TEXT NOT NULL,
                is_default INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS posted_history (
                page_id TEXT NOT NULL,
                video_key TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (page_id, video_key)
            );
            CREATE TABLE IF NOT EXISTS jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                page_id TEXT NOT NULL DEFAULT '',
                source_url TEXT NOT NULL,
                platform TEXT NOT NULL,
                post_type TEXT NOT NULL DEFAULT 'video',
                title TEXT NOT NULL,
                caption TEXT NOT NULL,
                duration_secs REAL,
                local_path TEXT,
                status TEXT NOT NULL,
                scheduled_at TEXT NOT NULL,
                fb_video_id TEXT,
                error_message TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_jobs_status_sched ON jobs(status, scheduled_at);
            CREATE INDEX IF NOT EXISTS idx_jobs_page_status_sched ON jobs(page_id, status, scheduled_at);
            CREATE TABLE IF NOT EXISTS media_cache (
                cache_key TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                file_path TEXT NOT NULL,
                file_size INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL,
                error_message TEXT,
                created_at TEXT NOT NULL,
                last_accessed_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_media_cache_lru ON media_cache(status, last_accessed_at);
            CREATE TABLE IF NOT EXISTS job_cache_refs (
                job_id INTEGER NOT NULL,
                cache_key TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (job_id, cache_key)
            );
            CREATE TABLE IF NOT EXISTS runtime_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )
        .context("Không thể khởi tạo schema SQLite")?;

        // Migration cho DB cũ
        let _ = conn.execute(
            "ALTER TABLE jobs ADD COLUMN post_type TEXT NOT NULL DEFAULT 'video'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE jobs ADD COLUMN page_id TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute("ALTER TABLE jobs ADD COLUMN original_cache_key TEXT", []);
        let _ = conn.execute("ALTER TABLE jobs ADD COLUMN processed_cache_key TEXT", []);
        let _ = conn.execute("ALTER TABLE jobs ADD COLUMN fb_upload_session TEXT", []);
        let _ = conn.execute("ALTER TABLE jobs ADD COLUMN retry_count INTEGER NOT NULL DEFAULT 0", []);
        let _ = conn.execute("ALTER TABLE jobs ADD COLUMN retry_at TEXT", []);
        let _ = conn.execute("ALTER TABLE jobs ADD COLUMN allow_repost INTEGER NOT NULL DEFAULT 0", []);
        let _ = conn.execute("ALTER TABLE jobs ADD COLUMN fb_finish_attempted INTEGER NOT NULL DEFAULT 0", []);
        let _ = conn.execute("ALTER TABLE jobs ADD COLUMN fb_upload_type TEXT", []);
        let _ = conn.execute("ALTER TABLE jobs ADD COLUMN insert_logo INTEGER NOT NULL DEFAULT 1", []);
        let _ = conn.execute("ALTER TABLE jobs ADD COLUMN download_only INTEGER NOT NULL DEFAULT 0", []);
        let _ = conn.execute("ALTER TABLE media_cache ADD COLUMN content_hash TEXT", []);
        let _ = conn.execute("ALTER TABLE media_cache ADD COLUMN file_mtime_ns INTEGER", []);
        let _ = conn.execute("ALTER TABLE media_cache ADD COLUMN verified_at TEXT", []);
        let _ = conn.execute("ALTER TABLE pages ADD COLUMN paused INTEGER NOT NULL DEFAULT 0", []);
        let _ = conn.execute("ALTER TABLE pages ADD COLUMN pause_reason TEXT", []);

        let db = Self {
            conn: Mutex::new(conn),
        };
        db.backfill_posted_history()?;
        Ok(db)
    }

    fn backfill_posted_history(&self) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT page_id, source_url FROM jobs WHERE status IN ('published', 'scheduled_fb') AND page_id != ''",
        )?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect();
        for (pid, url) in rows {
            let key = normalize_video_key(&url);
            let _ = conn.execute(
                "INSERT OR IGNORE INTO posted_history (page_id, video_key, created_at) VALUES (?1, ?2, ?3)",
                params![pid, key, now],
            );
        }
        Ok(())
    }

    pub fn seed_default_page(&self, id: &str, name: &str, access_token: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM pages", [], |r| r.get(0))?;
        if count == 0 {
            let now = Utc::now().to_rfc3339();
            conn.execute(
                "INSERT INTO pages (id, name, access_token, is_default, created_at) VALUES (?1, ?2, ?3, 1, ?4)",
                params![id, name, access_token, now],
            )?;
        }
        conn.execute(
            "UPDATE jobs SET page_id = ?1 WHERE page_id = ''",
            params![id],
        )?;
        Ok(())
    }

    pub fn upsert_page(&self, id: &str, name: &str, access_token: &str, is_default: bool) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        if is_default {
            conn.execute("UPDATE pages SET is_default = 0", [])?;
        }
        conn.execute(
            "INSERT INTO pages (id, name, access_token, is_default, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               access_token = excluded.access_token,
               is_default = CASE WHEN excluded.is_default = 1 THEN 1 ELSE pages.is_default END",
            params![id, name, access_token, if is_default { 1 } else { 0 }, now],
        )?;
        Ok(())
    }

    pub fn list_pages(&self) -> Result<Vec<PageRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, access_token, is_default, COALESCE(paused, 0), pause_reason
             FROM pages ORDER BY is_default DESC, name ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let def: i64 = row.get(3)?;
            let paused: i64 = row.get(4)?;
            Ok(PageRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                access_token: row.get(2)?,
                is_default: def != 0,
                paused: paused != 0,
                pause_reason: row.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_page(&self, id: &str) -> Result<Option<PageRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, access_token, is_default, COALESCE(paused, 0), pause_reason
             FROM pages WHERE id = ?1",
        )?;
        let row = stmt
            .query_row(params![id], |row| {
                let def: i64 = row.get(3)?;
                let paused: i64 = row.get(4)?;
                Ok(PageRecord {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    access_token: row.get(2)?,
                    is_default: def != 0,
                    paused: paused != 0,
                    pause_reason: row.get(5)?,
                })
            })
            .optional()?;
        Ok(row)
    }

    pub fn set_page_paused(&self, id: &str, paused: bool, reason: Option<&str>) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE pages SET paused = ?1, pause_reason = ?2 WHERE id = ?3",
            params![if paused { 1 } else { 0 }, reason, id],
        )?;
        Ok(changed > 0)
    }

    pub fn set_default_page(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE pages SET is_default = 0", [])?;
        let changed = conn.execute("UPDATE pages SET is_default = 1 WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    pub fn delete_page(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute("DELETE FROM pages WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    pub fn insert_job(&self, job: &NewJob) -> Result<i64> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO jobs (
                page_id, source_url, platform, post_type, title, caption, duration_secs,
                local_path, status, scheduled_at, fb_video_id, error_message,
                created_at, updated_at, allow_repost, insert_logo, download_only
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, NULL, NULL, ?10, ?10, ?11, ?12, ?13)",
            params![
                job.page_id,
                job.source_url,
                job.platform,
                job.post_type,
                job.title,
                job.caption,
                job.duration_secs,
                JobStatus::Pending.as_str(),
                job.scheduled_at.to_rfc3339(),
                now,
                if job.allow_repost { 1 } else { 0 },
                if job.insert_logo { 1 } else { 0 },
                if job.download_only { 1 } else { 0 }
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn get_job(&self, id: i64) -> Result<Option<VideoJob>> {
        let conn = self.conn.lock().unwrap();
        let sql = format!("SELECT {JOB_COLS} FROM jobs WHERE id = ?1");
        let mut stmt = conn.prepare(&sql)?;
        let row = stmt.query_row(params![id], row_to_job).optional()?;
        Ok(row)
    }

    pub fn list_jobs(&self, status_filter: Option<JobStatus>) -> Result<Vec<VideoJob>> {
        let conn = self.conn.lock().unwrap();
        let mut jobs = Vec::new();
        if let Some(status) = status_filter {
            let sql = format!("SELECT {JOB_COLS} FROM jobs WHERE status = ?1 ORDER BY scheduled_at ASC, id ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![status.as_str()], row_to_job)?;
            for r in rows {
                jobs.push(r?);
            }
        } else {
            let sql = format!("SELECT {JOB_COLS} FROM jobs ORDER BY scheduled_at ASC, id ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_job)?;
            for r in rows {
                jobs.push(r?);
            }
        }
        Ok(jobs)
    }

    pub fn list_jobs_paginated(
        &self,
        page_id: Option<&str>,
        status_filter: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<PaginatedJobs> {
        let conn = self.conn.lock().unwrap();
        let page_id = page_id.map(str::trim).filter(|s| !s.is_empty());

        let mut stats = JobStats::default();
        if let Some(pid) = page_id {
            let mut stmt = conn.prepare("SELECT status, COUNT(*) FROM jobs WHERE page_id = ?1 GROUP BY status")?;
            let rows = stmt.query_map(params![pid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for r in rows.flatten() {
                let c = r.1.max(0) as usize;
                stats.total += c;
                match r.0.as_str() {
                    "published" | "scheduled_fb" => stats.published += c,
                    "pending" | "downloading" | "downloaded" | "processing" | "ready" | "uploading" | "verifying" => stats.pending += c,
                    "failed" => stats.failed += c,
                    _ => {}
                }
            }
        } else {
            let mut stmt = conn.prepare("SELECT status, COUNT(*) FROM jobs GROUP BY status")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for r in rows.flatten() {
                let c = r.1.max(0) as usize;
                stats.total += c;
                match r.0.as_str() {
                    "published" | "scheduled_fb" => stats.published += c,
                    "pending" | "downloading" | "downloaded" | "processing" | "ready" | "uploading" | "verifying" => stats.pending += c,
                    "failed" => stats.failed += c,
                    _ => {}
                }
            }
        }

        let mut conditions = Vec::new();
        let mut bind_values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(pid) = page_id {
            bind_values.push(rusqlite::types::Value::Text(pid.to_string()));
            conditions.push(format!("page_id = ?{}", bind_values.len()));
        }
        match status_filter.map(str::trim).filter(|s| !s.is_empty() && *s != "all") {
            Some("pending") => {
                conditions.push("status IN ('pending', 'downloading', 'downloaded', 'processing', 'ready', 'uploading')".to_string());
            }
            Some("published") => {
                conditions.push("status IN ('published', 'scheduled_fb')".to_string());
            }
            Some(other) => {
                bind_values.push(rusqlite::types::Value::Text(other.to_string()));
                conditions.push(format!("status = ?{}", bind_values.len()));
            }
            None => {}
        }

        let where_clause = if conditions.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", conditions.join(" AND "))
        };

        let count_sql = format!("SELECT COUNT(*) FROM jobs {where_clause}");
        let total: i64 = conn.query_row(
            &count_sql,
            rusqlite::params_from_iter(bind_values.iter()),
            |r| r.get(0),
        )?;

        let limit_val = limit.clamp(1, 200) as i64;
        let offset_val = offset as i64;
        let mut query_binds = bind_values;
        query_binds.push(rusqlite::types::Value::Integer(limit_val));
        let limit_idx = query_binds.len();
        query_binds.push(rusqlite::types::Value::Integer(offset_val));
        let offset_idx = query_binds.len();

        let query_sql = format!(
            "SELECT {JOB_COLS}
             FROM jobs {where_clause}
             ORDER BY scheduled_at DESC, id DESC
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );
        let mut stmt = conn.prepare(&query_sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(query_binds.iter()), row_to_job)?;
        let mut jobs = Vec::new();
        for r in rows {
            jobs.push(r?);
        }

        Ok(PaginatedJobs {
            jobs,
            total: total.max(0) as usize,
            stats,
        })
    }

    pub fn find_taken_slots(&self, page_id: &str) -> Result<Vec<DateTime<Utc>>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT scheduled_at FROM jobs
             WHERE page_id = ?1 AND status IN ('pending', 'downloading', 'downloaded', 'processing', 'ready', 'uploading', 'scheduled_fb')",
        )?;
        let rows = stmt.query_map(params![page_id], |row| {
            let s: String = row.get(0)?;
            Ok(s)
        })?;
        let mut out = Vec::new();
        for r in rows {
            if let Ok(dt) = DateTime::parse_from_rfc3339(&r?) {
                out.push(dt.with_timezone(&Utc));
            }
        }
        Ok(out)
    }

    /// Thực thi thao tác SQLite với retry có giới hạn khi gặp lỗi tạm thời (SQLITE_BUSY / SQLITE_LOCKED).
    fn with_conn_retry<T, F>(&self, mut op: F) -> Result<T>
    where
        F: FnMut(&Connection) -> rusqlite::Result<T>,
    {
        let mut attempt = 0u32;
        loop {
            let res = {
                let conn = self.conn.lock().unwrap();
                op(&conn)
            };
            match res {
                Ok(v) => return Ok(v),
                Err(rusqlite::Error::SqliteFailure(err, _))
                    if matches!(
                        err.code,
                        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                    ) && attempt < 4 =>
                {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(25 * attempt as u64));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    pub fn find_prefetch_jobs(&self) -> Result<Vec<VideoJob>> {
        self.find_prefetch_jobs_limited(None)
    }

    pub fn find_prefetch_jobs_limited(&self, limit: Option<usize>) -> Result<Vec<VideoJob>> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let limit_clause = limit.map(|l| format!(" LIMIT {}", l.max(1))).unwrap_or_default();
        let sql = format!(
            "SELECT {JOB_COLS} FROM jobs
             WHERE status = 'pending' AND local_path IS NULL
               AND (retry_at IS NULL OR retry_at <= ?1)
               AND NOT EXISTS (SELECT 1 FROM pages p WHERE p.id = jobs.page_id AND COALESCE(p.paused, 0) = 1)
             ORDER BY scheduled_at ASC, id ASC{limit_clause}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![now], row_to_job)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn find_downloaded_jobs(&self) -> Result<Vec<VideoJob>> {
        self.find_downloaded_jobs_limited(None)
    }

    pub fn find_downloaded_jobs_limited(&self, limit: Option<usize>) -> Result<Vec<VideoJob>> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let limit_clause = limit.map(|l| format!(" LIMIT {}", l.max(1))).unwrap_or_default();
        let sql = format!(
            "SELECT {JOB_COLS} FROM jobs
             WHERE status = 'downloaded'
               AND (retry_at IS NULL OR retry_at <= ?1)
               AND NOT EXISTS (SELECT 1 FROM pages p WHERE p.id = jobs.page_id AND COALESCE(p.paused, 0) = 1)
             ORDER BY scheduled_at ASC, id ASC{limit_clause}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![now], row_to_job)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn find_due_jobs(&self, now: DateTime<Utc>) -> Result<Vec<VideoJob>> {
        let now_str = now.to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let sql = format!(
            "SELECT {JOB_COLS} FROM jobs
             WHERE status IN ('pending', 'downloaded', 'ready')
               AND scheduled_at <= ?1
               AND (retry_at IS NULL OR retry_at <= ?1)
               AND NOT EXISTS (SELECT 1 FROM pages p WHERE p.id = jobs.page_id AND COALESCE(p.paused, 0) = 1)
             ORDER BY scheduled_at ASC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![now_str], row_to_job)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn find_verifying_jobs(&self, now: DateTime<Utc>) -> Result<Vec<VideoJob>> {
        let now_str = now.to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let sql = format!(
            "SELECT {JOB_COLS} FROM jobs
             WHERE status = 'verifying'
               AND (retry_at IS NULL OR retry_at <= ?1)
             ORDER BY updated_at ASC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![now_str], row_to_job)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Đếm số bài đang ở trạng thái `downloaded` hoặc `processing` (dùng cho backpressure).
    pub fn count_downloaded_and_processing(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE status IN ('downloaded', 'processing')",
            [],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    /// Đếm số bài đang ở trạng thái `ready` hoặc `uploading` (dùng cho backpressure).
    pub fn count_ready_and_uploading(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE status IN ('ready', 'uploading')",
            [],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    /// Đếm số bài đang ở trạng thái `scheduled_fb` (chưa tới giờ đăng) của một Fanpage.
    pub fn count_future_fb_scheduled(&self, page_id: &str, now: DateTime<Utc>) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM jobs
             WHERE page_id = ?1 AND status = 'scheduled_fb' AND scheduled_at > ?2",
            params![page_id, now.to_rfc3339()],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    /// Tìm các job đã tải xong (`ready`) có giờ hẹn nằm trong khoảng [now + 11 phút .. now + 29 ngày] để đẩy lên mục "Đã lên lịch" của Facebook.
    pub fn find_fb_schedulable_jobs(&self, min_time: DateTime<Utc>, max_time: DateTime<Utc>) -> Result<Vec<VideoJob>> {
        let now_str = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let sql = format!(
            "SELECT {JOB_COLS} FROM jobs
             WHERE status = 'ready' AND scheduled_at >= ?1 AND scheduled_at <= ?2
               AND (retry_at IS NULL OR retry_at <= ?3)
               AND NOT EXISTS (SELECT 1 FROM pages p WHERE p.id = jobs.page_id AND COALESCE(p.paused, 0) = 1)
             ORDER BY scheduled_at ASC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![min_time.to_rfc3339(), max_time.to_rfc3339(), now_str], row_to_job)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Atomic job claiming: chỉ cho phép 1 worker nhận quyền tải job từ trạng thái `pending` (hoặc `ready`/`downloaded` nếu file bị thiếu).
    pub fn claim_for_download(&self, id: i64) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs SET status = ?1, error_message = NULL, updated_at = ?2
             WHERE id = ?3 AND status IN ('pending', 'downloaded', 'ready')",
            params![JobStatus::Downloading.as_str(), now, id],
        )?;
        Ok(changed > 0)
    }

    /// Cập nhật có điều kiện sang `downloaded` (chỉ khi đang `downloading`, không ghi đè `cancelled`).
    pub fn mark_downloaded_conditional(
        &self,
        id: i64,
        local_path: &str,
        original_cache_key: Option<&str>,
    ) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs
             SET status = ?1, local_path = ?2, original_cache_key = COALESCE(?3, original_cache_key),
                 error_message = NULL, updated_at = ?4
             WHERE id = ?5 AND status = 'downloading'",
            params![
                JobStatus::Downloaded.as_str(),
                local_path,
                original_cache_key,
                now,
                id
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn mark_downloaded_only(&self, id: i64, local_path: &str) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            let changed = conn.execute(
                "UPDATE jobs
                 SET status = ?1, local_path = ?2, error_message = NULL, updated_at = ?3
                 WHERE id = ?4 AND status = 'downloading'",
                params![JobStatus::DownloadedOnly.as_str(), local_path, now, id],
            )?;
            Ok(changed > 0)
        })
    }

    /// Atomic job claiming: chỉ cho phép 1 Process Worker nhận quyền xử lý job từ trạng thái `downloaded`.
    pub fn claim_for_process(&self, id: i64) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs SET status = ?1, error_message = NULL, updated_at = ?2
             WHERE id = ?3 AND status = 'downloaded'",
            params![JobStatus::Processing.as_str(), now, id],
        )?;
        Ok(changed > 0)
    }

    /// Cập nhật có điều kiện sang `ready` (chỉ khi đang `downloading`, `downloaded`, hoặc `processing`).
    pub fn mark_ready_conditional(
        &self,
        id: i64,
        local_path: &str,
        processed_cache_key: Option<&str>,
    ) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs
             SET status = ?1, local_path = ?2, processed_cache_key = COALESCE(?3, processed_cache_key),
                 error_message = NULL, updated_at = ?4
             WHERE id = ?5 AND status IN ('downloading', 'downloaded', 'processing')",
            params![
                JobStatus::Ready.as_str(),
                local_path,
                processed_cache_key,
                now,
                id
            ],
        )?;
        Ok(changed > 0)
    }

    /// Atomic job claiming: chỉ cho phép 1 worker nhận quyền upload job từ trạng thái `ready` hoặc `verifying`.
    pub fn claim_for_upload(&self, id: i64) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs SET status = ?1, error_message = NULL, updated_at = ?2
             WHERE id = ?3 AND status IN ('ready', 'verifying')",
            params![JobStatus::Uploading.as_str(), now, id],
        )?;
        Ok(changed > 0)
    }

    pub fn mark_ready(&self, id: i64, local_path: &str) -> Result<()> {
        self.update_status(id, JobStatus::Ready, Some(local_path), None, None)
    }

    /// Lưu thông tin phiên upload Facebook (`video_id` + `session/upload_url`) để đối chiếu khi mất phản hồi hoặc khởi động lại.
    pub fn save_upload_session(&self, id: i64, video_id: &str, session_info: &str) -> Result<()> {
        self.save_upload_session_typed(id, video_id, session_info, None)
    }

    pub fn save_upload_session_typed(
        &self,
        id: i64,
        video_id: &str,
        session_info: &str,
        upload_type: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            let current_fb_id: Option<String> = conn
                .query_row(
                    "SELECT fb_video_id FROM jobs WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();

            let next_fb_id = match current_fb_id.as_deref() {
                Some(existing) if existing.starts_with("video:") && !existing.contains(",reel") => {
                    format!("{existing},reel_pending:{video_id}")
                }
                Some(existing) if existing.contains(",reel_pending:") => {
                    let prefix = existing.split(",reel_pending:").next().unwrap_or(existing);
                    format!("{prefix},reel_pending:{video_id}")
                }
                Some(existing) if !existing.is_empty() => existing.to_string(),
                _ => video_id.to_string(),
            };

            conn.execute(
                "UPDATE jobs
                 SET fb_video_id = ?1,
                     fb_upload_session = ?2,
                     fb_upload_type = COALESCE(?3, fb_upload_type),
                     updated_at = ?4
                 WHERE id = ?5",
                params![next_fb_id, session_info, upload_type, now, id],
            )?;
            Ok(())
        })
    }

    /// Đánh dấu job đã gửi (hoặc chuẩn bị gửi) bước `upload_phase=finish` để không tự tạo phiên mới nếu mất phản hồi.
    pub fn mark_upload_finish_attempted(&self, id: i64, upload_type: Option<&str>) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            conn.execute(
                "UPDATE jobs
                 SET fb_finish_attempted = 1,
                     fb_upload_type = COALESCE(?1, fb_upload_type),
                     updated_at = ?2
                 WHERE id = ?3",
                params![upload_type, now, id],
            )?;
            Ok(())
        })
    }

    /// Xóa thông tin phiên upload cũ khi đã xác minh chắc chắn phiên trước không tồn tại/hết hạn.
    pub fn clear_upload_session(&self, id: i64) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            conn.execute(
                "UPDATE jobs
                 SET fb_video_id = NULL, fb_upload_session = NULL, fb_finish_attempted = 0, updated_at = ?1
                 WHERE id = ?2",
                params![now, id],
            )?;
            Ok(())
        })
    }

    /// Lưu tạm ID video đã upload xong (ví dụ `video:123` trong chế độ `both`) để không upload trùng nếu bị ngắt giữa chừng.
    pub fn save_partial_fb_id(&self, id: i64, partial_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            conn.execute(
                "UPDATE jobs SET fb_video_id = ?1, fb_upload_session = NULL, fb_finish_attempted = 0, updated_at = ?2 WHERE id = ?3",
                params![partial_id, now, id],
            )?;
            Ok(())
        })
    }

    pub fn mark_published(&self, id: i64, fb_video_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            let changed = conn.execute(
                "UPDATE jobs
                 SET status = ?1, fb_video_id = ?2, fb_upload_session = NULL, fb_finish_attempted = 0,
                     error_message = NULL, updated_at = ?3
                 WHERE id = ?4 AND status != 'cancelled'",
                params![JobStatus::Published.as_str(), fb_video_id, now, id],
            )?;
            if changed > 0 {
                if let Ok((page_id, url)) = conn.query_row(
                    "SELECT page_id, source_url FROM jobs WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                ) {
                    let key = normalize_video_key(&url);
                    conn.execute(
                        "INSERT OR IGNORE INTO posted_history (page_id, video_key, created_at) VALUES (?1, ?2, ?3)",
                        params![page_id, key, now],
                    )?;
                }
            }
            Ok(())
        })
    }

    pub fn mark_scheduled_fb(&self, id: i64, fb_video_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            let changed = conn.execute(
                "UPDATE jobs
                 SET status = ?1, fb_video_id = ?2, fb_upload_session = NULL, fb_finish_attempted = 0,
                     error_message = NULL, updated_at = ?3
                 WHERE id = ?4 AND status != 'cancelled'",
                params![JobStatus::ScheduledOnFb.as_str(), fb_video_id, now, id],
            )?;
            if changed > 0 {
                if let Ok((page_id, url)) = conn.query_row(
                    "SELECT page_id, source_url FROM jobs WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                ) {
                    let key = normalize_video_key(&url);
                    conn.execute(
                        "INSERT OR IGNORE INTO posted_history (page_id, video_key, created_at) VALUES (?1, ?2, ?3)",
                        params![page_id, key, now],
                    )?;
                }
            }
            Ok(())
        })
    }

    pub fn mark_failed(&self, id: i64, err: &str) -> Result<()> {
        self.update_status(id, JobStatus::Failed, None, None, Some(err))
    }

    pub fn cancel_job(&self, id: i64) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let row: Option<(Option<String>, String)> = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT local_path, source_url FROM jobs WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        };
        let changed = {
            let conn = self.conn.lock().unwrap();
            let c = conn.execute(
                "UPDATE jobs SET status = ?1, local_path = NULL, updated_at = ?2
                 WHERE id = ?3 AND status IN ('pending', 'downloading', 'downloaded', 'processing', 'ready', 'uploading', 'verifying', 'failed')",
                params![JobStatus::Cancelled.as_str(), now, id],
            )?;
            if c > 0 {
                let _ = conn.execute("DELETE FROM job_cache_refs WHERE job_id = ?1", params![id]);
            }
            c
        };
        if changed > 0 {
            if let Some((local_path, source_url)) = row {
                cleanup_job_files(
                    Some(id),
                    local_path.as_deref(),
                    Some(&source_url),
                    Path::new("downloads"),
                );
            }
        }
        Ok(changed > 0)
    }

    /// Đặt lại job đang bị treo (downloading -> pending, processing -> downloaded, uploading -> ready) để chạy lại.
    pub fn reset_job(&self, id: i64) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let c1 = conn.execute(
            "UPDATE jobs SET status = 'pending', error_message = NULL, updated_at = ?1
             WHERE id = ?2 AND status = 'downloading'",
            params![now, id],
        )?;
        let c2 = conn.execute(
            "UPDATE jobs SET status = 'downloaded', error_message = NULL, updated_at = ?1
             WHERE id = ?2 AND status = 'processing'",
            params![now, id],
        )?;
        let c3 = conn.execute(
            "UPDATE jobs SET status = 'ready', error_message = NULL, updated_at = ?1
             WHERE id = ?2 AND status = 'uploading'",
            params![now, id],
        )?;
        Ok(c1 + c2 + c3 > 0)
    }

    pub fn delete_job(&self, id: i64) -> Result<bool> {
        let row: Option<(Option<String>, String)> = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT local_path, source_url FROM jobs WHERE id = ?1 AND status NOT IN ('downloading', 'processing', 'uploading')",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        };
        let changed = {
            let conn = self.conn.lock().unwrap();
            let c = conn.execute(
                "DELETE FROM jobs WHERE id = ?1 AND status NOT IN ('downloading', 'processing', 'uploading')",
                params![id],
            )?;
            if c > 0 {
                let _ = conn.execute("DELETE FROM job_cache_refs WHERE job_id = ?1", params![id]);
            }
            c
        };
        if changed > 0 {
            if let Some((local_path, source_url)) = row {
                cleanup_job_files(
                    Some(id),
                    local_path.as_deref(),
                    Some(&source_url),
                    Path::new("downloads"),
                );
            }
        }
        Ok(changed > 0)
    }

    pub fn clear_history(&self) -> Result<usize> {
        let rows_to_clean: Vec<(i64, Option<String>, String)> = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare(
                "SELECT id, local_path, source_url FROM jobs WHERE status IN ('published', 'scheduled_fb', 'failed', 'cancelled')",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.filter_map(Result::ok).collect()
        };
        let changed = {
            let conn = self.conn.lock().unwrap();
            let _ = conn.execute(
                "DELETE FROM job_cache_refs WHERE job_id IN (SELECT id FROM jobs WHERE status IN ('published', 'scheduled_fb', 'failed', 'cancelled'))",
                [],
            );
            conn.execute(
                "DELETE FROM jobs WHERE status IN ('published', 'scheduled_fb', 'failed', 'cancelled')",
                [],
            )?
        };
        for (id, local_path, source_url) in rows_to_clean {
            cleanup_job_files(
                Some(id),
                local_path.as_deref(),
                Some(&source_url),
                Path::new("downloads"),
            );
        }
        Ok(changed)
    }

    /// Kiểm tra xem URL video này đã tồn tại (trong hàng đợi hoặc đã từng đăng) trên `page_id` chưa.
    pub fn find_duplicate_for_page(
        &self,
        page_id: &str,
        source_url: &str,
    ) -> Result<Option<(i64, String)>> {
        let target_key = normalize_video_key(source_url);
        let conn = self.conn.lock().unwrap();

        let in_history: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM posted_history WHERE page_id = ?1 AND video_key = ?2)",
                params![page_id, target_key],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            != 0;
        if in_history {
            return Ok(Some((0, "đã từng đăng trước đó".to_string())));
        }

        let mut stmt = conn.prepare(
            "SELECT id, source_url, status FROM jobs
             WHERE page_id = ?1 AND status IN ('pending', 'downloading', 'downloaded', 'processing', 'ready', 'uploading', 'scheduled_fb', 'published')",
        )?;
        let rows = stmt.query_map(params![page_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for r in rows {
            let (id, existing_url, status) = r?;
            if normalize_video_key(&existing_url) == target_key {
                return Ok(Some((id, status)));
            }
        }
        Ok(None)
    }

    pub fn retry_all_failed(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, local_path, processed_cache_key, fb_video_id FROM jobs WHERE status = 'failed'",
        )?;
        let rows: Vec<(i64, Option<String>, Option<String>, Option<String>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .filter_map(Result::ok)
            .collect();
        drop(stmt);

        let mut changed = 0usize;
        for (id, local_path, proc_key, fb_vid) in rows {
            let file_ok = local_path.as_deref().is_some_and(|p| Path::new(p).is_file());
            let next_status = if fb_vid.is_some() {
                "verifying"
            } else if file_ok && proc_key.is_some() {
                "ready"
            } else if file_ok {
                "downloaded"
            } else {
                "pending"
            };
            let c = conn.execute(
                "UPDATE jobs SET status = ?1, error_message = NULL, retry_count = 0, retry_at = NULL, updated_at = ?2
                 WHERE id = ?3 AND status = 'failed'",
                params![next_status, now, id],
            )?;
            changed += c;
        }
        Ok(changed)
    }

    pub fn schedule_retry(
        &self,
        id: i64,
        retry_count: i64,
        retry_at: DateTime<Utc>,
        err: &str,
        keep_status: JobStatus,
    ) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs
             SET status = ?1, retry_count = ?2, retry_at = ?3, error_message = ?4, updated_at = ?5
             WHERE id = ?6 AND status != 'cancelled'",
            params![
                keep_status.as_str(),
                retry_count,
                retry_at.to_rfc3339(),
                err,
                now,
                id
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn mark_verifying(&self, id: i64, retry_at: DateTime<Utc>, err: &str) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs
             SET status = 'verifying', retry_at = ?1, error_message = ?2, updated_at = ?3
             WHERE id = ?4 AND status != 'cancelled'",
            params![retry_at.to_rfc3339(), err, now, id],
        )?;
        Ok(changed > 0)
    }

    /// Khôi phục các job bị gián đoạn khi server khởi động lại:
    /// - `downloading` -> `pending`
    /// - `processing` -> `downloaded` (nếu file gốc còn hợp lệ) hoặc `pending`
    /// - `downloaded` / `ready` -> giữ nguyên nếu file tồn tại, ngược lại về `pending`
    /// - `uploading` -> trả về danh sách để kiểm tra phiên/trạng thái trên Facebook trước khi retry
    pub fn reset_stuck_jobs(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let c1 = conn.execute(
            "UPDATE jobs SET status = 'pending', updated_at = ?1 WHERE status = 'downloading'",
            params![now],
        )?;
        let c2 = conn.execute(
            "UPDATE jobs SET status = 'downloaded', updated_at = ?1 WHERE status = 'processing'",
            params![now],
        )?;
        let c3 = conn.execute(
            "UPDATE jobs SET status = 'ready', updated_at = ?1 WHERE status = 'uploading' AND fb_video_id IS NULL AND COALESCE(fb_finish_attempted, 0) = 0",
            params![now],
        )?;
        Ok(c1 + c2 + c3)
    }

    /// Lấy các job đang ở trạng thái `uploading` (đã có `fb_video_id`) để đối chiếu với Facebook khi khởi động lại.
    pub fn find_interrupted_uploading_jobs(&self) -> Result<Vec<VideoJob>> {
        let conn = self.conn.lock().unwrap();
        let sql = format!("SELECT {JOB_COLS} FROM jobs WHERE status = 'uploading'");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_job)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn claim_cache_build(&self, key: &str, kind: &str, file_path: &str) -> Result<CacheClaimOutcome> {
        self.claim_cache_build_inner(None, key, kind, file_path)
    }

    /// Atomic claim cache kèm gắn tham chiếu `job_cache_refs` ngay trong cùng lock SQLite nếu cache đã `ready`.
    pub fn claim_cache_for_job(
        &self,
        job_id: i64,
        key: &str,
        kind: &str,
        file_path: &str,
    ) -> Result<CacheClaimOutcome> {
        self.claim_cache_build_inner(Some(job_id), key, kind, file_path)
    }

    fn claim_cache_build_inner(
        &self,
        job_id: Option<i64>,
        key: &str,
        kind: &str,
        file_path: &str,
    ) -> Result<CacheClaimOutcome> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            let existing: Option<(String, String)> = conn
                .query_row(
                    "SELECT status, file_path FROM media_cache WHERE cache_key = ?1",
                    params![key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;

            match existing {
                Some((st, path)) if st == "ready" => {
                    if Path::new(&path).is_file() {
                        if let Some(jid) = job_id {
                            conn.execute(
                                "INSERT OR IGNORE INTO job_cache_refs (job_id, cache_key, created_at) VALUES (?1, ?2, ?3)",
                                params![jid, key, now],
                            )?;
                        }
                        conn.execute(
                            "UPDATE media_cache SET last_accessed_at = ?1 WHERE cache_key = ?2",
                            params![now, key],
                        )?;
                        Ok(CacheClaimOutcome::Ready(path))
                    } else {
                        let changed = conn.execute(
                            "UPDATE media_cache SET status = 'building', file_path = ?1, error_message = NULL, last_accessed_at = ?2
                             WHERE cache_key = ?3 AND status = 'ready'",
                            params![file_path, now, key],
                        )?;
                        if changed > 0 {
                            if let Some(jid) = job_id {
                                conn.execute(
                                    "INSERT OR IGNORE INTO job_cache_refs (job_id, cache_key, created_at) VALUES (?1, ?2, ?3)",
                                    params![jid, key, now],
                                )?;
                            }
                            Ok(CacheClaimOutcome::Claimed)
                        } else {
                            Ok(CacheClaimOutcome::Building)
                        }
                    }
                }
                Some((st, _)) if st == "building" || st == "evicting" => Ok(CacheClaimOutcome::Building),
                Some(_) => {
                    let changed = conn.execute(
                        "UPDATE media_cache SET status = 'building', file_path = ?1, error_message = NULL, last_accessed_at = ?2
                         WHERE cache_key = ?3 AND status NOT IN ('building', 'evicting')",
                        params![file_path, now, key],
                    )?;
                    if changed > 0 {
                        if let Some(jid) = job_id {
                            conn.execute(
                                "INSERT OR IGNORE INTO job_cache_refs (job_id, cache_key, created_at) VALUES (?1, ?2, ?3)",
                                params![jid, key, now],
                            )?;
                        }
                        Ok(CacheClaimOutcome::Claimed)
                    } else {
                        Ok(CacheClaimOutcome::Building)
                    }
                }
                None => {
                    let inserted = conn.execute(
                        "INSERT OR IGNORE INTO media_cache (cache_key, kind, file_path, file_size, status, created_at, last_accessed_at)
                         VALUES (?1, ?2, ?3, 0, 'building', ?4, ?4)",
                        params![key, kind, file_path, now],
                    )?;
                    if inserted > 0 {
                        if let Some(jid) = job_id {
                            conn.execute(
                                "INSERT OR IGNORE INTO job_cache_refs (job_id, cache_key, created_at) VALUES (?1, ?2, ?3)",
                                params![jid, key, now],
                            )?;
                        }
                        Ok(CacheClaimOutcome::Claimed)
                    } else {
                        Ok(CacheClaimOutcome::Building)
                    }
                }
            }
        })
    }

    pub fn complete_cache_build(&self, key: &str, file_path: &str, file_size: u64) -> Result<()> {
        self.complete_cache_build_with_meta(key, file_path, file_size, None, None, None)
    }

    pub fn complete_cache_build_with_meta(
        &self,
        key: &str,
        file_path: &str,
        file_size: u64,
        content_hash: Option<&str>,
        file_mtime_ns: Option<i64>,
        verified_at: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            conn.execute(
                "UPDATE media_cache
                 SET status = 'ready',
                     file_path = ?1,
                     file_size = ?2,
                     content_hash = COALESCE(?3, content_hash),
                     file_mtime_ns = COALESCE(?4, file_mtime_ns),
                     verified_at = COALESCE(?5, verified_at),
                     error_message = NULL,
                     last_accessed_at = ?6
                 WHERE cache_key = ?7",
                params![file_path, file_size as i64, content_hash, file_mtime_ns, verified_at, now, key],
            )?;
            Ok(())
        })
    }

    pub fn get_cache_entry(&self, key: &str) -> Result<Option<MediaCacheRecord>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT cache_key, kind, file_path, file_size, status, last_accessed_at, content_hash, file_mtime_ns, verified_at
             FROM media_cache WHERE cache_key = ?1",
            params![key],
            |r| {
                Ok(MediaCacheRecord {
                    cache_key: r.get(0)?,
                    kind: r.get(1)?,
                    file_path: r.get(2)?,
                    file_size: r.get::<_, i64>(3)?.max(0) as u64,
                    status: r.get(4)?,
                    last_accessed_at: r.get(5)?,
                    content_hash: r.get(6)?,
                    file_mtime_ns: r.get(7)?,
                    verified_at: r.get(8)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn update_cache_verification(
        &self,
        key: &str,
        file_size: u64,
        file_mtime_ns: Option<i64>,
        content_hash: Option<&str>,
        verified_at: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            conn.execute(
                "UPDATE media_cache
                 SET file_size = ?1,
                     file_mtime_ns = COALESCE(?2, file_mtime_ns),
                     content_hash = COALESCE(?3, content_hash),
                     verified_at = ?4,
                     last_accessed_at = ?5
                 WHERE cache_key = ?6",
                params![file_size as i64, file_mtime_ns, content_hash, verified_at, now, key],
            )?;
            Ok(())
        })
    }

    pub fn fail_cache_build(&self, key: &str, err: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            conn.execute(
                "UPDATE media_cache SET status = 'failed', error_message = ?1, last_accessed_at = ?2
                 WHERE cache_key = ?3",
                params![err, now, key],
            )?;
            Ok(())
        })
    }

    pub fn attach_job_cache_ref(&self, job_id: i64, cache_key: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn_retry(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO job_cache_refs (job_id, cache_key, created_at) VALUES (?1, ?2, ?3)",
                params![job_id, cache_key, now],
            )?;
            conn.execute(
                "UPDATE media_cache SET last_accessed_at = ?1 WHERE cache_key = ?2",
                params![now, cache_key],
            )?;
            Ok(())
        })
    }

    pub fn release_job_cache_refs(&self, job_id: i64) -> Result<()> {
        self.with_conn_retry(|conn| {
            conn.execute("DELETE FROM job_cache_refs WHERE job_id = ?1", params![job_id])?;
            Ok(())
        })
    }

    pub fn is_cache_referenced(&self, cache_key: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM job_cache_refs WHERE cache_key = ?1",
            params![cache_key],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn list_evictable_cache(&self) -> Result<Vec<MediaCacheRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT m.cache_key, m.kind, m.file_path, m.file_size, m.status, m.last_accessed_at,
                    m.content_hash, m.file_mtime_ns, m.verified_at
             FROM media_cache m
             WHERE m.status = 'ready'
               AND NOT EXISTS (SELECT 1 FROM job_cache_refs r WHERE r.cache_key = m.cache_key)
             ORDER BY m.last_accessed_at ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(MediaCacheRecord {
                cache_key: r.get(0)?,
                kind: r.get(1)?,
                file_path: r.get(2)?,
                file_size: r.get::<_, i64>(3)?.max(0) as u64,
                status: r.get(4)?,
                last_accessed_at: r.get(5)?,
                content_hash: r.get(6)?,
                file_mtime_ns: r.get(7)?,
                verified_at: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn total_cache_bytes(&self) -> Result<u64> {
        let conn = self.conn.lock().unwrap();
        let sum: i64 = conn.query_row(
            "SELECT COALESCE(SUM(file_size), 0) FROM media_cache WHERE status = 'ready'",
            [],
            |r| r.get(0),
        )?;
        Ok(sum.max(0) as u64)
    }

    pub fn try_mark_cache_evicting(&self, cache_key: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE media_cache
             SET status = 'evicting'
             WHERE cache_key = ?1
               AND status = 'ready'
               AND NOT EXISTS (SELECT 1 FROM job_cache_refs r WHERE r.cache_key = media_cache.cache_key)",
            params![cache_key],
        )?;
        Ok(changed > 0)
    }

    pub fn revert_cache_evicting(&self, cache_key: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE media_cache SET status = 'ready' WHERE cache_key = ?1 AND status = 'evicting'",
            params![cache_key],
        )?;
        Ok(())
    }

    pub fn list_all_cache_paths(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT file_path FROM media_cache")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn is_job_active(&self, job_id: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE id = ?1 AND status IN ('pending', 'downloading', 'downloaded', 'processing', 'ready', 'uploading')",
            params![job_id],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn delete_cache_entry(&self, cache_key: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM media_cache WHERE cache_key = ?1", params![cache_key])?;
        Ok(())
    }

    pub fn reconcile_cache_on_startup(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let c1 = conn.execute(
            "UPDATE media_cache SET status = 'failed', error_message = 'Gián đoạn khi khởi động lại'
             WHERE status IN ('building', 'evicting')",
            [],
        )?;
        let _ = conn.execute(
            "DELETE FROM job_cache_refs
             WHERE job_id NOT IN (
                 SELECT id FROM jobs WHERE status IN ('pending', 'downloading', 'downloaded', 'processing', 'ready', 'uploading')
             )",
            [],
        );
        let mut stmt = conn.prepare("SELECT cache_key, file_path FROM media_cache WHERE status = 'ready'")?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect();
        let mut missing = 0usize;
        for (k, p) in rows {
            if !Path::new(&p).is_file() {
                let _ = conn.execute("DELETE FROM media_cache WHERE cache_key = ?1", params![k]);
                missing += 1;
            }
        }
        Ok(c1 + missing)
    }

    pub fn get_runtime_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let val = conn
            .query_row(
                "SELECT value FROM runtime_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn set_runtime_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO runtime_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn retry_job(&self, id: i64, new_scheduled_at: Option<DateTime<Utc>>) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let info: Option<(Option<String>, Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT local_path, processed_cache_key, fb_video_id FROM jobs WHERE id = ?1 AND status = 'failed'",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((local_path, proc_key, fb_vid)) = info else {
            return Ok(false);
        };
        let file_ok = local_path.as_deref().is_some_and(|p| Path::new(p).is_file());
        let next_status = if fb_vid.is_some() {
            "verifying"
        } else if file_ok && proc_key.is_some() {
            "ready"
        } else if file_ok {
            "downloaded"
        } else {
            "pending"
        };
        let changed = if let Some(sched) = new_scheduled_at {
            conn.execute(
                "UPDATE jobs SET status = ?1, error_message = NULL, retry_count = 0, retry_at = NULL, scheduled_at = ?2, updated_at = ?3
                 WHERE id = ?4 AND status = 'failed'",
                params![next_status, sched.to_rfc3339(), now, id],
            )?
        } else {
            conn.execute(
                "UPDATE jobs SET status = ?1, error_message = NULL, retry_count = 0, retry_at = NULL, updated_at = ?2
                 WHERE id = ?3 AND status = 'failed'",
                params![next_status, now, id],
            )?
        };
        Ok(changed > 0)
    }

    fn update_status(
        &self,
        id: i64,
        status: JobStatus,
        local_path: Option<&str>,
        fb_video_id: Option<&str>,
        error_message: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs
             SET status = ?1,
                 local_path = COALESCE(?2, local_path),
                 fb_video_id = COALESCE(?3, fb_video_id),
                 error_message = ?4,
                 updated_at = ?5
             WHERE id = ?6 AND status != 'cancelled'",
            params![
                status.as_str(),
                local_path,
                fb_video_id,
                error_message,
                now,
                id
            ],
        )?;
        if changed > 0 && matches!(status, JobStatus::Failed | JobStatus::Cancelled) {
            let _ = conn.execute("DELETE FROM job_cache_refs WHERE job_id = ?1", params![id]);
        }
        Ok(())
    }
}

fn row_to_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<VideoJob> {
    let status_str: String = row.get(9)?;
    let scheduled_str: String = row.get(10)?;
    let created_str: String = row.get(13)?;
    let updated_str: String = row.get(14)?;

    let status = JobStatus::from_str(&status_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, e.into())
    })?;

    let scheduled_at = DateTime::parse_from_rfc3339(&scheduled_str)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
        })?;

    let created_at = DateTime::parse_from_rfc3339(&created_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    let updated_at = DateTime::parse_from_rfc3339(&updated_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    let retry_at = row
        .get::<_, Option<String>>(19)?
        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map(|dt| dt.with_timezone(&Utc));

    Ok(VideoJob {
        id: row.get(0)?,
        page_id: row.get(1)?,
        source_url: row.get(2)?,
        platform: row.get(3)?,
        post_type: row.get(4)?,
        title: row.get(5)?,
        caption: row.get(6)?,
        duration_secs: row.get(7)?,
        local_path: row.get(8)?,
        status,
        scheduled_at,
        fb_video_id: row.get(11)?,
        error_message: row.get(12)?,
        created_at,
        updated_at,
        original_cache_key: row.get(15)?,
        processed_cache_key: row.get(16)?,
        fb_upload_session: row.get(17)?,
        retry_count: row.get::<_, Option<i64>>(18)?.unwrap_or(0),
        retry_at,
        allow_repost: row.get::<_, Option<i64>>(20)?.unwrap_or(0) != 0,
        fb_finish_attempted: row.get::<_, Option<i64>>(21)?.unwrap_or(0) != 0,
        fb_upload_type: row.get(22)?,
        insert_logo: row.get::<_, Option<i64>>(23)?.unwrap_or(1) != 0,
        download_only: row.get::<_, Option<i64>>(24)?.unwrap_or(0) != 0,
    })
}

/// Xóa thư mục xử lý riêng của job (`downloads/job_<id>`) và file video local nếu có.
pub fn cleanup_job_files(
    job_id: Option<i64>,
    local_path: Option<&str>,
    source_url: Option<&str>,
    download_dir: &Path,
) {
    if let Some(id) = job_id {
        let job_dir = download_dir.join(format!("job_{id}"));
        if job_dir.is_dir() {
            let _ = std::fs::remove_dir_all(&job_dir);
        }
        let temp_job_dir = Path::new("data").join("temp").join(format!("job_{id}"));
        if temp_job_dir.is_dir() {
            let _ = std::fs::remove_dir_all(&temp_job_dir);
        }
    }
    if let Some(p) = local_path {
        let in_shared_cache = p.contains("/cache/") || p.contains("\\cache\\");
        if !in_shared_cache {
            let path = Path::new(p);
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(format!("{p}.part"));
            let _ = std::fs::remove_file(format!("{p}.ytdl"));
            if let Some(parent) = path.parent() {
                if parent
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("job_"))
                {
                    let _ = std::fs::remove_dir_all(parent);
                }
            }
        }
    }
    if job_id.is_some() {
        return;
    }
    let Some(url) = source_url else {
        return;
    };
    let key = normalize_video_key(url);
    let Some((_, id)) = key.split_once(':') else {
        return;
    };
    if id.len() < 4 || !download_dir.is_dir() {
        return;
    }
    let short_id = if id.len() >= 11 { &id[..11] } else { id };
    if let Ok(entries) = std::fs::read_dir(download_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.contains(id) || name.contains(short_id) {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
}

/// Chuẩn hóa URL video để phát hiện trùng lặp (bỏ qua các tham số tracking như ?is_from_webapp=1, &list=...).
pub fn normalize_video_key(url: &str) -> String {
    let trimmed = url.trim();
    if let Some(pos) = trimmed.find("youtube.com/watch") {
        let rest = &trimmed[pos..];
        if let Some(v_pos) = rest.find("v=") {
            let after_v = &rest[v_pos + 2..];
            let id: String = after_v.chars().take_while(|c| *c != '&' && *c != '#').collect();
            if !id.is_empty() {
                return format!("yt:{id}");
            }
        }
    }
    if let Some(pos) = trimmed.find("youtu.be/") {
        let after = &trimmed[pos + 9..];
        let id: String = after.chars().take_while(|c| *c != '?' && *c != '/' && *c != '#').collect();
        if !id.is_empty() {
            return format!("yt:{id}");
        }
    }
    if let Some(pos) = trimmed.find("/shorts/") {
        let after = &trimmed[pos + 8..];
        let id: String = after.chars().take_while(|c| *c != '?' && *c != '/' && *c != '#').collect();
        if !id.is_empty() {
            return format!("yt:{id}");
        }
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("douyin.com") || lower.contains("iesdouyin.com") {
        for marker in ["/video/", "/note/"] {
            if let Some(pos) = lower.find(marker) {
                let after = &trimmed[pos + marker.len()..];
                let id: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
                if !id.is_empty() {
                    return format!("dy:{id}");
                }
            }
        }
        if let Some(pos) = lower.find("modal_id=") {
            let after = &trimmed[pos + "modal_id=".len()..];
            let id: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !id.is_empty() {
                return format!("dy:{id}");
            }
        }
    }
    if let Some(pos) = trimmed.find("/video/") {
        let after = &trimmed[pos + 7..];
        let id: String = after.chars().take_while(|c| *c != '?' && *c != '/' && *c != '#').collect();
        if !id.is_empty() {
            return format!("tt:{id}");
        }
    }
    if trimmed.contains("facebook.com") {
        if let Some(pos) = trimmed.find("/reel/") {
            let after = &trimmed[pos + 6..];
            let id: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !id.is_empty() {
                return format!("fb:{id}");
            }
        }
        if let Some(pos) = trimmed.find("v=") {
            let after = &trimmed[pos + 2..];
            let id: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !id.is_empty() {
                return format!("fb:{id}");
            }
        }
    }
    if trimmed.contains("instagram.com") {
        for marker in ["/reel/", "/reels/", "/p/"] {
            if let Some(pos) = trimmed.find(marker) {
                let after = &trimmed[pos + marker.len()..];
                let id: String = after.chars().take_while(|c| *c != '?' && *c != '/' && *c != '#').collect();
                if !id.is_empty() {
                    return format!("ig:{id}");
                }
            }
        }
    }
    trimmed.split('?').next().unwrap_or(trimmed).trim_end_matches('/').to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn temp_db(name: &str) -> Database {
        let mut p = std::env::temp_dir();
        p.push(format!("fb_reup_test_{name}_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        Database::open(&p).unwrap()
    }

    #[test]
    fn normalizes_douyin_video_keys() {
        assert_eq!(
            normalize_video_key("https://www.douyin.com/video/7400123456789012345?from=web"),
            "dy:7400123456789012345"
        );
        assert_eq!(
            normalize_video_key("https://www.douyin.com/user/MS4w?modal_id=7400123456789012345"),
            "dy:7400123456789012345"
        );
        assert_eq!(
            normalize_video_key("https://www.iesdouyin.com/share/video/7400123456789012345/"),
            "dy:7400123456789012345"
        );
        assert_eq!(
            normalize_video_key("https://www.tiktok.com/@user/video/7400123456789012345"),
            "tt:7400123456789012345"
        );
    }

    #[test]
    fn atomic_job_claiming_prevents_concurrent_workers() {
        let db = temp_db("claim");
        let id = db
            .insert_job(&NewJob {
                page_id: "page1".to_string(),
                source_url: "https://example.com/v1".to_string(),
                platform: "tiktok".to_string(),
                post_type: "reel".to_string(),
                title: "Test".to_string(),
                caption: "Cap".to_string(),
                duration_secs: Some(15.0),
                scheduled_at: Utc::now(),
                allow_repost: false, insert_logo: true, download_only: false,
            })
            .unwrap();

        assert!(db.claim_for_download(id).unwrap());
        assert!(!db.claim_for_download(id).unwrap());
        assert!(!db.claim_for_upload(id).unwrap());

        db.mark_ready(id, "downloads/job_1/v.mp4").unwrap();
        assert!(db.claim_for_upload(id).unwrap());
        assert!(!db.claim_for_upload(id).unwrap());
    }

    #[test]
    fn list_jobs_paginated_returns_slice_and_stats() {
        let db = temp_db("paginated");
        for i in 1..=5 {
            let id = db
                .insert_job(&NewJob {
                    page_id: "page1".to_string(),
                    source_url: format!("https://example.com/v{i}"),
                    platform: "tiktok".to_string(),
                    post_type: "video".to_string(),
                    title: format!("Video {i}"),
                    caption: "Cap".to_string(),
                    duration_secs: Some(20.0),
                    scheduled_at: Utc::now(),
                    allow_repost: false, insert_logo: true, download_only: false,
                })
                .unwrap();
            if i == 1 {
                db.mark_published(id, "fb_1").unwrap();
            } else if i == 2 {
                db.mark_failed(id, "err").unwrap();
            }
        }

        let page1 = db.list_jobs_paginated(Some("page1"), None, 2, 0).unwrap();
        assert_eq!(page1.total, 5);
        assert_eq!(page1.jobs.len(), 2);
        assert_eq!(page1.stats.total, 5);
        assert_eq!(page1.stats.published, 1);
        assert_eq!(page1.stats.pending, 3);
        assert_eq!(page1.stats.failed, 1);

        let failed_only = db
            .list_jobs_paginated(Some("page1"), Some("failed"), 10, 0)
            .unwrap();
        assert_eq!(failed_only.total, 1);
        assert_eq!(failed_only.jobs.len(), 1);
    }

    #[test]
    fn cancelled_job_cannot_be_overwritten_by_terminal_updates() {
        let db = temp_db("cancel_guard");
        let id = db
            .insert_job(&NewJob {
                page_id: "page1".to_string(),
                source_url: "https://example.com/cancel_test".to_string(),
                platform: "tiktok".to_string(),
                post_type: "video".to_string(),
                title: "Cancel Test".to_string(),
                caption: "Cap".to_string(),
                duration_secs: None,
                scheduled_at: Utc::now(),
                allow_repost: false, insert_logo: true, download_only: false,
            })
            .unwrap();

        assert!(db.cancel_job(id).unwrap());
        db.mark_published(id, "fb_should_not_apply").unwrap();
        db.mark_scheduled_fb(id, "fb_should_not_apply").unwrap();
        db.mark_failed(id, "should_not_overwrite").unwrap();

        let job = db.get_job(id).unwrap().unwrap();
        assert_eq!(job.status, JobStatus::Cancelled);
        assert!(job.fb_video_id.is_none());
        assert!(db.find_duplicate_for_page("page1", "https://example.com/cancel_test").unwrap().is_none());
    }

    #[test]
    fn cache_evicting_prevents_race_with_job_ref() {
        let db = temp_db("cache_evict_race");
        let tmp_file = std::env::temp_dir().join(format!("reup_cache_test_{}.mp4", std::process::id()));
        std::fs::write(&tmp_file, b"fake-video-data").unwrap();
        let tmp_str = tmp_file.to_string_lossy().to_string();

        assert!(matches!(
            db.claim_cache_build("k1", "original", &tmp_str).unwrap(),
            CacheClaimOutcome::Claimed
        ));
        db.complete_cache_build("k1", &tmp_str, 15).unwrap();

        let id = db
            .insert_job(&NewJob {
                page_id: "page1".to_string(),
                source_url: "https://example.com/c1".to_string(),
                platform: "tiktok".to_string(),
                post_type: "video".to_string(),
                title: "Cache Test".to_string(),
                caption: "Cap".to_string(),
                duration_secs: None,
                scheduled_at: Utc::now(),
                allow_repost: false, insert_logo: true, download_only: false,
            })
            .unwrap();

        // Job claims ready cache -> ref attached atomically -> cannot evict
        assert!(matches!(
            db.claim_cache_for_job(id, "k1", "original", &tmp_str).unwrap(),
            CacheClaimOutcome::Ready(_)
        ));
        assert!(!db.try_mark_cache_evicting("k1").unwrap());

        // Release ref -> can mark evicting -> concurrent claim sees Building (waits)
        db.release_job_cache_refs(id).unwrap();
        assert!(db.try_mark_cache_evicting("k1").unwrap());
        assert!(matches!(
            db.claim_cache_for_job(id, "k1", "original", &tmp_str).unwrap(),
            CacheClaimOutcome::Building
        ));

        let _ = std::fs::remove_file(&tmp_file);
    }

    #[test]
    fn explain_query_plan_uses_indexes() {
        let db = temp_db("explain_idx");
        let conn = db.conn.lock().unwrap();
        let mut stmt = conn
            .prepare("EXPLAIN QUERY PLAN SELECT id FROM jobs WHERE page_id = 'p1' AND status = 'pending' ORDER BY scheduled_at ASC")
            .unwrap();
        let details: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        let joined = details.join(" | ");
        assert!(
            joined.contains("idx_jobs_page_status_sched") || joined.contains("idx_jobs_status_sched"),
            "Expected index usage, got: {joined}"
        );
    }

    #[test]
    fn upload_session_preserves_partial_both_and_finish_attempted() {
        let db = temp_db("upload_session_both");
        let id = db
            .insert_job(&NewJob {
                page_id: "page1".to_string(),
                source_url: "https://example.com/both_test".to_string(),
                platform: "tiktok".to_string(),
                post_type: "both".to_string(),
                title: "Both Test".to_string(),
                caption: "Cap".to_string(),
                duration_secs: None,
                scheduled_at: Utc::now(),
                allow_repost: false, insert_logo: true, download_only: false,
            })
            .unwrap();

        db.save_partial_fb_id(id, "video:111").unwrap();
        db.save_upload_session_typed(id, "222", "https://rupload.facebook.com/222", Some("reel"))
            .unwrap();
        let job = db.get_job(id).unwrap().unwrap();
        assert_eq!(job.fb_video_id.as_deref(), Some("video:111,reel_pending:222"));

        db.mark_upload_finish_attempted(id, Some("reel")).unwrap();
        let job2 = db.get_job(id).unwrap().unwrap();
        assert!(job2.fb_finish_attempted);

        // Claim for upload then reset_stuck_jobs must NOT reset a job that has fb_finish_attempted
        db.mark_ready(id, "downloads/v.mp4").unwrap();
        assert!(db.claim_for_upload(id).unwrap());
        assert_eq!(db.reset_stuck_jobs().unwrap(), 0);
        assert_eq!(db.get_job(id).unwrap().unwrap().status, JobStatus::Uploading);
    }

    #[test]
    fn claim_cache_for_job_attaches_ref_on_claimed_and_cancel_works_for_verifying() {
        let db = temp_db("cache_ref_claimed");
        let id = db
            .insert_job(&NewJob {
                page_id: "page1".to_string(),
                source_url: "https://example.com/cache_claim".to_string(),
                platform: "tiktok".to_string(),
                post_type: "video".to_string(),
                title: "Cache Claim".to_string(),
                caption: "Cap".to_string(),
                duration_secs: None,
                scheduled_at: Utc::now(),
                allow_repost: false, insert_logo: true, download_only: false,
            })
            .unwrap();

        assert!(matches!(
            db.claim_cache_for_job(id, "k_claim", "original", "data/cache/original/k_claim.mp4")
                .unwrap(),
            CacheClaimOutcome::Claimed
        ));
        assert!(db.is_cache_referenced("k_claim").unwrap());

        db.mark_verifying(id, Utc::now(), "verifying").unwrap();
        assert!(db.cancel_job(id).unwrap());
        assert_eq!(db.get_job(id).unwrap().unwrap().status, JobStatus::Cancelled);
        assert!(!db.is_cache_referenced("k_claim").unwrap());
    }
}
