//! Chunked photo & file uploads (`photo_original/upload`, `asyncfile/upload`)
//! with WebSocket `cmd=601 file_done` CDN URL synchronization.

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::chat::{check_decrypted_error, now_ms};
use crate::session::{obj, value_as_string, Session};
use crate::socket::FileDoneEvent;

/// Default chunk size for Zalo chunked uploads (1 MiB, matching Zalo PC).
pub const UPLOAD_CHUNK_SIZE: usize = 1024 * 1024;
/// Max timeout waiting for WS `cmd=601 file_done` after uploading final asyncfile chunk.
const FILE_DONE_TIMEOUT: Duration = Duration::from_secs(30);

/// Zalo upload `type` query parameter: `11` for group threads, `2` for 1-1 threads.
pub fn upload_target_type(is_group: bool) -> u8 {
    if is_group {
        11
    } else {
        2
    }
}

/// Detect image MIME type from filename extension for multipart chunk headers.
pub fn image_mime_for_filename(filename: &str) -> &'static str {
    let ext = filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => "image/jpeg",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadedPhoto {
    pub photo_id: String,
    pub normal_url: String,
    pub hd_url: String,
    pub thumb_url: String,
    pub width: u32,
    pub height: u32,
    pub client_id: u64,
    #[serde(default)]
    pub msg_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadedFile {
    pub file_id: String,
    pub file_url: String,
    pub file_name: String,
    pub file_size: u64,
    pub checksum: String,
    pub client_id: u64,
    #[serde(default)]
    pub msg_id: Option<String>,
}

fn extract_media_sent_msg_id(dec: &Value) -> Option<String> {
    dec.pointer("/data/msgId")
        .or_else(|| dec.pointer("/data/messageId"))
        .or_else(|| dec.get("msgId"))
        .and_then(value_as_string)
        .filter(|s| !s.trim().is_empty() && s != "0")
}

/// Split raw media bytes into 1-indexed `(chunk_id, total_chunks, slice)` chunks.
pub fn split_chunks(data: &[u8], chunk_size: usize) -> Vec<(usize, usize, &[u8])> {
    let effective = chunk_size.max(1);
    if data.is_empty() {
        return Vec::new();
    }
    let total = data.len().div_ceil(effective);
    data.chunks(effective)
        .enumerate()
        .map(|(i, slice)| (i + 1, total, slice))
        .collect()
}

/// Compute lowercase hex MD5 checksum of raw file bytes (required by Zalo `asyncfile/msg`).
pub fn md5_bytes_hex(data: &[u8]) -> String {
    let mut h = Md5::new();
    h.update(data);
    hex::encode(h.finalize())
}

/// Upload an image in chunks and send it to a 1-1 or group thread.
pub async fn upload_and_send_photo(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    image_bytes: &[u8],
    filename: &str,
    width: u32,
    height: u32,
) -> Result<UploadedPhoto> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    if image_bytes.is_empty() {
        bail!("Ảnh rỗng, không thể gửi");
    }

    let client_id = now_ms();
    let chunks = split_chunks(image_bytes, UPLOAD_CHUNK_SIZE);
    let total_size = image_bytes.len() as u64;
    let target_type = upload_target_type(is_group);
    let mime = image_mime_for_filename(filename);
    let upload_path = if is_group {
        "/api/group/photo_original/upload"
    } else {
        "/api/message/photo_original/upload"
    };
    let target_key = if is_group { "grid" } else { "toid" };

    let mut last_data = Value::Null;
    for (chunk_id, total_chunk, slice) in chunks {
        let params = obj(&[
            ("totalChunk", json!(total_chunk)),
            ("fileName", json!(filename)),
            ("clientId", json!(client_id)),
            ("totalSize", json!(total_size)),
            ("imei", json!(session.imei)),
            ("isE2EE", json!(0)),
            ("jxl", json!(0)),
            ("chunkId", json!(chunk_id)),
            (target_key, json!(thread_id)),
        ]);
        let enc = session.encoded_params(&params)?;
        let url = format!(
            "{}{upload_path}?{}&params={enc}&type={target_type}",
            session.domains.file,
            session.common_params()
        );
        let raw = session
            .post_multipart_chunk(&url, "chunkContent", filename, mime, slice)
            .await?;
        let dec = session.maybe_decrypt(raw, session.session_key_bytes());
        check_decrypted_error(&dec)?;
        last_data = dec.get("data").cloned().unwrap_or(dec);
    }

    let mut uploaded = parse_photo_upload_result(&last_data, width, height, client_id)?;
    let send_dec = send_uploaded_photo(session, thread_id, is_group, &uploaded, total_size).await?;
    uploaded.msg_id = extract_media_sent_msg_id(&send_dec);
    Ok(uploaded)
}

fn build_photo_send_body(
    imei: &str,
    thread_id: &str,
    is_group: bool,
    photo: &UploadedPhoto,
    total_size: u64,
) -> Value {
    let pid_val = photo
        .photo_id
        .parse::<u64>()
        .map(|n| json!(n))
        .unwrap_or_else(|_| json!(photo.photo_id));
    let mut m = serde_json::Map::new();
    m.insert("photoId".into(), pid_val);
    m.insert("clientId".into(), json!(photo.client_id));
    m.insert("desc".into(), json!(""));
    m.insert("width".into(), json!(photo.width));
    m.insert("height".into(), json!(photo.height));
    m.insert("rawUrl".into(), json!(photo.normal_url));
    m.insert("hdUrl".into(), json!(photo.hd_url));
    m.insert("thumbUrl".into(), json!(photo.thumb_url));
    m.insert("oriUrl".into(), json!(photo.hd_url));
    m.insert("normalUrl".into(), json!(photo.normal_url));
    m.insert("hdSize".into(), json!(total_size));
    m.insert("isHD".into(), json!(1));
    m.insert("hd".into(), json!(1));
    m.insert("isOriginal".into(), json!(1));
    m.insert("zsource".into(), json!(-1));
    m.insert("ttl".into(), json!(0));
    m.insert("jcp".into(), json!("{\"convertible\":true}"));
    m.insert("imei".into(), json!(imei));
    if is_group {
        m.insert("grid".into(), json!(thread_id));
        m.insert("visibility".into(), json!(0));
    } else {
        m.insert("toid".into(), json!(thread_id));
    }
    Value::Object(m)
}

async fn send_uploaded_photo(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    photo: &UploadedPhoto,
    total_size: u64,
) -> Result<Value> {
    let send_path = if is_group {
        "/api/group/photo_original/send"
    } else {
        "/api/message/photo_original/send"
    };
    let body = build_photo_send_body(&session.imei, thread_id, is_group, photo, total_size);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}{send_path}?{}&nretry=0",
        session.domains.file,
        session.common_params()
    );
    let raw = session.post_form(&url, format!("params={enc}")).await?;
    let dec = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&dec)?;
    Ok(dec)
}

/// Upload an arbitrary file via `asyncfile/upload`, wait for WS `cmd=601 file_done` CDN URL,
/// and dispatch the chat message via `asyncfile/msg`.
pub async fn upload_and_send_file(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    file_bytes: &[u8],
    filename: &str,
    mut file_done_rx: Option<broadcast::Receiver<FileDoneEvent>>,
) -> Result<UploadedFile> {
    if !session.is_logged_in() {
        bail!("Chưa đăng nhập Zalo");
    }
    if file_bytes.is_empty() {
        bail!("Tệp rỗng, không thể gửi");
    }

    let client_id = now_ms();
    let checksum = md5_bytes_hex(file_bytes);
    let total_size = file_bytes.len() as u64;
    let chunks = split_chunks(file_bytes, UPLOAD_CHUNK_SIZE);

    let target_type = upload_target_type(is_group);
    let upload_path = if is_group {
        "/api/group/asyncfile/upload"
    } else {
        "/api/message/asyncfile/upload"
    };
    let target_key = if is_group { "grid" } else { "toid" };

    let mut last_data = Value::Null;
    for (chunk_id, total_chunk, slice) in chunks {
        let params = obj(&[
            ("totalChunk", json!(total_chunk)),
            ("fileName", json!(filename)),
            ("clientId", json!(client_id)),
            ("totalSize", json!(total_size)),
            ("imei", json!(session.imei)),
            ("isE2EE", json!(0)),
            ("chunkId", json!(chunk_id)),
            (target_key, json!(thread_id)),
        ]);
        let enc = session.encoded_params(&params)?;
        let url = format!(
            "{}{upload_path}?{}&params={enc}&type={target_type}",
            session.domains.file,
            session.common_params()
        );
        let raw = session
            .post_multipart_chunk(
                &url,
                "chunkContent",
                filename,
                "application/octet-stream",
                slice,
            )
            .await?;
        let dec = session.maybe_decrypt(raw, session.session_key_bytes());
        check_decrypted_error(&dec)?;
        last_data = dec.get("data").cloned().unwrap_or(dec);
    }

    let file_id = last_data
        .get("fileId")
        .and_then(value_as_string)
        .unwrap_or_else(|| client_id.to_string());
    let client_file_id = last_data
        .get("clientFileId")
        .and_then(value_as_string)
        .unwrap_or_else(|| client_id.to_string());

    // Prefer immediate URL if server returned it; otherwise await WS cmd=601 `file_done`
    let mut file_url = last_data
        .get("fileUrl")
        .or_else(|| last_data.get("url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if file_url.is_none() {
        if let Some(ref mut rx) = file_done_rx {
            file_url = await_file_done_url(rx, &file_id, &client_file_id).await?;
        }
    }

    let file_url = file_url.ok_or_else(|| {
        anyhow!("Không nhận được fileUrl từ Zalo (WS cmd=601 file_done timeout)")
    })?;

    let uploaded = UploadedFile {
        file_id,
        file_url,
        file_name: filename.to_string(),
        file_size: total_size,
        checksum,
        client_id,
        msg_id: None,
    };

    let send_dec = send_uploaded_file(session, thread_id, is_group, &uploaded).await?;
    let mut uploaded = uploaded;
    uploaded.msg_id = extract_media_sent_msg_id(&send_dec);
    Ok(uploaded)
}

async fn await_file_done_url(
    rx: &mut broadcast::Receiver<FileDoneEvent>,
    file_id: &str,
    client_file_id: &str,
) -> Result<Option<String>> {
    let deadline = tokio::time::Instant::now() + FILE_DONE_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(ev)) => {
                if (!file_id.is_empty() && ev.file_id == file_id)
                    || (!client_file_id.is_empty() && ev.client_file_id == client_file_id)
                {
                    return Ok(Some(ev.url));
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => return Ok(None),
            Err(_) => return Ok(None),
        }
    }
}

async fn send_uploaded_file(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    file: &UploadedFile,
) -> Result<Value> {
    let send_path = if is_group {
        "/api/group/asyncfile/msg"
    } else {
        "/api/message/asyncfile/msg"
    };
    let ext = file
        .file_name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut m = serde_json::Map::new();
    m.insert("fileId".into(), json!(file.file_id));
    m.insert("fileName".into(), json!(file.file_name));
    m.insert("fileUrl".into(), json!(file.file_url));
    m.insert("fileSize".into(), json!(file.file_size));
    m.insert("checksum".into(), json!(file.checksum));
    m.insert("extension".into(), json!(ext));
    m.insert("clientId".into(), json!(file.client_id));
    m.insert("ttl".into(), json!(0));
    m.insert("zsource".into(), json!(-1));
    m.insert("imei".into(), json!(session.imei));
    if is_group {
        m.insert("grid".into(), json!(thread_id));
        m.insert("visibility".into(), json!(0));
    } else {
        m.insert("toid".into(), json!(thread_id));
    }
    let body = Value::Object(m);
    let enc = session.encoded_params(&body)?;
    let url = format!(
        "{}{send_path}?{}&nretry=0",
        session.domains.file,
        session.common_params()
    );
    let raw = session.post_form(&url, format!("params={enc}")).await?;
    let dec = session.maybe_decrypt(raw, session.session_key_bytes());
    check_decrypted_error(&dec)?;
    Ok(dec)
}

pub fn parse_photo_upload_result(
    data: &Value,
    width: u32,
    height: u32,
    client_id: u64,
) -> Result<UploadedPhoto> {
    let normal_url = data
        .get("normalUrl")
        .or_else(|| data.get("url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("photo_original/upload missing normalUrl"))?
        .to_string();
    let hd_url = data
        .get("hdUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| normal_url.clone());
    let thumb_url = data
        .get("thumbUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| normal_url.clone());
    let photo_id = data
        .get("photoId")
        .and_then(value_as_string)
        .unwrap_or_else(|| client_id.to_string());

    Ok(UploadedPhoto {
        photo_id,
        normal_url,
        hd_url,
        thumb_url,
        width: width.max(1),
        height: height.max(1),
        client_id,
        msg_id: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_chunks_1_indexed_accurately() {
        let data = vec![7u8; 1025];
        let chunks = split_chunks(&data, 512);
        assert_eq!(chunks.len(), 3);
        assert_eq!((chunks[0].0, chunks[0].1, chunks[0].2.len()), (1, 3, 512));
        assert_eq!((chunks[1].0, chunks[1].1, chunks[1].2.len()), (2, 3, 512));
        assert_eq!((chunks[2].0, chunks[2].1, chunks[2].2.len()), (3, 3, 1));
    }

    #[test]
    fn computes_standard_md5_hex() {
        assert_eq!(md5_bytes_hex(b"hello"), "5d41402abc4b2a76b9719d911017c592");
    }

    #[test]
    fn parses_photo_upload_payload() {
        let data = json!({
            "photoId": 98765,
            "normalUrl": "https://f1-zpg-r.zdn.vn/n.jpg",
            "hdUrl": "https://f1-zpg-r.zdn.vn/hd.jpg",
            "thumbUrl": "https://f1-zpg-r.zdn.vn/t.jpg"
        });
        let p = parse_photo_upload_result(&data, 800, 600, 12345).expect("parse");
        assert_eq!(p.photo_id, "98765");
        assert_eq!(p.hd_url, "https://f1-zpg-r.zdn.vn/hd.jpg");
        assert_eq!((p.width, p.height), (800, 600));
    }

    #[test]
    fn target_type_and_group_photo_send_payload_match_zalo_spec() {
        assert_eq!(upload_target_type(false), 2);
        assert_eq!(upload_target_type(true), 11);
        assert_eq!(image_mime_for_filename("clip.PNG"), "image/png");
        assert_eq!(image_mime_for_filename("photo.webp"), "image/webp");
        assert_eq!(image_mime_for_filename("pic.jpg"), "image/jpeg");

        let photo = UploadedPhoto {
            photo_id: "98765".into(),
            normal_url: "https://f1-zpg-r.zdn.vn/n.jpg".into(),
            hd_url: "https://f1-zpg-r.zdn.vn/hd.jpg".into(),
            thumb_url: "https://f1-zpg-r.zdn.vn/t.jpg".into(),
            width: 800,
            height: 600,
            client_id: 12345,
            msg_id: None,
        };
        let grp_body = build_photo_send_body("imei-1", "999", true, &photo, 4096);
        assert_eq!(grp_body["grid"], "999");
        assert_eq!(grp_body["visibility"], 0);
        assert_eq!(grp_body["photoId"], 98765);
        assert_eq!(grp_body["isHD"], 1);

        let dm_body = build_photo_send_body("imei-1", "111", false, &photo, 4096);
        assert_eq!(dm_body["toid"], "111");
        assert!(dm_body.get("visibility").is_none());
    }
}
