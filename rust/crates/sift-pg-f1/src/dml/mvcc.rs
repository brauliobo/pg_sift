//! Which rows of Format 1 a snapshot sees.
use crate::abi::consts::{SIFT_TBL_REC_DEAD, SIFT_TBL_REC_SPEC};
use crate::common::invariant_err;
use crate::dml::open_table::F1Table;
use crate::tomb::tomb::{CSiftTomb, SIFT_TOMB_HOT, SIFT_TOMB_LOCK, SIFT_TOMB_UPDATE};
use crate::tomb::verdict::tomb_deletes;
use crate::xact::{self, SnapshotType, XidStatus};
use core::cell::RefCell;
use core::mem::size_of;
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_table_f1::mvcc::{DelState, VerState, VerSum};
use std::collections::HashMap;
const SIFT_TBL_HOPS_MAX: usize = 65536;
const SIFT_CHAIN_TRIES: usize = 1_048_576;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblRowVer {
    pub key: u64,
    pub wbuf: bool,
    pub _pad0: [u8; 3],
    pub xmin: u32,
    pub cmin: u32,
    pub flags: u16,
    pub _pad1: [u8; 2],
    pub token: u32,
    pub _pad2: u32,
    pub tuple: *mut sift_pg_base::sys::pg::HeapTupleData,
}
const _: () = assert!(size_of::<CSiftTblRowVer>() == 40);
impl Default for CSiftTblRowVer {
    fn default() -> Self {
        Self {
            key: 0,
            wbuf: false,
            _pad0: [0; 3],
            xmin: 0,
            cmin: 0,
            flags: 0,
            _pad1: [0; 2],
            token: 0,
            _pad2: 0,
            tuple: core::ptr::null_mut(),
        }
    }
}
impl CSiftTblRowVer {
    pub(crate) fn take_tuple(&mut self) -> Result<crate::dml::heap_tuple::HeapTuple, SiftError> {
        let raw = core::mem::replace(&mut self.tuple, core::ptr::null_mut());
        // SAFETY: `self.tuple` holds an owned palloc'd `HeapTuple` cleared above so it is freed once.
        unsafe { crate::dml::heap_tuple::HeapTuple::from_raw(raw) }
    }
}
/// What the tombstones of a row say about its deletion.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deletion {
    pub(crate) state: DelState,
    pub(crate) xid: u32,
    pub(crate) cid: u32,
    pub(crate) succ: u64,
    /// The next version has no index entries of its own.
    pub(crate) hot: bool,
    pub(crate) lockxid: u32,
    pub(crate) self_locked: bool,
}
impl Deletion {
    pub(crate) fn of(ents: &[CSiftTomb]) -> Result<Self, SiftError> {
        let none = DelState::None;
        let mut del = Self { state: none, xid: 0, cid: 0, succ: 0, hot: false, lockxid: 0, self_locked: false };
        for e in ents {
            let status = xact::status(e.xid)?;
            if e.kind == SIFT_TOMB_LOCK {
                match status {
                    XidStatus::Own => del.self_locked = true,
                    XidStatus::Running => del.lockxid = e.xid,
                    _ => {}
                }
                continue;
            }
            del.state = match status {
                XidStatus::Aborted => continue,
                XidStatus::Own => DelState::Self_,
                XidStatus::Running => DelState::InProgress,
                _ if e.kind == SIFT_TOMB_UPDATE => DelState::Updated,
                _ => DelState::Deleted,
            };
            (del.xid, del.cid, del.succ) = (e.xid, e.cid, e.succ);
            del.hot = is_hot(e);
        }
        Ok(del)
    }
    pub(crate) fn is_over(&self) -> bool {
        matches!(self.state, DelState::Deleted | DelState::Updated)
    }
    /// Whether no transaction needs the row any more.
    pub(crate) fn removable(&self, rel: &HostRel) -> Result<bool, SiftError> {
        Ok(self.is_over() && xact::removable(rel, self.xid)?)
    }
    /// The next version, when the indexes do not name it.
    pub(crate) fn hot_next(&self) -> Option<u64> {
        self.hot.then_some(self.succ)
    }
}
fn is_hot(e: &CSiftTomb) -> bool {
    e.kind == SIFT_TOMB_UPDATE && (e.flags & SIFT_TOMB_HOT) != 0
}
/// What a snapshot makes of the insert of a row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Insert {
    Seen,
    Hidden,
    /// Hidden from everybody.
    Dead,
}
impl Insert {
    fn seen_if(seen: bool, otherwise: Self) -> Self {
        if seen { Self::Seen } else { otherwise }
    }
}
/// A dirty snapshot also learns who is inserting the row.
pub(crate) fn insert_of(snap: &HostSnap, row: &CSiftTblRowVer) -> Result<Insert, SiftError> {
    let kind = xact::kind(snap);
    if kind == SnapshotType::SNAPSHOT_DIRTY {
        xact::report(snap, 0, 0, 0);
    }
    if row.xmin == 0 {
        return Ok(Insert::Seen);
    }
    if (row.flags & SIFT_TBL_REC_DEAD) != 0 {
        return Ok(Insert::seen_if(kind == SnapshotType::SNAPSHOT_ANY, Insert::Dead));
    }
    Ok(match kind {
        SnapshotType::SNAPSHOT_ANY => Insert::Seen,
        SnapshotType::SNAPSHOT_MVCC => match xact::status_for(snap, row.xmin)? {
            XidStatus::Committed => Insert::Seen,
            XidStatus::Own => Insert::seen_if(row.cmin < xact::command(snap), Insert::Hidden),
            XidStatus::Aborted => Insert::Dead,
            XidStatus::NotSeen | XidStatus::Running => Insert::Hidden,
        },
        SnapshotType::SNAPSHOT_SELF => {
            if xact::is_own(row.xmin) || xact::did_commit(row.xmin)? {
                Insert::Seen
            } else if xact::in_progress(row.xmin)? {
                Insert::Hidden
            } else {
                Insert::Dead
            }
        }
        SnapshotType::SNAPSHOT_DIRTY | SnapshotType::SNAPSHOT_NON_VACUUMABLE => {
            let status = xact::status(row.xmin)?;
            if status == XidStatus::Running && kind == SnapshotType::SNAPSHOT_DIRTY {
                xact::report(snap, row.xmin, 0, if (row.flags & SIFT_TBL_REC_SPEC) != 0 { row.token } else { 0 });
            }
            Insert::seen_if(status != XidStatus::Aborted, Insert::Dead)
        }
        SnapshotType(other) => return Err(invariant_err(format!("sift_table: unsupported snapshot type {other}"))),
    })
}
/// What a snapshot makes of all inserts of a unit.
pub(crate) fn unit_inserts(rel: &HostRel, snap: Option<&HostSnap>, sum: &VerSum) -> Result<VerState, SiftError> {
    if !sum.any {
        return Ok(VerState::All);
    }
    let one_insert = !sum.frozen_rows && sum.xmin_lo == sum.xmin_hi;
    let Some(snap) = snap.filter(|snap| one_insert && xact::is_mvcc(snap)) else {
        return Ok(VerState::Rows);
    };
    Ok(match xact::status_for(snap, sum.xmin_lo)? {
        XidStatus::Committed => VerState::All,
        XidStatus::Own if sum.cmin_hi < xact::command(snap) => VerState::All,
        XidStatus::Own => VerState::Rows,
        XidStatus::Aborted => VerState::None,
        XidStatus::NotSeen | XidStatus::Running => {
            xact::conflict_out(rel, snap, sum.xmin_lo)?;
            VerState::None
        }
    })
}
#[derive(Default)]
struct HopEntry {
    relid: u32,
    relnumber: u32,
    generation: u64,
    map: HashMap<u64, u64>,
}
sift_pg_base::pg_backend_local! {
    static CHAIN_HOPS: RefCell<HashMap<usize, HopEntry>> = RefCell::new(HashMap::new());
}
pub(crate) fn clear_chain_hops_for_st(st_key: usize) {
    CHAIN_HOPS.with(|cell| {
        cell.borrow_mut().remove(&st_key);
    });
}
/// Runs `f` on the settled steps of the chains of a table, which hold for one state of its tombstones.
fn with_hops<R>(st_key: usize, now: (u32, u32, u64), f: impl FnOnce(&mut HashMap<u64, u64>) -> R) -> R {
    CHAIN_HOPS.with(|cell| {
        let mut tables = cell.borrow_mut();
        let entry = tables.entry(st_key).or_default();
        if (entry.relid, entry.relnumber, entry.generation) != now {
            entry.map.clear();
            (entry.relid, entry.relnumber, entry.generation) = now;
        }
        f(&mut entry.map)
    })
}
impl F1Table<'_> {
    /// What the tombstones say about the row.
    pub(crate) fn deletion(&mut self, key: u64) -> Result<Deletion, SiftError> {
        Deletion::of(self.log().find(key)?)
    }
    pub(crate) fn hot_next(&mut self, key: u64) -> Result<Option<u64>, SiftError> {
        Ok(self.deletion(key)?.hot_next())
    }
    /// The tombstone that ends the row for the snapshot.
    fn ended_by(&mut self, snap: &HostSnap, key: u64) -> Result<Option<CSiftTomb>, SiftError> {
        let (rel, mvcc, mut end) = (self.host(), xact::is_mvcc(snap), None);
        for e in self.log().find(key)?.iter().filter(|e| e.kind != SIFT_TOMB_LOCK) {
            if tomb_deletes(snap, e)? {
                end = Some(*e);
            } else if mvcc && e.xid != 0 && !xact::did_abort(e.xid)? {
                xact::conflict_out(rel, snap, e.xid)?;
            }
        }
        Ok(end)
    }
    pub(crate) fn sees(&mut self, snap: &HostSnap, row: &CSiftTblRowVer) -> Result<bool, SiftError> {
        match insert_of(snap, row)? {
            Insert::Seen => return Ok(self.ended_by(snap, row.key)?.is_none()),
            Insert::Hidden if xact::is_mvcc(snap) => xact::conflict_out(self.host(), snap, row.xmin)?,
            _ => {}
        }
        Ok(false)
    }
    pub(crate) fn deleted_by_self(&mut self, snap: &HostSnap, key: u64) -> Result<bool, SiftError> {
        for e in self.log().find(key)?.iter().filter(|e| e.kind != SIFT_TOMB_LOCK) {
            if xact::is_own(e.xid) && tomb_deletes(snap, e)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// The version of a chain that the snapshot may see, and whether nobody needs the versions before it.
    pub(crate) fn chain_skip(&mut self, snap: &HostSnap, from: u64) -> Result<(u64, bool), SiftError> {
        let keeps_hops = matches!(
            xact::kind(snap),
            SnapshotType::SNAPSHOT_MVCC | SnapshotType::SNAPSHOT_DIRTY | SnapshotType::SNAPSHOT_SELF
        );
        let (st_key, now, rel) = (self.state().addr(), self.version(), self.host());
        let hop = if keeps_hops { with_hops(st_key, now, |hops| hops.get(&from).copied()) } else { None };
        let (mut settled, mut all_gone) = (hop.unwrap_or(from), true);
        let mut key = settled;
        for _ in 0..SIFT_CHAIN_TRIES {
            let Some(e) = self.ended_by(snap, key)?.filter(is_hot) else {
                break;
            };
            let gone = xact::removable(rel, e.xid)?;
            all_gone &= gone;
            key = e.succ;
            if gone && settled == e.key {
                settled = key;
            }
        }
        if keeps_hops && settled != from {
            with_hops(st_key, now, |hops| {
                if hop.is_some() || hops.len() < SIFT_TBL_HOPS_MAX {
                    hops.insert(from, settled);
                }
            });
        }
        Ok((key, all_gone))
    }
}
pub(crate) fn sift_rs_f1_tbl_key_ooo_pct(units: i64, point: f64) -> f64 {
    if units > 1 {
        let raw = 100.0 * (point - 1.0) / ((units - 1) as f64);
        raw.clamp(0.0, 100.0)
    } else {
        0.0
    }
}
