//! Platform-agnostic OAuth2 Authorization Code + PKCE (RFC 7636 / RFC 8252) loopback helper
//! for OneDrive (Microsoft Graph) and Google Drive (API v3).
//!
//! Zero GUI/Win32 dependencies — works across Windows, macOS, Linux, and headless CLI.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use rand::RngCore;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub const ONEDRIVE_AUTH_URL: &str =
    "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
pub const ONEDRIVE_TOKEN_URL: &str =
    "https://login.microsoftonline.com/common/oauth2/v2.0/token";
pub const ONEDRIVE_SCOPES: &str = "Files.ReadWrite offline_access User.Read";

pub const GDRIVE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GDRIVE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const GDRIVE_SCOPES: &str = "https://www.googleapis.com/auth/drive.file";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OAuthProvider {
    OneDrive,
    GoogleDrive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokenSet {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_ms: i64,
}

#[derive(Debug, Deserialize)]
struct TokenEndpointResp {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    error: Option<String>,
    error_description: Option<String>,
}

/// Generate a cryptographically random PKCE `(verifier, challenge_s256)` pair.
pub fn generate_pkce_pair() -> (String, String) {
    let mut raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw);
    let verifier = URL_SAFE_NO_PAD.encode(raw);
    let challenge = pkce_s256_challenge(&verifier);
    (verifier, challenge)
}

pub fn pkce_s256_challenge(verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

pub fn generate_random_state() -> String {
    let mut raw = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

pub fn build_authorize_url(
    provider: OAuthProvider,
    client_id: &str,
    redirect_uri: &str,
    code_challenge: &str,
    state: &str,
) -> String {
    let (base, scope, extra) = match provider {
        OAuthProvider::OneDrive => (ONEDRIVE_AUTH_URL, ONEDRIVE_SCOPES, "&prompt=select_account"),
        OAuthProvider::GoogleDrive => (
            GDRIVE_AUTH_URL,
            GDRIVE_SCOPES,
            "&access_type=offline&prompt=consent",
        ),
    };
    format!(
        "{base}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256{extra}",
        url_encode(client_id.trim()),
        url_encode(redirect_uri),
        url_encode(scope),
        url_encode(state),
        url_encode(code_challenge),
    )
}

/// Start an ephemeral `http://127.0.0.1:<port>/callback` listener, invoke `open_url` with the
/// browser login URL, wait for the OAuth2 callback, verify `state`, and exchange the authorization
/// code for an `OAuthTokenSet` (access + refresh token).
pub async fn run_loopback_pkce_flow<F>(
    provider: OAuthProvider,
    client_id: &str,
    client_secret: Option<&str>,
    open_url: F,
) -> Result<OAuthTokenSet>
where
    F: FnOnce(&str) -> Result<()>,
{
    let cid = client_id.trim();
    if cid.is_empty() {
        bail!("Thiếu OAuth Client ID cho {:?}.", provider);
    }

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let (verifier, challenge) = generate_pkce_pair();
    let expected_state = generate_random_state();
    let auth_url = build_authorize_url(provider, cid, &redirect_uri, &challenge, &expected_state);

    open_url(&auth_url)?;

    let code = tokio::time::timeout(
        Duration::from_secs(180),
        wait_for_callback_code(&listener, &expected_state),
    )
    .await
    .map_err(|_| anyhow!("Hết thời gian chờ đăng nhập trình duyệt (180 giây)."))??;

    exchange_code_for_tokens(provider, cid, client_secret, &redirect_uri, &code, &verifier).await
}

async fn wait_for_callback_code(listener: &TcpListener, expected_state: &str) -> Result<String> {
    loop {
        let (mut socket, _) = listener.accept().await?;
        let mut buf = vec![0u8; 8192];
        let n = socket.read(&mut buf).await?;
        if n == 0 {
            continue;
        }
        let req = String::from_utf8_lossy(&buf[..n]);
        let first_line = req.lines().next().unwrap_or_default();
        let path_and_query = first_line.split_whitespace().nth(1).unwrap_or_default();

        // Ignore favicon requests from browsers
        if !path_and_query.starts_with("/callback") {
            let _ = write_http_response(&mut socket, "404 Not Found", "Not Found").await;
            continue;
        }

        let query = path_and_query.split_once('?').map(|(_, q)| q).unwrap_or("");
        let params = parse_query_params(query);

        if let Some(err) = params.get("error") {
            let desc = params
                .get("error_description")
                .cloned()
                .unwrap_or_else(|| err.clone());
            let _ = write_http_response(
                &mut socket,
                "400 Bad Request",
                &format!(
                    "<html><body style='font-family:Segoe UI,sans-serif;padding:32px'><h2>Đăng nhập thất bại</h2><p>{desc}</p><p>Bạn có thể đóng tab này và quay lại ZaloRust.</p></body></html>"
                ),
            )
            .await;
            bail!("OAuth bị từ chối hoặc lỗi: {desc}");
        }

        let state = params.get("state").map(String::as_str).unwrap_or("");
        if state != expected_state {
            let _ = write_http_response(
                &mut socket,
                "400 Bad Request",
                "<html><body>Invalid OAuth state parameter.</body></html>",
            )
            .await;
            bail!("Xác thực OAuth state không khớp (chống CSRF).");
        }

        let Some(code) = params.get("code").cloned().filter(|c| !c.is_empty()) else {
            let _ = write_http_response(
                &mut socket,
                "400 Bad Request",
                "<html><body>Missing authorization code.</body></html>",
            )
            .await;
            bail!("Không nhận được authorization code từ trình duyệt.");
        };

        let _ = write_http_response(
            &mut socket,
            "200 OK",
            "<html><head><meta charset='utf-8'></head><body style='font-family:Segoe UI,sans-serif;text-align:center;padding:48px;background:#f4f7fb;color:#111'><div style='max-width:460px;margin:auto;background:#fff;padding:28px;border-radius:14px;box-shadow:0 4px 18px rgba(0,0,0,0.08)'><h2 style='color:#0068FF'>&#x2705; Kết nối ZaloRust thành công!</h2><p>Phiên ủy quyền đám mây đã được nhận và mã hóa an toàn.</p><p style='color:#666'>Bạn có thể đóng tab trình duyệt này và quay lại ứng dụng ZaloRust.</p></div></body></html>",
        )
        .await;
        return Ok(code);
    }
}

async fn write_http_response(
    socket: &mut tokio::net::TcpStream,
    status: &str,
    body_html: &str,
) -> Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_html}",
        body_html.len()
    );
    socket.write_all(resp.as_bytes()).await?;
    let _ = socket.shutdown().await;
    Ok(())
}

async fn exchange_code_for_tokens(
    provider: OAuthProvider,
    client_id: &str,
    client_secret: Option<&str>,
    redirect_uri: &str,
    code: &str,
    code_verifier: &str,
) -> Result<OAuthTokenSet> {
    let token_url = match provider {
        OAuthProvider::OneDrive => ONEDRIVE_TOKEN_URL,
        OAuthProvider::GoogleDrive => GDRIVE_TOKEN_URL,
    };

    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("code", code),
        ("code_verifier", code_verifier),
    ];
    if let Some(sec) = client_secret.map(str::trim).filter(|s| !s.is_empty()) {
        form.push(("client_secret", sec));
    }
    if provider == OAuthProvider::OneDrive {
        form.push(("scope", ONEDRIVE_SCOPES));
    }

    let http = Client::builder().timeout(Duration::from_secs(30)).build()?;
    let resp = http.post(token_url).form(&form).send().await?;
    let status = resp.status();
    let parsed: TokenEndpointResp = resp.json().await?;
    if !status.is_success() || parsed.access_token.is_none() {
        let msg = parsed
            .error_description
            .or(parsed.error)
            .unwrap_or_else(|| format!("HTTP {status}"));
        bail!("Đổi mã OAuth lấy token thất bại: {msg}");
    }

    let expires_in = parsed.expires_in.unwrap_or(3600).max(60);
    let expires_at_ms = Utc::now().timestamp_millis() + (expires_in - 60) * 1000;
    Ok(OAuthTokenSet {
        access_token: parsed.access_token.unwrap_or_default(),
        refresh_token: parsed.refresh_token,
        expires_at_ms,
    })
}

/// Refresh an expired access token using a stored `refresh_token`.
pub async fn refresh_access_token(
    http: &Client,
    provider: OAuthProvider,
    client_id: &str,
    client_secret: Option<&str>,
    refresh_token: &str,
) -> Result<OAuthTokenSet> {
    let token_url = match provider {
        OAuthProvider::OneDrive => ONEDRIVE_TOKEN_URL,
        OAuthProvider::GoogleDrive => GDRIVE_TOKEN_URL,
    };

    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "refresh_token"),
        ("client_id", client_id.trim()),
        ("refresh_token", refresh_token.trim()),
    ];
    if let Some(sec) = client_secret.map(str::trim).filter(|s| !s.is_empty()) {
        form.push(("client_secret", sec));
    }
    if provider == OAuthProvider::OneDrive {
        form.push(("scope", ONEDRIVE_SCOPES));
    }

    let resp = http.post(token_url).form(&form).send().await?;
    let status = resp.status();
    let parsed: TokenEndpointResp = resp.json().await?;
    if !status.is_success() || parsed.access_token.is_none() {
        let msg = parsed
            .error_description
            .or(parsed.error)
            .unwrap_or_else(|| format!("HTTP {status}"));
        bail!("Làm mới OAuth token ({provider:?}) thất bại: {msg}");
    }

    let expires_in = parsed.expires_in.unwrap_or(3600).max(60);
    let expires_at_ms = Utc::now().timestamp_millis() + (expires_in - 60) * 1000;
    Ok(OAuthTokenSet {
        access_token: parsed.access_token.unwrap_or_default(),
        refresh_token: parsed.refresh_token,
        expires_at_ms,
    })
}

pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn parse_query_params(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(url_decode(k), url_decode(v));
        }
    }
    map
}

fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_rfc7636_test_vector() {
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_s256_challenge(verifier), expected);
    }

    #[test]
    fn parses_oauth_callback_query_params() {
        let map = parse_query_params("code=4%2F0AfJohX+abc&state=xyz_123");
        assert_eq!(map.get("code").map(String::as_str), Some("4/0AfJohX abc"));
        assert_eq!(map.get("state").map(String::as_str), Some("xyz_123"));
    }

    #[test]
    fn builds_valid_authorize_urls_for_onedrive_and_gdrive() {
        let od = build_authorize_url(
            OAuthProvider::OneDrive,
            "my-ms-client",
            "http://127.0.0.1:43210/callback",
            "chal",
            "st",
        );
        assert!(od.starts_with(ONEDRIVE_AUTH_URL));
        assert!(od.contains("code_challenge_method=S256"));
        assert!(od.contains("Files.ReadWrite"));

        let gd = build_authorize_url(
            OAuthProvider::GoogleDrive,
            "my-google-client",
            "http://127.0.0.1:43210/callback",
            "chal",
            "st",
        );
        assert!(gd.starts_with(GDRIVE_AUTH_URL));
        assert!(gd.contains("access_type=offline"));
        assert!(gd.contains("drive.file"));
    }
}
