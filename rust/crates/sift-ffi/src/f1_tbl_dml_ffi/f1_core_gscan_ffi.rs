//! Live C-ABI FFI shims for Format 1 DML `tomb_claim`/`chain_end`, group-scan
//! windowing & `src_map`, reader multi-part merge, freeze XID memo, and bulk-load
//! registry, backed by `#![forbid(unsafe_code)]` `sift-table-f1::core_gscan_engine`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_table_f1::core_gscan_engine::{
    ChainEndAction, F1LoadRegistry, F1XidFinalMemo, TombClaimAction, apply_freeze_groups,
    build_gscan_src_map, eval_chain_end_step, eval_tomb_claim, gscan_win_bounds, load_row_tid,
    reader_pick_min_sb_part,
};

use crate::guard::{opt_slice, opt_slice_mut};

use crate::f1_tbl_dml_ffi::f1_leaf::{
    t1_xid_did_commit as sift_t1_xid_did_commit, t1_xid_precedes as sift_t1_xid_precedes,
};

thread_local! {
    static F1_LOADS: RefCell<F1LoadRegistry> = RefCell::new(F1LoadRegistry::default());
}

/// Evaluates `tomb_claim` state machine (`tbl_core_pg_ext.c`).
/// Returns: `0`=Acquired, `1`=ReturnTm(`tm_out`), `2`=Updated(`succ_out`),
/// `3`=LockNotAvailable, `4`=WaitXid(`wx_out`), `5`=InvariantSelfDeleted.
///
/// # Safety
/// Optional output pointers must be writable when non-null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_tomb_claim_eval(
    del_state: c_int,
    del_xid: u32,
    del_cid: u32,
    del_succ: u64,
    lockxid: u32,
    cid: u32,
    wait: bool,
    wait_policy: c_int,
    locking: bool,
    tm_out: *mut c_int,
    succ_out: *mut u64,
    wx_out: *mut u32,
) -> c_int {
    match eval_tomb_claim(
        del_state,
        del_xid,
        del_cid,
        del_succ,
        lockxid,
        cid,
        wait,
        wait_policy,
        locking,
    ) {
        TombClaimAction::Acquired => 0,
        TombClaimAction::ReturnTm(tm) => {
            if !tm_out.is_null() {
                // SAFETY: caller provides writable `tm_out`.
                unsafe { *tm_out = tm };
            }
            1
        }
        TombClaimAction::Updated { succ } => {
            if !succ_out.is_null() {
                // SAFETY: caller provides writable `succ_out`.
                unsafe { *succ_out = succ };
            }
            2
        }
        TombClaimAction::LockNotAvailable => 3,
        TombClaimAction::WaitXid(wx) => {
            if !wx_out.is_null() {
                // SAFETY: caller provides writable `wx_out`.
                unsafe { *wx_out = wx };
            }
            4
        }
        TombClaimAction::InvariantSelfDeleted => 5,
    }
}

/// Evaluates one step of `sift_tbl_f1_chain_end`, returning `true` to follow `next_key_out`.
///
/// # Safety
/// Output pointers must be writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_chain_end_step(
    del_state: c_int,
    del_hot: bool,
    del_xid: u32,
    del_cid: u32,
    del_succ: u64,
    next_key_out: *mut u64,
    xmax_out: *mut u32,
    cmax_out: *mut u32,
) -> bool {
    match eval_chain_end_step(del_state, del_hot, del_xid, del_cid, del_succ) {
        ChainEndAction::Follow {
            next_key,
            xmax,
            cmax,
        } => {
            // SAFETY: caller provides writable output pointers.
            unsafe {
                *next_key_out = next_key;
                *xmax_out = xmax;
                *cmax_out = cmax;
            }
            true
        }
        ChainEndAction::Done { xmax, cmax } => {
            // SAFETY: caller provides writable output pointers.
            unsafe {
                *xmax_out = xmax;
                *cmax_out = cmax;
            }
            false
        }
    }
}

/// Computes `win_move` `(win_lo, win_n)` (`gscan_reader_pg.c`).
///
/// # Safety
/// `lo_out` and `n_out` must be writable.
pub(crate) unsafe fn sift_rs_f1_gscan_win_bounds(
    pos: u32,
    win_rows: u32,
    unit_nrows: u32,
    lo_out: *mut u32,
    n_out: *mut u32,
) {
    let (lo, n) = gscan_win_bounds(pos, win_rows, unit_nrows);
    // SAFETY: caller provides writable outputs.
    unsafe {
        *lo_out = lo;
        *n_out = n;
    }
}

/// Builds `GroupSrc.leaf[0..=natts]` and returns `exc` (`src_map` in `gscan_reader_pg.c`).
///
/// # Safety
/// Slices must cover their declared lengths.
pub(crate) unsafe fn sift_rs_f1_gscan_src_map(
    natts: c_int,
    attnos: *const c_int,
    has_path: *const bool,
    ncols: c_int,
    leaf_out: *mut c_int,
) -> c_int {
    let na = natts.max(0) as usize;
    let nc = ncols.max(0) as usize;
    // SAFETY: caller guarantees valid slices.
    let (atts, hp, out) = unsafe {
        (
            opt_slice(attnos, nc),
            opt_slice(has_path, nc),
            opt_slice_mut(leaf_out, na + 1),
        )
    };
    let (leaf, exc) = build_gscan_src_map(na, atts, hp);
    out.copy_from_slice(&leaf);
    exc
}

/// Picks minimum superblock part index (`tbl_next` in `gscan_reader_pg.c`), or `-1`.
///
/// # Safety
/// `have` and `sbs` must cover `nparts` entries.
pub(crate) unsafe fn sift_rs_f1_reader_pick_part(
    have: *const bool,
    sbs: *const u32,
    nparts: c_int,
) -> c_int {
    let n = nparts.max(0) as usize;
    // SAFETY: caller guarantees valid slices.
    let (hs, ss) = unsafe { (opt_slice(have, n), opt_slice(sbs, n)) };
    reader_pick_min_sb_part(hs, ss).map_or(-1, |k| k as c_int)
}

/// C-ABI `XidFinal` memo matching `seg_load_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1XidFinal {
    pub oldest: u32,
    pub xid: u32,
    pub is_final: bool,
    pub _pad: [u8; 3],
}

/// Evaluates `xid_final` and doubles as `sift_col_merge_segments`'s `merge_freeze` callback.
///
/// # Safety
/// `arg` must point to a valid writable `CF1XidFinal`.
pub(crate) unsafe extern "C" fn sift_rs_f1_xid_final(
    arg: *mut c_void,
    xmin: u32,
    _cmin: u32,
) -> bool {
    if arg.is_null() {
        return false;
    }
    // SAFETY: caller provides valid `CF1XidFinal`.
    let raw = unsafe { &mut *arg.cast::<CF1XidFinal>() };
    let mut memo = F1XidFinalMemo {
        oldest: raw.oldest,
        xid: raw.xid,
        is_final: raw.is_final,
    };
    let res = memo.eval(
        xmin,
        // SAFETY: delegates to PG `TransactionIdPrecedes` wrapper.
        |a, b| unsafe { sift_t1_xid_precedes(a, b) },
        // SAFETY: delegates to PG `TransactionIdDidCommit` wrapper.
        |x| unsafe { sift_t1_xid_did_commit(x) },
    );
    raw.xid = memo.xid;
    raw.is_final = memo.is_final;
    res
}

/// Applies `freeze_groups_swap` updates to parallel segment arrays.
///
/// # Safety
/// All arrays must cover their declared lengths.
pub(crate) unsafe fn sift_rs_f1_freeze_apply(
    frozen_gens: *const u64,
    nfrozen: c_int,
    seg_gens: *const u64,
    seg_formats: *const u32,
    seg_flags: *mut u32,
    seg_reserved: *mut u32,
    nsegs: c_int,
) {
    let nf = nfrozen.max(0) as usize;
    let ns = nsegs.max(0) as usize;
    // SAFETY: caller guarantees valid arrays.
    unsafe {
        apply_freeze_groups(
            opt_slice(frozen_gens, nf),
            opt_slice(seg_gens, ns),
            opt_slice(seg_formats, ns),
            opt_slice_mut(seg_flags, ns),
            opt_slice_mut(seg_reserved, ns),
        );
    }
}

/// Bulk-load registry operations replacing `static List *loads` in `seg_load_pg.c`.
pub(crate) fn sift_rs_f1_load_reg_find(relid: u32) -> *mut c_void {
    F1_LOADS.with(|r| {
        r.borrow()
            .find(relid)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}

pub(crate) fn sift_rs_f1_load_reg_put(relid: u32, load_ptr: *mut c_void, subid: u32) {
    F1_LOADS.with(|r| r.borrow_mut().insert(relid, load_ptr as usize, subid));
}

pub(crate) fn sift_rs_f1_load_reg_del(relid: u32) {
    F1_LOADS.with(|r| r.borrow_mut().remove(relid));
}

/// Snapshots all (when `by_sub == false`) or matching-subxact `Load *` pointers into `dst[0..cap]`.
///
/// # Safety
/// `dst` must hold at least `cap` writable pointers.
pub(crate) unsafe fn sift_rs_f1_load_reg_snap(
    by_sub: bool,
    subid: u32,
    dst: *mut *mut c_void,
    cap: c_int,
) -> c_int {
    let list = F1_LOADS.with(|r| {
        let reg = r.borrow();
        if by_sub {
            reg.snapshot_subxact(subid)
        } else {
            reg.snapshot_all()
        }
    });
    let n = list.len().min(cap.max(0) as usize);
    // SAFETY: caller guarantees `dst` holds `cap` pointers.
    let out = unsafe { opt_slice_mut(dst, n) };
    for (d, p) in out.iter_mut().zip(&list[..n]) {
        *d = *p as *mut c_void;
    }
    n as c_int
}

/// Computes bulk load row `(vblock, off)` (`seg_load_pg.c`).
///
/// # Safety
/// `vb_out` and `off_out` must be writable.
pub(crate) unsafe fn sift_rs_f1_load_row_tid(
    first_vb: u64,
    unit_idx: u32,
    row_idx: u32,
    vb_out: *mut u32,
    off_out: *mut u16,
) {
    let (vb, off) = load_row_tid(first_vb, unit_idx, row_idx);
    // SAFETY: caller provides writable outputs.
    unsafe {
        *vb_out = vb;
        *off_out = off;
    }
}
