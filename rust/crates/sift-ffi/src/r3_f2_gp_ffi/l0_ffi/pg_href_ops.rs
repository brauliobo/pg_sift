//! Pure-Rust L0 slab commit/append and href I/O + heap fetch PG leaf wrappers
//! replacing `src/host_pg/f2_l0_pg_href.c` and `src/host_pg/f2_l0_pg_slab.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_free, sift_host_limit_get};
use crate::f2_fsm_manifest_ffi::CSiftPartTailView;
use crate::f2_fsm_manifest_ffi::fsm_rt_release::release_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{new_gen_inner, part_tail_commit_heads_inner};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_write::commit_many_inner;
use crate::f2_part_l0_ffi::delvec_l0_wire::sift_l0_slab_sum_ok;
use crate::f2d_storage_ffi::abi::{CExtent, CPartDesc, CRelFileLocator};
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_rel;
use crate::f2d_storage_ffi::l0_batch_codec_ffi::sift_l0_encode_batches;
use crate::f2d_storage_ffi::l0_gc_retire_ffi::sift_l0_gc_submit;
use crate::f2d_storage_ffi::stor_pg::{SiftF2StorReq, st_op_res, stor_globals, stor_rel_info};
use crate::guard::host_try;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_core_ffi::xid_cache::{CXidCache, sift_xid_cache_init, sift_xid_cache_status};
use crate::r3_f2_gp_ffi::bl_pg::{SiftF2BlReq, bl_dsm_fail, bl_fast, bl_op, bl_op_res};
use crate::r3_f2_gp_ffi::du_pg::{SiftF2DuReq, du_fast, unit_to_status};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::{
    sift_r3_pf_page_data, sift_r3_pf_page_get_used, sift_r3_pf_page_init_part,
    sift_r3_pf_page_seal, sift_r3_pf_page_set_used,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::sift_f2d_pdel_idx_has;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::hot::lock_range_impl;
use crate::r3_f2_gp_ffi::l0_ffi::href::{
    SIFT_L0_APPENDED, SIFT_L0_HEAPREF_HARD_PAGES, SIFT_L0_HEAPREF_HARD_ROWS,
    SIFT_L0_HEAPREF_MAX_PAGES, SIFT_L0_MICRO_MIN, SIFT_L0_MOVED, SIFT_L0_NO_ROOM,
    SIFT_L0_SLAB_FLUSH_ROWS, sift_l0_href_add, sift_l0_href_format, sift_l0_href_seal,
    sift_r3_l0_href_chain_append, sift_r3_l0_href_first, sift_r3_l0h_slab_is_href_try,
};
use crate::r3_f2_gp_ffi::l0_ffi::href_fetch::{
    CHrefHeap, CHrefTuple, CHrefVis, sift_href_prefilter, sift_href_sort_dedup,
    sift_href_unique_blocks, sift_r3_href_resolve,
};
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::{
    CL0PageIO, sift_l0_page_is_dir, sift_r3_l0_shard_apply,
};
use crate::r3_f2_gp_ffi::l0_ffi::slab::{sift_l0_slab_eff_limits, sift_r3_l0_slab_stamp};
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED,
    SIFT_L0_SLAB_SHARD_DIR, SIFT_PT_L0_SLAB, SIZEOF_L0_SLAB_HDR, sift_l0_bounds_contains,
    sift_r3_l0_hot_is_dir_try,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CCell, CRowBuf, sift_r3_rowbuf_add};
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CChainStamp, CItemPointerData, CL0HeapRef, SIFT_L0_HEAPREF_CAP,
};
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_alloc};

const SIFT_L0_SLAB_ROOM: usize = 8112;

const SIFT_L0_FRESH_MAX: usize = 12;
const SIFT_PEND_DEL_SETTLED: u16 = 8;
const SIFT_PEND_DEL_WAITING: u16 = 32;
const SIFT_PEND_DEL_WAIT_SLAB: u16 = 128;
const SIFT_PEND_DEL_WAIT_INDEX: u32 = 64;
const RELKIND_INDEX: i32 = b'i' as i32;
const SNAPSHOT_MVCC: i32 = 0;
const SIFT_XSTAT_COMMITTED: c_int = 1;
const SIFT_XSTAT_ABORTED: c_int = 3;
const SIFT_H_ABORTED: c_int = 4;

/* ---- `l0_ffi/href_fetch.rs` hooks ---- */

struct RsCurState {
    index: *mut c_void,
    cur: *mut c_void,
    values: *mut c_void,
    isnull: *mut bool,
    f: *const crate::f2d_storage_ffi::abi_structs::CSiftF2Rel,
    rowcxt: *mut c_void,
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
    let mut fr = SiftF2BlReq::default();
    fr.i32s[0] = 0;
    fr.i32s[1] = 3;
    fr.p[0] = st.cur;
    unsafe { bl_op_res(5, &mut fr)? };
    for c in &mut st.cells {
        *c = unsafe { core::mem::zeroed() };
    }
    st.elem.fill(ptr::null_mut());
    let mut key = [0u8; 40];
    let mut rr = SiftF2BlReq::default();
    rr.i32s[0] = 1;
    rr.i32s[1] = if staged_key.is_null() { 0 } else { 2 };
    rr.p[0] = st.index;
    rr.p[1] = st.f.cast_mut().cast();
    rr.p[2] = st.rowcxt;
    rr.p[3] = (tid as *const CItemPointerData).cast_mut().cast();
    rr.p[4] = st.values;
    rr.p[5] = st.isnull.cast();
    rr.p[6] = st.cells.as_mut_ptr().cast();
    rr.p[7] = st.elem.as_mut_ptr().cast();
    rr.p[8] = key.as_mut_ptr().cast();
    unsafe { bl_op_res(1, &mut rr)? };
    let tid64 =
        ((u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo)) << 16 | u64::from(tid.ip_posid);
    let old = unsafe { sift_r3_mcxt_current() };
    unsafe { sift_r3_mcxt_switch((*st.rb).cx) };
    let ar = host_try(|eb| unsafe {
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
            eb,
        )
    });
    unsafe {
        sift_r3_mcxt_switch(old);
        crate::r3_f2_gp_ffi::du_pg::reset_mcxt(st.rowcxt);
    }
    let mut er = SiftF2BlReq::default();
    er.i32s[0] = 0;
    er.i32s[1] = 4;
    er.p[0] = st.cur;
    unsafe { bl_op_res(5, &mut er)? };
    ar
}

unsafe fn open_cur_state(
    index: *mut c_void,
    snap: *mut c_void,
    snap_any: bool,
    rb: *mut c_void,
    want_cols: *const bool,
    blks: *mut u32,
    nblks: u32,
) -> Result<RsCurState, SiftError> {
    let f = unsafe { sift_f2_rel(index) };
    let mut rc = SiftF2StorReq::default();
    rc.i32s[0] = 11;
    rc.p[0] = index;
    unsafe { st_op_res(2, &mut rc)? };
    let rowcxt = rc.p[2];
    let ncols = unsafe { (*f).ncols } as usize;
    let mut want_att = [false; 32];
    let mut pruned = false;
    if !want_cols.is_null() {
        let schema = unsafe {
            crate::f2d_storage_ffi::stor_pg::sift_f2d_col_rel_schema(index).cast::<CSiftColSchema>()
        };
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
    let mut or = SiftF2BlReq::default();
    or.i32s[0] = 0;
    or.i32s[1] = 0;
    or.i32s[2] = i32::from(snap_any);
    or.i32s[3] = i32::from(pruned);
    or.u32s[0] = nblks;
    or.p[0] = index;
    or.p[1] = snap;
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
        f: f.cast(),
        rowcxt,
        cells: vec![unsafe { core::mem::zeroed() }; ncols.max(1)],
        elem: vec![ptr::null_mut(); ncols.max(1)],
        rb: rb.cast(),
    })
}

unsafe fn close_cur_state(st: &RsCurState) {
    let mut cr = SiftF2BlReq::default();
    cr.i32s[0] = 0;
    cr.i32s[1] = 1;
    cr.p[0] = st.cur;
    let _ = unsafe { bl_op_res(5, &mut cr) };
}

pub unsafe fn sift_r3_l0h_href_stage_values_try(
    index: *mut c_void,
    rb: *mut c_void,
    staged: *const c_void,
    next: *mut c_int,
    budget: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut st = unsafe {
            open_cur_state(
                index,
                ptr::null_mut(),
                true,
                rb,
                ptr::null(),
                ptr::null_mut(),
                0,
            )?
        };
        let mut sr = SiftF2BlReq::default();
        sr.i32s[0] = 2;
        sr.i32s[1] = 5;
        unsafe { bl_fast(2, &mut sr) };
        let pushed = sr.i32s[2] == 0;
        if pushed {
            let mut pr = SiftF2BlReq::default();
            pr.i32s[0] = 2;
            pr.i32s[1] = 2;
            unsafe { bl_op_res(5, &mut pr)? };
        }
        let stg = unsafe { &*staged.cast::<CRowBuf>() };
        let loop_res = (|| -> Result<(), SiftError> {
            while unsafe { *next } < stg.n && unsafe { (*st.rb).mem_bytes } < budget {
                let mut ieb = SiftErrBuf::zeroed();
                if unsafe { sift_host_check_interrupts(&mut ieb) } != SiftStatus::Ok {
                    return Err(err_from_buf(SiftStatus::ErrCanceled, &ieb));
                }
                let r_idx = unsafe { *next } as usize;
                let t64 = unsafe { *stg.tid.add(r_idx) };
                let blk = (t64 >> 16) as u32;
                let tid = CItemPointerData {
                    bi_hi: (blk >> 16) as u16,
                    bi_lo: blk as u16,
                    ip_posid: (t64 & 0xFFFF) as u16,
                };
                let mut fr = SiftF2BlReq::default();
                fr.i32s[0] = 0;
                fr.i32s[1] = 2;
                fr.i32s[2] = 1;
                fr.p[0] = st.cur;
                fr.p[1] = (&raw const tid).cast_mut().cast();
                unsafe { bl_op_res(5, &mut fr)? };
                if fr.i32s[3] != 0 {
                    unsafe {
                        rs_cur_project(
                            &mut st,
                            &tid,
                            *stg.xmin.add(r_idx),
                            *stg.cmin.add(r_idx),
                            *stg.subxid.add(r_idx),
                            (*stg.keys.add(r_idx)).as_ptr(),
                        )?;
                    }
                }
                unsafe { *next += 1 };
            }
            Ok(())
        })();
        unsafe { close_cur_state(&st) };
        if pushed {
            let mut pr = SiftF2BlReq::default();
            pr.i32s[0] = 1;
            pr.i32s[1] = 13;
            unsafe { bl_fast(2, &mut pr) };
        }
        loop_res
    })();
    unsafe { unit_to_status(res, err) }
}

struct RsVisCtx {
    xc: CXidCache,
    hc: crate::r3_core_ffi::xid_cache::CXidHorizonCache,
    snapshot: bool,
    px: *const c_void,
}

unsafe extern "C" fn rs_vis_status_cb(ctx: *mut c_void, xid: u32) -> c_int {
    let v = unsafe { &mut *ctx.cast::<RsVisCtx>() };
    if v.snapshot {
        unsafe { sift_xid_cache_status(&mut v.xc, xid) }
    } else if unsafe { crate::r3_core_ffi::xid_cache::sift_xid_horizon_status(&mut v.hc, xid) }
        == SIFT_H_ABORTED
    {
        SIFT_XSTAT_ABORTED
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
    let st = unsafe { &*ctx.cast::<RsCurState>() };
    let mut fr = SiftF2BlReq::default();
    fr.i32s[0] = 0;
    fr.i32s[1] = 2;
    fr.i32s[2] = 0;
    fr.p[0] = st.cur;
    let tid = unsafe { (*href).ctid };
    fr.p[1] = (&raw const tid).cast_mut().cast();
    let res = unsafe { bl_op_res(5, &mut fr) };
    if let Err(e) = res {
        return unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call_out(st.index, false, |_, eb| {
                unit_to_status(Err(e.clone()), eb)
            })
        };
    }
    if fr.i32s[3] != 0 {
        unsafe {
            (*out).frozen = fr.i32s[4] != 0;
            (*out).cmin = fr.u32s[0];
        }
        true
    } else {
        false
    }
}

unsafe extern "C" fn rs_cur_is_current_cb(_ctx: *mut c_void, xid: u32) -> bool {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 0;
    r.u32s[0] = xid;
    unsafe { crate::f2d_storage_ffi::stor_pg::st_fast(1, &mut r) };
    r.i32s[1] != 0
}

unsafe extern "C" fn rs_cur_hit_cb(
    ctx: *mut c_void,
    href: *const CL0HeapRef,
    xmin: u32,
    cmin: u32,
) {
    let st = unsafe { &mut *ctx.cast::<RsCurState>() };
    let tid = unsafe { (*href).ctid };
    if let Err(e) = unsafe { rs_cur_project(st, &tid, xmin, cmin, 0, ptr::null()) } {
        unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call(st.index, |eb| unit_to_status(Err(e.clone()), eb));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0h_href_rows_try(
    index: *mut c_void,
    snap: *mut c_void,
    px: *const c_void,
    refs: *mut CL0HeapRef,
    n_in: u32,
    rb: *mut c_void,
    want_cols: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mvcc = if snap.is_null() {
            false
        } else {
            let mut sr = SiftF2StorReq::default();
            sr.i32s[0] = 4;
            sr.p[0] = snap;
            unsafe { crate::f2d_storage_ffi::stor_pg::st_fast(1, &mut sr) };
            sr.i32s[1] == SNAPSHOT_MVCC
        };
        let mut vc = RsVisCtx {
            xc: unsafe { core::mem::zeroed() },
            hc: unsafe { core::mem::zeroed() },
            snapshot: mvcc,
            px,
        };
        if mvcc {
            unsafe { sift_xid_cache_init(&mut vc.xc, snap) };
        } else {
            unsafe {
                crate::r3_core_ffi::xid_cache::sift_xid_horizon_init(
                    &mut vc.hc,
                    CFullTransactionId { value: 0 },
                );
            };
        }
        if snap.is_null() && !px.is_null() {
            unsafe { (*rb.cast::<CRowBuf>()).dropped_refs = true };
        }
        let vis = CHrefVis {
            ctx: (&raw mut vc).cast(),
            xid_status: rs_vis_status_cb,
            pend_deleted: Some(rs_vis_pend_del_cb),
        };
        let n1 = unsafe { sift_href_prefilter(refs, n_in, &vis, mvcc) };
        let n = unsafe { sift_href_sort_dedup(refs, n1) };
        if n > 0 {
            let mut sr = SiftF2BlReq::default();
            sr.i32s[0] = 2;
            sr.i32s[1] = 5;
            unsafe { bl_fast(2, &mut sr) };
            let pushed = sr.i32s[2] == 0 && (sr.i32s[3] == 0 || sr.i32s[4] != 0);
            if pushed {
                let mut pr = SiftF2BlReq::default();
                pr.i32s[0] = 2;
                pr.i32s[1] = 2;
                unsafe { bl_op_res(5, &mut pr)? };
            }
            let mut blks = vec![0u32; n as usize];
            let nblks = unsafe { sift_href_unique_blocks(refs, n, blks.as_mut_ptr()) };
            let mut st = unsafe {
                open_cur_state(index, snap, false, rb, want_cols, blks.as_mut_ptr(), nblks)?
            };
            let heap = CHrefHeap {
                ctx: (&raw mut st).cast(),
                fetch: rs_cur_fetch_cb,
                is_current: rs_cur_is_current_cb,
                hit: rs_cur_hit_cb,
            };
            let mut resolved: u32 = 0;
            host_try(|eb| unsafe { sift_r3_href_resolve(refs, n, &heap, &mut resolved, eb) })?;
            if resolved < n && snap.is_null() {
                unsafe { (*rb.cast::<CRowBuf>()).dropped_refs = true };
            }
            unsafe { close_cur_state(&st) };
            if pushed {
                let mut pr = SiftF2BlReq::default();
                pr.i32s[0] = 1;
                pr.i32s[1] = 13;
                unsafe { bl_fast(2, &mut pr) };
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
