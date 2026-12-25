//! Pure-Rust Zalo Phone Sync V2 protocol:
//! - Outbound WS `cmd 590` (requestSync), `cmd 591` (ackDelete), `cmd 592` (mobileWakeUp) builders
//! - Inbound WS `cmd 601` (`transfer_sync2` / `transfer_msg`) control event parser
//! - Bounded payload decompression (`zstd` pure-Rust `ruzstd` / `gzip` / `zlib` / raw)
//! - Protobuf decoders for `Sync2.Conversation.SyncChunk` and `Sync2.Message.SyncChunk`
//! - Global noised ID decryption (`GET /api/gid/decrypt`) & `ChatMessage` conversion

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use anyhow::{bail, Result};
use rand::Rng;
use serde::Serialize;
use serde_json::{json, Value};

use crate::chat::{format_call_bubble_text, ChatMessage};
use crate::session::Session;
use crate::socket::{CMD_CTRL_PULL_CTRL, CMD_FILE_DONE};

pub const CMD_SYNC_REQUEST: u16 = 590;
pub const CMD_SYNC_ACK_DELETE: u16 = 591;
pub const CMD_SYNC_MOBILE_WAKE_UP: u16 = 592;

pub const SYNC_DISPOSE_USER_CANCEL: u8 = 0;
pub const SYNC_DISPOSE_SUCCESS: u8 = 1;
pub const SYNC_DISPOSE_ERROR: u8 = 2;
pub const SYNC_DISPOSE_OUTDATED: u8 = 3;

pub const SYNC2_MAX_QUERIES_PER_REQUEST: usize = 25;
pub const SYNC2_MAX_TS_RANGE_END: i64 = 9_007_199_254_740_991;
pub const SYNC2_DEFAULT_BATCH_SIZE: u32 = 2_000;
pub const MAX_SYNC_PAYLOAD_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
/// Keep GET `/api/gid/decrypt?params=...` safely under 1.5 KB to avoid HTTP 414 URI Too Long.
const SYNC_GID_CHUNK_SIZE: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sync2RequestType {
    Conversation,
    Message,
}

impl Sync2RequestType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Message => "message",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Sync2QuerySpec {
    pub partition: String,
    pub from: i64,
    pub to: i64,
    pub limit: i64,
}

#[derive(Debug, Clone)]
pub enum SyncControlEvent {
    TransferAfterLogin {
        temp_key: String,
    },
    WaitingConfirmOnPhone {
        sync_id: String,
    },
    MobileActive {
        sync_id: String,
    },
    MobileIdle {
        sync_id: String,
    },
    UserConfirmed {
        sync_id: Option<String>,
    },
    UserRejected {
        sync_id: Option<String>,
    },
    UserCancelled {
        sync_id: Option<String>,
    },
    MobileBusyRestoring {
        sync_id: Option<String>,
    },
    MobileLowStorage {
        sync_id: String,
    },
    MobileLogout {
        sync_id: String,
    },
    BatchReady {
        url: String,
        sync_id: String,
        batch_type: u8,
        idx: Option<u32>,
        is_last: bool,
    },
    EmptyDone {
        sync_id: String,
    },
    SyncError {
        sync_id: String,
        err: i64,
        message: String,
        is_last: bool,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sync2ConversationRecord {
    pub conv_id: String,
    pub conv_type: u32,
    pub responded_by_me: bool,
    pub last_ts: u64,
    pub last_global_id: String,
    pub last_client_id: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Sync2ConversationChunk {
    pub platform: u32,
    pub conversations: Vec<Sync2ConversationRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct Sync2Attach {
    pub attach_type: Option<String>,
    pub ext_info: Option<String>,
    pub action: Option<String>,
    pub params: Option<String>,
    pub title: Option<String>,
    pub href: Option<String>,
    pub thumb: Option<String>,
    pub description: Option<String>,
    pub cat_id: Option<i32>,
    pub id: Option<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct Sync2Quote {
    pub owner_id: String,
    pub from_d: String,
    pub msg: String,
}

#[derive(Debug, Clone, Default)]
pub struct Sync2MetaData {
    pub attachs: Vec<Sync2Attach>,
    pub quote: Option<Sync2Quote>,
}

#[derive(Debug, Clone, Default)]
pub struct Sync2MessageRecord {
    pub sender_id: String,
    pub client_id: u64,
    pub msg_status: u32,
    pub msg_type: i32,
    pub timestamp: u64,
    pub global_id: String,
    pub content: String,
    pub meta: Option<Sync2MetaData>,
}

#[derive(Debug, Clone, Default)]
pub struct Sync2PartitionRecord {
    pub id: String,
    pub messages: Vec<Sync2MessageRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct Sync2MessageChunk {
    pub platform: u32,
    pub partitions: Vec<Sync2PartitionRecord>,
}

pub fn random_sync_id(len: usize) -> String {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

/// Build the `{ reqId, data }` JSON body for WS `cmd 590` (`SYNC_MESSAGE.REQUEST`).
#[allow(clippy::too_many_arguments)]
pub fn build_sync_v2_ws_request(
    req_id: &str,
    sync_id: &str,
    ik_pub_b64: &str,
    ek_pub_b64: &str,
    temp_key: &str,
    device_name: &str,
    req_type: Sync2RequestType,
    ussidx: u64,
    queries: &[Sync2QuerySpec],
) -> Value {
    let priority = if req_type == Sync2RequestType::Conversation {
        0u8
    } else {
        1u8
    };
    json!({
        "reqId": req_id,
        "data": {
            "syncId": sync_id,
            "syncType": 0,
            "ek": ek_pub_b64,
            "ik": ik_pub_b64,
            "toDevice": 0,
            "tempKey": temp_key,
            "deviceName": device_name,
            "req": {
                "type": req_type.as_str(),
                "priority": priority,
                "queries": queries,
                "batchSize": SYNC2_DEFAULT_BATCH_SIZE
            },
            "ver": 1,
            "ussidx": ussidx
        }
    })
}

/// Build the `{ reqId, data: { syncId, toDevice: 0, reason } }` body for WS `cmd 591`.
pub fn build_sync_ack_delete_body(sync_id: &str, reason: u8, req_id: &str) -> Value {
    json!({
        "reqId": req_id,
        "data": {
            "syncId": sync_id,
            "toDevice": 0,
            "reason": reason
        }
    })
}

/// Build the `{ syncId, toDevice: 0, reqId }` body for WS `cmd 592`.
pub fn build_mobile_wakeup_body(sync_id: &str, req_id: &str) -> Value {
    json!({
        "syncId": sync_id,
        "toDevice": 0,
        "reqId": req_id
    })
}

/// Extract typed Sync V2 control events from an inbound WS `cmd 601`/`603` payload.
pub fn extract_sync_control_events(cmd: u16, payload: &Value) -> Vec<SyncControlEvent> {
    if !matches!(cmd, CMD_FILE_DONE | CMD_CTRL_PULL_CTRL) {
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
        if !matches!(act_type, "transfer_sync2" | "transfer_msg" | "syncmsgmb") {
            continue;
        }
        let act = c.get("act").and_then(Value::as_str).unwrap_or_default();
        let parsed: Value = match c.get("data") {
            Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
            Some(v) => v.clone(),
            None => Value::Null,
        };
        let opt_sid = parsed
            .get("syncId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let sid = opt_sid.clone().unwrap_or_default();

        match act {
            "transfer_after_login" => {
                if let Some(tk) = parsed
                    .get("temp_key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.push(SyncControlEvent::TransferAfterLogin {
                        temp_key: tk.to_string(),
                    });
                }
            }
            "user_confirm" => {
                let ua = parse_json_i64(parsed.get("user_action")).unwrap_or(-1);
                match ua {
                    1 | 3 => out.push(SyncControlEvent::UserConfirmed { sync_id: opt_sid }),
                    2 => out.push(SyncControlEvent::MobileBusyRestoring { sync_id: opt_sid }),
                    0 => out.push(SyncControlEvent::UserRejected { sync_id: opt_sid }),
                    _ => {}
                }
            }
            "transfer_status" => {
                let st = parse_json_i64(parsed.get("status")).unwrap_or(-1);
                match st {
                    1 => out.push(SyncControlEvent::MobileActive { sync_id: sid }),
                    2 => out.push(SyncControlEvent::MobileIdle { sync_id: sid }),
                    3 => out.push(SyncControlEvent::WaitingConfirmOnPhone { sync_id: sid }),
                    4 | 5 => out.push(SyncControlEvent::UserConfirmed { sync_id: opt_sid }),
                    6 => out.push(SyncControlEvent::UserRejected { sync_id: opt_sid }),
                    7 => out.push(SyncControlEvent::UserCancelled { sync_id: opt_sid }),
                    8 => out.push(SyncControlEvent::MobileBusyRestoring { sync_id: opt_sid }),
                    9 => out.push(SyncControlEvent::MobileLowStorage { sync_id: sid }),
                    10 => out.push(SyncControlEvent::MobileLogout { sync_id: sid }),
                    _ => {}
                }
            }
            "upload_batch" if act_type == "transfer_sync2" => {
                let err = parse_json_i64(parsed.get("err").or_else(|| parsed.get("errorCode")))
                    .unwrap_or(0);
                let is_last = parse_json_bool(parsed.get("isLast"));
                let idx = parse_json_i64(parsed.get("idx")).and_then(|v| u32::try_from(v).ok());
                let batch_type = parse_json_i64(parsed.get("batchType"))
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or(1);
                let url = parsed
                    .get("msgUrl")
                    .or_else(|| parsed.get("url"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();

                if err != 0 {
                    let message = parsed
                        .get("message")
                        .or_else(|| parsed.get("errMsg"))
                        .and_then(Value::as_str)
                        .unwrap_or("Lỗi đồng bộ từ điện thoại")
                        .to_string();
                    out.push(SyncControlEvent::SyncError {
                        sync_id: sid,
                        err,
                        message,
                        is_last,
                    });
                } else if !url.is_empty() {
                    out.push(SyncControlEvent::BatchReady {
                        url,
                        sync_id: sid,
                        batch_type,
                        idx,
                        is_last,
                    });
                } else if is_last {
                    out.push(SyncControlEvent::EmptyDone { sync_id: sid });
                }
            }
            "transfer_error" => {
                let err = parse_json_i64(parsed.get("err").or_else(|| parsed.get("errorCode")))
                    .unwrap_or(-1);
                let message = parsed
                    .get("message")
                    .or_else(|| parsed.get("errMsg"))
                    .and_then(Value::as_str)
                    .unwrap_or("Lỗi đồng bộ từ điện thoại")
                    .to_string();
                out.push(SyncControlEvent::SyncError {
                    sync_id: sid,
                    err,
                    message,
                    is_last: true,
                });
            }
            _ => {}
        }
    }
    out
}

/// Resolve base32 global noised IDs via `GET {profile}/api/gid/decrypt` in 25-ID chunks.
pub async fn decrypt_global_noise_ids(
    session: &Session,
    global_uids: &[String],
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if !session.is_logged_in() || global_uids.is_empty() {
        return out;
    }
    for chunk in global_uids.chunks(SYNC_GID_CHUNK_SIZE) {
        session.pacer.wait_batch().await;
        let inner = serde_json::to_string(chunk).unwrap_or_else(|_| "[]".into());
        let body = json!({ "globalUids": inner });
        let Ok(enc) = session.encoded_params(&body) else {
            continue;
        };
        let url = format!(
            "{}/api/gid/decrypt?{}&params={enc}",
            session.domains.profile,
            session.common_params()
        );
        match session.get(&url).await {
            Ok(raw) => {
                let dec = session.maybe_decrypt(raw, session.session_key_bytes());
                out.extend(parse_decrypt_global_noise_ids(&dec));
            }
            Err(e) => {
                tracing::warn!("/api/gid/decrypt chunk ({} ids) failed: {e}", chunk.len());
            }
        }
    }
    out
}

/// Fetch `(global_id -> local_uid, local_uid -> display_name)` for a batch of numeric UIDs
/// via `POST /api/social/friend/getprofiles/v2`. Always useful for resolving the user's own
/// `globalId` (`own_uid`) and group member display names.
pub async fn fetch_profiles_and_global_ids(
    session: &Session,
    uids: &[String],
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut global_to_local = HashMap::new();
    let mut uid_to_name = HashMap::new();
    if !session.is_logged_in() || uids.is_empty() {
        return (global_to_local, uid_to_name);
    }
    let clean_uids: Vec<String> = uids
        .iter()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty() && u.bytes().all(|b| b.is_ascii_digit()))
        .collect();
    for chunk in clean_uids.chunks(40) {
        session.pacer.wait_batch().await;
        let pversion_map: Vec<String> = chunk.iter().map(|u| format!("{u}_0")).collect();
        let body = json!({
            "phonebook_version": 0,
            "friend_pversion_map": pversion_map,
            "avatar_size": 120,
            "language": "vi",
            "show_online_status": 1,
            "imei": session.imei,
        });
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
            for (uid, pval) in changed {
                let clean_uid = uid.split('_').next().unwrap_or(uid).trim().to_string();
                if clean_uid.is_empty() {
                    continue;
                }
                if let Some(gid) = pval
                    .get("globalId")
                    .and_then(|g| {
                        g.as_str()
                            .map(|s| s.trim().to_string())
                            .or_else(|| g.as_i64().map(|n| n.to_string()))
                            .or_else(|| g.as_u64().map(|n| n.to_string()))
                    })
                    .filter(|s| !s.is_empty() && s != "0" && s != "-1")
                {
                    global_to_local.insert(gid, clean_uid.clone());
                }
                if let Some(name) = pval
                    .get("displayName")
                    .or_else(|| pval.get("zaloName"))
                    .or_else(|| pval.get("username"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    uid_to_name.insert(clean_uid, name.to_string());
                }
            }
        }
    }
    (global_to_local, uid_to_name)
}

pub fn parse_decrypt_global_noise_ids(dec: &Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let data = dec.get("data").unwrap_or(dec);
    if let Some(obj) = data.as_object() {
        for (global, val) in obj {
            let local = match val {
                Value::String(s) => s.trim().to_string(),
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            if !global.trim().is_empty() && !local.is_empty() && local != "0" {
                out.insert(global.trim().to_string(), local);
            }
        }
    }
    out
}

/// Resolve local thread IDs (`(thread_id, is_group)`) into authentic Sync V2 partitions
/// (`oneone/<globalId>` / `group/<globalId>`) using `getprofiles/v2` (`profile.globalId`)
/// and `getmg-v2` (`groupInfo.globalId`), plus the `globalId -> local_id` map.
///
/// Never sends local numeric IDs or `/api/znoise` IDs, which cause iPhone to reject
/// partitions with `transfer_error err=999`.
pub async fn resolve_thread_global_partitions(
    session: &Session,
    threads: &[(String, bool)],
) -> (Vec<String>, HashMap<String, String>) {
    let mut partitions = Vec::new();
    let mut noise_map = HashMap::new();
    if !session.is_logged_in() || threads.is_empty() {
        return (partitions, noise_map);
    }

    let own_uid = session.own_uid();
    let send2me_id = session
        .login
        .as_ref()
        .map(|l| l.send2me_id.trim().to_string())
        .unwrap_or_default();

    let mut fids: Vec<String> = Vec::new();
    let mut gids: Vec<String> = Vec::new();
    for (tid, is_group) in threads {
        let clean = tid
            .trim()
            .trim_start_matches("group_")
            .trim_start_matches('g')
            .trim_start_matches('G');
        if clean.is_empty()
            || (!send2me_id.is_empty() && clean == send2me_id)
            || (!own_uid.is_empty() && clean == own_uid)
        {
            continue;
        }
        if !clean.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if *is_group {
            if !gids.iter().any(|g| g == clean) {
                gids.push(clean.to_string());
            }
        } else if !fids.iter().any(|u| u == clean) {
            fids.push(clean.to_string());
        }
    }

    let extract_gid = |v: &Value| -> Option<String> {
        v.get("globalId")
            .and_then(|g| {
                g.as_str()
                    .map(|s| s.trim().to_string())
                    .or_else(|| g.as_i64().map(|n| n.to_string()))
                    .or_else(|| g.as_u64().map(|n| n.to_string()))
            })
            .filter(|id| !id.is_empty() && id != "0" && id != "-1")
    };

    // 1) Resolve 1-1 friends via POST /api/social/friend/getprofiles/v2
    let mut user_gids: HashMap<String, String> = HashMap::new();
    for chunk in fids.chunks(40) {
        session.pacer.wait_batch().await;
        let pversion_map: Vec<String> = chunk.iter().map(|u| format!("{u}_0")).collect();
        let body = json!({
            "phonebook_version": 0,
            "friend_pversion_map": pversion_map,
            "avatar_size": 120,
            "language": "vi",
            "show_online_status": 1,
            "imei": session.imei,
        });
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
            for (uid, pval) in changed {
                let clean_uid = uid.split('_').next().unwrap_or(uid).trim();
                if let Some(gid) = extract_gid(pval) {
                    user_gids.insert(clean_uid.to_string(), gid);
                }
            }
        }
    }

    // 2) Resolve groups via POST /api/group/getmg-v2
    let mut group_gids: HashMap<String, String> = HashMap::new();
    for chunk in gids.chunks(25) {
        session.pacer.wait_batch().await;
        let mut grid_ver_map = serde_json::Map::new();
        for g in chunk {
            grid_ver_map.insert(g.clone(), json!(0));
        }
        let body = json!({
            "gridVerMap": serde_json::to_string(&grid_ver_map).unwrap_or_else(|_| "{}".into()),
        });
        let Ok(enc) = session.encoded_params(&body) else {
            continue;
        };
        let url = format!(
            "{}/api/group/getmg-v2?{}",
            session.domains.group,
            session.common_params()
        );
        let Ok(raw) = session.post_form(&url, format!("params={enc}")).await else {
            continue;
        };
        let dec = session.maybe_decrypt(raw, session.session_key_bytes());
        if let Some(gmap) = dec
            .pointer("/data/gridInfoMap")
            .and_then(Value::as_object)
        {
            for (gid_local, gval) in gmap {
                if let Some(global_id) = extract_gid(gval) {
                    group_gids.insert(gid_local.trim().to_string(), global_id);
                }
            }
        }
    }

    let mut seen = HashSet::new();
    for (tid, is_group) in threads {
        let clean = tid
            .trim()
            .trim_start_matches("group_")
            .trim_start_matches('g')
            .trim_start_matches('G');
        if *is_group {
            if let Some(global_id) = group_gids.get(clean) {
                let p = format!("group/{global_id}");
                if seen.insert(p.clone()) {
                    partitions.push(p);
                }
                noise_map.insert(global_id.clone(), clean.to_string());
            }
        } else if let Some(global_id) = user_gids.get(clean) {
            let p = format!("oneone/{global_id}");
            if seen.insert(p.clone()) {
                partitions.push(p);
            }
            noise_map.insert(global_id.clone(), clean.to_string());
        }
    }

    (partitions, noise_map)
}

/// Auto-detect and decompress a Sync V2 payload (`zstd` / `gzip` / `zlib` / raw) up to `max_bytes`.
pub fn decompress_sync_payload_bounded(buf: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    if buf.len() >= 4 && buf[0..4] == [0x28, 0xb5, 0x2f, 0xfd] {
        let mut decoder = ruzstd::StreamingDecoder::new(Cursor::new(buf))
            .map_err(|e| anyhow::anyhow!("zstd header error: {e}"))?;
        return read_bounded(&mut decoder, max_bytes);
    }
    if buf.len() >= 2 && buf[0] == 0x1f && buf[1] == 0x8b {
        let mut decoder = flate2::read::GzDecoder::new(buf);
        return read_bounded(&mut decoder, max_bytes);
    }
    if buf.len() >= 2 && buf[0] == 0x78 {
        let mut decoder = flate2::read::ZlibDecoder::new(buf);
        if let Ok(decoded) = read_bounded(&mut decoder, max_bytes) {
            return Ok(decoded);
        }
    }
    if buf.len() > max_bytes {
        bail!("sync payload exceeds limit ({max_bytes} bytes)");
    }
    Ok(buf.to_vec())
}

fn read_bounded<R: Read>(reader: &mut R, max_bytes: usize) -> Result<Vec<u8>> {
    let cap = (max_bytes as u64).saturating_add(1);
    let mut out = Vec::new();
    reader.take(cap).read_to_end(&mut out)?;
    if out.len() > max_bytes {
        bail!("decompressed sync payload exceeded limit ({max_bytes} bytes)");
    }
    Ok(out)
}

/// Decode `Sync2.Conversation.SyncChunk` protobuf.
pub fn decode_sync2_conversation_chunk(bytes: &[u8]) -> Result<Sync2ConversationChunk> {
    let mut pos = 0usize;
    let mut chunk = Sync2ConversationChunk::default();
    while pos < bytes.len() {
        let tag = pb_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (1, 0) => chunk.platform = pb_varint(bytes, &mut pos)? as u32,
            (2, 2) => {
                let slice = pb_bytes(bytes, &mut pos)?;
                chunk
                    .conversations
                    .push(decode_sync2_conversation_record(slice)?);
            }
            (_, w) => pb_skip(bytes, w, &mut pos)?,
        }
    }
    Ok(chunk)
}

fn decode_sync2_conversation_record(bytes: &[u8]) -> Result<Sync2ConversationRecord> {
    let mut pos = 0usize;
    let mut rec = Sync2ConversationRecord::default();
    while pos < bytes.len() {
        let tag = pb_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (1, 2) => rec.conv_id = pb_string(bytes, &mut pos)?,
            (2, 0) => rec.conv_type = pb_varint(bytes, &mut pos)? as u32,
            (3, 0) => rec.responded_by_me = pb_varint(bytes, &mut pos)? != 0,
            (4, 0) => rec.last_ts = pb_varint(bytes, &mut pos)?,
            (5, 0) => rec.last_global_id = pb_varint(bytes, &mut pos)?.to_string(),
            (5, 2) => rec.last_global_id = pb_string(bytes, &mut pos)?,
            (6, 0) => rec.last_client_id = pb_varint(bytes, &mut pos)?,
            (_, w) => pb_skip(bytes, w, &mut pos)?,
        }
    }
    Ok(rec)
}

/// Decode `Sync2.Message.SyncChunk` protobuf.
pub fn decode_sync2_message_chunk(bytes: &[u8]) -> Result<Sync2MessageChunk> {
    let mut pos = 0usize;
    let mut chunk = Sync2MessageChunk::default();
    while pos < bytes.len() {
        let tag = pb_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (1, 0) => chunk.platform = pb_varint(bytes, &mut pos)? as u32,
            (2, 2) => {
                let slice = pb_bytes(bytes, &mut pos)?;
                chunk.partitions.push(decode_sync2_partition(slice)?);
            }
            (_, w) => pb_skip(bytes, w, &mut pos)?,
        }
    }
    Ok(chunk)
}

fn decode_sync2_partition(bytes: &[u8]) -> Result<Sync2PartitionRecord> {
    let mut pos = 0usize;
    let mut part = Sync2PartitionRecord::default();
    while pos < bytes.len() {
        let tag = pb_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (1, 2) => part.id = pb_string(bytes, &mut pos)?,
            (2, 2) => {
                let slice = pb_bytes(bytes, &mut pos)?;
                part.messages.push(decode_sync2_message(slice)?);
            }
            (_, w) => pb_skip(bytes, w, &mut pos)?,
        }
    }
    Ok(part)
}

fn decode_sync2_message(bytes: &[u8]) -> Result<Sync2MessageRecord> {
    let mut pos = 0usize;
    let mut msg = Sync2MessageRecord::default();
    while pos < bytes.len() {
        let tag = pb_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (1, 2) => msg.sender_id = pb_string(bytes, &mut pos)?,
            (2, 0) => msg.client_id = pb_varint(bytes, &mut pos)?,
            (3, 0) => msg.msg_status = pb_varint(bytes, &mut pos)? as u32,
            (4, 0) => msg.msg_type = pb_varint(bytes, &mut pos)? as i32,
            (5, 0) => msg.timestamp = pb_varint(bytes, &mut pos)?,
            (6, 0) => msg.global_id = (pb_varint(bytes, &mut pos)? as i64).to_string(),
            (6, 2) => msg.global_id = pb_string(bytes, &mut pos)?,
            (7, 2) => msg.content = pb_string(bytes, &mut pos)?,
            (8, 2) => {
                let slice = pb_bytes(bytes, &mut pos)?;
                msg.meta = Some(decode_sync2_metadata(slice)?);
            }
            (_, w) => pb_skip(bytes, w, &mut pos)?,
        }
    }
    Ok(msg)
}

fn decode_sync2_metadata(bytes: &[u8]) -> Result<Sync2MetaData> {
    let mut pos = 0usize;
    let mut meta = Sync2MetaData::default();
    while pos < bytes.len() {
        let tag = pb_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (1, 2) => {
                let slice = pb_bytes(bytes, &mut pos)?;
                meta.attachs.push(decode_sync2_attach(slice)?);
            }
            (4, 2) => {
                let slice = pb_bytes(bytes, &mut pos)?;
                meta.quote = Some(decode_sync2_quote(slice)?);
            }
            (_, w) => pb_skip(bytes, w, &mut pos)?,
        }
    }
    Ok(meta)
}

fn decode_sync2_attach(bytes: &[u8]) -> Result<Sync2Attach> {
    let mut pos = 0usize;
    let mut att = Sync2Attach::default();
    while pos < bytes.len() {
        let tag = pb_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (1, 2) => att.attach_type = Some(pb_string(bytes, &mut pos)?),
            (2, 2) => att.ext_info = Some(pb_string(bytes, &mut pos)?),
            (3, 2) => att.action = Some(pb_string(bytes, &mut pos)?),
            (4, 2) => att.params = Some(pb_string(bytes, &mut pos)?),
            (5, 2) => att.title = Some(pb_string(bytes, &mut pos)?),
            (6, 2) => att.href = Some(pb_string(bytes, &mut pos)?),
            (7, 2) => att.thumb = Some(pb_string(bytes, &mut pos)?),
            (8, 2) => att.description = Some(pb_string(bytes, &mut pos)?),
            (9, 0) => att.cat_id = Some(pb_varint(bytes, &mut pos)? as i32),
            (10, 0) => att.id = Some(pb_varint(bytes, &mut pos)? as i32),
            (_, w) => pb_skip(bytes, w, &mut pos)?,
        }
    }
    Ok(att)
}

fn decode_sync2_quote(bytes: &[u8]) -> Result<Sync2Quote> {
    let mut pos = 0usize;
    let mut q = Sync2Quote::default();
    while pos < bytes.len() {
        let tag = pb_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (2, 2) => q.owner_id = pb_string(bytes, &mut pos)?,
            (4, 2) => q.from_d = pb_string(bytes, &mut pos)?,
            (7, 2) => q.msg = pb_string(bytes, &mut pos)?,
            (_, w) => pb_skip(bytes, w, &mut pos)?,
        }
    }
    Ok(q)
}

pub fn is_global_noised_id(raw: &str) -> bool {
    let s = strip_conv_prefix(raw);
    s.len() >= 12
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && s.bytes().any(|b| b.is_ascii_alphabetic())
}

pub fn strip_conv_prefix(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("group/")
        .or_else(|| t.strip_prefix("group_"))
        .or_else(|| t.strip_prefix("oneone/"))
        .or_else(|| t.strip_prefix("oneone_"))
        .or_else(|| t.strip_prefix('g'))
        .unwrap_or(t)
}

pub fn normalize_partition_id(
    raw: &str,
    conv_type_hint: Option<u32>,
    noise_map: &HashMap<String, String>,
) -> Option<(String, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let explicit_group = if trimmed.starts_with("group/")
        || trimmed.starts_with("group_")
        || trimmed.starts_with('g')
    {
        Some(true)
    } else if trimmed.starts_with("oneone/") || trimmed.starts_with("oneone_") {
        Some(false)
    } else {
        None
    };
    let bare = strip_conv_prefix(trimmed);
    let resolved = noise_map
        .get(trimmed)
        .or_else(|| noise_map.get(bare))
        .map(String::as_str)
        .unwrap_or(bare);
    let resolved_bare = resolved.strip_prefix('g').unwrap_or(resolved);
    if resolved_bare.is_empty() || !resolved_bare.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let is_group = explicit_group.unwrap_or(conv_type_hint == Some(2) || resolved.starts_with('g'));
    Some((resolved_bare.to_string(), is_group))
}

pub fn collect_unresolved_global_ids_in_convs(
    convs: &[Sync2ConversationRecord],
    noise_map: &HashMap<String, String>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in convs {
        let bare = strip_conv_prefix(&c.conv_id);
        if is_global_noised_id(bare) && !noise_map.contains_key(bare) && seen.insert(bare.to_string()) {
            out.push(bare.to_string());
        }
    }
    out
}

pub fn collect_unresolved_global_ids_in_chunk(
    chunk: &Sync2MessageChunk,
    noise_map: &HashMap<String, String>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut add = |raw: &str| {
        let bare = strip_conv_prefix(raw);
        if is_global_noised_id(bare) && !noise_map.contains_key(bare) && seen.insert(bare.to_string()) {
            out.push(bare.to_string());
        }
    };
    for p in &chunk.partitions {
        add(&p.id);
        for m in &p.messages {
            add(&m.sender_id);
            if let Some(ref meta) = m.meta {
                if let Some(ref q) = meta.quote {
                    add(&q.owner_id);
                }
            }
        }
    }
    out
}

/// Convert a decoded `Sync2MessageRecord` into ZaloRust's canonical `ChatMessage`.
pub fn sync2_record_to_chat_message(
    rec: &Sync2MessageRecord,
    thread_id: &str,
    is_group: bool,
    own_uid: &str,
    noise_map: &HashMap<String, String>,
    known_names: &HashMap<String, String>,
) -> Option<ChatMessage> {
    let msg_id = if !rec.global_id.is_empty() && rec.global_id != "0" {
        rec.global_id.clone()
    } else if rec.client_id > 0 {
        format!("s2_{}_{}", thread_id, rec.client_id)
    } else {
        return None;
    };

    let raw_sender = strip_conv_prefix(&rec.sender_id);
    let sender_id = noise_map
        .get(&rec.sender_id)
        .or_else(|| noise_map.get(raw_sender))
        .cloned()
        .unwrap_or_else(|| raw_sender.to_string());
    // In 1-1 conversations there are only two participants: `thread_id` (peer) and `own_uid` (me).
    // If `sender_id` does not match the peer's `thread_id`, it is guaranteed to be our own sent message
    // even if `/api/gid/decrypt` failed to resolve our own global ID.
    let is_self = sender_id == "0"
        || (!own_uid.is_empty() && sender_id == own_uid)
        || (!is_group
            && !thread_id.is_empty()
            && !sender_id.is_empty()
            && sender_id != thread_id
            && raw_sender != thread_id);
    let effective_sender_id = if is_self && !own_uid.is_empty() {
        own_uid.to_string()
    } else {
        sender_id.clone()
    };
    let sender_name = if is_self {
        "Bạn".into()
    } else {
        known_names
            .get(&effective_sender_id)
            .cloned()
            .unwrap_or_else(|| effective_sender_id.clone())
    };

    let mut wire_type = match rec.msg_type {
        0 => "webchat",
        2 => "chat.doodle",
        3 | 4 | 31 => "chat.photo",
        6 => "chat.voice",
        10 => "chat.sticker",
        12 => "chat.recommended",
        14 | 15 => "chat.ecard",
        18 => "chat.location.new",
        19 | 25 => "chat.video.msg",
        22 => "share.file",
        23 => "chat.gif",
        26 => "group.poll",
        27 | 28 => "chat.reminder",
        36 => "chat.undo",
        _ => "webchat",
    }
    .to_string();

    let mut media_url: Option<String> = None;
    let mut media_thumb_url: Option<String> = None;
    let mut media_filename: Option<String> = None;
    let mut media_size_bytes: Option<i64> = None;
    let mut media_width: Option<u32> = None;
    let mut media_height: Option<u32> = None;
    let mut content = rec.content.clone();

    if let Some(ref meta) = rec.meta {
        if let Some(att) = meta.attachs.first() {
            let params_json = att
                .params
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            let act_str = att.action.as_deref().unwrap_or("");
            let act_low = act_str.trim().to_ascii_lowercase();
            let is_call_att = act_low.starts_with("recommened.call")
                || act_low.starts_with("recommended.call")
                || act_low.starts_with("recommened.misscall")
                || act_low.starts_with("recommended.misscall")
                || act_low.starts_with("recommened.receivecall")
                || act_low.starts_with("recommended.receivecall")
                || att.title.as_deref().map(str::trim) == Some("sendBubbleMessage");

            if act_low.contains("ecard") || act_low.contains("birthday") || act_low.contains("bday")
            {
                wire_type = "chat.ecard".to_string();
            } else if act_low.contains("reminder") {
                wire_type = "chat.reminder".to_string();
            }

            if is_call_att {
                content = format_call_bubble_text(
                    &content,
                    act_str,
                    params_json.as_ref(),
                    att.description.as_deref(),
                    is_self,
                );
            } else if wire_type == "chat.sticker" {
                if let Some(sid) = att.id {
                    let cid = att.cat_id.unwrap_or(0);
                    media_url = Some(format!("sticker://{sid}/{cid}"));
                }
                if content.trim().is_empty() {
                    content = "[Sticker]".into();
                }
            } else {
                let hd_from_params = params_json
                    .as_ref()
                    .and_then(|v| v.get("hd").or_else(|| v.get("url")))
                    .and_then(Value::as_str)
                    .filter(|s| s.starts_with("http"))
                    .map(str::to_string);
                media_url = hd_from_params.or_else(|| {
                    att.href
                        .as_deref()
                        .filter(|s| s.starts_with("http"))
                        .map(str::to_string)
                });
                media_thumb_url = att
                    .thumb
                    .as_deref()
                    .filter(|s| s.starts_with("http"))
                    .map(str::to_string)
                    .or_else(|| {
                        params_json.as_ref().and_then(|v| {
                            v.get("thumb")
                                .or_else(|| v.get("bg"))
                                .or_else(|| v.get("image"))
                                .or_else(|| v.get("cover"))
                                .and_then(Value::as_str)
                                .filter(|s| s.starts_with("http"))
                                .map(str::to_string)
                        })
                    });
                media_filename = att
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "sendBubbleMessage")
                    .map(str::to_string);
                media_size_bytes = params_json
                    .as_ref()
                    .and_then(|v| v.get("fileSize").or_else(|| v.get("size")))
                    .and_then(|v| {
                        v.as_i64()
                            .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                    });
                media_width = params_json
                    .as_ref()
                    .and_then(|v| v.get("width"))
                    .and_then(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()));
                media_height = params_json
                    .as_ref()
                    .and_then(|v| v.get("height"))
                    .and_then(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()));
                if wire_type == "chat.ecard" || wire_type == "chat.reminder" {
                    let formatted = crate::chat::format_ecard_content(
                        &wire_type,
                        att.title.as_deref(),
                        att.description.as_deref(),
                        params_json.as_ref(),
                        att.href.as_deref(),
                    );
                    if !formatted.trim().is_empty() {
                        content = formatted;
                    }
                } else if content.trim().is_empty() || content.trim() == "sendBubbleMessage" {
                    content = match wire_type.as_str() {
                        "chat.photo" | "chat.gif" | "chat.doodle" => "[Hình ảnh]".into(),
                        "chat.video.msg" => "[Video]".into(),
                        "chat.voice" => "[Tin nhắn thoại]".into(),
                        "share.file" => media_filename
                            .clone()
                            .unwrap_or_else(|| "[Tệp đính kèm]".into()),
                        "group.poll" => format!(
                            "📊 Bình chọn: {}",
                            att.title.as_deref().unwrap_or("Bình chọn nhóm")
                        ),
                        _ => {
                            let mut pieces = Vec::new();
                            if let Some(t) = att
                                .title
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty() && *s != "sendBubbleMessage")
                            {
                                pieces.push(t.to_string());
                            }
                            if let Some(d) = att
                                .description
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                if !pieces.iter().any(|p| p.contains(d)) {
                                    pieces.push(d.to_string());
                                }
                            }
                            if let Some(p_txt) = params_json.as_ref().and_then(|p| {
                                p.get("msg")
                                    .or_else(|| p.get("text"))
                                    .or_else(|| p.get("wish"))
                                    .or_else(|| p.get("description"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            }) {
                                if !pieces.iter().any(|p| p.contains(p_txt)) {
                                    pieces.push(p_txt.to_string());
                                }
                            }
                            pieces.join("\n")
                        }
                    };
                }
            }
        }

        if let Some(ref q) = meta.quote {
            let q_text = q.msg.trim();
            if !q_text.is_empty() {
                let q_sender = if !q.from_d.trim().is_empty() {
                    q.from_d.trim().to_string()
                } else {
                    "Tin nhắn".to_string()
                };
                let short: String = q_text.chars().take(80).collect();
                content = format!("↪ {q_sender}: \"{short}\"\n{content}");
            }
        }
    }

    if wire_type == "chat.undo" {
        content = "[Tin nhắn đã bị thu hồi]".into();
    }
    if content.trim().is_empty() && media_url.is_none() && media_thumb_url.is_none() {
        return None;
    }
    if content.trim().is_empty() && media_thumb_url.is_some() {
        content = if wire_type == "chat.ecard" {
            "🎁 [Thiệp chúc mừng]".into()
        } else {
            "[Hình ảnh]".into()
        };
    }

    Some(ChatMessage {
        msg_id,
        cli_msg_id: (rec.client_id > 0).then(|| rec.client_id.to_string()),
        thread_id: thread_id.to_string(),
        is_group,
        sender_id: effective_sender_id,
        sender_name,
        is_self,
        content,
        msg_type: wire_type,
        ts_ms: i64::try_from(rec.timestamp).unwrap_or(0),
        media_url,
        media_thumb_url,
        media_filename,
        media_size_bytes,
        media_width,
        media_height,
    })
}

fn parse_json_i64(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

fn parse_json_bool(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true" | "TRUE"),
        _ => false,
    }
}

fn pb_varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let mut res = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        let payload = u64::from(b & 0x7F);
        if shift == 63 && payload > 1 {
            bail!("protobuf varint overflow");
        }
        res |= payload << shift;
        if (b & 0x80) == 0 {
            return Ok(res);
        }
        shift += 7;
        if shift >= 64 {
            bail!("protobuf varint overflow");
        }
    }
    bail!("truncated protobuf varint")
}

fn pb_bytes<'a>(buf: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    let len = usize::try_from(pb_varint(buf, pos)?)?;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| anyhow::anyhow!("protobuf len overflow"))?;
    if end > buf.len() {
        bail!("truncated protobuf bytes");
    }
    let slice = &buf[*pos..end];
    *pos = end;
    Ok(slice)
}

fn pb_string(buf: &[u8], pos: &mut usize) -> Result<String> {
    Ok(String::from_utf8_lossy(pb_bytes(buf, pos)?).into_owned())
}

fn pb_skip(buf: &[u8], wire: u64, pos: &mut usize) -> Result<()> {
    match wire {
        0 => {
            let _ = pb_varint(buf, pos)?;
            Ok(())
        }
        1 => {
            *pos = pos
                .checked_add(8)
                .filter(|p| *p <= buf.len())
                .ok_or_else(|| anyhow::anyhow!("protobuf 64-bit OOB"))?;
            Ok(())
        }
        2 => {
            let _ = pb_bytes(buf, pos)?;
            Ok(())
        }
        5 => {
            *pos = pos
                .checked_add(4)
                .filter(|p| *p <= buf.len())
                .ok_or_else(|| anyhow::anyhow!("protobuf 32-bit OOB"))?;
            Ok(())
        }
        other => bail!("unsupported protobuf wire type {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_varint(dst: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            dst.push(((v & 0x7F) | 0x80) as u8);
            v >>= 7;
        }
        dst.push(v as u8);
    }

    fn push_str(dst: &mut Vec<u8>, field: u64, s: &str) {
        push_varint(dst, (field << 3) | 2);
        push_varint(dst, s.len() as u64);
        dst.extend_from_slice(s.as_bytes());
    }

    fn push_len(dst: &mut Vec<u8>, field: u64, bytes: &[u8]) {
        push_varint(dst, (field << 3) | 2);
        push_varint(dst, bytes.len() as u64);
        dst.extend_from_slice(bytes);
    }

    fn push_u64(dst: &mut Vec<u8>, field: u64, val: u64) {
        push_varint(dst, field << 3);
        push_varint(dst, val);
    }

    #[test]
    fn decodes_sync2_conversation_and_message_chunks() {
        // Conversation chunk
        let mut conv_rec = Vec::new();
        push_str(&mut conv_rec, 1, "123456");
        push_u64(&mut conv_rec, 2, 1);
        push_u64(&mut conv_rec, 4, 1_700_000_000_000);
        push_str(&mut conv_rec, 5, "998877");
        let mut conv_chunk = Vec::new();
        push_u64(&mut conv_chunk, 1, 1);
        push_len(&mut conv_chunk, 2, &conv_rec);
        let decoded_conv = decode_sync2_conversation_chunk(&conv_chunk).unwrap();
        assert_eq!(decoded_conv.conversations.len(), 1);
        assert_eq!(decoded_conv.conversations[0].conv_id, "123456");
        assert_eq!(decoded_conv.conversations[0].last_ts, 1_700_000_000_000);

        // Message chunk
        let mut msg_rec = Vec::new();
        push_str(&mut msg_rec, 1, "u2");
        push_u64(&mut msg_rec, 2, 555);
        push_u64(&mut msg_rec, 4, 0);
        push_u64(&mut msg_rec, 5, 1_700_000_123_000);
        push_str(&mut msg_rec, 6, "777888");
        push_str(&mut msg_rec, 7, "Tin đồng bộ từ iPhone!");
        let mut part = Vec::new();
        push_str(&mut part, 1, "oneone/123456");
        push_len(&mut part, 2, &msg_rec);
        let mut msg_chunk = Vec::new();
        push_u64(&mut msg_chunk, 1, 1);
        push_len(&mut msg_chunk, 2, &part);

        let decoded_msg = decode_sync2_message_chunk(&msg_chunk).unwrap();
        assert_eq!(decoded_msg.partitions.len(), 1);
        assert_eq!(decoded_msg.partitions[0].messages.len(), 1);
        let cm = sync2_record_to_chat_message(
            &decoded_msg.partitions[0].messages[0],
            "123456",
            false,
            "u1",
            &HashMap::new(),
            &HashMap::new(),
        )
        .expect("chat message");
        assert_eq!(cm.content, "Tin đồng bộ từ iPhone!");
        assert_eq!(cm.msg_id, "777888");
    }

    #[test]
    fn extracts_cmd_601_sync_v2_control_events() {
        let payload = json!({
            "data": {
                "controls": [
                    {
                        "content": {
                            "act_type": "transfer_sync2",
                            "act": "transfer_status",
                            "data": "{\"syncId\":\"abc123\",\"status\":3}"
                        }
                    },
                    {
                        "content": {
                            "act_type": "transfer_sync2",
                            "act": "upload_batch",
                            "data": "{\"syncId\":\"abc123\",\"batchType\":2,\"idx\":0,\"isLast\":0,\"msgUrl\":\"https://f1.zdn.vn/meta.bin\"}"
                        }
                    }
                ]
            }
        });
        let events = extract_sync_control_events(CMD_FILE_DONE, &payload);
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], SyncControlEvent::WaitingConfirmOnPhone { .. }));
        assert!(matches!(
            events[1],
            SyncControlEvent::BatchReady {
                batch_type: 2,
                is_last: false,
                ..
            }
        ));
    }

    #[test]
    fn sync_v2_preserves_birthday_ecard_with_thumb_and_params() {
        let rec = Sync2MessageRecord {
            global_id: "99001".into(),
            client_id: 99002,
            sender_id: "222".into(),
            content: String::new(),
            msg_type: 14,
            timestamp: 1_700_000_123_000,
            meta: Some(Sync2MetaData {
                attachs: vec![Sync2Attach {
                    title: Some("Chúc mừng sinh nhật!".into()),
                    description: Some("Chúc tuổi mới rực rỡ".into()),
                    thumb: Some("https://f1-zpg-r.zdn.vn/card_bg.jpg".into()),
                    params: Some("{\"wish\":\"Nhiều niềm vui!\"}".into()),
                    action: Some("ecard.birthday".into()),
                    ..Default::default()
                }],
                quote: None,
            }),
            ..Default::default()
        };
        let cm = sync2_record_to_chat_message(
            &rec,
            "grp1",
            true,
            "111",
            &HashMap::new(),
            &HashMap::new(),
        )
        .expect("birthday ecard must not be dropped");
        assert_eq!(cm.msg_type, "chat.ecard");
        assert!(cm.content.contains("Chúc mừng sinh nhật!"));
        assert!(cm.content.contains("Chúc tuổi mới rực rỡ"));
        assert!(cm.content.contains("Nhiều niềm vui!"));
        assert_eq!(
            cm.media_thumb_url.as_deref(),
            Some("https://f1-zpg-r.zdn.vn/card_bg.jpg")
        );
    }
}
