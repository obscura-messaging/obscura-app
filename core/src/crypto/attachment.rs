use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use aes_gcm::{
    Aes256Gcm, Key, Nonce,
    aead::{Aead, KeyInit},
};
use rand::Rng;
use uuid::Uuid;

use crate::error::ObscuraError;

pub const KEY_SIZE: usize = 32;
pub const NONCE_SIZE: usize = 12;
const EXTENSIONS: [&str; 3] = ["jpg", "mp4", "mov"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedAttachment {
    pub ciphertext: Vec<u8>,
    pub content_key: [u8; KEY_SIZE],
    pub nonce: [u8; NONCE_SIZE],
}

pub fn random_nonce() -> [u8; NONCE_SIZE] {
    let mut nonce = [0u8; NONCE_SIZE];
    rand::rng().fill(&mut nonce);
    nonce
}

pub fn encrypt(plaintext: &[u8]) -> Result<EncryptedAttachment, ObscuraError> {
    let mut content_key = [0u8; KEY_SIZE];
    rand::rng().fill(&mut content_key);
    let nonce = random_nonce();
    let ciphertext = encrypt_with_key(plaintext, &content_key, &nonce)?;
    Ok(EncryptedAttachment {
        ciphertext,
        content_key,
        nonce,
    })
}

pub fn encrypt_with_key(
    plaintext: &[u8],
    key: &[u8],
    nonce: &[u8],
) -> Result<Vec<u8>, ObscuraError> {
    if key.len() != KEY_SIZE {
        return Err(ObscuraError::invalid_arg(format!(
            "Attachment key must be {KEY_SIZE} bytes, got {}",
            key.len()
        )));
    }
    if nonce.len() != NONCE_SIZE {
        return Err(ObscuraError::invalid_arg(format!(
            "Attachment nonce must be {NONCE_SIZE} bytes, got {}",
            nonce.len()
        )));
    }
    let key = Key::<Aes256Gcm>::try_from(key)
        .map_err(|e| ObscuraError::invalid_arg(format!("Invalid key: {e}")))?;
    let nonce = Nonce::try_from(nonce)
        .map_err(|e| ObscuraError::invalid_arg(format!("Invalid nonce: {e}")))?;
    let cipher = Aes256Gcm::new(&key);
    cipher
        .encrypt(&nonce, plaintext)
        .map_err(|e| ObscuraError::protocol(format!("Attachment encryption failed: {e}")))
}

pub fn decrypt(
    ciphertext: &[u8],
    content_key: &[u8],
    nonce: &[u8],
) -> Result<Vec<u8>, ObscuraError> {
    if content_key.len() != KEY_SIZE || nonce.len() != NONCE_SIZE {
        return Err(ObscuraError::protocol(
            "Invalid attachment key or nonce length",
        ));
    }
    let key = Key::<Aes256Gcm>::try_from(content_key)
        .map_err(|_| ObscuraError::protocol("Invalid attachment key"))?;
    let nonce =
        Nonce::try_from(nonce).map_err(|_| ObscuraError::protocol("Invalid attachment nonce"))?;
    let cipher = Aes256Gcm::new(&key);
    cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|_| ObscuraError::protocol("Attachment decryption failed"))
}

pub fn safe_stem(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn sniff_extension(data: &[u8]) -> &'static str {
    if data.len() >= 12 && &data[4..8] == b"ftyp" {
        if &data[8..12] == b"qt  " {
            "mov"
        } else {
            "mp4"
        }
    } else {
        "jpg"
    }
}

pub fn read_cached(cache_dir: &Path, id: &str) -> Option<PathBuf> {
    let safe = safe_stem(id);
    for ext in EXTENSIONS {
        let p = cache_dir.join(format!("{safe}.{ext}"));
        if let Ok(meta) = fs::metadata(&p)
            && meta.is_file()
            && meta.len() > 0
        {
            return Some(p);
        }
    }
    None
}

pub fn write_cached(cache_dir: &Path, id: &str, data: &[u8]) -> Result<PathBuf, ObscuraError> {
    fs::create_dir_all(cache_dir)
        .map_err(|e| ObscuraError::storage(format!("Failed to create cache dir: {e}")))?;
    let safe = safe_stem(id);
    let ext = sniff_extension(data);
    let dest = cache_dir.join(format!("{safe}.{ext}"));
    let tmp = cache_dir.join(format!("{safe}.{ext}.{}.tmp", Uuid::new_v4()));
    let write_res = fs::write(&tmp, data)
        .map_err(|e| ObscuraError::storage(format!("Failed to write cached attachment: {e}")));
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if fs::rename(&tmp, &dest).is_err() {
        fs::copy(&tmp, &dest).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            ObscuraError::storage(format!("Failed to move cached attachment into place: {e}"))
        })?;
        let _ = fs::remove_file(&tmp);
    }
    Ok(dest)
}

fn remove_file_if_exists(path: &Path) -> Result<(), ObscuraError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ObscuraError::storage(format!(
            "Failed to remove cached attachment {}: {e}",
            path.display()
        ))),
    }
}

pub fn purge_cached(cache_dir: &Path, id: &str) -> Result<(), ObscuraError> {
    let stem = safe_stem(id);
    let mut first_err: Option<ObscuraError> = None;
    let mut record = |res: Result<(), ObscuraError>| {
        if let Err(e) = res
            && first_err.is_none()
        {
            first_err = Some(e);
        }
    };

    for ext in EXTENSIONS {
        record(remove_file_if_exists(
            &cache_dir.join(format!("{stem}.{ext}")),
        ));
        record(remove_file_if_exists(
            &cache_dir.join(format!("{stem}.{ext}.tmp")),
        ));
    }

    match fs::read_dir(cache_dir) {
        Ok(entries) => {
            let prefix = format!("{stem}.");
            for entry_res in entries {
                match entry_res {
                    Ok(entry) => {
                        let name = entry.file_name();
                        if let Some(name_str) = name.to_str()
                            && name_str.starts_with(&prefix)
                            && name_str.ends_with(".tmp")
                        {
                            record(remove_file_if_exists(&entry.path()));
                        }
                    }
                    Err(e) => record(Err(ObscuraError::storage(format!(
                        "Failed to read cache dir entry: {e}"
                    )))),
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => record(Err(ObscuraError::storage(format!(
            "Failed to read cache dir {}: {e}",
            cache_dir.display()
        )))),
    }

    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

pub fn purge_all_cached(cache_dir: &Path) -> Result<(), ObscuraError> {
    let entries = match fs::read_dir(cache_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(ObscuraError::storage(format!(
                "Failed to read cache dir {}: {e}",
                cache_dir.display()
            )));
        }
    };

    let mut first_err: Option<ObscuraError> = None;
    let mut record = |res: Result<(), ObscuraError>| {
        if let Err(e) = res
            && first_err.is_none()
        {
            first_err = Some(e);
        }
    };

    for entry_res in entries {
        match entry_res {
            Ok(entry) => {
                let path = entry.path();
                if path.is_dir() {
                    if let Err(e) = fs::remove_dir_all(&path)
                        && e.kind() != std::io::ErrorKind::NotFound
                    {
                        record(Err(ObscuraError::storage(format!(
                            "Failed to remove cached directory {}: {e}",
                            path.display()
                        ))));
                    }
                } else {
                    record(remove_file_if_exists(&path));
                }
            }
            Err(e) => record(Err(ObscuraError::storage(format!(
                "Failed to read cache dir entry: {e}"
            )))),
        }
    }

    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Best-effort removal of orphaned regular files in `processed_dir` whose
/// modification time is older than `max_age_secs`. Skips directories and
/// symlinks, and treats a missing `processed_dir` as a clean no-op.
pub fn sweep_processed_cache(processed_dir: &Path, max_age_secs: u64) {
    let Some(cutoff) = SystemTime::now().checked_sub(Duration::from_secs(max_age_secs)) else {
        return;
    };
    let Ok(entries) = fs::read_dir(processed_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if modified < cutoff {
            let _ = fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use tempfile::tempdir;

    #[test]
    fn sweep_processed_cache_removes_only_old_regular_files() {
        let dir = tempdir().unwrap();
        let old_file = dir.path().join("old.jpg");
        let recent_file = dir.path().join("recent.jpg");
        let subdir = dir.path().join("subdir");
        let nested_old = subdir.join("nested_old.jpg");

        let old_time = SystemTime::now() - Duration::from_secs(7200);
        File::create(&old_file)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        File::create(&recent_file).unwrap();
        fs::create_dir(&subdir).unwrap();
        File::create(&nested_old)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        #[cfg(unix)]
        let symlink_path = {
            let link = dir.path().join("link_to_recent.jpg");
            std::os::unix::fs::symlink(&recent_file, &link).unwrap();
            link
        };

        sweep_processed_cache(dir.path(), 3600);

        assert!(!old_file.exists(), "old regular file should be deleted");
        assert!(recent_file.exists(), "recent regular file should be kept");
        assert!(subdir.exists(), "subdirectory should be untouched");
        assert!(
            nested_old.exists(),
            "files inside subdirectories should be untouched"
        );
        #[cfg(unix)]
        assert!(
            fs::symlink_metadata(&symlink_path).is_ok(),
            "symlinks should be untouched"
        );
    }

    #[test]
    fn sweep_processed_cache_missing_dir_is_noop() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        sweep_processed_cache(&missing, 3600);
        assert!(!missing.exists());
    }
}
