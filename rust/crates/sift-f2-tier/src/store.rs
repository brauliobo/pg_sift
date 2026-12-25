//! Object store transport trait (`ObjectStore`), URI validator, in-memory
//! test/mock store (`InMemoryObjectStore`), and atomic local-directory store
//! (`LocalDirObjectStore`, `file://`) matching `src/col/f2/tier/io.c`.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use crate::crypto::sha256_hex;
use crate::wire::{key_ok, path_ok};
use crate::{TierError, TierResult};

/// Supported URI schemes for object storage backends.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TierScheme {
    File,
    S3,
    R2,
}

/// Parsed object store URI (`SiftTierUri` in `int.h`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TierUri {
    pub scheme: TierScheme,
    pub bucket: String,
    /// For `File`: absolute directory path; for `S3`/`R2`: prefix without leading/trailing `/`.
    pub path: String,
}

/// Parses and validates a `file://`, `s3://`, or `r2://` URI (`sift_tier_uri_parse`).
pub fn parse_uri(uri: &str) -> TierResult<TierUri> {
    if uri.is_empty() || uri.len() >= 480 {
        return Err(TierError::uri("the location is missing or too long"));
    }
    let (scheme, bucket, rest) = if let Some(r) = uri.strip_prefix("file://") {
        if !r.starts_with('/') {
            return Err(TierError::uri(
                "a file:// location is file:///absolute/directory",
            ));
        }
        (TierScheme::File, String::new(), r)
    } else if let Some(r) = uri
        .strip_prefix("s3://")
        .map(|s| (TierScheme::S3, s))
        .or_else(|| uri.strip_prefix("r2://").map(|s| (TierScheme::R2, s)))
    {
        let (scheme, after) = r;
        let (bkt, tail) = match after.find('/') {
            Some(pos) => (&after[..pos], &after[pos..]),
            None => (after, ""),
        };
        if bkt.len() < 3 || bkt.len() >= 64 {
            return Err(TierError::uri(
                "the location needs a bucket name of 3 to 63 characters",
            ));
        }
        if !bkt
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.'))
        {
            return Err(TierError::uri(
                "the bucket name has a character other than a-z, 0-9, '-' and '.'",
            ));
        }
        (scheme, bkt.to_owned(), tail)
    } else {
        return Err(TierError::uri(
            "the location must start with file://, s3:// or r2://",
        ));
    };

    if !path_ok(rest) {
        return Err(TierError::uri(
            "the location has a user, password, query, escape or a character other than letters, digits and . _ - /, or has '..' or '//'",
        ));
    }

    let mut path = rest.to_owned();
    while path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    if scheme != TierScheme::File && path.starts_with('/') {
        path.remove(0);
    }
    Ok(TierUri {
        scheme,
        bucket,
        path,
    })
}

/// Validates a tier location URI (`sift_tier_uri_check`).
pub fn uri_check(uri: &str) -> TierResult<()> {
    parse_uri(uri).map(|_| ())
}

/// Metadata returned by `put` and `head` (`SiftTierObjInfo`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ObjectInfo {
    pub len: u64,
    pub etag: String,
}

/// Single byte-range GET descriptor (`SiftTierRangeGet`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RangeGet<'a> {
    pub key: &'a str,
    pub off: u64,
    pub len: u64,
}

/// One page of keys returned by `ObjectStore::list_prefix`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ListPage {
    pub keys: Vec<String>,
    pub next_cursor: Option<String>,
}

/// Telemetry counters tracked by `InMemoryObjectStore`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct StoreStats {
    pub puts: u64,
    pub put_bytes: u64,
    pub gets: u64,
    pub batch_calls: u64,
    pub get_bytes: u64,
    pub heads: u64,
    pub deletes: u64,
    pub lists: u64,
}

/// Abstract object storage backend (`SiftTierBackendOps`).
pub trait ObjectStore {
    /// True for a local filesystem store where uploads are verified by read-back.
    fn is_local(&self) -> bool;

    /// Stores `data` atomically under `key`. `sha256_hex` is the 64-hex SHA-256.
    fn put(&self, key: &str, data: &[u8], sha256_hex: &str) -> TierResult<ObjectInfo>;

    /// Reads exactly `len` bytes starting at `off`. Short reads return `Corrupt`.
    fn get_range(&self, key: &str, off: u64, len: u64) -> TierResult<Vec<u8>>;

    /// Reads multiple byte ranges (may be pipelined/batched by implementations).
    fn get_ranges(&self, gets: &[RangeGet<'_>]) -> TierResult<Vec<Vec<u8>>> {
        let mut out = Vec::with_capacity(gets.len());
        for g in gets {
            out.push(self.get_range(g.key, g.off, g.len)?);
        }
        Ok(out)
    }

    /// Returns object byte length and ETag, or `NotFound`.
    fn head(&self, key: &str) -> TierResult<ObjectInfo>;

    /// Deletes `key`. Deleting a missing object succeeds.
    fn delete(&self, key: &str) -> TierResult<()>;

    /// Lists keys beginning with `prefix`, paginated via `cursor` and `max_keys`.
    fn list_prefix(
        &self,
        prefix: &str,
        cursor: Option<&str>,
        max_keys: usize,
    ) -> TierResult<ListPage>;
}

// ---------------------------------------------------------------------------
// InMemoryObjectStore
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct MemStoreInner {
    objects: BTreeMap<String, (Vec<u8>, String)>,
    stats: StoreStats,
    local: bool,
}

/// Thread-safe in-memory `ObjectStore` with exact GET/byte telemetry and
/// optional fault/corruption injection for tests.
#[derive(Debug, Default)]
pub struct InMemoryObjectStore {
    inner: Mutex<MemStoreInner>,
}

impl InMemoryObjectStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an in-memory store configured with `is_local = true`.
    pub fn new_local() -> Self {
        Self {
            inner: Mutex::new(MemStoreInner {
                objects: BTreeMap::new(),
                stats: StoreStats::default(),
                local: true,
            }),
        }
    }

    pub fn stats(&self) -> StoreStats {
        self.inner
            .lock()
            .map(|g| g.stats)
            .unwrap_or_else(|e| e.into_inner().stats)
    }

    pub fn reset_stats(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.stats = StoreStats::default();
    }

    /// Mutates one byte in-place to simulate silent bit-rot in tests.
    pub fn corrupt_byte(&self, key: &str, off: usize, xor_mask: u8) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((data, _)) = g.objects.get_mut(key)
            && off < data.len()
        {
            data[off] ^= xor_mask;
            return true;
        }
        false
    }

    /// Truncates an object to `new_len` bytes to simulate truncation corruption.
    pub fn truncate_object(&self, key: &str, new_len: usize) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((data, _)) = g.objects.get_mut(key) {
            data.truncate(new_len);
            return true;
        }
        false
    }

    fn read_slice_locked(
        objects: &BTreeMap<String, (Vec<u8>, String)>,
        key: &str,
        off: u64,
        len: u64,
    ) -> TierResult<Vec<u8>> {
        let (data, _) = objects
            .get(key)
            .ok_or_else(|| TierError::not_found(format!("object {key} not found")))?;
        if len == 0 {
            return Ok(Vec::new());
        }
        let end = off
            .checked_add(len)
            .ok_or_else(|| TierError::arg("range offset overflow"))?;
        if end > data.len() as u64 {
            return Err(TierError::corrupt(format!(
                "object {key} ends before byte {end}"
            )));
        }
        Ok(data[off as usize..end as usize].to_vec())
    }
}

impl ObjectStore for InMemoryObjectStore {
    fn is_local(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).local
    }

    fn put(&self, key: &str, data: &[u8], sha256_hex_in: &str) -> TierResult<ObjectInfo> {
        if !key_ok(key) {
            return Err(TierError::arg(format!("{key} is not an object name")));
        }
        let etag = if sha256_hex_in.len() >= 24 {
            sha256_hex_in[..24].to_owned()
        } else {
            sha256_hex(data)[..24].to_owned()
        };
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.stats.puts += 1;
        g.stats.put_bytes += data.len() as u64;
        g.objects
            .insert(key.to_owned(), (data.to_vec(), etag.clone()));
        Ok(ObjectInfo {
            len: data.len() as u64,
            etag,
        })
    }

    fn get_range(&self, key: &str, off: u64, len: u64) -> TierResult<Vec<u8>> {
        if !key_ok(key) {
            return Err(TierError::arg(format!("{key} is not an object name")));
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.stats.gets += 1;
        g.stats.get_bytes += len;
        Self::read_slice_locked(&g.objects, key, off, len)
    }

    fn get_ranges(&self, gets: &[RangeGet<'_>]) -> TierResult<Vec<Vec<u8>>> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if gets.len() > 1 {
            g.stats.batch_calls += 1;
        }
        let mut out = Vec::with_capacity(gets.len());
        for req in gets {
            if !key_ok(req.key) {
                return Err(TierError::arg(format!("{} is not an object name", req.key)));
            }
            g.stats.gets += 1;
            g.stats.get_bytes += req.len;
            out.push(Self::read_slice_locked(
                &g.objects, req.key, req.off, req.len,
            )?);
        }
        Ok(out)
    }

    fn head(&self, key: &str) -> TierResult<ObjectInfo> {
        if !key_ok(key) {
            return Err(TierError::arg(format!("{key} is not an object name")));
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.stats.heads += 1;
        match g.objects.get(key) {
            Some((data, etag)) => Ok(ObjectInfo {
                len: data.len() as u64,
                etag: etag.clone(),
            }),
            None => Err(TierError::not_found(format!("object {key} not found"))),
        }
    }

    fn delete(&self, key: &str) -> TierResult<()> {
        if !key_ok(key) {
            return Err(TierError::arg(format!("{key} is not an object name")));
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.stats.deletes += 1;
        g.objects.remove(key);
        Ok(())
    }

    fn list_prefix(
        &self,
        prefix: &str,
        cursor: Option<&str>,
        max_keys: usize,
    ) -> TierResult<ListPage> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.stats.lists += 1;
        let limit = max_keys.max(1);
        let mut keys = Vec::new();
        let mut next_cursor = None;

        for k in g.objects.keys() {
            if !k.starts_with(prefix) {
                continue;
            }
            if let Some(after) = cursor
                && k.as_str() <= after
            {
                continue;
            }
            if keys.len() == limit {
                next_cursor = keys.last().cloned();
                break;
            }
            keys.push(k.clone());
        }
        Ok(ListPage { keys, next_cursor })
    }
}

// ---------------------------------------------------------------------------
// LocalDirObjectStore (`file://` backend matching `src/col/f2/tier/io.c`)
// ---------------------------------------------------------------------------

static TMP_SERIAL: AtomicU64 = AtomicU64::new(0);

/// Atomically creates `<path>.tmp.<pid>.<serial>`, runs `write_fn`, optionally
/// calls `sync_all`, and renames into `path`, removing the temp file on error.
pub(crate) fn atomic_write_file(
    path: &Path,
    sync: bool,
    write_fn: impl FnOnce(&mut File) -> TierResult<()>,
) -> TierResult<fs::Metadata> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let serial = TMP_SERIAL.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let base = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp_path = path.with_file_name(format!("{base}.tmp.{pid}.{serial}"));
    let res = (|| -> TierResult<fs::Metadata> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        write_fn(&mut f)?;
        if sync {
            f.sync_all()?;
        }
        Ok(f.metadata()?)
    })();
    let meta = match res {
        Ok(m) => m,
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    };
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(meta)
}

/// Local filesystem `ObjectStore` (`file:///abs/dir`) with atomic temp-file
/// write + fsync + rename and path-traversal protection.
#[derive(Debug)]
pub struct LocalDirObjectStore {
    root: PathBuf,
}

impl LocalDirObjectStore {
    pub fn open(dir: impl AsRef<Path>) -> TierResult<Self> {
        let root = dir.as_ref().to_path_buf();
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, key: &str) -> TierResult<PathBuf> {
        if !key_ok(key) {
            return Err(TierError::arg(format!("{key} is not an object name")));
        }
        Ok(self.root.join(key))
    }

    fn etag_for_meta(meta: &fs::Metadata) -> String {
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .unwrap_or_default();
        format!(
            "f{:x}-{:x}-{:x}",
            meta.len(),
            mtime.as_secs(),
            mtime.subsec_nanos()
        )
    }
}

impl ObjectStore for LocalDirObjectStore {
    fn is_local(&self) -> bool {
        true
    }

    fn put(&self, key: &str, data: &[u8], _sha256_hex: &str) -> TierResult<ObjectInfo> {
        let path = self.resolve(key)?;
        let meta = atomic_write_file(&path, true, |f| {
            f.write_all(data)?;
            Ok(())
        })?;
        Ok(ObjectInfo {
            len: meta.len(),
            etag: Self::etag_for_meta(&meta),
        })
    }

    fn get_range(&self, key: &str, off: u64, len: u64) -> TierResult<Vec<u8>> {
        let path = self.resolve(key)?;
        let mut file = File::open(&path)?;
        if len == 0 {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(off))?;
        let mut buf = vec![0u8; len as usize];
        let mut filled = 0usize;
        while filled < buf.len() {
            let n = file.read(&mut buf[filled..])?;
            if n == 0 {
                return Err(TierError::corrupt(format!(
                    "object {key} ends before byte {}",
                    off + filled as u64
                )));
            }
            filled += n;
        }
        Ok(buf)
    }

    fn head(&self, key: &str) -> TierResult<ObjectInfo> {
        let path = self.resolve(key)?;
        let meta = fs::metadata(&path)?;
        Ok(ObjectInfo {
            len: meta.len(),
            etag: Self::etag_for_meta(&meta),
        })
    }

    fn delete(&self, key: &str) -> TierResult<()> {
        let path = self.resolve(key)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn list_prefix(
        &self,
        prefix: &str,
        cursor: Option<&str>,
        max_keys: usize,
    ) -> TierResult<ListPage> {
        let (dir_rel, slash_prefix) = match prefix.rfind('/') {
            Some(pos) => (&prefix[..pos], true),
            None => ("", false),
        };
        let dir_path = if dir_rel.is_empty() {
            self.root.clone()
        } else {
            self.root.join(dir_rel)
        };
        let entries = match fs::read_dir(&dir_path) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ListPage::default());
            }
            Err(e) => return Err(e.into()),
        };

        let mut matched = Vec::new();
        for entry in entries {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let full_key = if slash_prefix {
                format!("{dir_rel}/{name}")
            } else {
                name
            };
            if full_key.starts_with(prefix) && key_ok(&full_key) {
                if let Some(after) = cursor
                    && full_key.as_str() <= after
                {
                    continue;
                }
                matched.push(full_key);
            }
        }
        matched.sort();
        let limit = max_keys.max(1);
        let next_cursor = if matched.len() > limit {
            matched.truncate(limit);
            matched.last().cloned()
        } else {
            None
        };
        Ok(ListPage {
            keys: matched,
            next_cursor,
        })
    }
}
