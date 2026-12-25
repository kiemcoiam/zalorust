//! Pluggable `BlobStore` backends:
//! - `LocalDirBlobStore` (local / external HDD / mounted NAS)
//! - `S3CompatibleStore` (pure-Rust AWS SigV4: works with Cloudflare R2, Backblaze B2, and VPS MinIO/RustFS)

use std::future::Future;
use std::path::PathBuf;

use anyhow::{bail, Result};
use chrono::Utc;
use hmac::{Hmac, Mac};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

pub trait BlobStore: Send + Sync {
    fn put(&self, key: &str, data: &[u8]) -> impl Future<Output = Result<()>> + Send;
    fn get(&self, key: &str) -> impl Future<Output = Result<Option<Vec<u8>>>> + Send;
    fn exists(&self, key: &str) -> impl Future<Output = Result<bool>> + Send;
    fn list_prefix(&self, prefix: &str) -> impl Future<Output = Result<Vec<String>>> + Send;
}

/// Local filesystem / external drive / mounted NAS backend.
#[derive(Debug, Clone)]
pub struct LocalDirBlobStore {
    root: PathBuf,
}

impl LocalDirBlobStore {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        std::fs::create_dir_all(&root)?;
        Ok(Self { root })
    }
}

impl BlobStore for LocalDirBlobStore {
    async fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        let path = self.root.join(key);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(path, data).await?;
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let path = self.root.join(key);
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(tokio::fs::read(path).await?))
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        Ok(self.root.join(key).exists())
    }

    async fn list_prefix(&self, prefix: &str) -> Result<Vec<String>> {
        let base = self.root.join(prefix.trim_end_matches('/'));
        if !base.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut stack = vec![base];
        while let Some(dir) = stack.pop() {
            let mut rd = tokio::fs::read_dir(&dir).await?;
            while let Some(entry) = rd.next_entry().await? {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(rel) = p.strip_prefix(&self.root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        out.sort();
        Ok(out)
    }
}

/// Configuration for any S3-compatible storage (Cloudflare R2, Backblaze B2, VPS MinIO/RustFS).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct S3Config {
    /// e.g. `https://<account_id>.r2.cloudflarestorage.com` or `https://s3.myvps.com`
    pub endpoint: String,
    pub bucket: String,
    /// e.g. `"auto"` for R2, `"us-east-1"` for MinIO
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
}

/// Pure-Rust AWS Signature V4 S3 client (path-style URLs for universal R2/B2/MinIO compatibility).
#[derive(Clone)]
pub struct S3CompatibleStore {
    cfg: S3Config,
    http: Client,
}

impl S3CompatibleStore {
    pub fn new(cfg: S3Config) -> Result<Self> {
        let http = Client::builder()
            .connect_timeout(std::time::Duration::from_secs(20))
            .timeout(std::time::Duration::from_secs(90))
            .build()?;
        Ok(Self { cfg, http })
    }

    fn object_url(&self, key: &str) -> (String, String, String) {
        let ep = self.cfg.endpoint.trim_end_matches('/');
        let host = ep
            .split_once("://")
            .map(|(_, h)| h)
            .unwrap_or(ep)
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
        let clean_key = key.trim_start_matches('/');
        let canonical_uri = format!("/{}/{}", self.cfg.bucket, clean_key);
        let full_url = format!("{ep}{canonical_uri}");
        (full_url, host, canonical_uri)
    }

    fn sign_headers(
        &self,
        method: &str,
        host: &str,
        canonical_uri: &str,
        canonical_query: &str,
        payload_hash: &str,
    ) -> (String, String) {
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_req = format!(
            "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );

        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.cfg.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            sha256_hex(canonical_req.as_bytes())
        );

        let k_date = hmac_sha256(
            format!("AWS4{}", self.cfg.secret_access_key).as_bytes(),
            date_stamp.as_bytes(),
        );
        let k_region = hmac_sha256(&k_date, self.cfg.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let sig = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}",
            self.cfg.access_key_id
        );
        (amz_date, auth)
    }
}

impl BlobStore for S3CompatibleStore {
    async fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        let (url, host, uri) = self.object_url(key);
        let payload_hash = sha256_hex(data);
        let (amz_date, auth) = self.sign_headers("PUT", &host, &uri, "", &payload_hash);
        let resp = self
            .http
            .put(&url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("Authorization", auth)
            .body(data.to_vec())
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("S3 PUT {key} failed ({status}): {text}");
        }
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let (url, host, uri) = self.object_url(key);
        let payload_hash = sha256_hex(b"");
        let (amz_date, auth) = self.sign_headers("GET", &host, &uri, "", &payload_hash);
        let resp = self
            .http
            .get(&url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("Authorization", auth)
            .send()
            .await?;
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            bail!("S3 GET {key} failed ({})", resp.status());
        }
        Ok(Some(resp.bytes().await?.to_vec()))
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        let (url, host, uri) = self.object_url(key);
        let payload_hash = sha256_hex(b"");
        let (amz_date, auth) = self.sign_headers("HEAD", &host, &uri, "", &payload_hash);
        let resp = self
            .http
            .head(&url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("Authorization", auth)
            .send()
            .await?;
        Ok(resp.status().is_success())
    }

    async fn list_prefix(&self, prefix: &str) -> Result<Vec<String>> {
        let ep = self.cfg.endpoint.trim_end_matches('/');
        let host = ep
            .split_once("://")
            .map(|(_, h)| h)
            .unwrap_or(ep)
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
        let uri = format!("/{}", self.cfg.bucket);
        let encoded_prefix = aws_uri_encode(prefix);
        let payload_hash = sha256_hex(b"");

        let mut all_keys = Vec::new();
        let mut continuation_token: Option<String> = None;

        for _ in 0..1000 {
            // Canonical query parameters MUST be sorted lexicographically by parameter name:
            // `continuation-token` < `list-type` < `prefix`.
            let query = match &continuation_token {
                Some(tok) => format!(
                    "continuation-token={}&list-type=2&prefix={encoded_prefix}",
                    aws_uri_encode(tok)
                ),
                None => format!("list-type=2&prefix={encoded_prefix}"),
            };
            let url = format!("{ep}{uri}?{query}");
            let (amz_date, auth) = self.sign_headers("GET", &host, &uri, &query, &payload_hash);
            let resp = self
                .http
                .get(&url)
                .header("x-amz-date", amz_date)
                .header("x-amz-content-sha256", &payload_hash)
                .header("Authorization", auth)
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("S3 LIST failed ({})", resp.status());
            }
            let xml = resp.text().await?;
            all_keys.extend(extract_s3_keys_from_xml(&xml));
            if xml.contains("<IsTruncated>true</IsTruncated>") {
                continuation_token = extract_xml_tag(&xml, "NextContinuationToken");
                if continuation_token.is_none() {
                    break;
                }
            } else {
                break;
            }
        }
        Ok(all_keys)
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(msg);
    mac.finalize().into_bytes().to_vec()
}

fn aws_uri_encode(input: &str) -> String {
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

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let after = &xml[start..];
    let end = after.find(&close)?;
    Some(xml_unescape(&after[..end]))
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn extract_s3_keys_from_xml(xml: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Key>") {
        let after = &rest[start + 5..];
        let Some(end) = after.find("</Key>") else {
            break;
        };
        keys.push(xml_unescape(&after[..end]));
        rest = &after[end + 6..];
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_paginated_s3_list_xml_and_encodes_tokens() {
        let xml = r#"<ListBucketResult><IsTruncated>true</IsTruncated><Contents><Key>deltas/1_2.zrv1</Key></Contents><Contents><Key>deltas/2_3.zrv1</Key></Contents><NextContinuationToken>abc+123/==</NextContinuationToken></ListBucketResult>"#;
        let keys = extract_s3_keys_from_xml(xml);
        assert_eq!(keys, vec!["deltas/1_2.zrv1", "deltas/2_3.zrv1"]);
        let tok = extract_xml_tag(xml, "NextContinuationToken").expect("token");
        assert_eq!(tok, "abc+123/==");
        assert_eq!(aws_uri_encode(&tok), "abc%2B123%2F%3D%3D");
    }
}
