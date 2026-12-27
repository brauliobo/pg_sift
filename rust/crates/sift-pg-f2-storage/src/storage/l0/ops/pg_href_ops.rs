//! Pure-Rust L0 slab commit/append and href I/O + heap fetch PG leaf wrappers
//! replacing `src/host_pg/f2_l0_pg_href.c` and `src/host_pg/f2_l0_pg_slab.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::bl_pg::{SiftF2BlReq, bl_fast, bl_op_res};
use crate::f2::storage::build::du_pg::unit_to_status;
use crate::f2::storage::build::metadata_hooks::sift_f2d_pdel_idx_has;
use crate::f2::storage::common::err_from_buf;
use crate::f2::storage::l0::ops::href_fetch::{
    CHrefHeap, CHrefTuple, CHrefVis, sift_href_prefilter, sift_href_sort_dedup,
    sift_href_unique_blocks, sift_r3_href_resolve,
};
use crate::f2::storage::l0::rowbuf::{CCell, CRowBuf, sift_r3_rowbuf_add};
use crate::f2::storage::l0::uniq::{CItemPointerData, CL0HeapRef};
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::f2::storage::root::stor_pg::{SiftF2StorReq, st_op_res, stor_rel_info};
use crate::host::{CXidCache, sift_xid_cache_init, sift_xid_cache_status};
use sift_pg_core::sys::common::CFullTransactionId;

use crate::f2::storage::abi::consts::{
    SIFT_H_ABORTED, SIFT_XSTAT_COMMITTED, SNAPSHOT_MVCC, XACT_ABORTED,
};

/* ---- `l0_ffi/href_fetch.rs` hooks ---- */

struct RsCurState {
    index: *mut HostRel,
    cur: *mut c_void,
    values: *mut c_void,
    isnull: *mut bool,
    f: *const crate::f2::storage::abi::structs::CSiftF2Rel,
    rowcxt: *mut sift_abi::HostMemCtx,
    cells: Vec<CCell>,
    elem: Vec<*mut CCell>,
    rb: *mut CRowBuf,
}

unsafe fn rs_cur_project(
    st: &mut RsCurState,
    tid: &CItemPointerData,
    xmin: u32,
    cmin: u32,
    sub: u32,
    staged_key: *const u8,
) -> Result<(), SiftError> {
    let mut fr = SiftF2BlReq::default().with_i32s([0, 3]).p(0, st.cur);
    unsafe { bl_op_res(5, &mut fr)? };
    for c in &mut st.cells {
        *c = unsafe { core::mem::zeroed() };
    }
    st.elem.fill(ptr::null_mut());
    let mut key = [0u8; 40];
    let mut rr = SiftF2BlReq::default()
        .with_i32s([1, if staged_key.is_null() { 0 } else { 2 }])
        .ptrs((
            st.index,
            st.f.cast_mut(),
            st.rowcxt,
            core::ptr::from_ref(tid).cast_mut(),
            st.values,
            st.isnull,
            st.cells.as_mut_ptr(),
            st.elem.as_mut_ptr(),
            key.as_mut_ptr(),
        ));
    unsafe { bl_op_res(1, &mut rr)? };
    let tid64 =
        ((u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo)) << 16 | u64::from(tid.ip_posid);
    let old = unsafe { sift_r3_mcxt_current() };
    unsafe { sift_r3_mcxt_switch((*st.rb).cx.cast()) };
    let ar = unsafe {
        sift_r3_rowbuf_add(
            st.rb,
            tid64,
            xmin,
            cmin,
            sub,
            if staged_key.is_null() {
                key.as_ptr()
            } else {
                staged_key
            },
            st.cells.as_ptr(),
            st.elem.as_ptr().cast(),
        )
    };
    unsafe {
        sift_r3_mcxt_switch(old);
        crate::f2::storage::build::du_pg::reset_mcxt(st.rowcxt);
    }
    let mut er = SiftF2BlReq::default().with_i32s([0, 4]).p(0, st.cur);
    unsafe { bl_op_res(5, &mut er)? };
    ar
}

unsafe fn open_cur_state(
    index: *mut HostRel,
    snap: *mut HostSnap,
    snap_any: bool,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    want_cols: *const bool,
    blks: *mut u32,
    nblks: u32,
) -> Result<RsCurState, SiftError> {
    let f = unsafe { sift_f2_rel(index) };
    let mut rc = SiftF2StorReq::default().with_i32s([11]).p(0, index);
    st_op_res(2, &mut rc)?;
    let rowcxt = rc.p[2];
    let ncols = unsafe { (*f).ncols } as usize;
    let mut want_att = [false; 32];
    let mut pruned = false;
    if !want_cols.is_null() {
        let schema = unsafe { crate::f2::storage::root::stor_pg::sift_f2d_col_rel_schema(index) };
        let natts = unsafe { stor_rel_info(index, ptr::null_mut()).i32s[3] };
        for col in 0..ncols {
            if unsafe { *want_cols.add(col) } {
                let a = i32::from(unsafe { (*(*schema).cols.add(col)).attno });
                if a >= 1 && a <= natts {
                    want_att[(a - 1) as usize] = true;
                }
            }
        }
        for a in 0..natts as usize {
            if !want_att[a] {
                pruned = true;
                break;
            }
        }
    }
    let mut or = SiftF2BlReq::default()
        .with_i32s([0, 0, i32::from(snap_any), i32::from(pruned)])
        .with_u32s([nblks])
        .ptrs((index, snap));
    or.p[2] = if pruned {
        want_att.as_mut_ptr().cast()
    } else {
        ptr::null_mut()
    };
    or.p[3] = blks.cast();
    unsafe { bl_op_res(5, &mut or)? };
    Ok(RsCurState {
        index,
        cur: or.p[4],
        values: or.p[5],
        isnull: or.p[6].cast(),
        f,
        rowcxt: rowcxt.cast(),

        cells: vec![unsafe { core::mem::zeroed() }; ncols.max(1)],
        elem: vec![ptr::null_mut(); ncols.max(1)],
        rb: rb.cast(),
    })
}

fn close_cur_state(st: &RsCurState) {
    let mut cr = SiftF2BlReq::default().with_i32s([0, 1]).p(0, st.cur);
    let _ = unsafe { bl_op_res(5, &mut cr) };
}

pub unsafe fn sift_r3_l0h_href_stage_values_try(
    index: *mut HostRel,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    staged: *const crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    next: *mut c_int,
    budget: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut st = open_cur_state(
                index,
                ptr::null_mut(),
                true,
                rb,
                ptr::null(),
                ptr::null_mut(),
                0,
            )?;
            let mut sr = SiftF2BlReq::default().with_i32s([2, 5]);
            bl_fast(2, &mut sr);
            let pushed = sr.i32s[2] == 0;
            if pushed {
                let mut pr = SiftF2BlReq::default().with_i32s([2, 2]);
                bl_op_res(5, &mut pr)?;
            }
            let stg = &*staged.cast::<CRowBuf>();
            let loop_res = (|| -> Result<(), SiftError> {
                while *next < stg.n && (*st.rb).mem_bytes < budget {
                    let mut ieb = SiftErrBuf::zeroed();
                    if sift_host_check_interrupts(&mut ieb) != SiftStatus::Ok {
                        return Err(err_from_buf(SiftStatus::ErrCanceled, &ieb));
                    }
                    let r_idx = (*next) as usize;
                    let t64 = *stg.tid.add(r_idx);
                    let blk = (t64 >> 16) as u32;
                    let tid = CItemPointerData {
                        bi_hi: (blk >> 16) as u16,
                        bi_lo: blk as u16,
                        ip_posid: (t64 & 0xFFFF) as u16,
                    };
                    let mut fr = SiftF2BlReq::default()
                        .with_i32s([0, 2, 1])
                        .ptrs((st.cur, (&raw const tid).cast_mut()));
                    bl_op_res(5, &mut fr)?;
                    if fr.i32s[3] != 0 {
                        rs_cur_project(
                            &mut st,
                            &tid,
                            *stg.xmin.add(r_idx),
                            *stg.cmin.add(r_idx),
                            *stg.subxid.add(r_idx),
                            (*stg.keys.add(r_idx)).as_ptr(),
                        )?;
                    }
                    *next += 1;
                }
                Ok(())
            })();
            close_cur_state(&st);
            if pushed {
                let mut pr = SiftF2BlReq::default().with_i32s([1, 13]);
                bl_fast(2, &mut pr);
            }
            loop_res
        })();
        unit_to_status(res, err)
    }
}

struct RsVisCtx {
    xc: CXidCache,
    hc: crate::host::CXidHorizonCache,
    snapshot: bool,
    px: *const c_void,
}

unsafe extern "C" fn rs_vis_status_cb(ctx: *mut c_void, xid: u32) -> c_int {
    let v = unsafe { &mut *ctx.cast::<RsVisCtx>() };
    if v.snapshot {
        unsafe { sift_xid_cache_status(&mut v.xc, xid) }
    } else if unsafe { crate::host::sift_xid_horizon_status(&mut v.hc, xid) } == SIFT_H_ABORTED {
        XACT_ABORTED
    } else {
        SIFT_XSTAT_COMMITTED
    }
}

unsafe extern "C" fn rs_vis_pend_del_cb(ctx: *mut c_void, r: *const CL0HeapRef) -> bool {
    let v = unsafe { &*ctx.cast::<RsVisCtx>() };
    if v.px.is_null() {
        return false;
    }
    let tid = unsafe { &(*r).ctid };
    let t64 = ((u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo)) << 16 | u64::from(tid.ip_posid);
    unsafe { sift_f2d_pdel_idx_has(v.px, t64) }
}

unsafe extern "C" fn rs_cur_fetch_cb(
    ctx: *mut c_void,
    href: *const CL0HeapRef,
    out: *mut CHrefTuple,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = &*ctx.cast::<RsCurState>();
        let mut fr = SiftF2BlReq::default().with_i32s([0, 2, 0]).p(0, st.cur);
        let tid = (*href).ctid;
        fr.p[1] = (&raw const tid).cast_mut().cast();
        let res = bl_op_res(5, &mut fr);
        if let Err(e) = res {
            return crate::f2::storage::common::pg_rs_call_out(st.index, false, |_, eb| {
                unit_to_status(Err(e.clone()), eb)
            });
        }
        if fr.i32s[3] != 0 {
            (*out).frozen = fr.i32s[4] != 0;
            (*out).cmin = fr.u32s[0];

            true
        } else {
            false
        }
    }
}

unsafe extern "C" fn rs_cur_is_current_cb(_ctx: *mut c_void, xid: u32) -> bool {
    let mut r = SiftF2StorReq::default().with_i32s([5, 0]).with_u32s([xid]);
    crate::f2::storage::root::stor_pg::st_fast(1, &mut r);
    r.i32s[1] != 0
}

unsafe extern "C" fn rs_cur_hit_cb(
    ctx: *mut c_void,
    href: *const CL0HeapRef,
    xmin: u32,
    cmin: u32,
) {
    let (st, tid) = unsafe { (&mut *ctx.cast::<RsCurState>(), (*href).ctid) };
    if let Err(e) = unsafe { rs_cur_project(st, &tid, xmin, cmin, 0, ptr::null()) } {
        unsafe {
            crate::f2::storage::common::pg_rs_call(st.index, |eb| {
                unit_to_status(Err(e.clone()), eb)
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0h_href_rows_try(
    index: *mut HostRel,
    snap: *mut HostSnap,
    px: *const c_void,
    refs: *mut CL0HeapRef,
    n_in: u32,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    want_cols: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mvcc = if snap.is_null() {
                false
            } else {
                let mut sr = SiftF2StorReq::default().with_i32s([4]).p(0, snap);
                crate::f2::storage::root::stor_pg::st_fast(1, &mut sr);
                sr.i32s[1] == SNAPSHOT_MVCC
            };
            let mut vc = RsVisCtx {
                xc: core::mem::zeroed(),
                hc: core::mem::zeroed(),
                snapshot: mvcc,
                px,
            };
            if mvcc {
                sift_xid_cache_init(&mut vc.xc, snap);
            } else {
                crate::host::sift_xid_horizon_init(&mut vc.hc, CFullTransactionId { value: 0 });
            }
            if snap.is_null() && !px.is_null() {
                (*rb.cast::<CRowBuf>()).dropped_refs = true;
            }
            let vis = CHrefVis {
                ctx: (&raw mut vc).cast(),
                xid_status: rs_vis_status_cb,
                pend_deleted: Some(rs_vis_pend_del_cb),
            };
            let n1 = sift_href_prefilter(refs, n_in, &vis, mvcc);
            let n = sift_href_sort_dedup(refs, n1);
            if n > 0 {
                let mut sr = SiftF2BlReq::default().with_i32s([2, 5]);
                bl_fast(2, &mut sr);
                let pushed = sr.i32s[2] == 0 && (sr.i32s[3] == 0 || sr.i32s[4] != 0);
                if pushed {
                    let mut pr = SiftF2BlReq::default().with_i32s([2, 2]);
                    bl_op_res(5, &mut pr)?;
                }
                let mut blks = vec![0u32; n as usize];
                let nblks = sift_href_unique_blocks(refs, n, blks.as_mut_ptr());
                let mut st =
                    open_cur_state(index, snap, false, rb, want_cols, blks.as_mut_ptr(), nblks)?;
                let heap = CHrefHeap {
                    ctx: (&raw mut st).cast(),
                    fetch: rs_cur_fetch_cb,
                    is_current: rs_cur_is_current_cb,
                    hit: rs_cur_hit_cb,
                };
                let mut resolved: u32 = 0;
                sift_r3_href_resolve(refs, n, &heap, &mut resolved)?;
                if resolved < n && snap.is_null() {
                    (*rb.cast::<CRowBuf>()).dropped_refs = true;
                }
                close_cur_state(&st);
                if pushed {
                    let mut pr = SiftF2BlReq::default().with_i32s([1, 13]);
                    bl_fast(2, &mut pr);
                }
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
