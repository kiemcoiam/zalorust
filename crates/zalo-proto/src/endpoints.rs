//! Live-verified Zalo Web/PC endpoints and trusted host allowlist.

/// Verified `chat.zalo.me` service endpoints (`zpw_service_map_v3`).
pub const SERVICE_MAP_V3: &[(&str, &str)] = &[
    ("profile", "https://tt-profile-wpa.chat.zalo.me"),
    ("friend", "https://tt-friend-wpa.chat.zalo.me"),
    ("conversation", "https://tt-convers-wpa.chat.zalo.me"),
    ("chat", "https://tt-chat3-wpa.chat.zalo.me"),
    ("group", "https://tt-group-wpa.chat.zalo.me"),
    ("reaction", "https://reaction-wpa.chat.zalo.me"),
    ("sticker", "https://tt-sticker-wpa.chat.zalo.me"),
    ("file", "https://tt-files-wpa.chat.zalo.me"),
    ("zcloud", "https://zcld.chat.zalo.me"),
];

pub const AUTH: &str = "https://wpa.zaloapp.com";
pub const WPA_CHAT: &str = "https://wpa.chat.zalo.me";
pub const GROUP_BOARD: &str = "https://groupboard-wpa.chat.zalo.me";
pub const FRIEND_BOARD: &str = "https://friendboard-wpa.chat.zalo.me";
pub const CHAT_REFERER: &str = "https://chat.zalo.me/";
pub const CHAT_ORIGIN: &str = "https://chat.zalo.me";

const TRUSTED_ZALO_SUFFIXES: &[&str] = &[
    "zalo.me",
    "zdn.vn",
    "zadn.vn",
    "zaloapp.com",
    "dlmd.me",
    "zalo-api.com",
];

pub fn service(key: &str) -> Option<&'static str> {
    SERVICE_MAP_V3
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
}

/// Ensure a URL is an HTTPS endpoint on a trusted Zalo domain before attaching cookies.
pub fn is_trusted_zalo_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    if parsed.scheme() != "https" && parsed.scheme() != "wss" {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(domain) = parsed.domain() else {
        return false;
    };
    let host = domain.to_ascii_lowercase();
    TRUSTED_ZALO_SUFFIXES.iter().any(|suffix| {
        host == *suffix
            || (host.len() > suffix.len() + 1
                && host.ends_with(suffix)
                && host.as_bytes()[host.len() - suffix.len() - 1] == b'.')
    })
}

/// Redirect policy that refuses downgrades to HTTP or redirects to non-Zalo hosts.
pub fn trusted_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            attempt.error("too many redirects")
        } else if is_trusted_zalo_url(attempt.url().as_str()) {
            attempt.follow()
        } else {
            attempt.error("blocked redirect to untrusted host")
        }
    })
}
