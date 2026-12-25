//! Recent conversations, WS cursor persistence, and lazy-loaded thread history sync.

use std::collections::HashMap;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::chat::{check_decrypted_error, parse_ws_msg_object, ChatMessage, ThreadInfo};
use crate::session::{obj, value_as_string, Session};
use crate::socket::WsCursorMap;

/// Serialize `WsCursorMap` (`(cmd, sub_cmd) -> lastActionId`) into JSON for SQLite `sync_kv`.
pub fn serialize_cursors(cursors: &WsCursorMap) -> Result<String> {
    let mut map = serde_json::Map::new();
    for ((cmd, sub), val) in cursors {
        map.insert(format!("{cmd}:{sub}"), val.clone());
    }
    Ok(serde_json::to_string(&map)?)
}

/// Deserialize `WsCursorMap` from JSON stored in SQLite `sync_kv`.
pub fn deserialize_cursors(raw: &str) -> WsCursorMap {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (k, v) in map {
        if let Some((cmd_s, sub_s)) = k.split_once(':') {
            if let (Ok(cmd), Ok(sub)) = (cmd_s.parse::<u16>(), sub_s.parse::<u8>()) {
                out.insert((cmd, sub), v);
            }
        }
    }
    out
}

/// Fetch recent/pinned/archived conversation previews from `/api/conversation/getall`
/// (with soft fallback if the account/endpoint returns an alternate schema).
pub async fn get_recent_conversations(session: &Session) -> Result<Vec<ThreadInfo>> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let body = obj(&[
        ("version", json!(1)),
        ("imei", json!(session.imei)),
    ]);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}/api/conversation/getall?{}&params={enc}",
        session.domains.conversation,
        session.common_params()
    );
    let raw = session.get(&url).await?;
    let resp = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&resp)?;
    Ok(parse_recent_conversations(&resp))
}

/// Paginated cloud message history page from `/api/cm/getrecentv2` or `/api/cm/getoldv2`
/// (supported for Group conversations and "Cloud của tôi" / `send2me_id`).
#[derive(Debug, Clone)]
pub struct CloudHistoryPage {
    pub messages: Vec<ChatMessage>,
    pub has_more: bool,
    pub is_old: bool,
    pub next_cursor: Option<String>,
}

/// Batch-query `/api/preloadconvers/get-last-msgs` (up to 25 threads per request, anti-ban paced)
/// to populate latest messages across 1-1 and group conversations on launch/refresh.
pub async fn preload_last_messages(
    session: &Session,
    threads: &[(String, bool)],
) -> Result<Vec<ChatMessage>> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let own_uid = session.own_uid();
    let mut all_msgs = Vec::new();

    for chunk in threads.chunks(25) {
        let mut map = serde_json::Map::new();
        for (id, is_group) in chunk {
            let clean = id
                .trim()
                .trim_start_matches("group_")
                .trim_start_matches('g')
                .trim_start_matches('G');
            if clean.is_empty() || !clean.bytes().all(|b| b.is_ascii_digit()) || clean == "0" {
                continue;
            }
            let key = if *is_group {
                format!("{clean}_1")
            } else {
                format!("{clean}_0")
            };
            map.insert(key, json!("1"));
        }
        if map.is_empty() {
            continue;
        }

        session.pacer.wait_batch().await;
        let map_str = serde_json::to_string(&map)?;
        let body = obj(&[
            ("threadIdLocalMsgId", json!(map_str)),
            ("imei", json!(session.imei)),
        ]);
        let enc = session.encoded_params(&body)?;
        let url = format!(
            "{}/api/preloadconvers/get-last-msgs?{}&params={enc}",
            session.domains.conversation,
            session.common_params()
        );
        let raw = session.get(&url).await?;
        let resp = session.maybe_decrypt(raw, session.session_key_bytes());
        check_decrypted_error(&resp)?;
        all_msgs.extend(parse_preload_last_msgs(&resp, &own_uid));
    }

    Ok(all_msgs)
}

/// Fetch one page (up to 50 messages) of Group or "Cloud của tôi" history via
/// `/api/cm/getrecentv2` (initial / recent) or `/api/cm/getoldv2` (walking backwards).
pub async fn fetch_cloud_messages_page(
    session: &Session,
    conv_id: &str,
    before_global_msg_id: Option<&str>,
    is_old: bool,
    count: u32,
) -> Result<CloudHistoryPage> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    let clean_id = conv_id
        .trim()
        .trim_start_matches("group_")
        .trim_start_matches('g')
        .trim_start_matches('G');
    if clean_id.is_empty() || !clean_id.bytes().all(|b| b.is_ascii_digit()) {
        bail!("ID hội thoại không hợp lệ để tải lịch sử đám mây: {conv_id}");
    }

    let is_send2me = session
        .login
        .as_ref()
        .map(|l| !l.send2me_id.is_empty() && l.send2me_id == clean_id)
        .unwrap_or(false);

    let cursor = before_global_msg_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0" && s.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or("9223372036854775808");

    session.pacer.wait_batch().await;
    let mut map = serde_json::Map::new();
    map.insert("groupId".into(), json!(clean_id));
    map.insert("globalMsgId".into(), json!(cursor));
    map.insert("count".into(), json!(count.clamp(10, 50)));
    map.insert("msgIds".into(), json!([]));
    map.insert("imei".into(), json!(session.imei));
    if is_send2me {
        map.insert("isOA".into(), json!(1));
    }
    map.insert("src".into(), json!(if is_old { 3 } else { 1 }));

    let enc = session.encoded_params(&Value::Object(map))?;
    let ep = if is_old {
        "/api/cm/getoldv2"
    } else {
        "/api/cm/getrecentv2"
    };
    let host = if session.domains.cloud_msg.trim().is_empty() {
        "https://tt-group-cm.api.zaloapp.com"
    } else {
        session.domains.cloud_msg.trim_end_matches('/')
    };
    let url = format!("{host}{ep}?{}&params={enc}&nretry=0", session.common_params());
    let raw = session.get(&url).await?;
    let mut resp = session.maybe_decrypt(raw, session.session_key_bytes());
    if let Some(d_str) = resp.get("data").and_then(Value::as_str) {
        let trimmed = d_str.trim();
        if (trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        {
            if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                resp["data"] = parsed;
            }
        }
    }
    check_decrypted_error(&resp)?;

    let own_uid = session.own_uid();
    Ok(parse_cloud_messages_page(&resp, &own_uid, !is_send2me))
}

pub fn parse_preload_last_msgs(resp: &Value, own_uid: &str) -> Vec<ChatMessage> {
    let parsed_str_data = resp
        .get("data")
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok());
    let mut node = parsed_str_data
        .as_ref()
        .unwrap_or_else(|| resp.get("data").unwrap_or(resp));
    if let Some(inner) = node.get("data").filter(|v| v.is_object() || v.is_array()) {
        node = inner;
    }

    let mut out = Vec::new();
    if let Some(arr) = node.as_array() {
        for item in arr {
            let is_grp = item
                .get("groupId")
                .or_else(|| item.get("grid"))
                .is_some();
            if let Some(m) = parse_ws_msg_object(item, own_uid, is_grp) {
                out.push(m);
            }
        }
    } else if let Some(obj) = node.as_object() {
        for (key, is_grp) in [
            ("msgs", false),
            ("groupMsgs", true),
            ("allmsgs", false),
            ("list", false),
        ] {
            if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                for item in arr {
                    if let Some(m) = parse_ws_msg_object(item, own_uid, is_grp) {
                        out.push(m);
                    }
                }
            }
        }
    }
    out
}

pub fn parse_cloud_messages_page(
    resp: &Value,
    own_uid: &str,
    is_group: bool,
) -> CloudHistoryPage {
    let data_node = resp
        .pointer("/data/data")
        .filter(|v| v.is_object())
        .or_else(|| resp.get("data").filter(|v| v.is_object()))
        .unwrap_or(resp);

    let has_more = data_node
        .get("hasMore")
        .and_then(|v| v.as_i64().or_else(|| v.as_bool().map(i64::from)))
        .unwrap_or(0)
        != 0;
    let is_old = data_node
        .get("isOld")
        .and_then(|v| v.as_i64().or_else(|| v.as_bool().map(i64::from)))
        .unwrap_or(0)
        != 0;
    let next_cursor = data_node
        .get("lastMsgId")
        .or_else(|| data_node.get("globalMsgId"))
        .and_then(value_as_string)
        .filter(|s| !s.is_empty() && s != "0");

    let mut messages = Vec::new();
    for key in ["msgs", "groupMsgs", "list", "items"] {
        if let Some(arr) = data_node.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(m) = parse_ws_msg_object(item, own_uid, is_group) {
                    messages.push(m);
                }
            }
        }
    }
    if messages.is_empty() {
        if let Some(arr) = data_node.as_array() {
            for item in arr {
                if let Some(m) = parse_ws_msg_object(item, own_uid, is_group) {
                    messages.push(m);
                }
            }
        }
    }

    CloudHistoryPage {
        messages,
        has_more,
        is_old,
        next_cursor,
    }
}

/// Lazy-load older message history for a specific 1-1 or group thread.
///
/// Designed for on-demand pagination ("Tải thêm tin cũ") with `wait_batch()` anti-ban pacing.
pub async fn fetch_thread_history(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    before_msg_id: Option<&str>,
    count: usize,
) -> Result<Vec<ChatMessage>> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    session.pacer.wait_batch().await;
    let clamped_count = count.clamp(10, 50);
    let last_msg_id = before_msg_id.unwrap_or("0");

    let (base, path, body) = if is_group {
        (
            session.domains.group.as_str(),
            "/api/group/getmsg",
            obj(&[
                ("grid", json!(thread_id)),
                ("msgId", json!(last_msg_id)),
                ("count", json!(clamped_count)),
                ("imei", json!(session.imei)),
            ]),
        )
    } else {
        (
            session.domains.chat.as_str(),
            "/api/message/getmsg",
            obj(&[
                ("toid", json!(thread_id)),
                ("msgId", json!(last_msg_id)),
                ("count", json!(clamped_count)),
                ("imei", json!(session.imei)),
            ]),
        )
    };

    let enc = session.encoded_params(&body)?;
    let url = format!("{base}{path}?{}&params={enc}", session.common_params());
    let raw = session.get(&url).await?;
    let resp = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&resp)?;

    let own_uid = session.own_uid();
    Ok(parse_history_response(&resp, &own_uid, is_group))
}

pub fn parse_recent_conversations(resp: &Value) -> Vec<ThreadInfo> {
    let root = resp.get("data").unwrap_or(resp);
    let candidates = [
        root.get("conversations"),
        root.get("chats"),
        root.get("items"),
        root.get("list"),
        if root.is_array() { Some(root) } else { None },
    ];
    let mut out = Vec::new();
    for arr in candidates.into_iter().flatten().filter_map(Value::as_array) {
        for item in arr {
            let Some(id) = item
                .get("id")
                .or_else(|| item.get("threadId"))
                .or_else(|| item.get("uid"))
                .or_else(|| item.get("grid"))
                .and_then(value_as_string)
            else {
                continue;
            };
            let is_group = item
                .get("type")
                .and_then(Value::as_i64)
                .map(|t| t == 1)
                .or_else(|| item.get("isGroup").and_then(Value::as_bool))
                .unwrap_or(false);
            let name = item
                .get("name")
                .or_else(|| item.get("displayName"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let avatar = item
                .get("avatar")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let last_preview = item
                .get("lastMsg")
                .or_else(|| item.get("preview"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let last_ts_ms = item
                .get("lastTs")
                .or_else(|| item.get("ts"))
                .and_then(value_as_string)
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);

            out.push(ThreadInfo {
                id,
                name,
                avatar,
                is_group,
                last_preview,
                last_ts_ms,
                meta_version: String::new(),
                dob_md: String::new(),
            });
        }
    }
    out
}

pub fn parse_history_response(
    resp: &Value,
    own_uid: &str,
    is_group: bool,
) -> Vec<ChatMessage> {
    let root = resp.get("data").unwrap_or(resp);
    let arr = root
        .get("msgs")
        .or_else(|| root.get("groupMsgs"))
        .or_else(|| root.get("list"))
        .and_then(Value::as_array)
        .or_else(|| root.as_array());

    let Some(items) = arr else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|m| parse_ws_msg_object(m, own_uid, is_group))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_map_json_roundtrip() {
        let mut cursors = HashMap::new();
        cursors.insert((510, 0), json!("987654321"));
        cursors.insert((511, 1), json!(42));

        let raw = serialize_cursors(&cursors).expect("serialize");
        let parsed = deserialize_cursors(&raw);
        assert_eq!(parsed.get(&(510, 0)), Some(&json!("987654321")));
        assert_eq!(parsed.get(&(511, 1)), Some(&json!(42)));
    }

    #[test]
    fn parses_recent_conversations_and_history() {
        let conv_resp = json!({
            "error_code": 0,
            "data": {
                "conversations": [
                    {"id": "g1", "name": "Nhóm Dev", "type": 1, "lastTs": "1700001000000", "lastMsg": "Hello"}
                ]
            }
        });
        let threads = parse_recent_conversations(&conv_resp);
        assert_eq!(threads.len(), 1);
        assert!(threads[0].is_group);
        assert_eq!(threads[0].last_ts_ms, 1_700_001_000_000);

        let hist_resp = json!({
            "error_code": 0,
            "data": {
                "msgs": [
                    {"msgId": "m10", "uidFrom": "u2", "idTo": "u1", "dName": "Minh", "msgType": "webchat", "ts": "1700000500000", "content": "Tin cũ"}
                ]
            }
        });
        let msgs = parse_history_response(&hist_resp, "u1", false);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "Tin cũ");
    }

    #[test]
    fn parses_preload_last_msgs_and_cloud_history_pages() {
        let preload_resp = json!({
            "error_code": 0,
            "data": {
                "msgs": [
                    {"msgId": "1001", "uidFrom": "u2", "idTo": "u1", "dName": "An", "msgType": "webchat", "ts": "1700001000000", "content": "Chào bạn"}
                ],
                "groupMsgs": [
                    {"msgId": "2001", "uidFrom": "u3", "idTo": "g99", "dName": "Bình", "msgType": "webchat", "ts": "1700002000000", "content": "Tin nhóm mới"}
                ]
            }
        });
        let preloaded = parse_preload_last_msgs(&preload_resp, "u1");
        assert_eq!(preloaded.len(), 2);
        assert_eq!(preloaded[0].content, "Chào bạn");
        assert!(preloaded[1].is_group);

        let cloud_resp = json!({
            "error_code": 0,
            "data": {
                "hasMore": 1,
                "isOld": 1,
                "lastMsgId": "550001",
                "msgs": [
                    {"msgId": "550002", "uidFrom": "u3", "idTo": "g99", "dName": "Bình", "msgType": "webchat", "ts": "1700000100000", "content": "Tin lịch sử nhóm"}
                ]
            }
        });
        let page = parse_cloud_messages_page(&cloud_resp, "u1", true);
        assert!(page.has_more);
        assert!(page.is_old);
        assert_eq!(page.next_cursor.as_deref(), Some("550001"));
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].content, "Tin lịch sử nhóm");
    }
}
