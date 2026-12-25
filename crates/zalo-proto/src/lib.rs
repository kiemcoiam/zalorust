//! Pure-Rust Zalo Web/PC protocol library (`zalo-proto`).
//!
//! Designed with zero UI dependencies so it compiles cleanly across
//! Windows, macOS, Linux, and `aarch64-apple-ios` (via `zalo-ffi`).
//!
//! Protocol primitives reference the MIT/Apache-2.0 open-source research in
//! `ctdoteam1110/ctdozlite`.

pub mod chat;
pub mod crypto;
pub mod endpoints;
pub mod group;
pub mod history;
pub mod media;
pub mod pacer;
pub mod param_cipher;
pub mod qr;
pub mod session;
pub mod socket;
pub mod sync_v2;
pub mod sync_v2_crypto;

pub use chat::{
    ChatMessage, IncomingReactionEvent, MentionSpec, QuoteRef, ReactionKind, StickerInfo,
    ThreadInfo, TypingEvent, ZALO_REACTIONS,
};
pub use group::{GroupInfo, PollInfo, PollOption};
pub use media::{UploadedFile, UploadedPhoto};
pub use pacer::TrafficPacer;
pub use qr::QrTicket;
pub use session::{Domains, LoginInfo, Session, SessionError, SessionStatus};
pub use socket::{
    CursorUpdate, FileDoneEvent, LinkStatus, WsClientCmd, WsCursorMap, WsEvent, WsHandle,
};
pub use sync_v2::{Sync2QuerySpec, Sync2RequestType, SyncControlEvent};
pub use sync_v2_crypto::{Sync2SessionRecord, SyncCurveKeyPair};
