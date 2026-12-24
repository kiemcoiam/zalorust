//! Pure-Rust Phone Sync V2 (iOS / Mobile) state machine for `zalo-desktop`.
//!
//! Orchestrates:
//! 1. Persistent Curve25519 identity key (DPAPI-sealed in `sync_kv`) + fresh ephemeral key per run
//! 2. Conversation discovery (`cmd 590`, `req.type = "conversation"`)
//! 3. Batched message retrieval (`cmd 590`, `req.type = "message"`, 25 partitions/batch, newest first)
//!    with incremental `from_ts` resume for heavy threads already synced locally
//! 4. Inbound `cmd 601/603` (`transfer_sync2`) control events, `batchType=2` metadata decryption,
//!    out-of-order `batchType=1` queueing + `idx` completion tracking, pure-Rust zstd/gzip/zlib
//!    decompression & protobuf decoding, and single-transaction SQLite batch inserts
//! 5. Automatic `cmd 592` (`mobileWakeUp`) & bounded 25s stall recovery so sync never hangs,
//!    plus clean session disposal (`cmd 591`) on completion, cancel, or error.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::Value;
use tokio::sync::mpsc as tokio_mpsc;
use zalo_proto::sync_v2::{
    build_mobile_wakeup_body, build_sync_ack_delete_body, build_sync_v2_ws_request,
    collect_unresolved_global_ids_in_chunk, collect_unresolved_global_ids_in_convs,
    decode_sync2_conversation_chunk, decode_sync2_message_chunk, decompress_sync_payload_bounded,
    decrypt_global_noise_ids, extract_sync_control_events, fetch_profiles_and_global_ids,
    is_global_noised_id, normalize_partition_id, random_sync_id, resolve_thread_global_partitions,
    sync2_record_to_chat_message, Sync2ConversationRecord, Sync2QuerySpec, Sync2RequestType,
    SyncControlEvent, CMD_SYNC_ACK_DELETE, CMD_SYNC_MOBILE_WAKE_UP, CMD_SYNC_REQUEST,
    MAX_SYNC_PAYLOAD_DECOMPRESSED_BYTES, SYNC2_MAX_QUERIES_PER_REQUEST, SYNC2_MAX_TS_RANGE_END,
    SYNC_DISPOSE_ERROR, SYNC_DISPOSE_OUTDATED, SYNC_DISPOSE_SUCCESS, SYNC_DISPOSE_USER_CANCEL,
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
const BATCH_STALL_TIMEOUT: Duration = Duration::from_secs(25);
const DISCOVERY_CONFIRM_WAIT_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_CONSECUTIVE_STALLS: u8 = 3;
const MAX_CONV_DISCOVERY_PAGES: usize = 6;
const CONV_DISCOVERY_PAGE_LIMIT: i64 = 1_000;
const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone)]
struct MessageBatchJob {
    partitions: Vec<String>,
    from_ts: i64,
    to_ts: i64,
    limit: i64,
    stage_label: &'static str,
}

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
    DiscoveringConversations {
        page_idx: usize,
        current_to: i64,
        page_received: usize,
        page_min_ts: Option<u64>,
    },
    FetchingMessages {
        remaining_batches: VecDeque<MessageBatchJob>,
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
    pending_msg_batches: Vec<(String, Option<u32>, bool)>,
    seen_urls: HashSet<String>,
    responsed_indices: HashSet<u32>,
    expected_total_batches: Option<u32>,
    saw_unindexed_last: bool,
    confirmed_by_phone: bool,
    last_activity_at: Instant,
    wakeup_sent: bool,
    consecutive_stalls: u8,
    discovered_convs: Vec<Sync2ConversationRecord>,
    discovered_conv_count: usize,
    imported_messages: usize,
}

impl ActiveSyncRun {
    fn touch(&mut self) {
        self.last_activity_at = Instant::now();
        self.wakeup_sent = false;
    }

    fn record_chunk_meta(&mut self, idx: Option<u32>, is_last: bool) {
        if let Some(i) = idx {
            self.responsed_indices.insert(i);
            if is_last {
                self.expected_total_batches = Some(i.saturating_add(1));
            }
        } else if is_last {
            self.saw_unindexed_last = true;
        }
    }

    fn is_sub_session_complete(&self) -> bool {
        if self.saw_unindexed_last {
            return true;
        }
        let Some(total) = self.expected_total_batches else {
            return false;
        };
        if total == 0 {
            return true;
        }
        // Accept both 0-based (`0..total`) and 1-based (`1..=total`) batch indices.
        let zero_based = (0..total).all(|i| self.responsed_indices.contains(&i));
        let count_covered = self.responsed_indices.len() >= total as usize;
        zero_based || count_covered
    }
}

#[derive(Default)]
pub struct PhoneSyncManager {
    temp_key: String,
    ussidx: u64,
    req_seq: u64,
    noise_map: HashMap<String, String>,
    name_cache: HashMap<String, String>,
    own_global_resolved: bool,
    active: Option<ActiveSyncRun>,
}

impl PhoneSyncManager {
    pub fn is_running(&self) -> bool {
        self.active.is_some()
    }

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

    fn send_dispose(
        &mut self,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
        sync_id: &str,
        reason: u8,
    ) {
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

    fn send_wakeup(
        &mut self,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
        sync_id: &str,
    ) {
        if let Some(ref tx) = ws_cmd_tx {
            let req_id = self.next_req_id("s592");
            let body = build_mobile_wakeup_body(sync_id, &req_id);
            let _ = tx.send(WsClientCmd::SendJson {
                cmd: CMD_SYNC_MOBILE_WAKE_UP,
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
            limit: CONV_DISCOVERY_PAGE_LIMIT,
        }];
        let body = build_sync_v2_ws_request(
            &req_id,
            &sync_id,
            &ik.public_key_base64(),
            &ek.public_key_base64(),
            &self.temp_key,
            "ZaloBT-PC",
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
            phase: SyncPhase::DiscoveringConversations {
                page_idx: 0,
                current_to: SYNC2_MAX_TS_RANGE_END,
                page_received: 0,
                page_min_ts: None,
            },
            max_conversations,
            session_record: None,
            pending_msg_batches: Vec::new(),
            seen_urls: HashSet::new(),
            responsed_indices: HashSet::new(),
            expected_total_batches: None,
            saw_unindexed_last: false,
            confirmed_by_phone: false,
            last_activity_at: Instant::now(),
            wakeup_sent: false,
            consecutive_stalls: 0,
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

    /// Targeted, ultra-fast Sync V2 for a single conversation (friend or group) directly from iPhone.
    pub async fn start_single_thread(
        &mut self,
        session: &Session,
        store: &MessageStore,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
        thread_id: &str,
        is_group: bool,
        thread_name: &str,
    ) -> Result<PhoneSyncProgress> {
        if ws_cmd_tx.is_none() {
            anyhow::bail!("WebSocket chưa trực tuyến — hãy đợi kết nối Zalo Online rồi thử lại.");
        }
        if let Some(prev) = self.active.take() {
            self.send_dispose(ws_cmd_tx, &prev.sync_id, SYNC_DISPOSE_USER_CANCEL);
        }

        let own_uid = session.own_uid();
        if !self.own_global_resolved && !own_uid.is_empty() {
            let (own_g2l, own_names) =
                fetch_profiles_and_global_ids(session, std::slice::from_ref(&own_uid)).await;
            self.noise_map.extend(own_g2l);
            self.name_cache.extend(own_names);
            self.own_global_resolved = true;
        }

        let (partitions, extra_map) =
            resolve_thread_global_partitions(session, &[(thread_id.to_string(), is_group)]).await;
        self.noise_map.extend(extra_map);

        let Some(partition) = partitions.into_iter().next() else {
            anyhow::bail!(
                "Không tra cứu được mã định danh đồng bộ (globalId) cho '{thread_name}'. Hãy thử bấm 'Tải nhanh tin mới' trước rồi thử lại."
            );
        };

        self.ussidx = 0;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let cutoff_90d = (now_ms - 90 * DAY_MS).max(0);
        let mut queue: VecDeque<MessageBatchJob> = VecDeque::new();
        queue.push_back(MessageBatchJob {
            partitions: vec![partition.clone()],
            from_ts: cutoff_90d,
            to_ts: SYNC2_MAX_TS_RANGE_END,
            limit: 5_000,
            stage_label: "90 ngày gần nhất",
        });
        queue.push_back(MessageBatchJob {
            partitions: vec![partition],
            from_ts: 0,
            to_ts: cutoff_90d,
            limit: 100_000,
            stage_label: "lịch sử cũ hơn 90 ngày",
        });
        let total_batches = queue.len();
        let first_batch = queue
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("empty single-thread batch"))?;
        self.dispatch_message_batch(
            store,
            ws_cmd_tx,
            first_batch,
            queue,
            total_batches,
            0,
            1,
            0,
            1,
            0,
            false,
        )?;

        Ok(PhoneSyncProgress {
            running: true,
            progress: 0.15,
            discovered_convs: 1,
            imported_messages: 0,
            status: format!(
                "📱 Đang kéo tin nhắn hội thoại '{thread_name}' từ iPhone (mở Zalo trên iPhone và bấm 'Đồng bộ ngay' nếu được hỏi)..."
            ),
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

    /// Periodic watchdog tick (called every ~5s from the worker loop) so Sync V2 never hangs
    /// indefinitely if iPhone sleeps, drops a chunk, or pauses between batches.
    pub async fn tick(
        &mut self,
        session: &Session,
        store: &MessageStore,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
    ) -> Option<PhoneSyncProgress> {
        let (sync_id, elapsed, wakeup_sent, is_discovery, confirmed, progress, convs, imported) = {
            let r = self.active.as_ref()?;
            (
                r.sync_id.clone(),
                r.last_activity_at.elapsed(),
                r.wakeup_sent,
                matches!(r.phase, SyncPhase::DiscoveringConversations { .. }),
                r.confirmed_by_phone,
                self.estimate_progress(r),
                r.discovered_conv_count,
                r.imported_messages,
            )
        };

        let threshold = if !confirmed {
            DISCOVERY_CONFIRM_WAIT_TIMEOUT
        } else {
            BATCH_STALL_TIMEOUT
        };

        if elapsed < threshold {
            return None;
        }

        if !wakeup_sent {
            self.send_wakeup(ws_cmd_tx, &sync_id);
            if let Some(ref mut r) = self.active {
                r.wakeup_sent = true;
                r.last_activity_at = Instant::now();
            }
            return Some(PhoneSyncProgress {
                running: true,
                progress,
                discovered_convs: convs,
                imported_messages: imported,
                status: format!(
                    "⏳ Đang gửi tín hiệu đánh thức Zalo trên iPhone (đã lưu {imported} tin — giữ màn hình Zalo mở)..."
                ),
            });
        }

        // Still silent after wakeup -> dispose stalled sub-session and advance cleanly!
        tracing::warn!(
            "Sync V2 sub-session {} timed out after wakeup (discovery={is_discovery}); advancing",
            sync_id.chars().take(8).collect::<String>()
        );
        if let Some(ref mut r) = self.active {
            r.consecutive_stalls = r.consecutive_stalls.saturating_add(1);
            if !is_discovery && r.consecutive_stalls >= MAX_CONSECUTIVE_STALLS {
                let finished = self.active.take()?;
                self.send_dispose(ws_cmd_tx, &finished.sync_id, SYNC_DISPOSE_OUTDATED);
                return Some(PhoneSyncProgress {
                    running: false,
                    progress: 1.0,
                    discovered_convs: finished.discovered_conv_count,
                    imported_messages: finished.imported_messages,
                    status: format!(
                        "✓ Đã tạm hoàn tất đồng bộ ({} hội thoại • {} tin nhắn mới; iPhone tạm ngừng phản hồi các lô còn lại — bạn có thể bấm đồng bộ tiếp bất cứ lúc nào).",
                        finished.discovered_conv_count, finished.imported_messages
                    ),
                });
            }
        }
        Some(
            self.advance_phase(session, store, ws_cmd_tx, SYNC_DISPOSE_OUTDATED)
                .await,
        )
    }

    /// Process any incoming WS event (`cmd 590` ACK error or `cmd 601/603` Sync V2 controls).
    /// Returns `(Option<PhoneSyncProgress>, newly_imported_messages_count)`.
    pub async fn handle_ws_event(
        &mut self,
        ev: &WsEvent,
        session: &Session,
        store: &MessageStore,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
    ) -> (Option<PhoneSyncProgress>, usize) {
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
                            discovered_convs: run
                                .as_ref()
                                .map(|r| r.discovered_conv_count)
                                .unwrap_or(0),
                            imported_messages: run
                                .as_ref()
                                .map(|r| r.imported_messages)
                                .unwrap_or(0),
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
                    if let Some(ref mut r) = self.active {
                        r.touch();
                        let convs = r.discovered_conv_count;
                        let imported = r.imported_messages;
                        latest_progress = Some(PhoneSyncProgress {
                            running: true,
                            progress: 0.12,
                            discovered_convs: convs,
                            imported_messages: imported,
                            status: "📱 Điện thoại đã nhận tín hiệu — bấm 'Đồng bộ ngay' trên iPhone!"
                                .into(),
                        });
                    }
                }
                SyncControlEvent::UserConfirmed { .. } | SyncControlEvent::MobileActive { .. } => {
                    if let Some(ref mut r) = self.active {
                        r.confirmed_by_phone = true;
                        r.touch();
                    }
                    if let Some(ref r) = self.active {
                        latest_progress = Some(PhoneSyncProgress {
                            running: true,
                            progress: self.estimate_progress(r).max(0.18),
                            discovered_convs: r.discovered_conv_count,
                            imported_messages: r.imported_messages,
                            status: format!(
                                "✓ Điện thoại đã xác nhận! Đang truyền & giải mã tin nhắn ({} tin mới)...",
                                r.imported_messages
                            ),
                        });
                    }
                }
                SyncControlEvent::MobileIdle { sync_id } => {
                    let wake_sid = self
                        .active
                        .as_ref()
                        .filter(|r| sync_id.is_empty() || r.sync_id == sync_id)
                        .map(|r| r.sync_id.clone());
                    if let Some(sid) = wake_sid {
                        self.send_wakeup(ws_cmd_tx, &sid);
                        if let Some(ref mut r) = self.active {
                            r.wakeup_sent = true;
                            r.last_activity_at = Instant::now();
                        }
                    }
                    if let Some(ref r) = self.active {
                        latest_progress = Some(PhoneSyncProgress {
                            running: true,
                            progress: self.estimate_progress(r),
                            discovered_convs: r.discovered_conv_count,
                            imported_messages: r.imported_messages,
                            status: "⏳ Zalo trên điện thoại đang tạm nghỉ nền — đã gửi lệnh đánh thức, hãy giữ màn hình Zalo mở..."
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
                            status: format!(
                                "Đã hủy hoặc từ chối đồng bộ trên điện thoại (đã lưu {} tin nhắn).",
                                run.imported_messages
                            ),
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
                    if !matches_active {
                        continue;
                    }
                    if let Some(ref mut r) = self.active {
                        r.touch();
                    }
                    if is_last {
                        let has_more_batches = self.active.as_ref().is_some_and(|r| {
                            matches!(
                                &r.phase,
                                SyncPhase::FetchingMessages {
                                    remaining_batches, ..
                                } if !remaining_batches.is_empty()
                            )
                        });
                        if err == 502 || has_more_batches {
                            tracing::warn!(
                                "Sync V2 non-fatal batch err={err} ({message}); advancing to next batch"
                            );
                            latest_progress = Some(
                                self.advance_phase(session, store, ws_cmd_tx, SYNC_DISPOSE_SUCCESS)
                                    .await,
                            );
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
                        if let Some(ref mut r) = self.active {
                            r.consecutive_stalls = 0;
                        }
                        latest_progress = Some(
                            self.advance_phase(session, store, ws_cmd_tx, SYNC_DISPOSE_SUCCESS)
                                .await,
                        );
                    }
                }
                SyncControlEvent::BatchReady {
                    url,
                    sync_id,
                    batch_type,
                    idx,
                    is_last,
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
                        r.confirmed_by_phone = true;
                        r.consecutive_stalls = 0;
                        r.touch();
                    }

                    if batch_type == 2 {
                        match self
                            .process_metadata_batch(session, store, &url, idx, is_last)
                            .await
                        {
                            Ok((new_msgs, finished)) => {
                                total_new_msgs += new_msgs;
                                if finished {
                                    latest_progress = Some(
                                        self.advance_phase(
                                            session,
                                            store,
                                            ws_cmd_tx,
                                            SYNC_DISPOSE_SUCCESS,
                                        )
                                        .await,
                                    );
                                } else if let Some(ref r) = self.active {
                                    latest_progress = Some(PhoneSyncProgress {
                                        running: true,
                                        progress: self.estimate_progress(r),
                                        discovered_convs: r.discovered_conv_count,
                                        imported_messages: r.imported_messages,
                                        status: format!(
                                            "🔐 Đã thiết lập khóa phiên E2EE với iPhone (đã nạp {} tin mới)...",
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
                                        status: format!(
                                            "✗ Giải mã khóa phiên Sync V2 thất bại: {e}"
                                        ),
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
                                r.pending_msg_batches.push((url, idx, is_last));
                            }
                            continue;
                        }
                        match self.process_data_batch(session, store, &url).await {
                            Ok(new_msgs) => {
                                total_new_msgs += new_msgs;
                                let complete = if let Some(ref mut r) = self.active {
                                    r.record_chunk_meta(idx, is_last);
                                    r.touch();
                                    r.is_sub_session_complete()
                                } else {
                                    false
                                };
                                if complete {
                                    latest_progress = Some(
                                        self.advance_phase(
                                            session,
                                            store,
                                            ws_cmd_tx,
                                            SYNC_DISPOSE_SUCCESS,
                                        )
                                        .await,
                                    );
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
                                let complete = if let Some(ref mut r) = self.active {
                                    r.record_chunk_meta(idx, is_last);
                                    r.is_sub_session_complete()
                                } else {
                                    false
                                };
                                if complete {
                                    latest_progress = Some(
                                        self.advance_phase(
                                            session,
                                            store,
                                            ws_cmd_tx,
                                            SYNC_DISPOSE_SUCCESS,
                                        )
                                        .await,
                                    );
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
        idx: Option<u32>,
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
                    let (rec, pt, _sender_ik) =
                        decrypt_metadata_cipher_with_sender(frame, &ik, &ek)?;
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
            r.record_chunk_meta(idx, is_last_meta);
            r.touch();
            std::mem::take(&mut r.pending_msg_batches)
        } else {
            Vec::new()
        };

        let mut new_msgs = 0usize;
        for pt in embedded_plaintexts {
            new_msgs += self.ingest_decrypted_payload(session, store, &pt).await?;
        }

        for (p_url, p_idx, p_last) in pending {
            if let Ok(n) = self.process_data_batch(session, store, &p_url).await {
                new_msgs += n;
            }
            if let Some(ref mut r) = self.active {
                r.record_chunk_meta(p_idx, p_last);
                r.touch();
            }
        }
        let complete = self
            .active
            .as_ref()
            .is_some_and(ActiveSyncRun::is_sub_session_complete);
        Ok((new_msgs, complete))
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
            .is_some_and(|r| matches!(r.phase, SyncPhase::DiscoveringConversations { .. }));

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
                    let chunk_len = conv_chunk.conversations.len();
                    let chunk_min_ts = conv_chunk
                        .conversations
                        .iter()
                        .map(|c| c.last_ts)
                        .filter(|&ts| ts > 0)
                        .min();
                    if let Some(ref mut r) = self.active {
                        if let SyncPhase::DiscoveringConversations {
                            ref mut page_received,
                            ref mut page_min_ts,
                            ..
                        } = r.phase
                        {
                            *page_received += chunk_len;
                            if let Some(mts) = chunk_min_ts {
                                *page_min_ts = Some(match *page_min_ts {
                                    Some(prev) => prev.min(mts),
                                    None => mts,
                                });
                            }
                        }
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
        if !self.own_global_resolved && !own_uid.is_empty() {
            let (own_g2l, own_names) =
                fetch_profiles_and_global_ids(session, std::slice::from_ref(&own_uid)).await;
            self.noise_map.extend(own_g2l);
            self.name_cache.extend(own_names);
            self.own_global_resolved = true;
        }

        let mut known_names: HashMap<String, String> = store
            .list_threads(2000)
            .unwrap_or_default()
            .into_iter()
            .map(|t| (t.id, t.name))
            .collect();
        known_names.extend(self.name_cache.clone());

        // Fetch display names for any newly resolved numeric group senders not yet cached
        let mut missing_name_uids: Vec<String> = Vec::new();
        let mut seen_missing = HashSet::new();
        for part in &msg_chunk.partitions {
            for rec in &part.messages {
                let raw = zalo_proto::sync_v2::strip_conv_prefix(&rec.sender_id);
                let resolved = self
                    .noise_map
                    .get(&rec.sender_id)
                    .or_else(|| self.noise_map.get(raw))
                    .map(String::as_str)
                    .unwrap_or(raw);
                if resolved != "0"
                    && resolved != own_uid
                    && resolved.bytes().all(|b| b.is_ascii_digit())
                    && !resolved.is_empty()
                    && !known_names.contains_key(resolved)
                    && seen_missing.insert(resolved.to_string())
                {
                    missing_name_uids.push(resolved.to_string());
                }
            }
        }
        if !missing_name_uids.is_empty() {
            let (extra_g2l, extra_names) =
                fetch_profiles_and_global_ids(session, &missing_name_uids).await;
            self.noise_map.extend(extra_g2l);
            for (u, n) in &extra_names {
                self.name_cache.insert(u.clone(), n.clone());
            }
            known_names.extend(extra_names);
        }

        let mut batch_records: Vec<(MessageRecord, bool)> = Vec::new();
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
                    batch_records.push((
                        MessageRecord {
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
                        },
                        is_group,
                    ));
                }
            }
        }

        // Single-transaction SQLite batch insert (100-300x faster than row-by-row auto-commit!)
        let inserted = store.insert_messages_batch(&batch_records)?;
        if let Some(ref mut r) = self.active {
            r.imported_messages += inserted;
            r.touch();
        }
        Ok(inserted)
    }

    async fn advance_phase(
        &mut self,
        session: &Session,
        store: &MessageStore,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
        dispose_reason: u8,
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

        // Always release the finished sub-session cleanly on phone via cmd 591,
        // then pause briefly so iPhone closes it cleanly before receiving the next cmd 590.
        self.send_dispose(ws_cmd_tx, &run.sync_id, dispose_reason);
        tokio::time::sleep(Duration::from_millis(250)).await;

        match run.phase {
            SyncPhase::DiscoveringConversations {
                page_idx,
                current_to,
                page_received,
                page_min_ts,
            } => {
                // Paginate conversation discovery across multiple pages (matching Zalo PC)
                // when iPhone returns a full page and user wants more conversations.
                let want_more_pages = page_received >= 200
                    && page_idx + 1 < MAX_CONV_DISCOVERY_PAGES
                    && (run.max_conversations == 0
                        || run.discovered_convs.len() < run.max_conversations);
                if want_more_pages {
                    if let Some(min_ts_u64) = page_min_ts {
                        let min_ts = i64::try_from(min_ts_u64).unwrap_or(0);
                        let next_to = if min_ts >= current_to {
                            current_to.saturating_sub(1)
                        } else {
                            min_ts
                        };
                        if next_to > 0 {
                            if let Ok(prog) = self.dispatch_discovery_page(
                                store,
                                ws_cmd_tx,
                                page_idx + 1,
                                next_to,
                                run.max_conversations,
                                run.discovered_convs,
                                run.imported_messages,
                            ) {
                                return prog;
                            }
                            return PhoneSyncProgress {
                                running: false,
                                progress: 0.0,
                                discovered_convs: run.discovered_conv_count,
                                imported_messages: run.imported_messages,
                                status: "✗ Mất kết nối WebSocket khi quét trang hội thoại tiếp theo."
                                    .into(),
                            };
                        }
                    }
                }

                // Pre-resolve own global ID before fetching messages so sent messages
                // align to the RIGHT side across both 1-1 and group chats!
                let own_uid = session.own_uid();
                if !self.own_global_resolved && !own_uid.is_empty() {
                    let (own_g2l, own_names) =
                        fetch_profiles_and_global_ids(session, std::slice::from_ref(&own_uid))
                            .await;
                    self.noise_map.extend(own_g2l);
                    self.name_cache.extend(own_names);
                    self.own_global_resolved = true;
                }

                // Sort discovered conversations newest-first and preserve the phone's exact
                // raw global `conv_id` for Sync V2 partitions!
                // CRITICAL: Do NOT drop discovered base32 global conversations just because
                // `/api/gid/decrypt` hasn't resolved them yet — `conv_type` already tells us
                // whether it's `group/` or `oneone/`!
                run.discovered_convs
                    .sort_by_key(|a| std::cmp::Reverse(a.last_ts));

                let mut seen_parts = HashSet::new();
                let mut seen_local_tids = HashSet::new();
                let mut partitions: Vec<String> = Vec::new();
                for c in &run.discovered_convs {
                    let trimmed = c.conv_id.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let normalized =
                        normalize_partition_id(trimmed, Some(c.conv_type), &self.noise_map);
                    let raw_bare = trimmed
                        .strip_prefix("group/")
                        .or_else(|| trimmed.strip_prefix("group_"))
                        .or_else(|| trimmed.strip_prefix("oneone/"))
                        .or_else(|| trimmed.strip_prefix("oneone_"))
                        .or_else(|| trimmed.strip_prefix('g'))
                        .or_else(|| trimmed.strip_prefix('G'))
                        .unwrap_or(trimmed);
                    if raw_bare.is_empty() {
                        continue;
                    }
                    // Skip raw local numeric IDs unless they actually came from a valid global ID;
                    // numeric-only threads will be cleanly resolved to authentic `globalId` below.
                    let is_grp = if let Some((ref tid, grp)) = normalized {
                        seen_local_tids.insert(tid.clone());
                        grp
                    } else if is_global_noised_id(raw_bare) {
                        c.conv_type == 2
                            || trimmed.starts_with("group/")
                            || trimmed.starts_with("group_")
                            || trimmed.starts_with('g')
                            || trimmed.starts_with('G')
                    } else {
                        continue;
                    };
                    if !is_global_noised_id(raw_bare) {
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

                // ALWAYS merge known friends & groups from local SQLite directory (matching Zalo PC!),
                // NOT only when `partitions.is_empty()` — because iPhone's Conversation discovery
                // often omits older/1-1 chats (like a friend you chatted with a few days ago).
                let dir_limit = if run.max_conversations == 0 {
                    2000
                } else {
                    run.max_conversations.max(200)
                };
                if let Ok(threads) = store.list_threads(dir_limit) {
                    let missing_pairs: Vec<(String, bool)> = threads
                        .into_iter()
                        .filter(|t| !seen_local_tids.contains(&t.id))
                        .map(|t| (t.id, t.is_group))
                        .collect();
                    if !missing_pairs.is_empty() {
                        let (resolved_parts, extra_map) =
                            resolve_thread_global_partitions(session, &missing_pairs).await;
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

                // Fast-first 3-stage sync (matching Zalo PC):
                // Stage 1: Latest 30 messages for EVERY conversation FIRST (~20–60s so every friend/group appears immediately!)
                // Stage 2: Full last 90 days
                // Stage 3: Full older history (> 90 days)
                let now_ms = chrono::Utc::now().timestamp_millis();
                let cutoff_90d = (now_ms - 90 * DAY_MS).max(0);
                let stages: [(&'static str, i64, i64, i64); 3] = [
                    ("⚡ 30 tin mới nhất mỗi hội thoại", 0, SYNC2_MAX_TS_RANGE_END, 30),
                    ("📥 90 ngày gần nhất", cutoff_90d, SYNC2_MAX_TS_RANGE_END, 5_000),
                    ("📚 lịch sử cũ hơn 90 ngày", 0, cutoff_90d, 100_000),
                ];

                let mut queue: VecDeque<MessageBatchJob> = VecDeque::new();
                for (stage_label, from_ts, to_ts, limit) in stages {
                    for chunk in partitions.chunks(SYNC2_MAX_QUERIES_PER_REQUEST) {
                        queue.push_back(MessageBatchJob {
                            partitions: chunk.to_vec(),
                            from_ts,
                            to_ts,
                            limit,
                            stage_label,
                        });
                    }
                }
                let total_batches = queue.len();

                if let Some(first_batch) = queue.pop_front() {
                    let stage_lbl = first_batch.stage_label;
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
                        run.consecutive_stalls,
                        true,
                    ) {
                        return PhoneSyncProgress {
                            running: false,
                            progress: 0.0,
                            discovered_convs: total_convs,
                            imported_messages: run.imported_messages,
                            status: format!("✗ Không gửi được yêu cầu lô tin nhắn: {e}"),
                        };
                    }
                    return PhoneSyncProgress {
                        running: true,
                        progress: 0.20,
                        discovered_convs: total_convs,
                        imported_messages: run.imported_messages,
                        status: format!(
                            "📥 Đã gom {total_convs} hội thoại (iPhone + danh bạ) — đang kéo {stage_lbl} (lô 1/{total_batches})..."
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
                ..
            } => {
                let done_batches = completed_batches + 1;
                if let Some(next_batch) = remaining_batches.pop_front() {
                    let stage_lbl = next_batch.stage_label;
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
                        run.consecutive_stalls,
                        true,
                    ) {
                        return PhoneSyncProgress {
                            running: false,
                            progress: 0.0,
                            discovered_convs: run.discovered_conv_count,
                            imported_messages: run.imported_messages,
                            status: format!("✗ Lỗi gửi lô tiếp theo: {e}"),
                        };
                    }
                    let frac = 0.20 + 0.75 * (done_batches as f32 / total_batches.max(1) as f32);
                    return PhoneSyncProgress {
                        running: true,
                        progress: frac.clamp(0.20, 0.96),
                        discovered_convs: run.discovered_conv_count,
                        imported_messages: run.imported_messages,
                        status: format!(
                            "📥 Đang kéo {stage_lbl} — lô {}/{total_batches} (đã nạp {} tin mới)...",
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
    fn dispatch_discovery_page(
        &mut self,
        store: &MessageStore,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
        page_idx: usize,
        current_to: i64,
        max_conversations: usize,
        discovered_convs: Vec<Sync2ConversationRecord>,
        imported_messages: usize,
    ) -> Result<PhoneSyncProgress> {
        let Some(ref tx) = ws_cmd_tx else {
            anyhow::bail!("WebSocket mất kết nối");
        };
        let ik = Self::load_or_create_ik(store)?;
        let ek = SyncCurveKeyPair::generate();
        let sync_id = random_sync_id(32);
        let current_ussidx = self.ussidx;
        self.ussidx = self.ussidx.wrapping_add(1);
        let req_id = self.next_req_id("s590c");
        let queries = vec![Sync2QuerySpec {
            partition: String::new(),
            from: 0,
            to: current_to,
            limit: CONV_DISCOVERY_PAGE_LIMIT,
        }];
        let body = build_sync_v2_ws_request(
            &req_id,
            &sync_id,
            &ik.public_key_base64(),
            &ek.public_key_base64(),
            &self.temp_key,
            "ZaloBT-PC",
            Sync2RequestType::Conversation,
            current_ussidx,
            &queries,
        );
        tx.send(WsClientCmd::SendJson {
            cmd: CMD_SYNC_REQUEST,
            sub_cmd: 0,
            body,
        })?;

        let discovered_conv_count = discovered_convs.len();
        self.active = Some(ActiveSyncRun {
            sync_id,
            ek,
            phase: SyncPhase::DiscoveringConversations {
                page_idx,
                current_to,
                page_received: 0,
                page_min_ts: None,
            },
            max_conversations,
            session_record: None,
            pending_msg_batches: Vec::new(),
            seen_urls: HashSet::new(),
            responsed_indices: HashSet::new(),
            expected_total_batches: None,
            saw_unindexed_last: false,
            confirmed_by_phone: true,
            last_activity_at: Instant::now(),
            wakeup_sent: false,
            consecutive_stalls: 0,
            discovered_convs,
            discovered_conv_count,
            imported_messages,
        });

        Ok(PhoneSyncProgress {
            running: true,
            progress: (0.12 + (page_idx as f32) * 0.015).min(0.19),
            discovered_convs: discovered_conv_count,
            imported_messages,
            status: format!(
                "🔎 Đang quét danh sách hội thoại trên iPhone (trang {}, đã tìm thấy {discovered_conv_count} hội thoại)...",
                page_idx + 1
            ),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_message_batch(
        &mut self,
        store: &MessageStore,
        ws_cmd_tx: &Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
        job: MessageBatchJob,
        remaining_batches: VecDeque<MessageBatchJob>,
        total_batches: usize,
        completed_batches: usize,
        discovered_conv_count: usize,
        imported_messages: usize,
        max_conversations: usize,
        consecutive_stalls: u8,
        confirmed_by_phone: bool,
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

        let queries: Vec<Sync2QuerySpec> = job
            .partitions
            .into_iter()
            .take(SYNC2_MAX_QUERIES_PER_REQUEST)
            .map(|partition| Sync2QuerySpec {
                partition,
                from: job.from_ts,
                to: job.to_ts,
                limit: job.limit,
            })
            .collect();

        let body = build_sync_v2_ws_request(
            &req_id,
            &sync_id,
            &ik.public_key_base64(),
            &ek.public_key_base64(),
            &self.temp_key,
            "ZaloBT-PC",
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
            responsed_indices: HashSet::new(),
            expected_total_batches: None,
            saw_unindexed_last: false,
            confirmed_by_phone,
            last_activity_at: Instant::now(),
            wakeup_sent: false,
            consecutive_stalls,
            discovered_convs: Vec::new(),
            discovered_conv_count,
            imported_messages,
        });
        Ok(())
    }

    fn estimate_progress(&self, run: &ActiveSyncRun) -> f32 {
        match &run.phase {
            SyncPhase::DiscoveringConversations { page_idx, .. } => {
                (0.12 + (*page_idx as f32) * 0.015).min(0.19)
            }
            SyncPhase::FetchingMessages {
                total_batches,
                completed_batches,
                ..
            } => {
                let frac = (*completed_batches as f32 + 0.5) / (*total_batches).max(1) as f32;
                (0.20 + 0.75 * frac).clamp(0.20, 0.96)
            }
        }
    }
}
