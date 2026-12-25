#![forbid(unsafe_code)]

//! Format 1 `sift_table` MVCC visibility, HOT chain skip (`hops` cache), and
//! unfrozen column-group version summaries (`SiftTblVers` / `COLV`).
//!
//! Mirrors `src/table/f1/{mvcc.c, vers.c}`.

use sift_abi::align::align8_u64;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::FROZEN_XID;
use std::collections::{HashMap, HashSet};

use sift_f1_store::enc::{SIFT_COL_FORMAT_VERS, SIFT_TBL_REC_DEAD, SIFT_TBL_REC_SPEC};
use sift_f1_store::seg::{F1SegmentReader, VERS_MAGIC, VU_FROZEN, VersUnit, decode_cver};
use sift_f1_store::store::{DirSnapshot, StreamReader};
use sift_f1_store::tomb::{SIFT_TOMB_HOT, SiftTomb, SiftTombKind, TombLog};
use sift_f1_store::wire::{
    SIFT_SEC_DOCMAP, SiftKey, WireCursor, corrupt_index, sift_block_sb, sift_key_block,
    sift_key_make, sift_key_offset,
};
use sift_host::{Host, RelHandle, SiftError};

use crate::options::seg_is_unfrozen;

/// Maximum settled HOT-chain hop entries cached per relation (`SIFT_TBL_HOPS_MAX`).
pub const SIFT_TBL_HOPS_MAX: usize = 65_536;
/// Maximum HOT chain traversal attempts before reporting corruption (`SIFT_CHAIN_TRIES`).
const MAX_CHAIN_HOPS: usize = 1_000_000;

/// Commit-log status of a transaction ID.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum F1XidState {
    Frozen,
    Committed,
    InProgress,
    Aborted,
}

/// Transaction visibility oracle (`TransactionIdDidCommit` / `InProgress` / `Aborted` / horizon).
pub trait F1XidOracle {
    fn xid_state(&self, xid: u32) -> F1XidState;
    fn is_removable(&self, xid: u32, oldest_xid: u32) -> bool {
        if xid == 0 || xid == FROZEN_XID {
            return true;
        }
        xid < oldest_xid && !matches!(self.xid_state(xid), F1XidState::InProgress)
    }
}

/// Deterministic in-memory transaction log oracle for pure-Rust tests & standalone hosts.
#[derive(Clone, Debug, Default)]
pub struct TxLogOracle {
    pub committed: HashSet<u32>,
    pub aborted: HashSet<u32>,
    pub running: HashSet<u32>,
    /// Optional horizon: any xid `< auto_commit_below` not in `aborted`/`running` is `Committed`.
    pub auto_commit_below: u32,
}

impl TxLogOracle {
    pub fn commit(&mut self, xid: u32) {
        self.running.remove(&xid);
        self.aborted.remove(&xid);
        self.committed.insert(xid);
    }

    pub fn abort(&mut self, xid: u32) {
        self.running.remove(&xid);
        self.committed.remove(&xid);
        self.aborted.insert(xid);
    }

    pub fn begin(&mut self, xid: u32) {
        self.committed.remove(&xid);
        self.aborted.remove(&xid);
        self.running.insert(xid);
    }
}

impl F1XidOracle for TxLogOracle {
    fn xid_state(&self, xid: u32) -> F1XidState {
        if xid == 0 || xid == FROZEN_XID {
            F1XidState::Frozen
        } else if self.aborted.contains(&xid) {
            F1XidState::Aborted
        } else if self.running.contains(&xid) {
            F1XidState::InProgress
        } else if self.committed.contains(&xid) || xid < self.auto_commit_below {
            F1XidState::Committed
        } else {
            F1XidState::Aborted
        }
    }
}

/// Snapshot types matching PostgreSQL `HeapTupleSatisfiesVisibility` parity (`mvcc.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum F1Snapshot {
    Mvcc {
        xmin: u32,
        xmax: u32,
        cur_xid: Option<u32>,
        cur_cid: u32,
        running_xids: Vec<u32>,
    },
    Self_ {
        cur_xid: Option<u32>,
    },
    Dirty {
        cur_xid: Option<u32>,
    },
    Any,
    NonVacuumable {
        oldest_xmin: u32,
    },
}

impl F1Snapshot {
    pub fn mvcc(xmin: u32, xmax: u32, cur_xid: Option<u32>, cur_cid: u32) -> Self {
        Self::Mvcc {
            xmin,
            xmax,
            cur_xid,
            cur_cid,
            running_xids: Vec::new(),
        }
    }

    pub fn with_running(mut self, running: Vec<u32>) -> Self {
        if let Self::Mvcc { running_xids, .. } = &mut self {
            *running_xids = running;
        }
        self
    }

    #[inline]
    pub fn passes_settled(&self) -> bool {
        matches!(
            self,
            Self::Mvcc { .. } | Self::Dirty { .. } | Self::Self_ { .. }
        )
    }

    /// Evaluates whether a non-LOCK tombstone deletes its row for this snapshot (`sift_tomb_deletes`).
    pub fn tomb_deletes<O: F1XidOracle>(&self, oracle: &O, e: &SiftTomb) -> bool {
        if e.kind == SiftTombKind::Lock as u16 {
            return false;
        }
        if e.xid == 0 || e.xid == FROZEN_XID {
            return !matches!(self, Self::Any);
        }
        let st = oracle.xid_state(e.xid);
        match self {
            Self::Any => false,
            Self::Mvcc {
                xmax,
                cur_xid,
                cur_cid,
                running_xids,
                ..
            } => {
                if *cur_xid == Some(e.xid) {
                    return e.cid < *cur_cid;
                }
                matches!(st, F1XidState::Committed)
                    && e.xid < *xmax
                    && !running_xids.contains(&e.xid)
            }
            Self::Self_ { cur_xid } => {
                *cur_xid == Some(e.xid) || matches!(st, F1XidState::Committed)
            }
            Self::Dirty { cur_xid } => {
                *cur_xid == Some(e.xid)
                    || matches!(st, F1XidState::Committed | F1XidState::InProgress)
            }
            Self::NonVacuumable { oldest_xmin } => {
                matches!(st, F1XidState::Committed) && e.xid < *oldest_xmin
            }
        }
    }
}

/// Side outputs populated for `F1Snapshot::Dirty` (`snapshot->xmin/xmax/speculativeToken`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DirtyOut {
    pub xmin: u32,
    pub xmax: u32,
    pub speculative_token: u32,
}

/// Row version metadata fetched from either a `DLTA` write buffer or an immutable column group.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct F1RowVer {
    pub key: SiftKey,
    pub in_wbuf: bool,
    pub xmin: u32,
    pub cmin: u32,
    pub flags: u16,
    pub token: u32,
    pub payload: Option<Vec<u8>>,
}

/// Evaluates whether the insertion of `rv` is visible to `snap` (`sift_tbl_inserted_visible`).
/// Returns `(visible, permanently_dead, dirty_out)`.
pub fn inserted_visible<O: F1XidOracle>(
    snap: &F1Snapshot,
    oracle: &O,
    rv: &F1RowVer,
) -> (bool, bool, DirtyOut) {
    let mut dirty = DirtyOut::default();
    if rv.xmin == 0 || rv.xmin == FROZEN_XID {
        return (true, false, dirty);
    }
    if (rv.flags & SIFT_TBL_REC_DEAD) != 0 {
        return (matches!(snap, F1Snapshot::Any), true, dirty);
    }
    let st = oracle.xid_state(rv.xmin);
    match snap {
        F1Snapshot::Any => (true, false, dirty),
        F1Snapshot::Mvcc {
            xmax,
            cur_xid,
            cur_cid,
            running_xids,
            ..
        } => {
            if *cur_xid == Some(rv.xmin) {
                return (rv.cmin < *cur_cid, false, dirty);
            }
            match st {
                F1XidState::Aborted => (false, true, dirty),
                F1XidState::InProgress => (false, false, dirty),
                F1XidState::Frozen => (true, false, dirty),
                F1XidState::Committed => {
                    let vis = rv.xmin < *xmax && !running_xids.contains(&rv.xmin);
                    (vis, false, dirty)
                }
            }
        }
        F1Snapshot::Self_ { cur_xid } => {
            if *cur_xid == Some(rv.xmin) || matches!(st, F1XidState::Committed | F1XidState::Frozen)
            {
                (true, false, dirty)
            } else {
                (false, !matches!(st, F1XidState::InProgress), dirty)
            }
        }
        F1Snapshot::Dirty { cur_xid } => {
            if *cur_xid == Some(rv.xmin) {
                return (true, false, dirty);
            }
            if matches!(st, F1XidState::InProgress) {
                dirty.xmin = rv.xmin;
                if (rv.flags & SIFT_TBL_REC_SPEC) != 0 {
                    dirty.speculative_token = rv.token;
                }
            }
            let dead = matches!(st, F1XidState::Aborted);
            (!dead, dead, dirty)
        }
        F1Snapshot::NonVacuumable { .. } => {
            let dead = matches!(st, F1XidState::Aborted);
            (!dead, dead, dirty)
        }
    }
}

/// Returns the newest tombstone deleting `key` for `snap` (`ended_by` in `mvcc.c`).
pub fn ended_by<'a, O: F1XidOracle>(
    snap: &F1Snapshot,
    oracle: &O,
    tomb: Option<&'a TombLog>,
    key: SiftKey,
) -> Option<&'a SiftTomb> {
    let tlog = tomb?;
    let mut end = None;
    for e in tlog.find(key) {
        if e.kind != SiftTombKind::Lock as u16 && snap.tomb_deletes(oracle, e) {
            end = Some(e);
        }
    }
    end
}

/// Full visibility check for `rv` under `snap` (`sift_tbl_visible`).
pub fn is_visible<O: F1XidOracle>(
    snap: &F1Snapshot,
    oracle: &O,
    tomb: Option<&TombLog>,
    rv: &F1RowVer,
) -> bool {
    let (vis, _, _) = inserted_visible(snap, oracle, rv);
    vis && ended_by(snap, oracle, tomb, rv.key).is_none()
}

/// Returns true if the current transaction deleted `key` for `snap` (`sift_tbl_deleted_by_self`).
pub fn deleted_by_self<O: F1XidOracle>(
    snap: &F1Snapshot,
    oracle: &O,
    tomb: Option<&TombLog>,
    cur_xid: u32,
    key: SiftKey,
) -> bool {
    let Some(tlog) = tomb else {
        return false;
    };
    tlog.find(key).iter().any(|e| {
        e.kind != SiftTombKind::Lock as u16 && e.xid == cur_xid && snap.tomb_deletes(oracle, e)
    })
}

/// Writers' view deletion state of a row (`SiftTblDelState`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DelState {
    None,
    Self_,
    InProgress,
    Deleted,
    Updated,
}

/// Writers' view deletion & lock summary (`SiftTblDel`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct F1DelInfo {
    pub state: DelState,
    pub xid: u32,
    pub cid: u32,
    pub succ: SiftKey,
    pub hot: bool,
    pub lock_xid: u32,
    pub self_locked: bool,
}

impl Default for F1DelInfo {
    fn default() -> Self {
        Self {
            state: DelState::None,
            xid: 0,
            cid: 0,
            succ: 0,
            hot: false,
            lock_xid: 0,
            self_locked: false,
        }
    }
}

/// Evaluates current writers' deletion/lock state for `key` (`sift_tbl_del_state`).
pub fn del_state<O: F1XidOracle>(
    oracle: &O,
    tomb: Option<&TombLog>,
    key: SiftKey,
    cur_xid: Option<u32>,
) -> F1DelInfo {
    let mut del = F1DelInfo::default();
    let Some(tlog) = tomb else {
        return del;
    };
    for e in tlog.find(key) {
        let is_self = cur_xid == Some(e.xid) && e.xid != 0;
        let st = oracle.xid_state(e.xid);
        if e.kind == SiftTombKind::Lock as u16 {
            if is_self {
                del.self_locked = true;
            } else if matches!(st, F1XidState::InProgress) {
                del.lock_xid = e.xid;
            }
            continue;
        }
        if !is_self && matches!(st, F1XidState::Aborted) {
            continue;
        }
        del.state = if is_self {
            DelState::Self_
        } else if matches!(st, F1XidState::InProgress) {
            DelState::InProgress
        } else if e.kind == SiftTombKind::Update as u16 {
            DelState::Updated
        } else {
            DelState::Deleted
        };
        del.xid = e.xid;
        del.cid = e.cid;
        del.succ = e.succ;
        del.hot = e.kind == SiftTombKind::Update as u16 && (e.flags & SIFT_TOMB_HOT) != 0;
    }
    del
}

/// Returns the HOT update successor of `key`, if any (`sift_tbl_hot_next`).
pub fn hot_next<O: F1XidOracle>(
    oracle: &O,
    tomb: Option<&TombLog>,
    key: SiftKey,
    cur_xid: Option<u32>,
) -> Option<SiftKey> {
    let del = del_state(oracle, tomb, key, cur_xid);
    del.hot.then_some(del.succ)
}

/// Per-relation cache of settled HOT chain prefixes (`hops` in `src/table/f1/mvcc.c`).
#[derive(Clone, Debug, Default)]
pub struct HotHopsCache {
    tomb_gen: u64,
    hops: HashMap<SiftKey, SiftKey>,
}

impl HotHopsCache {
    pub fn sync_gen(&mut self, tomb_gen: u64) {
        if self.tomb_gen != tomb_gen {
            self.hops.clear();
            self.tomb_gen = tomb_gen;
        }
    }

    pub fn len(&self) -> usize {
        self.hops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hops.is_empty()
    }

    pub fn get(&self, from: SiftKey) -> Option<SiftKey> {
        self.hops.get(&from).copied()
    }

    pub fn record(&mut self, from: SiftKey, settled: SiftKey) {
        if settled != from && (self.hops.contains_key(&from) || self.hops.len() < SIFT_TBL_HOPS_MAX)
        {
            self.hops.insert(from, settled);
        }
    }
}

/// Follows a HOT update chain from `key` to the first member not ended by a HOT update
/// visible to `snap`, caching settled prefixes in `hops` (`sift_tbl_chain_skip`).
///
/// Returns `(reached_key, all_passed_dead)`.
pub fn chain_skip<O: F1XidOracle>(
    snap: &F1Snapshot,
    oracle: &O,
    tomb: Option<&TombLog>,
    mut hops: Option<&mut HotHopsCache>,
    from: SiftKey,
    oldest_xid: u32,
) -> (SiftKey, bool) {
    let use_hops = snap.passes_settled();
    if let (Some(h), Some(t)) = (hops.as_deref_mut(), tomb) {
        h.sync_gen(t.generation);
    }
    let mut settled = if use_hops {
        hops.as_deref().and_then(|h| h.get(from)).unwrap_or(from)
    } else {
        from
    };
    let mut key = settled;
    let mut all_dead = true;
    for _ in 0..MAX_CHAIN_HOPS {
        let Some(e) = ended_by(snap, oracle, tomb, key) else {
            break;
        };
        if e.kind != SiftTombKind::Update as u16 || (e.flags & SIFT_TOMB_HOT) == 0 {
            break;
        }
        let gone = oracle.is_removable(e.xid, oldest_xid);
        all_dead &= gone;
        let prev = key;
        key = e.succ;
        if gone && settled == prev {
            settled = key;
        }
    }
    if use_hops && let Some(h) = hops {
        h.record(from, settled);
    }
    (key, all_dead)
}

// ============================================================================
// Unfrozen Group Version Summaries (`SiftTblVers` / `COLV`, `table/f1/vers.c`)
// ============================================================================

/// Summary of row insertion versions in one unit (`SiftColVerSum`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VerSum {
    pub any: bool,
    pub frozen_rows: bool,
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
}

/// What a snapshot makes of a unit's insertions (`SiftTblVerState`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VerState {
    All,
    None,
    Rows,
}

/// Evaluates `VerState` for one unit summary under `snap` (`sift_tbl_ver_state`).
pub fn ver_state<O: F1XidOracle>(snap: &F1Snapshot, oracle: &O, sum: &VerSum) -> VerState {
    if !sum.any {
        return VerState::All;
    }
    let F1Snapshot::Mvcc {
        cur_xid, cur_cid, ..
    } = snap
    else {
        return VerState::Rows;
    };
    if sum.frozen_rows || sum.xmin_lo != sum.xmin_hi {
        return VerState::Rows;
    }
    if *cur_xid == Some(sum.xmin_lo) {
        return if sum.cmin_hi < *cur_cid {
            VerState::All
        } else {
            VerState::Rows
        };
    }
    let rv = F1RowVer {
        xmin: sum.xmin_lo,
        ..F1RowVer::default()
    };
    let (vis, _, _) = inserted_visible(snap, oracle, &rv);
    if vis { VerState::All } else { VerState::None }
}

/// Decoded `COLV` section for one unfrozen immutable segment.
#[derive(Clone, Debug)]
pub struct SegVers {
    pub generation: u64,
    pub min_xid: u32,
    pub max_xid: u32,
    pub sbs: Vec<u32>,
    pub sums: Vec<VerSum>,
    pub units_xmin: Vec<Vec<u32>>,
    pub units_cmin: Vec<Vec<u32>>,
}

/// Reads and decodes the `COLV` version section (or legacy 3.0.1 constant-xid) of `entry`.
pub fn read_seg_vers<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &sift_f1_store::wire::SiftSegEntry,
) -> Result<Option<SegVers>, SiftError> {
    if !seg_is_unfrozen(entry) {
        return Ok(None);
    }
    let reader = F1SegmentReader::open(host, rel, *entry)?;
    let nsb = reader.sbdir.len();
    let sbs: Vec<u32> = reader.sbdir.iter().map(|r| r.id).collect();

    // Legacy 3.0.1 format (< minor 4) stores one constant xid in `entry.reserved`.
    if entry.format < SIFT_COL_FORMAT_VERS && entry.reserved != 0 {
        let xid = entry.reserved;
        let sums = vec![
            VerSum {
                any: true,
                frozen_rows: false,
                xmin_lo: xid,
                xmin_hi: xid,
                cmin_hi: 0,
            };
            nsb
        ];
        let units_xmin = reader
            .sbdir
            .iter()
            .map(|r| vec![xid; r.nrows as usize])
            .collect();
        let units_cmin = reader
            .sbdir
            .iter()
            .map(|r| vec![0u32; r.nrows as usize])
            .collect();
        return Ok(Some(SegVers {
            generation: entry.generation,
            min_xid: xid,
            max_xid: xid,
            sbs,
            sums,
            units_xmin,
            units_cmin,
        }));
    }

    let docmap = reader.hdr.sections[SIFT_SEC_DOCMAP];
    let sbdir_len = (nsb * sift_f1_store::seg::SbRef::WIRE_SIZE) as u64;
    let schema_len = reader.hdr.sum_dl;
    let colv_rel = align8_u64(sbdir_len + 4 + schema_len);
    if colv_rel >= docmap.len {
        return Ok(None);
    }
    let colv_len = (docmap.len - colv_rel) as usize;
    let mut sr = StreamReader::new(host, rel, reader.hdr.extents.clone(), entry.generation);
    let raw = sr.read_vec(docmap.off + colv_rel, colv_len)?;
    let mut c = WireCursor::new(&raw);
    let magic = c.read_u32()?;
    let version = c.read_u32()?;
    let v_nsb = c.read_u32()? as usize;
    let _flags = c.read_u32()?;
    let min_xid = c.read_u32()?;
    let max_xid = c.read_u32()?;
    let blob_bytes = c.read_u64()? as usize;
    if magic != VERS_MAGIC || version != 1 || v_nsb != nsb {
        return Err(corrupt_index(format!(
            "COLV section header invalid in segment gen {}",
            entry.generation
        )));
    }
    let mut vunits = Vec::with_capacity(nsb);
    for _ in 0..nsb {
        vunits.push(VersUnit {
            xmin_lo: c.read_u32()?,
            xmin_hi: c.read_u32()?,
            cmin_hi: c.read_u32()?,
            flags: c.read_u32()?,
            off: c.read_u64()?,
            xlen: c.read_u32()?,
            clen: c.read_u32()?,
        });
    }
    let blob = c.read_bytes(blob_bytes)?;
    let mut sums = Vec::with_capacity(nsb);
    let mut units_xmin = Vec::with_capacity(nsb);
    let mut units_cmin = Vec::with_capacity(nsb);
    for (u, vu) in vunits.iter().enumerate() {
        let nrows = reader.sbdir[u].nrows as usize;
        if vu.xlen == 0 || nrows == 0 {
            sums.push(VerSum::default());
            units_xmin.push(vec![0u32; nrows]);
            units_cmin.push(vec![0u32; nrows]);
        } else {
            let x0 = vu.off as usize;
            let x1 = x0 + vu.xlen as usize;
            let c1 = x1 + vu.clen as usize;
            let xs = blob
                .get(x0..x1)
                .ok_or_else(|| corrupt_index("COLV xmin slice out of bounds"))?;
            let cs = blob
                .get(x1..c1)
                .ok_or_else(|| corrupt_index("COLV cmin slice out of bounds"))?;
            let xm = decode_cver(xs, nrows)?;
            let cm = decode_cver(cs, nrows)?;
            sums.push(VerSum {
                any: vu.xmin_hi != 0,
                frozen_rows: (vu.flags & VU_FROZEN) != 0,
                xmin_lo: vu.xmin_lo,
                xmin_hi: vu.xmin_hi,
                cmin_hi: vu.cmin_hi,
            });
            units_xmin.push(xm);
            units_cmin.push(cm);
        }
    }
    Ok(Some(SegVers {
        generation: entry.generation,
        min_xid,
        max_xid,
        sbs,
        sums,
        units_xmin,
        units_cmin,
    }))
}

type VblockUnitEntries = (usize, usize, Vec<(u16, usize)>);

/// Directory-wide index of all unfrozen column groups (`SiftTblVers` in `vers.c`).
#[derive(Clone, Debug, Default)]
pub struct F1TblVers {
    groups: Vec<SegVers>,
    sb_map: HashMap<u32, (usize, usize)>,
    /// Per-vblock `(group_idx, unit_idx, [(offset, ord)])` cache.
    page_keys: HashMap<u32, VblockUnitEntries>,
}

impl F1TblVers {
    /// Builds `F1TblVers` for every unfrozen immutable segment in `dir`.
    pub fn build<H: Host>(host: &H, rel: RelHandle, dir: &DirSnapshot) -> Result<Self, SiftError> {
        let mut out = Self::default();
        for e in &dir.segs {
            if let Some(sv) = read_seg_vers(host, rel, e)? {
                let gidx = out.groups.len();
                let mut reader = F1SegmentReader::open(host, rel, *e)?;
                for (u, &sb) in sv.sbs.iter().enumerate() {
                    out.sb_map.insert(sb, (gidx, u));
                    if sv.sums[u].any {
                        let urec = reader.read_unit(u)?;
                        for (ord, &k) in urec.keys.iter().enumerate() {
                            let vb = sift_key_block(k);
                            let off = sift_key_offset(k);
                            out.page_keys
                                .entry(vb)
                                .or_insert_with(|| (gidx, u, Vec::new()))
                                .2
                                .push((off, ord));
                        }
                    }
                }
                out.groups.push(sv);
            }
        }
        Ok(out)
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn sb_state<O: F1XidOracle>(&self, snap: &F1Snapshot, oracle: &O, sb: u32) -> VerState {
        let Some(&(g, u)) = self.sb_map.get(&sb) else {
            return VerState::All;
        };
        ver_state(snap, oracle, &self.groups[g].sums[u])
    }

    /// Returns `(xmin, cmin)` for `(vblock, off)` (`(0, 0)` when frozen or unknown).
    pub fn row_ver(&self, vblock: u32, off: u16) -> (u32, u32) {
        let Some((g, u, list)) = self.page_keys.get(&vblock) else {
            return (0, 0);
        };
        match list.binary_search_by_key(&off, |&(o, _)| o) {
            Ok(pos) => {
                let ord = list[pos].1;
                (
                    self.groups[*g].units_xmin[*u][ord],
                    self.groups[*g].units_cmin[*u][ord],
                )
            }
            Err(_) => (0, 0),
        }
    }

    pub fn unit_vers(&self, generation: u64, unit_idx: usize) -> Option<(&[u32], &[u32], VerSum)> {
        let g = self.groups.iter().find(|g| g.generation == generation)?;
        Some((
            &g.units_xmin[unit_idx],
            &g.units_cmin[unit_idx],
            g.sums[unit_idx],
        ))
    }
}

/// Clears bits in `offmask` (bit `off - 1`) whose rows on `vblock` are invisible to `snap`,
/// returning the number of remaining visible bits (`sift_tbl_filter_page_vers`).
pub fn filter_page_vers<O: F1XidOracle>(
    snap: &F1Snapshot,
    oracle: &O,
    tomb: Option<&TombLog>,
    vers: Option<&F1TblVers>,
    vblock: u32,
    offmask: &mut [u64; SIFT_OFFMASK_WORDS],
) -> u32 {
    let sb = sift_block_sb(vblock);
    let vs = vers.map_or(VerState::All, |v| v.sb_state(snap, oracle, sb));
    if vs == VerState::None {
        *offmask = [0u64; SIFT_OFFMASK_WORDS];
        return 0;
    }
    let mut left = 0u32;
    for (w_idx, word) in offmask.iter_mut().enumerate() {
        let mut m = *word;
        let mut keep = 0u64;
        while m != 0 {
            let b = m.trailing_zeros() as usize;
            let off = (w_idx * 64 + b + 1) as u16;
            let key = sift_key_make(vblock, off);
            let (xmin, cmin) = if vs == VerState::Rows {
                vers.map_or((0, 0), |v| v.row_ver(vblock, off))
            } else {
                (0, 0)
            };
            let rv = F1RowVer {
                key,
                xmin,
                cmin,
                ..F1RowVer::default()
            };
            if is_visible(snap, oracle, tomb, &rv) {
                keep |= 1u64 << b;
                left += 1;
            }
            m &= m - 1;
        }
        *word = keep;
    }
    left
}
