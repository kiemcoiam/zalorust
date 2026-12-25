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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionUser {
    pub uid: String,
    pub name: String,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionSummary {
    pub key: String,
    pub count: i64,
    #[serde(default)]
    pub users: Vec<ReactionUser>,
}

/// Parse `messages.reactions_json` supporting BOTH:
/// - Legacy integer map: `{"heart": 2, "like": 1}`
/// - Rich actor format: `{"heart": {"count": 2, "users": [{"uid": "123", "name": "An", "count": 2}]}}`
pub fn parse_reactions_json(raw: &str) -> Vec<ReactionSummary> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(map.len());
    for (key, val) in map {
        match val {
            serde_json::Value::Number(n) => {
                let count = n.as_i64().unwrap_or(0);
                if count > 0 {
                    out.push(ReactionSummary {
                        key,
                        count,
                        users: Vec::new(),
                    });
                }
            }
            serde_json::Value::Object(obj) => {
                let users: Vec<ReactionUser> = obj
                    .get("users")
                    .and_then(|u| serde_json::from_value::<Vec<ReactionUser>>(u.clone()).ok())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|u| u.count > 0)
                    .collect();
                let users_sum: i64 = users.iter().map(|u| u.count).sum();
                let count = obj
                    .get("count")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(users_sum)
                    .max(users_sum);
                if count > 0 {
                    out.push(ReactionSummary { key, count, users });
                }
            }
            _ => {}
        }
    }
    // Highest count first, then deterministic key order
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
    out
}

/// Mutate `reactions_json` (add or remove a reaction) while preserving legacy entries
/// and recording who reacted (`actor_uid`, `actor_name`) for hover tooltips.
pub fn mutate_reactions_json(
    existing: Option<&str>,
    reaction_key: &str,
    actor_uid: Option<&str>,
    actor_name: Option<&str>,
    is_remove: bool,
) -> String {
    let mut summaries = existing.map(parse_reactions_json).unwrap_or_default();
    let uid_clean = actor_uid.map(str::trim).unwrap_or("");
    let name_clean = actor_name.map(str::trim).unwrap_or("");

    if let Some(pos) = summaries.iter().position(|s| s.key == reaction_key) {
        let entry = &mut summaries[pos];
        if is_remove {
            entry.count = (entry.count - 1).max(0);
            if !uid_clean.is_empty() || !name_clean.is_empty() {
                if let Some(upos) = entry.users.iter().position(|u| {
                    (!uid_clean.is_empty() && u.uid == uid_clean)
                        || (uid_clean.is_empty()
                            && !name_clean.is_empty()
                            && u.name.eq_ignore_ascii_case(name_clean))
                }) {
                    entry.users[upos].count = (entry.users[upos].count - 1).max(0);
                    if entry.users[upos].count == 0 {
                        entry.users.remove(upos);
                    }
                }
            }
            if entry.count == 0 {
                summaries.remove(pos);
            }
        } else {
            entry.count += 1;
            if !uid_clean.is_empty() || !name_clean.is_empty() {
                if let Some(existing_u) = entry.users.iter_mut().find(|u| {
                    (!uid_clean.is_empty() && u.uid == uid_clean)
                        || (uid_clean.is_empty()
                            && !name_clean.is_empty()
                            && u.name.eq_ignore_ascii_case(name_clean))
                }) {
                    existing_u.count += 1;
                    if !name_clean.is_empty() && name_clean != existing_u.uid {
                        existing_u.name = name_clean.to_string();
                    }
                } else {
                    entry.users.push(ReactionUser {
                        uid: uid_clean.to_string(),
                        name: if !name_clean.is_empty() {
                            name_clean.to_string()
                        } else {
                            uid_clean.to_string()
                        },
                        count: 1,
                    });
                }
            }
        }
    } else if !is_remove {
        let mut users = Vec::new();
        if !uid_clean.is_empty() || !name_clean.is_empty() {
            users.push(ReactionUser {
                uid: uid_clean.to_string(),
                name: if !name_clean.is_empty() {
                    name_clean.to_string()
                } else {
                    uid_clean.to_string()
                },
                count: 1,
            });
        }
        summaries.push(ReactionSummary {
            key: reaction_key.to_string(),
            count: 1,
            users,
        });
    }

    let mut root = serde_json::Map::new();
    for s in summaries {
        if s.count <= 0 {
            continue;
        }
        if s.users.is_empty() {
            root.insert(s.key, serde_json::Value::Number(s.count.into()));
        } else {
            let mut obj = serde_json::Map::new();
            obj.insert("count".to_string(), serde_json::Value::Number(s.count.into()));
            if let Ok(uval) = serde_json::to_value(&s.users) {
                obj.insert("users".to_string(), uval);
            }
            root.insert(s.key, serde_json::Value::Object(obj));
        }
    }
    serde_json::Value::Object(root).to_string()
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
