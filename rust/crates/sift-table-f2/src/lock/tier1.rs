//! Tier 1 256-stripe 128-byte SHM row lock table, 63-entry overflow chunk arena,
//! `MultiXactId` overflow (`mxid` + `vacuum_mxid`), and speculative/staged insert
//! state machine (`src/table/f2/lock/{rowlock.h,ovf.{h,c},mxid.{h,c},vacuum_mxid.c,lock.c}`
//! and `src/table/f2/spec.{h,c}`).

use core::mem::{offset_of, size_of};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use sift_f2_l0::{INVALID_FULL_XID, INVALID_XID, XidOracle, XidStatus};
use sift_shm::{RelFileLocator, fmix64, fold64};

use crate::row::TmResult;

pub const SIFT_ROWLOCK_PARTITIONS: usize = 256;
pub const SIFT_ROWLOCK_INLINE_MAX: usize = 8;
pub const SIFT_ROWLOCK_BUCKETS: usize = 64;
pub const SIFT_ROWLOCK_CHUNK_ENTRIES: usize = 63;

pub const SIFT_ROWLOCK_UPDATE_CHAIN: u16 = 1 << 0;
pub const SIFT_ROWLOCK_SPECULATIVE: u16 = 1 << 1;
pub const SIFT_ROWLOCK_COMMITTED_UPD: u16 = 1 << 2;
pub const SIFT_ROWLOCK_DELETED: u16 = 1 << 3;
pub const SIFT_ROWLOCK_COL_DELTA: u16 = 1 << 4;
pub const SIFT_ROWLOCK_PREPARE_HELD: u16 = 1 << 5;
pub const SIFT_ROWLOCK_STAGED_INSERT: u16 = 1 << 6;
pub const SIFT_ROWLOCK_NEED_FLUSH: u16 = 1 << 7;
pub const SIFT_ROWLOCK_LAST_LOCKER: u16 = 1 << 8;

pub const SIFT_ROWLOCK_ENDING_FLAGS: u16 =
    SIFT_ROWLOCK_UPDATE_CHAIN | SIFT_ROWLOCK_DELETED | SIFT_ROWLOCK_COL_DELTA;
pub const SIFT_ROWLOCK_PROTECT_ON_ESC: u16 = SIFT_ROWLOCK_SPECULATIVE | SIFT_ROWLOCK_STAGED_INSERT;

/// PostgreSQL tuple lock modes (`LockTupleMode`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum LockTupleMode {
    KeyShare = 0,
    Share = 1,
    NoKeyExclusive = 2,
    Exclusive = 3,
}

impl LockTupleMode {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::KeyShare),
            1 => Some(Self::Share),
            2 => Some(Self::NoKeyExclusive),
            3 => Some(Self::Exclusive),
            _ => None,
        }
    }

    #[inline]
    pub const fn conflicts_with(self, other: Self) -> bool {
        LockConflictMatrix::conflicts(self, other)
    }

    #[inline]
    pub const fn is_exclusive(self) -> bool {
        matches!(self, Self::NoKeyExclusive | Self::Exclusive)
    }
}

/// Pure-Rust PostgreSQL heap tuple lock conflict matrix (`table/f2/lock/esc.h`).
#[derive(Copy, Clone, Debug)]
pub struct LockConflictMatrix;

impl LockConflictMatrix {
    /// Returns true if `held` conflicts with `asked`:
    /// - `KeyShare` conflicts only with `Exclusive`.
    /// - `Share` conflicts with `NoKeyExclusive` and `Exclusive`.
    /// - `NoKeyExclusive` conflicts with `Share`, `NoKeyExclusive`, and `Exclusive`.
    /// - `Exclusive` conflicts with all four modes.
    #[inline]
    pub const fn conflicts(held: LockTupleMode, asked: LockTupleMode) -> bool {
        matches!(
            (held, asked),
            (LockTupleMode::KeyShare, LockTupleMode::Exclusive)
                | (
                    LockTupleMode::Share,
                    LockTupleMode::NoKeyExclusive | LockTupleMode::Exclusive
                )
                | (
                    LockTupleMode::NoKeyExclusive,
                    LockTupleMode::Share | LockTupleMode::NoKeyExclusive | LockTupleMode::Exclusive
                )
                | (LockTupleMode::Exclusive, _)
        )
    }
}

/// PostgreSQL lock wait policy (`LockWaitPolicy`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum LockWaitPolicy {
    Block,
    Skip,
    Error,
}

/// 24-byte row lock key (`SiftRowLockKey`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct RowLockKey {
    pub locator: RelFileLocator,
    pub pad: u32,
    pub tid: u64,
}

const _: () = assert!(size_of::<RowLockKey>() == 24);

impl RowLockKey {
    #[inline]
    pub const fn new(locator: RelFileLocator, tid: u64) -> Self {
        Self {
            locator,
            pad: 0,
            tid,
        }
    }
}

/// 8-byte inline holder (`SiftRowLockHolder`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RowLockHolder {
    pub xid: u32,
    pub subxid: u32,
}

const _: () = assert!(size_of::<RowLockHolder>() == 8);

/// 128-byte cache-line-aligned Tier 1 SHM row lock entry (`SiftRowLockEntry`).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RowLockEntry {
    pub key: RowLockKey,
    pub flags: u16,
    pub nholders: u16,
    pub spec_token: u32,
    pub updated_tid: u64,
    pub updater_fxid: u64,
    pub updater_cid: u32,
    pub holder_modes: u32,
    pub overflow_mxid: u32,
    pub delta_ver: u32,
    pub holders: [RowLockHolder; SIFT_ROWLOCK_INLINE_MAX],
}

const _: () = assert!(size_of::<RowLockEntry>() == 128);
const _: () = assert!(offset_of!(RowLockEntry, flags) == 24);
const _: () = assert!(offset_of!(RowLockEntry, delta_ver) == 60);
const _: () = assert!(offset_of!(RowLockEntry, holders) == 64);

impl Default for RowLockEntry {
    fn default() -> Self {
        Self {
            key: RowLockKey::default(),
            flags: 0,
            nholders: 0,
            spec_token: 0,
            updated_tid: 0,
            updater_fxid: INVALID_FULL_XID,
            updater_cid: 0,
            holder_modes: 0,
            overflow_mxid: 0,
            delta_ver: 0,
            holders: [RowLockHolder::default(); SIFT_ROWLOCK_INLINE_MAX],
        }
    }
}

impl RowLockEntry {
    pub fn for_key(key: RowLockKey) -> Self {
        Self {
            key,
            ..Self::default()
        }
    }

    #[inline]
    pub const fn unheld(&self) -> bool {
        self.nholders == 0 && self.overflow_mxid == 0
    }

    #[inline]
    pub const fn first_locker(&self) -> u32 {
        if self.nholders > 0 {
            self.holders[0].xid
        } else {
            self.overflow_mxid
        }
    }

    #[inline]
    pub const fn holder_mode(&self, i: usize) -> LockTupleMode {
        match ((self.holder_modes >> (2 * i)) & 3) as u8 {
            0 => LockTupleMode::KeyShare,
            1 => LockTupleMode::Share,
            2 => LockTupleMode::NoKeyExclusive,
            _ => LockTupleMode::Exclusive,
        }
    }

    #[inline]
    pub fn set_holder_mode(&mut self, i: usize, mode: LockTupleMode) {
        let shift = 2 * i;
        self.holder_modes =
            (self.holder_modes & !(3u32 << shift)) | (u32::from(mode as u8) << shift);
    }

    pub fn drop_holder(&mut self, i: usize) {
        let last = usize::from(self.nholders) - 1;
        self.nholders -= 1;
        if i != last {
            self.holders[i] = self.holders[last];
            let m = self.holder_mode(last);
            self.set_holder_mode(i, m);
        }
        self.holders[last] = RowLockHolder::default();
        self.set_holder_mode(last, LockTupleMode::KeyShare);
    }

    pub fn is_idle(&self) -> bool {
        self.unheld()
            && (self.flags
                & (SIFT_ROWLOCK_ENDING_FLAGS
                    | SIFT_ROWLOCK_SPECULATIVE
                    | SIFT_ROWLOCK_STAGED_INSERT
                    | SIFT_ROWLOCK_COMMITTED_UPD
                    | SIFT_ROWLOCK_LAST_LOCKER))
                == 0
    }
}

/// Tag byte stored in the stripe/chunk header (`sift_rowlock_tag`).
#[inline]
pub const fn rowlock_tag(k: &RowLockKey) -> u8 {
    let mixed = (k.tid ^ ((k.locator.rel_number as u64) << 40)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (mixed >> 56) as u8
}

/// 256-stripe hash partition index (`sift_rowlock_stripe_of`).
#[inline]
pub const fn rowlock_stripe_of(k: &RowLockKey) -> usize {
    let h = fmix64(fold64(k.locator.hash64(), k.tid));
    (h as usize) % SIFT_ROWLOCK_PARTITIONS
}

/// 63-entry overflow chunk (`SiftRowLockChunk` in `ovf.h`).
#[derive(Clone, Debug)]
pub struct RowLockChunk {
    pub tags: Vec<u8>,
    pub entries: Vec<RowLockEntry>,
}

impl Default for RowLockChunk {
    fn default() -> Self {
        Self::new()
    }
}

impl RowLockChunk {
    pub fn new() -> Self {
        Self {
            tags: Vec::with_capacity(SIFT_ROWLOCK_CHUNK_ENTRIES),
            entries: Vec::with_capacity(SIFT_ROWLOCK_CHUNK_ENTRIES),
        }
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.entries.len() >= SIFT_ROWLOCK_CHUNK_ENTRIES
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Per-stripe entry distribution statistics (`SiftRowLockCount`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RowLockCount {
    pub in_table: u64,
    pub in_chunks: u64,
    pub chunks: u64,
}

/// Outcome of a Tier 1 row lock acquire attempt (`SiftRowLockResult`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LockAcquireResult {
    pub result: TmResult,
    pub conflict_xid: u32,
    pub cid: u32,
    pub updated_tid: u64,
    pub stripe_full: bool,
    pub added: bool,
    pub prev_mode: Option<LockTupleMode>,
}

impl LockAcquireResult {
    pub fn ok(added: bool, prev_mode: Option<LockTupleMode>) -> Self {
        Self {
            result: TmResult::Ok,
            conflict_xid: INVALID_XID,
            cid: 0,
            updated_tid: 0,
            stripe_full: false,
            added,
            prev_mode,
        }
    }
}

/// System-column peek result (`SiftRowLockPeek`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RowLockPeek {
    pub locker: u32,
    pub delta_xid: u32,
    pub delta_cid: u32,
}

// ---------------------------------------------------------------------------
// MultiXact overflow registry (`mxid.h`, `vacuum_mxid.c`)
// ---------------------------------------------------------------------------

/// One member inside a `MultiXactId`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MultiXactMember {
    pub xid: u32,
    pub subxid: u32,
    pub mode: LockTupleMode,
}

/// Thread-safe `MultiXactId` registry backing overflow past `SIFT_ROWLOCK_INLINE_MAX = 8`.
#[derive(Debug)]
pub struct MultiXactTable {
    next_mxid: AtomicU32,
    members: Mutex<HashMap<u32, Vec<MultiXactMember>>>,
}

impl Default for MultiXactTable {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiXactTable {
    pub fn new() -> Self {
        Self {
            next_mxid: AtomicU32::new(1),
            members: Mutex::new(HashMap::new()),
        }
    }

    pub fn create(&self, list: Vec<MultiXactMember>) -> u32 {
        let id = self.next_mxid.fetch_add(1, Ordering::AcqRel);
        let mut guard = self
            .members
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(id, list);
        id
    }

    pub fn get(&self, mxid: u32) -> Vec<MultiXactMember> {
        if mxid == 0 {
            return Vec::new();
        }
        let guard = self
            .members
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&mxid).cloned().unwrap_or_default()
    }

    /// Creates a new `MultiXactId` extending `base_mxid` with `member` (raising mode if present).
    pub fn add_member(&self, base_mxid: u32, member: MultiXactMember) -> u32 {
        let mut list = self.get(base_mxid);
        if let Some(existing) = list
            .iter_mut()
            .find(|m| m.xid == member.xid && m.subxid == member.subxid)
        {
            if member.mode > existing.mode {
                existing.mode = member.mode;
            }
        } else {
            list.push(member);
        }
        self.create(list)
    }

    /// Removes ended members and returns `None` if no running members remain.
    pub fn prune_ended<O: XidOracle + ?Sized>(&self, mxid: u32, oracle: &O) -> Option<u32> {
        let list = self.get(mxid);
        let live: Vec<MultiXactMember> = list
            .into_iter()
            .filter(|m| oracle.status(m.xid) == XidStatus::InProgress)
            .collect();
        if live.is_empty() {
            None
        } else {
            Some(self.create(live))
        }
    }

    pub fn oldest_live_mxid(&self, active_mxids: &[u32], fallback: u32) -> u32 {
        active_mxids
            .iter()
            .copied()
            .filter(|&m| m != 0)
            .min()
            .unwrap_or(fallback)
    }
}

// ---------------------------------------------------------------------------
// Speculative / Staged Insert Handshake (`src/table/f2/spec.{h,c}`)
// ---------------------------------------------------------------------------

/// Result of probing an entry for a staged/speculative insert (`SiftSpecProbe`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SpecProbe {
    None,
    Active { xmin: u32, token: u32 },
    Ended,
}

#[inline]
pub const fn spec_range_key(tid: u64) -> u64 {
    tid | (u16::MAX as u64)
}

pub fn spec_stage(e: &mut RowLockEntry, inserter_fxid: u64, token: u32) {
    e.flags |= SIFT_ROWLOCK_STAGED_INSERT;
    if token != 0 {
        e.flags |= SIFT_ROWLOCK_SPECULATIVE;
    }
    e.updater_fxid = inserter_fxid;
    e.spec_token = token;
}

pub fn spec_succeeded(e: &mut RowLockEntry) -> bool {
    e.flags &= !SIFT_ROWLOCK_SPECULATIVE;
    e.spec_token = 0;
    (e.flags & SIFT_ROWLOCK_NEED_FLUSH) != 0
}

pub fn spec_flushed(e: &mut RowLockEntry) {
    if (e.flags & SIFT_ROWLOCK_STAGED_INSERT) != 0
        && (e.flags & (SIFT_ROWLOCK_ENDING_FLAGS | SIFT_ROWLOCK_COMMITTED_UPD)) == 0
    {
        e.updater_fxid = INVALID_FULL_XID;
    }
    e.flags &= !(SIFT_ROWLOCK_STAGED_INSERT | SIFT_ROWLOCK_NEED_FLUSH);
}

pub fn spec_aborted(e: &mut RowLockEntry) {
    e.flags &= !(SIFT_ROWLOCK_SPECULATIVE | SIFT_ROWLOCK_STAGED_INSERT | SIFT_ROWLOCK_NEED_FLUSH);
    e.spec_token = 0;
    e.updater_fxid = INVALID_FULL_XID;
}

pub fn spec_probe(e: &mut RowLockEntry, inserter_running: bool) -> SpecProbe {
    if (e.flags & SIFT_ROWLOCK_STAGED_INSERT) == 0 {
        return SpecProbe::None;
    }
    if !inserter_running {
        return SpecProbe::Ended;
    }
    e.flags |= SIFT_ROWLOCK_NEED_FLUSH;
    let xmin = (e.updater_fxid & 0xFFFF_FFFF) as u32;
    let token = if (e.flags & SIFT_ROWLOCK_SPECULATIVE) != 0 {
        e.spec_token
    } else {
        0
    };
    SpecProbe::Active { xmin, token }
}

pub fn spec_end(e: &mut RowLockEntry, xid: u32) {
    if (e.flags & SIFT_ROWLOCK_STAGED_INSERT) != 0 && ((e.updater_fxid & 0xFFFF_FFFF) as u32) == xid
    {
        spec_aborted(e);
    }
}

/// Packs `(lo & 0xFFFF) << 16 | (hi & 0xFFFF)` for staged vblock ranges.
#[inline]
pub const fn rowlock_range_bounds(lo: u64, hi: u64) -> u64 {
    ((lo & 0xFFFF) << 16) | (hi & 0xFFFF)
}

/// Widens a staged-insert range on `entry` by `bounds`, returning false on conflict.
pub fn rowlock_stage_range(entry: &mut RowLockEntry, xid: u64, bounds: u64) -> bool {
    let lo = ((bounds >> 16) & 0xFFFF) as u16;
    let hi = (bounds & 0xFFFF) as u16;
    let old_lo = ((entry.updated_tid >> 16) & 0xFFFF) as u16;
    let old_hi = (entry.updated_tid & 0xFFFF) as u16;

    if (entry.flags & SIFT_ROWLOCK_STAGED_INSERT) == 0 {
        entry.updated_tid = bounds;
        return true;
    }
    if entry.updater_fxid != xid
        || (entry.flags & SIFT_ROWLOCK_NEED_FLUSH) != 0
        || lo < old_lo
        || (lo as u32) > (old_hi as u32) + 1
    {
        return false;
    }
    entry.updated_tid = rowlock_range_bounds(old_lo as u64, old_hi.max(hi) as u64);
    true
}

/// Extracts `RowLockPeek` fields from a locked `RowLockEntry`.
pub fn rowlock_peek_entry(entry: &RowLockEntry) -> RowLockPeek {
    let mut p = RowLockPeek::default();
    if (entry.flags & SIFT_ROWLOCK_COL_DELTA) != 0
        && (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) == 0
    {
        p.delta_xid = (entry.updater_fxid & 0xFFFF_FFFF) as u32;
        p.delta_cid = entry.updater_cid;
    } else if (entry.flags & SIFT_ROWLOCK_COL_DELTA) == 0
        && !(entry.nholders == 0 && entry.overflow_mxid == 0)
    {
        p.locker = entry.first_locker();
    } else if (entry.flags & SIFT_ROWLOCK_LAST_LOCKER) != 0 {
        p.locker = (entry.updater_fxid & 0xFFFF_FFFF) as u32;
    }
    p
}

/// Extracts `(spec_token, uncommitted_updater_xid)` from a locked `RowLockEntry`.
pub fn rowlock_dirty_probe_entry(entry: &RowLockEntry) -> (u32, u32) {
    let tok = if (entry.flags & SIFT_ROWLOCK_SPECULATIVE) != 0 {
        entry.spec_token
    } else {
        0
    };
    let upd = if (entry.flags & (SIFT_ROWLOCK_DELETED | SIFT_ROWLOCK_UPDATE_CHAIN)) != 0
        && (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) == 0
    {
        (entry.updater_fxid & 0xFFFF_FFFF) as u32
    } else {
        0
    };
    (tok, upd)
}
