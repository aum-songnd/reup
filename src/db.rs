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
            "published" => Ok(JobStatus::Published),
            "failed" => Ok(JobStatus::Failed),
            "cancelled" => Ok(JobStatus::Cancelled),
            other => anyhow::bail!("Trạng thái job không hợp lệ: {other}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct VideoJob {
    pub id: i64,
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
            CREATE TABLE IF NOT EXISTS jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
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

        // Migration cho DB cũ chưa có cột post_type
        let _ = conn.execute(
            "ALTER TABLE jobs ADD COLUMN post_type TEXT NOT NULL DEFAULT 'video'",
            [],
        );

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn insert_job(&self, job: &NewJob) -> Result<i64> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO jobs (
                source_url, platform, post_type, title, caption, duration_secs,
                local_path, status, scheduled_at, fb_video_id, error_message,
                created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, NULL, NULL, ?9, ?9)",
            params![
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
            "SELECT id, source_url, platform, post_type, title, caption, duration_secs,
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
                "SELECT id, source_url, platform, post_type, title, caption, duration_secs,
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
                "SELECT id, source_url, platform, post_type, title, caption, duration_secs,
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

    pub fn find_taken_slots(&self) -> Result<Vec<DateTime<Utc>>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT scheduled_at FROM jobs
             WHERE status IN ('pending', 'downloading', 'ready', 'uploading')",
        )?;
        let rows = stmt.query_map([], |row| {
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
            "SELECT id, source_url, platform, post_type, title, caption, duration_secs,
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
            "SELECT id, source_url, platform, post_type, title, caption, duration_secs,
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

    pub fn mark_downloading(&self, id: i64) -> Result<()> {
        self.update_status(id, JobStatus::Downloading, None, None, None)
    }

    pub fn mark_ready(&self, id: i64, local_path: &str) -> Result<()> {
        self.update_status(id, JobStatus::Ready, Some(local_path), None, None)
    }

    pub fn mark_uploading(&self, id: i64) -> Result<()> {
        self.update_status(id, JobStatus::Uploading, None, None, None)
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
        Ok(())
    }

    pub fn mark_failed(&self, id: i64, err: &str) -> Result<()> {
        self.update_status(id, JobStatus::Failed, None, None, Some(err))
    }

    pub fn cancel_job(&self, id: i64) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE jobs SET status = ?1, updated_at = ?2
             WHERE id = ?3 AND status IN ('pending', 'ready', 'failed')",
            params![JobStatus::Cancelled.as_str(), now, id],
        )?;
        Ok(changed > 0)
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
    let status_str: String = row.get(8)?;
    let scheduled_str: String = row.get(9)?;
    let created_str: String = row.get(12)?;
    let updated_str: String = row.get(13)?;

    let status = JobStatus::from_str(&status_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, e.into())
    })?;

    let scheduled_at = DateTime::parse_from_rfc3339(&scheduled_str)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
        })?;

    let created_at = DateTime::parse_from_rfc3339(&created_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    let updated_at = DateTime::parse_from_rfc3339(&updated_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    Ok(VideoJob {
        id: row.get(0)?,
        source_url: row.get(1)?,
        platform: row.get(2)?,
        post_type: row.get(3)?,
        title: row.get(4)?,
        caption: row.get(5)?,
        duration_secs: row.get(6)?,
        local_path: row.get(7)?,
        status,
        scheduled_at,
        fb_video_id: row.get(10)?,
        error_message: row.get(11)?,
        created_at,
        updated_at,
    })
}
