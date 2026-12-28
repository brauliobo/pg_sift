use crate::c::sift_host_check_interrupts;
use crate::f2::storage::abi::consts::{
    SIFT_H_ABORTED, SIFT_XSTAT_COMMITTED, SNAPSHOT_MVCC, XACT_ABORTED,
};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::bl::{BuildIndex, BuildRuntime, StageRows};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::build::metadata_hooks::sift_f2d_pdel_idx_has;
use crate::f2::storage::common::err_from_buf;
use crate::f2::storage::l0::ops::href_fetch::{
    CHrefHeap, CHrefTuple, CHrefVis, sift_href_prefilter, sift_href_sort_dedup,
    sift_href_unique_blocks, sift_r3_href_resolve,
};
use crate::f2::storage::l0::rowbuf::{CCell, CRowBuf, SiftR3RowbufAddArgs, sift_r3_rowbuf_add};
use crate::f2::storage::l0::uniq::{CItemPointerData, CL0HeapRef};
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::f2::storage::root::stor::{StorageAccess, StorageMetadata, stor_rel_info};
use crate::host::{CXidCache, sift_xid_cache_init, sift_xid_cache_status};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_core::sys::common::CFullTransactionId;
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
    unsafe {
        let mut fr = StageRows::new(0, 3, st.cur.cast());
        {
            fr.flush_result()?
        };
        for c in &mut st.cells {
            *c = core::mem::zeroed();
        }
        st.elem.fill(ptr::null_mut());
        let mut key = [0u8; 40];
        let mut rr = BuildIndex {
            kind: 1,
            mode: if staged_key.is_null() { 0 } else { 2 },
            heap: st.index.cast(),
            index: st.f.cast_mut().cast(),
            info: st.rowcxt.cast(),
            state: (core::ptr::from_ref(tid).cast_mut()).cast(),
            slot: st.values.cast(),
            fetch: st.isnull.cast(),
            context: (st.cells.as_mut_ptr()).cast(),
            snapshot: (st.elem.as_mut_ptr()).cast(),
            worker: (key.as_mut_ptr()).cast(),
            ..Default::default()
        };
        {
            rr.build_result()?
        };
        let tid64 =
            ((u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo)) << 16 | u64::from(tid.ip_posid);
        let old = { sift_r3_mcxt_current() };
        {
            sift_r3_mcxt_switch((*st.rb).cx.cast())
        };
        let ar = {
            sift_r3_rowbuf_add(SiftR3RowbufAddArgs {
                rb: st.rb,
                tid: tid64,
                xmin: xmin,
                cmin: cmin,
                subxid: sub,
                key: if staged_key.is_null() {
                    key.as_ptr()
                } else {
                    staged_key
                },
                cells: st.cells.as_ptr(),
                elem: st.elem.as_ptr().cast(),
            })
        };
        {
            sift_r3_mcxt_switch(old);
            crate::f2::storage::build::du::reset_mcxt(st.rowcxt);
        }
        let mut er = StageRows::new(0, 4, st.cur.cast());
        {
            er.flush_result()?
        };
        ar
    }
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
    unsafe {
        let f = { sift_f2_rel(index) };
        let mut rc = StorageAccess::new(11, 0, index.cast());
        {
            rc.open_result()?
        };
        let rowcxt = rc.result;
        let ncols = { (*f).ncols } as usize;
        let mut want_att = [false; 32];
        let mut pruned = false;
        if !want_cols.is_null() {
            let schema = { crate::f2::storage::root::stor::sift_f2d_col_rel_schema(index) };
            let natts = { stor_rel_info(index, ptr::null_mut()).count };
            for col in 0..ncols {
                if *want_cols.add(col) {
                    let a = i32::from({ (*(*schema).cols.add(col)).attno });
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
        let mut or = StageRows {
            result_code: i32::from(snap_any),
            count: i32::from(pruned),
            oid: nblks,
            rows: snap.cast(),
            ..StageRows::new(0, 0, index.cast())
        };
        or.page = if pruned {
            want_att.as_mut_ptr().cast()
        } else {
            ptr::null_mut()
        };
        or.buffer = blks.cast();
        {
            or.flush_result()?
        };
        Ok(RsCurState {
            index,
            cur: or.source,
            values: or.target.cast(),
            isnull: or.entry.cast(),
            f,
            rowcxt: rowcxt.cast(),
            cells: vec![{ core::mem::zeroed() }; ncols.max(1)],
            elem: vec![ptr::null_mut(); ncols.max(1)],
            rb: rb.cast(),
        })
    }
}
fn close_cur_state(st: &RsCurState) {
    let mut cr = StageRows::new(0, 1, st.cur.cast());
    let _ = unsafe { cr.flush_result() };
}
pub unsafe fn sift_r3_l0h_href_stage_values_try(
    index: *mut HostRel,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    staged: *const crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    next: &mut c_int,
    budget: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut st = {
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
            let mut sr = sift_pg_base::req!(BuildRuntime; kind: 2, mode: 5);
            {
                sr.inspect()
            };
            let pushed = sr.result_code == 0;
            if pushed {
                let mut pr = sift_pg_base::req!(StageRows; kind: 2, mode: 2);
                {
                    pr.flush_result()?
                };
            }
            let stg = { &*staged.cast::<CRowBuf>() };
            let loop_res = (|| -> Result<(), SiftError> {
                while { *next } < stg.n && { (*st.rb).mem_bytes } < budget {
                    let mut ieb = SiftErrBuf::default();
                    if { sift_host_check_interrupts(&mut ieb) } != SiftStatus::Ok {
                        return Err(err_from_buf(SiftStatus::ErrCanceled, &ieb));
                    }
                    let r_idx = { *next } as usize;
                    let t64 = { *stg.tid.add(r_idx) };
                    let blk = (t64 >> 16) as u32;
                    let tid = CItemPointerData {
                        bi_hi: (blk >> 16) as u16,
                        bi_lo: blk as u16,
                        ip_posid: (t64 & 0xFFFF) as u16,
                    };
                    let mut fr = StageRows {
                        result_code: 1,
                        rows: ((&raw const tid).cast_mut()).cast(),
                        ..StageRows::new(0, 2, st.cur.cast())
                    };
                    {
                        fr.flush_result()?
                    };
                    if fr.count != 0 {
                        {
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
                    {
                        *next += 1
                    };
                }
                Ok(())
            })();
            {
                close_cur_state(&st)
            };
            if pushed {
                let mut pr = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 13);
                {
                    pr.inspect()
                };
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
    unsafe {
        let v = { &mut *ctx.cast::<RsVisCtx>() };
        if v.snapshot {
            sift_xid_cache_status(&mut v.xc, xid)
        } else if { crate::host::sift_xid_horizon_status(&mut v.hc, xid) } == SIFT_H_ABORTED {
            XACT_ABORTED
        } else {
            SIFT_XSTAT_COMMITTED
        }
    }
}
unsafe extern "C" fn rs_vis_pend_del_cb(ctx: *mut c_void, r: *const CL0HeapRef) -> bool {
    unsafe {
        let v = { &*ctx.cast::<RsVisCtx>() };
        if v.px.is_null() {
            return false;
        }
        let tid = { &(*r).ctid };
        let t64 =
            ((u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo)) << 16 | u64::from(tid.ip_posid);
        sift_f2d_pdel_idx_has(v.px.cast(), t64)
    }
}
unsafe extern "C" fn rs_cur_fetch_cb(
    ctx: *mut c_void,
    href: *const CL0HeapRef,
    out: *mut CHrefTuple,
) -> bool {
    unsafe {
        let st = { &*ctx.cast::<RsCurState>() };
        let mut fr = StageRows::new(0, 2, st.cur.cast());
        let tid = { (*href).ctid };
        fr.rows = (&raw const tid).cast_mut().cast();
        let res = { fr.flush_result() };
        if let Err(e) = res {
            return {
                crate::f2::storage::common::pg_rs_call_out(st.index, false, |_, eb| {
                    unit_to_status(Err(e.clone()), eb)
                })
            };
        }
        if fr.count != 0 {
            {
                (*out).frozen = fr.detail != 0;
                (*out).cmin = fr.oid;
            }
            true
        } else {
            false
        }
    }
}
unsafe extern "C" fn rs_cur_is_current_cb(_ctx: *mut c_void, xid: u32) -> bool {
    let mut r = sift_pg_base::req!(StorageMetadata; kind: 5, oid: xid);
    unsafe { r.inspect() };
    r.mode != 0
}
unsafe extern "C" fn rs_cur_hit_cb(
    ctx: *mut c_void,
    href: *const CL0HeapRef,
    xmin: u32,
    cmin: u32,
) {
    unsafe {
        let (st, tid) = { (&mut *ctx.cast::<RsCurState>(), (*href).ctid) };
        if let Err(e) = { rs_cur_project(st, &tid, xmin, cmin, 0, ptr::null()) } {
            {
                crate::f2::storage::common::pg_rs_call(st.index, |eb| {
                    unit_to_status(Err(e.clone()), eb)
                });
            }
        }
    }
}
#[derive(Debug)]
pub struct SiftR3L0hHrefRowsTryArgs<'a0> {
    pub index: *mut HostRel,
    pub snap: *mut HostSnap,
    pub px: *const c_void,
    pub refs: *mut CL0HeapRef,
    pub n_in: u32,
    pub rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    pub want_cols: *const bool,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_r3_l0h_href_rows_try(
    SiftR3L0hHrefRowsTryArgs {
        index,
        snap,
        px,
        refs,
        n_in,
        rb,
        want_cols,
        err,
    }: SiftR3L0hHrefRowsTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mvcc = if snap.is_null() {
                false
            } else {
                let mut sr = StorageMetadata::new(4, 0, snap.cast());
                {
                    sr.inspect()
                };
                sr.mode == SNAPSHOT_MVCC
            };
            let mut vc = RsVisCtx {
                xc: { core::mem::zeroed() },
                hc: { core::mem::zeroed() },
                snapshot: mvcc,
                px,
            };
            if mvcc {
                {
                    sift_xid_cache_init(&mut vc.xc, snap)
                };
            } else {
                {
                    crate::host::sift_xid_horizon_init(&mut vc.hc, CFullTransactionId { value: 0 });
                };
            }
            if snap.is_null() && !px.is_null() {
                {
                    (*rb.cast::<CRowBuf>()).dropped_refs = true
                };
            }
            let vis = CHrefVis {
                ctx: (&raw mut vc).cast(),
                xid_status: rs_vis_status_cb,
                pend_deleted: Some(rs_vis_pend_del_cb),
            };
            let n1 = sift_href_prefilter(refs, n_in, &vis, mvcc);
            let n = sift_href_sort_dedup(opt_slice_mut(refs, n1 as usize));
            if n > 0 {
                let mut sr = sift_pg_base::req!(BuildRuntime; kind: 2, mode: 5);
                {
                    sr.inspect()
                };
                let pushed = sr.result_code == 0 && (sr.count == 0 || sr.detail != 0);
                if pushed {
                    let mut pr = sift_pg_base::req!(StageRows; kind: 2, mode: 2);
                    {
                        pr.flush_result()?
                    };
                }
                let mut blks = vec![0u32; n as usize];
                let nblks = { sift_href_unique_blocks(refs, n, blks.as_mut_ptr()) };
                let mut st = {
                    open_cur_state(index, snap, false, rb, want_cols, blks.as_mut_ptr(), nblks)?
                };
                let heap = CHrefHeap {
                    ctx: (&raw mut st).cast(),
                    fetch: rs_cur_fetch_cb,
                    is_current: rs_cur_is_current_cb,
                    hit: rs_cur_hit_cb,
                };
                let mut resolved: u32 = 0;
                { sift_r3_href_resolve(refs, n, &heap, &mut resolved) }?;
                if resolved < n && snap.is_null() {
                    {
                        (*rb.cast::<CRowBuf>()).dropped_refs = true
                    };
                }
                {
                    close_cur_state(&st)
                };
                if pushed {
                    let mut pr = sift_pg_base::req!(BuildRuntime; kind: 1, mode: 13);
                    {
                        pr.inspect()
                    };
                }
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
