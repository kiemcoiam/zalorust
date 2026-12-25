//! Real-time Zalo WebSocket transport (`zpw_ws`) with binary framing,
//! AES-GCM decryption, gzip/zlib inflation, persisted queue cursors,
//! `cmd=601 file_done` upload notifications, and auto-reconnect.

use std::collections::HashMap;
use std::io::Read;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes::{Aes128, Aes256};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::AesGcm;
use anyhow::{anyhow, bail, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use futures_util::{SinkExt, StreamExt};
use generic_array::typenum::U16;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{COOKIE, ORIGIN, USER_AGENT as H_UA};
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use crate::endpoints;
use crate::session::{value_as_string, Session, SessionStatus, USER_AGENT};

pub const CMD_AUTHEN: u16 = 1;
pub const CMD_PING: u16 = 2;
pub const SUB_KEEP_CONNECTION: u8 = 1;

pub const CMD_PUSH_MSG_1_1: u16 = 501;
pub const CMD_DELIVERED_1_1: u16 = 502;
pub const CMD_SEEN_1_1: u16 = 504;
pub const CMD_PUSH_MSG_GROUP: u16 = 521;
pub const CMD_DELIVERED_GROUP: u16 = 522;
pub const CMD_SEEN_GROUP: u16 = 524;
pub const CMD_PULL_MSG_1_1: u16 = 510;
pub const CMD_PULL_MSG_GROUP: u16 = 511;
pub const CMD_HAS_MSG: u16 = 533;
pub const CMD_PUSH_MISS_MSG: u16 = 534;
pub const CMD_GET_MSG: u16 = 570;
pub const CMD_FILE_DONE: u16 = 601;
pub const CMD_CTRL_ACTION: u16 = 602;
pub const CMD_CTRL_PULL_CTRL: u16 = 603;

/// Zalo WebSocket close code sent when the account logs in on another Web/PC session.
pub const WS_CLOSE_DUPLICATE_LOGIN: u16 = 3000;
/// Zalo WebSocket close code sent when the session has been revoked/invalidated.
pub const WS_CLOSE_SESSION_REVOKED: u16 = 3003;

const PING_INTERVAL: Duration = Duration::from_secs(15);
const STALL_TIMEOUT: Duration = Duration::from_secs(50);
const MAX_PULL_PAGES_PER_QUEUE: u32 = 8;

/// Classify a WebSocket close code into an auth-rejection code when the server explicitly
/// kicked or revoked this session. Shard-rotation codes (like `3002 NOT_FOUND_WORKER`) and
/// normal transport drops return `None` so auto-reconnect proceeds safely.
pub fn classify_ws_close_code(code: u16) -> Option<i64> {
    match code {
        WS_CLOSE_DUPLICATE_LOGIN => Some(i64::from(WS_CLOSE_DUPLICATE_LOGIN)),
        WS_CLOSE_SESSION_REVOKED => Some(i64::from(WS_CLOSE_SESSION_REVOKED)),
        1008 => Some(600),
        _ => None,
    }
}

pub type WsCursorMap = HashMap<(u16, u8), Value>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkStatus {
    Connecting,
    Online,
    Reconnecting { attempt: u32 },
    AuthRejected { code: i64 },
}

#[derive(Debug, Clone)]
pub struct WsEvent {
    pub cmd: u16,
    pub sub_cmd: u8,
    pub version: u8,
    pub payload: Value,
}

#[derive(Debug, Clone)]
pub struct CursorUpdate {
    pub cmd: u16,
    pub sub_cmd: u8,
    pub last_action_id: Value,
}

/// Real-time `cmd=601, subCmd=0` (`act_type = "file_done"`) event delivering the CDN URL
/// after chunked `asyncfile/upload` finishes server-side assembly.
#[derive(Debug, Clone)]
pub struct FileDoneEvent {
    pub file_id: String,
    pub client_file_id: String,
    pub url: String,
    pub checksum: Option<String>,
}

/// Commands sent from the application worker to the live WebSocket connection.
#[derive(Debug, Clone)]
pub enum WsClientCmd {
    /// Pull older/missed messages from Zalo's server queue (cmd 510 for 1-1, cmd 511 for group).
    PullOlder { is_group: bool },
    /// Send an arbitrary JSON command frame (used for Sync V2 `cmd 590` / `591` / `592`).
    SendJson {
        cmd: u16,
        sub_cmd: u8,
        body: Value,
    },
}

/// Handles returned by `spawn_with_cursors` for full WS lifecycle control.
pub struct WsHandle {
    pub event_rx: mpsc::UnboundedReceiver<WsEvent>,
    pub status_rx: watch::Receiver<LinkStatus>,
    pub cursor_rx: mpsc::UnboundedReceiver<CursorUpdate>,
    pub file_done_tx: broadcast::Sender<FileDoneEvent>,
    pub cmd_tx: mpsc::UnboundedSender<WsClientCmd>,
}

impl WsEvent {
    pub fn is_chat_event(&self) -> bool {
        matches!(
            self.cmd,
            CMD_PUSH_MSG_1_1
                | CMD_PUSH_MSG_GROUP
                | CMD_PULL_MSG_1_1
                | CMD_PULL_MSG_GROUP
                | CMD_PUSH_MISS_MSG
                | CMD_GET_MSG
        )
    }
}

/// Encode binary WS frame: `u8 version | u16 LE cmd | u8 sub_cmd | JSON body`.
pub fn encode_frame(cmd: u16, sub_cmd: u8, version: u8, data: Option<&Value>) -> Vec<u8> {
    let body = data.map(|d| d.to_string()).unwrap_or_default();
    let mut out = Vec::with_capacity(4 + body.len());
    out.push(version);
    out.extend_from_slice(&cmd.to_le_bytes());
    out.push(sub_cmd);
    out.extend_from_slice(body.as_bytes());
    out
}

/// Decode binary WS frame into `(version, cmd, sub_cmd, JSON)`.
pub fn decode_frame(buf: &[u8]) -> Option<(u8, u16, u8, Value)> {
    if buf.len() < 4 {
        return None;
    }
    let version = buf[0];
    let cmd = u16::from_le_bytes([buf[1], buf[2]]);
    let sub_cmd = buf[3];
    let body = &buf[4..];
    if body.is_empty() {
        return Some((version, cmd, sub_cmd, Value::Null));
    }
    let value = serde_json::from_slice(body).ok()?;
    Some((version, cmd, sub_cmd, value))
}

/// Parse a `cmd=601` (`file_done`) WS payload into a normalized `FileDoneEvent`.
pub fn extract_file_done_event(cmd: u16, payload: &Value) -> Option<FileDoneEvent> {
    if cmd != CMD_FILE_DONE {
        return None;
    }
    let root = payload.get("data").unwrap_or(payload);
    // Zalo nests data either directly or as a JSON string inside `data.data`
    let nested_owned: Option<Value> = root
        .get("data")
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str(s).ok());
    let inner = nested_owned
        .as_ref()
        .or_else(|| root.get("data"))
        .unwrap_or(root);

    let act_type = root
        .get("act_type")
        .or_else(|| inner.get("act_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let url = inner
        .get("url")
        .or_else(|| inner.get("fileUrl"))
        .or_else(|| root.get("url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)?;

    if !act_type.is_empty() && act_type != "file_done" && act_type != "photo_done" {
        return None;
    }

    let file_id = inner
        .get("fileId")
        .or_else(|| root.get("fileId"))
        .and_then(value_as_string)
        .unwrap_or_default();
    let client_file_id = inner
        .get("clientFileId")
        .or_else(|| root.get("clientFileId"))
        .and_then(value_as_string)
        .unwrap_or_default();
    let checksum = inner
        .get("checksum")
        .and_then(Value::as_str)
        .map(str::to_string);

    Some(FileDoneEvent {
        file_id,
        client_file_id,
        url,
        checksum,
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn inflate(buf: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    if buf.starts_with(&[0x1f, 0x8b]) {
        if flate2::read::GzDecoder::new(buf).read_to_end(&mut out).is_ok() && !out.is_empty() {
            return Ok(out);
        }
        out.clear();
    }
    if flate2::read::ZlibDecoder::new(buf).read_to_end(&mut out).is_ok() && !out.is_empty() {
        return Ok(out);
    }
    out.clear();
    flate2::read::DeflateDecoder::new(buf).read_to_end(&mut out)?;
    Ok(out)
}

/// AES-GCM with 16-byte nonce: `iv(16) | aad(16) | ciphertext || tag(16)`.
fn gcm_decrypt(key: &[u8], blob: &[u8]) -> Result<Vec<u8>> {
    if blob.len() < 48 {
        bail!("aes-gcm payload too short ({})", blob.len());
    }
    let nonce = aes_gcm::Nonce::<U16>::from_slice(&blob[..16]);
    let payload = Payload {
        msg: &blob[32..],
        aad: &blob[16..32],
    };
    let plain = match key.len() {
        32 => AesGcm::<Aes256, U16>::new_from_slice(key)
            .map_err(|e| anyhow!("aes-256 key: {e}"))?
            .decrypt(nonce, payload)
            .map_err(|e| anyhow!("aes-256-gcm decrypt: {e}"))?,
        16 => AesGcm::<Aes128, U16>::new_from_slice(key)
            .map_err(|e| anyhow!("aes-128 key: {e}"))?
            .decrypt(nonce, payload)
            .map_err(|e| anyhow!("aes-128-gcm decrypt: {e}"))?,
        n => bail!("unsupported AES key len {n}"),
    };
    Ok(plain)
}

pub fn decrypt_payload(cipher_key: Option<&[u8]>, encrypt: u8, data: &str) -> Result<Vec<u8>> {
    match encrypt {
        0 => Ok(data.as_bytes().to_vec()),
        1 => inflate(&B64.decode(data)?),
        2 => {
            let key = cipher_key.ok_or_else(|| anyhow!("missing WS cipher key"))?;
            let raw = B64.decode(percent_decode(data))?;
            inflate(&gcm_decrypt(key, &raw)?)
        }
        3 => {
            let key = cipher_key.ok_or_else(|| anyhow!("missing WS cipher key"))?;
            let raw = B64.decode(percent_decode(data))?;
            gcm_decrypt(key, &raw)
        }
        other => bail!("unsupported WS encrypt mode {other}"),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn build_ws_url(sess: &Session, idx: usize) -> String {
    let base = sess
        .domains
        .ws
        .get(idx % sess.domains.ws.len().max(1))
        .cloned()
        .unwrap_or_else(|| "wss://ws1-msg.chat.zalo.me".into());
    let has_path = base
        .split_once("://")
        .map(|(_, r)| r.contains('/'))
        .unwrap_or(false);
    let prefix = if has_path { base } else { format!("{base}/") };
    format!("{prefix}?{}&t={}", sess.common_params(), now_ms())
}

fn queues_from_auth(auth: &Value) -> Vec<(u16, u8)> {
    let mut out = Vec::new();
    for key in ["ctrl_qCmds", "qCmds"] {
        if let Some(arr) = auth
            .pointer(&format!("/data/{key}"))
            .and_then(Value::as_array)
        {
            for q in arr {
                if let Some(cmd) = q.get("cmd").and_then(Value::as_u64) {
                    let sub = q.get("subCmd").and_then(Value::as_u64).unwrap_or(0) as u8;
                    let pair = (cmd as u16, sub);
                    if !out.contains(&pair) {
                        out.push(pair);
                    }
                }
            }
        }
    }
    out
}

fn payload_has_more(payload: &Value) -> bool {
    let flag = payload
        .pointer("/data/hasMore")
        .or_else(|| payload.get("hasMore"));
    match flag {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        _ => false,
    }
}

/// Backward-compatible spawn without initial persisted cursors.
pub fn spawn(session: Session) -> (mpsc::UnboundedReceiver<WsEvent>, watch::Receiver<LinkStatus>) {
    let handle = spawn_with_cursors(session, HashMap::new());
    (handle.event_rx, handle.status_rx)
}

/// Spawn the real-time WebSocket loop with persisted `lastActionId` cursors,
/// bounded queue pagination, and `cmd=601 file_done` broadcast support.
pub fn spawn_with_cursors(session: Session, initial_cursors: WsCursorMap) -> WsHandle {
    let (tx, rx) = mpsc::unbounded_channel();
    let (status_tx, status_rx) = watch::channel(LinkStatus::Connecting);
    let (cursor_tx, cursor_rx) = mpsc::unbounded_channel();
    let (file_done_tx, _) = broadcast::channel::<FileDoneEvent>(32);
    let (ws_cmd_tx, mut ws_cmd_rx) = mpsc::unbounded_channel::<WsClientCmd>();
    let file_done_sender = file_done_tx.clone();

    tokio::spawn(async move {
        let mut endpoint_idx = 0usize;
        let mut attempt = 0u32;
        let mut backoff_secs = 1u64;
        let mut cursors: WsCursorMap = initial_cursors;

        loop {
            if tx.is_closed() {
                break;
            }
            let url = build_ws_url(&session, endpoint_idx);
            let req = match build_ws_request(&session, &url) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("WS request build failed: {e}");
                    break;
                }
            };

            let connect_res =
                tokio::time::timeout(Duration::from_secs(15), connect_async(req)).await;
            match connect_res {
                Ok(Ok((mut ws, _))) => {
                    let mut cipher_key: Option<Vec<u8>> = None;
                    let mut authed = false;
                    let mut req_seq = 0u64;
                    let mut pull_pages: HashMap<(u16, u8), u32> = HashMap::new();
                    let mut ping = tokio::time::interval(PING_INTERVAL);
                    ping.tick().await;
                    let mut last_rx = tokio::time::Instant::now();

                    loop {
                        tokio::select! {
                            _ = tx.closed() => return,
                            _ = tokio::time::sleep_until(last_rx + STALL_TIMEOUT) => {
                                tracing::warn!("WS stalled, reconnecting");
                                break;
                            }
                            _ = ping.tick() => {
                                if authed {
                                    let f = encode_frame(CMD_PING, SUB_KEEP_CONNECTION, 1, Some(&json!({"eventId": now_ms()})));
                                    if ws.send(Message::Binary(f)).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Some(client_cmd) = ws_cmd_rx.recv() => {
                                if authed {
                                    match client_cmd {
                                        WsClientCmd::PullOlder { is_group } => {
                                            let qcmd = if is_group { CMD_PULL_MSG_GROUP } else { CMD_PULL_MSG_1_1 };
                                            req_seq += 1;
                                            let data = match cursors.get(&(qcmd, 0)) {
                                                Some(last_id) => json!({"first": false, "reqId": format!("req_{req_seq}"), "lastId": last_id, "preIds": []}),
                                                None => json!({"first": true, "reqId": format!("req_{req_seq}"), "lastId": 1, "preIds": []}),
                                            };
                                            let f = encode_frame(qcmd, 0, 1, Some(&data));
                                            let _ = ws.send(Message::Binary(f)).await;
                                        }
                                        WsClientCmd::SendJson { cmd, sub_cmd, body } => {
                                            let f = encode_frame(cmd, sub_cmd, 1, Some(&body));
                                            let _ = ws.send(Message::Binary(f)).await;
                                        }
                                    }
                                }
                            }
                            frame = ws.next() => {
                                let Some(Ok(msg)) = frame else { break };
                                last_rx = tokio::time::Instant::now();
                                let buf = match msg {
                                    Message::Binary(b) => b,
                                    Message::Ping(p) => {
                                        let _ = ws.send(Message::Pong(p)).await;
                                        continue;
                                    }
                                    Message::Close(close_opt) => {
                                        if let Some(cf) = close_opt {
                                            let code_u16: u16 = cf.code.into();
                                            tracing::warn!(
                                                "WS closed by Zalo server: code={code_u16} reason={}",
                                                cf.reason
                                            );
                                            if let Some(auth_code) = classify_ws_close_code(code_u16) {
                                                let _ = status_tx.send(LinkStatus::AuthRejected {
                                                    code: auth_code,
                                                });
                                                return;
                                            }
                                        }
                                        break;
                                    }
                                    _ => continue,
                                };
                                let Some((ver, cmd, sub_cmd, env)) = decode_frame(&buf) else {
                                    continue;
                                };
                                let enc = env.get("encrypt").and_then(Value::as_u64).unwrap_or(0) as u8;

                                if cmd == CMD_AUTHEN {
                                    if let Some(k) = env.get("key").and_then(Value::as_str) {
                                        if let Ok(raw) = B64.decode(k) {
                                            cipher_key = Some(raw);
                                        }
                                    }
                                    let raw = env.get("data").and_then(Value::as_str).unwrap_or_default();
                                    let Ok(plain) = decrypt_payload(cipher_key.as_deref(), enc, raw) else {
                                        break;
                                    };
                                    let Ok(auth) = serde_json::from_slice::<Value>(&plain) else {
                                        break;
                                    };
                                    let code = auth.get("error_code").and_then(Value::as_i64).unwrap_or(-1);
                                    if code != 0 {
                                        if SessionStatus::from_error_code(code) == SessionStatus::Expired {
                                            let _ = status_tx.send(LinkStatus::AuthRejected { code });
                                            return;
                                        }
                                        break;
                                    }
                                    authed = true;
                                    attempt = 0;
                                    backoff_secs = 1;
                                    let _ = status_tx.send(LinkStatus::Online);
                                    let _ = tx.send(WsEvent { cmd, sub_cmd, version: ver, payload: auth.clone() });

                                    let queues = queues_from_auth(&auth);
                                    tracing::info!(
                                        "WS authenticated online; pulling {} queue(s)",
                                        queues.len()
                                    );
                                    for (qcmd, qsub) in queues {
                                        req_seq += 1;
                                        pull_pages.insert((qcmd, qsub), 1);
                                        let data = match cursors.get(&(qcmd, qsub)) {
                                            Some(last_id) => json!({"first": false, "reqId": format!("req_{req_seq}"), "lastId": last_id, "preIds": []}),
                                            None => json!({"first": true, "reqId": format!("req_{req_seq}"), "lastId": 1, "preIds": []}),
                                        };
                                        let f = encode_frame(qcmd, qsub, 1, Some(&data));
                                        if ws.send(Message::Binary(f)).await.is_err() {
                                            break;
                                        }
                                    }
                                    continue;
                                }

                                let payload = if enc == 0 {
                                    env.clone()
                                } else {
                                    env.get("data")
                                        .and_then(Value::as_str)
                                        .and_then(|d| decrypt_payload(cipher_key.as_deref(), enc, d).ok())
                                        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                                        .unwrap_or_else(|| env.clone())
                                };

                                // Some server kick/session-invalid events arrive as non-AUTHEN frames
                                // carrying `error_code` 600 / -102 or `cmd == 3000`.
                                if cmd == WS_CLOSE_DUPLICATE_LOGIN {
                                    tracing::warn!("WS received duplicate-login frame (cmd=3000)");
                                    let _ = status_tx.send(LinkStatus::AuthRejected {
                                        code: i64::from(WS_CLOSE_DUPLICATE_LOGIN),
                                    });
                                    return;
                                }
                                if let Some(err_code) = payload.get("error_code").and_then(Value::as_i64) {
                                    if SessionStatus::from_error_code(err_code) == SessionStatus::Expired {
                                        tracing::warn!("WS frame reported expired session error_code={err_code}");
                                        let _ = status_tx.send(LinkStatus::AuthRejected { code: err_code });
                                        return;
                                    }
                                }

                                if let Some(fd) = extract_file_done_event(cmd, &payload) {
                                    let _ = file_done_sender.send(fd);
                                }

                                if let Some(last_id) = payload.pointer("/data/lastActionId").cloned() {
                                    let prev = cursors.insert((cmd, sub_cmd), last_id.clone());
                                    let changed = prev.as_ref() != Some(&last_id);
                                    if changed {
                                        let _ = cursor_tx.send(CursorUpdate {
                                            cmd,
                                            sub_cmd,
                                            last_action_id: last_id.clone(),
                                        });
                                    }
                                    // Bounded anti-ban queue pagination when server signals `hasMore`
                                    if changed
                                        && payload_has_more(&payload)
                                        && matches!(cmd, CMD_PULL_MSG_1_1 | CMD_PULL_MSG_GROUP | CMD_PUSH_MISS_MSG)
                                    {
                                        let count = pull_pages.entry((cmd, sub_cmd)).or_insert(0);
                                        if *count < MAX_PULL_PAGES_PER_QUEUE {
                                            *count += 1;
                                            req_seq += 1;
                                            tokio::time::sleep(Duration::from_millis(300)).await;
                                            let next_req = json!({
                                                "first": false,
                                                "reqId": format!("req_{req_seq}"),
                                                "lastId": last_id,
                                                "preIds": []
                                            });
                                            let _ = ws
                                                .send(Message::Binary(encode_frame(cmd, sub_cmd, 1, Some(&next_req))))
                                                .await;
                                        }
                                    }
                                }

                                if cmd == CMD_HAS_MSG {
                                    if let (Some(qid), Some(ids)) = (
                                        payload.pointer("/data/queueId").cloned(),
                                        payload.pointer("/data/ids").cloned(),
                                    ) {
                                        req_seq += 1;
                                        let req = json!({
                                            "queueId": qid,
                                            "ids": ids,
                                            "lastId": "1",
                                            "reqId": format!("req_{req_seq}"),
                                        });
                                        let _ = ws.send(Message::Binary(encode_frame(CMD_GET_MSG, 0, 1, Some(&req)))).await;
                                    }
                                }

                                if tx.send(WsEvent { cmd, sub_cmd, version: ver, payload }).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
                Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp)))
                    if resp.status().as_u16() == 401 || resp.status().as_u16() == 403 =>
                {
                    tracing::warn!("WS handshake rejected with HTTP {}", resp.status());
                    let _ = status_tx.send(LinkStatus::AuthRejected { code: 600 });
                    return;
                }
                _ => {}
            }

            attempt = attempt.saturating_add(1);
            // After a drop or repeated connect failures, probe `/api/social/profile/me-v2`
            // so a kicked/expired session is detected immediately instead of spinning forever.
            if (attempt == 1 || attempt.is_multiple_of(3))
                && session.check_session_status().await == SessionStatus::Expired
            {
                tracing::warn!(
                    "Session probe confirmed expired/kicked after WS drop (attempt={attempt})"
                );
                let _ = status_tx.send(LinkStatus::AuthRejected { code: 600 });
                return;
            }
            let _ = status_tx.send(LinkStatus::Reconnecting { attempt });
            endpoint_idx = endpoint_idx.wrapping_add(1);
            tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
            backoff_secs = (backoff_secs * 2).min(30);
        }
    });

    WsHandle {
        event_rx: rx,
        status_rx,
        cursor_rx,
        file_done_tx,
        cmd_tx: ws_cmd_tx,
    }
}

fn build_ws_request(
    session: &Session,
    url: &str,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    let mut req = url.into_client_request()?;
    let headers = req.headers_mut();
    if let Some(sek) = session.effective_zpw_sek() {
        headers.insert(COOKIE, HeaderValue::from_str(&format!("zpw_sek={sek}; _zlang=vi"))?);
        headers.insert("zpw_sek", HeaderValue::from_str(&sek)?);
    } else if let Some(cookie_hdr) = session.cookie_header_value() {
        headers.insert(COOKIE, HeaderValue::from_str(&cookie_hdr)?);
    }
    headers.insert(ORIGIN, HeaderValue::from_static(endpoints::CHAT_ORIGIN));
    headers.insert(H_UA, HeaderValue::from_static(USER_AGENT));
    Ok(req)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_codec_roundtrip() {
        let body = json!({"eventId": 12345});
        let raw = encode_frame(CMD_PING, SUB_KEEP_CONNECTION, 1, Some(&body));
        let (ver, cmd, sub, parsed) = decode_frame(&raw).expect("decode");
        assert_eq!(ver, 1);
        assert_eq!(cmd, CMD_PING);
        assert_eq!(sub, SUB_KEEP_CONNECTION);
        assert_eq!(parsed["eventId"], 12345);
    }

    #[test]
    fn extracts_file_done_ws_event() {
        let payload = json!({
            "data": {
                "act_type": "file_done",
                "data": "{\"fileId\":\"998877\",\"clientFileId\":\"1234\",\"url\":\"https://f1-zpg-r.zdn.vn/doc.pdf\",\"checksum\":\"abcd\"}"
            }
        });
        let ev = extract_file_done_event(CMD_FILE_DONE, &payload).expect("file_done");
        assert_eq!(ev.file_id, "998877");
        assert_eq!(ev.client_file_id, "1234");
        assert_eq!(ev.url, "https://f1-zpg-r.zdn.vn/doc.pdf");
        assert_eq!(ev.checksum.as_deref(), Some("abcd"));
    }

    #[test]
    fn classifies_duplicate_login_and_revoked_close_codes() {
        assert_eq!(classify_ws_close_code(3000), Some(3000));
        assert_eq!(classify_ws_close_code(3003), Some(3003));
        assert_eq!(classify_ws_close_code(1008), Some(600));
        // 3002 NOT_FOUND_WORKER must trigger shard rotation, NOT auth rejection.
        assert_eq!(classify_ws_close_code(3002), None);
        assert_eq!(classify_ws_close_code(1000), None);
        assert_eq!(classify_ws_close_code(1006), None);
    }
}
