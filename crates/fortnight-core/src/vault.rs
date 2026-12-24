//! The encrypted API key file, `fortnight-data/llm-key`. Owner: agent C.
//!
//! Argon2id (per-file random salt) stretches the password into a 256-bit
//! key; XChaCha20-Poly1305 seals the API key under a random nonce. The file
//! holds a format version, the Argon2 parameters, the salt, the nonce, the
//! host the key belongs to and the ciphertext; everything before the
//! ciphertext is authenticated (AEAD associated data), so tampering fails
//! the unlock. The host is readable without the password ([`host`]). Writes
//! are atomic (temp file + rename). See PLAN.md section 3.3.
//!
//! # File layout (format version 2)
//!
//! | Offset | Size | Field                                         |
//! |-------:|-----:|-----------------------------------------------|
//! |      0 |    5 | magic `FNKEY`                                 |
//! |      5 |    1 | format version, `2`                           |
//! |      6 |    4 | Argon2id `m_cost` in KiB, u32 little-endian   |
//! |     10 |    4 | Argon2id `t_cost` (iterations), u32 LE        |
//! |     14 |    4 | Argon2id `p_cost` (lanes), u32 LE             |
//! |     18 |   16 | random salt                                   |
//! |     34 |   24 | random XChaCha20 nonce                        |
//! |     58 |    2 | length `h` of the host, u16 LE (0: not known) |
//! |     60 |    h | the host in UTF-8 (`api_key::host_of`)        |
//! |   60+h |  n+16| ciphertext of the UTF-8 API key, with the tag |
//!
//! Bytes `0..60+h` are the AEAD associated data. Version 1 has no host: its
//! ciphertext starts at 58. It still opens, with an unknown host. The
//! Argon2 version is 0x13. Unlock uses the parameters stored in the file,
//! bounded by `MAX_M_COST_KIB`, `MAX_T_COST` and `MAX_P_COST` so that a
//! hostile file cannot exhaust memory or CPU.
//!
//! Skipped for the prototype: the `XChaCha20Poly1305` cipher state is not
//! zeroized on drop (that needs the crate's `zeroize` feature, which the
//! workspace does not enable); the derived key and plaintext buffers are.

use crate::api_key::ApiKey;
use crate::domain::LlmSettings;
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, Generate, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use secrecy::{ExposeSecret, SecretString};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use zeroize::{Zeroize, Zeroizing};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VaultError {
    #[error("wrong password")]
    WrongPassword,
    #[error("the key file is damaged or not a Fortnight key file: {0}")]
    Corrupt(String),
    #[error("password must be at least {0} characters")]
    PasswordTooShort(usize),
    #[error("file error: {0}")]
    Io(String),
}

/// Minimum password length enforced by `save`.
pub const MIN_PASSWORD_LEN: usize = 8;

const MAGIC: &[u8; 5] = b"FNKEY";
const FORMAT_VERSION: u8 = 2;
/// Version 1: no host.
const VERSION_WITHOUT_HOST: u8 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const KEY_LEN: usize = 32;
/// Up to the host (version 2) or the ciphertext (version 1).
const HEADER_LEN: usize = MAGIC.len() + 1 + 3 * 4 + SALT_LEN + NONCE_LEN;

/// Argon2id parameters written by `save` (OWASP's minimum recommendation).
const DEFAULT_M_COST_KIB: u32 = 19_456;
const DEFAULT_T_COST: u32 = 2;
const DEFAULT_P_COST: u32 = 1;

/// Upper bounds accepted by `unlock`: 256 MiB, 10 passes, 4 lanes.
const MAX_M_COST_KIB: u32 = 256 * 1024;
const MAX_T_COST: u32 = 10;
const MAX_P_COST: u32 = 4;

/// `<data_dir>/llm-key`.
pub fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join("llm-key")
}

/// `<data_dir>/llm-key-decision`: the decision model's own API key
/// (`Settings::decision_llm`), same format. The app and CLI keep it under
/// the same password as `llm-key`, so one unlock opens both.
pub fn decision_key_path(data_dir: &Path) -> PathBuf {
    data_dir.join("llm-key-decision")
}

/// Encrypts `api_key` under `password` and writes it atomically to `path`,
/// replacing any existing file.
pub fn save(path: &Path, api_key: &ApiKey, password: &SecretString) -> Result<(), VaultError> {
    if password.expose_secret().chars().count() < MIN_PASSWORD_LEN {
        return Err(VaultError::PasswordTooShort(MIN_PASSWORD_LEN));
    }
    let bytes = seal(api_key, password)?;
    write_atomic(path, &bytes)
}

/// Reads and decrypts the key file. The key's host is `None` for a file
/// from before hosts were kept.
pub fn unlock(path: &Path, password: &SecretString) -> Result<ApiKey, VaultError> {
    let bytes = fs::read(path).map_err(|e| io_error("read", path, &e))?;
    open(&bytes, password)
}

/// `unlock`, for the app: the key in an old file that doesn't say which
/// host it is for gets `saved`'s (`ApiKey::or_for`), and the file is written
/// again with it, so a later change of address doesn't take the key along.
/// If that write fails the old file stays, and the next unlock tries again.
pub fn unlock_and_update(
    path: &Path,
    password: &SecretString,
    saved: &LlmSettings,
) -> Result<ApiKey, VaultError> {
    let key = unlock(path, password)?;
    if key.host().is_some() {
        return Ok(key);
    }
    let key = key.or_for(saved);
    if key.host().is_some() {
        let _ = save(path, &key, password);
    }
    Ok(key)
}

/// The host the key at `path` belongs to, without the password: `None` if
/// there is no key file, it can't be read, or it doesn't say. It is only
/// proven genuine by `unlock`.
pub fn host(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    split(&bytes).ok()?.host
}

/// Deletes the key file. Not an error if it does not exist.
pub fn remove(path: &Path) -> Result<(), VaultError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error("remove", path, &e)),
    }
}

struct KdfParams {
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
}

fn derive_key(
    password: &SecretString,
    salt: &[u8],
    p: &KdfParams,
) -> Result<Zeroizing<[u8; KEY_LEN]>, VaultError> {
    let params = Params::new(p.m_cost, p.t_cost, p.p_cost, Some(KEY_LEN))
        .map_err(|e| VaultError::Corrupt(format!("invalid Argon2 parameters: {e}")))?;
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.expose_secret().as_bytes(), salt, &mut key[..])
        .map_err(|e| VaultError::Corrupt(format!("key derivation failed: {e}")))?;
    Ok(key)
}

fn cipher(key: &[u8; KEY_LEN]) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new_from_slice(key).expect("key is 32 bytes")
}

/// Builds the complete file contents.
fn seal(api_key: &ApiKey, password: &SecretString) -> Result<Vec<u8>, VaultError> {
    let secret = api_key.secret().expose_secret();
    let host = api_key.host().unwrap_or_default();
    let host_len = u16::try_from(host.len())
        .map_err(|_| VaultError::Io("the endpoint's host name is too long".into()))?;
    let params = KdfParams {
        m_cost: DEFAULT_M_COST_KIB,
        t_cost: DEFAULT_T_COST,
        p_cost: DEFAULT_P_COST,
    };
    let salt = <[u8; SALT_LEN]>::try_generate()
        .map_err(|e| VaultError::Io(format!("system random number generator failed: {e}")))?;
    let nonce = XNonce::try_generate()
        .map_err(|e| VaultError::Io(format!("system random number generator failed: {e}")))?;

    let mut out = Vec::with_capacity(HEADER_LEN + 2 + host.len() + secret.len() + TAG_LEN);
    out.extend_from_slice(MAGIC);
    out.push(FORMAT_VERSION);
    out.extend_from_slice(&params.m_cost.to_le_bytes());
    out.extend_from_slice(&params.t_cost.to_le_bytes());
    out.extend_from_slice(&params.p_cost.to_le_bytes());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    debug_assert_eq!(out.len(), HEADER_LEN);
    out.extend_from_slice(&host_len.to_le_bytes());
    out.extend_from_slice(host.as_bytes());

    let key = derive_key(password, &salt, &params)?;
    let ciphertext = cipher(&key)
        .encrypt(
            &nonce,
            Payload {
                msg: secret.as_bytes(),
                aad: &out,
            },
        )
        .map_err(|_| VaultError::Io("encryption failed".into()))?;
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// A key file's parts.
struct Parts<'a> {
    /// All that comes before the ciphertext.
    header: &'a [u8],
    host: Option<String>,
    ciphertext: &'a [u8],
}

/// Takes complete file contents apart.
fn split(bytes: &[u8]) -> Result<Parts<'_>, VaultError> {
    let truncated = || VaultError::Corrupt("file is truncated".into());
    if !bytes.starts_with(MAGIC) {
        return Err(VaultError::Corrupt("not a Fortnight key file".into()));
    }
    let version = *bytes.get(MAGIC.len()).ok_or_else(truncated)?;
    let (header_len, host) = match version {
        VERSION_WITHOUT_HOST => (HEADER_LEN, None),
        FORMAT_VERSION => {
            let start = HEADER_LEN + 2;
            let len = bytes.get(HEADER_LEN..start).ok_or_else(truncated)?;
            let end = start + usize::from(u16::from_le_bytes([len[0], len[1]]));
            let host = bytes.get(start..end).ok_or_else(truncated)?;
            let host = std::str::from_utf8(host)
                .map_err(|_| VaultError::Corrupt("the host is not valid UTF-8".into()))?;
            (end, (!host.is_empty()).then(|| host.to_string()))
        }
        version => {
            return Err(VaultError::Corrupt(format!(
                "unsupported format version {version}"
            )));
        }
    };
    if bytes.len() < header_len + TAG_LEN {
        return Err(truncated());
    }
    let (header, ciphertext) = bytes.split_at(header_len);
    Ok(Parts {
        header,
        host,
        ciphertext,
    })
}

/// Parses and decrypts complete file contents.
fn open(bytes: &[u8], password: &SecretString) -> Result<ApiKey, VaultError> {
    let Parts {
        header,
        host,
        ciphertext,
    } = split(bytes)?;
    let u32_at = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().expect("4 bytes"));
    let params = KdfParams {
        m_cost: u32_at(6),
        t_cost: u32_at(10),
        p_cost: u32_at(14),
    };
    if params.m_cost > MAX_M_COST_KIB || params.t_cost > MAX_T_COST || params.p_cost > MAX_P_COST {
        return Err(VaultError::Corrupt(
            "Argon2 parameters exceed the allowed maximum".into(),
        ));
    }
    let salt = &header[18..18 + SALT_LEN];
    let nonce = XNonce::try_from(&header[18 + SALT_LEN..HEADER_LEN]).expect("24 bytes");

    let key = derive_key(password, salt, &params)?;
    let mut plaintext = cipher(&key)
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext,
                aad: header,
            },
        )
        .map_err(|_| VaultError::WrongPassword)?;

    // Copy into an exactly-sized allocation, then wipe the decrypt buffer.
    let result = match std::str::from_utf8(&plaintext) {
        Ok(s) => Ok(ApiKey::new(SecretString::from(s), host)),
        Err(_) => Err(VaultError::Corrupt("API key is not valid UTF-8".into())),
    };
    plaintext.zeroize();
    result
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .ok_or_else(|| VaultError::Io(format!("invalid key file path {}", path.display())))?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(
        ".{}.tmp-{}-{seq}-{nanos}",
        file_name.to_string_lossy(),
        std::process::id()
    ));

    let result = (|| -> io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();

    result.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        io_error("write", path, &e)
    })
}

fn io_error(action: &str, path: &Path, e: &io::Error) -> VaultError {
    VaultError::Io(format!("could not {action} {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A unique temporary directory, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "fortnight-vault-test-{}-{n}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn key(&self) -> PathBuf {
            key_path(&self.0)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn s(v: &str) -> SecretString {
        SecretString::from(v)
    }

    fn k(v: &str) -> ApiKey {
        ApiKey::new(s(v), Some(HOST.into()))
    }

    const HOST: &str = "api.example.com";
    const API_KEY: &str = "sk-test-0123456789abcdef";
    const PASSWORD: &str = "correct horse";

    fn saved() -> (TempDir, PathBuf) {
        let dir = TempDir::new();
        let path = dir.key();
        save(&path, &k(API_KEY), &s(PASSWORD)).unwrap();
        (dir, path)
    }

    fn flip_byte(path: &Path, index: usize) {
        let mut bytes = fs::read(path).unwrap();
        bytes[index] ^= 0x01;
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn key_path_is_llm_key() {
        assert_eq!(key_path(Path::new("/d")), PathBuf::from("/d/llm-key"));
    }

    #[test]
    fn round_trip() {
        let (_dir, path) = saved();
        let key = unlock(&path, &s(PASSWORD)).unwrap();
        assert_eq!(key.secret().expose_secret(), API_KEY);
        assert_eq!(key.host(), Some(HOST));
    }

    #[test]
    fn save_replaces_existing_file() {
        let (_dir, path) = saved();
        save(&path, &k("sk-other"), &s(PASSWORD)).unwrap();
        assert_eq!(
            unlock(&path, &s(PASSWORD))
                .unwrap()
                .secret()
                .expose_secret(),
            "sk-other"
        );
    }

    #[test]
    fn wrong_password() {
        let (_dir, path) = saved();
        assert_eq!(
            unlock(&path, &s("incorrect horse")).unwrap_err(),
            VaultError::WrongPassword
        );
    }

    #[test]
    fn tampered_header_byte_fails() {
        // Every header byte past magic and version is only protected by the
        // AEAD; check a salt byte, a nonce byte and the t_cost field.
        for index in [10, 20, 40, HEADER_LEN - 1] {
            let (_dir, path) = saved();
            flip_byte(&path, index);
            assert_eq!(
                unlock(&path, &s(PASSWORD)).unwrap_err(),
                VaultError::WrongPassword,
                "byte {index}"
            );
        }
    }

    #[test]
    fn tampered_ciphertext_fails() {
        let (_dir, path) = saved();
        flip_byte(&path, HEADER_LEN + 2);
        assert_eq!(
            unlock(&path, &s(PASSWORD)).unwrap_err(),
            VaultError::WrongPassword
        );
    }

    #[test]
    fn truncated_file_is_corrupt() {
        let (_dir, path) = saved();
        let bytes = fs::read(&path).unwrap();
        fs::write(&path, &bytes[..HEADER_LEN + 4]).unwrap();
        assert!(matches!(
            unlock(&path, &s(PASSWORD)),
            Err(VaultError::Corrupt(_))
        ));
        fs::write(&path, &bytes[..3]).unwrap();
        assert!(matches!(
            unlock(&path, &s(PASSWORD)),
            Err(VaultError::Corrupt(_))
        ));
    }

    #[test]
    fn bad_magic_is_corrupt() {
        let (_dir, path) = saved();
        flip_byte(&path, 0);
        assert!(matches!(
            unlock(&path, &s(PASSWORD)),
            Err(VaultError::Corrupt(_))
        ));
    }

    #[test]
    fn bad_version_is_corrupt() {
        let (_dir, path) = saved();
        flip_byte(&path, 5);
        assert!(matches!(
            unlock(&path, &s(PASSWORD)),
            Err(VaultError::Corrupt(_))
        ));
    }

    #[test]
    fn excessive_params_are_rejected_before_kdf() {
        let (_dir, path) = saved();
        let mut bytes = fs::read(&path).unwrap();
        bytes[6..10].copy_from_slice(&u32::MAX.to_le_bytes());
        fs::write(&path, bytes).unwrap();
        assert!(matches!(
            unlock(&path, &s(PASSWORD)),
            Err(VaultError::Corrupt(_))
        ));
    }

    #[test]
    fn missing_file_is_io_error() {
        let dir = TempDir::new();
        assert!(matches!(
            unlock(&dir.key(), &s(PASSWORD)),
            Err(VaultError::Io(_))
        ));
    }

    #[test]
    fn password_too_short() {
        let dir = TempDir::new();
        let path = dir.key();
        assert_eq!(
            save(&path, &k(API_KEY), &s("1234567")).unwrap_err(),
            VaultError::PasswordTooShort(MIN_PASSWORD_LEN)
        );
        assert!(!path.exists());
        // Length counts characters, not bytes.
        assert!(save(&path, &k(API_KEY), &s("ééééééé")).is_err());
        save(&path, &k(API_KEY), &s("12345678")).unwrap();
    }

    #[test]
    fn file_does_not_contain_plaintext_key() {
        let (_dir, path) = saved();
        let bytes = fs::read(&path).unwrap();
        assert!(
            !bytes
                .windows(API_KEY.len())
                .any(|w| w == API_KEY.as_bytes())
        );
        assert!(
            !bytes
                .windows(PASSWORD.len())
                .any(|w| w == PASSWORD.as_bytes())
        );
        assert!(bytes.starts_with(b"FNKEY\x02"));
        assert_eq!(
            bytes.len(),
            HEADER_LEN + 2 + HOST.len() + API_KEY.len() + TAG_LEN
        );
    }

    #[test]
    fn no_temp_file_left_after_save() {
        let (dir, _path) = saved();
        let names: Vec<_> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["llm-key".to_string()]);
    }

    #[test]
    fn remove_deletes_and_tolerates_missing() {
        let (_dir, path) = saved();
        remove(&path).unwrap();
        assert!(!path.exists());
        remove(&path).unwrap();
    }

    #[test]
    fn errors_do_not_leak_secrets() {
        let (_dir, path) = saved();
        let err = unlock(&path, &s("a wrong password")).unwrap_err();
        let text = format!("{err} {err:?}");
        assert!(!text.contains("a wrong password"));
        assert!(!text.contains(API_KEY));
    }

    /// Written once, by the version-1 `save`, from "sk-fixed-test-vector"
    /// and "fortnight-vector": key files like it must keep opening.
    const VECTOR_HEX: &str = "464e4b455901004c0000020000000100000063311939e4eb854fa1c47a607f6b3b255a28da3472784e79d08555976ed906b1123c51c9ee5c100c8504988804a316b7b032c0777407d4a9521a3302ae4d0211376868e18ad36ecad63df45b";

    fn from_hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn version_1_test_vector_unlocks_without_a_host() {
        let dir = TempDir::new();
        let path = dir.key();
        fs::write(&path, from_hex(VECTOR_HEX)).unwrap();
        let key = unlock(&path, &s("fortnight-vector")).unwrap();
        assert_eq!(key.secret().expose_secret(), "sk-fixed-test-vector");
        assert_eq!(key.host(), None);
        assert_eq!(host(&path), None);
    }

    /// The same for version 2, with the host "api.example.com". If this
    /// stops unlocking, the file format changed: bump `FORMAT_VERSION` and
    /// keep reading version 2.
    const VECTOR_2_HEX: &str = "464e4b455902004c0000020000000100000069d5c004d4d8233984d140e6597ec7ac398b92ce5b405a04242092b879999701874deb5b201534300f006170692e6578616d706c652e636f6d52b39564a8d5eaf9a321cc847c4d233e4574eac4897f30f62b21f56f202848485f41f148";

    #[test]
    fn version_2_test_vector_unlocks_with_its_host() {
        let dir = TempDir::new();
        let path = dir.key();
        fs::write(&path, from_hex(VECTOR_2_HEX)).unwrap();
        let key = unlock(&path, &s("fortnight-vector")).unwrap();
        assert_eq!(key.secret().expose_secret(), "sk-fixed-test-vector");
        assert_eq!(key.host(), Some(HOST));
    }

    #[test]
    fn unlocking_a_version_1_file_gives_it_the_saved_endpoints_host() {
        let dir = TempDir::new();
        let path = dir.key();
        fs::write(&path, from_hex(VECTOR_HEX)).unwrap();
        let mut saved = LlmSettings {
            base_url: "https://api.example.com/v1".into(),
            keyless: true,
            ..LlmSettings::default()
        };
        let pw = s("fortnight-vector");
        // An endpoint that takes no key says nothing about the key's.
        assert_eq!(unlock_and_update(&path, &pw, &saved).unwrap().host(), None);
        assert_eq!(host(&path), None);
        saved.keyless = false;
        assert_eq!(
            unlock_and_update(&path, &pw, &saved).unwrap().host(),
            Some(HOST)
        );
        assert_eq!(host(&path).as_deref(), Some(HOST));
        // From then on the settings don't matter.
        saved.base_url = "https://other.example".into();
        let key = unlock_and_update(&path, &pw, &saved).unwrap();
        assert_eq!(key.host(), Some(HOST));
        assert_eq!(key.secret().expose_secret(), "sk-fixed-test-vector");
    }

    #[test]
    fn the_host_is_readable_without_the_password_but_not_changeable() {
        let (_dir, path) = saved();
        assert_eq!(host(&path).as_deref(), Some(HOST));
        // "api" -> "bpi": read, but the unlock fails.
        let mut bytes = fs::read(&path).unwrap();
        bytes[HEADER_LEN + 2] = b'b';
        fs::write(&path, bytes).unwrap();
        assert_eq!(host(&path).as_deref(), Some("bpi.example.com"));
        assert_eq!(
            unlock(&path, &s(PASSWORD)).unwrap_err(),
            VaultError::WrongPassword
        );
        // A length past the end of the file is caught.
        flip_byte(&path, HEADER_LEN + 1);
        assert_eq!(host(&path), None);
        assert!(matches!(
            unlock(&path, &s(PASSWORD)),
            Err(VaultError::Corrupt(_))
        ));
        assert_eq!(host(Path::new("/no/such/key")), None);
    }

    #[test]
    #[ignore = "prints a new test vector; run with --ignored --nocapture"]
    fn print_test_vector() {
        let dir = TempDir::new();
        let path = dir.key();
        save(&path, &k("sk-fixed-test-vector"), &s("fortnight-vector")).unwrap();
        let hex: String = fs::read(&path)
            .unwrap()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        println!("VECTOR {hex}");
    }
}
