//! Chat REST helpers (friends, send text) and normalized WebSocket/history message extraction.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::session::{obj, value_as_string, Session, SessionError};
use crate::socket::{
    WsEvent, CMD_CTRL_ACTION, CMD_CTRL_PULL_CTRL, CMD_DELIVERED_1_1, CMD_DELIVERED_GROUP,
    CMD_FILE_DONE, CMD_PULL_MSG_GROUP, CMD_PUSH_MSG_GROUP, CMD_SEEN_1_1, CMD_SEEN_GROUP,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeenSyncEvent {
    MarkRead { thread_id: String, is_group: bool },
    MarkUnread { thread_id: String, is_group: bool },
}

#[derive(Debug, Clone)]
pub struct SeenMsgTarget {
    pub msg_id: String,
    pub cli_msg_id: String,
    pub sender_id: String,
    pub msg_type: String,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypingEvent {
    pub thread_id: String,
    pub uid: String,
    pub is_typing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingReactionEvent {
    pub thread_id: String,
    pub is_group: bool,
    pub target_msg_id: String,
    pub target_cli_msg_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub is_self: bool,
    pub reaction_key: String,
    pub emoji: String,
    pub is_remove: bool,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadInfo {
    pub id: String,
    pub name: String,
    pub avatar: Option<String>,
    pub is_group: bool,
    pub last_preview: String,
    pub last_ts_ms: i64,
    #[serde(default)]
    pub meta_version: String,
    #[serde(default)]
    pub dob_md: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuoteRef {
    pub msg_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub text: String,
    pub ts_ms: i64,
}

/// Zalo group mention descriptor (`mentionInfo` entry).
///
/// `pos` and `len` are measured in UTF-16 code units (matching Zalo Web/iOS/Android).
/// For `@All`, `uid` is `"-1"` and `mention_type` is `1`; for an individual member, `mention_type` is `0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentionSpec {
    pub pos: usize,
    pub len: usize,
    pub uid: String,
    #[serde(rename = "type")]
    pub mention_type: u8,
}

impl MentionSpec {
    pub fn user(uid: impl Into<String>, pos: usize, len: usize) -> Self {
        let uid = uid.into();
        let mention_type = if uid == "-1" { 1 } else { 0 };
        Self {
            pos,
            len,
            uid,
            mention_type,
        }
    }

    pub fn all(pos: usize, len: usize) -> Self {
        Self {
            pos,
            len,
            uid: "-1".into(),
            mention_type: 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StickerInfo {
    pub id: i64,
    pub cat_id: i64,
    pub sticker_type: i64,
    pub url: String,
}

/// Standard Zalo reaction descriptors matching Zalo Web/PC `rIcon` & `rType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReactionKind {
    pub key: &'static str,
    pub label: &'static str,
    pub r_icon: &'static str,
    pub r_type: i64,
}

pub const ZALO_REACTIONS: &[ReactionKind] = &[
    ReactionKind { key: "heart", label: "Tim", r_icon: "/-heart", r_type: 5 },
    ReactionKind { key: "like", label: "Thích", r_icon: "/-strong", r_type: 3 },
    ReactionKind { key: "haha", label: "Haha", r_icon: ":>", r_type: 0 },
    ReactionKind { key: "wow", label: "Wow", r_icon: ":o", r_type: 1 },
    ReactionKind { key: "sad", label: "Buồn", r_icon: ":-((", r_type: 2 },
    ReactionKind { key: "angry", label: "Phẫn nộ", r_icon: ":-h", r_type: 4 },
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub msg_id: String,
    #[serde(default)]
    pub cli_msg_id: Option<String>,
    pub thread_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub is_group: bool,
    pub is_self: bool,
    pub content: String,
    pub media_url: Option<String>,
    #[serde(default)]
    pub media_thumb_url: Option<String>,
    #[serde(default)]
    pub media_filename: Option<String>,
    #[serde(default)]
    pub media_size_bytes: Option<i64>,
    #[serde(default)]
    pub media_width: Option<u32>,
    #[serde(default)]
    pub media_height: Option<u32>,
    pub msg_type: String,
    pub ts_ms: i64,
}

impl ChatMessage {
    pub fn is_image(&self) -> bool {
        matches!(self.msg_type.as_str(), "chat.photo" | "chat.gif" | "chat.doodle")
            || self.msg_type.contains("photo")
    }

    pub fn is_file(&self) -> bool {
        self.msg_type == "share.file" || self.msg_type.contains("file")
    }

    pub fn is_video(&self) -> bool {
        self.msg_type == "chat.video.msg" || self.msg_type.contains("video")
    }

    pub fn is_voice(&self) -> bool {
        self.msg_type == "chat.voice" || self.msg_type.contains("voice")
    }
}

/// Fetch friend list via `/api/social/friend/getfriends` on `profile` domain.
pub async fn get_friends(session: &Session) -> Result<Vec<ThreadInfo>> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let body = obj(&[
        ("incInvalid", json!(1)),
        ("page", json!(1)),
        ("count", json!(20000)),
        ("avatar_size", json!(120)),
        ("actiontime", json!(0)),
        ("imei", json!(session.imei)),
    ]);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}/api/social/friend/getfriends?{}&params={enc}",
        session.domains.profile,
        session.common_params()
    );
    let raw = session.get(&url).await?;
    let decrypted = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&decrypted)?;

    let root = decrypted.get("data").unwrap_or(&decrypted);
    if root.is_string() {
        bail!(
            "Không giải mã được danh sách bạn bè (secret_key_len={})",
            session.session_key_bytes().len()
        );
    }
    let items = match root {
        Value::Array(arr) => arr.as_slice(),
        Value::Object(map) => map
            .get("friends")
            .or_else(|| map.get("data"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
        _ => &[],
    };
    tracing::info!(
        "get_friends ({}) parsed {} entries (root_is_null={})",
        session.domains.profile,
        items.len(),
        root.is_null()
    );

    let mut threads: Vec<ThreadInfo> = items
        .iter()
        .filter_map(|item| {
            let id = item
                .get("userId")
                .or_else(|| item.get("uid"))
                .and_then(value_as_string)?;
            let name = item
                .get("displayName")
                .or_else(|| item.get("zaloName"))
                .or_else(|| item.get("username"))
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            let avatar = item
                .get("avatar")
                .or_else(|| item.get("fullAvt"))
                .or_else(|| item.get("avt"))
                .or_else(|| item.get("avatar_240"))
                .or_else(|| item.get("avatar_120"))
                .and_then(Value::as_str)
                .and_then(normalize_avatar_url);
            let dob_md = extract_dob_md(item);
            Some(ThreadInfo {
                id,
                name,
                avatar,
                is_group: false,
                last_preview: String::new(),
                last_ts_ms: 0,
                meta_version: String::new(),
                dob_md,
            })
        })
        .collect();

    if let Some(ref li) = session.login {
        if !li.send2me_id.is_empty() && !threads.iter().any(|t| t.id == li.send2me_id) {
            threads.insert(
                0,
                ThreadInfo {
                    id: li.send2me_id.clone(),
                    name: "My Documents (Cloud của tôi)".into(),
                    avatar: None,
                    is_group: false,
                    last_preview: String::new(),
                    last_ts_ms: 0,
                    meta_version: String::new(),
                    dob_md: String::new(),
                },
            );
        }
    }

    Ok(threads)
}

/// Normalize a Zalo avatar URL: trim whitespace and upgrade legacy `http://` to `https://`.
pub fn normalize_avatar_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        Some(format!("https://{rest}"))
    } else if trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else if trimmed.starts_with("//") {
        Some(format!("https:{trimmed}"))
    } else {
        None
    }
}

/// Batch-fetch user profiles (displayName, avatar, birthday) via `/api/social/friend/getprofiles/v2`
/// to backfill avatars and names for non-friend 1-1 chats and group members.
pub async fn get_user_profiles(session: &Session, uids: &[String]) -> Result<Vec<ThreadInfo>> {
    if !session.is_logged_in() || uids.is_empty() {
        return Ok(Vec::new());
    }
    let mut out: Vec<ThreadInfo> = Vec::new();
    for chunk in uids.chunks(40) {
        session.pacer.wait_batch().await;
        let pversion_map: Vec<String> = chunk.iter().map(|u| format!("{u}_0")).collect();
        let body = obj(&[
            ("phonebook_version", json!(0)),
            ("friend_pversion_map", json!(pversion_map)),
            ("avatar_size", json!(120)),
            ("language", json!("vi")),
            ("show_online_status", json!(0)),
            ("imei", json!(session.imei)),
        ]);
        let Ok(enc) = session.encoded_params(&body) else {
            continue;
        };
        let url = format!(
            "{}/api/social/friend/getprofiles/v2?{}",
            session.domains.profile,
            session.common_params()
        );
        let Ok(raw) = session.post_form(&url, format!("params={enc}")).await else {
            continue;
        };
        let dec = session.maybe_decrypt(raw, session.session_key_bytes());
        if let Some(changed) = dec
            .get("data")
            .and_then(|d| d.get("changed_profiles").or(Some(d)))
            .and_then(Value::as_object)
        {
            for (raw_uid, pval) in changed {
                let clean_uid = raw_uid.split('_').next().unwrap_or(raw_uid).trim();
                if clean_uid.is_empty() || !clean_uid.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let name = pval
                    .get("displayName")
                    .or_else(|| pval.get("zaloName"))
                    .or_else(|| pval.get("username"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("")
                    .to_string();
                let avatar = pval
                    .get("avatar")
                    .or_else(|| pval.get("fullAvt"))
                    .or_else(|| pval.get("avt"))
                    .or_else(|| pval.get("avatar_240"))
                    .or_else(|| pval.get("avatar_120"))
                    .and_then(Value::as_str)
                    .and_then(normalize_avatar_url);
                let dob_md = extract_dob_md(pval);
                if avatar.is_some() || !name.is_empty() || !dob_md.is_empty() {
                    out.push(ThreadInfo {
                        id: clean_uid.to_string(),
                        name,
                        avatar,
                        is_group: false,
                        last_preview: String::new(),
                        last_ts_ms: 0,
                        meta_version: String::new(),
                        dob_md,
                    });
                }
            }
        }
    }
    Ok(out)
}

/// Send a 1-1 text message (`POST /api/message/sms`).
pub async fn send_message(session: &Session, to_id: &str, text: &str) -> Result<Value> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let client_id = now_ms();
    let body = obj(&[
        ("toid", json!(to_id)),
        ("message", json!(text)),
        ("clientId", json!(client_id)),
        ("imei", json!(session.imei)),
    ]);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}/api/message/sms?{}",
        session.domains.chat,
        session.common_params()
    );
    let resp = session.post_form(&url, format!("params={enc}")).await?;
    let dec = session.maybe_decrypt(resp, session.session_key_bytes());
    check_decrypted_error(&dec)?;
    Ok(dec)
}

/// Send a group text message (`POST /api/group/sendmsg`).
pub async fn send_group_message(session: &Session, group_id: &str, text: &str) -> Result<Value> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let client_id = now_ms();
    let body = obj(&[
        ("grid", json!(group_id)),
        ("message", json!(text)),
        ("clientId", json!(client_id)),
        ("imei", json!(session.imei)),
    ]);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}/api/group/sendmsg?{}",
        session.domains.group,
        session.common_params()
    );
    let resp = session.post_form(&url, format!("params={enc}")).await?;
    let dec = session.maybe_decrypt(resp, session.session_key_bytes());
    check_decrypted_error(&dec)?;
    Ok(dec)
}

/// Build the Zalo `/api/group/mention` payload with serialized `mentionInfo` JSON array.
pub fn build_group_mention_payload(
    group_id: &str,
    text: &str,
    mentions: &[MentionSpec],
    client_id: u64,
    imei: &str,
) -> Value {
    let mention_info = serde_json::to_string(mentions).unwrap_or_else(|_| "[]".into());
    obj(&[
        ("grid", json!(group_id)),
        ("message", json!(text)),
        ("mentionInfo", json!(mention_info)),
        ("visibility", json!(0)),
        ("clientId", json!(client_id)),
        ("imei", json!(imei)),
        ("ttl", json!(0)),
    ])
}

/// Send a group message with structured Zalo `@mention` metadata (`POST /api/group/mention`).
///
/// Falls back to standard `send_group_message` when `mentions` is empty or if a non-auth server
/// policy rejects the mention endpoint so the message is still delivered cleanly.
pub async fn send_group_message_with_mentions(
    session: &Session,
    group_id: &str,
    text: &str,
    mentions: &[MentionSpec],
) -> Result<Value> {
    if mentions.is_empty() {
        return send_group_message(session, group_id, text).await;
    }
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let client_id = now_ms();
    let body = build_group_mention_payload(group_id, text, mentions, client_id, &session.imei);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}/api/group/mention?{}",
        session.domains.group,
        session.common_params()
    );
    match session.post_form(&url, format!("params={enc}")).await {
        Ok(resp) => {
            let dec = session.maybe_decrypt(resp, session.session_key_bytes());
            match check_decrypted_error(&dec) {
                Ok(()) => return Ok(dec),
                Err(e) if e.downcast_ref::<SessionError>().is_some() => return Err(e),
                Err(e) => {
                    tracing::warn!(
                        "Group mention endpoint returned error ({e}); falling back to plain sendmsg"
                    );
                }
            }
        }
        Err(e) => {
            tracing::warn!("Group mention HTTP error ({e}); falling back to plain sendmsg");
        }
    }
    send_group_message(session, group_id, text).await
}

/// Build the Zalo quote payload for replying to an existing message.
pub fn build_quote_payload(
    target_id: &str,
    is_group: bool,
    text: &str,
    quote: &QuoteRef,
    client_id: u64,
    imei: &str,
) -> Value {
    build_quote_payload_with_mentions(target_id, is_group, text, quote, &[], client_id, imei)
}

/// Build the Zalo quote payload with optional group `mentionInfo` metadata.
pub fn build_quote_payload_with_mentions(
    target_id: &str,
    is_group: bool,
    text: &str,
    quote: &QuoteRef,
    mentions: &[MentionSpec],
    client_id: u64,
    imei: &str,
) -> Value {
    let target_key = if is_group { "grid" } else { "toid" };
    let mut pairs = vec![
        (target_key, json!(target_id)),
        ("message", json!(text)),
        ("clientId", json!(client_id)),
        ("imei", json!(imei)),
        ("qmsgId", json!(quote.msg_id)),
        ("qmsgCliId", json!(quote.msg_id)),
        ("qmsgType", json!(1)),
        ("qmsgTs", json!(quote.ts_ms)),
        ("qmsg", json!(quote.text)),
        ("qmsgAttach", json!("{}")),
        ("qmsgTTL", json!(0)),
    ];
    if !quote.sender_id.is_empty() {
        pairs.push(("qmsgOwner", json!(quote.sender_id)));
    }
    if is_group && !mentions.is_empty() {
        let mention_info = serde_json::to_string(mentions).unwrap_or_else(|_| "[]".into());
        pairs.push(("mentionInfo", json!(mention_info)));
    }
    obj(&pairs)
}

/// Send a quoted reply message (`/api/message/quote` or `/api/group/quote`),
/// falling back cleanly to a formatted text reply if server rejects the quote reference.
pub async fn send_reply_message(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    text: &str,
    quote: &QuoteRef,
) -> Result<Value> {
    send_reply_message_with_mentions(session, thread_id, is_group, text, quote, &[]).await
}

/// Send a quoted reply message with optional group `@mention` descriptors.
pub async fn send_reply_message_with_mentions(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    text: &str,
    quote: &QuoteRef,
    mentions: &[MentionSpec],
) -> Result<Value> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let client_id = now_ms();
    let body = build_quote_payload_with_mentions(
        thread_id,
        is_group,
        text,
        quote,
        mentions,
        client_id,
        &session.imei,
    );
    let enc = session.encoded_params(&body)?;
    let url = if is_group {
        format!(
            "{}/api/group/quote?{}",
            session.domains.group,
            session.common_params()
        )
    } else {
        format!(
            "{}/api/message/quote?{}",
            session.domains.chat,
            session.common_params()
        )
    };
    match session.post_form(&url, format!("params={enc}")).await {
        Ok(resp) => {
            let dec = session.maybe_decrypt(resp, session.session_key_bytes());
            if check_decrypted_error(&dec).is_ok() {
                return Ok(dec);
            }
        }
        Err(e) => {
            tracing::warn!("Native quote endpoint fallback: {e}");
        }
    }
    let short_q: String = quote.text.chars().take(70).collect();
    let prefix = format!("↪ {}: \"{short_q}\"\n", quote.sender_name);
    let fallback_text = format!("{prefix}{text}");
    if is_group {
        if mentions.is_empty() {
            send_group_message(session, thread_id, &fallback_text).await
        } else {
            let shift = prefix.encode_utf16().count();
            let shifted: Vec<MentionSpec> = mentions
                .iter()
                .map(|m| MentionSpec {
                    pos: m.pos + shift,
                    len: m.len,
                    uid: m.uid.clone(),
                    mention_type: m.mention_type,
                })
                .collect();
            send_group_message_with_mentions(session, thread_id, &fallback_text, &shifted).await
        }
    } else {
        send_message(session, thread_id, &fallback_text).await
    }
}

/// Send a reaction (`/-heart`, `/-strong`, `:>`, etc.) to a 1-1 or group message.
pub async fn send_reaction(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    msg_id: &str,
    cli_msg_id: Option<&str>,
    reaction: &ReactionKind,
) -> Result<Value> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let trimmed_mid = msg_id.trim();
    if trimmed_mid.is_empty() || trimmed_mid.starts_with("local_") {
        bail!("Tin nhắn chưa có mã máy chủ (msgId) để thả cảm xúc");
    }
    let cid = cli_msg_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with("local_"))
        .unwrap_or(trimmed_mid);
    let r_msg = json!([{
        "gMsgID": trimmed_mid.parse::<i64>().unwrap_or(0),
        "cMsgID": cid.parse::<i64>().unwrap_or(0),
        "msgType": 1
    }]);
    let target_key = if is_group { "grid" } else { "toid" };
    let body = obj(&[
        ("react_list", json!([{
            "message": json!({
                "rMsg": r_msg,
                "rIcon": reaction.r_icon,
                "rType": reaction.r_type,
                "source": 6
            }).to_string(),
            "clientId": now_ms()
        }])),
        (target_key, json!(thread_id)),
        ("imei", json!(session.imei)),
    ]);
    let enc = session.encoded_params(&body)?;
    let api_path = if is_group {
        "/api/group/reaction"
    } else {
        "/api/message/reaction"
    };

    // Zalo serves reactions on `zpw_service_map_v3["reaction"]` (typically `reaction-wpa.chat.zalo.me`
    // or `tt-reaction-wpa.chat.zalo.me`). Try primary host first, falling back cleanly on HTTP 404.
    let mut hosts: Vec<&str> = Vec::with_capacity(4);
    let primary = session.domains.reaction.trim_end_matches('/');
    if !primary.is_empty() {
        hosts.push(primary);
    }
    for fallback in [
        "https://reaction-wpa.chat.zalo.me",
        "https://tt-reaction-wpa.chat.zalo.me",
    ] {
        if !hosts.contains(&fallback) {
            hosts.push(fallback);
        }
    }

    let mut last_err: Option<anyhow::Error> = None;
    for host in hosts {
        let url = format!("{host}{api_path}?{}", session.common_params());
        match session.post_form(&url, format!("params={enc}")).await {
            Ok(raw) => {
                let dec = session.maybe_decrypt(raw, session.session_key_bytes());
                check_decrypted_error(&dec)?;
                return Ok(dec);
            }
            Err(e) => {
                let is_404 = e.to_string().contains("404");
                last_err = Some(e);
                if !is_404 {
                    break;
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("Không gửi được cảm xúc lên máy chủ Zalo")))
}

/// Recall / Undo a previously sent message (`/api/message/undo` or `/api/group/undomsg`).
pub async fn undo_message(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    msg_id: &str,
    cli_msg_id: Option<&str>,
) -> Result<Value> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let trimmed_id = msg_id.trim();
    if trimmed_id.is_empty() || trimmed_id.starts_with("local_") {
        bail!("Tin nhắn này chưa có mã máy chủ (msgId) để thu hồi");
    }
    let cid = cli_msg_id
        .filter(|s| !s.trim().is_empty() && *s != "0" && !s.starts_with("local_"))
        .unwrap_or(trimmed_id);
    let (url, body) = if is_group {
        let body = obj(&[
            ("msgId", json!(trimmed_id)),
            ("grid", json!(thread_id)),
            ("clientId", json!(now_ms())),
            ("visibility", json!(0)),
            ("cliMsgIdUndo", json!(cid)),
            ("imei", json!(session.imei)),
        ]);
        let url = format!(
            "{}/api/group/undomsg?{}",
            session.domains.group,
            session.common_params()
        );
        (url, body)
    } else {
        let body = obj(&[
            ("msgId", json!(trimmed_id)),
            ("toid", json!(thread_id)),
            ("clientId", json!(now_ms())),
            ("cliMsgIdUndo", json!(cid)),
            ("imei", json!(session.imei)),
        ]);
        let url = format!(
            "{}/api/message/undo?{}",
            session.domains.chat,
            session.common_params()
        );
        (url, body)
    };
    let enc = session.encoded_params(&body)?;
    let raw = session.post_form(&url, format!("params={enc}")).await?;
    let dec = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&dec)?;
    Ok(dec)
}

/// Delete a message only for the current user (`/api/message/delete` or `/api/group/deletemsg`).
pub async fn delete_message_for_me(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    msg_id: &str,
    cli_msg_id: Option<&str>,
    owner_id: &str,
) -> Result<Value> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let trimmed_id = msg_id.trim();
    if trimmed_id.is_empty() || trimmed_id.starts_with("local_") {
        return Ok(json!({ "error_code": 0, "local_only": true }));
    }
    let now = now_ms();
    let cid = cli_msg_id
        .filter(|s| !s.trim().is_empty() && *s != "0")
        .unwrap_or(trimmed_id);
    let msgs_arr = json!([{
        "cliMsgId": cid,
        "globalMsgId": trimmed_id,
        "ownerId": if owner_id.is_empty() { session.own_uid() } else { owner_id.to_string() },
        "destId": thread_id,
    }]);
    let (url, body) = if is_group {
        let body = obj(&[
            ("grid", json!(thread_id)),
            ("cliMsgId", json!(now)),
            ("msgs", msgs_arr),
            ("onlyMe", json!(1)),
        ]);
        let url = format!(
            "{}/api/group/deletemsg?{}",
            session.domains.group,
            session.common_params()
        );
        (url, body)
    } else {
        let body = obj(&[
            ("toid", json!(thread_id)),
            ("cliMsgId", json!(now)),
            ("msgs", msgs_arr),
            ("onlyMe", json!(1)),
            ("imei", json!(session.imei)),
        ]);
        let url = format!(
            "{}/api/message/delete?{}",
            session.domains.chat,
            session.common_params()
        );
        (url, body)
    };
    let enc = session.encoded_params(&body)?;
    let raw = session.post_form(&url, format!("params={enc}")).await?;
    let dec = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&dec)?;
    Ok(dec)
}

/// Pin a message to the conversation board (`GROUP_BOARD/api/board/topic/createv2` or `FRIEND_BOARD/api/friendboard/create`).
#[allow(clippy::too_many_arguments)]
pub async fn pin_message(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    msg_id: &str,
    cli_msg_id: Option<&str>,
    sender_id: &str,
    sender_name: &str,
    preview_text: &str,
) -> Result<Value> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let short_title: String = preview_text.trim().chars().take(120).collect();
    let title = if short_title.is_empty() {
        "[Tin nhắn]".to_string()
    } else {
        short_title
    };
    let cid = cli_msg_id.unwrap_or(msg_id);
    let params_json = json!({
        "senderUid": if sender_id.is_empty() { session.own_uid() } else { sender_id.to_string() },
        "senderName": sender_name,
        "client_msg_id": cid,
        "global_msg_id": msg_id,
        "msg_type": 1,
        "title": title,
    })
    .to_string();

    if is_group {
        let body = obj(&[
            ("grid", json!(thread_id)),
            ("type", json!(2)),
            ("color", json!(-16777216)),
            ("emoji", json!("")),
            ("startTime", json!(-1)),
            ("duration", json!(-1)),
            ("params", json!(params_json)),
            ("pinAct", json!(1)),
            ("repeat", json!(0)),
            ("imei", json!(session.imei)),
        ]);
        let enc = session.encoded_params(&body)?;
        let url = format!(
            "{}/api/board/topic/createv2?{}",
            crate::endpoints::GROUP_BOARD,
            session.common_params()
        );
        let raw = session.post_form(&url, format!("params={enc}")).await?;
        let dec = session.maybe_decrypt(raw, session.session_key_bytes());
        check_decrypted_error(&dec)?;
        Ok(dec)
    } else {
        let body = obj(&[
            ("conversationId", json!(thread_id)),
            (
                "topic",
                json!({
                    "type": 2,
                    "color": -16777216,
                    "emoji": "",
                    "startTime": -1,
                    "duration": -1,
                    "repeat": 0,
                    "src": -1,
                    "pinAct": 1,
                    "params": params_json,
                }),
            ),
            ("version", json!(0)),
            ("lang", json!("vi")),
        ]);
        let enc = session.encoded_params(&body)?;
        let url = format!(
            "{}/api/friendboard/create?{}&params={enc}",
            crate::endpoints::FRIEND_BOARD,
            session.common_params()
        );
        let raw = session.get(&url).await?;
        let dec = session.maybe_decrypt(raw, session.session_key_bytes());
        check_decrypted_error(&dec)?;
        Ok(dec)
    }
}

/// Extract server `msgId` from a decrypted Zalo send response (`send_message`, `send_group_message`, etc.).
pub fn extract_sent_msg_id(resp: &Value) -> Option<String> {
    let root = resp.get("data").unwrap_or(resp);
    root.get("msgId")
        .or_else(|| root.get("globalMsgId"))
        .or_else(|| root.get("msg_id"))
        .and_then(value_as_string)
        .filter(|s| !s.trim().is_empty() && s != "0")
}

/// Direct public Zalo Sticker WebP/GIF CDN URL (works without `sticker_detail` API call).
pub fn sticker_cdn_url(sticker_id: i64) -> String {
    format!("https://api.zaloapp.com/api/emoticon/sticker/webpc?eid={sticker_id}&size=130")
}

/// Built-in classic Zalo "Củ hành" sticker pack (`cate_id = 0`, `id = 1..=24`, instant CDN load).
pub fn builtin_onion_stickers() -> Vec<StickerInfo> {
    (1..=24)
        .map(|id| StickerInfo {
            id,
            cat_id: 0,
            sticker_type: 7,
            url: sticker_cdn_url(id),
        })
        .collect()
}

/// Fetch sticker image URL (`stickerUrl` / `stickerWebpUrl`) from `tt-sticker-wpa.chat.zalo.me`.
pub async fn fetch_sticker_detail(session: &Session, sticker_id: i64) -> Result<StickerInfo> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let body = obj(&[("sid", json!(sticker_id))]);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}/api/message/sticker/sticker_detail?{}&params={enc}",
        session.domains.sticker,
        session.common_params()
    );
    let raw = session.get(&url).await?;
    let dec = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&dec)?;
    let root = dec.get("data").unwrap_or(&dec);
    let img_url = root
        .get("stickerWebpUrl")
        .or_else(|| root.get("stickerUrl"))
        .or_else(|| root.get("stickerSpriteUrl"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("sticker_detail không có stickerUrl"))?
        .to_string();
    Ok(StickerInfo {
        id: root.get("id").and_then(Value::as_i64).unwrap_or(sticker_id),
        cat_id: root
            .get("cateId")
            .or_else(|| root.get("catId"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        sticker_type: root.get("type").and_then(Value::as_i64).unwrap_or(1),
        url: img_url,
    })
}

/// Search Zalo stickers by Vietnamese/English keyword via `/api/message/sticker/suggest/stickers`
/// and `/api/message/sticker/search`, building direct `api.zaloapp.com` CDN URLs.
pub async fn search_stickers(
    session: &Session,
    keyword: &str,
    limit: usize,
) -> Result<Vec<StickerInfo>> {
    let kw = keyword.trim();
    if kw.is_empty()
        || kw.eq_ignore_ascii_case("củ hành")
        || kw.eq_ignore_ascii_case("cu hanh")
    {
        return Ok(builtin_onion_stickers());
    }
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }

    let mut found: Vec<StickerInfo> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    let mut last_err: Option<anyhow::Error> = None;

    // 1) Contextual suggest endpoint (`/api/message/sticker/suggest/stickers`)
    let sugg_body = obj(&[
        ("keyword", json!(kw)),
        ("gif", json!(1)),
        ("guggy", json!(0)),
        ("imei", json!(session.imei)),
    ]);
    if let Ok(enc) = session.encoded_params(&sugg_body) {
        let url = format!(
            "{}/api/message/sticker/suggest/stickers?{}&params={enc}",
            session.domains.sticker,
            session.common_params()
        );
        match session.get(&url).await {
            Ok(raw) => {
                let dec = session.maybe_decrypt(raw, session.session_key_bytes());
                if let Err(e) = check_decrypted_error(&dec) {
                    last_err = Some(e);
                } else {
                    collect_sticker_items(&dec, &mut seen_ids, &mut found);
                }
            }
            Err(e) => last_err = Some(e),
        }
    }

    // 2) Full tag search endpoint (`/api/message/sticker/search`)
    if found.len() < limit {
        let search_body = obj(&[
            ("keyword", json!(kw)),
            ("limit", json!(limit.clamp(8, 30))),
            ("srcType", json!(0)),
            ("imei", json!(session.imei)),
        ]);
        if let Ok(enc) = session.encoded_params(&search_body) {
            let url = format!(
                "{}/api/message/sticker/search?{}&params={enc}",
                session.domains.sticker,
                session.common_params()
            );
            match session.get(&url).await {
                Ok(raw) => {
                    let dec = session.maybe_decrypt(raw, session.session_key_bytes());
                    if let Err(e) = check_decrypted_error(&dec) {
                        if last_err.is_none() {
                            last_err = Some(e);
                        }
                    } else {
                        collect_sticker_items(&dec, &mut seen_ids, &mut found);
                    }
                }
                Err(e) => {
                    if last_err.is_none() {
                        last_err = Some(e);
                    }
                }
            }
        }
    }

    if found.is_empty() {
        if let Some(e) = last_err {
            return Err(e);
        }
    }
    found.truncate(limit.clamp(1, 24));
    Ok(found)
}

fn collect_sticker_items(
    dec: &Value,
    seen: &mut std::collections::HashSet<i64>,
    out: &mut Vec<StickerInfo>,
) {
    let root = dec.get("data").unwrap_or(dec);
    let mut push_from_arr = |arr: &[Value]| {
        for item in arr {
            let Some(sid) = item
                .get("sticker_id")
                .or_else(|| item.get("id"))
                .and_then(Value::as_i64)
                .or_else(|| item.as_i64())
            else {
                continue;
            };
            if sid <= 0 || !seen.insert(sid) {
                continue;
            }
            let cat_id = item
                .get("cate_id")
                .or_else(|| item.get("cateId"))
                .or_else(|| item.get("catId"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let sticker_type = item.get("type").and_then(Value::as_i64).unwrap_or(7);
            out.push(StickerInfo {
                id: sid,
                cat_id,
                sticker_type,
                url: sticker_cdn_url(sid),
            });
        }
    };

    if let Some(arr) = root.as_array() {
        push_from_arr(arr);
    }
    for key in ["sugg_sticker", "sugg_gvoice", "stickers", "data"] {
        if let Some(arr) = root.get(key).and_then(Value::as_array) {
            push_from_arr(arr);
        }
    }
}

/// Send a Zalo sticker (`/api/message/sticker` or `/api/group/sticker`).
pub async fn send_sticker(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    sticker_id: i64,
    cat_id: i64,
    sticker_type: i64,
) -> Result<Value> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let target_key = if is_group { "grid" } else { "toid" };
    let body = obj(&[
        ("stickerId", json!(sticker_id)),
        ("cateId", json!(cat_id)),
        ("type", json!(sticker_type)),
        ("clientId", json!(now_ms())),
        ("imei", json!(session.imei)),
        ("zsource", json!(101)),
        (target_key, json!(thread_id)),
    ]);
    let enc = session.encoded_params(&body)?;
    let url = if is_group {
        format!(
            "{}/api/group/sticker?{}",
            session.domains.group,
            session.common_params()
        )
    } else {
        format!(
            "{}/api/message/sticker?{}",
            session.domains.chat,
            session.common_params()
        )
    };
    let raw = session.post_form(&url, format!("params={enc}")).await?;
    let dec = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&dec)?;
    Ok(dec)
}

/// Send a real-time "Đang soạn tin..." indicator to a 1-1 contact (`/api/message/typing`)
/// or a group (`/api/group/typing`).
pub async fn send_typing_indicator(
    session: &Session,
    thread_id: &str,
    is_group: bool,
) -> Result<Value> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let clean = thread_id
        .trim()
        .trim_start_matches("group_")
        .trim_start_matches('g')
        .trim_start_matches('G')
        .trim_start_matches('u');
    if clean.is_empty() {
        return Ok(json!({"error_code": 0, "data": {}}));
    }
    let (url, body) = if is_group {
        (
            format!(
                "{}/api/group/typing?{}",
                session.domains.group,
                session.common_params()
            ),
            obj(&[("grid", json!(clean)), ("imei", json!(session.imei))]),
        )
    } else {
        (
            format!(
                "{}/api/message/typing?{}",
                session.domains.chat,
                session.common_params()
            ),
            obj(&[
                ("toid", json!(clean)),
                ("destType", json!(0)),
                ("imei", json!(session.imei)),
            ]),
        )
    };
    let enc = session.encoded_params(&body)?;
    let raw = session.post_form(&url, format!("params={enc}")).await?;
    let dec = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&dec)?;
    Ok(dec)
}

/// Build the `msgInfos` JSON string expected by Zalo's `/api/message/seenv2` and `/api/group/seenv2`.
pub fn build_seen_msg_infos_json(
    thread_id: &str,
    is_group: bool,
    targets: &[SeenMsgTarget],
) -> String {
    let data: Vec<Value> = targets
        .iter()
        .map(|t| {
            let mt_code: Value = match t.msg_type.as_str() {
                "webchat" => json!("1"),
                other if !other.is_empty() => json!(other),
                _ => json!("1"),
            };
            json!({
                "cmi": t.cli_msg_id,
                "gmi": t.msg_id,
                "si": t.sender_id,
                "di": "0",
                "mt": mt_code,
                "st": -1,
                "at": -1,
                "cmd": -1,
                "ts": t.ts_ms,
            })
        })
        .collect();
    if is_group {
        json!({
            "data": data,
            "grid": thread_id,
        })
        .to_string()
    } else {
        json!({
            "data": data,
            "senderId": thread_id,
        })
        .to_string()
    }
}

/// Send read receipt (`seenv2`) to Zalo so reading a conversation on Desktop immediately
/// clears the unread badge on iPhone / other devices.
pub async fn send_seen_event(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    targets: &[SeenMsgTarget],
) -> Result<Value> {
    if !session.is_logged_in() || targets.is_empty() {
        return Ok(Value::Null);
    }
    let clean_tid = thread_id
        .trim()
        .trim_start_matches("group_")
        .trim_start_matches('g')
        .trim_start_matches('G');
    if clean_tid.is_empty() || !clean_tid.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(Value::Null);
    }
    let msg_infos = build_seen_msg_infos_json(clean_tid, is_group, targets);
    let body = obj(&[
        ("msgInfos", json!(msg_infos)),
        ("imei", json!(session.imei)),
    ]);
    let enc = session.encoded_params(&body)?;
    let url = if is_group {
        format!(
            "{}/api/group/seenv2?{}&nretry=0",
            session.domains.group,
            session.common_params()
        )
    } else {
        format!(
            "{}/api/message/seenv2?{}&nretry=0",
            session.domains.chat,
            session.common_params()
        )
    };
    let raw = session.post_form(&url, format!("params={enc}")).await?;
    let dec = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&dec)?;
    Ok(dec)
}

/// Extract 2-way read/unread sync events pushed over WebSocket when the user reads or
/// marks unread a conversation on iPhone or another logged-in Zalo client.
///
/// Covers:
/// - `cmd 504` / `502` (1-1 seen sync)
/// - `cmd 524` / `522` (group seen sync, checking `seenUids` / `uidFrom` == `own_uid`)
/// - `cmd 601` / `602` / `603` control frames (`act_type` containing `seen`, `read`, `unread`)
pub fn extract_ws_seen_sync(ev: &WsEvent, own_uid: &str) -> Vec<SeenSyncEvent> {
    let mut out: Vec<SeenSyncEvent> = Vec::new();
    let root = ev.payload.get("data").unwrap_or(&ev.payload);

    let clean_id = |raw: &str| -> String {
        raw.trim()
            .trim_start_matches("group_")
            .trim_start_matches('g')
            .trim_start_matches('G')
            .to_string()
    };

    let push_unique = |out: &mut Vec<SeenSyncEvent>, item: SeenSyncEvent| {
        if !out.contains(&item) {
            out.push(item);
        }
    };

    // Helper: inspect a seen entry object from cmd 504/524/502/522
    let inspect_seen_obj = |obj: &Value, is_group: bool, sub_cmd: u8, out: &mut Vec<SeenSyncEvent>| {
        let parsed_owned: Value;
        let d = if let Some(s) = obj.as_str() {
            match serde_json::from_str::<Value>(s) {
                Ok(v) => {
                    parsed_owned = v;
                    &parsed_owned
                }
                Err(_) => return,
            }
        } else {
            obj
        };

        let id_to = d
            .get("idTo")
            .or_else(|| d.get("grid"))
            .or_else(|| d.get("groupId"))
            .or_else(|| d.get("threadId"))
            .or_else(|| d.get("convId"))
            .and_then(value_as_string)
            .map(|s| clean_id(&s))
            .unwrap_or_default();
        let uid_from = d
            .get("uidFrom")
            .or_else(|| d.get("fromUid"))
            .or_else(|| d.get("senderId"))
            .and_then(value_as_string)
            .unwrap_or_default();

        let seen_uids_contains_own = d
            .get("seenUids")
            .or_else(|| d.get("uids"))
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                !own_uid.is_empty()
                    && arr
                        .iter()
                        .filter_map(value_as_string)
                        .any(|u| u == own_uid || u == "0")
            });

        let is_own_seen = seen_uids_contains_own
            || uid_from == "0"
            || (!own_uid.is_empty() && uid_from == own_uid)
            || d.get("isSelf").and_then(Value::as_bool).unwrap_or(false)
            || (sub_cmd == 1 && !id_to.is_empty() && id_to != own_uid && uid_from.is_empty());

        if is_own_seen && !id_to.is_empty() && id_to != "0" && id_to != own_uid {
            push_unique(
                out,
                SeenSyncEvent::MarkRead {
                    thread_id: id_to,
                    is_group,
                },
            );
        }
    };

    if matches!(
        ev.cmd,
        CMD_SEEN_1_1 | CMD_DELIVERED_1_1 | CMD_SEEN_GROUP | CMD_DELIVERED_GROUP
    ) {
        let is_group = matches!(ev.cmd, CMD_SEEN_GROUP | CMD_DELIVERED_GROUP);
        let mut items: Vec<&Value> = Vec::new();
        for key in ["seenMsgs", "seens", "seen", "msgs", "data"] {
            if let Some(v) = root.get(key) {
                if let Some(arr) = v.as_array() {
                    items.extend(arr.iter());
                } else if v.is_object() || v.is_string() {
                    items.push(v);
                }
            }
        }
        if items.is_empty() {
            if let Some(arr) = root.as_array() {
                items.extend(arr.iter());
            } else {
                items.push(root);
            }
        }
        for item in items {
            inspect_seen_obj(item, is_group, ev.sub_cmd, &mut out);
        }
        return out;
    }

    if matches!(ev.cmd, CMD_FILE_DONE | CMD_CTRL_ACTION | CMD_CTRL_PULL_CTRL) {
        let mut candidates: Vec<&Value> = Vec::new();
        if let Some(arr) = root.get("controls").and_then(Value::as_array) {
            candidates.extend(arr.iter());
        } else if let Some(arr) = root.as_array() {
            for item in arr {
                if let Some(sub) = item.get("controls").and_then(Value::as_array) {
                    candidates.extend(sub.iter());
                } else {
                    candidates.push(item);
                }
            }
        } else {
            candidates.push(root);
        }

        for item in candidates {
            let c = item.get("content").unwrap_or(item);
            let act_type = c
                .get("act_type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let act = c
                .get("act")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let combined = format!("{act_type}:{act}");
            let is_unread_act = combined.contains("unread");
            let is_seen_act = !is_unread_act
                && (combined.contains("seen") || combined.contains("mark_read") || combined.contains("read_msg"));
            if !is_seen_act && !is_unread_act {
                continue;
            }

            let raw_data = c.get("data").unwrap_or(c);
            let parsed_owned: Value;
            let d = if let Some(s) = raw_data.as_str() {
                match serde_json::from_str::<Value>(s) {
                    Ok(v) => {
                        parsed_owned = v;
                        &parsed_owned
                    }
                    Err(_) => continue,
                }
            } else {
                raw_data
            };

            let is_group = combined.contains("group")
                || d.get("grid").is_some()
                || d.get("groupId").is_some()
                || d.get("type").and_then(Value::as_i64) == Some(1);

            let tid = d
                .get("grid")
                .or_else(|| d.get("groupId"))
                .or_else(|| d.get("idTo"))
                .or_else(|| d.get("threadId"))
                .or_else(|| d.get("convId"))
                .or_else(|| d.get("uid"))
                .or_else(|| d.get("id"))
                .and_then(value_as_string)
                .map(|s| clean_id(&s))
                .unwrap_or_default();

            if !tid.is_empty() && tid != "0" && tid != own_uid {
                let mark_unread = is_unread_act
                    && d.get("isUnread")
                        .and_then(Value::as_bool)
                        .or_else(|| d.get("unread").and_then(Value::as_i64).map(|n| n > 0))
                        .unwrap_or(true);
                let ev_item = if mark_unread {
                    SeenSyncEvent::MarkUnread {
                        thread_id: tid,
                        is_group,
                    }
                } else {
                    SeenSyncEvent::MarkRead {
                        thread_id: tid,
                        is_group,
                    }
                };
                push_unique(&mut out, ev_item);
            }
        }
    }

    out
}

/// Parse real-time typing notifications (`act_type: "typing"` or `act: "typing"`) from
/// WebSocket control frames (`cmd 601`, `602`, `603`).
pub fn extract_typing_events(cmd: u16, payload: &Value) -> Vec<TypingEvent> {
    if !matches!(cmd, CMD_FILE_DONE | CMD_CTRL_ACTION | CMD_CTRL_PULL_CTRL) {
        return Vec::new();
    }
    let root = payload.get("data").unwrap_or(payload);
    let mut candidates: Vec<&Value> = Vec::new();
    if let Some(arr) = root.get("controls").and_then(Value::as_array) {
        candidates.extend(arr.iter());
    } else if let Some(arr) = root.as_array() {
        for item in arr {
            if let Some(sub) = item.get("controls").and_then(Value::as_array) {
                candidates.extend(sub.iter());
            } else {
                candidates.push(item);
            }
        }
    } else {
        candidates.push(root);
    }

    let mut out = Vec::new();
    for item in candidates {
        let c = item.get("content").unwrap_or(item);
        let act_type = c
            .get("act_type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let act = c.get("act").and_then(Value::as_str).unwrap_or_default();
        if act_type != "typing" && act != "typing" {
            continue;
        }
        let raw_data = c.get("data").unwrap_or(c);
        let parsed_owned: Value;
        let d = if let Some(s) = raw_data.as_str() {
            match serde_json::from_str::<Value>(s) {
                Ok(v) => {
                    parsed_owned = v;
                    &parsed_owned
                }
                Err(_) => continue,
            }
        } else {
            raw_data
        };

        let uid = d
            .get("fromUid")
            .or_else(|| d.get("uid"))
            .or_else(|| d.get("from"))
            .and_then(value_as_string)
            .unwrap_or_default();
        let grid = d
            .get("grid")
            .or_else(|| d.get("groupId"))
            .and_then(value_as_string)
            .map(|g| {
                g.trim()
                    .trim_start_matches("group_")
                    .trim_start_matches('g')
                    .trim_start_matches('G')
                    .to_string()
            })
            .filter(|s| !s.is_empty());
        let to_id = d
            .get("toid")
            .or_else(|| d.get("toId"))
            .and_then(value_as_string)
            .filter(|s| !s.is_empty());

        let thread_id = if let Some(g) = grid {
            g
        } else if !uid.is_empty() {
            uid.clone()
        } else if let Some(t) = to_id {
            t
        } else {
            continue;
        };

        let is_typing = d
            .get("status")
            .and_then(Value::as_i64)
            .map(|s| s != 0)
            .unwrap_or(true);

        out.push(TypingEvent {
            thread_id,
            uid,
            is_typing,
        });
    }
    out
}

fn map_reaction_code(r_type: Option<i64>, r_icon: Option<&str>) -> (&'static str, &'static str) {
    match r_type {
        Some(5) => return ("heart", "❤️"),
        Some(3) => return ("like", "👍"),
        Some(0) => return ("haha", "😆"),
        Some(1 | 32) => return ("wow", "😮"),
        Some(2) => return ("sad", "😢"),
        Some(4) => return ("angry", "😠"),
        _ => {}
    }
    match r_icon.unwrap_or("").trim() {
        "/-heart" | "❤️" | "❤" => ("heart", "❤️"),
        "/-strong" | "👍" => ("like", "👍"),
        ":>" | "😆" => ("haha", "😆"),
        ":o" | "😮" => ("wow", "😮"),
        ":-((" | "😢" => ("sad", "😢"),
        ":-h" | "😠" => ("angry", "😠"),
        _ => ("heart", "❤️"),
    }
}

/// Extract real-time incoming reaction events (`reacts`, `reactGroups`, `chat.reaction`)
/// from WebSocket frames (`cmd 612`, `613`, `601`, `501`, `521`, etc.).
pub fn extract_ws_reactions(event: &WsEvent, own_uid: &str) -> Vec<IncomingReactionEvent> {
    let root = event.payload.get("data").unwrap_or(&event.payload);
    let mut out = Vec::new();

    if let Some(arr) = root.get("reacts").and_then(Value::as_array) {
        for item in arr {
            parse_reaction_item(item, false, own_uid, &mut out);
        }
    }
    if let Some(arr) = root.get("reactGroups").and_then(Value::as_array) {
        for item in arr {
            parse_reaction_item(item, true, own_uid, &mut out);
        }
    }
    if let Some(arr) = root.get("reactions").and_then(Value::as_array) {
        for item in arr {
            parse_reaction_item(item, false, own_uid, &mut out);
        }
    }
    for (cand, grp) in [
        (root.get("msgs"), event.cmd == CMD_PUSH_MSG_GROUP || event.cmd == CMD_PULL_MSG_GROUP),
        (root.get("groupMsgs"), true),
        (root.get("messages"), false),
    ] {
        if let Some(arr) = cand.and_then(Value::as_array) {
            for item in arr {
                if item.get("msgType").and_then(Value::as_str) == Some("chat.reaction") {
                    parse_reaction_item(item, grp, own_uid, &mut out);
                }
            }
        }
    }
    out
}

fn parse_reaction_item(
    item: &Value,
    default_group: bool,
    own_uid: &str,
    out: &mut Vec<IncomingReactionEvent>,
) {
    let outer = item.get("content");
    let nested = outer.and_then(|c| c.get("params"));
    let decoded_owned: Value;
    let content = match nested.or(outer) {
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(v) => {
                decoded_owned = v;
                &decoded_owned
            }
            Err(_) => return,
        },
        Some(v) => v,
        None => return,
    };

    let r_type = content.get("rType").and_then(Value::as_i64);
    let r_icon = content.get("rIcon").and_then(Value::as_str);
    if r_type.is_none() && r_icon.is_none() {
        return;
    }
    let is_remove = r_type == Some(-1) || r_icon == Some("/-remove");
    let (reaction_key, emoji) = map_reaction_code(r_type, r_icon);

    let Some(targets) = content.get("rMsg").and_then(Value::as_array) else {
        return;
    };
    let uid_from = item
        .get("uidFrom")
        .and_then(value_as_string)
        .unwrap_or_default();
    let id_to = item
        .get("idTo")
        .or_else(|| item.get("msgKey"))
        .and_then(value_as_string)
        .unwrap_or_default();
    let is_self = uid_from == "0" || (!own_uid.is_empty() && uid_from == own_uid);
    let is_group = default_group || id_to.starts_with('g') || id_to.starts_with("group_");
    let clean_to = id_to
        .trim()
        .trim_start_matches("group_")
        .trim_start_matches('g')
        .trim_start_matches('G')
        .to_string();
    let thread_id = if is_group || is_self {
        if clean_to.is_empty() || clean_to == "0" {
            uid_from.clone()
        } else {
            clean_to
        }
    } else if !uid_from.is_empty() && uid_from != "0" {
        uid_from.clone()
    } else {
        clean_to
    };
    if thread_id.is_empty() {
        return;
    }

    let sender_name = item
        .get("dName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if is_self { "Bạn" } else { "" })
        .to_string();
    let ts_ms = item
        .get("ts")
        .and_then(value_as_string)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or_else(|| now_ms() as i64);

    for t in targets {
        let g_id = t
            .get("gMsgID")
            .and_then(value_as_string)
            .filter(|s| !s.is_empty() && s != "0")
            .unwrap_or_default();
        let c_id = t
            .get("cMsgID")
            .and_then(value_as_string)
            .filter(|s| !s.is_empty() && s != "0")
            .unwrap_or_default();
        if g_id.is_empty() && c_id.is_empty() {
            continue;
        }
        out.push(IncomingReactionEvent {
            thread_id: thread_id.clone(),
            is_group,
            target_msg_id: g_id,
            target_cli_msg_id: c_id,
            sender_id: if is_self {
                own_uid.to_string()
            } else {
                uid_from.clone()
            },
            sender_name: sender_name.clone(),
            is_self,
            reaction_key: reaction_key.to_string(),
            emoji: emoji.to_string(),
            is_remove,
            ts_ms,
        });
    }
}

/// Fetch the logged-in account's real display name & avatar URL via `/api/social/profile/me-v2`.
pub async fn get_my_profile(sess: &Session) -> Result<(String, Option<String>)> {
    if !sess.is_logged_in() {
        return Ok((String::new(), None));
    }
    let body = json!({
        "avatar_size": 240,
        "imei": sess.imei,
    });
    let enc = sess.encoded_params(&body)?;
    let url = format!(
        "{}/api/social/profile/me-v2?{}&params={enc}&os=8",
        sess.domains.profile.trim_end_matches('/'),
        sess.common_params()
    );
    let raw = sess.get(&url).await?;
    let dec = sess.maybe_decrypt(raw, sess.session_key_bytes());
    check_decrypted_error(&dec)?;
    let d = dec.get("data").unwrap_or(&dec);
    let name = d
        .get("displayName")
        .or_else(|| d.get("zaloName"))
        .or_else(|| d.get("username"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
        .to_string();
    let avatar = d
        .get("avatar")
        .or_else(|| d.get("avatar240"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.starts_with("http"))
        .map(str::to_string);
    Ok((name, avatar))
}

/// Query `/api/social/profile/lastOnline` (`cmd 12090`) and return `(is_online, label)`
/// matching Zalo PC's 5-minute active window and honoring the peer's `show_online_status` privacy setting.
pub async fn get_user_online_status(sess: &Session, uid: &str) -> Result<(bool, String)> {
    let uid = uid.trim();
    if !sess.is_logged_in() || uid.is_empty() || !uid.bytes().all(|b| b.is_ascii_digit()) {
        return Ok((false, String::new()));
    }
    let body = json!({
        "uid": uid,
        "conv_type": 1,
        "imei": sess.imei,
    });
    let enc = sess.encoded_params(&body)?;
    let host = if sess.domains.profile.is_empty() {
        "https://tt-profile-wpa.chat.zalo.me"
    } else {
        sess.domains.profile.trim_end_matches('/')
    };
    let url = format!(
        "{host}/api/social/profile/lastOnline?{}&params={enc}",
        sess.common_params()
    );
    let raw = sess.get(&url).await?;
    let mut dec = sess.maybe_decrypt(raw, sess.session_key_bytes());
    if let Some(d_str) = dec.get("data").and_then(Value::as_str) {
        if let Ok(parsed) = serde_json::from_str::<Value>(d_str.trim()) {
            dec["data"] = parsed;
        }
    }
    let d = dec
        .pointer("/data/data")
        .or_else(|| dec.get("data"))
        .unwrap_or(&dec);
    let show_online = d
        .pointer("/settings/show_online_status")
        .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)))
        .unwrap_or(true);
    if !show_online {
        return Ok((false, String::new()));
    }
    let last_onl_raw = d
        .get("lastOnline")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
        .unwrap_or(0);
    if last_onl_raw <= 0 {
        return Ok((false, String::new()));
    }
    let last_sec = if last_onl_raw > 10_000_000_000 {
        last_onl_raw / 1000
    } else {
        last_onl_raw
    };
    let now_sec = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let diff_sec = (now_sec - last_sec).max(0);
    if diff_sec <= 300 {
        return Ok((true, "Đang hoạt động".into()));
    }
    let mins = diff_sec / 60;
    if mins < 60 {
        return Ok((false, format!("Truy cập {mins} phút trước")));
    }
    let hours = diff_sec / 3600;
    if hours < 24 {
        return Ok((false, format!("Truy cập {hours} giờ trước")));
    }
    let days = (diff_sec / 86400).min(7);
    Ok((false, format!("Truy cập {days} ngày trước")))
}

pub(crate) fn check_decrypted_error(dec: &Value) -> Result<()> {
    if let Some(code) = dec.get("error_code").and_then(Value::as_i64) {
        if code != 0 {
            let msg = dec
                .get("error_message")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            return Err(SessionError { code, message: msg }.into());
        }
    }
    Ok(())
}

/// Extract normalized chat messages from a decrypted `WsEvent`.
pub fn extract_ws_messages(event: &WsEvent, own_uid: &str) -> Vec<ChatMessage> {
    if !event.is_chat_event() {
        return Vec::new();
    }
    let is_group_cmd = event.cmd == CMD_PUSH_MSG_GROUP || event.cmd == CMD_PULL_MSG_GROUP;
    let mut out = Vec::new();
    let candidates = [
        (event.payload.pointer("/data/msgs"), is_group_cmd),
        (event.payload.pointer("/data/groupMsgs"), true),
        (event.payload.get("msgs"), is_group_cmd),
        (event.payload.get("groupMsgs"), true),
    ];

    for (cand, group_hint) in candidates {
        if let Some(arr) = cand.and_then(Value::as_array) {
            for m in arr {
                if let Some(parsed) = parse_ws_msg_object(m, own_uid, group_hint) {
                    out.push(parsed);
                }
            }
        }
    }
    out
}

/// Parse a single Zalo WS/history message JSON object into a normalized `ChatMessage`.
pub fn parse_ws_msg_object(
    m: &Value,
    own_uid: &str,
    default_group: bool,
) -> Option<ChatMessage> {
    let msg_id = m
        .get("msgId")
        .or_else(|| m.get("cliMsgId"))
        .and_then(value_as_string)?;
    let cli_msg_id = m.get("cliMsgId").and_then(value_as_string);
    let uid_from = m
        .get("uidFrom")
        .and_then(value_as_string)
        .unwrap_or_default();
    let id_to = m
        .get("idTo")
        .and_then(value_as_string)
        .unwrap_or_default();
    let is_self = uid_from == "0" || (!own_uid.is_empty() && uid_from == own_uid);
    let msg_type = m
        .get("msgType")
        .and_then(Value::as_str)
        .unwrap_or("webchat")
        .to_string();
    let is_group = default_group
        || msg_type.contains("group")
        || m.get("cmd").and_then(Value::as_i64) == Some(521);

    let thread_id = if is_group || is_self {
        id_to.clone()
    } else {
        uid_from.clone()
    };
    if thread_id.is_empty() {
        return None;
    }

    let sender_name = m
        .get("dName")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(if is_self { "Bạn" } else { &uid_from })
        .to_string();

    let mut parsed = parse_message_content(m.get("content"), &msg_type, is_self);

    // Prepend clean quote context when replying to another message
    if let Some(quote) = m.get("quote").and_then(Value::as_object) {
        let q_sender = quote
            .get("fromD")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Tin nhắn trước");
        let q_text = quote
            .get("msg")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(qt) = q_text {
            let short_qt: String = qt.chars().take(80).collect();
            parsed.text = format!("↪ {q_sender}: \"{short_qt}\"\n{}", parsed.text);
        }
    }

    let ts_ms = m
        .get("ts")
        .and_then(value_as_string)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or_else(|| now_ms() as i64);

    Some(ChatMessage {
        msg_id,
        cli_msg_id,
        thread_id,
        sender_id: if is_self {
            own_uid.to_string()
        } else {
            uid_from
        },
        sender_name,
        is_group,
        is_self,
        content: parsed.text,
        media_url: parsed.media_url,
        media_thumb_url: parsed.thumb_url,
        media_filename: parsed.filename,
        media_size_bytes: parsed.size_bytes,
        media_width: parsed.width,
        media_height: parsed.height,
        msg_type,
        ts_ms,
    })
}

struct ParsedContent {
    text: String,
    media_url: Option<String>,
    thumb_url: Option<String>,
    filename: Option<String>,
    size_bytes: Option<i64>,
    width: Option<u32>,
    height: Option<u32>,
}

/// Format canonical Vietnamese call bubble text (`📞 Cuộc gọi thoại ...` / `📹 Cuộc gọi video ...`)
/// for Zalo call history messages (`chat.recommended` with `recommened.call*`/`sendBubbleMessage`,
/// `chat.call`, and Sync V2 call attachments).
pub fn format_call_bubble_text(
    raw_text: &str,
    action: &str,
    params_val: Option<&Value>,
    description: Option<&str>,
    is_outgoing: bool,
) -> String {
    let act_low = action.trim().to_ascii_lowercase();
    let param_u64 = |keys: &[&str]| -> Option<u64> {
        let p = params_val?;
        for k in keys {
            if let Some(v) = p.get(*k) {
                if let Some(n) = v.as_u64() {
                    return Some(n);
                }
                if let Some(i) = v.as_i64() {
                    if let Ok(u) = u64::try_from(i) {
                        return Some(u);
                    }
                }
                if let Some(s) = v.as_str().and_then(|s| s.trim().parse::<u64>().ok()) {
                    return Some(s);
                }
            }
        }
        None
    };

    let is_video = param_u64(&["calltype", "callType"]) == Some(1)
        || description.is_some_and(|d| d.to_ascii_lowercase().contains("video"))
        || raw_text.to_ascii_lowercase().contains("video");

    let is_caller = params_val
        .and_then(|p| p.get("isCaller"))
        .and_then(|v| match v {
            Value::Bool(b) => Some(*b),
            Value::Number(n) => n.as_i64().map(|i| i != 0),
            Value::String(s) => match s.trim() {
                "1" | "true" => Some(true),
                "0" | "false" => Some(false),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(match act_low.as_str() {
            "recommened.calling" | "recommended.calling" => true,
            "recommened.receivecall" | "recommended.receivecall" => false,
            _ => is_outgoing,
        });

    let colon_secs = parse_colon_duration_secs(raw_text);
    let dur_secs =
        param_u64(&["duration", "dur", "callTime", "call_time", "calltime"]).or(colon_secs);
    let reason_code = param_u64(&["reason"]);
    let is_misscall = act_low.contains("misscall")
        || matches!(dur_secs, Some(0))
        || (dur_secs.is_none()
            && !act_low.contains("calltime")
            && (raw_text.trim().is_empty() || raw_text.trim() == "sendBubbleMessage"));

    let icon = if is_video { "📹" } else { "📞" };
    let kind = if is_video {
        "Cuộc gọi video"
    } else {
        "Cuộc gọi thoại"
    };
    let dir = if is_caller { "đi" } else { "đến" };

    if is_misscall {
        let reason_str = match reason_code {
            Some(1) => "Người nhận đang bận",
            Some(2) => {
                if is_caller {
                    "Người nhận không nghe máy"
                } else {
                    "Cuộc gọi nhỡ"
                }
            }
            Some(3) => {
                if is_caller {
                    "Người nhận từ chối"
                } else {
                    "Bạn đã từ chối"
                }
            }
            _ => {
                if is_caller {
                    "Bạn đã hủy"
                } else {
                    "Cuộc gọi nhỡ"
                }
            }
        };
        format!("{icon} {kind} {dir} — {reason_str}")
    } else if let Some(secs) = dur_secs {
        let dur_fmt = if secs >= 3600 {
            format!("{}g {}p {}s", secs / 3600, (secs % 3600) / 60, secs % 60)
        } else if secs >= 60 {
            format!("{}p {}s", secs / 60, secs % 60)
        } else {
            format!("{secs}s")
        };
        format!("{icon} {kind} {dir} ({dur_fmt})")
    } else {
        format!("{icon} {kind} {dir}")
    }
}

fn parse_colon_duration_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() || !s.contains(':') {
        return None;
    }
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    if !parts
        .iter()
        .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    if parts.len() == 2 {
        let m: u64 = parts[0].parse().ok()?;
        let sec: u64 = parts[1].parse().ok()?;
        (sec < 60).then_some(m * 60 + sec)
    } else {
        let h: u64 = parts[0].parse().ok()?;
        let m: u64 = parts[1].parse().ok()?;
        let sec: u64 = parts[2].parse().ok()?;
        (m < 60 && sec < 60).then_some(h * 3600 + m * 60 + sec)
    }
}

fn is_call_recommended_action(action: &str, title: Option<&str>) -> bool {
    let low = action.trim().to_ascii_lowercase();
    low.starts_with("recommened.call")
        || low.starts_with("recommended.call")
        || low.starts_with("recommened.misscall")
        || low.starts_with("recommended.misscall")
        || low.starts_with("recommened.receivecall")
        || low.starts_with("recommended.receivecall")
        || title.is_some_and(|t| t.trim() == "sendBubbleMessage")
}

fn parse_message_content(
    raw_content: Option<&Value>,
    msg_type: &str,
    is_self: bool,
) -> ParsedContent {
    if msg_type == "chat.undo" {
        return ParsedContent {
            text: "[Tin nhắn đã thu hồi]".into(),
            media_url: None,
            thumb_url: None,
            filename: None,
            size_bytes: None,
            width: None,
            height: None,
        };
    }

    // Zalo sometimes delivers JSON objects serialized inside a string field.
    let decoded_str_obj: Option<Value> = raw_content.and_then(Value::as_str).and_then(|s| {
        let trimmed = s.trim();
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            serde_json::from_str::<Value>(trimmed).ok()
        } else {
            None
        }
    });

    let effective = decoded_str_obj.as_ref().or(raw_content);

    match effective {
        Some(Value::String(s)) => ParsedContent {
            text: s.clone(),
            media_url: None,
            thumb_url: None,
            filename: None,
            size_bytes: None,
            width: None,
            height: None,
        },
        Some(Value::Object(obj)) => {
            let params_val: Option<Value> = obj.get("params").and_then(|p| match p {
                Value::String(s) => serde_json::from_str(s).ok(),
                Value::Object(_) => Some(p.clone()),
                _ => None,
            });

            let title = obj
                .get("title")
                .or_else(|| obj.get("question"))
                .or_else(|| obj.get("text"))
                .or_else(|| obj.get("msg"))
                .or_else(|| obj.get("name"))
                .or_else(|| {
                    params_val.as_ref().and_then(|p| {
                        p.get("question")
                            .or_else(|| p.get("title"))
                            .or_else(|| p.get("poll_detail").and_then(|d| d.get("question")))
                    })
                })
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let description = obj
                .get("description")
                .or_else(|| obj.get("summary"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let action = obj
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("");

            let hd_url = params_val
                .as_ref()
                .and_then(|p| p.get("hd").or_else(|| p.get("ori")))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let href = obj
                .get("href")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let thumb = obj
                .get("thumb")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    params_val.as_ref().and_then(|p| {
                        p.get("thumb")
                            .or_else(|| p.get("bg"))
                            .or_else(|| p.get("image"))
                            .or_else(|| p.get("cover"))
                            .or_else(|| p.get("icon"))
                            .or_else(|| p.get("bgImage"))
                            .and_then(Value::as_str)
                            .filter(|s| s.starts_with("http"))
                            .map(str::to_string)
                    })
                });

            let media_url = if msg_type == "chat.sticker" {
                let sid = obj.get("id").and_then(value_as_string);
                let cid = obj
                    .get("catId")
                    .or_else(|| obj.get("cateId"))
                    .and_then(value_as_string)
                    .unwrap_or_else(|| "0".into());
                sid.map(|s| format!("sticker://{s}/{cid}"))
            } else if msg_type == "group.poll" {
                let pid = obj
                    .get("poll_id")
                    .or_else(|| {
                        params_val
                            .as_ref()
                            .and_then(|p| p.get("poll_id").or_else(|| p.get("pollId")))
                    })
                    .and_then(value_as_string);
                pid.map(|p| format!("poll://{p}"))
            } else {
                hd_url.or_else(|| href.clone()).or_else(|| thumb.clone())
            };

            let size_bytes = params_val
                .as_ref()
                .and_then(|p| p.get("fileSize").or_else(|| p.get("size")))
                .and_then(value_as_string)
                .and_then(|s| s.parse::<i64>().ok());

            let duration_sec = params_val
                .as_ref()
                .and_then(|p| p.get("duration"))
                .and_then(value_as_string)
                .and_then(|s| s.parse::<u64>().ok())
                .map(|d| if d > 1000 { d / 1000 } else { d });

            let width = params_val
                .as_ref()
                .and_then(|p| p.get("width").or_else(|| p.get("video_width")))
                .and_then(value_as_string)
                .and_then(|s| s.parse::<u32>().ok());
            let height = params_val
                .as_ref()
                .and_then(|p| p.get("height").or_else(|| p.get("video_height")))
                .and_then(value_as_string)
                .and_then(|s| s.parse::<u32>().ok());

            let filename = if msg_type == "share.file" || msg_type.contains("file") {
                title.clone()
            } else if msg_type == "chat.video.msg" {
                Some(
                    title
                        .clone()
                        .filter(|t| t.contains('.'))
                        .unwrap_or_else(|| "video.mp4".into()),
                )
            } else if msg_type == "chat.voice" {
                Some("voice.aac".into())
            } else {
                None
            };

            let text = match msg_type {
                "group.poll" => match title {
                    Some(q) => format!("📊 Bình chọn: {q}"),
                    None => "📊 [Bình chọn nhóm]".into(),
                },
                "chat.recommended" => {
                    if is_call_recommended_action(action, title.as_deref()) {
                        format_call_bubble_text(
                            title.as_deref().unwrap_or(""),
                            action,
                            params_val.as_ref(),
                            description.as_deref(),
                            is_self,
                        )
                    } else if action.contains("user")
                        || action.contains("contact")
                        || action.contains("card")
                    {
                        match title {
                            Some(n) => format!("👤 Danh thiếp: {n}"),
                            None => "👤 [Danh thiếp]".into(),
                        }
                    } else {
                        let mut parts = Vec::new();
                        if let Some(t) = title.clone().filter(|s| s != "sendBubbleMessage") {
                            parts.push(format!("🔗 {t}"));
                        }
                        if let Some(d) = description.clone() {
                            if !parts.iter().any(|p| p.contains(&d)) {
                                if parts.is_empty() {
                                    parts.push(format!("🔗 {d}"));
                                } else {
                                    parts.push(d);
                                }
                            }
                        }
                        if let Some(ref link) = href {
                            if link.starts_with("http") && !parts.iter().any(|p| p.contains(link)) {
                                parts.push(link.clone());
                            }
                        }
                        if parts.is_empty() {
                            "🔗 [Liên kết chia sẻ]".into()
                        } else {
                            parts.join("\n")
                        }
                    }
                }
                "chat.video.msg" => match duration_sec {
                    Some(secs) if secs > 0 => format!("🎬 Video ({secs}s)"),
                    _ => title.unwrap_or_else(|| "🎬 [Video]".into()),
                },
                "chat.voice" => match duration_sec {
                    Some(secs) if secs > 0 => format!("🎤 Tin nhắn thoại ({secs}s)"),
                    _ => "🎤 [Tin nhắn thoại]".into(),
                },
                "chat.location" | "chat.location.new" => match title.or(description) {
                    Some(loc) => format!("📍 Vị trí: {loc}"),
                    None => "📍 [Vị trí chia sẻ]".into(),
                },
                "chat.ecard" | "chat.birthday" => format_ecard_content(
                    msg_type,
                    title.as_deref(),
                    description.as_deref(),
                    params_val.as_ref(),
                    href.as_deref(),
                ),
                "chat.call" => format_call_bubble_text(
                    title.as_deref().unwrap_or(""),
                    action,
                    params_val.as_ref(),
                    description.as_deref(),
                    is_self,
                ),
                "chat.reminder" => format_ecard_content(
                    msg_type,
                    title.as_deref(),
                    description.as_deref(),
                    params_val.as_ref(),
                    href.as_deref(),
                ),
                "chat.photo" => title.unwrap_or_else(|| "[Hình ảnh]".into()),
                "chat.gif" => title.unwrap_or_else(|| "[Ảnh GIF]".into()),
                "chat.doodle" => "[Hình vẽ]".into(),
                "share.file" => title.unwrap_or_else(|| "[Tệp đính kèm]".into()),
                "chat.sticker" => "[Sticker]".into(),
                other if other.starts_with("chat.ecard") || other.contains("birthday") => {
                    format_ecard_content(
                        other,
                        title.as_deref(),
                        description.as_deref(),
                        params_val.as_ref(),
                        href.as_deref(),
                    )
                }
                other => {
                    if let Some(t) = title.or(description) {
                        t
                    } else if other.starts_with("group.") {
                        "ℹ [Thông báo nhóm]".into()
                    } else {
                        format!("[{other}]")
                    }
                }
            };

            ParsedContent {
                text,
                media_url,
                thumb_url: thumb,
                filename,
                size_bytes,
                width,
                height,
            }
        }
        _ => ParsedContent {
            text: match msg_type {
                "chat.sticker" => "[Sticker]".into(),
                "chat.voice" => "[Tin nhắn thoại]".into(),
                _ => String::new(),
            },
            media_url: None,
            thumb_url: None,
            filename: None,
            size_bytes: None,
            width: None,
            height: None,
        },
    }
}

/// Format `chat.ecard`, `chat.birthday`, and `chat.reminder` messages preserving
/// title, description, rich `params` wish text, and clickable web links.
pub fn format_ecard_content(
    msg_type: &str,
    title: Option<&str>,
    description: Option<&str>,
    params: Option<&Value>,
    href: Option<&str>,
) -> String {
    let clean_opt = |s: Option<&str>| -> Option<String> {
        s.map(str::trim)
            .filter(|v| !v.is_empty() && *v != "sendBubbleMessage")
            .map(str::to_string)
    };

    let t = clean_opt(title);
    let d = clean_opt(description);

    let mut extra_lines: Vec<String> = Vec::new();
    if let Some(p) = params {
        for key in [
            "wish",
            "msg",
            "message",
            "text",
            "subTitle",
            "subtitle",
            "eventName",
            "desc",
            "description",
            "content",
            "note",
            "greeting",
        ] {
            if let Some(val) = p.get(key).and_then(Value::as_str).map(str::trim) {
                if !val.is_empty() && val != "sendBubbleMessage" {
                    let dup_t = t.as_deref().is_some_and(|x| x.contains(val));
                    let dup_d = d.as_deref().is_some_and(|x| x.contains(val));
                    if !dup_t && !dup_d && !extra_lines.iter().any(|l| l.contains(val)) {
                        extra_lines.push(val.to_string());
                    }
                }
            }
        }
    }

    let is_reminder = msg_type == "chat.reminder"
        || t.as_deref()
            .is_some_and(|s| s.contains('⏰') || s.to_lowercase().contains("nhắc"));
    let is_birthday = msg_type.contains("birthday")
        || t.as_deref().is_some_and(|s| {
            let low = s.to_lowercase();
            low.contains("sinh nhật") || low.contains("birthday") || low.contains("hpbd")
        })
        || d.as_deref().is_some_and(|s| {
            let low = s.to_lowercase();
            low.contains("sinh nhật") || low.contains("birthday")
        })
        || extra_lines.iter().any(|s| {
            let low = s.to_lowercase();
            low.contains("sinh nhật") || low.contains("birthday")
        });

    let prefix = if is_birthday {
        "🎂 Sinh nhật"
    } else if is_reminder {
        "⏰ Nhắc hẹn"
    } else {
        "🎁 Thiệp"
    };

    let mut lines: Vec<String> = Vec::new();
    if let Some(title_s) = t {
        if title_s.starts_with('🎁') || title_s.starts_with('🎂') || title_s.starts_with('⏰')
        {
            lines.push(title_s);
        } else {
            lines.push(format!("{prefix}: {title_s}"));
        }
    }
    if let Some(desc_s) = d {
        if lines.is_empty() {
            lines.push(format!("{prefix}: {desc_s}"));
        } else if !lines.iter().any(|l| l.contains(&desc_s)) {
            lines.push(desc_s);
        }
    }
    for ex in extra_lines {
        if lines.is_empty() {
            lines.push(format!("{prefix}: {ex}"));
        } else if !lines.iter().any(|l| l.contains(&ex)) {
            lines.push(ex);
        }
    }

    if let Some(link) = clean_opt(href) {
        let is_img = link.ends_with(".jpg")
            || link.ends_with(".jpeg")
            || link.ends_with(".png")
            || link.ends_with(".webp")
            || link.ends_with(".gif");
        if link.starts_with("http") && !is_img && !lines.iter().any(|l| l.contains(&link)) {
            lines.push(link);
        }
    }

    if lines.is_empty() {
        if is_birthday {
            "🎂 [Thiệp chúc mừng sinh nhật]".into()
        } else if is_reminder {
            "⏰ [Nhắc hẹn]".into()
        } else {
            "🎁 [Thiệp chúc mừng]".into()
        }
    } else {
        lines.join("\n")
    }
}

/// Extract normalized `"DD/MM"` birthday string from a Zalo friend JSON entry
/// (`sdob` like `"25/12/1995"` or `dob` unix timestamp in seconds).
pub fn extract_dob_md(item: &Value) -> String {
    if let Some(sdob) = item.get("sdob").and_then(Value::as_str).map(str::trim) {
        if let Some(md) = normalize_sdob_md(sdob) {
            return md;
        }
    }
    if let Some(dob_sec) = item.get("dob").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    }) {
        if dob_sec != 0 {
            let secs = if dob_sec.abs() > 100_000_000_000 {
                dob_sec / 1000
            } else {
                dob_sec
            };
            // Shift to UTC+7 (Vietnam standard time)
            let (month, day) = civil_month_day_from_unix_secs(secs + 7 * 3600);
            if (1..=12).contains(&month) && (1..=31).contains(&day) {
                return format!("{day:02}/{month:02}");
            }
        }
    }
    String::new()
}

fn normalize_sdob_md(raw: &str) -> Option<String> {
    let cleaned = raw.trim();
    if cleaned.is_empty() || cleaned == "0" || cleaned == "00/00/0000" {
        return None;
    }
    // Format DD/MM/YYYY or DD/MM
    if cleaned.contains('/') {
        let parts: Vec<&str> = cleaned.split('/').collect();
        if parts.len() >= 2 {
            let d: u32 = parts[0].trim().parse().ok()?;
            let m: u32 = parts[1].trim().parse().ok()?;
            if (1..=31).contains(&d) && (1..=12).contains(&m) {
                return Some(format!("{d:02}/{m:02}"));
            }
        }
    }
    // Format YYYY-MM-DD
    if cleaned.contains('-') {
        let parts: Vec<&str> = cleaned.split('-').collect();
        if parts.len() == 3 {
            let m: u32 = parts[1].trim().parse().ok()?;
            let d: u32 = parts[2].trim().parse().ok()?;
            if (1..=31).contains(&d) && (1..=12).contains(&m) {
                return Some(format!("{d:02}/{m:02}"));
            }
        }
    }
    None
}

/// Howard Hinnant's civil-from-days algorithm returning `(month, day)` in 1..=12, 1..=31.
fn civil_month_day_from_unix_secs(unix_secs: i64) -> (u32, u32) {
    let days = unix_secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (m as u32, d as u32)
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_photo_message_with_hd_and_dimensions() {
        let raw = json!({
            "msgId": "5001",
            "uidFrom": "222",
            "idTo": "111",
            "dName": "An",
            "msgType": "chat.photo",
            "ts": "1700000100000",
            "content": {
                "title": "",
                "href": "https://f1-zpg-r.zdn.vn/normal.jpg",
                "thumb": "https://f1-zpg-r.zdn.vn/thumb.jpg",
                "params": "{\"hd\":\"https://f1-zpg-r.zdn.vn/hd.jpg\",\"width\":1920,\"height\":1080}"
            }
        });
        let msg = parse_ws_msg_object(&raw, "111", false).expect("parse photo");
        assert!(msg.is_image());
        assert_eq!(msg.thread_id, "222");
        assert_eq!(msg.content, "[Hình ảnh]");
        assert_eq!(
            msg.media_url.as_deref(),
            Some("https://f1-zpg-r.zdn.vn/hd.jpg")
        );
        assert_eq!(
            msg.media_thumb_url.as_deref(),
            Some("https://f1-zpg-r.zdn.vn/thumb.jpg")
        );
        assert_eq!(msg.media_width, Some(1920));
        assert_eq!(msg.media_height, Some(1080));
    }

    #[test]
    fn parses_group_file_message_with_size_and_filename() {
        let raw = json!({
            "msgId": "5002",
            "uidFrom": "333",
            "idTo": "group_99",
            "dName": "Bình",
            "msgType": "share.file",
            "ts": "1700000200000",
            "content": "{\"title\":\"BaoCao_Q4.pdf\",\"href\":\"https://f1-zpg-r.zdn.vn/baocao.pdf\",\"params\":\"{\\\"fileSize\\\":\\\"2048576\\\"}\"}"
        });
        let msg = parse_ws_msg_object(&raw, "111", true).expect("parse file");
        assert!(msg.is_group);
        assert!(msg.is_file());
        assert_eq!(msg.thread_id, "group_99");
        assert_eq!(msg.media_filename.as_deref(), Some("BaoCao_Q4.pdf"));
        assert_eq!(msg.media_size_bytes, Some(2_048_576));
    }

    #[test]
    fn parses_recall_and_sticker_cleanly() {
        let recall = json!({
            "msgId": "5003",
            "uidFrom": "222",
            "idTo": "111",
            "msgType": "chat.undo",
            "ts": "1700000300000",
            "content": {}
        });
        let m1 = parse_ws_msg_object(&recall, "111", false).expect("recall");
        assert_eq!(m1.content, "[Tin nhắn đã thu hồi]");

        let sticker = json!({
            "msgId": "5004",
            "uidFrom": "222",
            "idTo": "111",
            "msgType": "chat.sticker",
            "ts": "1700000400000",
            "content": {"id": 12, "catId": 34}
        });
        let m2 = parse_ws_msg_object(&sticker, "111", false).expect("sticker");
        assert_eq!(m2.content, "[Sticker]");
    }

    #[test]
    fn parses_poll_recommended_video_and_quote() {
        let poll = json!({
            "msgId": "5010",
            "uidFrom": "222",
            "idTo": "g1",
            "msgType": "group.poll",
            "ts": "1700000500000",
            "content": {"params": "{\"question\":\"Trưa nay ăn gì?\"}"}
        });
        let mp = parse_ws_msg_object(&poll, "111", true).expect("poll");
        assert_eq!(mp.content, "📊 Bình chọn: Trưa nay ăn gì?");

        let link = json!({
            "msgId": "5011",
            "uidFrom": "222",
            "idTo": "111",
            "msgType": "chat.recommended",
            "ts": "1700000600000",
            "content": {"title": "ZaloRust Repo", "href": "https://github.com/example"}
        });
        let ml = parse_ws_msg_object(&link, "111", false).expect("link");
        assert!(ml.content.contains("ZaloRust Repo"));
        assert!(ml.content.contains("https://github.com/example"));

        let quoted = json!({
            "msgId": "5012",
            "uidFrom": "222",
            "idTo": "111",
            "msgType": "webchat",
            "ts": "1700000700000",
            "content": "Đồng ý luôn!",
            "quote": {"fromD": "An", "msg": "Chiều 5h họp nhé"}
        });
        let mq = parse_ws_msg_object(&quoted, "111", false).expect("quote");
        assert!(mq.content.starts_with("↪ An: \"Chiều 5h họp nhé\"\nĐồng ý luôn!"));

        let qref = QuoteRef {
            msg_id: "5012".into(),
            sender_id: "222".into(),
            sender_name: "An".into(),
            text: "Chiều 5h họp nhé".into(),
            ts_ms: 1_700_000_700_000,
        };
        let payload = build_quote_payload("g1", true, "OK!", &qref, 999, "imei-1");
        assert_eq!(payload["grid"], "g1");
        assert_eq!(payload["qmsgId"], "5012");
        assert_eq!(payload["qmsgOwner"], "222");
    }

    #[test]
    fn extracts_sent_msg_id_and_builds_onion_pack() {
        let resp = json!({ "error_code": 0, "data": { "msgId": 987654321 } });
        assert_eq!(extract_sent_msg_id(&resp).as_deref(), Some("987654321"));

        let onion = builtin_onion_stickers();
        assert_eq!(onion.len(), 24);
        assert_eq!(onion[0].id, 1);
        assert_eq!(
            onion[0].url,
            "https://api.zaloapp.com/api/emoticon/sticker/webpc?eid=1&size=130"
        );
    }

    #[test]
    fn parses_call_bubble_recommended_and_typing_events() {
        let voice_call = json!({
            "msgId": "5020",
            "uidFrom": "222",
            "idTo": "111",
            "dName": "Dung Vo",
            "msgType": "chat.recommended",
            "ts": "1700000800000",
            "content": {
                "title": "sendBubbleMessage",
                "action": "recommened.calltime",
                "params": "{\"calltype\":0,\"duration\":75,\"isCaller\":false}"
            }
        });
        let mc = parse_ws_msg_object(&voice_call, "111", false).expect("parse call");
        assert_eq!(mc.content, "📞 Cuộc gọi thoại đến (1p 15s)");

        let missed_video = json!({
            "msgId": "5021",
            "uidFrom": "222",
            "idTo": "111",
            "dName": "Dung Vo",
            "msgType": "chat.recommended",
            "ts": "1700000801000",
            "content": {
                "title": "sendBubbleMessage",
                "action": "recommened.misscall",
                "params": "{\"calltype\":1,\"duration\":0,\"reason\":2}"
            }
        });
        let mm = parse_ws_msg_object(&missed_video, "111", false).expect("parse missed video");
        assert_eq!(mm.content, "📹 Cuộc gọi video đến — Cuộc gọi nhỡ");

        let typing_payload = json!({
            "data": {
                "controls": [{
                    "content": {
                        "act_type": "typing",
                        "data": "{\"fromUid\":\"222\",\"status\":1}"
                    }
                }]
            }
        });
        let evs = extract_typing_events(CMD_CTRL_ACTION, &typing_payload);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].thread_id, "222");
        assert_eq!(evs[0].uid, "222");
        assert!(evs[0].is_typing);

        let react_ev = WsEvent {
            cmd: 612,
            sub_cmd: 0,
            version: 1,
            payload: json!({
                "data": {
                    "reacts": [{
                        "uidFrom": "222",
                        "idTo": "111",
                        "dName": "An",
                        "ts": "1700000900000",
                        "content": "{\"rMsg\":[{\"gMsgID\":\"5001\",\"cMsgID\":\"9001\"}],\"rIcon\":\"/-heart\",\"rType\":5}"
                    }],
                    "reactGroups": [{
                        "uidFrom": "333",
                        "idTo": "999001",
                        "dName": "Bình",
                        "ts": "1700000901000",
                        "content": "{\"rMsg\":[{\"gMsgID\":\"5002\",\"cMsgID\":\"9002\"}],\"rIcon\":\"/-strong\",\"rType\":3}"
                    }]
                }
            }),
        };
        let reacts = extract_ws_reactions(&react_ev, "111");
        assert_eq!(reacts.len(), 2);
        assert_eq!(reacts[0].thread_id, "222");
        assert_eq!(reacts[0].reaction_key, "heart");
        assert_eq!(reacts[0].emoji, "❤️");
        assert!(!reacts[0].is_group);
        assert_eq!(reacts[1].thread_id, "999001");
        assert!(reacts[1].is_group);
        assert_eq!(reacts[1].reaction_key, "like");
        assert_eq!(reacts[1].emoji, "👍");
    }

    #[test]
    fn parses_ecard_birthday_with_description_params_and_thumb() {
        let raw = json!({
            "msgId": "8801",
            "uidFrom": "222",
            "idTo": "999",
            "dName": "Zalo",
            "msgType": "chat.ecard",
            "ts": "1700000950000",
            "content": {
                "title": "Chúc mừng sinh nhật Bảo Thuận!",
                "description": "Chúc bạn tuổi mới nhiều sức khỏe và thành công",
                "thumb": "https://f1-zpg-r.zdn.vn/bday_card.jpg",
                "href": "https://zalo.me/bday/123",
                "params": "{\"wish\":\"Luôn vui vẻ nhé!\"}"
            }
        });
        let msg = parse_ws_msg_object(&raw, "111", true).expect("parse ecard");
        assert!(msg.content.contains("Chúc mừng sinh nhật Bảo Thuận!"));
        assert!(msg.content.contains("Chúc bạn tuổi mới"));
        assert!(msg.content.contains("Luôn vui vẻ nhé!"));
        assert_eq!(
            msg.media_thumb_url.as_deref(),
            Some("https://f1-zpg-r.zdn.vn/bday_card.jpg")
        );

        let reminder_card = json!({
            "msgId": "8802",
            "uidFrom": "222",
            "idTo": "999",
            "dName": "Zalo",
            "msgType": "chat.ecard",
            "ts": "1700000951000",
            "content": {
                "title": "⏰ HÀNG MỚI - TRƯNG BÀY",
                "description": "Kiểm kho lúc 08:30 sáng nay"
            }
        });
        let rm = parse_ws_msg_object(&reminder_card, "111", true).expect("parse reminder ecard");
        assert!(rm.content.contains("⏰ HÀNG MỚI - TRƯNG BÀY"));
        assert!(rm.content.contains("Kiểm kho lúc 08:30 sáng nay"));
    }

    #[test]
    fn extracts_dob_md_from_sdob_and_unix_timestamp() {
        assert_eq!(extract_dob_md(&json!({"sdob": "25/12/1995"})), "25/12");
        assert_eq!(extract_dob_md(&json!({"sdob": "1995-03-08"})), "08/03");
        // 2000-12-25 00:00:00 UTC+7 = 2000-12-24 17:00:00 UTC = 977677200
        assert_eq!(extract_dob_md(&json!({"dob": 977677200})), "25/12");
        assert_eq!(extract_dob_md(&json!({"dob": 0})), "");
    }

    #[test]
    fn builds_seen_payload_and_extracts_ws_seen_sync_from_iphone() {
        let payload_dm = build_seen_msg_infos_json(
            "222",
            false,
            &[SeenMsgTarget {
                msg_id: "7001".into(),
                cli_msg_id: "8001".into(),
                sender_id: "222".into(),
                msg_type: "webchat".into(),
                ts_ms: 1_700_000_000_000,
            }],
        );
        let parsed_dm: Value = serde_json::from_str(&payload_dm).expect("json");
        assert_eq!(parsed_dm["senderId"], "222");
        assert_eq!(parsed_dm["data"][0]["gmi"], "7001");
        assert_eq!(parsed_dm["data"][0]["cmi"], "8001");

        let payload_grp = build_seen_msg_infos_json(
            "999001",
            true,
            &[SeenMsgTarget {
                msg_id: "7002".into(),
                cli_msg_id: "8002".into(),
                sender_id: "333".into(),
                msg_type: "webchat".into(),
                ts_ms: 1_700_000_000_500,
            }],
        );
        let parsed_grp: Value = serde_json::from_str(&payload_grp).expect("json");
        assert_eq!(parsed_grp["grid"], "999001");

        // Group seen from iPhone (seenUids includes own_uid "111")
        let grp_ev = WsEvent {
            cmd: CMD_SEEN_GROUP,
            sub_cmd: 0,
            version: 1,
            payload: json!({
                "data": {
                    "seenMsgs": [{
                        "idTo": "999001",
                        "seenUids": ["111", "333"]
                    }]
                }
            }),
        };
        assert_eq!(
            extract_ws_seen_sync(&grp_ev, "111"),
            vec![SeenSyncEvent::MarkRead {
                thread_id: "999001".into(),
                is_group: true
            }]
        );

        // Peer "222" seeing MY message (uidFrom="222", idTo="111") must NOT emit own MarkRead
        let peer_saw_mine = WsEvent {
            cmd: CMD_SEEN_1_1,
            sub_cmd: 0,
            version: 1,
            payload: json!({
                "data": {
                    "seenMsgs": [{
                        "uidFrom": "222",
                        "idTo": "111"
                    }]
                }
            }),
        };
        assert!(extract_ws_seen_sync(&peer_saw_mine, "111").is_empty());

        // Control event from iPhone marking thread read & unread
        let ctrl_ev = WsEvent {
            cmd: CMD_CTRL_ACTION,
            sub_cmd: 0,
            version: 1,
            payload: json!({
                "data": {
                    "controls": [
                        {
                            "content": {
                                "act_type": "seen_msg",
                                "data": "{\"idTo\":\"222\"}"
                            }
                        },
                        {
                            "content": {
                                "act_type": "mark_unread",
                                "data": "{\"grid\":\"999002\",\"isUnread\":true}"
                            }
                        }
                    ]
                }
            }),
        };
        assert_eq!(
            extract_ws_seen_sync(&ctrl_ev, "111"),
            vec![
                SeenSyncEvent::MarkRead {
                    thread_id: "222".into(),
                    is_group: false
                },
                SeenSyncEvent::MarkUnread {
                    thread_id: "999002".into(),
                    is_group: true
                },
            ]
        );
    }

    #[test]
    fn builds_group_mention_payload_with_all_and_user_entries() {
        let mentions = vec![
            MentionSpec::all(0, 4),
            MentionSpec::user("123456", 5, 11),
        ];
        let payload = build_group_mention_payload(
            "g999",
            "@All @Bảo Thuận họp nhé",
            &mentions,
            1700000000000,
            "imei-test",
        );
        assert_eq!(payload.get("grid").and_then(Value::as_str), Some("g999"));
        assert_eq!(
            payload.get("visibility").and_then(Value::as_i64),
            Some(0)
        );
        let raw_info = payload
            .get("mentionInfo")
            .and_then(Value::as_str)
            .expect("mentionInfo json string");
        let parsed: Vec<Value> = serde_json::from_str(raw_info).expect("valid json array");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0]["uid"], "-1");
        assert_eq!(parsed[0]["type"], 1);
        assert_eq!(parsed[0]["pos"], 0);
        assert_eq!(parsed[0]["len"], 4);
        assert_eq!(parsed[1]["uid"], "123456");
        assert_eq!(parsed[1]["type"], 0);
        assert_eq!(parsed[1]["pos"], 5);
        assert_eq!(parsed[1]["len"], 11);
    }
}
