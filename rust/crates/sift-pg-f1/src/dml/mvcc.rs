use crate::tomb::tomb::CSiftTomb;
use crate::tomb::tomb::{SIFT_TOMB_HOT, SIFT_TOMB_LOCK, SIFT_TOMB_UPDATE};
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::pg::{FIRST_NORMAL_XID, FROZEN_XID};
use sift_table_f1::mvcc::{DelState, VerState};
use std::collections::HashMap;
const SIFT_TBL_HOPS_MAX: usize = 65536;
const SIFT_CHAIN_TRIES: usize = 1_048_576;
use crate::abi::consts::{SIFT_TBL_REC_DEAD, SIFT_TBL_REC_SPEC};
use crate::abi::consts_shared::SNAPSHOT_MVCC;
const SNAPSHOT_SELF: i32 = 1;
use crate::abi::consts_shared::{SNAPSHOT_ANY, SNAPSHOT_DIRTY};
const SNAPSHOT_NON_VACUUMABLE: i32 = 6;
const DIRTY_XID_ABORTED: i32 = 3;
const DIRTY_XID_RUNNING: i32 = 5;
pub use crate::abi::sift_types::CSiftColVerSum;
use crate::table::leaf::SIFT_XSTAT_SELF;
const _: () = assert!(size_of::<CSiftColVerSum>() == 16);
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
    pub tuple: *mut c_void,
}
const _: () = assert!(size_of::<CSiftTblRowVer>() == 40);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblDel {
    pub state: i32,
    pub xid: u32,
    pub cid: u32,
    pub _pad0: u32,
    pub succ: u64,
    pub hot: bool,
    pub _pad1: [u8; 3],
    pub lockxid: u32,
    pub self_locked: bool,
    pub _pad2: [u8; 7],
}
const _: () = assert!(size_of::<CSiftTblDel>() == 40);
#[derive(Default)]
struct HopEntry {
    relid: u32,
    relnumber: u32,
    generation: u64,
    map: HashMap<u64, u64>,
}
thread_local! {
    static CHAIN_HOPS: RefCell<HashMap<usize, HopEntry>> = RefCell::new(HashMap::new());
}
pub(crate) fn clear_chain_hops_for_st(st_key: usize) {
    CHAIN_HOPS.with(|cell| {
        cell.borrow_mut().remove(&st_key);
    });
}
use crate::dml::leaf::{
    Q_F1_REL_FIELDS, t1_invariant_fail as sift_t1_invariant_fail,
    t1_rel_id_tomb_gen as sift_t1_rel_id_tomb_gen,
    t1_serial_conflict_out as sift_t1_serial_conflict_out, t1_snap_info as sift_t1_snap_info,
    t1_snap_set_dirty as sift_t1_snap_set_dirty, t1_xid_did_abort as sift_t1_xid_did_abort,
    t1_xid_dirty_status as sift_t1_xid_dirty_status, t1_xid_in_progress as sift_t1_xid_in_progress,
    t1_xid_is_current as sift_t1_xid_is_current, t1_xid_mvcc_status as sift_t1_xid_mvcc_status,
    t1_xid_mvcc_visible as sift_t1_xid_mvcc_visible, t1_xid_removable as sift_t1_xid_removable,
    t1_xid_self_visible as sift_t1_xid_self_visible,
};
use crate::tomb::entry::{sift_tomb_deletes as sift_t1_tomb_deletes, sift_tomb_find};
#[inline]
unsafe fn sift_t1_tomb_find(
    st: *const sift_abi::HostTableState,
    key: u64,
    n_out: &mut i32,
) -> *const CSiftTomb {
    let tomb_ptr = crate::table::f2::leaf::tbl_q_ptr(Q_F1_REL_FIELDS, st.cast(), ptr::null(), 4);
    unsafe { sift_tomb_find(tomb_ptr.cast(), key, n_out) }
}
pub extern "C" fn sift_tbl_xid_aborted(xid: u32) -> bool {
    sift_t1_xid_dirty_status(xid) == DIRTY_XID_ABORTED
}
pub unsafe fn sift_tbl_xid_removable(rel: *mut sift_abi::HostRel, xid: u32) -> bool {
    if xid < FIRST_NORMAL_XID {
        return true;
    }
    sift_t1_xid_removable(rel, xid)
}
pub unsafe fn sift_tbl_del_state(
    st: *const sift_abi::HostTableState,
    key: u64,
    del_out: *mut CSiftTblDel,
) {
    unsafe {
        let mut del = CSiftTblDel {
            state: DelState::None as i32,
            ..CSiftTblDel::default()
        };
        let mut n = 0i32;
        let e_ptr = sift_t1_tomb_find(st, key, &mut n);
        if !e_ptr.is_null() && n > 0 {
            let ents = slice::from_raw_parts(e_ptr, n as usize);
            for e in ents {
                let status = sift_t1_xid_dirty_status(e.xid);
                if e.kind == SIFT_TOMB_LOCK {
                    if status == SIFT_XSTAT_SELF {
                        del.self_locked = true;
                    } else if status == DIRTY_XID_RUNNING {
                        del.lockxid = e.xid;
                    }
                    continue;
                }
                if status == DIRTY_XID_ABORTED {
                    continue;
                }
                del.state = if status == SIFT_XSTAT_SELF {
                    DelState::Self_ as i32
                } else if status == DIRTY_XID_RUNNING {
                    DelState::InProgress as i32
                } else if e.kind == SIFT_TOMB_UPDATE {
                    DelState::Updated as i32
                } else {
                    DelState::Deleted as i32
                };
                del.xid = e.xid;
                del.cid = e.cid;
                del.succ = e.succ;
                del.hot = e.kind == SIFT_TOMB_UPDATE && (e.flags & SIFT_TOMB_HOT) != 0;
            }
        }
        *del_out = del;
    }
}
pub unsafe fn sift_tbl_hot_next(
    st: *const sift_abi::HostTableState,
    key: u64,
    succ_out: &mut u64,
) -> bool {
    let mut del = CSiftTblDel::default();
    unsafe { sift_tbl_del_state(st, key, &mut del) };
    *succ_out = del.succ;
    del.hot
}
pub unsafe fn sift_tbl_inserted_visible(
    snapshot: *mut sift_abi::HostSnap,
    rv_ptr: *const CSiftTblRowVer,
    dead_out: &mut bool,
) -> bool {
    unsafe {
        let rv = &*rv_ptr;
        *dead_out = false;
        let (mut stype, mut curcid) = (0i32, 0u32);
        sift_t1_snap_info(snapshot, &mut stype, &mut curcid);
        if stype == SNAPSHOT_DIRTY {
            sift_t1_snap_set_dirty(snapshot.cast(), 0, 0, 0);
        }
        if rv.xmin == 0 {
            return true;
        }
        if (rv.flags & SIFT_TBL_REC_DEAD) != 0 {
            *dead_out = true;
            return stype == SNAPSHOT_ANY;
        }
        match stype {
            SNAPSHOT_ANY => true,
            SNAPSHOT_MVCC => {
                let status = sift_t1_xid_mvcc_status(rv.xmin, snapshot, true);
                *dead_out = status == DIRTY_XID_ABORTED;
                sift_t1_xid_mvcc_visible(status, rv.cmin, snapshot)
            }
            SNAPSHOT_SELF => {
                if sift_t1_xid_self_visible(rv.xmin) {
                    return true;
                }
                *dead_out = !sift_t1_xid_in_progress(rv.xmin);
                false
            }
            SNAPSHOT_DIRTY | SNAPSHOT_NON_VACUUMABLE => {
                let status = sift_t1_xid_dirty_status(rv.xmin);
                if status == DIRTY_XID_RUNNING && stype == SNAPSHOT_DIRTY {
                    let tok = if (rv.flags & SIFT_TBL_REC_SPEC) != 0 {
                        rv.token
                    } else {
                        0
                    };
                    sift_t1_snap_set_dirty(snapshot.cast(), rv.xmin, 0, tok);
                }
                let aborted = status == DIRTY_XID_ABORTED;
                *dead_out = aborted;
                !aborted
            }
            _ => sift_t1_invariant_fail(c"sift_table: unsupported snapshot type".as_ptr()),
        }
    }
}
pub unsafe fn sift_tbl_ver_state(
    rel: *mut sift_abi::HostRel,
    snapshot: *mut sift_abi::HostSnap,
    sum_ptr: *const CSiftColVerSum,
) -> i32 {
    unsafe {
        let sum = &*sum_ptr;
        if !sum.any {
            return VerState::All as i32;
        }
        if snapshot.is_null() || sum.frozen_rows || sum.xmin_lo != sum.xmin_hi {
            return VerState::Rows as i32;
        }
        let (mut stype, mut curcid) = (0i32, 0u32);
        sift_t1_snap_info(snapshot, &mut stype, &mut curcid);
        if stype != SNAPSHOT_MVCC {
            return VerState::Rows as i32;
        }
        if sift_t1_xid_is_current(sum.xmin_lo) {
            return if sum.cmin_hi < curcid {
                VerState::All as i32
            } else {
                VerState::Rows as i32
            };
        }
        let rv = CSiftTblRowVer {
            key: 0,
            wbuf: false,
            _pad0: [0; 3],
            xmin: sum.xmin_lo,
            cmin: 0,
            flags: 0,
            _pad1: [0; 2],
            token: 0,
            _pad2: 0,
            tuple: ptr::null_mut(),
        };
        let mut dead = false;
        if sift_tbl_inserted_visible(snapshot, &rv, &mut dead) {
            return VerState::All as i32;
        }
        if !dead {
            sift_t1_serial_conflict_out(rel, sum.xmin_lo, snapshot);
        }
        VerState::None as i32
    }
}
unsafe fn ended_by(
    rel: *mut sift_abi::HostRel,
    st: *const sift_abi::HostTableState,
    snapshot: *mut sift_abi::HostSnap,
    key: u64,
) -> Option<CSiftTomb> {
    unsafe {
        let mut n = 0i32;
        let e_ptr = sift_t1_tomb_find(st, key, &mut n);
        if e_ptr.is_null() || n <= 0 {
            return None;
        }
        let (mut stype, mut curcid) = (0i32, 0u32);
        sift_t1_snap_info(snapshot, &mut stype, &mut curcid);
        let ents = slice::from_raw_parts(e_ptr, n as usize);
        let mut end: Option<CSiftTomb> = None;
        for e in ents {
            if e.kind == SIFT_TOMB_LOCK {
                continue;
            }
            if sift_t1_tomb_deletes(snapshot, e) {
                end = Some(*e);
            } else if stype == SNAPSHOT_MVCC && e.xid != 0 && !sift_t1_xid_did_abort(e.xid) {
                sift_t1_serial_conflict_out(rel, e.xid, snapshot);
            }
        }
        end
    }
}
pub unsafe fn sift_tbl_visible(
    rel: *mut sift_abi::HostRel,
    st: *const sift_abi::HostTableState,
    snapshot: *mut sift_abi::HostSnap,
    rv_ptr: *const CSiftTblRowVer,
) -> bool {
    unsafe {
        let (mut dead, rv) = (false, &*rv_ptr);
        if !sift_tbl_inserted_visible(snapshot, rv_ptr, &mut dead) {
            let (mut stype, mut curcid) = (0i32, 0u32);
            sift_t1_snap_info(snapshot, &mut stype, &mut curcid);
            if !dead && stype == SNAPSHOT_MVCC {
                sift_t1_serial_conflict_out(rel, rv.xmin, snapshot);
            }
            return false;
        }
        ended_by(rel, st, snapshot, rv.key).is_none()
    }
}
pub unsafe fn sift_tbl_deleted_by_self(
    st: *const sift_abi::HostTableState,
    snapshot: *mut sift_abi::HostSnap,
    key: u64,
) -> bool {
    unsafe {
        let mut n = 0i32;
        let e_ptr = sift_t1_tomb_find(st, key, &mut n);
        if e_ptr.is_null() || n <= 0 {
            return false;
        }
        let ents = slice::from_raw_parts(e_ptr, n as usize);
        for e in ents {
            if e.kind != SIFT_TOMB_LOCK
                && sift_t1_xid_is_current(e.xid)
                && sift_t1_tomb_deletes(snapshot, e)
            {
                return true;
            }
        }
        false
    }
}
pub unsafe fn sift_tbl_chain_skip(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    snapshot: *mut sift_abi::HostSnap,
    mut key: u64,
    dead: *mut bool,
) -> u64 {
    unsafe {
        let (mut stype, mut curcid) = (0i32, 0u32);
        sift_t1_snap_info(snapshot, &mut stype, &mut curcid);
        let use_hops = stype == SNAPSHOT_MVCC || stype == SNAPSHOT_DIRTY || stype == SNAPSHOT_SELF;
        let (from, st_key) = (key, st as usize);
        let (mut relid, mut relnumber, mut tomb_gen, mut had_hop) = (0u32, 0u32, 0u64, false);
        let mut settled = from;
        if use_hops {
            sift_t1_rel_id_tomb_gen(st, &mut relid, &mut relnumber, &mut tomb_gen);
            CHAIN_HOPS.with(|cell| {
                let mut tbl = cell.borrow_mut();
                let entry = tbl.entry(st_key).or_default();
                if entry.relid != relid
                    || entry.relnumber != relnumber
                    || entry.generation != tomb_gen
                {
                    entry.map.clear();
                    entry.relid = relid;
                    entry.relnumber = relnumber;
                    entry.generation = tomb_gen;
                }
                if let Some(&to) = entry.map.get(&from) {
                    settled = to;
                    had_hop = true;
                }
            });
        }
        key = settled;
        for _ in 0..SIFT_CHAIN_TRIES {
            let Some(e) = ended_by(rel, st, snapshot, key) else {
                break;
            };
            if e.kind != SIFT_TOMB_UPDATE || (e.flags & SIFT_TOMB_HOT) == 0 {
                break;
            }
            let gone = sift_tbl_xid_removable(rel, e.xid);
            if !dead.is_null() {
                *dead &= gone;
            }
            key = e.succ;
            if gone && settled == e.key {
                settled = key;
            }
        }
        if use_hops && settled != from {
            CHAIN_HOPS.with(|cell| {
                let mut tbl = cell.borrow_mut();
                let entry = tbl.entry(st_key).or_default();
                if entry.relid == relid
                    && entry.relnumber == relnumber
                    && entry.generation == tomb_gen
                    && (had_hop || entry.map.len() < SIFT_TBL_HOPS_MAX)
                {
                    entry.map.insert(from, settled);
                }
            });
        }
        key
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
pub(crate) unsafe fn sift_rs_f1_tbl_vers_bsearch(
    sbs: *const u32,
    nsb: u32,
    sb: u32,
    u_out: &mut u32,
) -> bool {
    if nsb == 0 || sbs.is_null() {
        return false;
    }
    let slice = unsafe { slice::from_raw_parts(sbs, nsb as usize) };
    if sb < slice[0] || sb > slice[slice.len() - 1] {
        return false;
    }
    if let Ok(idx) = slice.binary_search(&sb) {
        *u_out = idx as u32;
        true
    } else {
        false
    }
}
const _: u32 = FROZEN_XID;
