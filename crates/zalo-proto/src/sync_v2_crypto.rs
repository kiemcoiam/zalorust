//! Pure-Rust Zalo Phone Sync V2 cryptography (`Curve25519`, Signal XEdDSA verification,
//! PCG32 + ChaCha20 AAD expansion, `MetadataProto` decryption, `MessageCipher` AEAD,
//! `SessionProto` serialization, and length-prefixed Sync V2 framing).
//!
//! Zero WASM, zero UI/Win32 dependencies — 100% reusable across Desktop, VPS, and `zalo-ffi`.

use std::fmt;

use anyhow::{anyhow, bail, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chacha20::cipher::{KeyIvInit as _, StreamCipher as _};
use chacha20::ChaCha20;
use chacha20poly1305::aead::{Aead as _, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit as _};
use curve25519_dalek::{
    edwards::{CompressedEdwardsY, EdwardsPoint},
    montgomery::MontgomeryPoint,
    scalar::Scalar,
};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::{Digest as _, Sha256, Sha512};
use subtle::ConstantTimeEq as _;
use zeroize::{Zeroize as _, ZeroizeOnDrop, Zeroizing};

const SIGNAL_KEY_PREFIX: u8 = 0x05;
const SSK_TOTAL_LEN: usize = 125;
const SSK_VERSION_SUPPORTED: u8 = 0x01;
const SSK_AEAD_AAD: &[u8] = b"\x01ZaloTrustedSync";
const SESSION_KEY_HKDF_INFO: &[u8] = b"ZaloSyncKey";
const MESSAGE_KEY_HKDF_INFO: &[u8] = b"ZaloSyncMsgSecure";

/// Curve25519 keypair using Zalo/Signal `0x05`-prefixed 33-byte Montgomery public key format.
#[derive(Clone, PartialEq, Eq)]
pub struct SyncCurveKeyPair {
    pub pub_key_33: [u8; 33],
    pub priv_key_32: [u8; 32],
}

impl Drop for SyncCurveKeyPair {
    fn drop(&mut self) {
        self.priv_key_32.zeroize();
    }
}

impl ZeroizeOnDrop for SyncCurveKeyPair {}

impl fmt::Debug for SyncCurveKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncCurveKeyPair")
            .field("pub_key_b64", &B64.encode(self.pub_key_33))
            .field("priv_key_32", &"[REDACTED]")
            .finish()
    }
}

impl SyncCurveKeyPair {
    pub fn generate() -> Self {
        let mut raw = Zeroizing::new([0_u8; 32]);
        rand::thread_rng().fill_bytes(&mut *raw);
        Self::from_private_bytes(*raw)
    }

    pub fn from_private_bytes(mut raw: [u8; 32]) -> Self {
        raw[0] &= 248;
        raw[31] = (raw[31] & 63) | 64;
        let mont = MontgomeryPoint::mul_base_clamped(raw);
        let mut pub_key_33 = [0_u8; 33];
        pub_key_33[0] = SIGNAL_KEY_PREFIX;
        pub_key_33[1..33].copy_from_slice(&mont.to_bytes());
        Self {
            pub_key_33,
            priv_key_32: raw,
        }
    }

    pub fn from_private_base64(priv_b64: &str) -> Result<Self> {
        let bytes = B64.decode(priv_b64.trim())?;
        let raw: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow!("invalid Curve25519 private key length"))?;
        Ok(Self::from_private_bytes(raw))
    }

    pub fn private_key_base64(&self) -> String {
        B64.encode(self.priv_key_32)
    }

    pub fn public_key_base64(&self) -> String {
        B64.encode(self.pub_key_33)
    }
}

/// Decrypted Sync V2 session material returned by `decrypt_metadata_cipher_with_sender`.
#[derive(Clone, PartialEq, Eq)]
pub struct Sync2SessionRecord {
    pub session_id: [u8; 32],
    pub session_key: [u8; 32],
    pub session_aad: u64,
}

impl Drop for Sync2SessionRecord {
    fn drop(&mut self) {
        self.session_key.zeroize();
    }
}

impl ZeroizeOnDrop for Sync2SessionRecord {}

impl fmt::Debug for Sync2SessionRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sync2SessionRecord")
            .field("session_id_b64", &B64.encode(self.session_id))
            .field("session_key", &"[REDACTED]")
            .field("session_aad", &self.session_aad)
            .finish()
    }
}

pub fn strip_curve_type_prefix(key: &[u8]) -> Result<[u8; 32]> {
    if key.len() == 33 && key[0] == SIGNAL_KEY_PREFIX {
        key[1..33]
            .try_into()
            .map_err(|_| anyhow!("invalid 33-byte curve key"))
    } else if key.len() == 32 {
        key.try_into()
            .map_err(|_| anyhow!("invalid 32-byte curve key"))
    } else {
        bail!("unexpected Curve25519 public key length: {}", key.len())
    }
}

pub fn compute_session_id(
    sender_ik: &[u8],
    receiver_ik: &[u8],
    receiver_ek: &[u8],
) -> Result<[u8; 32]> {
    let s_ik = strip_curve_type_prefix(sender_ik)?;
    let r_ik = strip_curve_type_prefix(receiver_ik)?;
    let r_ek = strip_curve_type_prefix(receiver_ek)?;
    let mut hasher = Sha256::new();
    hasher.update(s_ik);
    hasher.update(r_ik);
    hasher.update(r_ek);
    Ok(hasher.finalize().into())
}

/// Verify a 64-byte Signal XEdDSA signature against a Curve25519 Montgomery public key.
pub fn curve25519_verify(public_key: &[u8], message: &[u8], signature: &[u8]) -> Result<()> {
    if signature.len() != 64 {
        bail!("invalid XEdDSA signature length: {}", signature.len());
    }
    let pub_u = strip_curve_type_prefix(public_key)?;
    let sign_bit = (signature[63] >> 7) & 1;

    let Some(a_point) = MontgomeryPoint(pub_u).to_edwards(sign_bit) else {
        bail!("invalid XEdDSA signature: Montgomery-to-Edwards conversion failed");
    };
    if a_point.is_small_order() {
        bail!("invalid XEdDSA public key: small-order point");
    }
    let a_bytes = a_point.compress().to_bytes();

    let mut r_bytes = [0_u8; 32];
    r_bytes.copy_from_slice(&signature[0..32]);
    let Some(r_point) = CompressedEdwardsY(r_bytes).decompress() else {
        bail!("invalid XEdDSA signature: R point decompression failed");
    };
    if r_point.is_small_order() {
        bail!("invalid XEdDSA signature: small-order R point");
    }

    let mut s_bytes = [0_u8; 32];
    s_bytes.copy_from_slice(&signature[32..64]);
    s_bytes[31] &= 0x7f;
    let s_opt = Scalar::from_canonical_bytes(s_bytes);
    if bool::from(s_opt.is_none()) {
        bail!("invalid XEdDSA signature: non-canonical scalar");
    }
    let s_scalar = s_opt.unwrap_or(Scalar::ZERO);

    let mut h_hasher = Sha512::new();
    h_hasher.update(r_bytes);
    h_hasher.update(a_bytes);
    h_hasher.update(message);
    let h_digest: [u8; 64] = h_hasher.finalize().into();
    let h_scalar = Scalar::from_bytes_mod_order_wide(&h_digest);

    let lhs = EdwardsPoint::mul_base(&s_scalar);
    let rhs = r_point + a_point * h_scalar;
    if bool::from(
        lhs.compress()
            .to_bytes()
            .ct_eq(&rhs.compress().to_bytes()),
    ) {
        Ok(())
    } else {
        bail!("invalid XEdDSA signature")
    }
}

/// Derive `(aad1[8], aad2[8])` via PCG32 seed expansion + ChaCha20 keystream block 0.
pub fn derive_chacha_aad_pair(session_aad: u64) -> ([u8; 8], [u8; 8]) {
    const PCG_MULT: u64 = 6_364_136_223_846_793_005;
    const PCG_INC: u64 = 11_634_580_027_462_260_723;
    let mut state = session_aad;
    let mut seed = [0_u8; 32];
    for idx in 0..8 {
        state = state.wrapping_mul(PCG_MULT).wrapping_add(PCG_INC);
        let xorshifted =
            u32::try_from((((state >> 18) ^ state) >> 27) & u64::from(u32::MAX)).unwrap_or(0);
        let rot = u32::try_from(state >> 59).unwrap_or(0);
        let word = xorshifted.rotate_right(rot);
        let offset = idx * 4;
        seed[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
    }
    let nonce = [0_u8; 12];
    let mut cipher = ChaCha20::new(&seed.into(), &nonce.into());
    let mut block0 = [0_u8; 16];
    cipher.apply_keystream(&mut block0);
    let mut aad1 = [0_u8; 8];
    let mut aad2 = [0_u8; 8];
    aad1.copy_from_slice(&block0[0..8]);
    aad2.copy_from_slice(&block0[8..16]);
    (aad1, aad2)
}

struct ParsedMetadataProto<'a> {
    session_id: &'a [u8],
    ssk: &'a [u8],
    signature: &'a [u8],
    identity_key: &'a [u8],
    encrypted_data: &'a [u8],
    version: u32,
    session_aad: u64,
}

fn parse_metadata_proto(bytes: &[u8]) -> Result<ParsedMetadataProto<'_>> {
    let mut pos = 0_usize;
    let mut session_id: Option<&[u8]> = None;
    let mut ssk: Option<&[u8]> = None;
    let mut signature: Option<&[u8]> = None;
    let mut identity_key: Option<&[u8]> = None;
    let mut encrypted_data: Option<&[u8]> = None;
    let mut version: Option<u32> = None;
    let mut session_aad: Option<u64> = None;

    while pos < bytes.len() {
        let tag = read_varint(bytes, &mut pos)?;
        let field = tag >> 3;
        let wire = tag & 7;
        match (field, wire) {
            (1, 2) => session_id = Some(read_len_delimited(bytes, &mut pos)?),
            (2, 2) => ssk = Some(read_len_delimited(bytes, &mut pos)?),
            (3, 2) => signature = Some(read_len_delimited(bytes, &mut pos)?),
            (4, 2) => identity_key = Some(read_len_delimited(bytes, &mut pos)?),
            (5, 2) => encrypted_data = Some(read_len_delimited(bytes, &mut pos)?),
            (6, 0) => {
                version = Some(
                    u32::try_from(read_varint(bytes, &mut pos)?)
                        .map_err(|_| anyhow!("MetadataCipher version overflow"))?,
                );
            }
            (7, 0) => session_aad = Some(read_varint(bytes, &mut pos)?),
            _ => skip_unknown_field(bytes, wire, &mut pos)?,
        }
    }

    Ok(ParsedMetadataProto {
        session_id: session_id.ok_or_else(|| anyhow!("MetadataCipher missing session_id"))?,
        ssk: ssk.ok_or_else(|| anyhow!("MetadataCipher missing ssk"))?,
        signature: signature.ok_or_else(|| anyhow!("MetadataCipher missing signature"))?,
        identity_key: identity_key
            .ok_or_else(|| anyhow!("MetadataCipher missing identity_key"))?,
        encrypted_data: encrypted_data
            .ok_or_else(|| anyhow!("MetadataCipher missing encrypted_data"))?,
        version: version.ok_or_else(|| anyhow!("MetadataCipher missing version"))?,
        session_aad: session_aad
            .ok_or_else(|| anyhow!("MetadataCipher missing session_aad"))?,
    })
}

/// Decrypt a Sync V2 `MetadataProto` frame (`batchType == 2`), returning
/// `(Sync2SessionRecord, embedded_plaintext, sender_identity_key)`.
pub fn decrypt_metadata_cipher_with_sender(
    metadata_bytes: &[u8],
    receiver_ik: &SyncCurveKeyPair,
    receiver_ek: &SyncCurveKeyPair,
) -> Result<(Sync2SessionRecord, Vec<u8>, Vec<u8>)> {
    let mp = parse_metadata_proto(metadata_bytes)?;
    if mp.version != u32::from(SSK_VERSION_SUPPORTED) {
        bail!("unsupported MetadataCipher version: {}", mp.version);
    }
    if mp.ssk.len() != SSK_TOTAL_LEN {
        bail!(
            "unexpected ssk length {} (expected {SSK_TOTAL_LEN})",
            mp.ssk.len()
        );
    }
    if mp.ssk[32] != SSK_VERSION_SUPPORTED {
        bail!("unsupported ssk version byte: {}", mp.ssk[32]);
    }
    if mp.encrypted_data.len() < 12 + 16 {
        bail!("MetadataCipher encrypted_data too short");
    }

    let expected_sid = compute_session_id(
        mp.identity_key,
        &receiver_ik.pub_key_33,
        &receiver_ek.pub_key_33,
    )?;
    if mp.session_id.len() != 32 || !bool::from(mp.session_id.ct_eq(&expected_sid)) {
        bail!("MetadataCipher session_id mismatch");
    }

    let mut signed_msg = Vec::with_capacity(2 + 8 + SSK_TOTAL_LEN);
    signed_msg.extend_from_slice(&[0x06, 0x03]);
    signed_msg.extend_from_slice(&mp.session_aad.to_le_bytes());
    signed_msg.extend_from_slice(mp.ssk);
    curve25519_verify(mp.identity_key, &signed_msg, mp.signature)
        .map_err(|err| anyhow!("XEdDSA metadata signature verification failed: {err}"))?;

    let (aad1, aad2) = derive_chacha_aad_pair(mp.session_aad);

    let sender_ik_32 = strip_curve_type_prefix(mp.identity_key)?;
    let sender_ik_mont = MontgomeryPoint(sender_ik_32);
    let mut ephem_bytes = [0_u8; 32];
    ephem_bytes.copy_from_slice(&mp.ssk[33..65]);
    let ephem_mont = MontgomeryPoint(ephem_bytes);

    let dh1 = Zeroizing::new(
        sender_ik_mont
            .mul_clamped(receiver_ek.priv_key_32)
            .to_bytes(),
    );
    let dh2 = Zeroizing::new(
        sender_ik_mont
            .mul_clamped(receiver_ik.priv_key_32)
            .to_bytes(),
    );
    let dh3 = Zeroizing::new(ephem_mont.mul_clamped(receiver_ek.priv_key_32).to_bytes());
    let zero_dh = [0_u8; 32];
    if bool::from(dh1.ct_eq(&zero_dh) | dh2.ct_eq(&zero_dh) | dh3.ct_eq(&zero_dh)) {
        bail!("invalid MetadataProto: low-order sender or ephemeral public key");
    }

    let mut ikm_hasher = Sha256::new();
    ikm_hasher.update(*dh1);
    ikm_hasher.update(*dh2);
    ikm_hasher.update(*dh3);
    let ikm = Zeroizing::new(<[u8; 32]>::from(ikm_hasher.finalize()));

    let r_ik_32 = strip_curve_type_prefix(&receiver_ik.pub_key_33)?;
    let r_ek_32 = strip_curve_type_prefix(&receiver_ek.pub_key_33)?;
    let mut info = Vec::with_capacity(137);
    info.push(0x01);
    info.extend_from_slice(&sender_ik_32);
    info.extend_from_slice(&r_ik_32);
    info.extend_from_slice(&r_ek_32);
    info.extend_from_slice(&ephem_bytes);
    info.extend_from_slice(&aad1);

    let zero_salt = [0_u8; 32];
    let hkdf_ssk = Hkdf::<Sha256>::new(Some(&zero_salt), &*ikm);
    let mut ssk_key = Zeroizing::new([0_u8; 32]);
    hkdf_ssk
        .expand(&info, &mut *ssk_key)
        .map_err(|_| anyhow!("HKDF expand failed for ssk_key"))?;

    let ssk_cipher = ChaCha20Poly1305::new((&*ssk_key).into());
    let session_seed = Zeroizing::new(
        ssk_cipher
            .decrypt(
                (&mp.ssk[65..77]).into(),
                Payload {
                    msg: &mp.ssk[77..125],
                    aad: SSK_AEAD_AAD,
                },
            )
            .map_err(|_| anyhow!("MetadataCipher ssk AEAD decrypt failed"))?,
    );

    let meta_salt = &mp.ssk[0..32];
    let hkdf_sess = Hkdf::<Sha256>::new(Some(meta_salt), &session_seed);
    let mut session_key = [0_u8; 32];
    hkdf_sess
        .expand(SESSION_KEY_HKDF_INFO, &mut session_key)
        .map_err(|_| anyhow!("HKDF expand failed for session_key"))?;

    let mut enc_aad = Vec::with_capacity(32 + 8 + 1);
    enc_aad.extend_from_slice(&expected_sid);
    enc_aad.extend_from_slice(&aad2);
    enc_aad.push(0x01);

    let sess_cipher = ChaCha20Poly1305::new((&session_key).into());
    let plaintext = sess_cipher
        .decrypt(
            (&mp.encrypted_data[0..12]).into(),
            Payload {
                msg: &mp.encrypted_data[12..],
                aad: &enc_aad,
            },
        )
        .map_err(|_| {
            session_key.zeroize();
            anyhow!("MetadataCipher data AEAD decrypt failed")
        })?;

    let record = Sync2SessionRecord {
        session_id: expected_sid,
        session_key,
        session_aad: mp.session_aad,
    };
    Ok((record, plaintext, mp.identity_key.to_vec()))
}

/// Decrypt a Sync V2 `Message` frame (`batchType == 1`) under an established session.
pub fn decrypt_message_cipher(
    message_bytes: &[u8],
    session: &Sync2SessionRecord,
) -> Result<Vec<u8>> {
    if message_bytes.len() < 32 + 12 + 16 {
        bail!("MessageCipher frame too short: {} bytes", message_bytes.len());
    }
    let salt = &message_bytes[0..32];
    let nonce = &message_bytes[32..44];
    let ct_and_tag = &message_bytes[44..];

    let hkdf_msg = Hkdf::<Sha256>::new(Some(salt), &session.session_key);
    let mut msg_key = Zeroizing::new([0_u8; 32]);
    hkdf_msg
        .expand(MESSAGE_KEY_HKDF_INFO, &mut *msg_key)
        .map_err(|_| anyhow!("HKDF expand failed for msg_key"))?;

    let mut aad = Vec::with_capacity(32 + 8 + 1 + 32);
    aad.extend_from_slice(&session.session_id);
    aad.extend_from_slice(&session.session_aad.to_le_bytes());
    aad.push(0x01);
    aad.extend_from_slice(salt);

    let cipher = ChaCha20Poly1305::new((&*msg_key).into());
    cipher
        .decrypt(
            nonce.into(),
            Payload {
                msg: ct_and_tag,
                aad: &aad,
            },
        )
        .map_err(|_| anyhow!("MessageCipher AEAD decrypt failed"))
}

/// Encrypt a Sync V2 `Message` frame (used in unit tests and verification).
pub fn encrypt_message_cipher(
    plaintext: &[u8],
    session: &Sync2SessionRecord,
    salt: &[u8; 32],
    nonce: &[u8; 12],
) -> Result<Vec<u8>> {
    let hkdf_msg = Hkdf::<Sha256>::new(Some(salt), &session.session_key);
    let mut msg_key = Zeroizing::new([0_u8; 32]);
    hkdf_msg
        .expand(MESSAGE_KEY_HKDF_INFO, &mut *msg_key)
        .map_err(|_| anyhow!("HKDF expand failed for msg_key"))?;

    let mut aad = Vec::with_capacity(32 + 8 + 1 + 32);
    aad.extend_from_slice(&session.session_id);
    aad.extend_from_slice(&session.session_aad.to_le_bytes());
    aad.push(0x01);
    aad.extend_from_slice(salt);

    let cipher = ChaCha20Poly1305::new((&*msg_key).into());
    let ct = cipher
        .encrypt(
            nonce.into(),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| anyhow!("MessageCipher AEAD encrypt failed"))?;

    let mut out = Vec::with_capacity(32 + 12 + ct.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Split length-prefixed Sync V2 binary blob (`[u32 LE len][frame_bytes]...`).
pub fn split_sync_v2_frames(blob: &[u8]) -> Result<Vec<&[u8]>> {
    let mut frames = Vec::new();
    let mut pos = 0_usize;
    while pos < blob.len() {
        if blob.len() - pos < 4 {
            bail!("truncated Sync V2 frame header");
        }
        let len = u32::from_le_bytes([blob[pos], blob[pos + 1], blob[pos + 2], blob[pos + 3]])
            as usize;
        pos += 4;
        if len == 0 || len > blob.len() - pos {
            bail!("invalid Sync V2 frame length: {len}");
        }
        frames.push(&blob[pos..pos + len]);
        pos += len;
    }
    Ok(frames)
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let mut res = 0_u64;
    let mut shift = 0_u32;
    while *pos < buf.len() {
        let byte = buf[*pos];
        *pos += 1;
        let payload = byte & 0x7F;
        if shift == 63 && payload > 1 {
            bail!("protobuf varint overflow");
        }
        res |= u64::from(payload) << shift;
        if (byte & 0x80) == 0 {
            return Ok(res);
        }
        shift += 7;
        if shift >= 64 {
            bail!("protobuf varint overflow");
        }
    }
    bail!("unexpected EOF in protobuf varint")
}

fn read_len_delimited<'a>(buf: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    let len = usize::try_from(read_varint(buf, pos)?)
        .map_err(|_| anyhow!("protobuf length overflow"))?;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| anyhow!("protobuf slice overflow"))?;
    if end > buf.len() {
        bail!("protobuf slice exceeds buffer");
    }
    let slice = &buf[*pos..end];
    *pos = end;
    Ok(slice)
}

fn skip_unknown_field(buf: &[u8], wire: u64, pos: &mut usize) -> Result<()> {
    match wire {
        0 => {
            let _ = read_varint(buf, pos)?;
            Ok(())
        }
        1 => {
            *pos = pos
                .checked_add(8)
                .filter(|p| *p <= buf.len())
                .ok_or_else(|| anyhow!("protobuf fixed64 OOB"))?;
            Ok(())
        }
        2 => {
            let _ = read_len_delimited(buf, pos)?;
            Ok(())
        }
        5 => {
            *pos = pos
                .checked_add(4)
                .filter(|p| *p <= buf.len())
                .ok_or_else(|| anyhow!("protobuf fixed32 OOB"))?;
            Ok(())
        }
        other => bail!("unsupported protobuf wire type {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keypair_and_message_cipher_roundtrip() {
        let kp = SyncCurveKeyPair::generate();
        assert_eq!(kp.pub_key_33[0], 0x05);
        let restored = SyncCurveKeyPair::from_private_base64(&kp.private_key_base64()).unwrap();
        assert_eq!(kp.pub_key_33, restored.pub_key_33);

        let sess = Sync2SessionRecord {
            session_id: [0x11; 32],
            session_key: [0x22; 32],
            session_aad: 42,
        };
        let salt = [0x33; 32];
        let nonce = [0x44; 12];
        let pt = b"Lich su tin nhan dong bo tu iPhone Sync V2";
        let ct = encrypt_message_cipher(pt, &sess, &salt, &nonce).unwrap();
        let dec = decrypt_message_cipher(&ct, &sess).unwrap();
        assert_eq!(dec, pt);

        // Framed blob split
        let mut blob = Vec::new();
        blob.extend_from_slice(&(ct.len() as u32).to_le_bytes());
        blob.extend_from_slice(&ct);
        let frames = split_sync_v2_frames(&blob).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], ct.as_slice());
    }

    #[test]
    fn chacha_aad_pair_is_deterministic() {
        let (a1, a2) = derive_chacha_aad_pair(123456789);
        assert_eq!(derive_chacha_aad_pair(123456789), (a1, a2));
        assert_ne!(a1, a2);
    }
}
