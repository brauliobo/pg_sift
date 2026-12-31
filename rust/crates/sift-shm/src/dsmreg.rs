//! Dynamic shared memory directory layout and slot management helpers
//! (`src/core/runtime.h`).
//!
//! The binary layout of `DsmDirEnt` (72 bytes) and `DsmDir` (`8 + 72 * 1024`)
//! is frozen forever so libraries of different builds can safely inspect the
//! shared directory segment.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Frozen directory layout magic (`"SIFT"`).
pub const DSM_DIR_MAGIC: u32 = 0x5349_4654;
/// Frozen number of entries in the shared directory.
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

/// A C string in shared memory that a process may read while another one writes it.
#[repr(transparent)]
#[derive(Debug)]
pub struct SharedName<const WORDS: usize>([AtomicU64; WORDS]);

impl<const WORDS: usize> SharedName<WORDS> {
    /// The bytes before the NUL.
    pub fn text(&self) -> impl Iterator<Item = u8> + '_ {
        self.0.iter().flat_map(|word| word.load(Ordering::Relaxed).to_ne_bytes()).take_while(|&b| b != 0)
    }

    pub fn is(&self, name: &[u8]) -> bool {
        self.text().eq(name.iter().copied())
    }

    /// Keeps what fits before the NUL.
    pub fn set(&self, name: &[u8]) {
        let mut bytes = name.iter().copied().take(WORDS * 8 - 1).chain(core::iter::repeat(0));
        for word in &self.0 {
            word.store(u64::from_ne_bytes(core::array::from_fn(|_| bytes.next().unwrap_or(0))), Ordering::Relaxed);
        }
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr().cast()
    }
}

/// Directory entry of 72 bytes. The holder of the exclusive lock changes it; `users` changes at any time.
#[repr(C)]
#[derive(Debug)]
pub struct DsmDirEnt {
    pub name: SharedName<{ DSM_NAME_LEN / 8 }>,
    pub build: SharedName<{ crate::SIFT_DSM_CODE_ID_BYTES / 8 }>,
    pub size: AtomicU64,
    pub handle: AtomicU32,
    pub users: AtomicU32,
}

/// The shared directory. All-zero bytes are a directory that nobody has set up.
#[repr(C)]
#[derive(Debug)]
pub struct DsmDir {
    pub magic: AtomicU32,
    pub pad: u32,
    pub ent: [DsmDirEnt; DSM_DIR_ENTRIES],
}

/// The bytes that a table has mapped besides its segment.
#[repr(C)]
#[derive(Debug)]
pub struct DsmDynBytes {
    pub name: SharedName<{ DSM_NAME_LEN / 8 }>,
    pub bytes: AtomicU64,
}

const _: () = {
    assert!(core::mem::size_of::<DsmDirEnt>() == 72);
    assert!(core::mem::size_of::<DsmDir>() == 8 + 72 * DSM_DIR_ENTRIES);
};

impl DsmDirEnt {
    /// The segment of the table, or `None` when the entry is free.
    pub fn segment(&self) -> Option<u32> {
        Some(self.handle.load(Ordering::Relaxed)).filter(|&handle| handle != DSM_HANDLE_INVALID)
    }

    pub fn is_idle(&self) -> bool {
        self.users.load(Ordering::Relaxed) == 0
    }

    /// Whether a process uses the table, besides the bits that keep it warm.
    pub fn is_mapped(&self) -> bool {
        self.users.load(Ordering::Relaxed) & !DSM_DIR_WARM_BITS != 0
    }

    /// Whether this is a table without users that nobody will ask for again: of another build, or of another size
    /// than the table `name` has now.
    pub fn is_stale(&self, name: &[u8], build: &[u8], size: u64) -> bool {
        self.segment().is_some()
            && self.is_idle()
            && (!self.build.is(build) || (self.name.is(name) && self.size.load(Ordering::Relaxed) != size))
    }

    pub fn free(&self) {
        self.handle.store(DSM_HANDLE_INVALID, Ordering::Relaxed);
    }

    pub fn fill(&self, name: &[u8], build: &[u8], size: u64, handle: u32) {
        self.name.set(name);
        self.build.set(build);
        self.size.store(size, Ordering::Relaxed);
        self.handle.store(handle, Ordering::Relaxed);
    }
}

impl DsmDir {
    /// Makes an empty directory. Processes accept it when the magic is written, which comes last.
    pub fn init(&self) {
        for e in &self.ent {
            e.fill(b"", b"", 0, DSM_HANDLE_INVALID);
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

    /// Finds the table `(name, build)` in the first `limit` entries. A `size` of 0 matches every size.
    pub fn find(&self, name: &[u8], build: &[u8], size: u64, limit: usize) -> Option<&DsmDirEnt> {
        self.ent.iter().take(limit).find(|e| {
            e.segment().is_some()
                && (size == 0 || e.size.load(Ordering::Relaxed) == size)
                && e.name.is(name)
                && e.build.is(build)
        })
    }

    /// A free entry of the first `limit`, or else one that no process uses. `None` when all are in use.
    pub fn claim(&self, limit: usize) -> Option<&DsmDirEnt> {
        let entries = || self.ent.iter().take(limit);
        entries().find(|e| e.segment().is_none()).or_else(|| entries().find(|e| e.is_idle()))
    }

    /// The entries of `build` that are only kept warm, or none while a process still uses a table of `build`.
    pub fn idle_warm_build(&self, build: &[u8]) -> Vec<&DsmDirEnt> {
        let tables = || self.ent.iter().filter(|e| e.segment().is_some() && e.build.is(build));
        if tables().any(DsmDirEnt::is_mapped) { Vec::new() } else { tables().filter(|e| !e.is_idle()).collect() }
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

/// The bytes that the table `name` has mapped besides its segment; entries match by prefix.
pub fn dyn_bytes_lookup(table: &[DsmDynBytes; DSM_DYN_MAX], name: &[u8]) -> u64 {
    let of = |entry: &&DsmDynBytes| {
        let key: Vec<u8> = entry.name.text().collect();
        !key.is_empty() && name.starts_with(&key)
    };
    table.iter().find(of).map_or(0, |entry| entry.bytes.load(Ordering::Relaxed))
}
