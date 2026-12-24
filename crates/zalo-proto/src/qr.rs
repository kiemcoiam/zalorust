//! QR code login flow: `reqqr` -> wait for scan -> confirm -> `getLoginInfo`.

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::crypto;
use crate::param_cipher::ParamCipher;
use crate::session::{obj, unix_now, urlencode, Session, ZPW_TYPE, ZPW_VER};

const TAG_REQQR: &str = "reqqr";

#[derive(Debug, Clone, Default)]
pub struct QrTicket {
    pub token_id: String,
    pub qr_payload: String,
    pub base64_png: Option<String>,
    pub chk_wait_scan: String,
    pub chk_wait_cfirm: String,
    pub qr_timeout: u64,
    pub qr_retry: u32,
}

impl QrTicket {
    pub fn from_data(d: &Value) -> Result<Self> {
        let s = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let png = d
            .get("base64_qr")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_string);

        let ticket = Self {
            token_id: s("token_id"),
            qr_payload: s("qr_cnt"),
            base64_png: png,
            chk_wait_scan: s("chk_wait_scan"),
            chk_wait_cfirm: s("chk_wait_cfirm"),
            qr_timeout: d.get("qr_timeout").and_then(Value::as_u64).unwrap_or(180),
            qr_retry: d.get("qr_retry").and_then(Value::as_u64).unwrap_or(3) as u32,
        };
        if ticket.chk_wait_scan.is_empty() {
            bail!("reqqr response missing chk_wait_scan");
        }
        if ticket.qr_payload.is_empty() && ticket.base64_png.is_none() {
            bail!("reqqr response missing both qr_cnt and base64_qr");
        }
        Ok(ticket)
    }

    /// Render the QR payload as a boolean pixel matrix `(width, modules)` for GUI rendering.
    pub fn to_matrix(&self) -> Result<(usize, Vec<bool>)> {
        if self.qr_payload.is_empty() {
            bail!("QR ticket does not have text payload");
        }
        let code = qrcode::QrCode::new(self.qr_payload.as_bytes())?;
        let width = code.width();
        let modules = code
            .to_colors()
            .into_iter()
            .map(|c| c == qrcode::Color::Dark)
            .collect();
        Ok((width, modules))
    }

    /// Render the QR payload for CLI / VPS headless login (`--daemon`).
    pub fn render_terminal(&self) -> Result<String> {
        use qrcode::render::unicode::Dense1x2;
        if self.qr_payload.is_empty() {
            bail!("QR ticket does not have text payload");
        }
        let code = qrcode::QrCode::new(self.qr_payload.as_bytes())?;
        Ok(code
            .render::<Dense1x2>()
            .quiet_zone(true)
            .module_dimensions(1, 1)
            .build())
    }
}

fn signed_query(params: &Map<String, Value>, tag: &str) -> String {
    let sig = crypto::sign_key(tag, params);
    let mut m = params.clone();
    m.insert("signkey".into(), json!(sig));
    let mut pairs: Vec<String> = m
        .iter()
        .map(|(k, v)| {
            let val = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            format!("{k}={}", urlencode(&val))
        })
        .collect();
    pairs.sort();
    pairs.join("&")
}

/// Request a fresh QR login ticket from Zalo auth servers (`self_g = 1`).
pub async fn request_qr(session: &Session, language: &str) -> Result<QrTicket> {
    let mut m = Map::new();
    m.insert("language".into(), json!(language));
    m.insert("client_time".into(), json!(unix_now()));
    m.insert("imei".into(), json!(session.imei));
    m.insert("computer_name".into(), json!(session.computer_name));
    m.insert("logged_uids".into(), json!("[]"));
    m.insert("self_g".into(), json!(1));
    m.insert("qr_form".into(), json!(0));
    m.insert("type".into(), json!(ZPW_TYPE));
    m.insert("client_version".into(), json!(ZPW_VER));

    let query = signed_query(&m, TAG_REQQR);
    let hosts = [session.domains.auth.as_str(), session.domains.wpa_chat.as_str()];
    let mut last_err: Option<anyhow::Error> = None;

    for host in hosts {
        let url = format!("{host}/api/login/reqqr?{query}");
        match get_raw(session, &url).await {
            Ok((200, text, _)) => {
                let v: Value = serde_json::from_str(&text)
                    .map_err(|e| anyhow!("reqqr non-JSON response: {e}"))?;
                let code = v.get("error_code").and_then(Value::as_i64).unwrap_or(0);
                if code != 0 {
                    let msg = v.get("error_message").and_then(Value::as_str).unwrap_or("");
                    bail!("reqqr error {code}: {msg}");
                }
                let data = v
                    .get("data")
                    .ok_or_else(|| anyhow!("reqqr response missing data"))?;
                return QrTicket::from_data(data);
            }
            Ok((status, _, _)) => {
                last_err = Some(anyhow!("reqqr HTTP {status} from {host}"));
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("Không thể kết nối máy chủ đăng nhập QR Zalo")))
}

/// Long-poll until the user scans the QR code on their phone. Returns the scanned display name if present.
pub async fn wait_for_scan(session: &Session, ticket: &QrTicket) -> Result<Option<String>> {
    let url = format!("{}&lang=vi", ticket.chk_wait_scan);
    let deadline = Instant::now() + Duration::from_secs(ticket.qr_timeout.max(30));

    loop {
        if Instant::now() >= deadline {
            bail!("Hết thời gian chờ quét mã QR ({}s)", ticket.qr_timeout);
        }
        let (status, text, _) = get_raw(session, &url).await?;
        match status {
            408 => {
                tokio::time::sleep(Duration::from_millis(800)).await;
            }
            200 => {
                let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                let code = v.get("error_code").and_then(Value::as_i64).unwrap_or(0);
                if code == 0 {
                    if let Some(data) = v.get("data").filter(|d| !d.is_null()) {
                        let name = data
                            .get("display_name")
                            .or_else(|| data.get("displayName"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        return Ok(name);
                    }
                }
                tokio::time::sleep(Duration::from_millis(800)).await;
            }
            other => bail!("wait_for_scan HTTP {other}"),
        }
    }
}

/// Long-poll until the user taps Confirm on mobile, then fetch `getLoginInfo` and hydrate `session`.
pub async fn confirm_and_bootstrap(session: &mut Session, ticket: &QrTicket) -> Result<()> {
    if ticket.chk_wait_cfirm.is_empty() {
        bail!("QR ticket missing chk_wait_cfirm");
    }
    let deadline = Instant::now() + Duration::from_secs(ticket.qr_timeout.max(60));

    let confirmed = loop {
        if Instant::now() >= deadline {
            bail!("Hết thời gian chờ xác nhận đăng nhập trên điện thoại");
        }
        let (status, text, headers) = get_raw_with_headers(session, &ticket.chk_wait_cfirm).await?;
        let captured = session.ingest_set_cookies(&headers);
        if !captured.is_empty() {
            tracing::info!("QR confirm captured cookies: {:?}", captured);
        }
        if status == 408 {
            tokio::time::sleep(Duration::from_millis(800)).await;
            continue;
        }
        if status != 200 {
            bail!("pc-status HTTP {status}");
        }
        let v: Value = serde_json::from_str(&text)?;
        let code = v.get("error_code").and_then(Value::as_i64).unwrap_or(0);
        if code == 0 {
            break v;
        } else if code == 18012 {
            tokio::time::sleep(Duration::from_millis(800)).await;
        } else {
            let msg = v.get("error_message").and_then(Value::as_str).unwrap_or("");
            bail!("pc-status error {code}: {msg}");
        }
    };

    if let Some(keys) = confirmed
        .get("data")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect::<Vec<_>>())
    {
        tracing::info!("QR confirm data keys: {:?}", keys);
    }

    if let Some(sek) = extract_zpw_sek(&confirmed) {
        session.set_zpw_sek(sek);
    }

    // If chk_wait_cfirm gave a redirect/check-session URL or zpsid without zpw_sek yet,
    // visit chat.zalo.me once to pick up any .chat.zalo.me Set-Cookie headers.
    if session.effective_zpw_sek().is_none() {
        if let Ok(resp) = session.http.get("https://chat.zalo.me/").send().await {
            let extra = session.ingest_set_cookies(resp.headers());
            if !extra.is_empty() {
                tracing::info!("chat.zalo.me bootstrap captured cookies: {:?}", extra);
            }
        }
    }

    let info = get_login_info(session).await?;
    if let Some(sek) = extract_zpw_sek(&info) {
        session.set_zpw_sek(sek);
    }
    let cfg = info
        .get("data")
        .ok_or_else(|| anyhow!("getLoginInfo không trả về data"))?;
    session.apply_login_config(cfg);

    let mut cookie_names: Vec<&str> = session.cookies.keys().map(String::as_str).collect();
    cookie_names.sort();
    tracing::info!(
        "QR bootstrap complete: uid={} secret_key_len={} has_sek={} cookies={:?}",
        session.own_uid(),
        session.session_key_bytes().len(),
        session.effective_zpw_sek().is_some(),
        cookie_names
    );
    Ok(())
}

/// `GET /api/login/getLoginInfo` using ParamCipher v2 to retrieve `zpw_enk`, `uid`, `zpw_ws`,
/// and capture `Set-Cookie: zpw_sek=...`.
pub async fn get_login_info(session: &mut Session) -> Result<Value> {
    let client_time = unix_now();
    let payload = obj(&[
        ("imei", json!(session.imei)),
        ("computer_name", json!(session.computer_name)),
        ("language", json!("vi")),
        ("ts", json!(client_time)),
    ]);
    let cipher = ParamCipher::new(ZPW_TYPE, &session.imei, client_time)?;
    let body = cipher.build_body(ZPW_TYPE, ZPW_VER, &payload, "getlogininfo")?;
    let query = flatten_query(&body);

    // Prefer `wpa.chat.zalo.me` first so `.chat.zalo.me` cookies (`zpw_sek`) are issued cleanly
    let hosts = [
        session.domains.wpa_chat.clone(),
        session.domains.auth.clone(),
    ];
    let mut last_err = anyhow!("getLoginInfo failed on all hosts");
    for host in hosts {
        let url = format!("{host}/api/login/getLoginInfo?{query}&nretry=0");
        match session.get_capturing_cookies(&url).await {
            Ok(resp) => {
                let decrypted = session.maybe_decrypt(resp, cipher.key().as_bytes());
                let code = decrypted
                    .get("error_code")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if code == 0 {
                    tracing::info!("getLoginInfo succeeded via {host}");
                    return Ok(decrypted);
                }
                last_err = anyhow!("getLoginInfo error {code}");
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn flatten_query(v: &Value) -> String {
    let Some(m) = v.as_object() else {
        return String::new();
    };
    m.iter()
        .map(|(k, val)| {
            let sv = match val {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            format!("{k}={}", urlencode(&sv))
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Extract ONLY explicit `zpw_sek` fields (never grab generic QR confirmation `"token"`!).
fn extract_zpw_sek(v: &Value) -> Option<String> {
    for ptr in ["/zpw_sek", "/data/zpw_sek", "/data/account/zpw_sek"] {
        if let Some(s) = v.pointer(ptr).and_then(Value::as_str) {
            if !s.is_empty() && s != "EXPIRED" {
                return Some(s.to_string());
            }
        }
    }
    None
}

async fn get_raw(session: &Session, url: &str) -> Result<(u16, String, Option<String>)> {
    let (status, text, headers) = get_raw_with_headers(session, url).await?;
    let mut sek = None;
    for val in headers.get_all("set-cookie") {
        if let Ok(sc) = val.to_str() {
            if let Some(pos) = sc.find("zpw_sek=") {
                let token = sc[pos + 8..].split(';').next().unwrap_or("").trim();
                if !token.is_empty() && token != "EXPIRED" {
                    sek = Some(token.to_string());
                }
            }
        }
    }
    Ok((status, text, sek))
}

async fn get_raw_with_headers(
    session: &Session,
    url: &str,
) -> Result<(u16, String, reqwest::header::HeaderMap)> {
    let resp = session.http.get(url).send().await?;
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let text = resp.text().await?;
    Ok((status, text, headers))
}
