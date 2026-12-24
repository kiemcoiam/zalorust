//! Client-side End-to-End Encryption (Argon2id key derivation + XChaCha20-Poly1305).

use anyhow::{anyhow, bail, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use zeroize::{Zeroize, ZeroizeOnDrop};

const MAGIC: &[u8; 4] = b"ZRV1";

/// 256-bit vault encryption key, automatically zeroized when dropped.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct VaultKey {
    key: [u8; 32],
}

impl VaultKey {
    /// Derive a 256-bit key from user passphrase + 16-byte salt using Argon2id.
    pub fn derive_from_passphrase(passphrase: &str, salt: &[u8]) -> Result<Self> {
        let params = Params::new(19 * 1024, 2, 1, Some(32))
            .map_err(|e| anyhow!("Argon2 params error: {e}"))?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut key = [0u8; 32];
        argon2
            .hash_password_into(passphrase.as_bytes(), salt, &mut key)
            .map_err(|e| anyhow!("Argon2id derive failed: {e}"))?;
        Ok(Self { key })
    }

    pub fn from_raw(key: [u8; 32]) -> Self {
        Self { key }
    }

    /// Format: `MAGIC(4) | XNonce(24) | XChaCha20-Poly1305 ciphertext+tag`.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        let mut nonce_bytes = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = XNonce::from_slice(&nonce_bytes);
        let ct = cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| anyhow!("E2EE encrypt failed: {e}"))?;
        let mut out = Vec::with_capacity(4 + 24 + ct.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>> {
        if blob.len() < 4 + 24 + 16 || &blob[..4] != MAGIC {
            bail!("Invalid E2EE vault blob header");
        }
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        let nonce = XNonce::from_slice(&blob[4..28]);
        let pt = cipher
            .decrypt(nonce, &blob[28..])
            .map_err(|_| anyhow!("E2EE decrypt failed (wrong passphrase or corrupted blob)"))?;
        Ok(pt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e2ee_roundtrip_and_wrong_key_rejected() {
        let k1 = VaultKey::derive_from_passphrase("mat-khau-rieng-cua-toi", b"zalorust-salt-01")
            .expect("derive");
        let k2 = VaultKey::derive_from_passphrase("sai-mat-khau", b"zalorust-salt-01")
            .expect("derive 2");

        let msg = b"Lich su tin nhan & anh Zalo 60GB duoc ma hoa E2EE";
        let sealed = k1.encrypt(msg).expect("encrypt");
        assert_ne!(&sealed[28..], msg);
        assert_eq!(k1.decrypt(&sealed).expect("decrypt"), msg);
        assert!(k2.decrypt(&sealed).is_err());
    }
}
