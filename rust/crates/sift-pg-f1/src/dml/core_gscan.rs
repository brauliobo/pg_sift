use crate::dml::leaf::{
    t1_xid_did_commit as sift_t1_xid_did_commit, t1_xid_precedes as sift_t1_xid_precedes,
};
use crate::guard::{opt_slice, opt_slice_mut};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_table_f1::core_gscan_engine::{
    ChainEndAction, EvalTombClaimArgs, F1LoadRegistry, F1XidFinalMemo, TombClaimAction,
    apply_freeze_groups, build_gscan_src_map, eval_chain_end_step, eval_tomb_claim,
    gscan_win_bounds, load_row_tid, reader_pick_min_sb_part,
};
sift_pg_base::pg_backend_local! {
    static F1_LOADS: RefCell<F1LoadRegistry> = RefCell::new(F1LoadRegistry::default());
}
pub(crate) struct SiftRsF1TombClaimEvalArgs<'a0, 'a1, 'a2> {
    pub(crate) del_state: c_int,
    pub(crate) del_xid: u32,
    pub(crate) del_cid: u32,
    pub(crate) del_succ: u64,
    pub(crate) lockxid: u32,
    pub(crate) cid: u32,
    pub(crate) wait: bool,
    pub(crate) wait_policy: c_int,
    pub(crate) locking: bool,
    pub(crate) tm_out: &'a0 mut c_int,
    pub(crate) succ_out: &'a1 mut u64,
    pub(crate) wx_out: &'a2 mut u32,
}
pub(crate) fn sift_rs_f1_tomb_claim_eval(
    SiftRsF1TombClaimEvalArgs {
        del_state,
        del_xid,
        del_cid,
        del_succ,
        lockxid,
        cid,
        wait,
        wait_policy,
        locking,
        tm_out,
        succ_out,
        wx_out,
    }: SiftRsF1TombClaimEvalArgs<'_, '_, '_>,
) -> c_int {
    match eval_tomb_claim(EvalTombClaimArgs {
        del_state,
        del_xid,
        del_cid,
        del_succ,
        lockxid,
        cid,
        wait,
        wait_policy,
        locking,
    }) {
        TombClaimAction::Acquired => 0,
        TombClaimAction::ReturnTm(tm) => {
            *tm_out = tm;
            1
        }
        TombClaimAction::Updated { succ } => {
            *succ_out = succ;
            2
        }
        TombClaimAction::LockNotAvailable => 3,
        TombClaimAction::WaitXid(wx) => {
            *wx_out = wx;
            4
        }
        TombClaimAction::InvariantSelfDeleted => 5,
    }
}
pub(crate) struct SiftRsF1ChainEndStepArgs<'a0> {
    pub(crate) del_state: c_int,
    pub(crate) del_hot: bool,
    pub(crate) del_xid: u32,
    pub(crate) del_cid: u32,
    pub(crate) del_succ: u64,
    pub(crate) next_key_out: &'a0 mut u64,
    pub(crate) xmax_out: *mut u32,
    pub(crate) cmax_out: *mut u32,
}
pub(crate) unsafe fn sift_rs_f1_chain_end_step(
    SiftRsF1ChainEndStepArgs {
        del_state,
        del_hot,
        del_xid,
        del_cid,
        del_succ,
        next_key_out,
        xmax_out,
        cmax_out,
    }: SiftRsF1ChainEndStepArgs<'_>,
) -> bool {
    unsafe {
        match eval_chain_end_step(del_state, del_hot, del_xid, del_cid, del_succ) {
            ChainEndAction::Follow {
                next_key,
                xmax,
                cmax,
            } => {
                *next_key_out = next_key;
                *xmax_out = xmax;
                *cmax_out = cmax;
                true
            }
            ChainEndAction::Done { xmax, cmax } => {
                *xmax_out = xmax;
                *cmax_out = cmax;
                false
            }
        }
    }
}
pub(crate) fn sift_rs_f1_gscan_win_bounds(
    pos: u32,
    win_rows: u32,
    unit_nrows: u32,
    lo_out: &mut u32,
    n_out: &mut u32,
) {
    let (lo, n) = gscan_win_bounds(pos, win_rows, unit_nrows);
    *lo_out = lo;
    *n_out = n;
}
pub(crate) fn sift_rs_f1_gscan_src_map(
    natts: c_int,
    attnos: &[c_int],
    has_path: &[bool],
    ncols: c_int,
    leaf_out: &mut [c_int],
) -> c_int {
    let na = natts.max(0) as usize;
    let _nc = ncols.max(0) as usize;
    let (atts, hp, out) = (attnos, has_path, leaf_out);
    let (leaf, exc) = build_gscan_src_map(na, atts, hp);
    out.copy_from_slice(&leaf);
    exc
}
pub(crate) fn sift_rs_f1_reader_pick_part(have: &[bool], sbs: &[u32], nparts: c_int) -> c_int {
    let _n = nparts.max(0) as usize;
    let (hs, ss) = (have, sbs);
    reader_pick_min_sb_part(hs, ss).map_or(-1, |k| k as i32)
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1XidFinal {
    pub oldest: u32,
    pub xid: u32,
    pub is_final: bool,
    pub _pad: [u8; 3],
}
pub(crate) unsafe extern "C" fn sift_rs_f1_xid_final(
    arg: *mut c_void,
    xmin: u32,
    _cmin: u32,
) -> bool {
    if arg.is_null() {
        return false;
    }
    let raw = unsafe { &mut *arg.cast::<CF1XidFinal>() };
    let mut memo = F1XidFinalMemo {
        oldest: raw.oldest,
        xid: raw.xid,
        is_final: raw.is_final,
    };
    let res = memo.eval(
        xmin,
        |a, b| sift_t1_xid_precedes(a, b),
        |x| sift_t1_xid_did_commit(x),
    );
    raw.xid = memo.xid;
    raw.is_final = memo.is_final;
    res
}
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
    let out = unsafe { opt_slice_mut(dst, n) };
    for (d, p) in out.iter_mut().zip(&list[..n]) {
        *d = *p as *mut c_void;
    }
    n as i32
}
pub(crate) fn sift_rs_f1_load_row_tid(
    first_vb: u64,
    unit_idx: u32,
    row_idx: u32,
    vb_out: &mut u32,
    off_out: &mut u16,
) {
    let (vb, off) = load_row_tid(first_vb, unit_idx, row_idx);
    *vb_out = vb;
    *off_out = off;
}
