//! Pure-Rust Phone Sync V2 (iOS / Mobile) state machine for `zalo-desktop`.
//!
//! Orchestrates:
//! 1. Persistent Curve25519 identity key (DPAPI-sealed in `sync_kv`) + fresh ephemeral key per run
//! 2. Conversation discovery (`cmd 590`, `req.type = "conversation"`)
//! 3. Batched message retrieval (`cmd 590`, `req.type = "message"`, 25 partitions/batch, newest first)
//! 4. Inbound `cmd 601` (`transfer_sync2`) control events, `batchType=2` metadata decryption,
//!    out-of-order `batchType=1` queueing, pure-Rust zstd/gzip/zlib decompression & protobuf decoding
//! 5. Clean session disposal (`cmd 591`) on completion, cancel, or error so the phone never hangs.

use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::Result;
use serde_json::Value;
use tokio::sync::mpsc as tokio_mpsc;
use zalo_proto::sync_v2::{
    self, build_sync_ack_delete_body, build_sync_v2_ws_request,
    collect_unresolved_global_ids_in_chunk, collect_unresolved_global_ids_in_convs,
    decode_sync2_conversation_chunk, decode_sync2_message_chunk, decompress_sync_payload_bounded,
    decrypt_global_noise_ids, extract_sync_control_events, normalize_partition_id, random_sync_id,
    resolve_thread_global_partitions, sync2_record_to_chat_message, Sync2ConversationRecord,
    Sync2QuerySpec, Sync2RequestType, SyncControlEvent, CMD_SYNC_ACK_DELETE, CMD_SYNC_REQUEST,
    MAX_SYNC_PAYLOAD_DECOMPRESSED_BYTES, SYNC2_MAX_QUERIES_PER_REQUEST, SYNC2_MAX_TS_RANGE_END,
    SYNC_DISPOSE_ERROR, SYNC_DISPOSE_SUCCESS, SYNC_DISPOSE_USER_CANCEL,
};
use zalo_proto::sync_v2_crypto::{
    decrypt_message_cipher, decrypt_metadata_cipher_with_sender, split_sync_v2_frames,
    Sync2SessionRecord, SyncCurveKeyPair,
};
use zalo_proto::{Session, WsClientCmd, WsEvent};
use zalo_store::{MessageRecord, MessageStore};

use crate::secure_store;

const KV_SYNC_V2_IK: &str = "sync_v2_identity_ik_v1";
const MAX_SYNC_BLOB_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct PhoneSyncProgress {
    pub running: bool,
    pub progress: f32,
    pub discovered_convs: usize,
    pub imported_messages: usize,
    pub status: String,
}

#[derive(Debug)]
enum SyncPhase {
    DiscoveringConversations,
    FetchingMessages {
        remaining_batches: VecDeque<Vec<String>>,
        total_batches: usize,
        completed_batches: usize,
    },
}

struct ActiveSyncRun {
    sync_id: String,
    ek: SyncCurveKeyPair,
    phase: SyncPhase,
    max_conversations: usize,
    session_record: Option<Sync2SessionRecord>,
    pending_msg_batches: Vec<(String, bool)>,
    seen_urls: HashSet<String>,
    discovered_convs: Vec<Sync2ConversationRecord>,
    discovered_conv_count: usize,
    imported_messages: usize,
}

#[derive(Default)]
pub struct PhoneSyncManager {
    temp_key: String,
    ussidx: u64,
    req_seq: u64,
    noise_map: HashMap<String, String>,
    active: Option<ActiveSyncRun>,
}

impl PhoneSyncManager {
    fn next_req_id(&mut self, prefix: &str) -> String {
        self.req_seq = self.req_seq.wrapping_add(1);
        format!("{prefix}_{}", self.req_seq)
    }

    fn load_or_create_ik(store: &MessageStore) -> Result<SyncCurveKeyPair> {
        if let Ok(Some(stored)) = store.get_kv(KV_SYNC_V2_IK) {
            if let Ok(unsealed) = secure_store::unseal_secret_string(&stored) {
                if let Ok(kp) = SyncCurveKeyPair::from_private_base64(&unsealed) {
                    return Ok(kp);
                }
            }
        }
        let kp = SyncCurveKeyPair::generate();
        let sealed = secure_store::seal_secret_string(&kp.private_key_base64())?;
        let _ = store.set_kv(KV_SYNC_V2_IK, &sealed);
        Ok(kp)
    }

    fn send_dispose(&mut self, ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>, sync_id: &str, reason: u8) {
        if let Some(ref tx) = ws_cmd_tx {
            let req_id = self.next_req_id("s591");
            let body = build_sync_ack_delete_body(sync_id, reason, &req_id);
            let _ = tx.send(WsClientCmd::SendJson {
                cmd: CMD_SYNC_ACK_DELETE,
                sub_cmd: 0,
                body,
            });
        }
    }

    pub fn start(
        &mut self,
        store: &MessageStore,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
        max_conversations: usize,
    ) -> Result<PhoneSyncProgress> {
        let Some(ref tx) = ws_cmd_tx else {
            anyhow::bail!("WebSocket chưa trực tuyến — hãy đợi kết nối Zalo Online rồi thử lại.");
        };

        // Cleanly dispose any previous active sync session first
        if let Some(prev) = self.active.take() {
            self.send_dispose(ws_cmd_tx, &prev.sync_id, SYNC_DISPOSE_USER_CANCEL);
        }

        let ik = Self::load_or_create_ik(store)?;
        let ek = SyncCurveKeyPair::generate();
        let sync_id = random_sync_id(32);
        // Reset monotonic ussidx to 0 on each fresh user sync session (matches Zalo PC).
        self.ussidx = 0;
        let current_ussidx = self.ussidx;
        self.ussidx = self.ussidx.wrapping_add(1);
        let req_id = self.next_req_id("s590");

        let queries = vec![Sync2QuerySpec {
            partition: String::new(),
            from: 0,
            to: SYNC2_MAX_TS_RANGE_END,
            limit: 1_000,
        }];
        let body = build_sync_v2_ws_request(
            &req_id,
            &sync_id,
            &ik.public_key_base64(),
            &ek.public_key_base64(),
            &self.temp_key,
            "ZaloRust-PC",
            Sync2RequestType::Conversation,
            current_ussidx,
            &queries,
        );
        tx.send(WsClientCmd::SendJson {
            cmd: CMD_SYNC_REQUEST,
            sub_cmd: 0,
            body,
        })?;

        self.active = Some(ActiveSyncRun {
            sync_id,
            ek,
            phase: SyncPhase::DiscoveringConversations,
            max_conversations,
            session_record: None,
            pending_msg_batches: Vec::new(),
            seen_urls: HashSet::new(),
            discovered_convs: Vec::new(),
            discovered_conv_count: 0,
            imported_messages: 0,
        });

        Ok(PhoneSyncProgress {
            running: true,
            progress: 0.08,
            discovered_convs: 0,
            imported_messages: 0,
            status: "📱 Đã gửi lệnh đồng bộ! Hãy mở Zalo trên iPhone và bấm 'Đồng bộ ngay'..."
                .into(),
        })
    }

    pub fn cancel(
        &mut self,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
    ) -> PhoneSyncProgress {
        let mut imported = 0usize;
        let mut convs = 0usize;
        if let Some(run) = self.active.take() {
            imported = run.imported_messages;
            convs = run.discovered_conv_count;
            self.send_dispose(ws_cmd_tx, &run.sync_id, SYNC_DISPOSE_USER_CANCEL);
        }
        PhoneSyncProgress {
            running: false,
            progress: 0.0,
            discovered_convs: convs,
            imported_messages: imported,
            status: format!("Đã dừng đồng bộ điện thoại (đã lưu {imported} tin nhắn)."),
        }
    }

    /// Process any incoming WS event (`cmd 590` ACK error or `cmd 601` Sync V2 controls).
    /// Returns `(Option<PhoneSyncProgress>, newly_imported_messages_count)`.
    pub async fn handle_ws_event(
        &mut self,
        ev: &WsEvent,
        session: &Session,
        store: &MessageStore,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
    ) -> (Option<PhoneSyncProgress>, usize) {
        // Check cmd 590 server rejection ACK
        if ev.cmd == CMD_SYNC_REQUEST {
            if let Some(code) = ev
                .payload
                .get("error_code")
                .or_else(|| ev.payload.pointer("/data/error_code"))
                .and_then(Value::as_i64)
            {
                if code != 0 && self.active.is_some() {
                    let msg = ev
                        .payload
                        .get("error_message")
                        .or_else(|| ev.payload.pointer("/data/error_message"))
                        .and_then(Value::as_str)
                        .unwrap_or("Máy chủ từ chối yêu cầu Sync V2");
                    let run = self.active.take();
                    if let Some(ref r) = run {
                        self.send_dispose(ws_cmd_tx, &r.sync_id, SYNC_DISPOSE_ERROR);
                    }
                    return (
                        Some(PhoneSyncProgress {
                            running: false,
                            progress: 0.0,
                            discovered_convs: run.as_ref().map(|r| r.discovered_conv_count).unwrap_or(0),
                            imported_messages: run.as_ref().map(|r| r.imported_messages).unwrap_or(0),
                            status: format!("✗ Lỗi đồng bộ từ máy chủ Zalo (mã {code}): {msg}"),
                        }),
                        0,
                    );
                }
            }
            return (None, 0);
        }

        let mut events = extract_sync_control_events(ev.cmd, &ev.payload);
        if events.is_empty() {
            return (None, 0);
        }

        // Process Metadata (`batch_type == 2`) before Data (`batch_type == 1`) before `EmptyDone`
        events.sort_by_key(|e| match e {
            SyncControlEvent::BatchReady {
                batch_type: 2,
                idx,
                ..
            } => (0u8, idx.unwrap_or(0)),
            SyncControlEvent::BatchReady {
                batch_type: 1,
                idx,
                ..
            } => (2u8, idx.unwrap_or(u32::MAX)),
            SyncControlEvent::EmptyDone { .. } => (3u8, u32::MAX),
            _ => (1u8, 0u32),
        });

        let mut latest_progress: Option<PhoneSyncProgress> = None;
        let mut total_new_msgs = 0usize;

        for cev in events {
            match cev {
                SyncControlEvent::TransferAfterLogin { temp_key } => {
                    self.temp_key = temp_key;
                }
                SyncControlEvent::WaitingConfirmOnPhone { .. } => {
                    if let Some(ref r) = self.active {
                        latest_progress = Some(PhoneSyncProgress {
                            running: true,
                            progress: 0.12,
                            discovered_convs: r.discovered_conv_count,
                            imported_messages: r.imported_messages,
                            status: "📱 Điện thoại đã nhận tín hiệu — bấm 'Đồng bộ ngay' trên iPhone!"
                                .into(),
                        });
                    }
                }
                SyncControlEvent::UserConfirmed { .. } | SyncControlEvent::MobileActive { .. } => {
                    if let Some(ref r) = self.active {
                        latest_progress = Some(PhoneSyncProgress {
                            running: true,
                            progress: self.estimate_progress(r).max(0.18),
                            discovered_convs: r.discovered_conv_count,
                            imported_messages: r.imported_messages,
                            status: "✓ Điện thoại đã xác nhận! Đang truyền & giải mã tin nhắn..."
                                .into(),
                        });
                    }
                }
                SyncControlEvent::MobileIdle { .. } => {
                    if let Some(ref r) = self.active {
                        latest_progress = Some(PhoneSyncProgress {
                            running: true,
                            progress: self.estimate_progress(r),
                            discovered_convs: r.discovered_conv_count,
                            imported_messages: r.imported_messages,
                            status: "⏳ Zalo trên điện thoại đang tạm nghỉ nền — hãy giữ màn hình Zalo mở..."
                                .into(),
                        });
                    }
                }
                SyncControlEvent::UserRejected { .. } | SyncControlEvent::UserCancelled { .. } => {
                    if let Some(run) = self.active.take() {
                        self.send_dispose(ws_cmd_tx, &run.sync_id, SYNC_DISPOSE_USER_CANCEL);
                        latest_progress = Some(PhoneSyncProgress {
                            running: false,
                            progress: 0.0,
                            discovered_convs: run.discovered_conv_count,
                            imported_messages: run.imported_messages,
                            status: "Đã hủy hoặc từ chối đồng bộ trên điện thoại.".into(),
                        });
                    }
                }
                SyncControlEvent::MobileBusyRestoring { .. } => {
                    if let Some(run) = self.active.take() {
                        self.send_dispose(ws_cmd_tx, &run.sync_id, SYNC_DISPOSE_ERROR);
                        latest_progress = Some(PhoneSyncProgress {
                            running: false,
                            progress: 0.0,
                            discovered_convs: run.discovered_conv_count,
                            imported_messages: run.imported_messages,
                            status: "⏳ Điện thoại đang bận khôi phục dữ liệu. Hãy thử lại sau ít phút."
                                .into(),
                        });
                    }
                }
                SyncControlEvent::MobileLowStorage { .. } => {
                    if let Some(run) = self.active.take() {
                        self.send_dispose(ws_cmd_tx, &run.sync_id, SYNC_DISPOSE_ERROR);
                        latest_progress = Some(PhoneSyncProgress {
                            running: false,
                            progress: 0.0,
                            discovered_convs: run.discovered_conv_count,
                            imported_messages: run.imported_messages,
                            status: "✗ Điện thoại không đủ dung lượng trống để đóng gói đồng bộ."
                                .into(),
                        });
                    }
                }
                SyncControlEvent::MobileLogout { .. } => {
                    if let Some(run) = self.active.take() {
                        self.send_dispose(ws_cmd_tx, &run.sync_id, SYNC_DISPOSE_ERROR);
                        latest_progress = Some(PhoneSyncProgress {
                            running: false,
                            progress: 0.0,
                            discovered_convs: run.discovered_conv_count,
                            imported_messages: run.imported_messages,
                            status: "✗ Zalo trên điện thoại đã đăng xuất.".into(),
                        });
                    }
                }
                SyncControlEvent::SyncError {
                    sync_id,
                    err,
                    message,
                    is_last,
                } => {
                    let matches_active = self
                        .active
                        .as_ref()
                        .is_some_and(|r| sync_id.is_empty() || r.sync_id == sync_id);
                    if matches_active && is_last {
                        // `err == 502` means empty partition / no messages in range — advance cleanly!
                        let has_more_batches = self.active.as_ref().is_some_and(|r| {
                            matches!(
                                &r.phase,
                                SyncPhase::FetchingMessages {
                                    remaining_batches, ..
                                } if !remaining_batches.is_empty()
                            )
                        });
                        if err == 502 || (err == 999 && has_more_batches) {
                            tracing::warn!(
                                "Sync V2 non-fatal batch err={err} ({message}); advancing to next batch"
                            );
                            latest_progress =
                                Some(self.advance_phase(session, store, ws_cmd_tx).await);
                        } else if let Some(run) = self.active.take() {
                            self.send_dispose(ws_cmd_tx, &run.sync_id, SYNC_DISPOSE_ERROR);
                            let hint = if err == 999 {
                                "Điện thoại từ chối gói partition (hãy mở sáng màn hình Zalo trên iPhone rồi bấm thử lại)"
                            } else {
                                message.as_str()
                            };
                            latest_progress = Some(PhoneSyncProgress {
                                running: false,
                                progress: 0.0,
                                discovered_convs: run.discovered_conv_count,
                                imported_messages: run.imported_messages,
                                status: format!(
                                    "✗ Lỗi Sync V2 (mã {err}): {hint} (đã nạp {} tin trước khi dừng).",
                                    run.imported_messages
                                ),
                            });
                        }
                    }
                }
                SyncControlEvent::EmptyDone { sync_id } => {
                    let matches_active = self
                        .active
                        .as_ref()
                        .is_some_and(|r| sync_id.is_empty() || r.sync_id == sync_id);
                    if matches_active {
                        latest_progress = Some(self.advance_phase(session, store, ws_cmd_tx).await);
                    }
                }
                SyncControlEvent::BatchReady {
                    url,
                    sync_id,
                    batch_type,
                    is_last,
                    ..
                } => {
                    let matches_active = self
                        .active
                        .as_ref()
                        .is_some_and(|r| sync_id.is_empty() || r.sync_id == sync_id);
                    if !matches_active {
                        continue;
                    }
                    if let Some(ref mut r) = self.active {
                        if !r.seen_urls.insert(url.clone()) {
                            continue;
                        }
                    }

                    if batch_type == 2 {
                        match self
                            .process_metadata_batch(session, store, &url, is_last)
                            .await
                        {
                            Ok((new_msgs, finished)) => {
                                total_new_msgs += new_msgs;
                                if finished {
                                    latest_progress =
                                        Some(self.advance_phase(session, store, ws_cmd_tx).await);
                                } else if let Some(ref r) = self.active {
                                    latest_progress = Some(PhoneSyncProgress {
                                        running: true,
                                        progress: self.estimate_progress(r),
                                        discovered_convs: r.discovered_conv_count,
                                        imported_messages: r.imported_messages,
                                        status: format!(
                                            "🔐 Đã thiết lập khóa phiên E2EE với iPhone (đã nạp {} tin)...",
                                            r.imported_messages
                                        ),
                                    });
                                }
                            }
                            Err(e) => {
                                tracing::warn!("Sync V2 metadata batch error: {e}");
                                if let Some(run) = self.active.take() {
                                    self.send_dispose(ws_cmd_tx, &run.sync_id, SYNC_DISPOSE_ERROR);
                                    latest_progress = Some(PhoneSyncProgress {
                                        running: false,
                                        progress: 0.0,
                                        discovered_convs: run.discovered_conv_count,
                                        imported_messages: run.imported_messages,
                                        status: format!("✗ Giải mã khóa phiên Sync V2 thất bại: {e}"),
                                    });
                                }
                            }
                        }
                    } else {
                        let has_session = self
                            .active
                            .as_ref()
                            .is_some_and(|r| r.session_record.is_some());
                        if !has_session {
                            if let Some(ref mut r) = self.active {
                                r.pending_msg_batches.push((url, is_last));
                            }
                            continue;
                        }
                        match self.process_data_batch(session, store, &url).await {
                            Ok(new_msgs) => {
                                total_new_msgs += new_msgs;
                                if is_last {
                                    latest_progress =
                                        Some(self.advance_phase(session, store, ws_cmd_tx).await);
                                } else if let Some(ref r) = self.active {
                                    latest_progress = Some(PhoneSyncProgress {
                                        running: true,
                                        progress: self.estimate_progress(r),
                                        discovered_convs: r.discovered_conv_count,
                                        imported_messages: r.imported_messages,
                                        status: format!(
                                            "📥 Đang giải mã tin nhắn từ điện thoại ({} hội thoại • {} tin mới)...",
                                            r.discovered_conv_count, r.imported_messages
                                        ),
                                    });
                                }
                            }
                            Err(e) => {
                                tracing::warn!("Sync V2 data batch error: {e}");
                                if is_last {
                                    latest_progress =
                                        Some(self.advance_phase(session, store, ws_cmd_tx).await);
                                }
                            }
                        }
                    }
                }
            }
        }

        (latest_progress, total_new_msgs)
    }

    async fn process_metadata_batch(
        &mut self,
        session: &Session,
        store: &MessageStore,
        url: &str,
        is_last_meta: bool,
    ) -> Result<(usize, bool)> {
        let ik = Self::load_or_create_ik(store)?;
        let ek = self
            .active
            .as_ref()
            .map(|r| r.ek.clone())
            .ok_or_else(|| anyhow::anyhow!("no active sync run"))?;
        let raw = session
            .download_trusted_bytes(url, MAX_SYNC_BLOB_DOWNLOAD_BYTES)
            .await?;

        let (record, embedded_plaintexts) =
            tokio::task::spawn_blocking(move || -> Result<(Sync2SessionRecord, Vec<Vec<u8>>)> {
                let frames = split_sync_v2_frames(&raw)?;
                if frames.is_empty() {
                    anyhow::bail!("metadata batch rỗng");
                }
                let mut last_rec: Option<Sync2SessionRecord> = None;
                let mut pts = Vec::new();
                for frame in frames {
                    let (rec, pt, _sender_ik) = decrypt_metadata_cipher_with_sender(frame, &ik, &ek)?;
                    if !pt.is_empty() {
                        pts.push(pt);
                    }
                    last_rec = Some(rec);
                }
                Ok((
                    last_rec.ok_or_else(|| anyhow::anyhow!("missing session record"))?,
                    pts,
                ))
            })
            .await??;

        let pending = if let Some(ref mut r) = self.active {
            r.session_record = Some(record);
            std::mem::take(&mut r.pending_msg_batches)
        } else {
            Vec::new()
        };

        let mut new_msgs = 0usize;
        for pt in embedded_plaintexts {
            new_msgs += self.ingest_decrypted_payload(session, store, &pt).await?;
        }

        let mut saw_last = is_last_meta;
        for (p_url, p_last) in pending {
            if let Ok(n) = self.process_data_batch(session, store, &p_url).await {
                new_msgs += n;
            }
            if p_last {
                saw_last = true;
            }
        }
        Ok((new_msgs, saw_last))
    }

    async fn process_data_batch(
        &mut self,
        session: &Session,
        store: &MessageStore,
        url: &str,
    ) -> Result<usize> {
        let sess_rec = self
            .active
            .as_ref()
            .and_then(|r| r.session_record.clone())
            .ok_or_else(|| anyhow::anyhow!("missing Sync2SessionRecord"))?;

        let raw = session
            .download_trusted_bytes(url, MAX_SYNC_BLOB_DOWNLOAD_BYTES)
            .await?;
        let plaintexts = tokio::task::spawn_blocking(move || -> Result<Vec<Vec<u8>>> {
            let frames = split_sync_v2_frames(&raw)?;
            let mut out = Vec::with_capacity(frames.len());
            for frame in frames {
                let pt = decrypt_message_cipher(frame, &sess_rec)?;
                if !pt.is_empty() {
                    out.push(pt);
                }
            }
            Ok(out)
        })
        .await??;

        let mut new_msgs = 0usize;
        for pt in plaintexts {
            new_msgs += self.ingest_decrypted_payload(session, store, &pt).await?;
        }
        Ok(new_msgs)
    }

    async fn ingest_decrypted_payload(
        &mut self,
        session: &Session,
        store: &MessageStore,
        plaintext: &[u8],
    ) -> Result<usize> {
        let decompressed =
            decompress_sync_payload_bounded(plaintext, MAX_SYNC_PAYLOAD_DECOMPRESSED_BYTES)?;
        let is_conv_phase = self
            .active
            .as_ref()
            .is_some_and(|r| matches!(r.phase, SyncPhase::DiscoveringConversations));

        if is_conv_phase {
            if let Ok(conv_chunk) = decode_sync2_conversation_chunk(&decompressed) {
                if !conv_chunk.conversations.is_empty() {
                    let unresolved = collect_unresolved_global_ids_in_convs(
                        &conv_chunk.conversations,
                        &self.noise_map,
                    );
                    if !unresolved.is_empty() {
                        let resolved = decrypt_global_noise_ids(session, &unresolved).await;
                        self.noise_map.extend(resolved);
                    }
                    if let Some(ref mut r) = self.active {
                        r.discovered_convs.extend(conv_chunk.conversations);
                        r.discovered_conv_count = r.discovered_convs.len();
                    }
                    return Ok(0);
                }
            }
        }

        let msg_chunk = decode_sync2_message_chunk(&decompressed)?;
        if msg_chunk.partitions.is_empty() {
            return Ok(0);
        }

        let unresolved = collect_unresolved_global_ids_in_chunk(&msg_chunk, &self.noise_map);
        if !unresolved.is_empty() {
            let resolved = decrypt_global_noise_ids(session, &unresolved).await;
            self.noise_map.extend(resolved);
        }

        let own_uid = session.own_uid();
        let known_names: HashMap<String, String> = store
            .list_threads(2000)
            .unwrap_or_default()
            .into_iter()
            .map(|t| (t.id, t.name))
            .collect();

        let mut inserted = 0usize;
        for part in &msg_chunk.partitions {
            let Some((thread_id, is_group)) =
                normalize_partition_id(&part.id, None, &self.noise_map)
            else {
                continue;
            };
            for rec in &part.messages {
                if let Some(cm) = sync2_record_to_chat_message(
                    rec,
                    &thread_id,
                    is_group,
                    &own_uid,
                    &self.noise_map,
                    &known_names,
                ) {
                    let is_recalled = cm.msg_type == "chat.undo";
                    let db_rec = MessageRecord {
                        msg_id: cm.msg_id,
                        cli_msg_id: cm.cli_msg_id,
                        thread_id: cm.thread_id,
                        sender_id: cm.sender_id,
                        sender_name: cm.sender_name,
                        is_self: cm.is_self,
                        content: cm.content,
                        msg_type: cm.msg_type,
                        media_hash: None,
                        media_url: cm.media_url,
                        media_thumb_url: cm.media_thumb_url,
                        thumb_hash: None,
                        media_filename: cm.media_filename,
                        media_size_bytes: cm.media_size_bytes,
                        reactions_json: None,
                        is_recalled,
                        ts_ms: cm.ts_ms,
                        synced_remote: false,
                    };
                    if store
                        .insert_message_with_options(&db_rec, is_group, false)
                        .unwrap_or(false)
                    {
                        inserted += 1;
                    }
                }
            }
        }

        if let Some(ref mut r) = self.active {
            r.imported_messages += inserted;
        }
        Ok(inserted)
    }

    async fn advance_phase(
        &mut self,
        session: &Session,
        store: &MessageStore,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
    ) -> PhoneSyncProgress {
        let Some(mut run) = self.active.take() else {
            return PhoneSyncProgress {
                running: false,
                progress: 1.0,
                discovered_convs: 0,
                imported_messages: 0,
                status: "Sẵn sàng.".into(),
            };
        };

        // Always release the finished sub-session cleanly on phone via cmd 591
        self.send_dispose(ws_cmd_tx, &run.sync_id, SYNC_DISPOSE_SUCCESS);

        match run.phase {
            SyncPhase::DiscoveringConversations => {
                // Sort discovered conversations newest-first and preserve the phone's exact
                // raw global `conv_id` for Sync V2 partitions!
                // CRITICAL: iPhone rejects local numeric thread IDs with `transfer_error err=999`;
                // it requires `oneone/<raw_global_conv_id>` and `group/<raw_global_conv_id>`.
                run.discovered_convs
                    .sort_by_key(|a| std::cmp::Reverse(a.last_ts));

                let mut seen_parts = HashSet::new();
                let mut partitions: Vec<String> = Vec::new();
                for c in &run.discovered_convs {
                    let Some((_tid, is_grp)) =
                        normalize_partition_id(&c.conv_id, Some(c.conv_type), &self.noise_map)
                    else {
                        continue;
                    };
                    let trimmed = c.conv_id.trim();
                    let raw_bare = trimmed
                        .strip_prefix("group_")
                        .or_else(|| trimmed.strip_prefix('g'))
                        .or_else(|| trimmed.strip_prefix('G'))
                        .unwrap_or(trimmed);
                    if raw_bare.is_empty() {
                        continue;
                    }
                    let p = if is_grp {
                        format!("group/{raw_bare}")
                    } else {
                        format!("oneone/{raw_bare}")
                    };
                    if seen_parts.insert(p.clone()) {
                        partitions.push(p);
                    }
                }

                // Fallback ONLY if phone returned empty conversation list: resolve authentic
                // `globalId` via `getprofiles/v2` + `getmg-v2` (never raw local numeric IDs!).
                if partitions.is_empty() {
                    if let Ok(threads) = store.list_threads(120) {
                        let pairs: Vec<(String, bool)> = threads
                            .into_iter()
                            .map(|t| (t.id, t.is_group))
                            .collect();
                        let (resolved_parts, extra_map) =
                            resolve_thread_global_partitions(session, &pairs).await;
                        self.noise_map.extend(extra_map);
                        for p in resolved_parts {
                            if seen_parts.insert(p.clone()) {
                                partitions.push(p);
                            }
                        }
                    }
                }

                if run.max_conversations > 0 && partitions.len() > run.max_conversations {
                    partitions.truncate(run.max_conversations);
                }

                let total_convs = partitions.len();
                let mut queue: VecDeque<Vec<String>> = partitions
                    .chunks(SYNC2_MAX_QUERIES_PER_REQUEST)
                    .map(|c| c.to_vec())
                    .collect();
                let total_batches = queue.len();

                if let Some(first_batch) = queue.pop_front() {
                    if let Err(e) = self.dispatch_message_batch(
                        store,
                        ws_cmd_tx,
                        first_batch,
                        queue,
                        total_batches,
                        0,
                        total_convs,
                        run.imported_messages,
                        run.max_conversations,
                    ) {
                        return PhoneSyncProgress {
                            running: false,
                            progress: 0.0,
                            discovered_convs: total_convs,
                            imported_messages: run.imported_messages,
                            status: format!("✗ Không gửi được yêu cầu lô tin nhắn: {e}"),
                        };
                    }
                    let _ = session;
                    return PhoneSyncProgress {
                        running: true,
                        progress: 0.25,
                        discovered_convs: total_convs,
                        imported_messages: run.imported_messages,
                        status: format!(
                            "📥 Đã tìm thấy {total_convs} hội thoại — đang kéo lô tin nhắn 1/{total_batches}..."
                        ),
                    };
                }

                PhoneSyncProgress {
                    running: false,
                    progress: 1.0,
                    discovered_convs: 0,
                    imported_messages: run.imported_messages,
                    status: format!(
                        "✓ Đồng bộ xong (đã nạp {} tin nhắn).",
                        run.imported_messages
                    ),
                }
            }
            SyncPhase::FetchingMessages {
                mut remaining_batches,
                total_batches,
                completed_batches,
            } => {
                let done_batches = completed_batches + 1;
                if let Some(next_batch) = remaining_batches.pop_front() {
                    if let Err(e) = self.dispatch_message_batch(
                        store,
                        ws_cmd_tx,
                        next_batch,
                        remaining_batches,
                        total_batches,
                        done_batches,
                        run.discovered_conv_count,
                        run.imported_messages,
                        run.max_conversations,
                    ) {
                        return PhoneSyncProgress {
                            running: false,
                            progress: 0.0,
                            discovered_convs: run.discovered_conv_count,
                            imported_messages: run.imported_messages,
                            status: format!("✗ Lỗi gửi lô tiếp theo: {e}"),
                        };
                    }
                    let frac = 0.25 + 0.70 * (done_batches as f32 / total_batches.max(1) as f32);
                    return PhoneSyncProgress {
                        running: true,
                        progress: frac.clamp(0.25, 0.95),
                        discovered_convs: run.discovered_conv_count,
                        imported_messages: run.imported_messages,
                        status: format!(
                            "📥 Đang kéo lô tin nhắn {}/{total_batches} (đã nạp {} tin mới)...",
                            done_batches + 1,
                            run.imported_messages
                        ),
                    };
                }

                PhoneSyncProgress {
                    running: false,
                    progress: 1.0,
                    discovered_convs: run.discovered_conv_count,
                    imported_messages: run.imported_messages,
                    status: format!(
                        "✓ Hoàn tất đồng bộ từ điện thoại! Đã quét {} hội thoại và nạp {} tin nhắn mới vào máy.",
                        run.discovered_conv_count, run.imported_messages
                    ),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_message_batch(
        &mut self,
        store: &MessageStore,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
        batch_partitions: Vec<String>,
        remaining_batches: VecDeque<Vec<String>>,
        total_batches: usize,
        completed_batches: usize,
        discovered_conv_count: usize,
        imported_messages: usize,
        max_conversations: usize,
    ) -> Result<()> {
        let Some(ref tx) = ws_cmd_tx else {
            anyhow::bail!("WebSocket mất kết nối");
        };
        let ik = Self::load_or_create_ik(store)?;
        let ek = SyncCurveKeyPair::generate();
        let sync_id = random_sync_id(32);
        let current_ussidx = self.ussidx;
        self.ussidx = self.ussidx.wrapping_add(1);
        let req_id = self.next_req_id("s590m");

        let queries: Vec<Sync2QuerySpec> = batch_partitions
            .into_iter()
            .take(SYNC2_MAX_QUERIES_PER_REQUEST)
            .map(|partition| Sync2QuerySpec {
                partition,
                from: 0,
                to: SYNC2_MAX_TS_RANGE_END,
                limit: 100_000,
            })
            .collect();

        let body = build_sync_v2_ws_request(
            &req_id,
            &sync_id,
            &ik.public_key_base64(),
            &ek.public_key_base64(),
            &self.temp_key,
            "ZaloRust-PC",
            Sync2RequestType::Message,
            current_ussidx,
            &queries,
        );
        tx.send(WsClientCmd::SendJson {
            cmd: CMD_SYNC_REQUEST,
            sub_cmd: 0,
            body,
        })?;

        self.active = Some(ActiveSyncRun {
            sync_id,
            ek,
            phase: SyncPhase::FetchingMessages {
                remaining_batches,
                total_batches,
                completed_batches,
            },
            max_conversations,
            session_record: None,
            pending_msg_batches: Vec::new(),
            seen_urls: HashSet::new(),
            discovered_convs: Vec::new(),
            discovered_conv_count,
            imported_messages,
        });
        Ok(())
    }

    fn estimate_progress(&self, run: &ActiveSyncRun) -> f32 {
        match &run.phase {
            SyncPhase::DiscoveringConversations => 0.20,
            SyncPhase::FetchingMessages {
                total_batches,
                completed_batches,
                ..
            } => {
                let frac = (*completed_batches as f32 + 0.5) / (*total_batches).max(1) as f32;
                (0.25 + 0.70 * frac).clamp(0.25, 0.96)
            }
        }
    }
}

/// Expose `sync_v2` helper reference for sanity checks.
#[allow(dead_code)]
fn _keep_sync_v2_linked() {
    let _ = sync_v2::CMD_SYNC_MOBILE_WAKE_UP;
}
