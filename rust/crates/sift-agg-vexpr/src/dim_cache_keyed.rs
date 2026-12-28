//! Safe keyed dimension cache hashing, scope-set LRU/race state machine,
//! SHM probe packing/validation, and per-scan local probe cache moved out of
//! `src/agg/dim_cache_keyed.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use sift_shred::hash::sift_term_hash64;

pub const KEYED_SCOPE_SETS: usize = 64;
pub const KEYED_SCOPE_WAYS: usize = 8;
pub const KEYED_INLINE_CAP: usize = 512;

pub use sift_abi::hash::{SIFT_FIB64, fmix64, fold64};

const PG_FIRST_NORMAL_OID: u32 = 16384;
const PG_RECORD_OID: u32 = 2249;
const PG_RECORD_ARRAY_OID: u32 = 2287;

/// Safe value copy of PostgreSQL `RelFileLocator`.
pub use sift_abi::ffi::CRelFileLocator as RelLoc;

/// Safe value copy of `SiftConnStamp`.
pub use sift_abi::ffi::CSiftConnStamp as ConnStamp;

/// Safe value copy of `ShmKeyedScopeKey`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeKey {
    pub sig_h1: u64,
    pub sig_h2: u64,
    pub heap_loc: RelLoc,
    pub btree_loc: RelLoc,
    pub index_loc: RelLoc,
}

/// Safe value copy of `ShmKeyedScope`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeSlot {
    pub used: bool,
    pub key: ScopeKey,
    pub generation: u64,
    pub expr_epoch: u64,
    pub type_epoch: u64,
    pub stamp: ConnStamp,
    pub last_used: u64,
}

/// Per-attribute tuple-descriptor fields folded into `ScopeKey`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeAttrDesc {
    pub atttypid: u32,
    pub atttypmod: i32,
    pub attcollation: u32,
    pub attnotnull: bool,
    pub attisdropped: bool,
    pub atthasdef: bool,
    pub atthasmissing: bool,
    pub attgenerated: u8,
    pub attidentity: u8,
}

#[derive(Debug)]
pub struct BuildScopeKeyArgs<'a0> {
    pub h1: u64,
    pub h2: u64,
    pub natts: i32,
    pub tdtypeid: u32,
    pub tdtypmod: i32,
    pub num_defval: u32,
    pub attrs: &'a0 [ScopeAttrDesc],
    pub heap_loc: RelLoc,
    pub btree_loc: RelLoc,
    pub index_loc: RelLoc,
}
/// Folds `TupleDesc` header and attributes into `(h1, h2)` and builds `(ScopeKey, set_idx)`.
pub fn build_scope_key(
    BuildScopeKeyArgs {
        mut h1,
        mut h2,
        natts,
        tdtypeid,
        tdtypmod,
        num_defval,
        attrs,
        heap_loc,
        btree_loc,
        index_loc,
    }: BuildScopeKeyArgs<'_>,
) -> (ScopeKey, u32) {
    h1 = fold64(h1, ((natts as u64) << 32) | u64::from(tdtypeid));
    h2 = fold64(
        h2,
        (u64::from(tdtypmod as u32) << 32) | u64::from(num_defval),
    );
    for a in attrs {
        let w1 = (u64::from(a.atttypid) << 32) | u64::from(a.atttypmod as u32);
        let w2 = (u64::from(a.attcollation) << 16)
            | u64::from(a.attnotnull)
            | (u64::from(a.attisdropped) << 1)
            | (u64::from(a.atthasdef) << 2)
            | (u64::from(a.atthasmissing) << 3)
            | (u64::from(a.attgenerated) << 4)
            | (u64::from(a.attidentity) << 12);
        h1 = fold64(h1, w1);
        h2 = fold64(h2, w2);
    }
    let key = ScopeKey {
        sig_h1: fmix64(h1),
        sig_h2: fmix64(h2),
        heap_loc,
        btree_loc,
        index_loc,
    };
    let set_idx = scope_set_index(&key);
    (key, set_idx)
}

/// Computes the 64-way set index for a [`ScopeKey`].
#[inline]
pub(crate) const fn scope_set_index(k: &ScopeKey) -> u32 {
    let mut h = fold64(k.sig_h1, k.sig_h2);
    h = fold64(
        h,
        ((k.btree_loc.db_oid as u64) << 32) | (k.btree_loc.rel_number as u64),
    );
    h = fold64(
        h,
        ((k.heap_loc.spc_oid as u64) << 32) | (k.heap_loc.rel_number as u64),
    );
    (fmix64(h) & ((KEYED_SCOPE_SETS - 1) as u64)) as u32
}

/// Computes the 64-bit hash of a `ShmKeyedProbeKey`.
#[inline]
pub const fn probe_key_hash(generation: u64, key_h1: u64, key_h2: u64) -> u64 {
    fmix64(fold64(fold64(generation, key_h1), key_h2))
}

/// Shared-lock lookup across the 8 ways of one scope set.
pub fn find_scope(
    ways: &[ScopeSlot; KEYED_SCOPE_WAYS],
    skey: &ScopeKey,
    cur_expr: u64,
    cur_type: u64,
    type_sensitive: bool,
) -> Option<(u64, ConnStamp)> {
    for sc in ways {
        if sc.used && sc.key == *skey {
            if sc.expr_epoch == cur_expr && (!type_sensitive || sc.type_epoch == cur_type) {
                return Some((sc.generation, sc.stamp));
            }
            return None;
        }
    }
    None
}

/// Decision for exclusive-lock scope-table upsert (`keyed_shm_open`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ScopeUpsertPlan {
    /// Another backend updated the same scope concurrently; check readability outside lock.
    CheckRaced {
        raced_gen: u64,
        raced_stamp: ConnStamp,
    },
    /// Claim `way` with a fresh generation & tick.
    Install { way: usize, replace_key: bool },
}

/// Plans an exclusive-lock scope-set upsert (match check, race check, or LRU victim selection).
pub fn plan_scope_upsert(
    ways: &[ScopeSlot; KEYED_SCOPE_WAYS],
    skey: &ScopeKey,
    cur_expr: u64,
    cur_type: u64,
    type_sensitive: bool,
    stale_gen: u64,
) -> ScopeUpsertPlan {
    let mut victim = 0usize;
    let mut oldest = u64::MAX;
    let mut matched = None;

    for (w, sc) in ways.iter().enumerate() {
        if sc.used && sc.key == *skey {
            matched = Some(w);
            break;
        }
        if !sc.used {
            victim = w;
            oldest = 0;
        } else if sc.last_used < oldest {
            victim = w;
            oldest = sc.last_used;
        }
    }

    if let Some(m) = matched {
        let sc = &ways[m];
        if sc.expr_epoch == cur_expr
            && (!type_sensitive || sc.type_epoch == cur_type)
            && sc.generation != stale_gen
        {
            return ScopeUpsertPlan::CheckRaced {
                raced_gen: sc.generation,
                raced_stamp: sc.stamp,
            };
        }
        return ScopeUpsertPlan::Install {
            way: m,
            replace_key: false,
        };
    }

    ScopeUpsertPlan::Install {
        way: victim,
        replace_key: true,
    }
}

#[derive(Debug)]
pub struct ApplyScopeInstallArgs<'a0> {
    pub slot: &'a0 mut ScopeSlot,
    pub skey: ScopeKey,
    pub replace_key: bool,
    pub new_gen: u64,
    pub cur_expr: u64,
    pub cur_type: u64,
    pub stamp: ConnStamp,
    pub tick: u64,
}
/// Applies an `Install` plan to `slot`.
#[inline]
pub fn apply_scope_install(
    ApplyScopeInstallArgs {
        slot,
        skey,
        replace_key,
        new_gen,
        cur_expr,
        cur_type,
        stamp,
        tick,
    }: ApplyScopeInstallArgs<'_>,
) {
    if replace_key {
        slot.used = true;
        slot.key = skey;
    }
    slot.generation = new_gen;
    slot.expr_epoch = cur_expr;
    slot.type_epoch = cur_type;
    slot.stamp = stamp;
    slot.last_used = tick;
}

/// Returns `true` if `typid` is a custom/domain/record type requiring `type_epoch` tracking.
#[inline]
pub const fn is_custom_type_oid(typid: u32) -> bool {
    typid >= PG_FIRST_NORMAL_OID || typid == PG_RECORD_OID || typid == PG_RECORD_ARRAY_OID
}

/// Validates and unpacks a `ShmKeyedProbeVal` payload against the expected `key` bytes.
///
/// Returns `None` on hash collision or malformed length, `Some(None)` for a cached
/// negative (NULL) hit, or `Some(Some(row_bytes))` for a cached positive hit.
pub fn unpack_shm_probe_val<'a>(
    key: &[u8],
    key_len: u16,
    row_len: u16,
    has_row: u8,
    data: &'a [u8],
) -> Option<Option<&'a [u8]>> {
    let kl = usize::from(key_len);
    let rl = usize::from(row_len);
    if kl != key.len() || kl + rl > KEYED_INLINE_CAP || kl + rl > data.len() {
        return None;
    }
    if &data[..kl] != key {
        return None;
    }
    if has_row != 0 && rl > 0 {
        Some(Some(&data[kl..kl + rl]))
    } else {
        Some(None)
    }
}

/// Packs `(key, row)` into an inline SHM probe payload buffer.
/// Returns `Some((key_len, row_len, has_row))` if it fits within `KEYED_INLINE_CAP`.
pub fn pack_shm_probe_val(
    key: &[u8],
    row: Option<&[u8]>,
    dst: &mut [u8; KEYED_INLINE_CAP],
) -> Option<(u16, u16, u8)> {
    let klen = key.len();
    let rlen = row.map_or(0, <[u8]>::len);
    if klen + rlen > KEYED_INLINE_CAP {
        return None;
    }
    dst[..klen].copy_from_slice(key);
    if let Some(r) = row
        && rlen > 0
    {
        dst[klen..klen + rlen].copy_from_slice(r);
    }
    Some((klen as u16, rlen as u16, u8::from(row.is_some())))
}

#[derive(Debug)]
pub struct CanPublishShmArgs {
    pub has_new: bool,
    pub shm_expr_now: u64,
    pub shm_expr_open: u64,
    pub shm_type_now: u64,
    pub shm_type_open: u64,
    pub local_expr_now: u64,
    pub local_expr_open: u64,
    pub local_type_now: u64,
    pub local_type_open: u64,
    pub type_sensitive: bool,
    pub readable: bool,
    pub admit_denied: bool,
}
/// Checks whether epoch/sensitivity/memory-pressure guards allow publishing SHM probes.
pub const fn can_publish_shm(
    CanPublishShmArgs {
        has_new,
        shm_expr_now,
        shm_expr_open,
        shm_type_now,
        shm_type_open,
        local_expr_now,
        local_expr_open,
        local_type_now,
        local_type_open,
        type_sensitive,
        readable,
        admit_denied,
    }: CanPublishShmArgs,
) -> bool {
    has_new
        && shm_expr_now == shm_expr_open
        && (!type_sensitive || shm_type_now == shm_type_open)
        && local_expr_open == local_expr_now
        && (!type_sensitive || local_type_open == local_type_now)
        && readable
        && !admit_denied
}

#[derive(Copy, Clone, Debug)]
struct LocalCacheEntry {
    hash: u64,
    key_off: u32,
    key_len: u32,
    row_off: u32,
    row_len: u32,
    has_row: bool,
}

/// Per-scan local keyed-probe cache replacing `HTAB *local_probes` + `new_head` linked list
/// in `src/agg/dim_cache_keyed.c`, backed by a contiguous bump arena (`O(1)` alloc/drop).
#[derive(Debug)]
pub struct KeyedLocalCache {
    arena: Vec<u8>,
    entries: Vec<LocalCacheEntry>,
    buckets: Vec<u32>,
    new_entries: Vec<u32>,
    used_bytes: usize,
    limit_bytes: usize,
}

impl KeyedLocalCache {
    pub fn new(limit_bytes: usize) -> Self {
        Self {
            arena: Vec::with_capacity(limit_bytes.min(4096)),
            entries: Vec::with_capacity(32),
            buckets: vec![0; 64],
            new_entries: Vec::new(),
            used_bytes: 0,
            limit_bytes,
        }
    }

    #[inline]
    fn key_slice(&self, e: &LocalCacheEntry) -> &[u8] {
        let s = e.key_off as usize;
        &self.arena[s..s + e.key_len as usize]
    }

    #[inline]
    fn row_slice(&self, e: &LocalCacheEntry) -> Option<&[u8]> {
        if !e.has_row {
            return None;
        }
        let s = e.row_off as usize;
        Some(&self.arena[s..s + e.row_len as usize])
    }

    fn grow_buckets(&mut self) {
        let new_cap = (self.buckets.len() * 2).max(64);
        let mask = new_cap - 1;
        let mut next = vec![0u32; new_cap];
        for (idx, e) in self.entries.iter().enumerate() {
            let mut slot = (e.hash as usize) & mask;
            while next[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            next[slot] = (idx as u32) + 1;
        }
        self.buckets = next;
    }

    #[inline]
    fn find_slot(&self, key: &[u8], hash: u64) -> (usize, Option<usize>) {
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        loop {
            let b = self.buckets[slot];
            if b == 0 {
                return (slot, None);
            }
            let idx = (b - 1) as usize;
            let e = &self.entries[idx];
            if e.hash == hash && self.key_slice(e) == key {
                return (slot, Some(idx));
            }
            slot = (slot + 1) & mask;
        }
    }

    /// Looks up `key`: `None` = miss, `Some(None)` = cached NULL/no-match, `Some(Some(row))` = hit.
    #[inline]
    pub fn lookup(&self, key: &[u8]) -> Option<Option<&[u8]>> {
        if self.entries.is_empty() {
            return None;
        }
        let hash = sift_term_hash64(key);
        let (_, found) = self.find_slot(key, hash);
        found.map(|idx| self.row_slice(&self.entries[idx]))
    }

    /// Inserts `(key, row)` if within `limit_bytes`. Tracks `is_new` entries for SHM publishing.
    pub fn insert(&mut self, key: &[u8], row: Option<&[u8]>, is_new: bool) -> bool {
        let row_len = row.map_or(0, <[u8]>::len);
        let entry_bytes = key.len().saturating_add(row_len);
        if entry_bytes > self.limit_bytes || self.used_bytes > self.limit_bytes {
            return false;
        }
        if self.arena.len().saturating_add(entry_bytes) > (u32::MAX as usize)
            || self.entries.len() >= (u32::MAX as usize) - 1
        {
            return false;
        }
        if (self.entries.len() + 1) * 10 >= self.buckets.len() * 7 {
            self.grow_buckets();
        }
        let hash = sift_term_hash64(key);
        let (slot, existing) = self.find_slot(key, hash);
        if let Some(idx) = existing {
            let prev_row =
                usize::from(self.entries[idx].has_row) * (self.entries[idx].row_len as usize);
            let row_off = self.arena.len() as u32;
            if let Some(r) = row {
                self.arena.extend_from_slice(r);
            }
            let e = &mut self.entries[idx];
            e.row_off = row_off;
            e.row_len = row_len as u32;
            e.has_row = row.is_some();
            self.used_bytes = self
                .used_bytes
                .saturating_sub(prev_row)
                .saturating_add(row_len);
            return true;
        }
        let key_off = self.arena.len() as u32;
        self.arena.extend_from_slice(key);
        let row_off = self.arena.len() as u32;
        if let Some(r) = row {
            self.arena.extend_from_slice(r);
        }
        let idx = self.entries.len();
        self.entries.push(LocalCacheEntry {
            hash,
            key_off,
            key_len: key.len() as u32,
            row_off,
            row_len: row_len as u32,
            has_row: row.is_some(),
        });
        self.buckets[slot] = (idx as u32) + 1;
        if is_new {
            self.new_entries.push(idx as u32);
        }
        self.used_bytes = self.used_bytes.saturating_add(entry_bytes);
        true
    }

    #[inline]
    pub fn new_count(&self) -> usize {
        self.new_entries.len()
    }

    /// Returns `(key, row)` for the `idx`-th newly discovered probe.
    #[inline]
    pub fn new_entry(&self, idx: usize) -> Option<(&[u8], Option<&[u8]>)> {
        let entry_idx = *self.new_entries.get(idx)? as usize;
        let e = self.entries.get(entry_idx)?;
        Some((self.key_slice(e), self.row_slice(e)))
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
