//! Live C-ABI cutover for `src/table/f1/{mvcc,vers,verify,keyorder}.c` (all 4 deleted),
//! backed by `sift-table-f1`.

use crate::r3_f1_ct_ffi::core_tomb::CSiftTomb;
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::pg::FIRST_NORMAL_XID;
use sift_abi::pg::FROZEN_XID;
use std::collections::HashMap;

use sift_table_f1::mvcc::{DelState, VerState};

use crate::r3_f1_ct_ffi::core_tomb::{SIFT_TOMB_HOT, SIFT_TOMB_LOCK, SIFT_TOMB_UPDATE};

const SIFT_TBL_HOPS_MAX: usize = 65536;
const SIFT_CHAIN_TRIES: usize = 1_048_576;
const SIFT_TBL_REC_DEAD: u16 = 0x0001;
const SIFT_TBL_REC_SPEC: u16 = 0x0002;

const SNAPSHOT_MVCC: i32 = 0;
const SNAPSHOT_SELF: i32 = 1;
const SNAPSHOT_ANY: i32 = 2;
const SNAPSHOT_DIRTY: i32 = 4;
const SNAPSHOT_NON_VACUUMABLE: i32 = 6;

const SIFT_XSTAT_ABORTED: i32 = 3;
const SIFT_XSTAT_SELF: i32 = 4;
const SIFT_XSTAT_RUNNING: i32 = 5;

/// C-ABI `SiftColVerSum` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColVerSum {
    pub any: bool,
    pub frozen_rows: bool,
    pub _pad: [u8; 2],
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
}

const _: () = assert!(size_of::<CSiftColVerSum>() == 16);

/// C-ABI `SiftTblRowVer` (40 bytes).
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

/// C-ABI `SiftTblDel` (32 bytes).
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

/// Drops cached HOT-chain hops for a retired or evicted `SiftTblRel` handle.
pub(crate) fn clear_chain_hops_for_st(st_key: usize) {
    CHAIN_HOPS.with(|cell| {
        cell.borrow_mut().remove(&st_key);
    });
}

use crate::f1_tbl_dml_ffi::f1_leaf::{
    Q_F1_REL_FIELDS, t1_invariant_fail as sift_t1_invariant_fail,
    t1_rel_id_tomb_gen as sift_t1_rel_id_tomb_gen,
    t1_serial_conflict_out as sift_t1_serial_conflict_out, t1_snap_info as sift_t1_snap_info,
    t1_snap_set_dirty as sift_t1_snap_set_dirty, t1_xid_did_abort as sift_t1_xid_did_abort,
    t1_xid_dirty_status as sift_t1_xid_dirty_status, t1_xid_in_progress as sift_t1_xid_in_progress,
    t1_xid_is_current as sift_t1_xid_is_current, t1_xid_mvcc_status as sift_t1_xid_mvcc_status,
    t1_xid_mvcc_visible as sift_t1_xid_mvcc_visible, t1_xid_removable as sift_t1_xid_removable,
    t1_xid_self_visible as sift_t1_xid_self_visible,
};
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::{
    sift_tomb_deletes as sift_t1_tomb_deletes, sift_tomb_find,
};

#[inline]
unsafe fn sift_t1_tomb_find(st: *const c_void, key: u64, n_out: *mut i32) -> *const CSiftTomb {
    let tomb_ptr = crate::r3_tbl2_ffi::tbl_leaf::tbl_q_ptr(Q_F1_REL_FIELDS, st, ptr::null(), 4);
    // SAFETY: `tomb_ptr` is `&st->tomb`.
    unsafe { sift_tomb_find(tomb_ptr.cast(), key, n_out) }
}

/// Direct C export: `sift_tbl_xid_aborted`.
pub extern "C" fn sift_tbl_xid_aborted(xid: u32) -> bool {
    // SAFETY: queries dirty xid status.
    unsafe { sift_t1_xid_dirty_status(xid) == SIFT_XSTAT_ABORTED }
}

/// Direct C export: `sift_tbl_xid_removable`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_xid_removable(rel: *mut c_void, xid: u32) -> bool {
    if xid < FIRST_NORMAL_XID {
        return true;
    }
    // SAFETY: queries `GlobalVisCheckRemovableXid`.
    unsafe { sift_t1_xid_removable(rel, xid) }
}

/// Direct C export: `sift_tbl_del_state`.
///
/// # Safety
/// `st` and `del_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_del_state(
    st: *const c_void,
    key: u64,
    del_out: *mut CSiftTblDel,
) {
    let mut del = CSiftTblDel {
        state: DelState::None as i32,
        ..CSiftTblDel::default()
    };
    let mut n = 0i32;
    // SAFETY: queries tombstone log for `key`.
    let e_ptr = unsafe { sift_t1_tomb_find(st, key, &mut n) };
    if !e_ptr.is_null() && n > 0 {
        // SAFETY: `e_ptr` holds `n` entries.
        let ents = unsafe { slice::from_raw_parts(e_ptr, n as usize) };
        for e in ents {
            // SAFETY: queries dirty xid status.
            let status = unsafe { sift_t1_xid_dirty_status(e.xid) };
            if e.kind == SIFT_TOMB_LOCK {
                if status == SIFT_XSTAT_SELF {
                    del.self_locked = true;
                } else if status == SIFT_XSTAT_RUNNING {
                    del.lockxid = e.xid;
                }
                continue;
            }
            if status == SIFT_XSTAT_ABORTED {
                continue;
            }
            del.state = if status == SIFT_XSTAT_SELF {
                DelState::Self_ as i32
            } else if status == SIFT_XSTAT_RUNNING {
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
    // SAFETY: `del_out` is writable.
    unsafe { *del_out = del };
}

/// Direct C export: `sift_tbl_hot_next`.
///
/// # Safety
/// `st` and `succ_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_hot_next(
    st: *const c_void,
    key: u64,
    succ_out: *mut u64,
) -> bool {
    let mut del = CSiftTblDel::default();
    // SAFETY: `st` is valid.
    unsafe { sift_tbl_del_state(st, key, &mut del) };
    // SAFETY: `succ_out` is writable.
    unsafe { *succ_out = del.succ };
    del.hot
}

/// Direct C export: `sift_tbl_inserted_visible`.
///
/// # Safety
/// `snapshot`, `rv`, and `dead_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_inserted_visible(
    snapshot: *mut c_void,
    rv_ptr: *const CSiftTblRowVer,
    dead_out: *mut bool,
) -> bool {
    // SAFETY: `rv_ptr` and `dead_out` are valid.
    let rv = unsafe { &*rv_ptr };
    // SAFETY: `dead_out` is writable.
    unsafe { *dead_out = false };
    let mut stype = 0i32;
    let mut curcid = 0u32;
    // SAFETY: reads `snapshot->snapshot_type` and `curcid`.
    unsafe { sift_t1_snap_info(snapshot, &mut stype, &mut curcid) };
    if stype == SNAPSHOT_DIRTY {
        // SAFETY: clears dirty snapshot fields.
        unsafe { sift_t1_snap_set_dirty(snapshot, 0, 0, 0) };
    }
    if rv.xmin == 0 {
        return true;
    }
    if (rv.flags & SIFT_TBL_REC_DEAD) != 0 {
        // SAFETY: `dead_out` is writable.
        unsafe { *dead_out = true };
        return stype == SNAPSHOT_ANY;
    }
    match stype {
        SNAPSHOT_ANY => true,
        SNAPSHOT_MVCC => {
            // SAFETY: checks MVCC xid status.
            let status = unsafe { sift_t1_xid_mvcc_status(rv.xmin, snapshot, true) };
            // SAFETY: `dead_out` is writable.
            unsafe { *dead_out = status == SIFT_XSTAT_ABORTED };
            // SAFETY: checks MVCC visibility.
            unsafe { sift_t1_xid_mvcc_visible(status, rv.cmin, snapshot) }
        }
        SNAPSHOT_SELF => {
            // SAFETY: checks self visibility.
            if unsafe { sift_t1_xid_self_visible(rv.xmin) } {
                return true;
            }
            // SAFETY: checks whether xid is still in progress.
            unsafe { *dead_out = !sift_t1_xid_in_progress(rv.xmin) };
            false
        }
        SNAPSHOT_DIRTY | SNAPSHOT_NON_VACUUMABLE => {
            // SAFETY: queries dirty xid status.
            let status = unsafe { sift_t1_xid_dirty_status(rv.xmin) };
            if status == SIFT_XSTAT_RUNNING && stype == SNAPSHOT_DIRTY {
                let tok = if (rv.flags & SIFT_TBL_REC_SPEC) != 0 {
                    rv.token
                } else {
                    0
                };
                // SAFETY: records running inserter on dirty snapshot.
                unsafe { sift_t1_snap_set_dirty(snapshot, rv.xmin, 0, tok) };
            }
            let aborted = status == SIFT_XSTAT_ABORTED;
            // SAFETY: `dead_out` is writable.
            unsafe { *dead_out = aborted };
            !aborted
        }
        _ => {
            // SAFETY: triggers PG `SIFT_INVARIANT` on unsupported snapshot type.
            unsafe { sift_t1_invariant_fail(c"sift_table: unsupported snapshot type".as_ptr()) }
        }
    }
}

/// Direct C export: `sift_tbl_ver_state`.
///
/// # Safety
/// `rel`, `snapshot` (nullable), and `sum_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_ver_state(
    rel: *mut c_void,
    snapshot: *mut c_void,
    sum_ptr: *const CSiftColVerSum,
) -> i32 {
    // SAFETY: `sum_ptr` is valid.
    let sum = unsafe { &*sum_ptr };
    if !sum.any {
        return VerState::All as i32;
    }
    if snapshot.is_null() || sum.frozen_rows || sum.xmin_lo != sum.xmin_hi {
        return VerState::Rows as i32;
    }
    let mut stype = 0i32;
    let mut curcid = 0u32;
    // SAFETY: reads snapshot type and curcid.
    unsafe { sift_t1_snap_info(snapshot, &mut stype, &mut curcid) };
    if stype != SNAPSHOT_MVCC {
        return VerState::Rows as i32;
    }
    // SAFETY: checks if `xmin_lo` is current transaction.
    if unsafe { sift_t1_xid_is_current(sum.xmin_lo) } {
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
    // SAFETY: checks insertion visibility.
    if unsafe { sift_tbl_inserted_visible(snapshot, &rv, &mut dead) } {
        return VerState::All as i32;
    }
    if !dead {
        // SAFETY: records SSI conflict out.
        unsafe { sift_t1_serial_conflict_out(rel, sum.xmin_lo, snapshot) };
    }
    VerState::None as i32
}

unsafe fn ended_by(
    rel: *mut c_void,
    st: *const c_void,
    snapshot: *mut c_void,
    key: u64,
) -> Option<CSiftTomb> {
    let mut n = 0i32;
    // SAFETY: queries tombstone log for `key`.
    let e_ptr = unsafe { sift_t1_tomb_find(st, key, &mut n) };
    if e_ptr.is_null() || n <= 0 {
        return None;
    }
    let mut stype = 0i32;
    let mut curcid = 0u32;
    // SAFETY: reads snapshot type.
    unsafe { sift_t1_snap_info(snapshot, &mut stype, &mut curcid) };
    // SAFETY: `e_ptr` holds `n` entries.
    let ents = unsafe { slice::from_raw_parts(e_ptr, n as usize) };
    let mut end: Option<CSiftTomb> = None;
    for e in ents {
        if e.kind == SIFT_TOMB_LOCK {
            continue;
        }
        // SAFETY: tests whether tombstone deletes row for `snapshot`.
        if unsafe { sift_t1_tomb_deletes(snapshot, e) } {
            end = Some(*e);
        } else if stype == SNAPSHOT_MVCC
            && e.xid != 0
            // SAFETY: checks whether xid aborted.
            && !unsafe { sift_t1_xid_did_abort(e.xid) }
        {
            // SAFETY: records SSI conflict out.
            unsafe { sift_t1_serial_conflict_out(rel, e.xid, snapshot) };
        }
    }
    end
}

/// Direct C export: `sift_tbl_visible`.
///
/// # Safety
/// `rel`, `st`, `snapshot`, and `rv_ptr` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_visible(
    rel: *mut c_void,
    st: *const c_void,
    snapshot: *mut c_void,
    rv_ptr: *const CSiftTblRowVer,
) -> bool {
    let mut dead = false;
    // SAFETY: `rv_ptr` is valid.
    let rv = unsafe { &*rv_ptr };
    // SAFETY: tests insertion visibility.
    if !unsafe { sift_tbl_inserted_visible(snapshot, rv_ptr, &mut dead) } {
        let mut stype = 0i32;
        let mut curcid = 0u32;
        // SAFETY: reads snapshot type.
        unsafe { sift_t1_snap_info(snapshot, &mut stype, &mut curcid) };
        if !dead && stype == SNAPSHOT_MVCC {
            // SAFETY: records SSI conflict out.
            unsafe { sift_t1_serial_conflict_out(rel, rv.xmin, snapshot) };
        }
        return false;
    }
    // SAFETY: checks tombstone log.
    unsafe { ended_by(rel, st, snapshot, rv.key) }.is_none()
}

/// Direct C export: `sift_tbl_deleted_by_self`.
///
/// # Safety
/// `st` and `snapshot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_deleted_by_self(
    st: *const c_void,
    snapshot: *mut c_void,
    key: u64,
) -> bool {
    let mut n = 0i32;
    // SAFETY: queries tombstone log for `key`.
    let e_ptr = unsafe { sift_t1_tomb_find(st, key, &mut n) };
    if e_ptr.is_null() || n <= 0 {
        return false;
    }
    // SAFETY: `e_ptr` holds `n` entries.
    let ents = unsafe { slice::from_raw_parts(e_ptr, n as usize) };
    for e in ents {
        if e.kind != SIFT_TOMB_LOCK
            // SAFETY: checks if entry xid is current xact.
            && unsafe { sift_t1_xid_is_current(e.xid) }
            // SAFETY: checks if entry deletes for snapshot.
            && unsafe { sift_t1_tomb_deletes(snapshot, e) }
        {
            return true;
        }
    }
    false
}

/// Direct C export: `sift_tbl_chain_skip`.
///
/// # Safety
/// `rel`, `st`, `snapshot`, and `dead` (nullable) must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_chain_skip(
    rel: *mut c_void,
    st: *mut c_void,
    snapshot: *mut c_void,
    mut key: u64,
    dead: *mut bool,
) -> u64 {
    let mut stype = 0i32;
    let mut curcid = 0u32;
    // SAFETY: reads snapshot type.
    unsafe { sift_t1_snap_info(snapshot, &mut stype, &mut curcid) };
    let use_hops = stype == SNAPSHOT_MVCC || stype == SNAPSHOT_DIRTY || stype == SNAPSHOT_SELF;
    let from = key;
    let st_key = st as usize;
    let mut relid = 0u32;
    let mut relnumber = 0u32;
    let mut tomb_gen = 0u64;
    let mut had_hop = false;
    let mut settled = from;
    if use_hops {
        // SAFETY: reads `st->relid`, `st->relnumber`, and `st->tomb.gen`.
        unsafe { sift_t1_rel_id_tomb_gen(st, &mut relid, &mut relnumber, &mut tomb_gen) };
        CHAIN_HOPS.with(|cell| {
            let mut tbl = cell.borrow_mut();
            let entry = tbl.entry(st_key).or_default();
            if entry.relid != relid || entry.relnumber != relnumber || entry.generation != tomb_gen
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
        // SAFETY: inspects tombstones for `key`.
        let Some(e) = (unsafe { ended_by(rel, st, snapshot, key) }) else {
            break;
        };
        if e.kind != SIFT_TOMB_UPDATE || (e.flags & SIFT_TOMB_HOT) == 0 {
            break;
        }
        // SAFETY: checks if update xid is removable by all snapshots.
        let gone = unsafe { sift_tbl_xid_removable(rel, e.xid) };
        if !dead.is_null() {
            // SAFETY: `dead` is writable.
            unsafe { *dead &= gone };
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

/// Computes `out_of_order_pct` for `sift_tbl_key_state` (`keyorder.c`).
pub(crate) fn sift_rs_f1_tbl_key_ooo_pct(units: i64, point: f64) -> f64 {
    if units > 1 {
        let raw = 100.0 * (point - 1.0) / ((units - 1) as f64);
        raw.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

/// Binary searches sorted `sbs[0..nsb]` for `sb` (`vers_find` in `vers.c`).
///
/// # Safety
/// `sbs` must hold `nsb` ascending `u32` values.
pub(crate) unsafe fn sift_rs_f1_tbl_vers_bsearch(
    sbs: *const u32,
    nsb: u32,
    sb: u32,
    u_out: *mut u32,
) -> bool {
    if nsb == 0 || sbs.is_null() {
        return false;
    }
    // SAFETY: `sbs` holds `nsb` elements.
    let slice = unsafe { slice::from_raw_parts(sbs, nsb as usize) };
    if sb < slice[0] || sb > slice[slice.len() - 1] {
        return false;
    }
    if let Ok(idx) = slice.binary_search(&sb) {
        // SAFETY: `u_out` is writable.
        unsafe { *u_out = idx as u32 };
        true
    } else {
        false
    }
}

/// Suppress unused constant warning.
const _: u32 = FROZEN_XID;
