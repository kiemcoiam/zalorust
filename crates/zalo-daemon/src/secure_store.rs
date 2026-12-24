//! Compatible OS-protected session & secret reader/writer shared with `zalo-desktop`.
//!
//! - On Windows: uses Windows DPAPI so `zalorust-daemon.exe` can share the exact same
//!   `session.dat` and `config.toml` as `zalo-desktop.exe`.
//! - On Unix/Linux VPS: writes `session.dat` with `0600` permissions (zero Windows deps).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use zalo_proto::Session;
use zeroize::Zeroizing;

const SESSION_MAGIC: &[u8; 5] = b"ZRDP\x01";
const SESSION_ENTROPY: &[u8] = b"ZaloRust-Session-DPAPI-v1";
const SECRET_ENTROPY: &[u8] = b"ZaloRust-ConfigSecret-DPAPI-v1";
const DPAPI_STR_PREFIX: &str = "dpapi:";

pub fn session_dat_path(data_dir: &Path) -> PathBuf {
    data_dir.join("session.dat")
}

#[cfg(target_os = "windows")]
fn seal_bytes(plain: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    use std::ptr;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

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

#[cfg(target_os = "windows")]
fn unseal_bytes(cipher: &[u8], entropy: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    use std::ptr;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    use zeroize::Zeroize;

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
fn seal_bytes(plain: &[u8], _entropy: &[u8]) -> Result<Vec<u8>> {
    Ok(plain.to_vec())
}

#[cfg(not(target_os = "windows"))]
fn unseal_bytes(cipher: &[u8], _entropy: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    Ok(Zeroizing::new(cipher.to_vec()))
}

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
    Ok(())
}

pub fn load_session_secure(session: &mut Session, data_dir: &Path) -> Result<bool> {
    let dat = session_dat_path(data_dir);
    if !dat.exists() {
        return Ok(false);
    }
    let raw = fs::read(&dat)?;
    if raw.len() <= SESSION_MAGIC.len() || &raw[..SESSION_MAGIC.len()] != SESSION_MAGIC {
        bail!("Invalid session.dat header");
    }
    let plain = unseal_bytes(&raw[SESSION_MAGIC.len()..], SESSION_ENTROPY)?;
    session.from_saved_bytes(&plain)?;
    Ok(true)
}
