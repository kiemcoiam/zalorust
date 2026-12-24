//! ParamCipher v2 — per-request parameter encryption for login & session bootstrap.

use anyhow::Result;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use rand::Rng;
use serde_json::{json, Map, Value};

use crate::crypto;

/// 32-byte ASCII key used by Zalo Web/PC `ParamCipher v2`.
pub const PARAM_CIPHER_KEY: &[u8] = b"3FC4F0D2AB50057BCE0D90D9187A22B1";

fn split_even_odd(s: &str) -> (Vec<char>, Vec<char>) {
    let chars: Vec<char> = s.chars().collect();
    let even = chars.iter().step_by(2).copied().collect();
    let odd = chars.iter().skip(1).step_by(2).copied().collect();
    (even, odd)
}

/// Generate `len` cryptographically random lowercase hex characters.
pub fn random_hex(len: usize) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| HEX[rng.gen_range(0..16)] as char)
        .collect()
}

fn encode_hex_upper(key: &[u8], text: &str) -> Result<String> {
    let b64 = crypto::encode_aes(key, text)?;
    let raw = B64.decode(b64)?;
    Ok(hex::encode_upper(raw))
}

/// Per-request encryption context (`zcid`, `zcid_ext`, derived AES-256 `encrypt_key`).
#[derive(Debug, Clone)]
pub struct ParamCipher {
    pub zcid: String,
    pub zcid_ext: String,
    pub encrypt_key: String,
    pub enc_ver: &'static str,
}

impl ParamCipher {
    pub fn new(api_type: &str, imei: &str, first_launch_time: i64) -> Result<Self> {
        let plain = format!("{api_type},{imei},{first_launch_time}");
        let zcid = encode_hex_upper(PARAM_CIPHER_KEY, &plain)?;
        let zcid_ext = random_hex(10);

        let md5_upper = crypto::md5_hex(&zcid_ext).to_uppercase();
        let (n_even, _) = split_even_odd(&md5_upper);
        let (a_even, mut a_odd) = split_even_odd(&zcid);
        a_odd.reverse();

        let key = format!(
            "{}{}{}",
            n_even.iter().take(8).collect::<String>(),
            a_even.iter().take(12).collect::<String>(),
            a_odd.iter().take(12).collect::<String>()
        );

        Ok(Self {
            zcid,
            zcid_ext,
            encrypt_key: key,
            enc_ver: "v2",
        })
    }

    pub fn encrypt_payload(&self, payload: &Value) -> Result<String> {
        crypto::encode_aes(self.encrypt_key.as_bytes(), &payload.to_string())
    }

    pub fn build_body(
        &self,
        api_type: &str,
        api_version: &str,
        payload: &Value,
        tag: &str,
    ) -> Result<Value> {
        let encrypted = self.encrypt_payload(payload)?;
        let mut m = Map::new();
        m.insert("zcid".into(), json!(self.zcid));
        m.insert("zcid_ext".into(), json!(self.zcid_ext));
        m.insert("enc_ver".into(), json!(self.enc_ver));
        m.insert("params".into(), json!(encrypted));
        m.insert("type".into(), json!(api_type));
        m.insert("client_version".into(), json!(api_version));

        let sig = crypto::sign_key(tag, &m);
        m.insert("signkey".into(), json!(sig));
        Ok(Value::Object(m))
    }

    pub fn key(&self) -> &str {
        &self.encrypt_key
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn param_cipher_derives_32_byte_key() {
        let c = ParamCipher::new("30", "test-imei-1234", 1_700_000_000).expect("cipher");
        assert_eq!(c.key().len(), 32);
        let payload = json!({"imei": "test-imei-1234"});
        let body = c
            .build_body("30", "697", &payload, "getlogininfo")
            .expect("build_body");
        assert!(body.get("signkey").and_then(Value::as_str).is_some());
    }
}
