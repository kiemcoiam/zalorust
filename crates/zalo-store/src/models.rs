use serde::{Deserialize, Serialize};

fn default_vault_status() -> String {
    "pending".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadRecord {
    pub id: String,
    pub name: String,
    pub avatar: Option<String>,
    pub is_group: bool,
    pub last_preview: String,
    pub last_ts_ms: i64,
    pub unread_count: i64,
    #[serde(default)]
    pub meta_version: String,
    #[serde(default)]
    pub is_pinned: bool,
    #[serde(default)]
    pub is_muted: bool,
    #[serde(default)]
    pub dob_md: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentMediaItem {
    pub msg_id: String,
    pub thread_id: String,
    pub thread_name: String,
    pub filename: String,
    pub msg_type: String,
    pub thumb_hash: Option<String>,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentEcardItem {
    pub msg_id: String,
    pub thread_id: String,
    pub thread_name: String,
    pub sender_name: String,
    pub content: String,
    pub msg_type: String,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StarredMessageItem {
    pub msg_id: String,
    pub thread_id: String,
    pub thread_name: String,
    pub sender_name: String,
    pub content: String,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageRecord {
    pub msg_id: String,
    #[serde(default)]
    pub cli_msg_id: Option<String>,
    pub thread_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub is_self: bool,
    pub content: String,
    pub msg_type: String,
    pub media_hash: Option<String>,
    pub media_url: Option<String>,
    #[serde(default)]
    pub media_thumb_url: Option<String>,
    #[serde(default)]
    pub thumb_hash: Option<String>,
    #[serde(default)]
    pub media_filename: Option<String>,
    #[serde(default)]
    pub media_size_bytes: Option<i64>,
    #[serde(default)]
    pub reactions_json: Option<String>,
    #[serde(default)]
    pub is_recalled: bool,
    pub ts_ms: i64,
    pub synced_remote: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaBlobMeta {
    pub blake3_hash: String,
    pub orig_filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub remote_key: Option<String>,
    pub tier: String,
    pub created_ts_ms: i64,
    #[serde(default)]
    pub thumb_hash: Option<String>,
    #[serde(default = "default_vault_status")]
    pub vault_status: String,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub retry_count: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoreStats {
    pub total_threads: i64,
    pub total_messages: i64,
    pub unsynced_messages: i64,
    pub total_media_blobs: i64,
    pub total_media_bytes: i64,
    pub pending_vault_media: i64,
    pub total_unread: i64,
}
