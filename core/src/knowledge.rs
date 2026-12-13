use crate::database_path;
use serde::Serialize;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_PATH_LEN: usize = 512;
const MAX_CONTENT_LEN: usize = 2 * 1024 * 1024;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KnowledgeNote {
    pub path: String,
    pub content: String,
    pub revision: String,
}

#[derive(Debug)]
pub(crate) enum KnowledgeError {
    BadRequest(&'static str),
    Forbidden(&'static str),
    NotFound,
    Conflict { current_revision: Option<String> },
    Io,
}

pub(crate) struct KnowledgeStore {
    write_lock: Mutex<()>,
}

impl KnowledgeStore {
    pub(crate) fn new() -> Self {
        Self {
            write_lock: Mutex::new(()),
        }
    }

    pub(crate) fn read_note(&self, raw_rel: &str) -> Result<KnowledgeNote, KnowledgeError> {
        let vault_root = database_path::resolve_isolated_vault_root()
            .ok_or(KnowledgeError::Forbidden("invalid_vault_root"))?;
        let (normalized, target_path) = resolve_note_path(&vault_root, raw_rel)?;
        match fs::symlink_metadata(&target_path) {
            Ok(_) => {
                if !database_path::is_safe_file(&target_path) {
                    return Err(KnowledgeError::Forbidden("unsafe_file"));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(KnowledgeError::NotFound);
            }
            Err(_) => return Err(KnowledgeError::Io),
        }
        let bytes = fs::read(&target_path).map_err(|_| KnowledgeError::Io)?;
        let content =
            String::from_utf8(bytes).map_err(|_| KnowledgeError::BadRequest("non_utf8_note"))?;
        let revision = sha256_hex(content.as_bytes());
        Ok(KnowledgeNote {
            path: normalized,
            content,
            revision,
        })
    }

    pub(crate) fn write_note(
        &self,
        raw_rel: &str,
        content: &str,
        expected_revision: Option<&str>,
    ) -> Result<(bool, KnowledgeNote), KnowledgeError> {
        if content.len() > MAX_CONTENT_LEN {
            return Err(KnowledgeError::BadRequest("content_too_large"));
        }
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());

        let vault_root = database_path::resolve_isolated_vault_root()
            .ok_or(KnowledgeError::Forbidden("invalid_vault_root"))?;
        let (normalized, target_path) = resolve_note_path(&vault_root, raw_rel)?;

        let created = match fs::symlink_metadata(&target_path) {
            Ok(_) => {
                if !database_path::is_safe_file(&target_path) {
                    return Err(KnowledgeError::Forbidden("unsafe_file"));
                }
                let existing_bytes = fs::read(&target_path).map_err(|_| KnowledgeError::Io)?;
                let current_revision = sha256_hex(&existing_bytes);
                match expected_revision {
                    Some(expected) if expected == current_revision => false,
                    _ => {
                        return Err(KnowledgeError::Conflict {
                            current_revision: Some(current_revision),
                        });
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if expected_revision.is_some() {
                    return Err(KnowledgeError::Conflict {
                        current_revision: None,
                    });
                }
                ensure_safe_parent_dirs(&vault_root, &target_path)?;
                true
            }
            Err(_) => return Err(KnowledgeError::Io),
        };

        atomic_write_file(&target_path, content.as_bytes()).map_err(|_| KnowledgeError::Io)?;
        let revision = sha256_hex(content.as_bytes());
        Ok((
            created,
            KnowledgeNote {
                path: normalized,
                content: content.to_owned(),
                revision,
            },
        ))
    }
}

fn resolve_note_path(vault_root: &Path, raw_rel: &str) -> Result<(String, PathBuf), KnowledgeError> {
    if raw_rel.is_empty() || raw_rel.len() > MAX_PATH_LEN {
        return Err(KnowledgeError::BadRequest("invalid_path"));
    }
    if raw_rel.starts_with('/') || raw_rel.starts_with('\\') || raw_rel.contains(':') {
        return Err(KnowledgeError::Forbidden("path_outside_vault"));
    }
    if raw_rel.contains('\\') || raw_rel.bytes().any(|b| b == 0) {
        return Err(KnowledgeError::BadRequest("invalid_path"));
    }

    let mut components = Vec::new();
    for segment in raw_rel.split('/') {
        if segment.is_empty() || segment == "." {
            return Err(KnowledgeError::BadRequest("invalid_path"));
        }
        if segment == ".." {
            return Err(KnowledgeError::Forbidden("path_traversal"));
        }
        if !database_path::is_valid_relative_component(segment) {
            return Err(KnowledgeError::BadRequest("invalid_path_component"));
        }
        components.push(segment);
    }

    let Some(file_name) = components.last() else {
        return Err(KnowledgeError::BadRequest("invalid_path"));
    };
    if !file_name.to_ascii_lowercase().ends_with(".md") || file_name.len() <= 3 {
        return Err(KnowledgeError::BadRequest("unsupported_extension"));
    }

    let mut target_path = vault_root.to_path_buf();
    for segment in &components {
        target_path.push(segment);
    }

    // Verify all existing intermediate directories under vault_root are real directories (not links).
    let mut current = vault_root.to_path_buf();
    for segment in &components[..components.len() - 1] {
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if !meta.is_dir()
                    || database_path::is_link(&meta)
                    || !database_path::matches_canonical_path(&current)
                {
                    return Err(KnowledgeError::Forbidden("unsafe_path"));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(_) => return Err(KnowledgeError::Io),
        }
    }

    // Also inspect target file if it already exists.
    match fs::symlink_metadata(&target_path) {
        Ok(_) => {
            if !database_path::is_safe_file(&target_path) {
                return Err(KnowledgeError::Forbidden("unsafe_file"));
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err(KnowledgeError::Io),
    }

    Ok((components.join("/"), target_path))
}

fn ensure_safe_parent_dirs(vault_root: &Path, target_path: &Path) -> Result<(), KnowledgeError> {
    let Some(parent) = target_path.parent() else {
        return Err(KnowledgeError::BadRequest("invalid_path"));
    };
    let rel_parent = parent
        .strip_prefix(vault_root)
        .map_err(|_| KnowledgeError::Forbidden("path_outside_vault"))?;
    let mut current = vault_root.to_path_buf();
    for component in rel_parent.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if !meta.is_dir()
                    || database_path::is_link(&meta)
                    || !database_path::matches_canonical_path(&current)
                {
                    return Err(KnowledgeError::Forbidden("unsafe_path"));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|_| KnowledgeError::Io)?;
            }
            Err(_) => return Err(KnowledgeError::Io),
        }
    }
    Ok(())
}

fn atomic_write_file(target_path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = target_path
        .parent()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "missing parent directory"))?;
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".grimoire-tmp-{}-{seq}", std::process::id());
    let tmp_path = parent.join(tmp_name);

    let write_result = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(error);
    }

    if let Err(error) = replace_file_atomically(&tmp_path, target_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(error);
    }
    Ok(())
}

#[cfg(windows)]
fn replace_file_atomically(src: &Path, dest: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let src_wide: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let dest_wide: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
    // Both null-terminated UTF-16 buffers remain live for the duration of MoveFileExW.
    let result = unsafe {
        MoveFileExW(
            src_wide.as_ptr(),
            dest_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file_atomically(src: &Path, dest: &Path) -> io::Result<()> {
    fs::rename(src, dest)
}

/// Pure-Rust FIPS 180-4 SHA-256 implementation (no external crate required).
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.chunks_exact(64) {
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(hex, "{word:08x}");
    }
    hex
}
