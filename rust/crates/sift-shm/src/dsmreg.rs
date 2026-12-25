//! Dynamic shared memory directory layout and slot management helpers
//! (`src/core/shm/dsmreg.h`).
//!
//! The binary layout of `DsmDirEnt` (72 bytes) and `DsmDir` (`8 + 72 * 1024`)
//! is frozen forever so libraries of different builds can safely inspect the
//! shared directory segment.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Frozen directory segment name in PostgreSQL's DSM registry.
pub const DSM_DIR_NAME: &str = "pg_sift_dsm_dir";
/// Frozen directory layout magic (`"SIFT"`).
pub const DSM_DIR_MAGIC: u32 = 0x5349_4654;
/// Frozen number of slots in the shared directory.
pub const DSM_DIR_ENTRIES: usize = 1024;
/// Maximum byte length (including NUL) of a shared table name.
pub const DSM_NAME_LEN: usize = 40;
/// Invalid PostgreSQL `dsm_handle` sentinel (`DSM_HANDLE_INVALID == 0`).
pub const DSM_HANDLE_INVALID: u32 = 0;

/// Retention bit: entry backs a warm DSA control table whose handle sits in
/// the first cache-line-aligned word of the segment.
pub const DSM_DIR_WARM_DSA: u32 = 1u32 << 31;
/// Retention bit: entry backs a warm ledger table retained with its build.
pub const DSM_DIR_WARM_LEDGER: u32 = 1u32 << 30;
/// Mask of all warm-retention flag bits stored in the top bits of `users`.
pub const DSM_DIR_WARM_BITS: u32 = DSM_DIR_WARM_DSA | DSM_DIR_WARM_LEDGER;

/// Number of dynamic mapped-byte side-table entries.
pub const DSM_DYN_MAX: usize = 8;

/// Frozen 72-byte directory entry matching C `DirEnt` in `dsmreg.c`.
#[repr(C)]
#[derive(Debug)]
pub struct DsmDirEnt {
    pub name: [u8; DSM_NAME_LEN],
    pub build: [u8; crate::SIFT_DSM_CODE_ID_BYTES],
    pub size: u64,
    pub handle: u32,
    pub users: AtomicU32,
}

/// Frozen shared directory matching C `Dir` in `dsmreg.c`.
#[repr(C)]
#[derive(Debug)]
pub struct DsmDir {
    pub magic: u32,
    pub pad: u32,
    pub ent: [DsmDirEnt; DSM_DIR_ENTRIES],
}

/// Dynamic DSA mapped-byte side-table entry matching C `DsmDynBytes`.
#[repr(C)]
#[derive(Debug)]
pub struct DsmDynBytes {
    pub name: [u8; DSM_NAME_LEN],
    pub bytes: AtomicU64,
}

const _: () = {
    assert!(core::mem::size_of::<DsmDirEnt>() == 72);
    assert!(core::mem::size_of::<DsmDir>() == 8 + 72 * DSM_DIR_ENTRIES);
};

/// Returns the NUL-terminated prefix slice of a fixed C string buffer.
#[inline]
pub fn cbuf_bytes(buf: &[u8]) -> &[u8] {
    let mut len = 0usize;
    while len < buf.len() && buf[len] != 0 {
        len += 1;
    }
    &buf[..len]
}

/// Copies `src` into fixed C string buffer `dst`, always NUL-terminating.
#[inline]
pub fn cbuf_copy(dst: &mut [u8], src: &[u8]) {
    if dst.is_empty() {
        return;
    }
    let max_copy = dst.len() - 1;
    let copy_len = src.len().min(max_copy);
    dst[..copy_len].copy_from_slice(&src[..copy_len]);
    dst[copy_len] = 0;
}

impl DsmDir {
    /// Initializes a freshly allocated shared directory segment.
    pub fn init(&mut self) {
        self.magic = DSM_DIR_MAGIC;
        self.pad = 0;
        for e in &mut self.ent {
            e.name = [0u8; DSM_NAME_LEN];
            e.build = [0u8; crate::SIFT_DSM_CODE_ID_BYTES];
            e.size = 0;
            e.handle = DSM_HANDLE_INVALID;
            e.users.store(0, Ordering::Relaxed);
        }
    }

    /// Finds an active entry matching `(name, build)` and optional `size`
    /// (`size == 0` matches any size), scanning at most `limit` slots.
    pub fn find_index(&self, name: &[u8], build: &[u8], size: u64, limit: usize) -> Option<usize> {
        let n = limit.min(DSM_DIR_ENTRIES);
        for i in 0..n {
            let e = &self.ent[i];
            if e.handle != DSM_HANDLE_INVALID
                && (size == 0 || e.size == size)
                && cbuf_bytes(&e.name) == name
                && cbuf_bytes(&e.build) == build
            {
                return Some(i);
            }
        }
        None
    }

    /// Picks a free slot or an idle (`users == 0`) slot within `limit`.
    /// Returns `Some((index, Some(evicted_handle)))` if an idle slot must be
    /// unpinned first, `Some((index, None))` for an already-free slot, or
    /// `None` if all slots are mapped.
    pub fn claim_slot(&self, limit: usize) -> Option<(usize, Option<u32>)> {
        let n = limit.min(DSM_DIR_ENTRIES);
        let mut idle: Option<(usize, u32)> = None;
        for i in 0..n {
            let e = &self.ent[i];
            if e.handle == DSM_HANDLE_INVALID {
                return Some((i, None));
            }
            if idle.is_none() && e.users.load(Ordering::Relaxed) == 0 {
                idle = Some((i, e.handle));
            }
        }
        idle.map(|(idx, handle)| (idx, Some(handle)))
    }

    /// Checks whether all entries of `build` have zero non-warm users; if so,
    /// fills `out_indices` with every warm-retained slot belonging to `build`
    /// and returns `Some(count)`. Returns `None` if any backend still maps an
    /// entry of `build`.
    pub fn collect_idle_warm_build(
        &self,
        build: &[u8],
        out_indices: &mut [usize; DSM_DIR_ENTRIES],
    ) -> Option<usize> {
        let mut n = 0usize;
        for (i, e) in self.ent.iter().enumerate() {
            if e.handle == DSM_HANDLE_INVALID || cbuf_bytes(&e.build) != build {
                continue;
            }
            let users = e.users.load(Ordering::Relaxed);
            if (users & !DSM_DIR_WARM_BITS) != 0 {
                return None;
            }
            if users != 0 {
                out_indices[n] = i;
                n += 1;
            }
        }
        Some(n)
    }

    /// Tests whether slot `idx` is an unmapped stale entry that `dir_reap`
    /// should immediately unpin (when `users == 0` and either another build or
    /// same build + same name + different size).
    pub fn is_plain_reapable(&self, idx: usize, name: &[u8], build: &[u8], size: u64) -> bool {
        let e = &self.ent[idx];
        if e.handle == DSM_HANDLE_INVALID {
            return false;
        }
        let users = e.users.load(Ordering::Relaxed);
        if users != 0 {
            return false;
        }
        let stale_build = cbuf_bytes(&e.build) != build;
        stale_build || (cbuf_bytes(&e.name) == name && e.size != size)
    }
}

/// Evaluates `sift.test_dsm_fail` fault-injection spec against `table_name`.
///
/// Comma-separated list of tokens (ASCII whitespace trimmed around tokens;
/// double-quoted tokens supported as in PostgreSQL `SplitIdentifierString`
/// lowercasing unquoted ASCII letters). A `"bgworker:"` prefix restricts the
/// match to background workers (`is_bgworker == true`).
pub fn test_dsm_fail_matches(spec: &str, table_name: &str, is_bgworker: bool) -> bool {
    if spec.is_empty() {
        return false;
    }
    let bytes = spec.as_bytes();
    let mut pos = 0usize;
    let mut matched = false;
    let mut token = Vec::with_capacity(64);
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            return false;
        }
        token.clear();
        if bytes[pos] == b'"' {
            pos += 1;
            let mut closed = false;
            while pos < bytes.len() {
                if bytes[pos] == b'"' {
                    if pos + 1 < bytes.len() && bytes[pos + 1] == b'"' {
                        token.push(b'"');
                        pos += 2;
                    } else {
                        pos += 1;
                        closed = true;
                        break;
                    }
                } else {
                    token.push(bytes[pos]);
                    pos += 1;
                }
            }
            if !closed {
                return false;
            }
        } else {
            while pos < bytes.len() && bytes[pos] != b',' && !bytes[pos].is_ascii_whitespace() {
                if bytes[pos] == b'"' {
                    return false;
                }
                token.push(bytes[pos].to_ascii_lowercase());
                pos += 1;
            }
            if token.is_empty() {
                return false;
            }
        }
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < bytes.len() {
            if bytes[pos] != b',' {
                return false;
            }
            pos += 1;
        }
        if let Ok(part) = core::str::from_utf8(&token) {
            if let Some(rest) = part.strip_prefix("bgworker:") {
                if is_bgworker && table_name.contains(rest) {
                    matched = true;
                }
            } else if table_name.contains(part) {
                matched = true;
            }
        }
    }
    matched
}

/// Looks up recorded dynamic DSA mapped bytes for `raw_name` by prefix match.
pub fn dyn_bytes_lookup(table: &[DsmDynBytes; DSM_DYN_MAX], raw_name: &[u8]) -> u64 {
    for entry in table {
        let key = cbuf_bytes(&entry.name);
        if !key.is_empty() && raw_name.starts_with(key) {
            return entry.bytes.load(Ordering::Relaxed);
        }
    }
    0
}
