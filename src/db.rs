//! SQLite database layer with WAL mode and FTS5 full-text search.

use std::path::Path;

use anyhow::{Context, Result};
use chrono::{Duration, Utc};
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::{params, OptionalExtension};

use crate::config::Config;
use crate::models::{
    ApiToken, AppSettings, Correspondent, CustomField, Document, DocumentCustomField, DocumentNote,
    DocumentType, EmailAccount, MatchingRule, QueueStats, SavedView, StoragePath, Tag, User,
    Workflow,
};

/// Thread-safe SQLite connection pool wrapper.
#[derive(Clone)]
pub struct Database {
    pool: Pool<SqliteConnectionManager>,
}

impl Database {
    /// Opens or creates the SQLite database at `path` and runs schema initialization.
    pub fn open(path: &Path, config: &Config) -> Result<Self> {
        let manager = SqliteConnectionManager::file(path).with_init(|conn| {
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA foreign_keys = ON;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA busy_timeout = 5000;",
            )
        });
        let pool = Pool::builder()
            .max_size(16)
            .build(manager)
            .context("Failed to create SQLite connection pool")?;

        let db = Self { pool };
        db.init_schema(config)?;
        Ok(db)
    }

    /// Initializes all tables, indexes, triggers, and default settings.
    fn init_schema(&self, config: &Config) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS users (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                username TEXT NOT NULL UNIQUE,
                password_hash TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            );

            CREATE TABLE IF NOT EXISTS sessions (
                token TEXT PRIMARY KEY,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                expires_at TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            );

            CREATE TABLE IF NOT EXISTS documents (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                title TEXT NOT NULL,
                original_filename TEXT NOT NULL,
                stored_filename TEXT NOT NULL,
                mime_type TEXT NOT NULL DEFAULT 'application/octet-stream',
                file_size INTEGER NOT NULL DEFAULT 0,
                file_hash TEXT NOT NULL,
                thumbnail_filename TEXT,
                content TEXT NOT NULL DEFAULT '',
                summary TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'queued',
                status_message TEXT NOT NULL DEFAULT '',
                document_date TEXT,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now')),
                UNIQUE(user_id, file_hash)
            );

            CREATE INDEX IF NOT EXISTS idx_documents_user_status ON documents(user_id, status);
            CREATE INDEX IF NOT EXISTS idx_documents_user_date ON documents(user_id, document_date DESC, created_at DESC);

            CREATE TABLE IF NOT EXISTS tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                color TEXT NOT NULL DEFAULT '#0f62fe'
            );

            CREATE TABLE IF NOT EXISTS document_tags (
                document_id INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
                PRIMARY KEY (document_id, tag_id)
            );

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS correspondents (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE
            );

            CREATE TABLE IF NOT EXISTS document_types (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE
            );

            CREATE TABLE IF NOT EXISTS document_notes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                document_id INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                note TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            );

            CREATE TABLE IF NOT EXISTS saved_views (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                query TEXT NOT NULL DEFAULT '',
                tag_filter TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS storage_paths (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                path_template TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS custom_fields (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                field_type TEXT NOT NULL DEFAULT 'string'
            );

            CREATE TABLE IF NOT EXISTS document_custom_fields (
                document_id INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                field_id INTEGER NOT NULL REFERENCES custom_fields(id) ON DELETE CASCADE,
                value TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (document_id, field_id)
            );

            CREATE TABLE IF NOT EXISTS matching_rules (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                pattern TEXT NOT NULL,
                match_type TEXT NOT NULL DEFAULT 'literal',
                assign_tag TEXT NOT NULL DEFAULT '',
                assign_correspondent TEXT NOT NULL DEFAULT '',
                assign_document_type TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS workflows (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                trigger_event TEXT NOT NULL DEFAULT 'consume',
                filter_pattern TEXT NOT NULL DEFAULT '',
                action_add_tag TEXT NOT NULL DEFAULT '',
                action_set_correspondent TEXT NOT NULL DEFAULT '',
                action_set_document_type TEXT NOT NULL DEFAULT '',
                enabled INTEGER NOT NULL DEFAULT 1
            );

            CREATE TABLE IF NOT EXISTS email_accounts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                host TEXT NOT NULL,
                port INTEGER NOT NULL DEFAULT 993,
                username TEXT NOT NULL,
                password TEXT NOT NULL,
                folder TEXT NOT NULL DEFAULT 'INBOX',
                enabled INTEGER NOT NULL DEFAULT 1
            );

            CREATE TABLE IF NOT EXISTS api_tokens (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                prefix TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS documents_fts USING fts5(
                title,
                content,
                summary,
                original_filename,
                content='documents',
                content_rowid='id',
                tokenize='porter unicode61'
            );

            CREATE TRIGGER IF NOT EXISTS documents_ai AFTER INSERT ON documents BEGIN
                INSERT INTO documents_fts(rowid, title, content, summary, original_filename)
                VALUES (new.id, new.title, new.content, new.summary, new.original_filename);
            END;

            CREATE TRIGGER IF NOT EXISTS documents_ad AFTER DELETE ON documents BEGIN
                INSERT INTO documents_fts(documents_fts, rowid, title, content, summary, original_filename)
                VALUES ('delete', old.id, old.title, old.content, old.summary, old.original_filename);
            END;

            CREATE TRIGGER IF NOT EXISTS documents_au AFTER UPDATE ON documents BEGIN
                INSERT INTO documents_fts(documents_fts, rowid, title, content, summary, original_filename)
                VALUES ('delete', old.id, old.title, old.content, old.summary, old.original_filename);
                INSERT INTO documents_fts(rowid, title, content, summary, original_filename)
                VALUES (new.id, new.title, new.content, new.summary, new.original_filename);
            END;
            ",
        )
        .context("Failed to initialize SQLite schema")?;

        // Safe migrations for existing databases missing new columns.
        let _ = conn.execute(
            "ALTER TABLE documents ADD COLUMN correspondent_id INTEGER REFERENCES correspondents(id) ON DELETE SET NULL",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE documents ADD COLUMN document_type_id INTEGER REFERENCES document_types(id) ON DELETE SET NULL",
            [],
        );
        let _ = conn.execute("ALTER TABLE documents ADD COLUMN asn INTEGER", []);
        let _ = conn.execute("ALTER TABLE documents ADD COLUMN deleted_at TEXT", []);
        let _ = conn.execute("ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'editor'", []);
        let _ = conn.execute("ALTER TABLE users ADD COLUMN totp_secret TEXT", []);
        let _ = conn.execute("ALTER TABLE users ADD COLUMN totp_enabled INTEGER NOT NULL DEFAULT 0", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN totp_verified INTEGER NOT NULL DEFAULT 1", []);

        // Seed default runtime settings if not already set.
        let defaults = [
            (
                "ai_enabled",
                if config.ai_enabled_default { "true" } else { "false" },
            ),
            ("ai_provider", config.ai_provider.as_str()),
            ("ollama_host", config.ollama_host.as_str()),
            ("ollama_model", config.ollama_model.as_str()),
            ("openai_base_url", config.openai_base_url.as_str()),
            ("openai_model", config.openai_model.as_str()),
        ];

        for (k, v) in defaults {
            conn.execute(
                "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, ?2)",
                params![k, v],
            )?;
        }

        Ok(())
    }

    // --- User and Session Operations ---

    /// Creates a new user account and returns the created user ID.
    /// The first registered user is assigned the `admin` role; subsequent users receive `editor`.
    pub fn create_user(&self, username: &str, password_hash: &str) -> Result<i64> {
        let conn = self.pool.get()?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
        let role = if count == 0 { "admin" } else { "editor" };
        conn.execute(
            "INSERT INTO users (username, password_hash, role) VALUES (?1, ?2, ?3)",
            params![username, password_hash, role],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Lists all registered user accounts (for admin RBAC management).
    pub fn list_users(&self) -> Result<Vec<User>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, username, role, totp_enabled, created_at FROM users ORDER BY id ASC",
        )?;
        let users = stmt
            .query_map([], |r| {
                Ok(User {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    role: r.get(2)?,
                    totp_enabled: r.get::<_, i64>(3)? != 0,
                    created_at: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(users)
    }

    /// Updates a user's RBAC role (`admin`, `editor`, or `viewer`).
    pub fn update_user_role(&self, user_id: i64, role: &str) -> Result<()> {
        let valid_role = match role {
            "admin" | "editor" | "viewer" => role,
            _ => "editor",
        };
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE users SET role = ?1 WHERE id = ?2",
            params![valid_role, user_id],
        )?;
        Ok(())
    }

    /// Saves or disables the TOTP secret for a user.
    pub fn set_totp(&self, user_id: i64, secret: Option<&str>, enabled: bool) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE users SET totp_secret = ?1, totp_enabled = ?2 WHERE id = ?3",
            params![secret, if enabled { 1 } else { 0 }, user_id],
        )?;
        Ok(())
    }

    /// Retrieves the stored Base32 TOTP secret for a user.
    pub fn get_totp_secret(&self, user_id: i64) -> Result<Option<String>> {
        let conn = self.pool.get()?;
        let secret = conn
            .query_row(
                "SELECT totp_secret FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(secret)
    }

    /// Returns the total number of registered users.
    pub fn count_users(&self) -> Result<i64> {
        let conn = self.pool.get()?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
        Ok(count)
    }

    /// Returns the first registered user ID, used by the consume folder watcher.
    pub fn first_user_id(&self) -> Result<Option<i64>> {
        let conn = self.pool.get()?;
        let id = conn
            .query_row("SELECT id FROM users ORDER BY id ASC LIMIT 1", [], |r| r.get(0))
            .optional()?;
        Ok(id)
    }

    /// Finds a user and their password hash by username.
    pub fn find_user_for_login(&self, username: &str) -> Result<Option<(User, String)>> {
        let conn = self.pool.get()?;
        let row = conn
            .query_row(
                "SELECT id, username, role, totp_enabled, created_at, password_hash FROM users WHERE username = ?1",
                params![username],
                |r| {
                    Ok((
                        User {
                            id: r.get(0)?,
                            username: r.get(1)?,
                            role: r.get(2)?,
                            totp_enabled: r.get::<_, i64>(3)? != 0,
                            created_at: r.get(4)?,
                        },
                        r.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Updates the password hash for a user.
    pub fn update_password(&self, user_id: i64, password_hash: &str) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![password_hash, user_id],
        )?;
        Ok(())
    }

    /// Creates a new verified session token for `user_id` valid for `lifetime_hours`.
    pub fn create_session(&self, user_id: i64, lifetime_hours: i64) -> Result<String> {
        self.create_session_with_totp(user_id, lifetime_hours, true)
    }

    /// Creates a new session token with explicit `totp_verified` state.
    pub fn create_session_with_totp(
        &self,
        user_id: i64,
        lifetime_hours: i64,
        totp_verified: bool,
    ) -> Result<String> {
        let conn = self.pool.get()?;
        let token = uuid::Uuid::new_v4().to_string();
        let expires_at = (Utc::now() + Duration::hours(lifetime_hours)).to_rfc3339();
        conn.execute(
            "INSERT INTO sessions (token, user_id, expires_at, totp_verified) VALUES (?1, ?2, ?3, ?4)",
            params![token, user_id, expires_at, if totp_verified { 1 } else { 0 }],
        )?;
        Ok(token)
    }

    /// Marks an existing session as TOTP-verified.
    pub fn mark_session_totp_verified(&self, token: &str) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE sessions SET totp_verified = 1 WHERE token = ?1",
            params![token],
        )?;
        Ok(())
    }

    /// Resolves a valid, non-expired, TOTP-verified session token to its owning `User`.
    pub fn get_user_by_session(&self, token: &str) -> Result<Option<User>> {
        let conn = self.pool.get()?;
        let now = Utc::now().to_rfc3339();
        let user = conn
            .query_row(
                "SELECT u.id, u.username, u.role, u.totp_enabled, u.created_at
                 FROM sessions s
                 JOIN users u ON u.id = s.user_id
                 WHERE s.token = ?1 AND s.expires_at > ?2 AND s.totp_verified = 1",
                params![token, now],
                |r| {
                    Ok(User {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        role: r.get(2)?,
                        totp_enabled: r.get::<_, i64>(3)? != 0,
                        created_at: r.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(user)
    }

    /// Resolves a session that is awaiting TOTP verification.
    pub fn get_pending_totp_user_by_session(&self, token: &str) -> Result<Option<User>> {
        let conn = self.pool.get()?;
        let now = Utc::now().to_rfc3339();
        let user = conn
            .query_row(
                "SELECT u.id, u.username, u.role, u.totp_enabled, u.created_at
                 FROM sessions s
                 JOIN users u ON u.id = s.user_id
                 WHERE s.token = ?1 AND s.expires_at > ?2 AND s.totp_verified = 0",
                params![token, now],
                |r| {
                    Ok(User {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        role: r.get(2)?,
                        totp_enabled: r.get::<_, i64>(3)? != 0,
                        created_at: r.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(user)
    }

    /// Deletes a session token.
    pub fn delete_session(&self, token: &str) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute("DELETE FROM sessions WHERE token = ?1", params![token])?;
        Ok(())
    }

    // --- Settings Operations ---

    /// Reads the persisted runtime settings.
    pub fn get_settings(&self) -> Result<AppSettings> {
        let conn = self.pool.get()?;
        let get = |key: &str, default: &str| -> String {
            conn.query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get::<_, String>(0),
            )
            .unwrap_or_else(|_| default.to_string())
        };

        Ok(AppSettings {
            ai_enabled: get("ai_enabled", "true") == "true",
            ai_provider: get("ai_provider", "ollama"),
            ollama_host: get("ollama_host", "http://host.docker.internal:11434"),
            ollama_model: get("ollama_model", "qwen2.5:1.5b"),
            openai_base_url: get("openai_base_url", "https://api.openai.com/v1"),
            openai_model: get("openai_model", "gpt-4o-mini"),
        })
    }

    /// Updates persisted runtime settings.
    pub fn update_settings(&self, settings: &AppSettings) -> Result<()> {
        let conn = self.pool.get()?;
        let pairs = [
            ("ai_enabled", if settings.ai_enabled { "true" } else { "false" }),
            ("ai_provider", settings.ai_provider.as_str()),
            ("ollama_host", settings.ollama_host.as_str()),
            ("ollama_model", settings.ollama_model.as_str()),
            ("openai_base_url", settings.openai_base_url.as_str()),
            ("openai_model", settings.openai_model.as_str()),
        ];
        for (k, v) in pairs {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )?;
        }
        Ok(())
    }

    // --- Document Operations ---

    /// Checks whether a document with `file_hash` already exists for `user_id`.
    pub fn document_hash_exists(&self, user_id: i64, file_hash: &str) -> Result<bool> {
        let conn = self.pool.get()?;
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM documents WHERE user_id = ?1 AND file_hash = ?2",
            params![user_id, file_hash],
            |r| r.get(0),
        )?;
        Ok(exists > 0)
    }

    /// Inserts a newly uploaded or consumed document with status `'queued'`.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_queued_document(
        &self,
        user_id: i64,
        title: &str,
        original_filename: &str,
        stored_filename: &str,
        mime_type: &str,
        file_size: i64,
        file_hash: &str,
    ) -> Result<i64> {
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT INTO documents (
                user_id, title, original_filename, stored_filename,
                mime_type, file_size, file_hash, status
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'queued')",
            params![
                user_id,
                title,
                original_filename,
                stored_filename,
                mime_type,
                file_size,
                file_hash
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Claims the next queued document by transitioning it to `'processing'`.
    pub fn claim_next_queued_document(&self) -> Result<Option<Document>> {
        let mut conn = self.pool.get()?;
        let tx = conn.transaction()?;
        let doc_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM documents WHERE status = 'queued' ORDER BY created_at ASC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;

        let Some(id) = doc_id else {
            return Ok(None);
        };

        tx.execute(
            "UPDATE documents SET status = 'processing', status_message = 'Extracting text and metadata', updated_at = datetime('now') WHERE id = ?1",
            params![id],
        )?;
        tx.commit()?;

        self.get_document_internal(id)
    }

    /// Updates the processing status and message of a document.
    pub fn set_document_status(&self, doc_id: i64, status: &str, message: &str) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE documents SET status = ?1, status_message = ?2, updated_at = datetime('now') WHERE id = ?3",
            params![status, message, doc_id],
        )?;
        Ok(())
    }

    /// Saves completed extraction, thumbnail, date, summary, optional title, and tags.
    #[allow(clippy::too_many_arguments)]
    pub fn complete_document_processing(
        &self,
        doc_id: i64,
        content: &str,
        thumbnail_filename: Option<&str>,
        document_date: Option<&str>,
        summary: &str,
        ai_title: Option<&str>,
        tags: &[String],
    ) -> Result<()> {
        let conn = self.pool.get()?;
        if let Some(new_title) = ai_title {
            conn.execute(
                "UPDATE documents
                 SET content = ?1, thumbnail_filename = ?2, document_date = ?3,
                     summary = ?4, title = ?5, status = 'completed', status_message = '',
                     updated_at = datetime('now')
                 WHERE id = ?6",
                params![content, thumbnail_filename, document_date, summary, new_title, doc_id],
            )?;
        } else {
            conn.execute(
                "UPDATE documents
                 SET content = ?1, thumbnail_filename = ?2, document_date = ?3,
                     summary = ?4, status = 'completed', status_message = '',
                     updated_at = datetime('now')
                 WHERE id = ?5",
                params![content, thumbnail_filename, document_date, summary, doc_id],
            )?;
        }

        for tag in tags {
            self.add_tag_to_document(doc_id, tag)?;
        }

        Ok(())
    }

    /// Lists documents for a user with optional FTS5 full-text query, tag filter, and pagination.
    pub fn search_documents(
        &self,
        user_id: i64,
        query: &str,
        tag_filter: Option<&str>,
        page: i64,
        per_page: i64,
    ) -> Result<(Vec<Document>, i64)> {
        self.search_documents_sorted(user_id, query, tag_filter, "date_desc", page, per_page)
    }

    /// Lists documents with explicit sort order (`date_desc`, `date_asc`, `title_asc`, `title_desc`,
    /// `size_desc`, `asn_asc`).
    pub fn search_documents_sorted(
        &self,
        user_id: i64,
        query: &str,
        tag_filter: Option<&str>,
        sort: &str,
        page: i64,
        per_page: i64,
    ) -> Result<(Vec<Document>, i64)> {
        let conn = self.pool.get()?;
        let offset = (page.max(1) - 1) * per_page;
        let trimmed_q = query.trim();

        let fts_query = if trimmed_q.is_empty() {
            None
        } else {
            Some(build_fts_query(trimmed_q))
        };

        let order_clause = match sort {
            "date_asc" => "COALESCE(d.document_date, d.created_at) ASC, d.id ASC",
            "title_asc" => "LOWER(d.title) ASC, d.id ASC",
            "title_desc" => "LOWER(d.title) DESC, d.id DESC",
            "size_desc" => "d.file_size DESC, d.id DESC",
            "asn_asc" => "COALESCE(d.asn, 999999999) ASC, d.id ASC",
            _ => "COALESCE(d.document_date, d.created_at) DESC, d.id DESC",
        };

        let (count_sql, list_sql, use_fts, use_tag) = match (&fts_query, tag_filter) {
            (Some(_), Some(_)) => (
                "SELECT COUNT(DISTINCT d.id)
                 FROM documents d
                 JOIN documents_fts fts ON fts.rowid = d.id
                 JOIN document_tags dt ON dt.document_id = d.id
                 JOIN tags t ON t.id = dt.tag_id
                 WHERE d.user_id = ?1 AND d.deleted_at IS NULL AND documents_fts MATCH ?2 AND t.name = ?3".to_string(),
                format!(
                    "SELECT DISTINCT d.id, d.user_id, d.title, d.original_filename, d.stored_filename,
                            d.mime_type, d.file_size, d.file_hash, d.thumbnail_filename, d.content,
                            d.summary, d.status, d.status_message, d.document_date, d.created_at, d.updated_at,
                            d.asn, d.deleted_at
                     FROM documents d
                     JOIN documents_fts fts ON fts.rowid = d.id
                     JOIN document_tags dt ON dt.document_id = d.id
                     JOIN tags t ON t.id = dt.tag_id
                     WHERE d.user_id = ?1 AND d.deleted_at IS NULL AND documents_fts MATCH ?2 AND t.name = ?3
                     ORDER BY {order_clause}
                     LIMIT ?4 OFFSET ?5"
                ),
                true,
                true,
            ),
            (Some(_), None) => (
                "SELECT COUNT(DISTINCT d.id)
                 FROM documents d
                 JOIN documents_fts fts ON fts.rowid = d.id
                 WHERE d.user_id = ?1 AND d.deleted_at IS NULL AND documents_fts MATCH ?2".to_string(),
                format!(
                    "SELECT d.id, d.user_id, d.title, d.original_filename, d.stored_filename,
                            d.mime_type, d.file_size, d.file_hash, d.thumbnail_filename, d.content,
                            d.summary, d.status, d.status_message, d.document_date, d.created_at, d.updated_at,
                            d.asn, d.deleted_at
                     FROM documents d
                     JOIN documents_fts fts ON fts.rowid = d.id
                     WHERE d.user_id = ?1 AND d.deleted_at IS NULL AND documents_fts MATCH ?2
                     ORDER BY {order_clause}
                     LIMIT ?3 OFFSET ?4"
                ),
                true,
                false,
            ),
            (None, Some(_)) => (
                "SELECT COUNT(DISTINCT d.id)
                 FROM documents d
                 JOIN document_tags dt ON dt.document_id = d.id
                 JOIN tags t ON t.id = dt.tag_id
                 WHERE d.user_id = ?1 AND d.deleted_at IS NULL AND t.name = ?2".to_string(),
                format!(
                    "SELECT DISTINCT d.id, d.user_id, d.title, d.original_filename, d.stored_filename,
                            d.mime_type, d.file_size, d.file_hash, d.thumbnail_filename, d.content,
                            d.summary, d.status, d.status_message, d.document_date, d.created_at, d.updated_at,
                            d.asn, d.deleted_at
                     FROM documents d
                     JOIN document_tags dt ON dt.document_id = d.id
                     JOIN tags t ON t.id = dt.tag_id
                     WHERE d.user_id = ?1 AND d.deleted_at IS NULL AND t.name = ?2
                     ORDER BY {order_clause}
                     LIMIT ?3 OFFSET ?4"
                ),
                false,
                true,
            ),
            (None, None) => (
                "SELECT COUNT(*) FROM documents d WHERE d.user_id = ?1 AND d.deleted_at IS NULL".to_string(),
                format!(
                    "SELECT d.id, d.user_id, d.title, d.original_filename, d.stored_filename,
                            d.mime_type, d.file_size, d.file_hash, d.thumbnail_filename, d.content,
                            d.summary, d.status, d.status_message, d.document_date, d.created_at, d.updated_at,
                            d.asn, d.deleted_at
                     FROM documents d
                     WHERE d.user_id = ?1 AND d.deleted_at IS NULL
                     ORDER BY {order_clause}
                     LIMIT ?2 OFFSET ?3"
                ),
                false,
                false,
            ),
        };

        let total: i64 = match (use_fts, use_tag) {
            (true, true) => conn.query_row(
                &count_sql,
                params![user_id, fts_query.as_deref().unwrap(), tag_filter.unwrap()],
                |r| r.get(0),
            )?,
            (true, false) => conn.query_row(
                &count_sql,
                params![user_id, fts_query.as_deref().unwrap()],
                |r| r.get(0),
            )?,
            (false, true) => conn.query_row(
                &count_sql,
                params![user_id, tag_filter.unwrap()],
                |r| r.get(0),
            )?,
            (false, false) => conn.query_row(&count_sql, params![user_id], |r| r.get(0))?,
        };

        let mut stmt = conn.prepare(&list_sql)?;
        let rows = match (use_fts, use_tag) {
            (true, true) => stmt.query_map(
                params![
                    user_id,
                    fts_query.as_deref().unwrap(),
                    tag_filter.unwrap(),
                    per_page,
                    offset
                ],
                map_document_row,
            )?,
            (true, false) => stmt.query_map(
                params![user_id, fts_query.as_deref().unwrap(), per_page, offset],
                map_document_row,
            )?,
            (false, true) => stmt.query_map(
                params![user_id, tag_filter.unwrap(), per_page, offset],
                map_document_row,
            )?,
            (false, false) => {
                stmt.query_map(params![user_id, per_page, offset], map_document_row)?
            }
        };

        let mut docs = Vec::new();
        for row in rows {
            let mut doc = row?;
            doc.tags = self.get_document_tags(doc.id)?;
            docs.push(doc);
        }

        Ok((docs, total))
    }

    /// Fetches a single document owned by `user_id`.
    pub fn get_document(&self, doc_id: i64, user_id: i64) -> Result<Option<Document>> {
        let conn = self.pool.get()?;
        let doc = conn
            .query_row(
                "SELECT d.id, d.user_id, d.title, d.original_filename, d.stored_filename,
                        d.mime_type, d.file_size, d.file_hash, d.thumbnail_filename, d.content,
                        d.summary, d.status, d.status_message, d.document_date, d.created_at, d.updated_at,
                        d.asn, d.deleted_at,
                        d.correspondent_id, c.name, d.document_type_id, dt.name
                 FROM documents d
                 LEFT JOIN correspondents c ON c.id = d.correspondent_id
                 LEFT JOIN document_types dt ON dt.id = d.document_type_id
                 WHERE d.id = ?1 AND d.user_id = ?2",
                params![doc_id, user_id],
                map_document_row_with_meta,
            )
            .optional()?;

        match doc {
            Some(mut d) => {
                d.tags = self.get_document_tags(d.id)?;
                Ok(Some(d))
            }
            None => Ok(None),
        }
    }

    fn get_document_internal(&self, doc_id: i64) -> Result<Option<Document>> {
        let conn = self.pool.get()?;
        let doc = conn
            .query_row(
                "SELECT id, user_id, title, original_filename, stored_filename,
                        mime_type, file_size, file_hash, thumbnail_filename, content,
                        summary, status, status_message, document_date, created_at, updated_at,
                        asn, deleted_at
                 FROM documents WHERE id = ?1",
                params![doc_id],
                map_document_row,
            )
            .optional()?;
        Ok(doc)
    }

    /// Updates editable document metadata fields, including optional correspondent and document type.
    pub fn update_document_details(
        &self,
        doc_id: i64,
        user_id: i64,
        title: &str,
        summary: &str,
        document_date: Option<&str>,
    ) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE documents
             SET title = ?1, summary = ?2, document_date = ?3, updated_at = datetime('now')
             WHERE id = ?4 AND user_id = ?5",
            params![title, summary, document_date, doc_id, user_id],
        )?;
        Ok(())
    }

    /// Updates a document's stored file path, MIME type, size, and optional thumbnail (used after WebP conversion).
    pub fn update_document_file_format(
        &self,
        doc_id: i64,
        stored_filename: &str,
        mime_type: &str,
        file_size: i64,
        thumbnail_filename: Option<&str>,
    ) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE documents
             SET stored_filename = ?1, mime_type = ?2, file_size = ?3,
                 thumbnail_filename = COALESCE(?4, thumbnail_filename),
                 updated_at = datetime('now')
             WHERE id = ?5",
            params![stored_filename, mime_type, file_size, thumbnail_filename, doc_id],
        )?;
        Ok(())
    }

    /// Lists processed image documents owned by `user_id` that are not yet in WebP format.
    pub fn list_non_webp_images(&self, user_id: i64) -> Result<Vec<Document>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, user_id, title, original_filename, stored_filename,
                    mime_type, file_size, file_hash, thumbnail_filename, content,
                    summary, status, status_message, document_date, created_at, updated_at,
                    asn, deleted_at
             FROM documents
             WHERE user_id = ?1 AND deleted_at IS NULL
               AND (mime_type LIKE 'image/%' OR LOWER(stored_filename) LIKE '%.heic' OR LOWER(stored_filename) LIKE '%.heif')
               AND mime_type != 'image/webp'
               AND LOWER(stored_filename) NOT LIKE '%.svg'
             ORDER BY id ASC",
        )?;
        let docs = stmt
            .query_map(params![user_id], map_document_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(docs)
    }

    /// Assigns a correspondent and/or document type by name (creating them if needed).
    pub fn set_document_classification(
        &self,
        doc_id: i64,
        user_id: i64,
        correspondent_name: Option<&str>,
        document_type_name: Option<&str>,
    ) -> Result<()> {
        let corr_id = match correspondent_name.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => Some(self.get_or_create_correspondent(name)?),
            None => None,
        };
        let type_id = match document_type_name.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => Some(self.get_or_create_document_type(name)?),
            None => None,
        };
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE documents
             SET correspondent_id = ?1, document_type_id = ?2, updated_at = datetime('now')
             WHERE id = ?3 AND user_id = ?4",
            params![corr_id, type_id, doc_id, user_id],
        )?;
        Ok(())
    }

    /// Deletes a document and returns its stored file and thumbnail filenames for cleanup.
    pub fn delete_document(&self, doc_id: i64, user_id: i64) -> Result<Option<(String, Option<String>)>> {
        let conn = self.pool.get()?;
        let files: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT stored_filename, thumbnail_filename FROM documents WHERE id = ?1 AND user_id = ?2",
                params![doc_id, user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        if files.is_some() {
            conn.execute(
                "DELETE FROM documents WHERE id = ?1 AND user_id = ?2",
                params![doc_id, user_id],
            )?;
        }
        Ok(files)
    }

    /// Returns queue statistics and active/failed queue items for a user.
    pub fn get_queue(&self, user_id: i64) -> Result<(QueueStats, Vec<Document>)> {
        let conn = self.pool.get()?;
        let count_status = |status: &str| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM documents WHERE user_id = ?1 AND status = ?2",
                params![user_id, status],
                |r| r.get(0),
            )
            .unwrap_or(0)
        };

        let stats = QueueStats {
            queued: count_status("queued"),
            processing: count_status("processing"),
            completed: count_status("completed"),
            failed: count_status("failed"),
        };

        let mut stmt = conn.prepare(
            "SELECT id, user_id, title, original_filename, stored_filename,
                    mime_type, file_size, file_hash, thumbnail_filename, content,
                    summary, status, status_message, document_date, created_at, updated_at,
                    asn, deleted_at
             FROM documents
             WHERE user_id = ?1 AND deleted_at IS NULL AND status IN ('queued', 'processing', 'failed')
             ORDER BY created_at DESC",
        )?;

        let docs = stmt
            .query_map(params![user_id], map_document_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok((stats, docs))
    }

    /// Re-queues a failed or completed document for reprocessing.
    pub fn requeue_document(&self, doc_id: i64, user_id: i64) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE documents SET status = 'queued', status_message = 'Queued for reprocessing', updated_at = datetime('now')
             WHERE id = ?1 AND user_id = ?2",
            params![doc_id, user_id],
        )?;
        Ok(())
    }

    // --- Tag Operations ---

    /// Lists all tags with document counts for a user.
    pub fn list_tags(&self, user_id: i64) -> Result<Vec<Tag>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT t.id, t.name, t.color, COUNT(d.id) AS doc_count
             FROM tags t
             LEFT JOIN document_tags dt ON dt.tag_id = t.id
             LEFT JOIN documents d ON d.id = dt.document_id AND d.user_id = ?1
             GROUP BY t.id, t.name, t.color
             HAVING doc_count > 0
             ORDER BY doc_count DESC, t.name ASC",
        )?;
        let tags = stmt
            .query_map(params![user_id], |r| {
                Ok(Tag {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    color: r.get(2)?,
                    document_count: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(tags)
    }

    /// Returns all tags associated with a document.
    pub fn get_document_tags(&self, doc_id: i64) -> Result<Vec<Tag>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT t.id, t.name, t.color
             FROM tags t
             JOIN document_tags dt ON dt.tag_id = t.id
             WHERE dt.document_id = ?1
             ORDER BY t.name ASC",
        )?;
        let tags = stmt
            .query_map(params![doc_id], |r| {
                Ok(Tag {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    color: r.get(2)?,
                    document_count: 0,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(tags)
    }

    /// Normalizes a tag name, creates the tag if needed, and links it to `doc_id`.
    pub fn add_tag_to_document(&self, doc_id: i64, raw_tag: &str) -> Result<()> {
        let normalized = raw_tag.trim().to_lowercase();
        if normalized.is_empty() {
            return Ok(());
        }
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT OR IGNORE INTO tags (name) VALUES (?1)",
            params![normalized],
        )?;
        let tag_id: i64 = conn.query_row(
            "SELECT id FROM tags WHERE name = ?1",
            params![normalized],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO document_tags (document_id, tag_id) VALUES (?1, ?2)",
            params![doc_id, tag_id],
        )?;
        Ok(())
    }

    /// Removes a tag link from a document.
    pub fn remove_tag_from_document(&self, doc_id: i64, tag_id: i64) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "DELETE FROM document_tags WHERE document_id = ?1 AND tag_id = ?2",
            params![doc_id, tag_id],
        )?;
        Ok(())
    }

    // --- Correspondent, Document Type, Notes, and Bulk Operations ---

    /// Gets or creates a correspondent by name and returns its ID.
    pub fn get_or_create_correspondent(&self, name: &str) -> Result<i64> {
        let trimmed = name.trim();
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT OR IGNORE INTO correspondents (name) VALUES (?1)",
            params![trimmed],
        )?;
        let id: i64 = conn.query_row(
            "SELECT id FROM correspondents WHERE name = ?1",
            params![trimmed],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    /// Lists correspondents with document counts for `user_id`.
    pub fn list_correspondents(&self, user_id: i64) -> Result<Vec<Correspondent>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT c.id, c.name, COUNT(d.id) AS doc_count
             FROM correspondents c
             LEFT JOIN documents d ON d.correspondent_id = c.id AND d.user_id = ?1
             GROUP BY c.id, c.name
             ORDER BY doc_count DESC, c.name ASC",
        )?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(Correspondent {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    document_count: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Gets or creates a document type by name and returns its ID.
    pub fn get_or_create_document_type(&self, name: &str) -> Result<i64> {
        let trimmed = name.trim();
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT OR IGNORE INTO document_types (name) VALUES (?1)",
            params![trimmed],
        )?;
        let id: i64 = conn.query_row(
            "SELECT id FROM document_types WHERE name = ?1",
            params![trimmed],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    /// Lists document types with document counts for `user_id`.
    pub fn list_document_types(&self, user_id: i64) -> Result<Vec<DocumentType>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT dt.id, dt.name, COUNT(d.id) AS doc_count
             FROM document_types dt
             LEFT JOIN documents d ON d.document_type_id = dt.id AND d.user_id = ?1
             GROUP BY dt.id, dt.name
             ORDER BY doc_count DESC, dt.name ASC",
        )?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(DocumentType {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    document_count: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Lists all notes attached to a document.
    pub fn list_notes(&self, doc_id: i64, user_id: i64) -> Result<Vec<DocumentNote>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, document_id, note, created_at
             FROM document_notes
             WHERE document_id = ?1 AND user_id = ?2
             ORDER BY created_at DESC, id DESC",
        )?;
        let notes = stmt
            .query_map(params![doc_id, user_id], |r| {
                Ok(DocumentNote {
                    id: r.get(0)?,
                    document_id: r.get(1)?,
                    note: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(notes)
    }

    /// Adds a note to a document and returns the created note ID.
    pub fn add_note(&self, doc_id: i64, user_id: i64, note: &str) -> Result<i64> {
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT INTO document_notes (document_id, user_id, note) VALUES (?1, ?2, ?3)",
            params![doc_id, user_id, note.trim()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Deletes a note owned by `user_id`.
    pub fn delete_note(&self, note_id: i64, user_id: i64) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "DELETE FROM document_notes WHERE id = ?1 AND user_id = ?2",
            params![note_id, user_id],
        )?;
        Ok(())
    }

    /// Applies a tag to multiple documents owned by `user_id`.
    pub fn bulk_add_tag(&self, user_id: i64, doc_ids: &[i64], tag: &str) -> Result<usize> {
        let mut count = 0;
        for &doc_id in doc_ids {
            if self.get_document(doc_id, user_id)?.is_some() {
                self.add_tag_to_document(doc_id, tag)?;
                count += 1;
            }
        }
        Ok(count)
    }

    /// Deletes multiple documents owned by `user_id` and returns their stored filenames for cleanup.
    pub fn bulk_delete_documents(
        &self,
        user_id: i64,
        doc_ids: &[i64],
    ) -> Result<Vec<(String, Option<String>)>> {
        let mut removed = Vec::new();
        for &doc_id in doc_ids {
            if let Some(files) = self.delete_document(doc_id, user_id)? {
                removed.push(files);
            }
        }
        Ok(removed)
    }

    // --- Archive Serial Numbers (ASN), Soft-Delete Trash, and Saved Views ---

    /// Returns the next available Archive Serial Number for `user_id`.
    pub fn next_asn(&self, user_id: i64) -> Result<i64> {
        let conn = self.pool.get()?;
        let max_asn: Option<i64> = conn.query_row(
            "SELECT MAX(asn) FROM documents WHERE user_id = ?1",
            params![user_id],
            |r| r.get(0),
        )?;
        Ok(max_asn.unwrap_or(0) + 1)
    }

    /// Sets or clears the Archive Serial Number on a document.
    pub fn set_document_asn(&self, doc_id: i64, user_id: i64, asn: Option<i64>) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE documents SET asn = ?1, updated_at = datetime('now') WHERE id = ?2 AND user_id = ?3",
            params![asn, doc_id, user_id],
        )?;
        Ok(())
    }

    /// Moves a document to the trash bin (soft delete).
    pub fn soft_delete_document(&self, doc_id: i64, user_id: i64) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE documents SET deleted_at = datetime('now'), updated_at = datetime('now')
             WHERE id = ?1 AND user_id = ?2",
            params![doc_id, user_id],
        )?;
        Ok(())
    }

    /// Moves multiple documents to the trash bin.
    pub fn bulk_soft_delete_documents(&self, user_id: i64, doc_ids: &[i64]) -> Result<usize> {
        let mut count = 0;
        for &doc_id in doc_ids {
            self.soft_delete_document(doc_id, user_id)?;
            count += 1;
        }
        Ok(count)
    }

    /// Restores a soft-deleted document from the trash bin.
    pub fn restore_document(&self, doc_id: i64, user_id: i64) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "UPDATE documents SET deleted_at = NULL, updated_at = datetime('now')
             WHERE id = ?1 AND user_id = ?2",
            params![doc_id, user_id],
        )?;
        Ok(())
    }

    /// Lists all soft-deleted documents in the trash bin for `user_id`.
    pub fn list_trash(&self, user_id: i64) -> Result<Vec<Document>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, user_id, title, original_filename, stored_filename,
                    mime_type, file_size, file_hash, thumbnail_filename, content,
                    summary, status, status_message, document_date, created_at, updated_at,
                    asn, deleted_at
             FROM documents
             WHERE user_id = ?1 AND deleted_at IS NOT NULL
             ORDER BY deleted_at DESC",
        )?;
        let docs = stmt
            .query_map(params![user_id], map_document_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(docs)
    }

    /// Permanently deletes all trashed documents for `user_id` and returns their files for cleanup.
    pub fn empty_trash(&self, user_id: i64) -> Result<Vec<(String, Option<String>)>> {
        let trashed = self.list_trash(user_id)?;
        let ids: Vec<i64> = trashed.into_iter().map(|d| d.id).collect();
        self.bulk_delete_documents(user_id, &ids)
    }

    /// Lists saved views for `user_id`.
    pub fn list_saved_views(&self, user_id: i64) -> Result<Vec<SavedView>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, query, tag_filter FROM saved_views WHERE user_id = ?1 ORDER BY name ASC",
        )?;
        let views = stmt
            .query_map(params![user_id], |r| {
                Ok(SavedView {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    query: r.get(2)?,
                    tag_filter: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(views)
    }

    /// Creates a new saved view for `user_id`.
    pub fn create_saved_view(
        &self,
        user_id: i64,
        name: &str,
        query: &str,
        tag_filter: &str,
    ) -> Result<i64> {
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT INTO saved_views (user_id, name, query, tag_filter) VALUES (?1, ?2, ?3, ?4)",
            params![user_id, name.trim(), query.trim(), tag_filter.trim()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Deletes a saved view owned by `user_id`.
    pub fn delete_saved_view(&self, view_id: i64, user_id: i64) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "DELETE FROM saved_views WHERE id = ?1 AND user_id = ?2",
            params![view_id, user_id],
        )?;
        Ok(())
    }

    // --- Storage Paths, Custom Fields, Matching Rules, Workflows, Email, and API Tokens ---

    /// Creates a storage path template and returns its ID.
    pub fn create_storage_path(&self, name: &str, path_template: &str) -> Result<i64> {
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT INTO storage_paths (name, path_template) VALUES (?1, ?2)",
            params![name.trim(), path_template.trim()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Lists all configured storage paths.
    pub fn list_storage_paths(&self) -> Result<Vec<StoragePath>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare("SELECT id, name, path_template FROM storage_paths ORDER BY name ASC")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(StoragePath {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    path_template: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Creates a custom field definition (`string`, `date`, `currency`, `boolean`, `select`).
    pub fn create_custom_field(&self, name: &str, field_type: &str) -> Result<i64> {
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT INTO custom_fields (name, field_type) VALUES (?1, ?2)",
            params![name.trim(), field_type.trim()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Lists all custom field definitions.
    pub fn list_custom_fields(&self) -> Result<Vec<CustomField>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare("SELECT id, name, field_type FROM custom_fields ORDER BY name ASC")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CustomField {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    field_type: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Sets a custom field value on a document.
    pub fn set_document_custom_field(&self, doc_id: i64, field_id: i64, value: &str) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT INTO document_custom_fields (document_id, field_id, value) VALUES (?1, ?2, ?3)
             ON CONFLICT(document_id, field_id) DO UPDATE SET value = excluded.value",
            params![doc_id, field_id, value.trim()],
        )?;
        Ok(())
    }

    /// Lists custom field values attached to a document.
    pub fn list_document_custom_fields(&self, doc_id: i64) -> Result<Vec<DocumentCustomField>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT cf.id, cf.name, cf.field_type, dcf.value
             FROM document_custom_fields dcf
             JOIN custom_fields cf ON cf.id = dcf.field_id
             WHERE dcf.document_id = ?1
             ORDER BY cf.name ASC",
        )?;
        let rows = stmt
            .query_map(params![doc_id], |r| {
                Ok(DocumentCustomField {
                    field_id: r.get(0)?,
                    field_name: r.get(1)?,
                    field_type: r.get(2)?,
                    value: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Creates an automatic matching rule (`literal`, `regex`, or `fuzzy`).
    pub fn create_matching_rule(
        &self,
        name: &str,
        pattern: &str,
        match_type: &str,
        assign_tag: &str,
        assign_correspondent: &str,
        assign_document_type: &str,
    ) -> Result<i64> {
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT INTO matching_rules (name, pattern, match_type, assign_tag, assign_correspondent, assign_document_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                name.trim(),
                pattern.trim(),
                match_type.trim(),
                assign_tag.trim(),
                assign_correspondent.trim(),
                assign_document_type.trim()
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Lists all automatic matching rules.
    pub fn list_matching_rules(&self) -> Result<Vec<MatchingRule>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, pattern, match_type, assign_tag, assign_correspondent, assign_document_type
             FROM matching_rules ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(MatchingRule {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    pattern: r.get(2)?,
                    match_type: r.get(3)?,
                    assign_tag: r.get(4)?,
                    assign_correspondent: r.get(5)?,
                    assign_document_type: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Creates an automated workflow (`consume` or `update`).
    #[allow(clippy::too_many_arguments)]
    pub fn create_workflow(
        &self,
        name: &str,
        trigger_event: &str,
        filter_pattern: &str,
        action_add_tag: &str,
        action_set_correspondent: &str,
        action_set_document_type: &str,
    ) -> Result<i64> {
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT INTO workflows (name, trigger_event, filter_pattern, action_add_tag, action_set_correspondent, action_set_document_type, enabled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)",
            params![
                name.trim(),
                trigger_event.trim(),
                filter_pattern.trim(),
                action_add_tag.trim(),
                action_set_correspondent.trim(),
                action_set_document_type.trim()
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Lists all workflows.
    pub fn list_workflows(&self) -> Result<Vec<Workflow>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, trigger_event, filter_pattern, action_add_tag, action_set_correspondent, action_set_document_type, enabled
             FROM workflows ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Workflow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    trigger_event: r.get(2)?,
                    filter_pattern: r.get(3)?,
                    action_add_tag: r.get(4)?,
                    action_set_correspondent: r.get(5)?,
                    action_set_document_type: r.get(6)?,
                    enabled: r.get::<_, i64>(7)? != 0,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Creates an IMAP email ingestion account configuration.
    pub fn create_email_account(
        &self,
        name: &str,
        host: &str,
        port: i64,
        username: &str,
        password: &str,
        folder: &str,
    ) -> Result<i64> {
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT INTO email_accounts (name, host, port, username, password, folder, enabled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)",
            params![name.trim(), host.trim(), port, username.trim(), password, folder.trim()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Lists configured IMAP email accounts.
    pub fn list_email_accounts(&self) -> Result<Vec<EmailAccount>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, host, port, username, folder, enabled FROM email_accounts ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(EmailAccount {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    host: r.get(2)?,
                    port: r.get(3)?,
                    username: r.get(4)?,
                    folder: r.get(5)?,
                    enabled: r.get::<_, i64>(6)? != 0,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Creates a new API token for `user_id` and returns `(id, plaintext_token)`.
    pub fn create_api_token(&self, user_id: i64, name: &str) -> Result<(i64, String)> {
        let raw = format!("dk_{}", uuid::Uuid::new_v4().to_string().replace('-', ""));
        let prefix: String = raw.chars().take(10).collect();
        let token_hash = crate::worker::compute_sha256(raw.as_bytes());
        let conn = self.pool.get()?;
        conn.execute(
            "INSERT INTO api_tokens (user_id, name, token_hash, prefix) VALUES (?1, ?2, ?3, ?4)",
            params![user_id, name.trim(), token_hash, prefix],
        )?;
        Ok((conn.last_insert_rowid(), raw))
    }

    /// Lists API tokens owned by `user_id`.
    pub fn list_api_tokens(&self, user_id: i64) -> Result<Vec<ApiToken>> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, prefix, created_at FROM api_tokens WHERE user_id = ?1 ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(ApiToken {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    prefix: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Revokes an API token owned by `user_id`.
    pub fn delete_api_token(&self, token_id: i64, user_id: i64) -> Result<()> {
        let conn = self.pool.get()?;
        conn.execute(
            "DELETE FROM api_tokens WHERE id = ?1 AND user_id = ?2",
            params![token_id, user_id],
        )?;
        Ok(())
    }

    /// Resolves a plaintext REST API token to its owning `User`.
    pub fn get_user_by_api_token(&self, plaintext_token: &str) -> Result<Option<User>> {
        let token_hash = crate::worker::compute_sha256(plaintext_token.trim().as_bytes());
        let conn = self.pool.get()?;
        let user = conn
            .query_row(
                "SELECT u.id, u.username, u.role, u.totp_enabled, u.created_at
                 FROM api_tokens t
                 JOIN users u ON u.id = t.user_id
                 WHERE t.token_hash = ?1",
                params![token_hash],
                |r| {
                    Ok(User {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        role: r.get(2)?,
                        totp_enabled: r.get::<_, i64>(3)? != 0,
                        created_at: r.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(user)
    }
}

fn map_document_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Document> {
    Ok(Document {
        id: r.get(0)?,
        user_id: r.get(1)?,
        title: r.get(2)?,
        original_filename: r.get(3)?,
        stored_filename: r.get(4)?,
        mime_type: r.get(5)?,
        file_size: r.get(6)?,
        file_hash: r.get(7)?,
        thumbnail_filename: r.get(8)?,
        content: r.get(9)?,
        summary: r.get(10)?,
        status: r.get(11)?,
        status_message: r.get(12)?,
        document_date: r.get(13)?,
        asn: r.get(16)?,
        deleted_at: r.get(17)?,
        correspondent_id: None,
        correspondent_name: None,
        document_type_id: None,
        document_type_name: None,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
        tags: Vec::new(),
    })
}

fn map_document_row_with_meta(r: &rusqlite::Row<'_>) -> rusqlite::Result<Document> {
    let mut doc = map_document_row(r)?;
    doc.correspondent_id = r.get(18)?;
    doc.correspondent_name = r.get(19)?;
    doc.document_type_id = r.get(20)?;
    doc.document_type_name = r.get(21)?;
    Ok(doc)
}

/// Converts user search text into a safe FTS5 prefix query.
fn build_fts_query(input: &str) -> String {
    let tokens: Vec<String> = input
        .split_whitespace()
        .filter_map(|w| {
            let cleaned: String = w
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                Some(format!("\"{}\"*", cleaned))
            }
        })
        .collect();

    if tokens.is_empty() {
        "\"\"".to_string()
    } else {
        tokens.join(" AND ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_safe_fts_query() {
        assert_eq!(build_fts_query("invoice 2026"), "\"invoice\"* AND \"2026\"*");
        assert_eq!(build_fts_query("tax-return!"), "\"tax-return\"*");
    }

    #[test]
    fn fts_search_and_deduplication_work() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let cfg = Config::from_env();
        let db = Database::open(&db_path, &cfg).unwrap();

        let uid = db.create_user("alice", "hash").unwrap();
        let doc_id = db
            .insert_queued_document(
                uid,
                "Utility Invoice",
                "invoice.pdf",
                "1.pdf",
                "application/pdf",
                1234,
                "abc123",
            )
            .unwrap();

        assert!(db.document_hash_exists(uid, "abc123").unwrap());

        db.complete_document_processing(
            doc_id,
            "Electric company statement dated January 15, 2026 total due 84.50",
            None,
            Some("2026-01-15"),
            "Monthly electric bill",
            None,
            &["utilities".into(), "finance".into()],
        )
        .unwrap();

        let (results, total) = db.search_documents(uid, "electric", None, 1, 20).unwrap();
        assert_eq!(total, 1);
        assert_eq!(results[0].id, doc_id);
        assert_eq!(results[0].tags.len(), 2);
    }
}
