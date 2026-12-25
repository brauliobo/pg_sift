//! Rust orchestration for `ScopeRun` and `maint_scope_refill` (demolished from
//! `src/host_pg/f1_pg_merge.c` and `src/host_pg/f1_pg_maint_fold.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::{SiftColRowRefC, sift_cbatch_create};
use crate::flip2_f1::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::flip2_f1::order_bound::sift_colk_unit_rows;
use crate::flip2_f1::pagg_build::sift_cpagg_spec_keep;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, cpg_call, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_log_maint,
    sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_mem_budget,
    sift_cpg_now_ts, sift_cpg_rel_oid, sift_cpg_wt_begin, sift_cpg_wt_expect, sift_cpg_wt_finish,
    sift_host_pg_mcxt_delete,
};
use crate::r3_f1_bm_ffi::abi::SIFT_SEG_IMMUTABLE;
use crate::r3_f1_bm_ffi::maint::merge_exec::{
    MergeRelInfoC, SIFT_BUDGET_MAINT_MEM, SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX, SIFT_SEG_ROOTS,
    SIFT_SEG_SCOPE, SIFT_WRITE_SHARED, merge_writer_budget, sift_cpg_mrg_exec_op,
    sift_cpg_mrg_rel_info,
};
use crate::r3_f1_bm_ffi::maint::merge_orch::{
    begin_colw_with_fill, sift_rs_maint_out_full, sift_rs_maint_scope_refill_pass,
    sift_rs_maint_scope_run_write,
};
use crate::r3_f1_bm_ffi::maint::pick::sift_rs_maint_segs_settle;
use crate::r3_f1_bm_ffi::maint::sift_rs_maint_segs_roots;
use crate::r3_f1_bm_ffi::order::merge::colk_merge_rs;
use crate::r3_f1_bm_ffi::order::sort::{
    sift_colsort_may_range, sift_rs_colsort_begin, sift_rs_colsort_done, sift_rs_colsort_end,
    sift_rs_colsort_sample_end,
};
use crate::r3_f1_bm_ffi::root::am::sift_col_format_minor;
use crate::r3_f1_bm_ffi::scope::fill::{sift_rs_scope_fill_members, sift_scope_fill_fk_leaf};
use crate::r3_f1_bm_ffi::scope::fill_expand::sift_rs_scope_fill_expand;
use crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish;
use crate::r3_f1_bm_ffi::seg_write::types::{
    ColSegWriter, sift_colw_rows, sift_colw_set_index_rows,
};
use crate::r3_f1_bm_ffi::seg_write::{sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};

#[cfg(feature = "testing")]
unsafe extern "C" {
    fn sift_colb_peak_note();
}

#[cfg(not(feature = "testing"))]
unsafe extern "C" fn sift_colb_peak_note() {}

unsafe extern "C" fn sr_sample_next(at: u64, stride: u32) -> u64 {
    at.wrapping_add(1)
        .wrapping_add(sift_abi::hash::fmix64(at) % (2u64 * (stride as u64) - 1))
}

struct ScopeRunRs {
    index: *mut c_void,
    sf: *mut c_void,
    info: MergeRelInfoC,
    cx: *mut HostMemCtx,
    slice: *mut HostMemCtx,
    rep: [*mut SiftColBatchC; SIFT_SCOPE_MAX],
    members: [*const i64; SIFT_SCOPE_MAX],
    row: *mut u32,
    key: *mut i64,
    cap: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_scope_run_begin(
    index: *mut c_void,
    sf: *mut c_void,
    parent: *mut HostMemCtx,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut info = MergeRelInfoC::default();
        host_try(|e| unsafe { sift_cpg_mrg_rel_info(index, parent, &mut info, e) })?;
        let (mut cx, mut slice) = (ptr::null_mut(), ptr::null_mut());
        host_try(|e| unsafe {
            sift_cpg_mcxt_create(parent, c"sift_col scope run".as_ptr(), false, &mut cx, e)
        })?;
        host_try(|e| unsafe {
            sift_cpg_mcxt_create(
                parent,
                c"sift_col scope run slice".as_ptr(),
                false,
                &mut slice,
                e,
            )
        })?;
        let mut rep = [ptr::null_mut(); SIFT_SCOPE_MAX];
        for slot in rep.iter_mut().take(info.nscope.max(0) as usize) {
            let b = unsafe { sift_cbatch_create(cx, info.schema) };
            unsafe {
                (*b).keyed = true;
                (*b).unsorted = true;
            }
            *slot = b;
        }
        let b = Box::new(ScopeRunRs {
            index,
            sf,
            info,
            cx,
            slice,
            rep,
            members: [ptr::null(); SIFT_SCOPE_MAX],
            row: ptr::null_mut(),
            key: ptr::null_mut(),
            cap: 0,
        });
        unsafe { *out = Box::into_raw(b).cast() };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_scope_run_end(
    run_p: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if !run_p.is_null() {
            let r = unsafe { Box::from_raw(run_p.cast::<ScopeRunRs>()) };
            let r1 = host_try(|e| unsafe { sift_host_pg_mcxt_delete(r.cx, e) });
            let r2 = host_try(|e| unsafe { sift_host_pg_mcxt_delete(r.slice, e) });
            r1.and(r2)?;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_scope_run_batch(
    run_p: *mut c_void,
    b: *const SiftColBatchC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let r = unsafe { &mut *run_p.cast::<ScopeRunRs>() };
        for s in 0..(r.info.nscope.max(0) as usize) {
            let mut m = ptr::null();
            host_try(|e| unsafe {
                sift_rs_scope_fill_members(r.sf.cast(), s as c_int, b, &mut m, e)
            })?;
            r.members[s] = m;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_scope_run_add(
    run_p: *mut c_void,
    b: *const SiftColBatchC,
    from: u32,
    to: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let r = unsafe { &mut *run_p.cast::<ScopeRunRs>() };
        for s in 0..(r.info.nscope.max(0) as usize) {
            let fkl = unsafe { sift_scope_fill_fk_leaf(r.sf.cast(), s as c_int) } as usize;
            let fk = unsafe { &*(*b).col.add(fkl) };
            let nulls = if fk.nulls.is_null() {
                ptr::null()
            } else {
                unsafe { fk.nulls.add((from / 64) as usize) }
            };
            let old = unsafe { sift_cpg_mcxt_switch(r.slice) };
            let mut n = 0u32;
            let er = host_try(|e| unsafe {
                sift_rs_scope_fill_expand(
                    r.sf.cast(),
                    s as c_int,
                    r.members[s].add(from as usize),
                    nulls,
                    to - from,
                    &mut r.row,
                    &mut r.key,
                    &mut r.cap,
                    &mut n,
                    e,
                )
            });
            unsafe { sift_cpg_mcxt_switch(old) };
            er?;
            for i in 0..(n as usize) {
                let row = from + unsafe { *r.row.add(i) };
                let kv = unsafe { *r.key.add(i) };
                let rref = SiftColRowRefC { b, row };
                host_try(|e| unsafe {
                    sift_rs_cbatch_add_scoped_rows(
                        r.rep[s],
                        &rref,
                        size_of::<SiftColRowRefC>(),
                        1,
                        r.info.scope_leaf[s],
                        kv,
                        r.info.scope_cols[s],
                        e,
                    )
                })?;
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_scope_run_write_wrap(
    run_p: *mut c_void,
    wt: *mut c_void,
    fill: *mut c_void,
    idx_rows: u64,
    fmt: c_int,
    out: *mut SiftSegEntry,
    n_out: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let r = unsafe { &mut *run_p.cast::<ScopeRunRs>() };
        let bud = unsafe { sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 2) };
        host_try(|e| unsafe {
            sift_rs_maint_scope_run_write(
                r.index,
                r.info.r,
                r.info.schema,
                r.info.policy,
                r.info.pagg,
                r.info.scope_cols.as_ptr(),
                r.info.nscope,
                r.rep.as_mut_ptr(),
                r.cx,
                wt,
                fill,
                idx_rows,
                fmt,
                r.info.aim_rows,
                bud,
                out,
                n_out,
                e,
            )
        })
    })
}

struct ScopeOutRs {
    index: *mut c_void,
    info: MergeRelInfoC,
    scope: c_int,
    format: c_int,
    ncut: c_int,
    cut: [c_int; SIFT_COL_CUT_MAX],
    index_rows: u64,
    live_rows: u64,
    rows_done: u64,
    budget: usize,
    roots: bool,
    fill: *mut c_void,
    pagg: SiftCPaggSpecC,
    wt: *mut c_void,
    w: *mut ColSegWriter,
    cx: *mut HostMemCtx,
    pcx: *mut HostMemCtx,
    out: Vec<SiftSegEntry>,
}

fn sout_finish(o: &mut ScopeOutRs) -> Result<(), SiftError> {
    let mut e = SiftSegEntry::default();
    host_try(|eb| unsafe { sift_rs_colw_finish(o.w, &mut e, eb) })?;
    e.flags |= SIFT_SEG_SCOPE | if o.roots { SIFT_SEG_ROOTS } else { 0 };
    e.pad = o.scope as u32;
    o.out.push(e);
    host_try(|eb| unsafe { sift_cpg_wt_finish(o.wt, eb) })?;
    o.w = ptr::null_mut();
    host_try(|eb| unsafe { sift_host_pg_mcxt_delete(o.pcx, eb) })
}

fn sout_next_rs(
    arg: *mut c_void,
    w: *mut ColSegWriter,
    open: bool,
) -> Result<*mut ColSegWriter, SiftError> {
    let o = unsafe { &mut *arg.cast::<ScopeOutRs>() };
    if w.is_null() {
        let mut pcx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(
                o.cx,
                c"sift_col scope refill segment".as_ptr(),
                false,
                &mut pcx,
                eb,
            )
        })?;
        o.pcx = pcx;
        host_try(|eb| unsafe { sift_cpg_wt_begin(o.index, SIFT_WRITE_SHARED, &mut o.wt, eb) })?;
        if let Some(last) = o.out.last() {
            unsafe { sift_cpg_wt_expect(o.wt, last.bytes) };
        }
        let nw = begin_colw_with_fill(
            o.index,
            o.wt,
            o.info.schema,
            o.info.policy,
            o.format,
            o.pcx,
            o.budget,
            o.fill,
        )?;
        unsafe { sift_colw_set_index_rows(nw, o.index_rows) };
        host_try(|eb| unsafe { sift_rs_colw_set_preagg(nw, &o.pagg, eb) })?;
        host_try(|eb| unsafe {
            sift_rs_colw_set_keyed(nw, o.info.aim_rows, o.cut.as_ptr(), o.ncut, eb)
        })?;
        o.w = nw;
    } else if unsafe {
        sift_rs_maint_out_full(w.cast(), o.budget, 0, o.rows_done, o.live_rows, open)
    } {
        o.rows_done += unsafe { sift_colw_rows(w.cast()) };
        sout_finish(o)?;
    }
    Ok(o.w.cast())
}

unsafe extern "C" fn sr_members_tramp(
    sf: *mut c_void,
    s: c_int,
    b: *const SiftColBatchC,
    out: *mut *const i64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_scope_fill_members(sf.cast(), s, b, out, eb) }
}

pub(crate) fn scope_refill_rs(index: *mut c_void, report: bool) -> Result<bool, SiftError> {
    let caller = unsafe { sift_cpg_mcxt_current() };
    let mut cx = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_cpg_mcxt_create(
            caller,
            c"sift_col scope refill".as_ptr(),
            false,
            &mut cx,
            eb,
        )
    })?;
    let old = unsafe { sift_cpg_mcxt_switch(cx) };
    let res = (|| -> Result<bool, SiftError> {
        let mut info = MergeRelInfoC::default();
        host_try(|eb| unsafe { sift_cpg_mrg_rel_info(index, cx, &mut info, eb) })?;
        let mut ucx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(
                cx,
                c"sift_col scope refill unit".as_ptr(),
                false,
                &mut ucx,
                eb,
            )
        })?;
        let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
            (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
        host_try(|eb| unsafe {
            sift_cpg_dir_read(
                index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
            )
        })?;
        let mut ents = Vec::new();
        let mut scopes = Vec::new();
        let mut egen = Vec::new();
        let mut rows = 0u64;
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { *segs.add(i) };
            if (e.flags & SIFT_SEG_SCOPE) != 0 {
                scopes.push(e);
            } else if e.kind == SIFT_SEG_IMMUTABLE {
                egen.push(e.seg_gen);
                rows += e.ndocs;
                ents.push(e);
            }
        }
        if ents.is_empty() {
            return Ok(false);
        }
        let start = unsafe { sift_cpg_now_ts() };
        let mut fc = CpgCall::default();
        fc.p[0] = index;
        fc.p[1] = cx.cast();
        fc.u[0] = rows;
        cpg_call(sift_cpg_mrg_exec_op, 1, &mut fc)?;
        let (fill, sf) = (fc.p[2], fc.p[3]);
        let mut slice_cx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(
                cx,
                c"sift_col scope run slice".as_ptr(),
                false,
                &mut slice_cx,
                eb,
            )
        })?;
        let mb = unsafe { sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 1) };
        let skb = (mb / 2 / 1024) as c_int;
        let ns = info.nscope.max(0) as usize;
        let mut sorters = [ptr::null_mut(); SIFT_SCOPE_MAX];
        let mut fk_l: [c_int; SIFT_SCOPE_MAX] = [0; SIFT_SCOPE_MAX];
        for s in 0..ns {
            let mut cut: [c_int; SIFT_COL_CUT_MAX] = [0; SIFT_COL_CUT_MAX];
            let mut cc = CpgCall::default();
            cc.p[0] = info.r.cast_mut();
            cc.p[1] = cut.as_mut_ptr().cast();
            cc.i[0] = s as i64;
            cpg_call(sift_cpg_mrg_exec_op, 2, &mut cc)?;
            let ncut = cc.i[1] as c_int;
            host_try(|eb| unsafe {
                sift_rs_colsort_begin(
                    info.schema,
                    cut.as_ptr(),
                    ncut,
                    skb / (ns as c_int),
                    &mut sorters[s],
                    eb,
                )
            })?;
            fk_l[s] = unsafe { sift_scope_fill_fk_leaf(sf.cast(), s as c_int) };
        }
        let run_pass = |is_sample: bool,
                        counts: &mut [u64; SIFT_SCOPE_MAX],
                        sampled_p: *mut u64|
         -> Result<(), SiftError> {
            host_try(|eb| unsafe {
                sift_rs_maint_scope_refill_pass(
                    index,
                    cx,
                    ucx,
                    slice_cx,
                    info.schema,
                    ents.as_ptr(),
                    ents.len() as c_int,
                    info.nscope,
                    sf,
                    fk_l.as_ptr(),
                    info.scope_leaf.as_ptr(),
                    info.scope_cols.as_ptr(),
                    sorters.as_ptr(),
                    is_sample,
                    mb,
                    sr_members_tramp,
                    Some(sift_colb_peak_note),
                    sr_sample_next,
                    counts.as_mut_ptr(),
                    sampled_p,
                    eb,
                )
            })
        };
        if sift_colsort_may_range(rows, skb / (ns as c_int)) {
            let mut entries = [0u64; SIFT_SCOPE_MAX];
            let mut sampled = 0u64;
            run_pass(true, &mut entries, &mut sampled)?;
            if sampled > 0 {
                for s in 0..ns {
                    let est = ((entries[s] as f64) * (rows as f64) / (sampled as f64)) as u64;
                    host_try(|eb| unsafe { sift_rs_colsort_sample_end(sorters[s], est, eb) })?;
                }
            }
        }
        let mut count = [0u64; SIFT_SCOPE_MAX];
        run_pass(false, &mut count, ptr::null_mut())?;
        host_try(|eb| unsafe { sift_host_pg_mcxt_delete(slice_cx, eb) })?;
        #[allow(unused_mut)]
        let mut ob = merge_writer_budget(1);
        #[cfg(feature = "testing")]
        {
            let skb_t =
                crate::r3_f1_bm_ffi::build::sift_test_col_segment_kb.load(Ordering::Relaxed);
            if skb_t > 0 {
                ob = (skb_t as usize) * 1024;
            }
        }
        let roots = unsafe { sift_rs_maint_segs_roots(ents.as_ptr(), ents.len() as c_int) };
        let fmt = sift_col_format_minor.load(Ordering::Relaxed);
        let mut out_all = Vec::new();
        for s in 0..ns {
            let mut mcx = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_cpg_mcxt_create(
                    cx,
                    c"sift_col scope refill merge".as_ptr(),
                    false,
                    &mut mcx,
                    eb,
                )
            })?;
            if count[s] == 0 {
                host_try(|eb| unsafe { sift_rs_colsort_end(sorters[s], eb) })?;
                host_try(|eb| unsafe { sift_host_pg_mcxt_delete(mcx, eb) })?;
                continue;
            }
            let mut pagg = unsafe { *info.pagg };
            pagg.lean = true;
            unsafe { sift_cpagg_spec_keep(&mut pagg, info.schema.cast(), info.scope_cols[s]) };
            let mut cut: [c_int; SIFT_COL_CUT_MAX] = [0; SIFT_COL_CUT_MAX];
            let mut cc = CpgCall::default();
            cc.p[0] = info.r.cast_mut();
            cc.p[1] = cut.as_mut_ptr().cast();
            cc.i[0] = s as i64;
            cpg_call(sift_cpg_mrg_exec_op, 2, &mut cc)?;
            let ncut = cc.i[1] as c_int;
            host_try(|eb| unsafe { sift_rs_colsort_done(sorters[s], eb) })?;
            unsafe { sift_colb_peak_note() };
            let mut o = ScopeOutRs {
                index,
                info,
                scope: s as c_int,
                format: fmt,
                ncut,
                cut,
                index_rows: rows,
                live_rows: count[s],
                rows_done: 0,
                budget: ob,
                roots,
                fill,
                pagg,
                wt: ptr::null_mut(),
                w: ptr::null_mut(),
                cx: mcx,
                pcx: ptr::null_mut(),
                out: Vec::new(),
            };
            let urows = sift_colk_unit_rows(info.aim_rows);
            let _ = unsafe {
                colk_merge_rs(
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    ptr::null(),
                    ptr::null_mut(),
                    info.schema,
                    o.cut.as_ptr(),
                    o.ncut,
                    urows,
                    (mb / 1024) as u64,
                    mcx,
                    Some(sout_next_rs),
                    (&raw mut o).cast(),
                    0,
                    1,
                    0,
                    ptr::null(),
                    ptr::null(),
                    sorters[s],
                    ptr::null_mut(),
                )?
            };
            if !o.w.is_null() {
                sout_finish(&mut o)?;
            }
            out_all.extend_from_slice(&o.out);
            host_try(|eb| unsafe { sift_host_pg_mcxt_delete(mcx, eb) })?;
        }
        if report {
            let eb_sum: u64 = ents.iter().map(|e| e.bytes).sum();
            for (s, &cnt) in count.iter().enumerate().take(ns) {
                let ab: u64 = out_all
                    .iter()
                    .filter(|e| e.pad == s as u32)
                    .map(|e| e.bytes)
                    .sum();
                let mut rc = CpgCall::default();
                rc.p[0] = index;
                rc.p[1] = info.r.cast_mut();
                rc.i[0] = s as i64;
                rc.u[0] = rows;
                rc.u[1] = cnt;
                rc.u[2] = eb_sum;
                rc.u[3] = ab;
                cpg_call(sift_cpg_mrg_exec_op, 3, &mut rc)?;
            }
        }
        let mut uc = CpgCall::default();
        uc.p[0] = index;
        uc.p[1] = sf;
        uc.p[2] = fill;
        uc.p[3] = scopes.as_mut_ptr().cast();
        uc.p[4] = out_all.as_mut_ptr().cast();
        uc.p[5] = egen.as_mut_ptr().cast();
        uc.i[0] = scopes.len() as i64;
        uc.i[1] = out_all.len() as i64;
        uc.i[2] = egen.len() as i64;
        cpg_call(sift_cpg_mrg_exec_op, 4, &mut uc)?;
        let mut all_snap = ptr::null_mut();
        let mut all_segs = ptr::null_mut();
        let mut all_n: c_int = 0;
        host_try(|eb| unsafe {
            sift_cpg_dir_read(
                index,
                &mut all_snap,
                &mut all_segs,
                &mut all_n,
                ptr::null_mut(),
                ptr::null_mut(),
                eb,
            )
        })?;
        let relid = unsafe { sift_cpg_rel_oid(index) };
        let wkb = (mb / 1024) as c_int;
        for s in 0..ns {
            let mut fam = Vec::new();
            for i in 0..(all_n.max(0) as usize) {
                let e = unsafe { *all_segs.add(i) };
                if (e.flags & SIFT_SEG_SCOPE) != 0 && e.pad == s as u32 {
                    fam.push(e);
                }
            }
            unsafe { sift_rs_maint_segs_settle(relid, wkb, fam.as_ptr(), fam.len() as c_int) };
        }
        unsafe { sift_cpg_dir_free(all_snap) };
        host_try(|eb| unsafe {
            sift_cpg_log_maint(
                index,
                c"refilled the scope segments of".as_ptr(),
                start,
                rows as i64,
                0,
                eb,
            )
        })?;
        Ok(true)
    })();
    unsafe { sift_cpg_mcxt_switch(old) };
    let dr = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) });
    res.and_then(|v| dr.map(|()| v))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_scope_refill(
    index: *mut c_void,
    report: bool,
    out_did: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let did = scope_refill_rs(index, report)?;
        unsafe { *out_did = did };
        Ok(())
    })
}
