//! Authenticated Zalo HTTP session, cookie jar, domain table, and OS-agnostic serialization.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use reqwest::cookie::Jar;
use reqwest::header::{HeaderMap, HeaderValue, ORIGIN, REFERER};
use reqwest::{multipart, Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto;
use crate::endpoints;
use crate::pacer::TrafficPacer;

pub const ZPW_VER: &str = "697";
pub const ZPW_TYPE: &str = "30";
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
    (KHTML, like Gecko) ZaloPC/26.10.11 Chrome/122.0.0.0 Electron/29.0.0 Safari/537.36";

pub const AUTH_ERROR_CODES: &[i64] = &[600, -102];

#[derive(Debug, thiserror::Error)]
#[error("Zalo API error {code}: {message}")]
pub struct SessionError {
    pub code: i64,
    pub message: String,
}

impl SessionError {
    pub fn is_auth(&self) -> bool {
        AUTH_ERROR_CODES.contains(&self.code)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    Valid,
    Expired,
    Unreachable,
}

impl SessionStatus {
    pub fn from_error_code(code: i64) -> Self {
        if code == 0 {
            Self::Valid
        } else if AUTH_ERROR_CODES.contains(&code) {
            Self::Expired
        } else {
            Self::Unreachable
        }
    }

    pub fn from_error(err: &anyhow::Error) -> Self {
        if let Some(se) = err.downcast_ref::<SessionError>() {
            Self::from_error_code(se.code)
        } else {
            Self::Unreachable
        }
    }
}

/// Extract Zalo auth rejection error code (`600` / `-102`) from an `anyhow::Error`, if present.
pub fn auth_error_code(err: &anyhow::Error) -> Option<i64> {
    err.downcast_ref::<SessionError>()
        .filter(|se| se.is_auth())
        .map(|se| se.code)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LoginInfo {
    pub uin: String,
    pub zpw_enk: String,
    pub zpw_sek: String,
    pub display_name: String,
    pub send2me_id: String,
    #[serde(default)]
    pub avatar: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Domains {
    pub auth: String,
    pub wpa_chat: String,
    pub chat: String,
    pub conversation: String,
    pub friend: String,
    pub profile: String,
    pub group: String,
    pub file: String,
    #[serde(default = "default_reaction_host")]
    pub reaction: String,
    #[serde(default = "default_sticker_host")]
    pub sticker: String,
    #[serde(default = "default_cloud_msg_host")]
    pub cloud_msg: String,
    #[serde(default = "default_ws")]
    pub ws: Vec<String>,
}

fn default_reaction_host() -> String {
    endpoints::service("reaction")
        .unwrap_or("https://reaction-wpa.chat.zalo.me")
        .into()
}

fn default_sticker_host() -> String {
    endpoints::service("sticker")
        .unwrap_or("https://tt-sticker-wpa.chat.zalo.me")
        .into()
}

fn default_cloud_msg_host() -> String {
    "https://tt-group-cm.api.zaloapp.com".into()
}

fn default_ws() -> Vec<String> {
    (1..=8)
        .map(|n| format!("wss://ws{n}-msg.chat.zalo.me"))
        .collect()
}

impl Default for Domains {
    fn default() -> Self {
        Self {
            auth: endpoints::AUTH.into(),
            wpa_chat: endpoints::WPA_CHAT.into(),
            chat: endpoints::service("chat").unwrap().into(),
            conversation: endpoints::service("conversation").unwrap().into(),
            friend: endpoints::service("friend").unwrap().into(),
            profile: endpoints::service("profile").unwrap().into(),
            group: endpoints::service("group").unwrap().into(),
            file: endpoints::service("file").unwrap().into(),
            reaction: default_reaction_host(),
            sticker: default_sticker_host(),
            cloud_msg: default_cloud_msg_host(),
            ws: default_ws(),
        }
    }
}

impl Domains {
    /// Apply trusted `*.chat.zalo.me` hosts from `zpw_service_map_v3` if present,
    /// falling back to verified defaults for any missing or untrusted host.
    pub fn apply_service_map(&mut self, map: &Value) {
        let pick = |key: &str| -> Option<String> {
            let entry = map.get(key)?;
            let url = match entry {
                Value::Array(arr) => arr.iter().filter_map(Value::as_str).next(),
                Value::String(s) => Some(s.as_str()),
                _ => None,
            }?;
            let clean = url.trim().trim_end_matches('/');
            if endpoints::is_trusted_zalo_url(clean) && clean.contains("chat.zalo.me") {
                Some(clean.to_string())
            } else {
                None
            }
        };
        if let Some(h) = pick("chat") {
            self.chat = h;
        }
        if let Some(h) = pick("conversation") {
            self.conversation = h;
        }
        if let Some(h) = pick("friend") {
            self.friend = h;
        }
        if let Some(h) = pick("profile") {
            self.profile = h;
        }
        if let Some(h) = pick("group") {
            self.group = h;
        }
        if let Some(h) = pick("file") {
            self.file = h;
        }
        if let Some(h) = pick("reaction") {
            self.reaction = h;
        }
        if let Some(h) = pick("sticker") {
            self.sticker = h;
        }
        if let Some(entry) = map.get("group_cloud_message") {
            let url = match entry {
                Value::Array(arr) => arr.iter().filter_map(Value::as_str).next(),
                Value::String(s) => Some(s.as_str()),
                _ => None,
            };
            if let Some(u) = url {
                let clean = u.trim().trim_end_matches('/');
                if endpoints::is_trusted_zalo_url(clean) {
                    self.cloud_msg = clean.to_string();
                }
            }
        }
    }

    /// Restore verified `*.chat.zalo.me` REST hosts so stale `*.zaloapp.com` replies never break calls.
    pub fn heal_verified(&mut self) {
        let valid = |u: &str| endpoints::is_trusted_zalo_url(u) && u.contains("chat.zalo.me");
        if !valid(&self.chat) {
            if let Some(h) = endpoints::service("chat") {
                self.chat = h.into();
            }
        }
        if !valid(&self.conversation) {
            if let Some(h) = endpoints::service("conversation") {
                self.conversation = h.into();
            }
        }
        if !valid(&self.friend) {
            if let Some(h) = endpoints::service("friend") {
                self.friend = h.into();
            }
        }
        if !valid(&self.profile) {
            if let Some(h) = endpoints::service("profile") {
                self.profile = h.into();
            }
        }
        if !valid(&self.group) {
            if let Some(h) = endpoints::service("group") {
                self.group = h.into();
            }
        }
        if !valid(&self.file) {
            if let Some(h) = endpoints::service("file") {
                self.file = h.into();
            }
        }
        if !valid(&self.reaction) {
            if let Some(h) = endpoints::service("reaction") {
                self.reaction = h.into();
            }
        }
        if !valid(&self.sticker) {
            if let Some(h) = endpoints::service("sticker") {
                self.sticker = h.into();
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSession {
    pub imei: String,
    pub computer_name: String,
    pub secret_key_b64: Option<String>,
    pub zpw_sek: Option<String>,
    #[serde(default)]
    pub cookies: HashMap<String, String>,
    pub login: Option<LoginInfo>,
    pub domains: Domains,
}

#[derive(Clone)]
pub struct Session {
    pub http: Client,
    pub jar: Arc<Jar>,
    pub domains: Domains,
    pub imei: String,
    pub computer_name: String,
    pub secret_key: Option<Vec<u8>>,
    pub zpw_sek: Option<String>,
    pub cookies: HashMap<String, String>,
    pub login: Option<LoginInfo>,
    pub pacer: TrafficPacer,
}

impl Session {
    pub fn new() -> Result<Self> {
        let jar = Arc::new(Jar::default());
        let http = build_client(&jar)?;
        Ok(Self {
            http,
            jar,
            domains: Domains::default(),
            imei: generate_imei(),
            computer_name: detect_computer_name(),
            secret_key: None,
            zpw_sek: None,
            cookies: HashMap::new(),
            login: None,
            pacer: TrafficPacer::default(),
        })
    }

    pub fn is_logged_in(&self) -> bool {
        self.login.is_some() && self.effective_zpw_sek().is_some() && self.secret_key.is_some()
    }

    pub fn common_params(&self) -> String {
        format!("zpw_ver={ZPW_VER}&zpw_type={ZPW_TYPE}")
    }

    pub fn session_key_bytes(&self) -> &[u8] {
        self.secret_key.as_deref().unwrap_or(&[])
    }

    pub fn own_uid(&self) -> String {
        self.login
            .as_ref()
            .map(|l| l.uin.clone())
            .unwrap_or_default()
    }

    pub fn effective_zpw_sek(&self) -> Option<String> {
        self.cookies
            .get("zpw_sek")
            .map(String::as_str)
            .filter(|s| !s.is_empty() && *s != "EXPIRED")
            .or_else(|| {
                self.zpw_sek
                    .as_deref()
                    .filter(|s| !s.is_empty() && *s != "EXPIRED")
            })
            .or_else(|| {
                self.login
                    .as_ref()
                    .map(|l| l.zpw_sek.as_str())
                    .filter(|s| !s.is_empty() && *s != "EXPIRED")
            })
            .map(str::to_string)
    }

    pub fn set_zpw_sek(&mut self, sek: String) {
        if sek.is_empty() || sek == "EXPIRED" {
            return;
        }
        self.cookies.insert("zpw_sek".into(), sek.clone());
        self.seed_cookie("zpw_sek", &sek);
        self.zpw_sek = Some(sek.clone());
        if let Some(ref mut li) = self.login {
            li.zpw_sek = sek;
        }
    }

    /// Capture all `Set-Cookie` headers from a Zalo auth response into `self.cookies` & `self.jar`.
    pub fn ingest_set_cookies(&mut self, headers: &HeaderMap) -> Vec<String> {
        let mut names = Vec::new();
        for val in headers.get_all("set-cookie") {
            let Ok(sc) = val.to_str() else { continue };
            let Some(pair) = sc.split(';').next() else {
                continue;
            };
            let Some((raw_name, raw_val)) = pair.split_once('=') else {
                continue;
            };
            let name = raw_name.trim();
            let value = raw_val.trim();
            if name.is_empty() || value.is_empty() || value.eq_ignore_ascii_case("EXPIRED") || value == "deleted" {
                continue;
            }
            names.push(name.to_string());
            self.cookies.insert(name.to_string(), value.to_string());
            self.seed_cookie(name, value);
            if name == "zpw_sek" {
                self.zpw_sek = Some(value.to_string());
                if let Some(ref mut li) = self.login {
                    li.zpw_sek = value.to_string();
                }
            }
        }
        names
    }

    /// Build the combined `Cookie` header (`zpw_sek`, `zpsid`, `_zlang=vi`, etc.) for trusted Zalo hosts.
    pub fn cookie_header_value(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(sek) = self.effective_zpw_sek() {
            parts.push(format!("zpw_sek={sek}"));
        }
        let mut keys: Vec<&String> = self.cookies.keys().collect();
        keys.sort();
        for k in keys {
            if k == "zpw_sek" || k == "_zlang" {
                continue;
            }
            if let Some(v) = self.cookies.get(k) {
                if !v.is_empty() {
                    parts.push(format!("{k}={v}"));
                }
            }
        }
        if parts.is_empty() {
            return None;
        }
        parts.push("_zlang=vi".into());
        Some(parts.join("; "))
    }

    fn seed_cookie(&self, name: &str, value: &str) {
        let hosts = [
            "https://chat.zalo.me",
            "https://wpa.zaloapp.com",
            "https://wpa.chat.zalo.me",
            "https://qr-id.zaloapp.com",
            &self.domains.chat,
            &self.domains.conversation,
            &self.domains.friend,
            &self.domains.profile,
            &self.domains.group,
            &self.domains.file,
            &self.domains.sticker,
        ];
        for host in hosts {
            if let Ok(url) = reqwest::Url::parse(host) {
                self.jar
                    .add_cookie_str(&format!("{name}={value}; Path=/; Secure"), &url);
            }
        }
    }

    fn reseed_all_cookies(&self) {
        let snapshot: Vec<(String, String)> = self
            .cookies
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (k, v) in snapshot {
            self.seed_cookie(&k, &v);
        }
    }

    pub fn encoded_params(&self, payload: &Value) -> Result<String> {
        let key = self
            .secret_key
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Session chưa có secret_key (chưa đăng nhập)"))?;
        let b64 = crypto::encode_aes(key, &payload.to_string())?;
        Ok(urlencode(&b64))
    }

    pub fn apply_login_config(&mut self, cfg: &Value) {
        let uin = cfg
            .get("uid")
            .or_else(|| cfg.get("userId"))
            .or_else(|| cfg.pointer("/account/userId"))
            .or_else(|| cfg.pointer("/account/uid"))
            .and_then(value_as_string)
            .unwrap_or_default();
        let enk = cfg
            .get("zpw_enk")
            .and_then(value_as_string)
            .unwrap_or_default();
        let sek = cfg
            .get("zpw_sek")
            .or_else(|| cfg.pointer("/account/zpw_sek"))
            .and_then(value_as_string)
            .unwrap_or_default();
        let name = cfg
            .pointer("/account/display_name")
            .or_else(|| cfg.get("display_name"))
            .and_then(value_as_string)
            .unwrap_or_default();
        let avatar = cfg
            .pointer("/account/avatar")
            .or_else(|| cfg.get("avatar"))
            .and_then(value_as_string)
            .unwrap_or_default();
        let send2me = cfg
            .get("send2me_id")
            .or_else(|| cfg.pointer("/data/send2me_id"))
            .or_else(|| cfg.pointer("/account/send2me_id"))
            .or_else(|| cfg.pointer("/zalo_config/send2me_id"))
            .and_then(value_as_string)
            .unwrap_or_default();

        if !enk.is_empty() {
            self.secret_key = Some(crypto::parse_secret_key(&enk));
        }
        if !sek.is_empty() {
            self.set_zpw_sek(sek.clone());
        }

        let mut info = self.login.take().unwrap_or_default();
        if !uin.is_empty() {
            info.uin = uin;
        }
        if !enk.is_empty() {
            info.zpw_enk = enk;
        }
        if !sek.is_empty() {
            info.zpw_sek = sek;
        } else if info.zpw_sek.is_empty() {
            if let Some(ref existing) = self.zpw_sek {
                info.zpw_sek = existing.clone();
            }
        }
        if !name.is_empty() {
            info.display_name = name;
        }
        if !avatar.is_empty() {
            info.avatar = avatar;
        }
        if !send2me.is_empty() {
            info.send2me_id = send2me;
        }
        self.login = Some(info);

        if let Some(svc_map) = cfg.get("zpw_service_map_v3") {
            self.domains.apply_service_map(svc_map);
        }

        if let Some(arr) = cfg.get("zpw_ws").and_then(Value::as_array) {
            let ws_hosts: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim_end_matches('/').to_string())
                .filter(|s| s.starts_with("wss://") && endpoints::is_trusted_zalo_url(s))
                .collect();
            if !ws_hosts.is_empty() {
                self.domains.ws = ws_hosts;
            }
        }
        self.domains.heal_verified();
    }

    pub async fn get(&self, url: &str) -> Result<Value> {
        self.send(Method::GET, url, None).await
    }

    /// Lightweight live session check against `/api/social/profile/me-v2`.
    ///
    /// Returns [`SessionStatus::Expired`] ONLY when Zalo explicitly answers with an auth
    /// error code (`600` / `-102`) or local credentials are missing; transient network/HTTP
    /// issues return [`SessionStatus::Unreachable`] so offline startups never wipe sessions.
    pub async fn check_session_status(&self) -> SessionStatus {
        if !self.is_logged_in() {
            return SessionStatus::Expired;
        }
        let body = serde_json::json!({
            "avatar_size": 160,
            "imei": self.imei,
        });
        let url = match self.encoded_params(&body) {
            Ok(enc) => format!(
                "{}/api/social/profile/me-v2?{}&params={enc}&os=8",
                self.domains.profile,
                self.common_params()
            ),
            Err(_) => format!(
                "{}/api/social/profile/me-v2?{}",
                self.domains.profile,
                self.common_params()
            ),
        };
        let resp = match self.get(&url).await {
            Ok(r) => r,
            Err(e) => return SessionStatus::from_error(&e),
        };
        let dec = self.maybe_decrypt(resp, self.session_key_bytes());
        match dec.get("error_code").and_then(Value::as_i64) {
            Some(code) => SessionStatus::from_error_code(code),
            None => SessionStatus::Unreachable,
        }
    }

    /// Perform an authenticated GET and also capture any `Set-Cookie` headers into `self.cookies`.
    pub async fn get_capturing_cookies(&mut self, url: &str) -> Result<Value> {
        self.pacer.wait().await;
        let mut rb = self.http.get(url);
        if endpoints::is_trusted_zalo_url(url) {
            if let Some(cookie_hdr) = self.cookie_header_value() {
                rb = rb.header("Cookie", cookie_hdr);
            }
            if let Some(sek) = self.effective_zpw_sek() {
                rb = rb.header("zpw_sek", &sek);
            }
            rb = rb
                .header("Origin", endpoints::CHAT_ORIGIN)
                .header("Referer", endpoints::CHAT_REFERER);
        }
        let resp = rb.send().await?;
        let captured = self.ingest_set_cookies(resp.headers());
        if !captured.is_empty() {
            tracing::info!("Captured Set-Cookie headers: {:?}", captured);
        }
        parse_zalo_response(resp).await
    }

    pub async fn post_form(&self, url: &str, body: String) -> Result<Value> {
        self.send(Method::POST, url, Some(body)).await
    }

    /// Send an RFC 7578 `multipart/form-data` binary upload (`chunkContent` / `fileContent`)
    /// to Zalo's file/photo servers with clean `zpw_sek` session auth headers.
    pub async fn post_multipart_chunk(
        &self,
        url: &str,
        field_name: &str,
        file_name: &str,
        mime_type: &str,
        file_bytes: &[u8],
    ) -> Result<Value> {
        if !endpoints::is_trusted_zalo_url(url) {
            bail!("Refused multipart upload to untrusted host");
        }
        self.pacer.wait().await;
        let boundary = format!("----WebKitFormBoundary{}", Uuid::new_v4().simple());
        let safe_name = file_name.replace(['"', '\r', '\n'], "_");
        let head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{field_name}\"; filename=\"{safe_name}\"\r\nContent-Type: {mime_type}\r\n\r\n"
        );
        let tail = format!("\r\n--{boundary}--\r\n");
        let mut body = Vec::with_capacity(head.len() + file_bytes.len() + tail.len());
        body.extend_from_slice(head.as_bytes());
        body.extend_from_slice(file_bytes);
        body.extend_from_slice(tail.as_bytes());

        let mut rb = self
            .http
            .post(url)
            .timeout(Duration::from_secs(90))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header("Origin", endpoints::CHAT_ORIGIN)
            .header("Referer", endpoints::CHAT_REFERER);

        if let Some(sek) = self.effective_zpw_sek() {
            // Match Zalo Web/PC & ctdozlite: clean `zpw_sek` + `_zlang=vi` avoids error 600
            // caused by stale/extra login cookies on `tt-files-wpa.chat.zalo.me`.
            rb = rb
                .header("Cookie", format!("zpw_sek={sek}; _zlang=vi"))
                .header("zpw_sek", &sek);
        } else if let Some(cookie_hdr) = self.cookie_header_value() {
            rb = rb.header("Cookie", cookie_hdr);
        }

        let resp = rb.body(body).send().await?;
        parse_zalo_response(resp).await
    }

    /// Legacy reqwest multipart helper (kept for compatibility; sends clean `zpw_sek` cookies).
    pub async fn post_multipart(&self, url: &str, form: multipart::Form) -> Result<Value> {
        if !endpoints::is_trusted_zalo_url(url) {
            bail!("Refused multipart upload to untrusted host");
        }
        self.pacer.wait().await;
        let mut rb = self
            .http
            .post(url)
            .timeout(Duration::from_secs(90))
            .multipart(form)
            .header("Origin", endpoints::CHAT_ORIGIN)
            .header("Referer", endpoints::CHAT_REFERER);
        if let Some(sek) = self.effective_zpw_sek() {
            rb = rb
                .header("Cookie", format!("zpw_sek={sek}; _zlang=vi"))
                .header("zpw_sek", &sek);
        } else if let Some(cookie_hdr) = self.cookie_header_value() {
            rb = rb.header("Cookie", cookie_hdr);
        }
        let resp = rb.send().await?;
        parse_zalo_response(resp).await
    }

    /// Download raw bytes from a trusted Zalo CDN URL (`zdn.vn`, `zadn.vn`, `zalo.me`, `zaloapp.com`)
    /// with a hard streaming size cap to protect RAM.
    pub async fn download_trusted_bytes(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>> {
        if !endpoints::is_trusted_zalo_url(url) {
            bail!("Blocked media download from untrusted host: {url}");
        }
        let mut rb = self.http.get(url);
        if let Some(cookie_hdr) = self.cookie_header_value() {
            rb = rb
                .header("Cookie", cookie_hdr)
                .header("Referer", endpoints::CHAT_REFERER);
        }
        let mut resp = rb.send().await?;
        let status = resp.status();
        if !status.is_success() {
            bail!("HTTP {status} downloading media from Zalo CDN");
        }
        if let Some(len) = resp.content_length() {
            if len as usize > max_bytes {
                bail!("Media exceeds max download limit ({len} > {max_bytes} bytes)");
            }
        }
        let mut out = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            if out.len() + chunk.len() > max_bytes {
                bail!("Media stream exceeded max download limit ({max_bytes} bytes)");
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    async fn send(&self, method: Method, url: &str, body: Option<String>) -> Result<Value> {
        self.pacer.wait().await;
        let mut rb = self.http.request(method, url);
        if endpoints::is_trusted_zalo_url(url) {
            if let Some(sek) = self.effective_zpw_sek() {
                // Match Zalo Web/PC & ctdozlite: send clean `zpw_sek` + `_zlang=vi` cookie
                // on authenticated `*.zalo.me` / `*.zaloapp.com` endpoints so sticker & board
                // services never reject stale/extra login cookies.
                rb = rb
                    .header("Cookie", format!("zpw_sek={sek}; _zlang=vi"))
                    .header("zpw_sek", &sek);
            } else if let Some(cookie_hdr) = self.cookie_header_value() {
                rb = rb.header("Cookie", cookie_hdr);
            }
            rb = rb
                .header("Origin", endpoints::CHAT_ORIGIN)
                .header("Referer", endpoints::CHAT_REFERER);
        }
        if let Some(b) = body {
            rb = rb
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(b);
        }

        let resp = rb.send().await?;
        parse_zalo_response(resp).await
    }

    /// Decrypt an AES-CBC base64 `data` field when present.
    pub fn maybe_decrypt(&self, v: Value, key: &[u8]) -> Value {
        let Some(b64) = v.get("data").and_then(Value::as_str) else {
            return v;
        };
        if b64.is_empty() || b64.starts_with('{') || b64.starts_with('[') || key.is_empty() {
            return v;
        }
        match crypto::decode_aes(key, b64) {
            Ok(pt) => serde_json::from_str::<Value>(&pt).unwrap_or_else(|e| {
                tracing::warn!("maybe_decrypt: decrypted text is not JSON: {e}");
                v
            }),
            Err(e) => {
                tracing::warn!(
                    "maybe_decrypt: AES-CBC decode failed (key_len={}, b64_len={}): {e}",
                    key.len(),
                    b64.len()
                );
                v
            }
        }
    }

    /// Serialize session state into a zeroizing JSON byte buffer for OS-specific secure storage
    /// (Windows DPAPI, iOS Keychain, Linux encrypted vault).
    pub fn to_saved_bytes(&self) -> Result<Zeroizing<Vec<u8>>> {
        let saved = SavedSession {
            imei: self.imei.clone(),
            computer_name: self.computer_name.clone(),
            secret_key_b64: self.secret_key.as_ref().map(|k| B64.encode(k)),
            zpw_sek: self.effective_zpw_sek(),
            cookies: self.cookies.clone(),
            login: self.login.clone(),
            domains: self.domains.clone(),
        };
        let bytes = serde_json::to_vec(&saved)?;
        Ok(Zeroizing::new(bytes))
    }

    /// Hydrate session state from serialized bytes produced by `to_saved_bytes()`.
    pub fn from_saved_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        let saved: SavedSession = serde_json::from_slice(bytes)?;
        self.imei = if saved.imei.len() == 69 {
            saved.imei
        } else {
            generate_imei()
        };
        self.computer_name = saved.computer_name;
        self.domains = saved.domains;
        self.domains.heal_verified();
        self.cookies = saved.cookies;
        self.reseed_all_cookies();
        self.login = saved.login;
        // Prefer re-parsing zpw_enk (handles sessions saved before Base64-first fix)
        if let Some(enk) = self
            .login
            .as_ref()
            .map(|l| l.zpw_enk.as_str())
            .filter(|s| !s.is_empty())
        {
            self.secret_key = Some(crypto::parse_secret_key(enk));
        } else if let Some(b64) = saved.secret_key_b64 {
            if let Ok(raw_key) = B64.decode(b64) {
                self.secret_key = Some(raw_key);
            }
        }
        if let Some(sek) = saved.zpw_sek {
            self.set_zpw_sek(sek);
        } else if self.effective_zpw_sek().is_none() {
            bail!("session payload missing zpw_sek");
        }
        let mut cookie_names: Vec<&str> = self.cookies.keys().map(String::as_str).collect();
        cookie_names.sort();
        tracing::info!(
            "Session loaded: uid={} secret_key_len={} has_sek={} cookies={:?}",
            self.own_uid(),
            self.session_key_bytes().len(),
            self.effective_zpw_sek().is_some(),
            cookie_names
        );
        Ok(())
    }

    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = self.to_saved_bytes()?;
        std::fs::write(path, bytes.as_slice())?;
        Ok(())
    }

    pub fn load_from_path(&mut self, path: &Path) -> Result<()> {
        let raw = Zeroizing::new(std::fs::read(path)?);
        self.from_saved_bytes(&raw)
    }
}

async fn parse_zalo_response(resp: reqwest::Response) -> Result<Value> {
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("HTTP {status} from Zalo ({} bytes)", text.len());
    }
    if text.trim().is_empty() {
        return Ok(serde_json::json!({ "error_code": 0, "data": null }));
    }
    let val: Value =
        serde_json::from_str(&text).unwrap_or_else(|_| Value::String(text.clone()));
    if let Some(code) = val.get("error_code").and_then(Value::as_i64) {
        if code != 0 {
            let msg = val
                .get("error_message")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            return Err(SessionError { code, message: msg }.into());
        }
    }
    Ok(val)
}

fn build_client(jar: &Arc<Jar>) -> Result<Client> {
    let mut headers = HeaderMap::new();
    headers.insert(REFERER, HeaderValue::from_static(endpoints::CHAT_REFERER));
    headers.insert(ORIGIN, HeaderValue::from_static(endpoints::CHAT_ORIGIN));
    Ok(Client::builder()
        .cookie_provider(Arc::clone(jar))
        .default_headers(headers)
        .redirect(endpoints::trusted_redirect_policy())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(45))
        .user_agent(USER_AGENT)
        .build()?)
}

/// Official 69-char Zalo Web/PC IMEI format: `{uuid_v4}-{md5(user_agent)}`.
pub fn generate_imei() -> String {
    format!("{}-{}", Uuid::new_v4(), crypto::md5_hex(USER_AGENT))
}

fn detect_computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "ZaloRust-PC".into())
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn obj(pairs: &[(&str, Value)]) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert((*k).to_string(), v.clone());
    }
    Value::Object(m)
}

pub fn value_as_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn imei_has_exact_69_chars() {
        let imei = generate_imei();
        assert_eq!(imei.len(), 69);
    }

    #[test]
    fn session_bytes_roundtrip_preserves_tokens() {
        let mut s1 = Session::new().expect("new session");
        s1.apply_login_config(&json!({
            "uid": "123456",
            "zpw_enk": "0123456789abcdef0123456789abcdef",
            "zpw_sek": "sek_token_abc",
            "display_name": "Nguyen Test",
            "avatar": "https://s120-ava-talk.zadn.vn/a.jpg",
            "send2me_id": "999999"
        }));
        assert!(s1.is_logged_in());

        let bytes = s1.to_saved_bytes().expect("serialize");
        let mut s2 = Session::new().expect("new session 2");
        s2.from_saved_bytes(&bytes).expect("deserialize");
        assert!(s2.is_logged_in());
        assert_eq!(s2.own_uid(), "123456");
        assert_eq!(s2.effective_zpw_sek().as_deref(), Some("sek_token_abc"));
        assert_eq!(
            s2.login.as_ref().map(|l| l.avatar.as_str()),
            Some("https://s120-ava-talk.zadn.vn/a.jpg")
        );
    }

    #[test]
    fn ingests_and_persists_set_cookie_headers() {
        let mut s = Session::new().expect("session");
        let mut hdrs = HeaderMap::new();
        hdrs.append(
            "set-cookie",
            HeaderValue::from_static("zpsid=sid_xyz; Path=/; HttpOnly; Secure"),
        );
        hdrs.append(
            "set-cookie",
            HeaderValue::from_static("zpw_sek=sek_real_123; Path=/; Secure"),
        );
        let captured = s.ingest_set_cookies(&hdrs);
        assert_eq!(captured, vec!["zpsid", "zpw_sek"]);
        assert_eq!(s.effective_zpw_sek().as_deref(), Some("sek_real_123"));
        let cookie_hdr = s.cookie_header_value().expect("cookie header");
        assert!(cookie_hdr.contains("zpw_sek=sek_real_123"));
        assert!(cookie_hdr.contains("zpsid=sid_xyz"));

        let saved = s.to_saved_bytes().expect("save");
        let mut restored = Session::new().expect("restored");
        restored.from_saved_bytes(&saved).expect("load");
        let restored_hdr = restored.cookie_header_value().expect("restored cookie");
        assert!(restored_hdr.contains("zpw_sek=sek_real_123"));
        assert!(restored_hdr.contains("zpsid=sid_xyz"));
    }

    #[test]
    fn classifies_auth_errors_and_network_errors_separately() {
        let auth_err: anyhow::Error = SessionError {
            code: 600,
            message: "zpw_sek invalid".into(),
        }
        .into();
        assert_eq!(SessionStatus::from_error(&auth_err), SessionStatus::Expired);
        assert_eq!(auth_error_code(&auth_err), Some(600));

        let kicked_err: anyhow::Error = SessionError {
            code: -102,
            message: "session expired".into(),
        }
        .into();
        assert_eq!(
            SessionStatus::from_error(&kicked_err),
            SessionStatus::Expired
        );
        assert_eq!(auth_error_code(&kicked_err), Some(-102));

        let net_err = anyhow::anyhow!("connection reset by peer");
        assert_eq!(
            SessionStatus::from_error(&net_err),
            SessionStatus::Unreachable
        );
        assert_eq!(auth_error_code(&net_err), None);
    }
}
