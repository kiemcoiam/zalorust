//! Cryptographic primitives for the Zalo Web/PC protocol.
//!
//! - AES-128-CBC & AES-256-CBC with zero IV and PKCS#7 padding
//! - MD5 request signing (`getSignKey`)

use aes::{Aes128, Aes256};
use anyhow::{anyhow, bail, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use md5::{Digest, Md5};
use serde_json::{Map, Value};

/// Zalo Web/PC always uses a 16-byte all-zero IV for CBC param/payload encryption.
const ZERO_IV: [u8; 16] = [0u8; 16];

/// Encrypt UTF-8 text with AES-128/256-CBC (zero IV, PKCS7) and return Base64.
pub fn encode_aes(key: &[u8], text: &str) -> Result<String> {
    let mut buf = vec![0u8; text.len() + 16];
    buf[..text.len()].copy_from_slice(text.as_bytes());
    let ct = match key.len() {
        16 => {
            let enc = cbc::Encryptor::<Aes128>::new_from_slices(key, &ZERO_IV)?;
            enc.encrypt_padded_mut::<Pkcs7>(&mut buf, text.len())
                .map_err(|_| anyhow!("AES-128-CBC padding failed"))?
        }
        32 => {
            let enc = cbc::Encryptor::<Aes256>::new_from_slices(key, &ZERO_IV)?;
            enc.encrypt_padded_mut::<Pkcs7>(&mut buf, text.len())
                .map_err(|_| anyhow!("AES-256-CBC padding failed"))?
        }
        len => bail!("Invalid AES key length: {len} (expected 16 or 32)"),
    };
    Ok(B64.encode(ct))
}

/// Decrypt Base64 AES-128/256-CBC (zero IV, PKCS7) back into a UTF-8 string.
pub fn decode_aes(key: &[u8], b64: &str) -> Result<String> {
    let mut buf = B64.decode(b64.trim())?;
    let pt = match key.len() {
        16 => {
            let dec = cbc::Decryptor::<Aes128>::new_from_slices(key, &ZERO_IV)?;
            dec.decrypt_padded_mut::<Pkcs7>(&mut buf)
                .map_err(|_| anyhow!("AES-128-CBC unpad failed"))?
        }
        32 => {
            let dec = cbc::Decryptor::<Aes256>::new_from_slices(key, &ZERO_IV)?;
            dec.decrypt_padded_mut::<Pkcs7>(&mut buf)
                .map_err(|_| anyhow!("AES-256-CBC unpad failed"))?
        }
        len => bail!("Invalid AES key length: {len} (expected 16 or 32)"),
    };
    Ok(String::from_utf8(pt.to_vec())?)
}

/// Parse `zpw_enk` into a 16- or 32-byte key (Base64 decoded first as Zalo returns Base64,
/// with raw 16/32-byte ASCII fallback).
pub fn parse_secret_key(zpw_enk: &str) -> Vec<u8> {
    use base64::engine::general_purpose::STANDARD_NO_PAD as B64_NO_PAD;
    let trimmed = zpw_enk.trim();
    if let Ok(raw) = B64.decode(trimmed).or_else(|_| B64_NO_PAD.decode(trimmed)) {
        if raw.len() == 16 || raw.len() == 32 {
            return raw;
        }
    }
    if trimmed.len() == 16 || trimmed.len() == 32 {
        return trimmed.as_bytes().to_vec();
    }
    trimmed.as_bytes().to_vec()
}

/// Lowercase hex MD5 digest.
pub fn md5_hex(input: &str) -> String {
    let mut h = Md5::new();
    h.update(input.as_bytes());
    hex::encode(h.finalize())
}

/// `getSignKey(tag, params)` = `md5("zsecure" + tag + sorted_key_values_concat)`.
pub fn sign_key(tag: &str, params: &Map<String, Value>) -> String {
    let mut keys: Vec<&String> = params.keys().collect();
    keys.sort();
    let mut s = String::from("zsecure");
    s.push_str(tag);
    for k in keys {
        match &params[k] {
            Value::String(v) => s.push_str(v),
            other => s.push_str(&other.to_string()),
        }
    }
    md5_hex(&s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn aes_256_roundtrip() {
        let key = b"0123456789abcdef0123456789abcdef";
        let plain = r#"{"msg":"Xin chào ZaloRust!"}"#;
        let enc = encode_aes(key, plain).expect("encrypt");
        let dec = decode_aes(key, &enc).expect("decrypt");
        assert_eq!(dec, plain);
    }

    #[test]
    fn sign_key_sorts_keys_deterministically() {
        let mut a = Map::new();
        a.insert("b".into(), json!("2"));
        a.insert("a".into(), json!("1"));

        let mut b = Map::new();
        b.insert("a".into(), json!("1"));
        b.insert("b".into(), json!("2"));

        assert_eq!(sign_key("reqqr", &a), sign_key("reqqr", &b));
    }
}
