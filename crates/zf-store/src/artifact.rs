//! Local, content-addressed artifact storage.
//!
//! Layout under the store directory:
//!
//! * `<dir>/<sha256>` — one file per distinct blob, named by its SHA-256 hex
//!   digest, so uploading the same bytes twice deduplicates to the same file.
//! * `<dir>/index.json` — metadata for every artifact id, written atomically
//!   (temp file + rename) so a crash can never leave a half-written index.
//!
//! Ids are restricted to `[A-Za-z0-9_-]` with a bounded length, and every
//! lookup resolves through the index rather than joining the id into a path,
//! so a crafted id (`../x`, a slash, an absolute path) can never escape the
//! store directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zf_core::{Result, ZfError};

/// Largest blob the store accepts, in bytes (20 MiB).
pub const MAX_ARTIFACT_BYTES: usize = 20 * 1024 * 1024;
/// File name of the metadata index inside the store directory.
const INDEX_FILE: &str = "index.json";
/// Longest artifact id accepted.
const MAX_ID_LEN: usize = 128;

/// Metadata for one stored artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactMeta {
    pub id: String,
    pub sha256: String,
    pub mime_type: String,
    pub filename: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ArtifactIndex {
    #[serde(default)]
    artifacts: BTreeMap<String, ArtifactMeta>,
}

/// A filesystem-backed artifact store rooted at one directory.
pub struct LocalArtifactStore {
    dir: PathBuf,
    index: Mutex<ArtifactIndex>,
}

impl LocalArtifactStore {
    /// Opens (creating if needed) the store at `dir`, loading its index.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)?;
        let index_path = dir.join(INDEX_FILE);
        let index = match std::fs::read(&index_path) {
            Ok(bytes) => serde_json::from_slice::<ArtifactIndex>(&bytes).map_err(|error| {
                ZfError::Store(format!(
                    "corrupt artifact index {}: {error}",
                    index_path.display()
                ))
            })?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => ArtifactIndex::default(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            dir,
            index: Mutex::new(index),
        })
    }

    /// Stores `bytes` and returns the artifact's metadata.
    ///
    /// Rejects blobs larger than [`MAX_ARTIFACT_BYTES`] before touching the
    /// disk. Blobs are content-addressed by SHA-256, so equal content shares
    /// one file; each upload still gets its own id and metadata entry.
    pub fn put(
        &self,
        bytes: &[u8],
        mime_type: impl Into<String>,
        filename: impl Into<String>,
        run_id: Option<&str>,
    ) -> Result<ArtifactMeta> {
        if bytes.len() > MAX_ARTIFACT_BYTES {
            return Err(ZfError::Store(format!(
                "artifact too large: {} bytes (max {MAX_ARTIFACT_BYTES})",
                bytes.len()
            )));
        }
        let sha256 = sha256_hex(bytes);
        let blob_path = self.dir.join(&sha256);
        if !blob_path.exists() {
            let tmp = self.dir.join(format!(".{sha256}.{}.tmp", Uuid::now_v7()));
            std::fs::write(&tmp, bytes)?;
            std::fs::rename(&tmp, &blob_path)?;
        }
        let meta = ArtifactMeta {
            id: format!("art_{}", Uuid::now_v7().simple()),
            sha256,
            mime_type: mime_type.into(),
            filename: filename.into(),
            size_bytes: bytes.len() as u64,
            run_id: run_id.map(str::to_string),
            created_at: Utc::now(),
        };
        let mut index = self.lock_index()?;
        index.artifacts.insert(meta.id.clone(), meta.clone());
        self.persist_index(&index)?;
        Ok(meta)
    }

    /// Returns the metadata for `id`, or `None` when it is unknown.
    ///
    /// An invalid id is rejected with [`ZfError::Store`], never looked up.
    pub fn get_meta(&self, id: &str) -> Result<Option<ArtifactMeta>> {
        validate_id(id)?;
        let index = self.lock_index()?;
        Ok(index.artifacts.get(id).cloned())
    }

    /// Returns the metadata and bytes for `id`, or `None` when it is unknown.
    pub fn read_bytes(&self, id: &str) -> Result<Option<(ArtifactMeta, Vec<u8>)>> {
        let Some(meta) = self.get_meta(id)? else {
            return Ok(None);
        };
        let blob_path = self.dir.join(&meta.sha256);
        match std::fs::read(&blob_path) {
            Ok(bytes) => Ok(Some((meta, bytes))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Lists artifact metadata, oldest first, optionally only one run's.
    pub fn list(&self, run_id: Option<&str>) -> Result<Vec<ArtifactMeta>> {
        let index = self.lock_index()?;
        let mut metas: Vec<ArtifactMeta> = index
            .artifacts
            .values()
            .filter(|meta| match run_id {
                Some(run_id) => meta.run_id.as_deref() == Some(run_id),
                None => true,
            })
            .cloned()
            .collect();
        metas.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(metas)
    }

    /// Removes `id` and returns whether it existed.
    ///
    /// The blob file is removed only when no other artifact still references
    /// the same content digest.
    pub fn delete(&self, id: &str) -> Result<bool> {
        validate_id(id)?;
        let mut index = self.lock_index()?;
        let Some(removed) = index.artifacts.remove(id) else {
            return Ok(false);
        };
        let still_referenced = index
            .artifacts
            .values()
            .any(|meta| meta.sha256 == removed.sha256);
        if !still_referenced {
            let blob_path = self.dir.join(&removed.sha256);
            match std::fs::remove_file(&blob_path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        self.persist_index(&index)?;
        Ok(true)
    }

    fn lock_index(&self) -> Result<std::sync::MutexGuard<'_, ArtifactIndex>> {
        self.index
            .lock()
            .map_err(|_| ZfError::Store("artifact index lock poisoned".into()))
    }

    /// Writes `index` to `index.json` atomically (temp file + rename).
    fn persist_index(&self, index: &ArtifactIndex) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(index)?;
        let tmp = self
            .dir
            .join(format!(".{INDEX_FILE}.{}.tmp", Uuid::now_v7()));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, self.dir.join(INDEX_FILE))?;
        Ok(())
    }
}

/// Validates an artifact id: non-empty, bounded, and limited to
/// `[A-Za-z0-9_-]` so it can never contain path separators or `..`.
fn validate_id(id: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(ZfError::Store(format!("invalid artifact id `{id}`")))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push(HEX[(byte >> 4) as usize] as char);
        hex.push(HEX[(byte & 0x0f) as usize] as char);
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_store(dir: &Path) -> LocalArtifactStore {
        LocalArtifactStore::open(dir).unwrap()
    }

    #[test]
    fn roundtrip_dedups_by_sha256_and_persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_store(dir.path());

        let first = store
            .put(b"hello artifact", "text/plain", "hello.txt", Some("run-1"))
            .unwrap();
        assert_eq!(first.size_bytes, 14);
        assert_eq!(first.run_id.as_deref(), Some("run-1"));
        assert_eq!(first.filename, "hello.txt");
        assert_eq!(first.mime_type, "text/plain");

        // Same bytes uploaded again: same blob file, different id.
        let second = store
            .put(b"hello artifact", "text/plain", "copy.txt", None)
            .unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(first.sha256, second.sha256);
        let blob = dir.path().join(&first.sha256);
        assert!(blob.is_file(), "blob stored under its sha256");
        let blob_count = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name() != INDEX_FILE)
            .count();
        assert_eq!(blob_count, 1, "identical content shares one blob file");

        assert_eq!(store.get_meta(&first.id).unwrap(), Some(first.clone()));
        let (meta, bytes) = store.read_bytes(&second.id).unwrap().unwrap();
        assert_eq!(meta, second);
        assert_eq!(bytes, b"hello artifact");

        // Both entries survive a reopen; the index was persisted.
        let reopened = open_store(dir.path());
        assert_eq!(reopened.list(None).unwrap().len(), 2);
        assert_eq!(
            reopened.list(Some("run-1")).unwrap(),
            vec![first.clone()],
            "run filter keeps only that run's artifacts"
        );
        assert_eq!(
            reopened.get_meta(&first.id).unwrap(),
            Some(first.clone()),
            "metadata survives reopen"
        );

        // Deleting one upload keeps the shared blob alive for the other.
        assert!(reopened.delete(&first.id).unwrap());
        assert!(!reopened.delete(&first.id).unwrap());
        assert!(reopened.get_meta(&first.id).unwrap().is_none());
        assert!(reopened.read_bytes(&first.id).unwrap().is_none());
        assert_eq!(
            reopened.read_bytes(&second.id).unwrap().unwrap().1,
            b"hello artifact"
        );
    }

    #[test]
    fn rejects_blobs_over_the_size_cap() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_store(dir.path());

        let oversized = vec![0u8; MAX_ARTIFACT_BYTES + 1];
        let error = store
            .put(&oversized, "application/octet-stream", "big.bin", None)
            .unwrap_err();
        assert!(error.to_string().contains("too large"), "{error}");
        assert!(store.list(None).unwrap().is_empty(), "nothing was indexed");

        // Exactly at the cap is accepted.
        let at_cap = vec![0u8; MAX_ARTIFACT_BYTES];
        let meta = store
            .put(&at_cap, "application/octet-stream", "cap.bin", None)
            .unwrap();
        assert_eq!(meta.size_bytes, MAX_ARTIFACT_BYTES as u64);
        assert_eq!(store.list(None).unwrap().len(), 1);
    }

    #[test]
    fn rejects_path_traversal_and_malformed_ids() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_store(dir.path());
        let outside = dir.path().parent().unwrap().join("outside.txt");
        let _ = std::fs::remove_file(&outside);

        for bad in [
            "../outside.txt",
            "..",
            "a/b",
            "a\\b",
            "/etc/passwd",
            "",
            "has space",
            "null\0byte",
        ] {
            let error = store.get_meta(bad).unwrap_err();
            assert!(
                error.to_string().contains("invalid artifact id"),
                "id {bad:?} should be rejected, got {error}"
            );
            assert!(store.read_bytes(bad).is_err(), "read of {bad:?}");
            assert!(store.delete(bad).is_err(), "delete of {bad:?}");
        }

        // A valid upload still works and nothing was written outside the dir.
        let meta = store.put(b"ok", "text/plain", "ok.txt", None).unwrap();
        assert!(store.get_meta(&meta.id).unwrap().is_some());
        assert!(!outside.exists());
    }

    #[test]
    fn unknown_id_reads_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_store(dir.path());
        assert!(store.get_meta("art_missing").unwrap().is_none());
        assert!(store.read_bytes("art_missing").unwrap().is_none());
        assert!(!store.delete("art_missing").unwrap());
    }
}
