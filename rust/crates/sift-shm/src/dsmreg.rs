//! Dynamic shared memory directory layout and slot management helpers
//! (`src/core/runtime.h`).
//!
//! The binary layout of `DsmDirEnt` (72 bytes) and `DsmDir` (`8 + 72 * 1024`)
//! is frozen forever so libraries of different builds can safely inspect the
//! shared directory segment.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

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
    pub magic: AtomicU32,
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
    &buf[..buf.iter().position(|&b| b == 0).unwrap_or(buf.len())]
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
        self.pad = 0;
        for e in &mut self.ent {
            e.name = [0u8; DSM_NAME_LEN];
            e.build = [0u8; crate::SIFT_DSM_CODE_ID_BYTES];
            e.size = 0;
            e.handle = DSM_HANDLE_INVALID;
            e.users.store(0, Ordering::Relaxed);
        }
        self.magic.store(DSM_DIR_MAGIC, Ordering::Release);
    }

    /// Whether the directory was set up to the end by a library that uses this layout.
    pub fn is_ready(&self) -> bool {
        self.magic.load(Ordering::Acquire) == DSM_DIR_MAGIC
    }

    /// Whether nobody has set up the directory to the end: the segment starts as zeros and [`Self::init`] writes the magic last.
    pub fn is_unfinished(&self) -> bool {
        self.magic.load(Ordering::Acquire) == 0
    }

    /// Finds an active entry matching `(name, build)` and optional `size`
    /// (`size == 0` matches any size), scanning at most `limit` slots.
    pub fn find_index(&self, name: &[u8], build: &[u8], size: u64, limit: usize) -> Option<usize> {
        self.ent[..limit.min(DSM_DIR_ENTRIES)].iter().position(|e| {
            e.handle != DSM_HANDLE_INVALID
                && (size == 0 || e.size == size)
                && cbuf_bytes(&e.name) == name
                && cbuf_bytes(&e.build) == build
        })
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
    pub fn collect_idle_warm_build(&self, build: &[u8], dst_indices: &mut [usize; DSM_DIR_ENTRIES]) -> Option<usize> {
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
                dst_indices[n] = i;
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
    let mut matched = false;
    let mut token = Vec::with_capacity(64);
    let mut rest = spec.as_bytes();
    while !rest.is_empty() {
        let ws = rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
        rest = &rest[ws..];
        let Some((&b0, after0)) = rest.split_first() else {
            return false;
        };
        token.clear();
        if b0 == b'"' {
            rest = after0;
            let mut closed = false;
            while let Some((&b, tail)) = rest.split_first() {
                if b == b'"' {
                    if let Some(after_esc) = tail.strip_prefix(b"\"") {
                        token.push(b'"');
                        rest = after_esc;
                    } else {
                        rest = tail;
                        closed = true;
                        break;
                    }
                } else {
                    token.push(b);
                    rest = tail;
                }
            }
            if !closed {
                return false;
            }
        } else {
            let take = rest.iter().take_while(|&&b| b != b',' && !b.is_ascii_whitespace()).count();
            for &b in &rest[..take] {
                if b == b'"' {
                    return false;
                }
                token.push(b.to_ascii_lowercase());
            }
            rest = &rest[take..];
            if token.is_empty() {
                return false;
            }
        }
        let ws2 = rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
        rest = &rest[ws2..];
        if let Some((&sep, tail)) = rest.split_first() {
            if sep != b',' {
                return false;
            }
            rest = tail;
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
