//! SQLite WAL database with Vietnamese accent-insensitive FTS5 full-text search,
//! safe Phase 1->2 schema migrations, unread tracking, WS cursor KV, and E2EE media queue.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use crate::models::{
    MediaBlobMeta, MessageRecord, RecentEcardItem, RecentMediaItem, StarredMessageItem, StoreStats,
    ThreadRecord,
};

pub struct MessageStore {
    conn: Connection,
}

impl MessageStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA busy_timeout = 10000;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA foreign_keys = ON;",
        )?;
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS threads (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                avatar TEXT,
                is_group INTEGER NOT NULL DEFAULT 0,
                last_preview TEXT NOT NULL DEFAULT '',
                last_ts_ms INTEGER NOT NULL DEFAULT 0,
                unread_count INTEGER NOT NULL DEFAULT 0,
                meta_version TEXT NOT NULL DEFAULT '',
                is_pinned INTEGER NOT NULL DEFAULT 0,
                is_muted INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS messages (
                msg_id TEXT PRIMARY KEY,
                cli_msg_id TEXT,
                thread_id TEXT NOT NULL,
                sender_id TEXT NOT NULL,
                sender_name TEXT NOT NULL,
                is_self INTEGER NOT NULL DEFAULT 0,
                content TEXT NOT NULL,
                content_folded TEXT NOT NULL,
                msg_type TEXT NOT NULL DEFAULT 'webchat',
                media_hash TEXT,
                media_url TEXT,
                media_thumb_url TEXT,
                thumb_hash TEXT,
                media_filename TEXT,
                media_size_bytes INTEGER,
                reactions_json TEXT,
                is_recalled INTEGER NOT NULL DEFAULT 0,
                ts_ms INTEGER NOT NULL,
                synced_remote INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_messages_thread_ts
                ON messages(thread_id, ts_ms DESC);
            CREATE INDEX IF NOT EXISTS idx_messages_unsynced
                ON messages(synced_remote, ts_ms ASC);

            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                msg_id UNINDEXED,
                thread_id UNINDEXED,
                sender_name,
                content_folded,
                tokenize='unicode61'
            );

            CREATE TABLE IF NOT EXISTS media_blobs (
                blake3_hash TEXT PRIMARY KEY,
                orig_filename TEXT NOT NULL,
                mime_type TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                remote_key TEXT,
                tier TEXT NOT NULL DEFAULT 'cold',
                created_ts_ms INTEGER NOT NULL,
                thumb_hash TEXT,
                vault_status TEXT NOT NULL DEFAULT 'pending',
                source_url TEXT,
                retry_count INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS sync_kv (
                k TEXT PRIMARY KEY,
                v TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS pulled_deltas (
                delta_key TEXT PRIMARY KEY,
                pulled_ts_ms INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS import_checkpoints (
                rel_path TEXT PRIMARY KEY,
                size_bytes INTEGER NOT NULL,
                mtime_sec INTEGER NOT NULL,
                blake3_hash TEXT NOT NULL,
                imported_ts_ms INTEGER NOT NULL
            );",
        )?;

        // Idempotent upgrades for existing Phase 1/2 databases
        self.ensure_column("threads", "meta_version", "TEXT NOT NULL DEFAULT ''")?;
        self.ensure_column("threads", "is_pinned", "INTEGER NOT NULL DEFAULT 0")?;
        self.ensure_column("threads", "is_muted", "INTEGER NOT NULL DEFAULT 0")?;
        self.ensure_column("threads", "dob_md", "TEXT NOT NULL DEFAULT ''")?;
        self.ensure_column("messages", "cli_msg_id", "TEXT")?;
        self.ensure_column("messages", "media_thumb_url", "TEXT")?;
        self.ensure_column("messages", "thumb_hash", "TEXT")?;
        self.ensure_column("messages", "media_filename", "TEXT")?;
        self.ensure_column("messages", "media_size_bytes", "INTEGER")?;
        self.ensure_column("messages", "reactions_json", "TEXT")?;
        self.ensure_column("messages", "is_recalled", "INTEGER NOT NULL DEFAULT 0")?;
        self.ensure_column("messages", "is_starred", "INTEGER NOT NULL DEFAULT 0")?;
        self.ensure_column("media_blobs", "thumb_hash", "TEXT")?;
        self.ensure_column("media_blobs", "vault_status", "TEXT NOT NULL DEFAULT 'pending'")?;
        self.ensure_column("media_blobs", "source_url", "TEXT")?;
        self.ensure_column("media_blobs", "retry_count", "INTEGER NOT NULL DEFAULT 0")?;

        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_messages_sender_id
                ON messages(sender_id);
             CREATE INDEX IF NOT EXISTS idx_messages_starred
                ON messages(is_starred, ts_ms DESC) WHERE is_starred = 1;
             CREATE INDEX IF NOT EXISTS idx_media_blobs_vault_status
                ON media_blobs(vault_status, retry_count, created_ts_ms ASC);
             UPDATE messages
                SET content = '📊 [Bình chọn nhóm]'
                WHERE msg_type = 'group.poll' AND content = '[Đa phương tiện]';
             UPDATE threads
                SET last_preview = '📊 [Bình chọn nhóm]'
                WHERE last_preview = '[Đa phương tiện]';",
        )?;
        self.heal_duplicate_local_media()?;
        Ok(())
    }

    /// Fast O(k log N) startup cleanup of any stale `local_*` placeholder rows that
    /// already have a matching real server message. Uses the PRIMARY KEY B-tree range
    /// scan (`'local_' <= msg_id < 'local`'`) and `idx_messages_thread_ts` so startup
    /// stays under ~1ms even with 100,000+ stored messages.
    fn heal_duplicate_local_media(&self) -> Result<()> {
        type LocalMediaRow = (
            String,
            Option<String>,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        );
        let locals: Vec<LocalMediaRow> = {
            let mut stmt = self.conn.prepare(
                "SELECT msg_id, cli_msg_id, thread_id, msg_type, media_hash, thumb_hash, media_url, media_thumb_url, ts_ms
                 FROM messages
                 WHERE msg_id >= 'local_' AND msg_id < 'local`'
                 LIMIT 500",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })?;
            rows.filter_map(Result::ok).collect()
        };

        if locals.is_empty() {
            return Ok(());
        }

        for (local_id, cli_id, tid, mtype, mh, th, murl, mturl, ts) in locals {
            let real_id: Option<String> = self
                .conn
                .query_row(
                    "SELECT msg_id FROM messages
                     WHERE thread_id = ?1
                       AND ts_ms BETWEEN ?2 AND ?3
                       AND NOT (msg_id >= 'local_' AND msg_id < 'local`')
                       AND msg_type = ?4
                       AND (
                           (?5 IS NOT NULL AND cli_msg_id = ?5)
                           OR (?6 IS NOT NULL AND media_url = ?6)
                           OR (?7 IS NOT NULL AND media_thumb_url = ?7)
                       )
                     LIMIT 1",
                    params![
                        tid,
                        ts.saturating_sub(120_000),
                        ts.saturating_add(120_000),
                        mtype,
                        cli_id,
                        murl,
                        mturl
                    ],
                    |r| r.get(0),
                )
                .optional()?;

            if let Some(rid) = real_id {
                if mh.is_some() || th.is_some() {
                    let _ = self.conn.execute(
                        "UPDATE messages
                         SET media_hash = COALESCE(media_hash, ?2),
                             thumb_hash = COALESCE(thumb_hash, ?3)
                         WHERE msg_id = ?1",
                        params![rid, mh, th],
                    );
                }
                let _ = self
                    .conn
                    .execute("DELETE FROM messages_fts WHERE msg_id = ?1", params![local_id]);
                let _ = self
                    .conn
                    .execute("DELETE FROM messages WHERE msg_id = ?1", params![local_id]);
            }
        }
        Ok(())
    }

    fn ensure_column(&self, table: &str, column: &str, definition: &str) -> Result<()> {
        let mut stmt = self.conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let exists = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(Result::ok)
            .any(|name| name == column);
        if !exists {
            self.conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
                [],
            )?;
        }
        Ok(())
    }

    pub fn upsert_thread(&self, t: &ThreadRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO threads (id, name, avatar, is_group, last_preview, last_ts_ms, unread_count, meta_version, dob_md)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                name = CASE WHEN excluded.name != '' THEN excluded.name ELSE threads.name END,
                avatar = COALESCE(excluded.avatar, threads.avatar),
                is_group = CASE WHEN excluded.is_group != 0 THEN 1 ELSE threads.is_group END,
                last_preview = CASE WHEN excluded.last_ts_ms >= threads.last_ts_ms AND excluded.last_preview != '' THEN excluded.last_preview ELSE threads.last_preview END,
                last_ts_ms = MAX(threads.last_ts_ms, excluded.last_ts_ms),
                unread_count = MAX(threads.unread_count, excluded.unread_count),
                meta_version = CASE WHEN excluded.meta_version != '' THEN excluded.meta_version ELSE threads.meta_version END,
                dob_md = CASE WHEN excluded.dob_md != '' THEN excluded.dob_md ELSE threads.dob_md END",
            params![
                t.id,
                t.name,
                t.avatar,
                t.is_group as i64,
                t.last_preview,
                t.last_ts_ms,
                t.unread_count,
                t.meta_version,
                t.dob_md
            ],
        )?;
        Ok(())
    }

    pub fn get_thread_by_id(&self, thread_id: &str) -> Result<Option<ThreadRecord>> {
        self.conn
            .query_row(
                "SELECT id, name, avatar, is_group, last_preview, last_ts_ms, unread_count, meta_version, is_pinned, is_muted, dob_md
                 FROM threads WHERE id = ?1",
                params![thread_id],
                |r| {
                    Ok(ThreadRecord {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        avatar: r.get(2)?,
                        is_group: r.get::<_, i64>(3)? != 0,
                        last_preview: r.get(4)?,
                        last_ts_ms: r.get(5)?,
                        unread_count: r.get(6)?,
                        meta_version: r.get(7)?,
                        is_pinned: r.get::<_, i64>(8)? != 0,
                        is_muted: r.get::<_, i64>(9)? != 0,
                        dob_md: r.get(10)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_threads(&self, limit: usize) -> Result<Vec<ThreadRecord>> {
        self.list_threads_including(limit, None)
    }

    /// List top `limit` threads ordered by pin & recency, guaranteeing that `must_include_id`
    /// (e.g., My Documents / `send2me_id`) is included when it exists in the DB even if >`limit`.
    pub fn list_threads_including(
        &self,
        limit: usize,
        must_include_id: Option<&str>,
    ) -> Result<Vec<ThreadRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, avatar, is_group, last_preview, last_ts_ms, unread_count, meta_version, is_pinned, is_muted, dob_md
             FROM threads
             ORDER BY is_pinned DESC, last_ts_ms DESC, name COLLATE NOCASE ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(ThreadRecord {
                id: r.get(0)?,
                name: r.get(1)?,
                avatar: r.get(2)?,
                is_group: r.get::<_, i64>(3)? != 0,
                last_preview: r.get(4)?,
                last_ts_ms: r.get(5)?,
                unread_count: r.get(6)?,
                meta_version: r.get(7)?,
                is_pinned: r.get::<_, i64>(8)? != 0,
                is_muted: r.get::<_, i64>(9)? != 0,
                dob_md: r.get(10)?,
            })
        })?;
        let mut out: Vec<ThreadRecord> = rows.filter_map(Result::ok).collect();
        if let Some(req_id) = must_include_id.map(str::trim).filter(|s| !s.is_empty()) {
            if !out.iter().any(|t| t.id == req_id) {
                if let Some(extra) = self.get_thread_by_id(req_id)? {
                    out.push(extra);
                }
            }
        }
        Ok(out)
    }

    pub fn set_thread_pinned(&self, thread_id: &str, pinned: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE threads SET is_pinned = ?2 WHERE id = ?1",
            params![thread_id, pinned as i64],
        )?;
        Ok(())
    }

    pub fn set_thread_muted(&self, thread_id: &str, muted: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE threads SET is_muted = ?2 WHERE id = ?1",
            params![thread_id, muted as i64],
        )?;
        Ok(())
    }

    pub fn is_thread_muted(&self, thread_id: &str) -> Result<bool> {
        let muted: Option<i64> = self
            .conn
            .query_row(
                "SELECT is_muted FROM threads WHERE id = ?1",
                params![thread_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(muted.unwrap_or(0) != 0)
    }

    /// Fetch media & link messages belonging to a thread (for Right Info Drawer gallery).
    pub fn list_thread_media(&self, thread_id: &str, limit: usize) -> Result<Vec<MessageRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT msg_id, cli_msg_id, thread_id, sender_id, sender_name, is_self, content, msg_type,
                    media_hash, media_url, media_thumb_url, thumb_hash, media_filename, media_size_bytes,
                    reactions_json, is_recalled, ts_ms, synced_remote
             FROM messages
             WHERE thread_id = ?1
               AND (
                    media_url IS NOT NULL
                    OR media_hash IS NOT NULL
                    OR thumb_hash IS NOT NULL
                    OR content LIKE '%http://%'
                    OR content LIKE '%https://%'
               )
             ORDER BY ts_ms DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![thread_id, limit as i64], map_message_row)?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn get_group_versions(&self) -> Result<HashMap<String, String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, meta_version FROM threads WHERE is_group = 1")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = HashMap::new();
        for pair in rows.flatten() {
            out.insert(pair.0, pair.1);
        }
        Ok(out)
    }

    /// Like `get_group_versions`, but omits groups whose `avatar` is missing so
    /// `sync_changed_groups` automatically re-fetches their avatar on sync.
    pub fn get_group_versions_with_avatar(&self) -> Result<HashMap<String, String>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, meta_version FROM threads
             WHERE is_group = 1 AND avatar IS NOT NULL AND avatar != ''",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = HashMap::new();
        for pair in rows.flatten() {
            out.insert(pair.0, pair.1);
        }
        Ok(out)
    }

    /// Return up to `limit` numeric user IDs (1-1 threads and recent group senders)
    /// that currently have no avatar URL stored in `threads`, so we can backfill via `getprofiles/v2`.
    pub fn list_missing_avatar_uids(
        &self,
        exclude_uids: &[&str],
        limit: usize,
    ) -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        let push_valid = |out: &mut Vec<String>, uid: String| {
            let trimmed = uid.trim();
            if trimmed.is_empty()
                || trimmed == "0"
                || !trimmed.bytes().all(|b| b.is_ascii_digit())
                || exclude_uids.contains(&trimmed)
                || out.iter().any(|x| x == trimmed)
            {
                return;
            }
            out.push(trimmed.to_string());
        };

        // 1. Active 1-1 threads missing avatar
        let mut stmt1 = self.conn.prepare(
            "SELECT id FROM threads
             WHERE is_group = 0 AND (avatar IS NULL OR avatar = '')
             ORDER BY last_ts_ms DESC
             LIMIT ?1",
        )?;
        for id in stmt1
            .query_map(params![limit as i64], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
        {
            push_valid(&mut out, id);
            if out.len() >= limit {
                return Ok(out);
            }
        }

        // 2. Recent non-self message senders (e.g. group members) not in threads or missing avatar
        let remaining = limit.saturating_sub(out.len());
        if remaining > 0 {
            let mut stmt2 = self.conn.prepare(
                "SELECT m.sender_id
                 FROM messages m
                 LEFT JOIN threads t ON t.id = m.sender_id
                 WHERE m.is_self = 0
                   AND m.sender_id != ''
                   AND (t.id IS NULL OR t.avatar IS NULL OR t.avatar = '')
                 GROUP BY m.sender_id
                 ORDER BY MAX(m.ts_ms) DESC
                 LIMIT ?1",
            )?;
            for id in stmt2
                .query_map(params![remaining as i64], |r| r.get::<_, String>(0))?
                .filter_map(Result::ok)
            {
                push_valid(&mut out, id);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// List all stored friends and groups (up to `limit`) ordered alphabetically for the Contacts directory.
    pub fn list_all_contacts(&self, limit: usize) -> Result<Vec<ThreadRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, avatar, is_group, last_preview, last_ts_ms, unread_count, meta_version, is_pinned, is_muted, dob_md
             FROM threads
             ORDER BY is_group ASC, name COLLATE NOCASE ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(ThreadRecord {
                id: r.get(0)?,
                name: r.get(1)?,
                avatar: r.get(2)?,
                is_group: r.get::<_, i64>(3)? != 0,
                last_preview: r.get(4)?,
                last_ts_ms: r.get(5)?,
                unread_count: r.get(6)?,
                meta_version: r.get(7)?,
                is_pinned: r.get::<_, i64>(8)? != 0,
                is_muted: r.get::<_, i64>(9)? != 0,
                dob_md: r.get(10)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn mark_thread_read(&self, thread_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE threads SET unread_count = 0 WHERE id = ?1",
            params![thread_id],
        )?;
        Ok(())
    }

    pub fn mark_thread_unread(&self, thread_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE threads SET unread_count = MAX(unread_count, 1) WHERE id = ?1",
            params![thread_id],
        )?;
        Ok(())
    }

    pub fn set_message_starred(&self, msg_id: &str, starred: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET is_starred = ?2 WHERE msg_id = ?1",
            params![msg_id, starred as i64],
        )?;
        Ok(())
    }

    pub fn list_starred_messages(&self, limit: usize) -> Result<Vec<StarredMessageItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.msg_id, m.thread_id, COALESCE(t.name, m.thread_id),
                    m.sender_name, m.content, m.ts_ms
             FROM messages m
             LEFT JOIN threads t ON t.id = m.thread_id
             WHERE m.is_starred = 1 AND m.is_recalled = 0
             ORDER BY m.ts_ms DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(StarredMessageItem {
                msg_id: r.get(0)?,
                thread_id: r.get(1)?,
                thread_name: r.get(2)?,
                sender_name: r.get(3)?,
                content: r.get(4)?,
                ts_ms: r.get(5)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn total_unread_count(&self) -> Result<i64> {
        let total: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(unread_count), 0) FROM threads",
            [],
            |r| r.get(0),
        )?;
        Ok(total)
    }

    /// Insert or ignore a message (backward-compatible helper; defaults to `is_group = false, increment_unread = false`).
    pub fn insert_message(&self, m: &MessageRecord) -> Result<bool> {
        self.insert_message_with_options(m, false, false)
    }

/// Format a clean sidebar preview line with sender prefix (Zalo PC style):
/// - Own messages (1-1 & group): `Bạn: <body...>`
/// - Group messages from others: `<Tên>: <body...>`
/// - Incoming 1-1 messages: `<body...>`
///
/// Also strips verbose quote headers (`↪ ... \n`) so the actual reply text shows first.
pub fn format_sidebar_preview(
    sender_name: &str,
    is_self: bool,
    is_group: bool,
    raw_content: &str,
) -> String {
    // Strip leading quote header line (`↪ Name: "..."\n`) so preview shows the actual reply
    let body_src = if raw_content.starts_with("↪ ") {
        raw_content
            .split_once('\n')
            .map(|(_, rest)| rest.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(raw_content)
    } else {
        raw_content
    };
    let one_line: String = body_src
        .chars()
        .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
        .collect();
    let trimmed = one_line.trim();
    let body = match trimmed {
        "" => "[Tin nhắn]",
        "[Hình ảnh]" => "📷 Hình ảnh",
        "[Tệp đính kèm]" => "📎 Tệp đính kèm",
        "[Sticker]" => "Sticker",
        "[Tin nhắn thoại]" => "🎤 Tin nhắn thoại",
        "[Video]" => "🎬 Video",
        other => other,
    };

    if is_self {
        format!("Bạn: {body}")
    } else if is_group {
        let name = sender_name.trim();
        let looks_like_raw_id = name.is_empty()
            || name.bytes().all(|b| b.is_ascii_digit())
            || (name.len() >= 20
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()));
        if looks_like_raw_id {
            body.to_string()
        } else {
            let short_name: String = name.chars().take(18).collect();
            format!("{short_name}: {body}")
        }
    } else {
        body.to_string()
    }
}

    /// Insert or ignore a message, index Vietnamese-folded text in FTS5,
    /// and update thread metadata (`is_group`, `last_preview`, `unread_count`).
    ///
    /// Automatically deduplicates optimistic `local_*` outbound placeholders against
    /// real Zalo server echoes (regardless of arrival order) while preserving local
    /// `media_hash` and `thumb_hash`.
    pub fn insert_message_with_options(
        &self,
        m: &MessageRecord,
        is_group: bool,
        increment_unread: bool,
    ) -> Result<bool> {
        let mut effective_media_hash = m.media_hash.clone();
        let mut effective_thumb_hash = m.thumb_hash.clone();

        if m.is_self {
            if m.msg_id.starts_with("local_") {
                // Case A: WS server echo already arrived before local placeholder -> merge hashes & skip duplicate!
                let existing_real: Option<String> = self
                    .conn
                    .query_row(
                        "SELECT msg_id FROM messages
                         WHERE thread_id = ?1
                           AND ts_ms BETWEEN ?2 AND ?3
                           AND NOT (msg_id >= 'local_' AND msg_id < 'local`')
                           AND msg_type = ?4
                           AND (
                               (?5 IS NOT NULL AND cli_msg_id = ?5)
                               OR (?6 IS NOT NULL AND media_url = ?6)
                               OR (?7 IS NOT NULL AND media_thumb_url = ?7)
                           )
                         LIMIT 1",
                        params![
                            m.thread_id,
                            m.ts_ms.saturating_sub(120_000),
                            m.ts_ms.saturating_add(120_000),
                            m.msg_type,
                            m.cli_msg_id,
                            m.media_url,
                            m.media_thumb_url
                        ],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(real_id) = existing_real {
                    let _ = self.conn.execute(
                        "UPDATE messages
                         SET media_hash = COALESCE(media_hash, ?2),
                             thumb_hash = COALESCE(thumb_hash, ?3),
                             media_filename = COALESCE(media_filename, ?4),
                             media_size_bytes = COALESCE(media_size_bytes, ?5)
                         WHERE msg_id = ?1",
                        params![
                            real_id,
                            m.media_hash,
                            m.thumb_hash,
                            m.media_filename,
                            m.media_size_bytes
                        ],
                    );
                    return Ok(false);
                }
            } else {
                // Case B: Real server echo arrived after local_* placeholder -> upgrade in place!
                let local_dup: Option<(String, Option<String>, Option<String>)> = self
                    .conn
                    .query_row(
                        "SELECT msg_id, media_hash, thumb_hash FROM messages
                         WHERE thread_id = ?1
                           AND ts_ms BETWEEN ?2 AND ?3
                           AND msg_id >= 'local_' AND msg_id < 'local`'
                           AND msg_type = ?4
                           AND (
                               (?5 IS NOT NULL AND cli_msg_id = ?5)
                               OR (?6 IS NOT NULL AND media_url = ?6)
                               OR (?7 IS NOT NULL AND media_thumb_url = ?7)
                           )
                         LIMIT 1",
                        params![
                            m.thread_id,
                            m.ts_ms.saturating_sub(120_000),
                            m.ts_ms.saturating_add(120_000),
                            m.msg_type,
                            m.cli_msg_id,
                            m.media_url,
                            m.media_thumb_url
                        ],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                if let Some((local_id, l_mh, l_th)) = local_dup {
                    if effective_media_hash.is_none() {
                        effective_media_hash = l_mh;
                    }
                    if effective_thumb_hash.is_none() {
                        effective_thumb_hash = l_th;
                    }
                    let _ = self
                        .conn
                        .execute("DELETE FROM messages_fts WHERE msg_id = ?1", params![local_id]);
                    let _ = self
                        .conn
                        .execute("DELETE FROM messages WHERE msg_id = ?1", params![local_id]);
                }
            }
        }

        let folded = fold_vietnamese(&m.content);
        let sender_folded = fold_vietnamese(&m.sender_name);
        let changed = self.conn.execute(
            "INSERT OR IGNORE INTO messages
                (msg_id, cli_msg_id, thread_id, sender_id, sender_name, is_self, content, content_folded,
                 msg_type, media_hash, media_url, media_thumb_url, thumb_hash, media_filename,
                 media_size_bytes, reactions_json, is_recalled, ts_ms, synced_remote)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            params![
                m.msg_id,
                m.cli_msg_id,
                m.thread_id,
                m.sender_id,
                m.sender_name,
                m.is_self as i64,
                m.content,
                folded,
                m.msg_type,
                effective_media_hash,
                m.media_url,
                m.media_thumb_url,
                effective_thumb_hash,
                m.media_filename,
                m.media_size_bytes,
                m.reactions_json,
                m.is_recalled as i64,
                m.ts_ms,
                m.synced_remote as i64
            ],
        )?;

        // If exact same msg_id already existed (e.g. SendImage returned real msgId and WS echoed same msgId),
        // backfill any missing local hashes cleanly.
        if changed == 0 && (effective_media_hash.is_some() || effective_thumb_hash.is_some()) {
            let _ = self.conn.execute(
                "UPDATE messages
                 SET media_hash = COALESCE(media_hash, ?2),
                     thumb_hash = COALESCE(thumb_hash, ?3)
                 WHERE msg_id = ?1",
                params![m.msg_id, effective_media_hash, effective_thumb_hash],
            );
        }

        if changed > 0 {
            self.conn.execute(
                "INSERT INTO messages_fts (msg_id, thread_id, sender_name, content_folded)
                 VALUES (?1, ?2, ?3, ?4)",
                params![m.msg_id, m.thread_id, sender_folded, folded],
            )?;
            let unread_delta: i64 = if increment_unread && !m.is_self { 1 } else { 0 };
            let fallback_name = if is_group {
                format!("Nhóm {}", m.thread_id)
            } else {
                m.sender_name.clone()
            };
            let preview = Self::format_sidebar_preview(
                &m.sender_name,
                m.is_self,
                is_group,
                &m.content,
            );
            self.conn.execute(
                "INSERT INTO threads (id, name, is_group, last_preview, last_ts_ms, unread_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                    is_group = CASE WHEN excluded.is_group != 0 THEN 1 ELSE threads.is_group END,
                    last_preview = CASE WHEN excluded.last_ts_ms >= threads.last_ts_ms THEN excluded.last_preview ELSE threads.last_preview END,
                    last_ts_ms = MAX(threads.last_ts_ms, excluded.last_ts_ms),
                    unread_count = threads.unread_count + ?6",
                params![
                    m.thread_id,
                    fallback_name,
                    is_group as i64,
                    preview,
                    m.ts_ms,
                    unread_delta
                ],
            )?;
        }
        Ok(changed > 0)
    }

    /// Bulk-insert messages inside a single `BEGIN IMMEDIATE ... COMMIT` transaction
    /// using cached prepared statements and deduplicated per-thread metadata updates.
    /// Typically 100-300x faster than individual auto-commit inserts during Phone Sync V2.
    pub fn insert_messages_batch(&self, items: &[(MessageRecord, bool)]) -> Result<usize> {
        if items.is_empty() {
            return Ok(0);
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<usize> {
            let mut stmt_msg = self.conn.prepare_cached(
                "INSERT OR IGNORE INTO messages
                    (msg_id, cli_msg_id, thread_id, sender_id, sender_name, is_self, content, content_folded,
                     msg_type, media_hash, media_url, media_thumb_url, thumb_hash, media_filename,
                     media_size_bytes, reactions_json, is_recalled, ts_ms, synced_remote)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            )?;
            let mut stmt_fts = self.conn.prepare_cached(
                "INSERT INTO messages_fts (msg_id, thread_id, sender_name, content_folded)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut stmt_thread = self.conn.prepare_cached(
                "INSERT INTO threads (id, name, is_group, last_preview, last_ts_ms, unread_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0)
                 ON CONFLICT(id) DO UPDATE SET
                    is_group = CASE WHEN excluded.is_group != 0 THEN 1 ELSE threads.is_group END,
                    last_preview = CASE WHEN excluded.last_ts_ms >= threads.last_ts_ms THEN excluded.last_preview ELSE threads.last_preview END,
                    last_ts_ms = MAX(threads.last_ts_ms, excluded.last_ts_ms)",
            )?;

            let mut inserted = 0usize;
            // Track newest inserted message per thread_id: (is_group, is_self, sender_name, content, ts_ms)
            let mut latest_per_thread: HashMap<&str, (bool, bool, &str, &str, i64)> =
                HashMap::new();

            for (m, is_group) in items {
                let folded = fold_vietnamese(&m.content);
                let changed = stmt_msg.execute(params![
                    m.msg_id,
                    m.cli_msg_id,
                    m.thread_id,
                    m.sender_id,
                    m.sender_name,
                    m.is_self as i64,
                    m.content,
                    folded,
                    m.msg_type,
                    m.media_hash,
                    m.media_url,
                    m.media_thumb_url,
                    m.thumb_hash,
                    m.media_filename,
                    m.media_size_bytes,
                    m.reactions_json,
                    m.is_recalled as i64,
                    m.ts_ms,
                    m.synced_remote as i64
                ])?;

                if changed > 0 {
                    inserted += 1;
                    let sender_folded = fold_vietnamese(&m.sender_name);
                    stmt_fts.execute(params![m.msg_id, m.thread_id, sender_folded, folded])?;

                    let entry = latest_per_thread.entry(m.thread_id.as_str()).or_insert((
                        *is_group,
                        m.is_self,
                        m.sender_name.as_str(),
                        m.content.as_str(),
                        m.ts_ms,
                    ));
                    if *is_group {
                        entry.0 = true;
                    }
                    if m.ts_ms >= entry.4 {
                        entry.1 = m.is_self;
                        entry.2 = m.sender_name.as_str();
                        entry.3 = m.content.as_str();
                        entry.4 = m.ts_ms;
                    }
                }
            }

            for (tid, (is_group, is_self, sender_name, content, ts_ms)) in latest_per_thread {
                let fallback_name = if is_group {
                    format!("Nhóm {tid}")
                } else {
                    sender_name.to_string()
                };
                let preview = Self::format_sidebar_preview(sender_name, is_self, is_group, content);
                stmt_thread.execute(params![
                    tid,
                    fallback_name,
                    is_group as i64,
                    preview,
                    ts_ms
                ])?;
            }
            Ok(inserted)
        })();

        match res {
            Ok(n) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(n)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Return `(message_count, max_ts_ms)` per `thread_id` for fast incremental Phone Sync V2 resume.
    pub fn thread_sync_stats(&self) -> Result<HashMap<String, (usize, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT thread_id, COUNT(*), COALESCE(MAX(ts_ms), 0)
             FROM messages
             GROUP BY thread_id",
        )?;
        let rows = stmt.query_map([], |r| {
            let tid: String = r.get(0)?;
            let cnt: i64 = r.get(1)?;
            let max_ts: i64 = r.get(2)?;
            Ok((tid, (usize::try_from(cnt.max(0)).unwrap_or(0), max_ts)))
        })?;
        let mut out = HashMap::new();
        for pair in rows.flatten() {
            out.insert(pair.0, pair.1);
        }
        Ok(out)
    }

    /// Return distinct unresolved base32 global sender IDs (e.g. `SN0VA6...`) stored in `messages`.
    pub fn list_unresolved_global_senders(&self, limit: usize) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT sender_id
             FROM messages
             WHERE length(sender_id) >= 12
               AND sender_id GLOB '*[A-Za-z]*'
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// Repair previously synced messages that still carry unresolved global `sender_id`s or
    /// mis-aligned `is_self = 0` flags in 1-1 chats, inside a single fast transaction.
    pub fn repair_synced_senders(
        &self,
        own_uid: &str,
        global_to_local: &HashMap<String, String>,
        uid_to_name: &HashMap<String, String>,
    ) -> Result<usize> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<usize> {
            let mut updated = 0usize;

            // 1. Replace every resolved global sender_id with canonical local_uid, `is_self`, and real name
            {
                let mut stmt = self.conn.prepare_cached(
                    "UPDATE messages
                     SET sender_id = ?2,
                         sender_name = CASE WHEN ?3 != '' THEN ?3 ELSE sender_name END,
                         is_self = CASE WHEN ?4 != 0 THEN 1 ELSE is_self END
                     WHERE sender_id = ?1",
                )?;
                for (global_id, local_uid) in global_to_local {
                    let is_me = !own_uid.is_empty() && local_uid == own_uid;
                    let name = if is_me {
                        "Bạn"
                    } else {
                        uid_to_name.get(local_uid).map(String::as_str).unwrap_or("")
                    };
                    updated += stmt.execute(params![
                        global_id,
                        local_uid,
                        name,
                        i64::from(is_me)
                    ])?;
                }
            }

            // 2. Fix any numeric sender_id equal to own_uid still marked is_self = 0
            if !own_uid.is_empty() {
                updated += self.conn.execute(
                    "UPDATE messages
                     SET is_self = 1, sender_name = 'Bạn'
                     WHERE sender_id = ?1 AND (is_self = 0 OR sender_name != 'Bạn')",
                    params![own_uid],
                )?;

                // 3. In 1-1 chats (is_group = 0), any message whose sender_id != thread_id
                //    is guaranteed to be our own sent message (fixes left/right alignment 100%).
                updated += self.conn.execute(
                    "UPDATE messages
                     SET is_self = 1, sender_id = ?1, sender_name = 'Bạn'
                     WHERE is_self = 0
                       AND sender_id != thread_id
                       AND thread_id IN (SELECT id FROM threads WHERE is_group = 0)",
                    params![own_uid],
                )?;
            }

            // 4. Fill real display names ONLY for numeric group senders that actually still
            //    carry raw numeric/global placeholder names (avoiding 1,200+ redundant updates).
            if !uid_to_name.is_empty() {
                let unnamed_uids: Vec<String> = {
                    let mut stmt_find = self.conn.prepare(
                        "SELECT DISTINCT sender_id
                         FROM messages
                         WHERE is_self = 0
                           AND (sender_name = sender_id
                                OR (length(sender_name) >= 20 AND sender_name GLOB '*[A-Z]*'))
                         LIMIT 2000",
                    )?;
                    let rows: Vec<_> = stmt_find
                        .query_map([], |r| r.get::<_, String>(0))?
                        .filter_map(Result::ok)
                        .collect();
                    rows
                };
                if !unnamed_uids.is_empty() {
                    let mut stmt_name = self.conn.prepare_cached(
                        "UPDATE messages
                         SET sender_name = ?2
                         WHERE sender_id = ?1
                           AND is_self = 0
                           AND (sender_name = ?1 OR (length(sender_name) >= 20 AND sender_name GLOB '*[A-Z]*'))",
                    )?;
                    for uid in unnamed_uids {
                        if uid != own_uid {
                            if let Some(name) = uid_to_name.get(&uid) {
                                if !name.is_empty() {
                                    updated += stmt_name.execute(params![uid, name])?;
                                }
                            }
                        }
                    }
                }
            }

            // 5. Refresh sidebar `threads.last_preview` with sender-prefixed format (`Tên: nội dung`)
            //    from each thread's actual latest message.
            let latest_rows: Vec<(String, bool, bool, String, String, i64)> = {
                let mut stmt = self.conn.prepare(
                    "SELECT t.id, t.is_group, m.is_self, m.sender_name, m.content, m.ts_ms
                     FROM threads t
                     JOIN messages m ON m.rowid = (
                         SELECT m2.rowid FROM messages m2
                         WHERE m2.thread_id = t.id
                         ORDER BY m2.ts_ms DESC
                         LIMIT 1
                     )",
                )?;
                let rows: Vec<_> = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)? != 0,
                            r.get::<_, i64>(2)? != 0,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, i64>(5)?,
                        ))
                    })?
                    .filter_map(Result::ok)
                    .collect();
                rows
            };
            {
                let mut upd_prev = self.conn.prepare_cached(
                    "UPDATE threads SET last_preview = ?2, last_ts_ms = MAX(last_ts_ms, ?3) WHERE id = ?1",
                )?;
                for (tid, is_group, is_self, sname, content, ts_ms) in latest_rows {
                    let preview = Self::format_sidebar_preview(&sname, is_self, is_group, &content);
                    upd_prev.execute(params![tid, preview, ts_ms])?;
                }
            }

            Ok(updated)
        })();

        match res {
            Ok(n) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(n)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn attach_media_to_message(
        &self,
        msg_id: &str,
        media_hash: &str,
        thumb_hash: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE messages
             SET media_hash = ?2,
                 thumb_hash = COALESCE(?3, thumb_hash)
             WHERE msg_id = ?1",
            params![msg_id, media_hash, thumb_hash],
        )?;
        Ok(())
    }

    pub fn attach_thumb_only(&self, msg_id: &str, thumb_hash: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET thumb_hash = ?2 WHERE msg_id = ?1",
            params![msg_id, thumb_hash],
        )?;
        Ok(())
    }

    pub fn add_reaction_local(
        &self,
        msg_id: &str,
        reaction_key: &str,
        actor_uid: Option<&str>,
        actor_name: Option<&str>,
    ) -> Result<()> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT reactions_json FROM messages WHERE msg_id = ?1",
                params![msg_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let updated = crate::models::mutate_reactions_json(
            existing.as_deref(),
            reaction_key,
            actor_uid,
            actor_name,
            false,
        );
        self.conn.execute(
            "UPDATE messages SET reactions_json = ?2 WHERE msg_id = ?1",
            params![msg_id, updated],
        )?;
        Ok(())
    }

    /// List recent distinct non-self senders in a group thread for instant `@mention` autocomplete,
    /// ordered by most recently active, enriched with display name & avatar from `threads`.
    pub fn list_group_recent_senders(
        &self,
        thread_id: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, Option<String>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.sender_id,
                    COALESCE(
                        NULLIF(t.name, ''),
                        NULLIF(MAX(m.sender_name), ''),
                        m.sender_id
                    ) AS best_name,
                    t.avatar
             FROM messages m
             LEFT JOIN threads t ON t.id = m.sender_id
             WHERE m.thread_id = ?1
               AND m.is_self = 0
               AND m.sender_id != ''
               AND m.sender_id GLOB '[0-9]*'
             GROUP BY m.sender_id
             ORDER BY MAX(m.ts_ms) DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![thread_id, limit as i64], |r| {
            let uid: String = r.get(0)?;
            let name: String = r.get(1)?;
            let avatar: Option<String> = r.get(2)?;
            Ok((uid, name, avatar))
        })?;
        Ok(rows
            .filter_map(Result::ok)
            .filter(|(uid, _, _)| !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()))
            .collect())
    }

    /// Look up the best known display name for a numeric UID from `threads` or recent `messages`.
    pub fn lookup_sender_display_name(&self, uid: &str) -> Option<String> {
        if uid.trim().is_empty() {
            return None;
        }
        if let Ok(Some(name)) = self
            .conn
            .query_row(
                "SELECT name FROM threads WHERE id = ?1 AND name != '' AND name != ?1 LIMIT 1",
                params![uid],
                |r| r.get::<_, String>(0),
            )
            .optional()
        {
            return Some(name);
        }
        self.conn
            .query_row(
                "SELECT sender_name FROM messages
                 WHERE sender_id = ?1
                   AND is_self = 0
                   AND sender_name != ''
                   AND sender_name != ?1
                   AND NOT (length(sender_name) >= 20 AND sender_name GLOB '*[A-Z]*')
                 ORDER BY ts_ms DESC
                 LIMIT 1",
                params![uid],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Apply a real-time incoming WebSocket reaction to the target message (`msg_id` or `cli_msg_id`).
    ///
    /// - Always updates `reactions_json` on the target message bubble so group/1-1 counts stay accurate.
    /// - ONLY updates `threads.last_preview` when someone reacts to **our own message** (`is_self = 1`),
    ///   never spamming the sidebar when two other group members react to each other's messages.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_incoming_reaction(
        &self,
        thread_id: &str,
        target_msg_id: &str,
        target_cli_msg_id: &str,
        reaction_key: &str,
        actor_uid: Option<&str>,
        actor_name: Option<&str>,
        is_remove: bool,
        preview_text: Option<&str>,
        ts_ms: i64,
    ) -> Result<bool> {
        let found: Option<(String, bool, Option<String>)> = if !target_msg_id.is_empty() {
            self.conn
                .query_row(
                    "SELECT msg_id, is_self, reactions_json FROM messages WHERE msg_id = ?1",
                    params![target_msg_id],
                    |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?)),
                )
                .optional()?
        } else {
            None
        }
        .or_else(|| {
            if target_cli_msg_id.is_empty() {
                None
            } else {
                self.conn
                    .query_row(
                        "SELECT msg_id, is_self, reactions_json FROM messages WHERE thread_id = ?1 AND cli_msg_id = ?2 LIMIT 1",
                        params![thread_id, target_cli_msg_id],
                        |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?)),
                    )
                    .optional()
                    .ok()
                    .flatten()
            }
        });

        let mut changed = false;
        let mut target_is_own_msg = false;
        if let Some((real_msg_id, is_self, existing)) = found {
            target_is_own_msg = is_self;
            let updated = crate::models::mutate_reactions_json(
                existing.as_deref(),
                reaction_key,
                actor_uid,
                actor_name,
                is_remove,
            );
            self.conn.execute(
                "UPDATE messages SET reactions_json = ?2 WHERE msg_id = ?1",
                params![real_msg_id, updated],
            )?;
            changed = true;
        }

        // Only update the sidebar preview when someone reacts to OUR OWN message.
        if target_is_own_msg && !is_remove {
            if let Some(prev) = preview_text {
                if !prev.is_empty() {
                    self.conn.execute(
                        "UPDATE threads
                         SET last_preview = CASE WHEN ?3 >= last_ts_ms THEN ?2 ELSE last_preview END,
                             last_ts_ms = MAX(last_ts_ms, ?3)
                         WHERE id = ?1",
                        params![thread_id, prev, ts_ms],
                    )?;
                    changed = true;
                }
            }
        }
        Ok(changed)
    }

    /// Anti-Recall: mark message as recalled without erasing the archived content.
    pub fn mark_message_recalled(&self, msg_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET is_recalled = 1 WHERE msg_id = ?1 OR cli_msg_id = ?1",
            params![msg_id],
        )?;
        Ok(())
    }

    pub fn delete_message_local(&self, msg_id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM messages WHERE msg_id = ?1", params![msg_id])?;
        self.conn
            .execute("DELETE FROM messages_fts WHERE msg_id = ?1", params![msg_id])?;
        Ok(())
    }

    pub fn get_messages(&self, thread_id: &str, limit: usize) -> Result<Vec<MessageRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT msg_id, cli_msg_id, thread_id, sender_id, sender_name, is_self, content, msg_type,
                    media_hash, media_url, media_thumb_url, thumb_hash, media_filename, media_size_bytes,
                    reactions_json, is_recalled, ts_ms, synced_remote
             FROM messages
             WHERE thread_id = ?1
             ORDER BY ts_ms DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![thread_id, limit as i64], map_message_row)?;
        let mut list: Vec<MessageRecord> = rows.filter_map(Result::ok).collect();
        list.reverse();
        Ok(list)
    }

    pub fn get_messages_before(
        &self,
        thread_id: &str,
        before_ts_ms: i64,
        limit: usize,
    ) -> Result<Vec<MessageRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT msg_id, cli_msg_id, thread_id, sender_id, sender_name, is_self, content, msg_type,
                    media_hash, media_url, media_thumb_url, thumb_hash, media_filename, media_size_bytes,
                    reactions_json, is_recalled, ts_ms, synced_remote
             FROM messages
             WHERE thread_id = ?1 AND ts_ms < ?2
             ORDER BY ts_ms DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![thread_id, before_ts_ms, limit as i64],
            map_message_row,
        )?;
        let mut list: Vec<MessageRecord> = rows.filter_map(Result::ok).collect();
        list.reverse();
        Ok(list)
    }

    pub fn oldest_message_in_thread(&self, thread_id: &str) -> Result<Option<(String, i64)>> {
        self.conn
            .query_row(
                "SELECT msg_id, ts_ms FROM messages WHERE thread_id = ?1 ORDER BY ts_ms ASC LIMIT 1",
                params![thread_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Messages with a remote `media_url` or `media_thumb_url` not yet downloaded into `LruMediaCache`.
    pub fn pending_media_downloads(&self, limit: usize) -> Result<Vec<MessageRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT msg_id, cli_msg_id, thread_id, sender_id, sender_name, is_self, content, msg_type,
                    media_hash, media_url, media_thumb_url, thumb_hash, media_filename, media_size_bytes,
                    reactions_json, is_recalled, ts_ms, synced_remote
             FROM messages
             WHERE (media_url IS NOT NULL AND media_url != '' AND media_hash IS NULL)
                OR (media_thumb_url IS NOT NULL AND media_thumb_url != '' AND thumb_hash IS NULL)
             ORDER BY ts_ms DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], map_message_row)?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// Accent-insensitive Vietnamese FTS5 search across all saved conversations.
    pub fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<MessageRecord>> {
        let folded = fold_vietnamese(query);
        let tokens: Vec<String> = folded
            .split_whitespace()
            .filter(|t| !t.is_empty())
            .map(|t| format!("\"{}\"*", t.replace('"', "")))
            .collect();
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let match_expr = tokens.join(" AND ");
        let mut stmt = self.conn.prepare(
            "SELECT m.msg_id, m.cli_msg_id, m.thread_id, m.sender_id, m.sender_name, m.is_self, m.content,
                    m.msg_type, m.media_hash, m.media_url, m.media_thumb_url, m.thumb_hash, m.media_filename,
                    m.media_size_bytes, m.reactions_json, m.is_recalled, m.ts_ms, m.synced_remote
             FROM messages_fts f
             JOIN messages m ON m.msg_id = f.msg_id
             WHERE messages_fts MATCH ?1
             ORDER BY m.ts_ms DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![match_expr, limit as i64], map_message_row)?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn pending_sync_messages(&self, limit: usize) -> Result<Vec<MessageRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT msg_id, cli_msg_id, thread_id, sender_id, sender_name, is_self, content, msg_type,
                    media_hash, media_url, media_thumb_url, thumb_hash, media_filename, media_size_bytes,
                    reactions_json, is_recalled, ts_ms, synced_remote
             FROM messages
             WHERE synced_remote = 0
             ORDER BY ts_ms ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], map_message_row)?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn mark_messages_synced(&self, msg_ids: &[String]) -> Result<usize> {
        let mut count = 0usize;
        for id in msg_ids {
            count += self.conn.execute(
                "UPDATE messages SET synced_remote = 1 WHERE msg_id = ?1",
                params![id],
            )?;
        }
        Ok(count)
    }

    pub fn record_media_blob(&self, blob: &MediaBlobMeta) -> Result<()> {
        self.conn.execute(
            "INSERT INTO media_blobs
                (blake3_hash, orig_filename, mime_type, size_bytes, remote_key, tier,
                 created_ts_ms, thumb_hash, vault_status, source_url, retry_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(blake3_hash) DO UPDATE SET
                remote_key = COALESCE(excluded.remote_key, media_blobs.remote_key),
                thumb_hash = COALESCE(excluded.thumb_hash, media_blobs.thumb_hash),
                vault_status = CASE WHEN media_blobs.vault_status = 'uploaded' THEN 'uploaded' ELSE excluded.vault_status END",
            params![
                blob.blake3_hash,
                blob.orig_filename,
                blob.mime_type,
                blob.size_bytes,
                blob.remote_key,
                blob.tier,
                blob.created_ts_ms,
                blob.thumb_hash,
                blob.vault_status,
                blob.source_url,
                blob.retry_count
            ],
        )?;
        Ok(())
    }

    pub fn has_media_blob(&self, blake3_hash: &str) -> Result<bool> {
        let exists: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM media_blobs WHERE blake3_hash = ?1)",
            params![blake3_hash],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    pub fn get_media_blob(&self, blake3_hash: &str) -> Result<Option<MediaBlobMeta>> {
        self.conn
            .query_row(
                "SELECT blake3_hash, orig_filename, mime_type, size_bytes, remote_key, tier,
                        created_ts_ms, thumb_hash, vault_status, source_url, retry_count
                 FROM media_blobs WHERE blake3_hash = ?1",
                params![blake3_hash],
                map_media_blob_row,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn pending_vault_media(&self, limit: usize) -> Result<Vec<MediaBlobMeta>> {
        let mut stmt = self.conn.prepare(
            "SELECT blake3_hash, orig_filename, mime_type, size_bytes, remote_key, tier,
                    created_ts_ms, thumb_hash, vault_status, source_url, retry_count
             FROM media_blobs
             WHERE vault_status = 'pending' AND retry_count < 5
             ORDER BY created_ts_ms ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], map_media_blob_row)?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn mark_media_vault_uploaded(&self, blake3_hash: &str, remote_key: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE media_blobs
             SET vault_status = 'uploaded', remote_key = ?2
             WHERE blake3_hash = ?1",
            params![blake3_hash, remote_key],
        )?;
        Ok(())
    }

    pub fn mark_media_vault_failed(&self, blake3_hash: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE media_blobs
             SET retry_count = retry_count + 1,
                 vault_status = CASE WHEN retry_count + 1 >= 5 THEN 'failed' ELSE 'pending' END
             WHERE blake3_hash = ?1",
            params![blake3_hash],
        )?;
        Ok(())
    }

    pub fn get_kv(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT v FROM sync_kv WHERE k = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_kv(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sync_kv (k, v) VALUES (?1, ?2)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn has_pulled_delta(&self, delta_key: &str) -> Result<bool> {
        let exists: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pulled_deltas WHERE delta_key = ?1)",
            params![delta_key],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    pub fn mark_pulled_delta(&self, delta_key: &str, ts_ms: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO pulled_deltas (delta_key, pulled_ts_ms) VALUES (?1, ?2)",
            params![delta_key, ts_ms],
        )?;
        Ok(())
    }

    pub fn is_import_checkpoint_current(
        &self,
        rel_path: &str,
        size_bytes: i64,
        mtime_sec: i64,
    ) -> Result<bool> {
        let matched: i64 = self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM import_checkpoints
                WHERE rel_path = ?1 AND size_bytes = ?2 AND mtime_sec = ?3
            )",
            params![rel_path, size_bytes, mtime_sec],
            |r| r.get(0),
        )?;
        Ok(matched != 0)
    }

    pub fn save_import_checkpoint(
        &self,
        rel_path: &str,
        size_bytes: i64,
        mtime_sec: i64,
        blake3_hash: &str,
        imported_ts_ms: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO import_checkpoints
                (rel_path, size_bytes, mtime_sec, blake3_hash, imported_ts_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![rel_path, size_bytes, mtime_sec, blake3_hash, imported_ts_ms],
        )?;
        Ok(())
    }

    pub fn clear_import_checkpoints(&self) -> Result<()> {
        self.conn.execute("DELETE FROM import_checkpoints", [])?;
        Ok(())
    }

    /// Top conversations ranked by total stored messages (for personal Dashboard chart).
    #[allow(clippy::type_complexity)]
    pub fn top_threads_by_message_count(
        &self,
        limit: usize,
    ) -> Result<Vec<(String, String, bool, i64, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.thread_id, COALESCE(t.name, m.thread_id), COALESCE(t.is_group, 0),
                    COUNT(*) AS cnt, MAX(m.ts_ms) AS last_ts
             FROM messages m
             LEFT JOIN threads t ON t.id = m.thread_id
             GROUP BY m.thread_id
             ORDER BY cnt DESC
             LIMIT ?1",
        )?;
        let rows: Vec<_> = stmt
            .query_map(params![limit as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .filter_map(Result::ok)
            .collect();
        Ok(rows)
    }

    /// Count messages received/sent since `since_ts_ms` (e.g. start of today).
    pub fn count_messages_since(&self, since_ts_ms: i64) -> Result<i64> {
        let cnt: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE ts_ms >= ?1",
            params![since_ts_ms],
            |r| r.get(0),
        )?;
        Ok(cnt)
    }

    /// Count messages per local day bucket `[(label, start_ms_inclusive, end_ms_exclusive)]`
    /// using a single indexed scan over `ts_ms`.
    pub fn count_messages_by_day_ranges(
        &self,
        ranges: &[(String, i64, i64)],
    ) -> Result<Vec<(String, i64)>> {
        if ranges.is_empty() {
            return Ok(Vec::new());
        }
        let min_ts = ranges.iter().map(|(_, s, _)| *s).min().unwrap_or(0);
        let max_ts = ranges.iter().map(|(_, _, e)| *e).max().unwrap_or(0);
        let mut stmt = self
            .conn
            .prepare("SELECT ts_ms FROM messages WHERE ts_ms >= ?1 AND ts_ms < ?2")?;
        let mut counts = vec![0i64; ranges.len()];
        let rows = stmt.query_map(params![min_ts, max_ts], |r| r.get::<_, i64>(0))?;
        for ts in rows.filter_map(Result::ok) {
            for (idx, (_, start, end)) in ranges.iter().enumerate() {
                if ts >= *start && ts < *end {
                    counts[idx] += 1;
                    break;
                }
            }
        }
        Ok(ranges
            .iter()
            .zip(counts)
            .map(|((lbl, _, _), cnt)| (lbl.clone(), cnt))
            .collect())
    }

    /// List non-group friends whose birthday (`dob_md`) matches `dd_mm` (e.g. `"25/12"`).
    pub fn list_birthdays_on_md(&self, dd_mm: &str) -> Result<Vec<(String, String, Option<String>)>> {
        if dd_mm.trim().is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, name, avatar
             FROM threads
             WHERE is_group = 0 AND dob_md = ?1
             ORDER BY name COLLATE NOCASE ASC
             LIMIT 12",
        )?;
        let rows = stmt.query_map(params![dd_mm], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// List recent files/photos/videos across all conversations for the Dashboard.
    pub fn list_recent_media_files(&self, limit: usize) -> Result<Vec<RecentMediaItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.msg_id, m.thread_id, COALESCE(t.name, m.thread_id),
                    COALESCE(NULLIF(m.media_filename, ''), NULLIF(m.content, ''), '[Tệp đính kèm]'),
                    m.msg_type, m.thumb_hash, m.ts_ms
             FROM messages m
             LEFT JOIN threads t ON t.id = m.thread_id
             WHERE m.is_recalled = 0
               AND (
                   m.msg_type IN ('share.file', 'chat.photo', 'chat.video.msg', 'chat.gif')
                   OR m.media_filename IS NOT NULL
               )
             ORDER BY m.ts_ms DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(RecentMediaItem {
                msg_id: r.get(0)?,
                thread_id: r.get(1)?,
                thread_name: r.get(2)?,
                filename: r.get(3)?,
                msg_type: r.get(4)?,
                thumb_hash: r.get(5)?,
                ts_ms: r.get(6)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// List recent ecards, birthday cards, and reminders stored locally for the Dashboard.
    pub fn list_recent_ecards(&self, limit: usize) -> Result<Vec<RecentEcardItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.msg_id, m.thread_id, COALESCE(t.name, m.thread_id),
                    m.sender_name, m.content, m.msg_type, m.ts_ms
             FROM messages m
             LEFT JOIN threads t ON t.id = m.thread_id
             WHERE m.is_recalled = 0
               AND (
                   m.msg_type LIKE 'chat.ecard%'
                   OR m.msg_type IN ('chat.birthday', 'chat.reminder')
               )
             ORDER BY m.ts_ms DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(RecentEcardItem {
                msg_id: r.get(0)?,
                thread_id: r.get(1)?,
                thread_name: r.get(2)?,
                sender_name: r.get(3)?,
                content: r.get(4)?,
                msg_type: r.get(5)?,
                ts_ms: r.get(6)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// Return `(uploaded_count, pending_count, uploaded_bytes, pending_bytes)` across `media_blobs`.
    pub fn media_vault_breakdown(&self) -> Result<(i64, i64, i64, i64)> {
        let mut stmt = self.conn.prepare(
            "SELECT vault_status, COUNT(*), COALESCE(SUM(size_bytes), 0)
             FROM media_blobs
             GROUP BY vault_status",
        )?;
        let mut uploaded_cnt = 0i64;
        let mut pending_cnt = 0i64;
        let mut uploaded_bytes = 0i64;
        let mut pending_bytes = 0i64;
        for row in stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .filter_map(Result::ok)
        {
            if row.0 == "uploaded" {
                uploaded_cnt += row.1;
                uploaded_bytes += row.2;
            } else {
                pending_cnt += row.1;
                pending_bytes += row.2;
            }
        }
        Ok((uploaded_cnt, pending_cnt, uploaded_bytes, pending_bytes))
    }

    pub fn stats(&self) -> Result<StoreStats> {
        let total_threads: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))?;
        let total_messages: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
        let unsynced_messages: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE synced_remote = 0",
            [],
            |r| r.get(0),
        )?;
        let total_media_blobs: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM media_blobs", [], |r| r.get(0))?;
        let total_media_bytes: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM media_blobs",
            [],
            |r| r.get(0),
        )?;
        let pending_vault_media: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM media_blobs WHERE vault_status = 'pending'",
            [],
            |r| r.get(0),
        )?;
        let total_unread = self.total_unread_count()?;
        Ok(StoreStats {
            total_threads,
            total_messages,
            unsynced_messages,
            total_media_blobs,
            total_media_bytes,
            pending_vault_media,
            total_unread,
        })
    }
}

fn map_message_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRecord> {
    Ok(MessageRecord {
        msg_id: r.get(0)?,
        cli_msg_id: r.get(1)?,
        thread_id: r.get(2)?,
        sender_id: r.get(3)?,
        sender_name: r.get(4)?,
        is_self: r.get::<_, i64>(5)? != 0,
        content: r.get(6)?,
        msg_type: r.get(7)?,
        media_hash: r.get(8)?,
        media_url: r.get(9)?,
        media_thumb_url: r.get(10)?,
        thumb_hash: r.get(11)?,
        media_filename: r.get(12)?,
        media_size_bytes: r.get(13)?,
        reactions_json: r.get(14)?,
        is_recalled: r.get::<_, i64>(15)? != 0,
        ts_ms: r.get(16)?,
        synced_remote: r.get::<_, i64>(17)? != 0,
    })
}

fn map_media_blob_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MediaBlobMeta> {
    Ok(MediaBlobMeta {
        blake3_hash: r.get(0)?,
        orig_filename: r.get(1)?,
        mime_type: r.get(2)?,
        size_bytes: r.get(3)?,
        remote_key: r.get(4)?,
        tier: r.get(5)?,
        created_ts_ms: r.get(6)?,
        thumb_hash: r.get(7)?,
        vault_status: r.get(8)?,
        source_url: r.get(9)?,
        retry_count: r.get(10)?,
    })
}

/// Fold Vietnamese diacritics & `đ`/`Đ` into lowercase ASCII for fast FTS5 search.
pub fn fold_vietnamese(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let mapped = match ch {
            'à' | 'á' | 'ạ' | 'ả' | 'ã' | 'â' | 'ầ' | 'ấ' | 'ậ' | 'ẩ' | 'ẫ' | 'ă' | 'ằ' | 'ắ'
            | 'ặ' | 'ẳ' | 'ẵ' | 'À' | 'Á' | 'Ạ' | 'Ả' | 'Ã' | 'Â' | 'Ầ' | 'Ấ' | 'Ậ' | 'Ẩ'
            | 'Ẫ' | 'Ă' | 'Ằ' | 'Ắ' | 'Ặ' | 'Ẳ' | 'Ẵ' => 'a',
            'è' | 'é' | 'ẹ' | 'ẻ' | 'ẽ' | 'ê' | 'ề' | 'ế' | 'ệ' | 'ể' | 'ễ' | 'È' | 'É' | 'Ẹ'
            | 'Ẻ' | 'Ẽ' | 'Ê' | 'Ề' | 'Ế' | 'Ệ' | 'Ể' | 'Ễ' => 'e',
            'ì' | 'í' | 'ị' | 'ỉ' | 'ĩ' | 'Ì' | 'Í' | 'Ị' | 'Ỉ' | 'Ĩ' => 'i',
            'ò' | 'ó' | 'ọ' | 'ỏ' | 'õ' | 'ô' | 'ồ' | 'ố' | 'ộ' | 'ổ' | 'ỗ' | 'ơ' | 'ờ' | 'ớ'
            | 'ợ' | 'ở' | 'ỡ' | 'Ò' | 'Ó' | 'Ọ' | 'Ỏ' | 'Õ' | 'Ô' | 'Ồ' | 'Ố' | 'Ộ' | 'Ổ'
            | 'Ỗ' | 'Ơ' | 'Ờ' | 'Ớ' | 'Ợ' | 'Ở' | 'Ỡ' => 'o',
            'ù' | 'ú' | 'ụ' | 'ủ' | 'ũ' | 'ư' | 'ừ' | 'ứ' | 'ự' | 'ử' | 'ữ' | 'Ù' | 'Ú' | 'Ụ'
            | 'Ủ' | 'Ũ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ự' | 'Ử' | 'Ữ' => 'u',
            'ỳ' | 'ý' | 'ỵ' | 'ỷ' | 'ỹ' | 'Ỳ' | 'Ý' | 'Ỵ' | 'Ỷ' | 'Ỹ' => 'y',
            'đ' | 'Đ' => 'd',
            other => {
                for lc in other.to_lowercase() {
                    out.push(lc);
                }
                continue;
            }
        };
        out.push(mapped);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vietnamese_fts5_search_works_without_accents() {
        let store = MessageStore::open_in_memory().expect("open");
        let msg = MessageRecord {
            msg_id: "m1".into(),
            cli_msg_id: None,
            thread_id: "t1".into(),
            sender_id: "u1".into(),
            sender_name: "Nguyễn Văn Đạt".into(),
            is_self: false,
            content: "Đồng bộ tin nhắn Zalo không bị mất ảnh".into(),
            msg_type: "webchat".into(),
            media_hash: None,
            media_url: None,
            media_thumb_url: None,
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: 1_700_000_000_000,
            synced_remote: false,
        };
        assert!(store.insert_message(&msg).expect("insert"));

        let hits = store
            .search_messages("dong bo tin nhan mat anh", 10)
            .expect("search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].msg_id, "m1");
    }

    #[test]
    fn unread_counts_group_flags_and_sync_kv_work() {
        let store = MessageStore::open_in_memory().expect("open");
        store
            .upsert_thread(&ThreadRecord {
                id: "g1".into(),
                name: "Nhóm Dev".into(),
                avatar: None,
                is_group: true,
                last_preview: String::new(),
                last_ts_ms: 0,
                unread_count: 0,
                meta_version: "42".into(),
                is_pinned: false,
                is_muted: false,
                dob_md: String::new(),
            })
            .expect("upsert");

        let m = MessageRecord {
            msg_id: "gm1".into(),
            cli_msg_id: Some("c1".into()),
            thread_id: "g1".into(),
            sender_id: "u2".into(),
            sender_name: "Minh".into(),
            is_self: false,
            content: "Ảnh mới".into(),
            msg_type: "chat.photo".into(),
            media_hash: None,
            media_url: Some("https://f1.zdn.vn/a.jpg".into()),
            media_thumb_url: Some("https://f1.zdn.vn/a_t.jpg".into()),
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: 1_700_000_005_000,
            synced_remote: false,
        };
        assert!(store
            .insert_message_with_options(&m, true, true)
            .expect("insert"));
        assert_eq!(store.total_unread_count().expect("unread"), 1);

        let threads = store.list_threads(10).expect("threads");
        assert_eq!(threads[0].name, "Nhóm Dev");
        assert!(threads[0].is_group);
        assert_eq!(threads[0].unread_count, 1);

        store.mark_thread_read("g1").expect("mark read");
        assert_eq!(store.total_unread_count().expect("unread"), 0);

        let versions = store.get_group_versions().expect("vers");
        assert_eq!(versions.get("g1").map(String::as_str), Some("42"));

        store.set_kv("ws_cursors", r#"{"510:0":123}"#).expect("kv");
        assert_eq!(
            store.get_kv("ws_cursors").expect("get kv").as_deref(),
            Some(r#"{"510:0":123}"#)
        );

        // Pin & Mute + Thread Media gallery
        store
            .upsert_thread(&ThreadRecord {
                id: "u9".into(),
                name: "Người B".into(),
                avatar: None,
                is_group: false,
                last_preview: String::new(),
                last_ts_ms: 9_999_999_999_999,
                unread_count: 0,
                meta_version: String::new(),
                is_pinned: false,
                is_muted: false,
                dob_md: String::new(),
            })
            .expect("upsert u9");
        store.set_thread_pinned("g1", true).expect("pin");
        store.set_thread_muted("g1", true).expect("mute");
        assert!(store.is_thread_muted("g1").expect("is muted"));
        let ordered = store.list_threads(10).expect("ordered");
        assert_eq!(ordered[0].id, "g1");
        assert!(ordered[0].is_pinned);
        assert!(ordered[0].is_muted);
        let media = store.list_thread_media("g1", 20).expect("media");
        assert_eq!(media.len(), 1);
    }

    #[test]
    fn batch_insert_deduplicates_indexes_fts_and_reports_sync_stats() {
        let store = MessageStore::open_in_memory().expect("open");
        let items: Vec<(MessageRecord, bool)> = (1..=5)
            .map(|i| {
                (
                    MessageRecord {
                        msg_id: format!("bm_{i}"),
                        cli_msg_id: None,
                        thread_id: "t_batch".into(),
                        sender_id: "u1".into(),
                        sender_name: "Linh".into(),
                        is_self: false,
                        content: format!("Tin nhắn số {i} đồng bộ"),
                        msg_type: "webchat".into(),
                        media_hash: None,
                        media_url: None,
                        media_thumb_url: None,
                        thumb_hash: None,
                        media_filename: None,
                        media_size_bytes: None,
                        reactions_json: None,
                        is_recalled: false,
                        ts_ms: 1_700_000_000_000 + i * 1000,
                        synced_remote: false,
                    },
                    false,
                )
            })
            .collect();

        assert_eq!(store.insert_messages_batch(&items).expect("batch 1"), 5);
        // Re-inserting same batch must deduplicate to 0
        assert_eq!(store.insert_messages_batch(&items).expect("batch 2"), 0);

        let hits = store.search_messages("so 4 dong bo", 10).expect("fts");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].msg_id, "bm_4");

        let stats = store.thread_sync_stats().expect("stats");
        assert_eq!(stats.get("t_batch"), Some(&(5, 1_700_000_005_000)));
    }

    #[test]
    fn repairs_unresolved_global_senders_and_oneone_self_alignment() {
        let store = MessageStore::open_in_memory().expect("open");
        store
            .upsert_thread(&ThreadRecord {
                id: "7207".into(),
                name: "Em".into(),
                avatar: None,
                is_group: false,
                last_preview: String::new(),
                last_ts_ms: 0,
                unread_count: 0,
                meta_version: String::new(),
                is_pinned: false,
                is_muted: false,
                dob_md: String::new(),
            })
            .expect("thread");

        let my_msg = MessageRecord {
            msg_id: "m_mine".into(),
            cli_msg_id: None,
            thread_id: "7207".into(),
            sender_id: "SN0VA6JC4IHLCRMG672FCBQ8R6HP01G0".into(),
            sender_name: "SN0VA6JC4IHLCRMG672FCBQ8R6HP01G0".into(),
            is_self: false,
            content: "chào em".into(),
            msg_type: "webchat".into(),
            media_hash: None,
            media_url: None,
            media_thumb_url: None,
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: 1_700_000_001_000,
            synced_remote: false,
        };
        let peer_msg = MessageRecord {
            msg_id: "m_peer".into(),
            cli_msg_id: None,
            thread_id: "7207".into(),
            sender_id: "7207".into(),
            sender_name: "Em".into(),
            is_self: false,
            content: "dạ anh".into(),
            msg_type: "webchat".into(),
            media_hash: None,
            media_url: None,
            media_thumb_url: None,
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: 1_700_000_002_000,
            synced_remote: false,
        };
        store
            .insert_messages_batch(&[(my_msg, false), (peer_msg, false)])
            .expect("insert");

        let unresolved = store.list_unresolved_global_senders(50).expect("list");
        assert_eq!(unresolved, vec!["SN0VA6JC4IHLCRMG672FCBQ8R6HP01G0"]);

        let mut g2l = HashMap::new();
        g2l.insert("SN0VA6JC4IHLCRMG672FCBQ8R6HP01G0".into(), "9999".into());
        let fixed = store
            .repair_synced_senders("9999", &g2l, &HashMap::new())
            .expect("repair");
        assert!(fixed >= 1);

        let msgs = store.get_messages("7207", 10).expect("msgs");
        assert!(msgs[0].is_self);
        assert_eq!(msgs[0].sender_id, "9999");
        assert_eq!(msgs[0].sender_name, "Bạn");
        assert!(!msgs[1].is_self);
        assert_eq!(msgs[1].sender_id, "7207");
    }

    #[test]
    fn dashboard_queries_and_my_documents_inclusion_work() {
        let store = MessageStore::open_in_memory().expect("open");
        store
            .upsert_thread(&ThreadRecord {
                id: "my_docs_id".into(),
                name: "My Documents (Cloud của tôi)".into(),
                avatar: None,
                is_group: false,
                last_preview: String::new(),
                last_ts_ms: 0,
                unread_count: 0,
                meta_version: String::new(),
                is_pinned: false,
                is_muted: false,
                dob_md: String::new(),
            })
            .expect("docs");
        store
            .upsert_thread(&ThreadRecord {
                id: "friend_bday".into(),
                name: "Lan".into(),
                avatar: None,
                is_group: false,
                last_preview: "Hi".into(),
                last_ts_ms: 2_000_000,
                unread_count: 0,
                meta_version: String::new(),
                is_pinned: false,
                is_muted: false,
                dob_md: "25/12".into(),
            })
            .expect("bday");
        store
            .upsert_thread(&ThreadRecord {
                id: "friend_other".into(),
                name: "Nam".into(),
                avatar: None,
                is_group: false,
                last_preview: "Hello".into(),
                last_ts_ms: 3_000_000,
                unread_count: 0,
                meta_version: String::new(),
                is_pinned: false,
                is_muted: false,
                dob_md: "01/01".into(),
            })
            .expect("other");

        // Even with limit=2, must_include_id guarantees My Documents is returned
        let list = store
            .list_threads_including(2, Some("my_docs_id"))
            .expect("list");
        assert!(list.iter().any(|t| t.id == "my_docs_id"));

        // Birthday lookup on 25/12
        let bdays = store.list_birthdays_on_md("25/12").expect("bdays");
        assert_eq!(bdays.len(), 1);
        assert_eq!(bdays[0].1, "Lan");

        // 7-day range counter + recent ecards
        let ecard_msg = MessageRecord {
            msg_id: "ec1".into(),
            cli_msg_id: None,
            thread_id: "friend_bday".into(),
            sender_id: "friend_bday".into(),
            sender_name: "Lan".into(),
            is_self: false,
            content: "🎂 Sinh nhật: Chúc mừng!".into(),
            msg_type: "chat.ecard".into(),
            media_hash: None,
            media_url: None,
            media_thumb_url: None,
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: 1_500_000,
            synced_remote: false,
        };
        store
            .insert_message_with_options(&ecard_msg, false, false)
            .expect("insert ecard");

        let counts = store
            .count_messages_by_day_ranges(&[
                ("D1".into(), 0, 1_000_000),
                ("D2".into(), 1_000_000, 2_000_000),
            ])
            .expect("counts");
        assert_eq!(counts, vec![("D1".into(), 0), ("D2".into(), 1)]);

        let ecards = store.list_recent_ecards(5).expect("ecards");
        assert_eq!(ecards.len(), 1);
        assert_eq!(ecards[0].msg_id, "ec1");
    }

    #[test]
    fn deduplicates_local_sent_photo_against_server_ws_echo() {
        let store = MessageStore::open_in_memory().expect("open");
        let local_photo = MessageRecord {
            msg_id: "local_img_1700000100".into(),
            cli_msg_id: Some("1700000100".into()),
            thread_id: "peer1".into(),
            sender_id: "me".into(),
            sender_name: "Bạn".into(),
            is_self: true,
            content: "[Hình ảnh]".into(),
            msg_type: "chat.photo".into(),
            media_hash: Some("hash_orig".into()),
            media_url: Some("https://f1.zdn.vn/hd_1.jpg".into()),
            media_thumb_url: Some("https://f1.zdn.vn/thumb_1.jpg".into()),
            thumb_hash: Some("hash_thumb".into()),
            media_filename: Some("bill.png".into()),
            media_size_bytes: Some(12345),
            reactions_json: None,
            is_recalled: false,
            ts_ms: 1_700_000_100_000,
            synced_remote: false,
        };
        assert!(store
            .insert_message_with_options(&local_photo, false, false)
            .expect("insert local"));

        // Server WS echo arrives 400ms later with real numeric msgId
        let server_echo = MessageRecord {
            msg_id: "7491827364".into(),
            cli_msg_id: Some("1700000100".into()),
            thread_id: "peer1".into(),
            sender_id: "me".into(),
            sender_name: "Bạn".into(),
            is_self: true,
            content: "[Hình ảnh]".into(),
            msg_type: "chat.photo".into(),
            media_hash: None,
            media_url: Some("https://f1.zdn.vn/hd_1.jpg".into()),
            media_thumb_url: Some("https://f1.zdn.vn/thumb_1.jpg".into()),
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: 1_700_000_100_400,
            synced_remote: false,
        };
        assert!(store
            .insert_message_with_options(&server_echo, false, false)
            .expect("insert echo"));

        let msgs = store.get_messages("peer1", 10).expect("msgs");
        assert_eq!(msgs.len(), 1, "Sent photo must NOT duplicate into 2 photos");
        assert_eq!(msgs[0].msg_id, "7491827364");
        assert_eq!(msgs[0].media_hash.as_deref(), Some("hash_orig"));
        assert_eq!(msgs[0].thumb_hash.as_deref(), Some("hash_thumb"));

        // Reverse order: WS echo arrives first, then local placeholder arrives -> still 1 message!
        let echo2 = MessageRecord {
            msg_id: "7491829999".into(),
            cli_msg_id: Some("1700000200".into()),
            thread_id: "peer1".into(),
            sender_id: "me".into(),
            sender_name: "Bạn".into(),
            is_self: true,
            content: "[Hình ảnh]".into(),
            msg_type: "chat.photo".into(),
            media_hash: None,
            media_url: Some("https://f1.zdn.vn/hd_2.jpg".into()),
            media_thumb_url: Some("https://f1.zdn.vn/thumb_2.jpg".into()),
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: 1_700_000_200_000,
            synced_remote: false,
        };
        let local2 = MessageRecord {
            msg_id: "local_img_1700000200".into(),
            cli_msg_id: Some("1700000200".into()),
            media_hash: Some("hash_orig_2".into()),
            thumb_hash: Some("hash_thumb_2".into()),
            ts_ms: 1_700_000_200_300,
            ..echo2.clone()
        };
        assert!(store.insert_message_with_options(&echo2, false, false).expect("echo2"));
        assert!(!store.insert_message_with_options(&local2, false, false).expect("local2 skipped"));
        let msgs2 = store.get_messages("peer1", 10).expect("msgs2");
        assert_eq!(msgs2.len(), 2);
        assert_eq!(msgs2[1].msg_id, "7491829999");
        assert_eq!(msgs2[1].thumb_hash.as_deref(), Some("hash_thumb_2"));
    }

    #[test]
    fn contacts_missing_avatars_mark_unread_and_starred_work() {
        let store = MessageStore::open_in_memory().expect("open");
        store
            .upsert_thread(&ThreadRecord {
                id: "1001".into(),
                name: "An".into(),
                avatar: None,
                is_group: false,
                last_preview: "hi".into(),
                last_ts_ms: 100,
                unread_count: 0,
                meta_version: String::new(),
                is_pinned: false,
                is_muted: false,
                dob_md: "25/12".into(),
            })
            .expect("u1");
        store
            .upsert_thread(&ThreadRecord {
                id: "9001".into(),
                name: "Nhóm Kho".into(),
                avatar: None,
                is_group: true,
                last_preview: String::new(),
                last_ts_ms: 200,
                unread_count: 0,
                meta_version: "5".into(),
                is_pinned: false,
                is_muted: false,
                dob_md: String::new(),
            })
            .expect("g1");

        // Group with missing avatar is omitted from get_group_versions_with_avatar so it re-syncs
        assert!(store.get_group_versions_with_avatar().expect("gv").is_empty());

        let missing = store.list_missing_avatar_uids(&["9999"], 10).expect("miss");
        assert_eq!(missing, vec!["1001"]);

        let contacts = store.list_all_contacts(100).expect("contacts");
        assert_eq!(contacts.len(), 2);
        assert_eq!(contacts[0].name, "An");
        assert_eq!(contacts[1].name, "Nhóm Kho");

        store.mark_thread_unread("1001").expect("mark unread");
        assert_eq!(store.get_thread_by_id("1001").expect("get").unwrap().unread_count, 1);

        let m = MessageRecord {
            msg_id: "m_star".into(),
            cli_msg_id: None,
            thread_id: "1001".into(),
            sender_id: "1001".into(),
            sender_name: "An".into(),
            is_self: false,
            content: "Kiểm hàng về kho".into(),
            msg_type: "webchat".into(),
            media_hash: None,
            media_url: None,
            media_thumb_url: None,
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: 500,
            synced_remote: false,
        };
        store.insert_message_with_options(&m, false, false).expect("ins");
        store.set_message_starred("m_star", true).expect("star");
        let starred = store.list_starred_messages(10).expect("list star");
        assert_eq!(starred.len(), 1);
        assert_eq!(starred[0].msg_id, "m_star");
        assert_eq!(starred[0].thread_name, "An");

        // Group recent senders lookup
        let gm1 = MessageRecord {
            msg_id: "gm1".into(),
            cli_msg_id: None,
            thread_id: "9001".into(),
            sender_id: "1001".into(),
            sender_name: "An".into(),
            is_self: false,
            content: "Chào nhóm".into(),
            msg_type: "webchat".into(),
            media_hash: None,
            media_url: None,
            media_thumb_url: None,
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: 600,
            synced_remote: false,
        };
        let gm2 = MessageRecord {
            msg_id: "gm2".into(),
            cli_msg_id: None,
            thread_id: "9001".into(),
            sender_id: "2002".into(),
            sender_name: "Bình".into(),
            is_self: false,
            content: "Ok nha".into(),
            msg_type: "webchat".into(),
            media_hash: None,
            media_url: None,
            media_thumb_url: None,
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: 700,
            synced_remote: false,
        };
        store.insert_message_with_options(&gm1, true, false).expect("gm1");
        store.insert_message_with_options(&gm2, true, false).expect("gm2");
        let senders = store.list_group_recent_senders("9001", 20).expect("senders");
        assert_eq!(senders.len(), 2);
        assert_eq!(senders[0].0, "2002");
        assert_eq!(senders[0].1, "Bình");
        assert_eq!(senders[1].0, "1001");
        assert_eq!(senders[1].1, "An");
    }

    #[test]
    fn rich_reactions_preserve_legacy_and_track_actors() {
        // Legacy integer format parses cleanly
        let legacy = crate::models::parse_reactions_json(r#"{"heart":2,"like":1}"#);
        assert_eq!(legacy.len(), 2);
        assert_eq!(legacy[0].key, "heart");
        assert_eq!(legacy[0].count, 2);
        assert!(legacy[0].users.is_empty());

        // Upgrading a legacy entry adds the new reactor while preserving total count
        let upgraded = crate::models::mutate_reactions_json(
            Some(r#"{"heart":1}"#),
            "heart",
            Some("u_em"),
            Some("Em"),
            false,
        );
        let parsed = crate::models::parse_reactions_json(&upgraded);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].count, 2);
        assert_eq!(parsed[0].users.len(), 1);
        assert_eq!(parsed[0].users[0].name, "Em");
        assert_eq!(parsed[0].users[0].count, 1);

        // Second tap from same user increments their per-user count; another user appends
        let after_second = crate::models::mutate_reactions_json(
            Some(&upgraded),
            "heart",
            Some("u_em"),
            Some("Em💕"),
            false,
        );
        let after_self = crate::models::mutate_reactions_json(
            Some(&after_second),
            "heart",
            Some("u_me"),
            Some("Bạn"),
            false,
        );
        let p2 = crate::models::parse_reactions_json(&after_self);
        assert_eq!(p2[0].count, 4);
        assert_eq!(p2[0].users.len(), 2);
        assert_eq!(p2[0].users[0].name, "Em💕");
        assert_eq!(p2[0].users[0].count, 2);
        assert_eq!(p2[0].users[1].name, "Bạn");
        assert_eq!(p2[0].users[1].count, 1);

        // Removing decrements cleanly
        let after_rem = crate::models::mutate_reactions_json(
            Some(&after_self),
            "heart",
            Some("u_me"),
            Some("Bạn"),
            true,
        );
        let p3 = crate::models::parse_reactions_json(&after_rem);
        assert_eq!(p3[0].count, 3);
        assert_eq!(p3[0].users.len(), 1);
    }
}
