//! Full-color Twemoji PNG resolver & disk cache for `egui`.
//!
//! `egui` (`ab_glyph`) only rasterizes monochrome font outlines and cannot render
//! Windows `COLR`/`CPAL` color emoji tables. To display crisp, colorful emojis
//! matching Zalo PC / modern chat apps, we map Unicode emojis to Twemoji 72x72
//! PNGs, cache them permanently under `{data_dir}/emoji_cache/{codepoint}.png`,
//! and render them as GPU textures.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use zalo_store::decode_rgba;

const TWEMOJI_CDN_PRIMARY: &str = "https://cdn.jsdelivr.net/gh/jdecked/twemoji@15.1.0/assets/72x72";
const TWEMOJI_CDN_FALLBACK: &str = "https://cdnjs.cloudflare.com/ajax/libs/twemoji/14.0.2/72x72";
const MAX_EMOJI_PNG_BYTES: usize = 128 * 1024;

/// Segment of a chat message split into plain text runs and color-renderable emoji spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextSegment<'a> {
    Text(&'a str),
    Emoji { raw: &'a str, codepoint: String },
}

/// Map a Zalo reaction key (`heart`, `like`, `haha`, `wow`, `sad`, `angry`)
/// to its Twemoji hex codepoint.
pub fn reaction_to_codepoint(key: &str) -> &'static str {
    match key {
        "heart" => "2764",
        "like" => "1f44d",
        "haha" => "1f606",
        "wow" => "1f62e",
        "sad" => "1f622",
        "angry" => "1f620",
        _ => "2b50",
    }
}

/// Convert a single Unicode emoji string (e.g. `"❤️"`, `"👍"`, `"🇻🇳"`, `"✌️"`)
/// into Twemoji's lowercase dash-separated hex filename stem (e.g. `"2764"`, `"1f44d"`).
pub fn emoji_to_twemoji_codepoint(emoji: &str) -> Option<String> {
    let trimmed = emoji.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_zwj = trimmed.chars().any(|c| c == '\u{200d}');
    let mut parts = Vec::new();
    for ch in trimmed.chars() {
        if !has_zwj && ch == '\u{fe0f}' {
            continue;
        }
        parts.push(format!("{:x}", ch as u32));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("-"))
    }
}

/// Split a message line into plain text runs and Twemoji-renderable emoji runs.
pub fn split_text_and_emojis(input: &str) -> Vec<TextSegment<'_>> {
    let mut segments = Vec::new();
    let mut text_start = 0usize;
    let mut iter = input.char_indices().peekable();

    while let Some((idx, ch)) = iter.next() {
        if !is_emoji_start(ch) {
            continue;
        }
        let mut end = idx + ch.len_utf8();

        // Regional indicator pair (e.g., 🇻🇳)
        if is_regional_indicator(ch) {
            if let Some(&(nidx, nch)) = iter.peek() {
                if is_regional_indicator(nch) {
                    iter.next();
                    end = nidx + nch.len_utf8();
                }
            }
        } else {
            // Consume optional VS16, skin tone modifiers, keycap combining mark, or ZWJ sequences
            while let Some(&(nidx, nch)) = iter.peek() {
                if nch == '\u{fe0f}' || nch == '\u{20e3}' || is_skin_tone(nch) {
                    iter.next();
                    end = nidx + nch.len_utf8();
                } else if nch == '\u{200d}' {
                    iter.next();
                    end = nidx + nch.len_utf8();
                    if let Some(&(zidx, zch)) = iter.peek() {
                        iter.next();
                        end = zidx + zch.len_utf8();
                    }
                } else {
                    break;
                }
            }
        }

        let raw = &input[idx..end];
        if let Some(cp) = emoji_to_twemoji_codepoint(raw) {
            if idx > text_start {
                segments.push(TextSegment::Text(&input[text_start..idx]));
            }
            segments.push(TextSegment::Emoji { raw, codepoint: cp });
            text_start = end;
        }
    }

    if text_start < input.len() {
        segments.push(TextSegment::Text(&input[text_start..]));
    }
    segments
}

/// Safe local cache path for a Twemoji codepoint PNG.
pub fn emoji_cache_path(data_dir: &Path, codepoint: &str) -> Option<PathBuf> {
    if codepoint.is_empty()
        || codepoint.len() > 64
        || !codepoint
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == '-')
    {
        return None;
    }
    Some(
        data_dir
            .join("emoji_cache")
            .join(format!("{}.png", codepoint.to_ascii_lowercase())),
    )
}

/// Load a Twemoji PNG from disk cache or download once from CDN, then decode to RGBA.
pub async fn fetch_twemoji_rgba(
    http: &reqwest::Client,
    data_dir: &Path,
    codepoint: &str,
) -> Result<(u32, u32, Vec<u8>)> {
    let Some(cache_path) = emoji_cache_path(data_dir, codepoint) else {
        bail!("Invalid emoji codepoint: {codepoint}");
    };

    let png_bytes = if let Ok(cached) = tokio::fs::read(&cache_path).await {
        if !cached.is_empty() {
            cached
        } else {
            download_and_store_png(http, &cache_path, codepoint).await?
        }
    } else {
        download_and_store_png(http, &cache_path, codepoint).await?
    };

    let decoded = tokio::task::spawn_blocking(move || decode_rgba(&png_bytes))
        .await
        .map_err(|e| anyhow::anyhow!("decode join error: {e}"))??;
    Ok(decoded)
}

async fn download_and_store_png(
    http: &reqwest::Client,
    cache_path: &Path,
    codepoint: &str,
) -> Result<Vec<u8>> {
    let cp = codepoint.to_ascii_lowercase();
    let urls = [
        format!("{TWEMOJI_CDN_PRIMARY}/{cp}.png"),
        format!("{TWEMOJI_CDN_FALLBACK}/{cp}.png"),
    ];

    let mut last_err = None;
    for url in urls {
        match http.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(bytes) = resp.bytes().await {
                    if !bytes.is_empty() && bytes.len() <= MAX_EMOJI_PNG_BYTES {
                        if let Some(parent) = cache_path.parent() {
                            let _ = tokio::fs::create_dir_all(parent).await;
                        }
                        let _ = tokio::fs::write(cache_path, &bytes).await;
                        return Ok(bytes.to_vec());
                    }
                }
            }
            Ok(resp) => {
                last_err = Some(anyhow::anyhow!("HTTP {} for {url}", resp.status()));
            }
            Err(e) => {
                last_err = Some(e.into());
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("Twemoji not found: {codepoint}")))
}

fn is_regional_indicator(ch: char) -> bool {
    matches!(ch as u32, 0x1F1E6..=0x1F1FF)
}

fn is_skin_tone(ch: char) -> bool {
    matches!(ch as u32, 0x1F3FB..=0x1F3FF)
}

/// Returns true for standard chat emojis (excluding geometric/arrow UI symbols like ✓, ✕, ↪, ⬆, ▶).
fn is_emoji_start(ch: char) -> bool {
    let u = ch as u32;
    matches!(
        u,
        0x1F1E6..=0x1F1FF
            | 0x1F300..=0x1F5FF
            | 0x1F600..=0x1F64F
            | 0x1F680..=0x1F6FF
            | 0x1F900..=0x1F9FF
            | 0x1FA70..=0x1FAFF
            | 0x2600..=0x2604
            | 0x2614..=0x2615
            | 0x261D
            | 0x263A
            | 0x26A1
            | 0x270A..=0x270D
            | 0x2728
            | 0x2764
            | 0x2705
            | 0x274C
            | 0x2B50
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_common_emojis_to_twemoji_codepoints() {
        assert_eq!(emoji_to_twemoji_codepoint("❤️").as_deref(), Some("2764"));
        assert_eq!(emoji_to_twemoji_codepoint("👍").as_deref(), Some("1f44d"));
        assert_eq!(emoji_to_twemoji_codepoint("😂").as_deref(), Some("1f602"));
        assert_eq!(emoji_to_twemoji_codepoint("✌️").as_deref(), Some("270c"));
        assert_eq!(
            emoji_to_twemoji_codepoint("🇻🇳").as_deref(),
            Some("1f1fb-1f1f3")
        );
    }

    #[test]
    fn splits_vietnamese_text_and_emojis_cleanly() {
        let segs = split_text_and_emojis("Chào bạn 😊❤️ hôm nay vui nhé 👍");
        assert_eq!(segs.len(), 5);
        assert_eq!(segs[0], TextSegment::Text("Chào bạn "));
        assert_eq!(
            segs[1],
            TextSegment::Emoji {
                raw: "😊",
                codepoint: "1f60a".into()
            }
        );
        assert_eq!(
            segs[2],
            TextSegment::Emoji {
                raw: "❤️",
                codepoint: "2764".into()
            }
        );
        assert_eq!(segs[3], TextSegment::Text(" hôm nay vui nhé "));
        assert_eq!(
            segs[4],
            TextSegment::Emoji {
                raw: "👍",
                codepoint: "1f44d".into()
            }
        );
    }

    #[test]
    fn rejects_path_traversal_in_codepoint() {
        let base = PathBuf::from("data");
        assert!(emoji_cache_path(&base, "../secret").is_none());
        assert!(emoji_cache_path(&base, "1f44d").is_some());
    }
}
