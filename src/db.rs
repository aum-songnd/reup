use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Pending,
    Downloading,
    Ready,
    Uploading,
    ScheduledOnFb,
    Published,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobStatus::Pending => "pending",
            JobStatus::Downloading => "downloading",
            JobStatus::Ready => "ready",
            JobStatus::Uploading => "uploading",
            JobStatus::ScheduledOnFb => "scheduled_fb",
            JobStatus::Published => "published",
            JobStatus::Failed => "failed",
            JobStatus::Cancelled => "cancelled",
        }
    }

    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "pending" => Ok(JobStatus::Pending),
            "downloading" => Ok(JobStatus::Downloading),
            "ready" => Ok(JobStatus::Ready),
            "uploading" => Ok(JobStatus::Uploading),
            "scheduled_fb" => Ok(JobStatus::ScheduledOnFb),
            "published" => Ok(JobStatus::Published),
            "failed" => Ok(JobStatus::Failed),
            "cancelled" => Ok(JobStatus::Cancelled),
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
            ",
        )
        .context("Không thể khởi tạo schema SQLite")?;

        // Migration cho DB cũ chưa có cột post_type hoặc page_id
        let _ = conn.execute(
            "ALTER TABLE jobs ADD COLUMN post_type TEXT NOT NULL DEFAULT 'video'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE jobs ADD COLUMN page_id TEXT NOT NULL DEFAULT ''",
            [],
        );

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
            "SELECT id, name, access_token, is_default FROM pages ORDER BY is_default DESC, name ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let def: i64 = row.get(3)?;
            Ok(PageRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                access_token: row.get(2)?,
                is_default: def != 0,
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
            "SELECT id, name, access_token, is_default FROM pages WHERE id = ?1",
        )?;
        let row = stmt
            .query_row(params![id], |row| {
                let def: i64 = row.get(3)?;
                Ok(PageRecord {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    access_token: row.get(2)?,
                    is_default: def != 0,
                })
            })
            .optional()?;
        Ok(row)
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
                created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, NULL, NULL, ?10, ?10)",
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
                now
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn get_job(&self, id: i64) -> Result<Option<VideoJob>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, page_id, source_url, platform, post_type, title, caption, duration_secs,
                    local_path, status, scheduled_at, fb_video_id, error_message,
                    created_at, updated_at
             FROM jobs WHERE id = ?1",
        )?;
        let row = stmt.query_row(params![id], row_to_job).optional()?;
        Ok(row)
    }

    pub fn list_jobs(&self, status_filter: Option<JobStatus>) -> Result<Vec<VideoJob>> {
        let conn = self.conn.lock().unwrap();
        let mut jobs = Vec::new();
        if let Some(status) = status_filter {
            let mut stmt = conn.prepare(
                "SELECT id, page_id, source_url, platform, post_type, title, caption, duration_secs,
                        local_path, status, scheduled_at, fb_video_id, error_message,
                        created_at, updated_at
                 FROM jobs WHERE status = ?1 ORDER BY scheduled_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![status.as_str()], row_to_job)?;
            for r in rows {
                jobs.push(r?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, page_id, source_url, platform, post_type, title, caption, duration_secs,
                        local_path, status, scheduled_at, fb_video_id, error_message,
                        created_at, updated_at
                 FROM jobs ORDER BY scheduled_at ASC, id ASC",
            )?;
            let rows = stmt.query_map([], row_to_job)?;
            for r in rows {
                jobs.push(r?);
            }
        }
        Ok(jobs)
    }

    pub fn find_taken_slots(&self, page_id: &str) -> Result<Vec<DateTime<Utc>>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT scheduled_at FROM jobs
             WHERE page_id = ?1 AND status IN ('pending', 'downloading', 'ready', 'uploading', 'scheduled_fb')",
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

    pub fn find_prefetch_jobs(&self) -> Result<Vec<VideoJob>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, page_id, source_url, platform, post_type, title, caption, duration_secs,
                    local_path, status, scheduled_at, fb_video_id, error_message,
                    created_at, updated_at
             FROM jobs
             WHERE status = 'pending' AND local_path IS NULL
             ORDER BY scheduled_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], row_to_job)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn find_due_jobs(&self, now: DateTime<Utc>) -> Result<Vec<VideoJob>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, page_id, source_url, platform, post_type, title, caption, duration_secs,
                    local_path, status, scheduled_at, fb_video_id, error_message,
                    created_at, updated_at
             FROM jobs
             WHERE status IN ('pending', 'ready') AND scheduled_at <= ?1
             ORDER BY scheduled_at ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![now.to_rfc3339()], row_to_job)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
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
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, page_id, source_url, platform, post_type, title, caption, duration_secs,
                    local_path, status, scheduled_at, fb_video_id, error_message,
                    created_at, updated_at
             FROM jobs
             WHERE status = 'ready' AND scheduled_at >= ?1 AND scheduled_at <= ?2
             ORDER BY scheduled_at ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![min_time.to_rfc3339(), max_time.to_rfc3339()], row_to_job)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn mark_downloading(&self, id: i64) -> Result<()> {
        self.update_status(id, JobStatus::Downloading, None, None, None)
    }

    pub fn mark_ready(&self, id: i64, local_path: &str) -> Result<()> {
        self.update_status(id, JobStatus::Ready, Some(local_path), None, None)
    }

    pub fn mark_uploading(&self, id: i64) -> Result<()> {
        self.update_status(id, JobStatus::Uploading, None, None, None)
    }

    /// Lưu tạm ID video đã upload xong (ví dụ `video:123` trong chế độ `both`) để không upload trùng nếu bị ngắt giữa chừng.
    pub fn save_partial_fb_id(&self, id: i64, partial_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE jobs SET fb_video_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![partial_id, now, id],
        )?;
        Ok(())
    }

    pub fn mark_published(&self, id: i64, fb_video_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE jobs
             SET status = ?1, fb_video_id = ?2, error_message = NULL, updated_at = ?3
             WHERE id = ?4",
            params![JobStatus::Published.as_str(), fb_video_id, now, id],
        )?;
        if let Ok((page_id, url)) = conn.query_row(
            "SELECT page_id, source_url FROM jobs WHERE id = ?1",
            params![id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        ) {
            let key = normalize_video_key(&url);
            let _ = conn.execute(
                "INSERT OR IGNORE INTO posted_history (page_id, video_key, created_at) VALUES (?1, ?2, ?3)",
                params![page_id, key, now],
            );
        }
        Ok(())
    }

    pub fn mark_scheduled_fb(&self, id: i64, fb_video_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE jobs
             SET status = ?1, fb_video_id = ?2, error_message = NULL, updated_at = ?3
             WHERE id = ?4",
            params![JobStatus::ScheduledOnFb.as_str(), fb_video_id, now, id],
        )?;
        if let Ok((page_id, url)) = conn.query_row(
            "SELECT page_id, source_url FROM jobs WHERE id = ?1",
            params![id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        ) {
            let key = normalize_video_key(&url);
            let _ = conn.execute(
                "INSERT OR IGNORE INTO posted_history (page_id, video_key, created_at) VALUES (?1, ?2, ?3)",
                params![page_id, key, now],
            );
        }
        Ok(())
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
            conn.execute(
                "UPDATE jobs SET status = ?1, local_path = NULL, updated_at = ?2
                 WHERE id = ?3 AND status IN ('pending', 'downloading', 'ready', 'uploading', 'failed')",
                params![JobStatus::Cancelled.as_str(), now, id],
            )?
        };
        if changed > 0 {
            if let Some((local_path, source_url)) = row {
                cleanup_job_files(local_path.as_deref(), Some(&source_url), Path::new("downloads"));
            }
        }
        Ok(changed > 0)
    }

    /// Đặt lại job đang bị treo (downloading -> pending, uploading -> ready) để chạy lại.
    pub fn reset_job(&self, id: i64) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let c1 = conn.execute(
            "UPDATE jobs SET status = 'pending', error_message = NULL, updated_at = ?1
             WHERE id = ?2 AND status = 'downloading'",
            params![now, id],
        )?;
        let c2 = conn.execute(
            "UPDATE jobs SET status = 'ready', error_message = NULL, updated_at = ?1
             WHERE id = ?2 AND status = 'uploading'",
            params![now, id],
        )?;
        Ok(c1 + c2 > 0)
    }

    pub fn delete_job(&self, id: i64) -> Result<bool> {
        let row: Option<(Option<String>, String)> = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT local_path, source_url FROM jobs WHERE id = ?1 AND status NOT IN ('downloading', 'uploading')",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        };
        let changed = {
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "DELETE FROM jobs WHERE id = ?1 AND status NOT IN ('downloading', 'uploading')",
                params![id],
            )?
        };
        if changed > 0 {
            if let Some((local_path, source_url)) = row {
                cleanup_job_files(local_path.as_deref(), Some(&source_url), Path::new("downloads"));
            }
        }
        Ok(changed > 0)
    }

    pub fn clear_history(&self) -> Result<usize> {
        let rows_to_clean: Vec<(Option<String>, String)> = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare(
                "SELECT local_path, source_url FROM jobs WHERE status IN ('published', 'scheduled_fb', 'failed', 'cancelled')",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.filter_map(Result::ok).collect()
        };
        let changed = {
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "DELETE FROM jobs WHERE status IN ('published', 'scheduled_fb', 'failed', 'cancelled')",
                [],
            )?
        };
        for (local_path, source_url) in rows_to_clean {
            cleanup_job_files(local_path.as_deref(), Some(&source_url), Path::new("downloads"));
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
             WHERE page_id = ?1 AND status IN ('pending', 'downloading', 'ready', 'uploading', 'scheduled_fb', 'published')",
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
        let changed = conn.execute(
            "UPDATE jobs SET status = CASE WHEN local_path IS NOT NULL THEN 'ready' ELSE 'pending' END,
             error_message = NULL, updated_at = ?1
             WHERE status = 'failed'",
            params![now],
        )?;
        Ok(changed)
    }

    /// Khôi phục các job bị kẹt ở trạng thái downloading/uploading khi server khởi động lại.
    pub fn reset_stuck_jobs(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let c1 = conn.execute(
            "UPDATE jobs SET status = 'pending', updated_at = ?1 WHERE status = 'downloading'",
            params![now],
        )?;
        let c2 = conn.execute(
            "UPDATE jobs SET status = 'ready', updated_at = ?1 WHERE status = 'uploading'",
            params![now],
        )?;
        Ok(c1 + c2)
    }

    pub fn retry_job(&self, id: i64, new_scheduled_at: Option<DateTime<Utc>>) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = if let Some(sched) = new_scheduled_at {
            conn.execute(
                "UPDATE jobs SET status = 'pending', error_message = NULL, scheduled_at = ?1, updated_at = ?2
                 WHERE id = ?3 AND status = 'failed'",
                params![sched.to_rfc3339(), now, id],
            )?
        } else {
            conn.execute(
                "UPDATE jobs SET status = 'pending', error_message = NULL, updated_at = ?1
                 WHERE id = ?2 AND status = 'failed'",
                params![now, id],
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
        conn.execute(
            "UPDATE jobs
             SET status = ?1,
                 local_path = COALESCE(?2, local_path),
                 fb_video_id = COALESCE(?3, fb_video_id),
                 error_message = ?4,
                 updated_at = ?5
             WHERE id = ?6",
            params![
                status.as_str(),
                local_path,
                fb_video_id,
                error_message,
                now,
                id
            ],
        )?;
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
    })
}

/// Xóa file video local và các file tải dở (`.part`, `.ytdl`, `.proc.mp4`) khớp với job hoặc `source_url`.
pub fn cleanup_job_files(
    local_path: Option<&str>,
    source_url: Option<&str>,
    download_dir: &Path,
) {
    if let Some(p) = local_path {
        let _ = std::fs::remove_file(p);
        let _ = std::fs::remove_file(format!("{p}.part"));
        let _ = std::fs::remove_file(format!("{p}.ytdl"));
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
    use super::normalize_video_key;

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
}
