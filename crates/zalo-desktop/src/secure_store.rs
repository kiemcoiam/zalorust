//! OS-protected session and credential storage.
//!
//! - On Windows: encrypts `session.dat` and S3 secret keys with **Windows DPAPI**
//!   (`CryptProtectData` / `CryptUnprotectData`, Current User scope, app entropy).
//!   Automatically migrates & shreds any legacy plain-text `session.json`.
//! - On Unix/VPS (`--daemon`): writes `session.dat` with restrictive `0600` permissions.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use zalo_proto::Session;
use zeroize::{Zeroize, Zeroizing};

const SESSION_MAGIC: &[u8; 5] = b"ZRDP\x01";
const SESSION_ENTROPY: &[u8] = b"ZaloRust-Session-DPAPI-v1";
const SECRET_ENTROPY: &[u8] = b"ZaloRust-ConfigSecret-DPAPI-v1";
const DPAPI_STR_PREFIX: &str = "dpapi:";

pub fn session_dat_path(data_dir: &Path) -> PathBuf {
    data_dir.join("session.dat")
}

pub fn legacy_session_json_path(data_dir: &Path) -> PathBuf {
    data_dir.join("session.json")
}

/// Seal raw bytes using Windows DPAPI (Current User scope) with application entropy.
#[cfg(target_os = "windows")]
pub fn seal_bytes(plain: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    use std::ptr;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    use windows_sys::Win32::Foundation::LocalFree;

    let data_in = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plain.len())?,
        pbData: plain.as_ptr() as *mut u8,
    };
    let ent = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(entropy.len())?,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut data_out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };

    // SAFETY: All pointers are valid for the duration of the synchronous Win32 call;
    // output buffer allocated by DPAPI is copied and freed via LocalFree.
    let ok = unsafe {
        CryptProtectData(
            &data_in,
            ptr::null(),
            &ent,
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };
    if ok == 0 {
        bail!(
            "Windows DPAPI CryptProtectData failed: {}",
            std::io::Error::last_os_error()
        );
    }

    let out = unsafe {
        let slice = std::slice::from_raw_parts(data_out.pbData, data_out.cbData as usize);
        let vec = slice.to_vec();
        LocalFree(data_out.pbData as *mut _);
        vec
    };
    Ok(out)
}

/// Unseal Windows DPAPI bytes into a zeroizing buffer (zeroing the Win32 buffer before `LocalFree`).
#[cfg(target_os = "windows")]
pub fn unseal_bytes(cipher: &[u8], entropy: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    use std::ptr;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    use windows_sys::Win32::Foundation::LocalFree;

    let data_in = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(cipher.len())?,
        pbData: cipher.as_ptr() as *mut u8,
    };
    let ent = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(entropy.len())?,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut data_out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };

    // SAFETY: All pointers are valid for the duration of the call; output buffer is
    // copied into Zeroizing<Vec<u8>>, wiped in place, and freed via LocalFree.
    let ok = unsafe {
        CryptUnprotectData(
            &data_in,
            ptr::null_mut(),
            &ent,
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };
    if ok == 0 {
        bail!(
            "Windows DPAPI CryptUnprotectData failed: {}",
            std::io::Error::last_os_error()
        );
    }

    let plain = unsafe {
        let slice = std::slice::from_raw_parts_mut(data_out.pbData, data_out.cbData as usize);
        let copied = Zeroizing::new(slice.to_vec());
        slice.zeroize();
        LocalFree(data_out.pbData as *mut _);
        copied
    };
    Ok(plain)
}

#[cfg(not(target_os = "windows"))]
pub fn seal_bytes(plain: &[u8], _entropy: &[u8]) -> Result<Vec<u8>> {
    Ok(plain.to_vec())
}

#[cfg(not(target_os = "windows"))]
pub fn unseal_bytes(cipher: &[u8], _entropy: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    Ok(Zeroizing::new(cipher.to_vec()))
}

/// Protect a secret string (such as an S3 `secret_access_key`) before writing `config.toml`.
pub fn seal_secret_string(plain: &str) -> Result<String> {
    if plain.is_empty() {
        return Ok(String::new());
    }
    if plain.starts_with(DPAPI_STR_PREFIX) {
        return Ok(plain.to_string());
    }
    #[cfg(target_os = "windows")]
    {
        let sealed = seal_bytes(plain.as_bytes(), SECRET_ENTROPY)?;
        Ok(format!("{DPAPI_STR_PREFIX}{}", B64.encode(sealed)))
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(plain.to_string())
    }
}

/// Unseal a secret string loaded from `config.toml`.
pub fn unseal_secret_string(stored: &str) -> Result<String> {
    if stored.is_empty() {
        return Ok(String::new());
    }
    if let Some(b64) = stored.strip_prefix(DPAPI_STR_PREFIX) {
        let raw = B64.decode(b64.trim())?;
        let plain = unseal_bytes(&raw, SECRET_ENTROPY)?;
        return Ok(String::from_utf8(plain.to_vec())?);
    }
    Ok(stored.to_string())
}

/// Persist `Session` atomically into DPAPI-encrypted `session.dat` and shred any legacy `session.json`.
pub fn save_session_secure(session: &Session, data_dir: &Path) -> Result<()> {
    fs::create_dir_all(data_dir)?;
    let plain = session.to_saved_bytes()?;
    let sealed = seal_bytes(&plain, SESSION_ENTROPY)?;

    let mut payload = Vec::with_capacity(SESSION_MAGIC.len() + sealed.len());
    payload.extend_from_slice(SESSION_MAGIC);
    payload.extend_from_slice(&sealed);

    let target = session_dat_path(data_dir);
    let tmp = data_dir.join("session.dat.tmp");
    fs::write(&tmp, &payload)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, &target)?;

    // Ensure no legacy plain-text session.json remains on disk
    let legacy = legacy_session_json_path(data_dir);
    if legacy.exists() {
        shred_file(&legacy);
    }
    Ok(())
}

/// Load `Session` from DPAPI-encrypted `session.dat`.
/// Automatically migrates and shreds legacy `session.json` if encountered.
pub fn load_session_secure(session: &mut Session, data_dir: &Path) -> Result<bool> {
    let dat = session_dat_path(data_dir);
    if dat.exists() {
        let raw = fs::read(&dat)?;
        if raw.len() <= SESSION_MAGIC.len() || &raw[..SESSION_MAGIC.len()] != SESSION_MAGIC {
            bail!("Invalid session.dat header");
        }
        let plain = unseal_bytes(&raw[SESSION_MAGIC.len()..], SESSION_ENTROPY)?;
        session.from_saved_bytes(&plain)?;
        return Ok(true);
    }

    let legacy = legacy_session_json_path(data_dir);
    if legacy.exists() {
        session.load_from_path(&legacy)?;
        if session.is_logged_in() {
            let _ = save_session_secure(session, data_dir);
        }
        return Ok(true);
    }

    Ok(false)
}

/// Securely wipe and delete saved session files on logout.
pub fn delete_session_secure(data_dir: &Path) {
    shred_file(&session_dat_path(data_dir));
    shred_file(&legacy_session_json_path(data_dir));
}

fn shred_file(path: &Path) {
    if !path.exists() {
        return;
    }
    if let Ok(meta) = fs::metadata(path) {
        let len = meta.len().min(1024 * 1024) as usize;
        let _ = fs::write(path, vec![0u8; len]);
    }
    let _ = fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dpapi_seals_session_and_migrates_legacy_json() {
        let dir = std::env::temp_dir().join(format!("zalorust_dpapi_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let mut sess = Session::new().expect("session");
        sess.apply_login_config(&json!({
            "uid": "778899",
            "zpw_enk": "0123456789abcdef0123456789abcdef",
            "zpw_sek": "TOP_SECRET_ZPW_SEK_TOKEN",
            "display_name": "DPAPI Test User"
        }));

        // Simulate legacy Phase 1 plain-text session.json
        let legacy_path = legacy_session_json_path(&dir);
        sess.save_to_path(&legacy_path).expect("save legacy");
        assert!(legacy_path.exists());

        // Loading must auto-migrate to session.dat and delete session.json
        let mut restored = Session::new().expect("restored");
        assert!(load_session_secure(&mut restored, &dir).expect("load"));
        assert!(!legacy_path.exists());
        assert!(session_dat_path(&dir).exists());
        assert_eq!(
            restored.effective_zpw_sek().as_deref(),
            Some("TOP_SECRET_ZPW_SEK_TOKEN")
        );

        #[cfg(target_os = "windows")]
        {
            let on_disk = fs::read(session_dat_path(&dir)).expect("read dat");
            let needle = b"TOP_SECRET_ZPW_SEK_TOKEN";
            assert!(
                !on_disk.windows(needle.len()).any(|w| w == needle),
                "session.dat must never store zpw_sek in plain text!"
            );
        }

        // Secret string DPAPI roundtrip
        let sealed = seal_secret_string("my-r2-secret-key").expect("seal str");
        #[cfg(target_os = "windows")]
        assert!(sealed.starts_with(DPAPI_STR_PREFIX));
        assert_eq!(
            unseal_secret_string(&sealed).expect("unseal str"),
            "my-r2-secret-key"
        );

        delete_session_secure(&dir);
        assert!(!session_dat_path(&dir).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
