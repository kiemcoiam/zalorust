//! Local-first SQLite + Vietnamese accent-insensitive FTS5 store,
//! lightweight WebP thumbnail generator, and bounded LRU BLAKE3 media cache.

pub mod db;
pub mod media_cache;
pub mod models;
pub mod thumbnail;

pub use db::{fold_vietnamese, MessageStore};
pub use media_cache::{CacheStats, LruMediaCache};
pub use models::{
    mutate_reactions_json, parse_reactions_json, MediaBlobMeta, MessageRecord, ReactionSummary,
    ReactionUser, RecentEcardItem, RecentMediaItem, StarredMessageItem, StoreStats, ThreadRecord,
};
pub use thumbnail::{
    convert_image_to_webp, decode_rgba, encode_png_from_rgba, generate_webp_thumbnail,
    GeneratedThumb,
};
