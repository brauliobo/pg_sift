//! Rust orchestration for `ScopeRun` and `maint_scope_refill` (demolished from
//! `src/host_pg/f1_pg_merge.c` and `src/host_pg/f1_pg_maint_fold.c`).

use crate::common::host_out;
use crate::guard::run_ffi;
use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_pg_base::host_result;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_log_maint, sift_cpg_mcxt_create,
    sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_mem_budget, sift_cpg_now_ts,
    sift_cpg_rel_oid, sift_cpg_wt_begin, sift_cpg_wt_expect, sift_cpg_wt_finish,
};
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowRefC, sift_cbatch_create};
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::maint::merge::exec::MergeRelInfoC;
use crate::maint::merge::exec::SIFT_BUDGET_MAINT_MEM;
use crate::maint::merge::exec::SIFT_COL_CUT_MAX;
use crate::maint::merge::exec::SIFT_SCOPE_MAX;
use crate::maint::merge::exec::SIFT_SEG_ROOTS;
use crate::maint::merge::exec::SIFT_SEG_SCOPE;
use crate::maint::merge::exec::SIFT_WRITE_SHARED;
use crate::maint::merge::exec::merge_writer_budget;
use crate::maint::merge::exec::sift_cpg_mrg_rel_info;
use crate::maint::merge::orch::begin_colw_with_fill;
use crate::maint::merge::orch::sift_rs_maint_out_full;
use crate::maint::merge::orch::sift_rs_maint_scope_refill_pass;
use crate::maint::merge::orch::sift_rs_maint_scope_run_write;
use crate::maint::pick::sift_rs_maint_segs_settle;
use crate::maint::sift_rs_maint_segs_roots;
use crate::order::merge::colk_merge_rs;
use crate::order::sort::{
    sift_colsort_may_range, sift_rs_colsort_begin, sift_rs_colsort_done, sift_rs_colsort_end,
    sift_rs_colsort_sample_end,
};
use crate::pagg::build::sift_cpagg_spec_keep;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::scope::fill::{sift_rs_scope_fill_members, sift_scope_fill_fk_leaf};
use crate::scope::fill_expand::sift_rs_scope_fill_expand;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{ColSegWriter, sift_colw_rows, sift_colw_set_index_rows};
use crate::seg_write::{sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};

use crate::build::pg::choices_par::sift_colb_peak_note;

unsafe extern "C" fn sr_sample_next(at: u64, stride: u32) -> u64 {
    at.wrapping_add(1)
        .wrapping_add(sift_abi::hash::fmix64(at) % (2u64 * (stride as u64) - 1))
}

struct ScopeRunRs {
    index: *mut HostRel,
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

pub unsafe fn sift_rs_maint_scope_run_begin(
    index: *mut HostRel,
    sf: *mut c_void,
    parent: *mut HostMemCtx,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let info = host_out(MergeRelInfoC::default(), |output, err| unsafe {
            sift_cpg_mrg_rel_info(index, parent, output, err)
        })?;
        let (mut cx, mut slice) = (ptr::null_mut(), ptr::null_mut());
        unsafe {
            host_result!(sift_cpg_mcxt_create(
                parent,
                c"sift_col scope run".as_ptr(),
                false,
                &mut cx
            ))
        }?;
        unsafe {
            host_result!(sift_cpg_mcxt_create(
                parent,
                c"sift_col scope run slice".as_ptr(),
                false,
                &mut slice
            ))
        }?;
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
    };
    unsafe { run_ffi(eb, _f) }
}

pub unsafe fn sift_rs_maint_scope_run_end(run_p: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    let _f = || {
        if !run_p.is_null() {
            let r = unsafe { Box::from_raw(run_p.cast::<ScopeRunRs>()) };
            let r1 = unsafe { host_mcxt_delete(r.cx) };
            let r2 = unsafe { host_mcxt_delete(r.slice) };
            r1.and(r2)?;
        }
        Ok(())
    };
    unsafe { run_ffi(eb, _f) }
}

pub unsafe fn sift_rs_maint_scope_run_batch(
    run_p: *mut c_void,
    b: *const SiftColBatchC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let r = unsafe { &mut *run_p.cast::<ScopeRunRs>() };
        for s in 0..(r.info.nscope.max(0) as usize) {
            let m = host_out(ptr::null(), |output, err| unsafe {
                sift_rs_scope_fill_members(r.sf.cast(), s as c_int, b, output, err)
            })?;
            r.members[s] = m;
        }
        Ok(())
    };
    unsafe { run_ffi(eb, _f) }
}

pub unsafe fn sift_rs_maint_scope_run_add(
    run_p: *mut c_void,
    b: *const SiftColBatchC,
    from: u32,
    to: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let r = &mut *run_p.cast::<ScopeRunRs>();
            for s in 0..(r.info.nscope.max(0) as usize) {
                let fkl = sift_scope_fill_fk_leaf(r.sf.cast(), s as c_int) as usize;
                let fk = &*(*b).col.add(fkl);
                let nulls = if fk.nulls.is_null() {
                    ptr::null()
                } else {
                    fk.nulls.add((from / 64) as usize)
                };
                let old = sift_cpg_mcxt_switch(r.slice);
                let mut n = 0u32;
                let er = sift_rs_scope_fill_expand(
                    r.sf.cast(),
                    s as c_int,
                    r.members[s].add(from as usize),
                    nulls,
                    to - from,
                    &mut r.row,
                    &mut r.key,
                    &mut r.cap,
                    &mut n,
                );
                sift_cpg_mcxt_switch(old);
                er?;
                for i in 0..(n as usize) {
                    let row = from + *r.row.add(i);
                    let kv = *r.key.add(i);
                    let rref = SiftColRowRefC { b, row };

                    host_result!(sift_rs_cbatch_add_scoped_rows(
                        r.rep[s],
                        &rref,
                        size_of::<SiftColRowRefC>(),
                        1,
                        r.info.scope_leaf[s],
                        kv,
                        r.info.scope_cols[s]
                    ))?;
                }
            }
            Ok(())
        };
        run_ffi(eb, _f)
    }
}

pub unsafe fn sift_rs_maint_scope_run_write_wrap(
    run_p: *mut c_void,
    wt: *mut c_void,
    fill: *mut c_void,
    idx_rows: u64,
    fmt: c_int,
    out: *mut SiftSegEntry,
    n_out: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let r = unsafe { &mut *run_p.cast::<ScopeRunRs>() };
        let bud = unsafe { sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 2) };
        unsafe {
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
            )
        }
    };
    unsafe { run_ffi(eb, _f) }
}

struct ScopeOutRs {
    index: *mut HostRel,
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
    unsafe { sift_rs_colw_finish(o.w, &mut e) }?;
    e.flags |= SIFT_SEG_SCOPE | if o.roots { SIFT_SEG_ROOTS } else { 0 };
    e.pad = o.scope as u32;
    o.out.push(e);
    unsafe { host_result!(sift_cpg_wt_finish(o.wt)) }?;
    o.w = ptr::null_mut();
    unsafe { host_mcxt_delete(o.pcx) }
}

fn sout_next_rs(
    arg: *mut c_void,
    w: *mut ColSegWriter,
    open: bool,
) -> Result<*mut ColSegWriter, SiftError> {
    let o = unsafe { &mut *arg.cast::<ScopeOutRs>() };
    if w.is_null() {
        let pcx = unsafe { create_context(o.cx, c"sift_col scope refill segment", false) }?;
        o.pcx = pcx;
        unsafe { host_result!(sift_cpg_wt_begin(o.index, SIFT_WRITE_SHARED, &mut o.wt)) }?;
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
        unsafe { sift_rs_colw_set_preagg(nw, &o.pagg) }?;
        unsafe { sift_rs_colw_set_keyed(nw, o.info.aim_rows, o.cut.as_ptr(), o.ncut) }?;
        o.w = nw;
    } else if unsafe { sift_rs_maint_out_full(w, o.budget, 0, o.rows_done, o.live_rows, open) } {
        o.rows_done += unsafe { sift_colw_rows(w) };
        sout_finish(o)?;
    }
    Ok(o.w)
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

pub(crate) fn scope_refill_rs(index: *mut HostRel, report: bool) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let caller = sift_cpg_mcxt_current();
        let cx = create_context(caller, c"sift_col scope refill", false)?;
        let old = sift_cpg_mcxt_switch(cx);
        let res = (|| -> Result<bool, SiftError> {
            let info = host_out(MergeRelInfoC::default(), |output, err| {
                sift_cpg_mrg_rel_info(index, cx, output, err)
            })?;
            let ucx = create_context(cx, c"sift_col scope refill unit", false)?;

            let (_snap, segs, nsegs, _ver, _meta) = host_out(
                (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut()),
                |(snap, segs, nsegs, ver, meta), eb| {
                    sift_cpg_dir_read(index, snap, segs, nsegs, ver, meta, eb)
                },
            )?;
            let mut ents = Vec::new();
            let mut scopes = Vec::new();
            let mut egen = Vec::new();
            let mut rows = 0u64;
            for &e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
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
            let start = sift_cpg_now_ts();
            let mut fc = crate::maint::merge::hooks::BeginScope {
                arg0: (index).cast(),
                arg1: (cx).cast(),
                value0: rows,
                ..Default::default()
            };
            fc.execute()?;
            let (fill, sf) = (fc.arg2, fc.arg3);
            let slice_cx = create_context(cx, c"sift_col scope run slice", false)?;
            let mb = sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 1);
            let skb = (mb / 2 / 1024) as c_int;
            let ns = info.nscope.max(0) as usize;
            let mut sorters = [ptr::null_mut(); SIFT_SCOPE_MAX];
            let mut fk_l: [c_int; SIFT_SCOPE_MAX] = [0; SIFT_SCOPE_MAX];
            for s in 0..ns {
                let mut cut: [c_int; SIFT_COL_CUT_MAX] = [0; SIFT_COL_CUT_MAX];
                let mut cc = crate::maint::merge::hooks::CloseScope {
                    arg0: (info.r.cast_mut()),
                    arg1: (cut.as_mut_ptr()).cast(),
                    number0: s as i64,
                    ..Default::default()
                };
                cc.execute()?;
                let ncut = cc.number1 as c_int;

                sift_rs_colsort_begin(
                    info.schema,
                    cut.as_ptr(),
                    ncut,
                    skb / (ns as c_int),
                    &mut sorters[s],
                )?;
                fk_l[s] = sift_scope_fill_fk_leaf(sf.cast(), s as c_int);
            }
            let run_pass = |is_sample: bool,
                            counts: &mut [u64; SIFT_SCOPE_MAX],
                            sampled_p: *mut u64|
             -> Result<(), SiftError> {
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
                )
            };
            if sift_colsort_may_range(rows, skb / (ns as c_int)) {
                let mut entries = [0u64; SIFT_SCOPE_MAX];
                let mut sampled = 0u64;
                run_pass(true, &mut entries, &mut sampled)?;
                if sampled > 0 {
                    for s in 0..ns {
                        let est = ((entries[s] as f64) * (rows as f64) / (sampled as f64)) as u64;
                        sift_rs_colsort_sample_end(sorters[s], est)?;
                    }
                }
            }
            let mut count = [0u64; SIFT_SCOPE_MAX];
            run_pass(false, &mut count, ptr::null_mut())?;
            host_mcxt_delete(slice_cx)?;
            #[allow(unused_mut)]
            let mut ob = merge_writer_budget(1);
            #[cfg(feature = "testing")]
            {
                let skb_t = crate::build::sift_test_col_segment_kb.load(Ordering::Relaxed);
                if skb_t > 0 {
                    ob = (skb_t as usize) * 1024;
                }
            }
            let roots = sift_rs_maint_segs_roots(ents.as_ptr(), ents.len() as c_int);
            let fmt = sift_col_format_minor.load(Ordering::Relaxed);
            let mut out_all = Vec::new();
            for s in 0..ns {
                let mcx = create_context(cx, c"sift_col scope refill merge", false)?;
                if count[s] == 0 {
                    sift_rs_colsort_end(sorters[s])?;
                    host_mcxt_delete(mcx)?;
                    continue;
                }
                let mut pagg = *info.pagg;
                pagg.lean = true;
                sift_cpagg_spec_keep(&mut pagg, info.schema, info.scope_cols[s]);
                let mut cut: [c_int; SIFT_COL_CUT_MAX] = [0; SIFT_COL_CUT_MAX];
                let mut cc = crate::maint::merge::hooks::CloseScope {
                    arg0: (info.r.cast_mut()),
                    arg1: (cut.as_mut_ptr()).cast(),
                    number0: s as i64,
                    ..Default::default()
                };
                cc.execute()?;
                let ncut = cc.number1 as c_int;
                sift_rs_colsort_done(sorters[s])?;
                sift_colb_peak_note();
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
                let _ = colk_merge_rs(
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
                )?;
                if !o.w.is_null() {
                    sout_finish(&mut o)?;
                }
                out_all.extend_from_slice(&o.out);
                host_mcxt_delete(mcx)?;
            }
            if report {
                let eb_sum: u64 = ents.iter().map(|e| e.bytes).sum();
                for (s, &cnt) in count.iter().enumerate().take(ns) {
                    let ab: u64 = out_all
                        .iter()
                        .filter(|e| e.pad == s as u32)
                        .map(|e| e.bytes)
                        .sum();
                    let mut rc = crate::maint::merge::hooks::ReportScope {
                        arg0: (index).cast(),
                        arg1: (info.r.cast_mut()),
                        number0: s as i64,
                        value0: rows,
                        value1: cnt,
                        value2: eb_sum,
                        value3: ab,
                        ..Default::default()
                    };
                    rc.execute()?;
                }
            }
            let mut uc = crate::maint::merge::hooks::UpdateScope::default();
            [uc.arg0, uc.arg1, uc.arg2, uc.arg3, uc.arg4, uc.arg5] = [
                index.cast(),
                sf,
                fill,
                scopes.as_mut_ptr().cast(),
                out_all.as_mut_ptr().cast(),
                egen.as_mut_ptr().cast(),
            ];
            [uc.number0, uc.number1, uc.number2] =
                [scopes.len() as i64, out_all.len() as i64, egen.len() as i64];
            uc.execute()?;
            let mut all_snap = ptr::null_mut();
            let mut all_segs = ptr::null_mut();
            let all_n: c_int = host_out(0, |output, eb| {
                sift_cpg_dir_read(
                    index,
                    &mut all_snap,
                    &mut all_segs,
                    output,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    eb,
                )
            })?;
            let relid = sift_cpg_rel_oid(index);
            let wkb = (mb / 1024) as c_int;
            for s in 0..ns {
                let mut fam = Vec::new();
                for i in 0..(all_n.max(0) as usize) {
                    let e = *all_segs.add(i);
                    if (e.flags & SIFT_SEG_SCOPE) != 0 && e.pad == s as u32 {
                        fam.push(e);
                    }
                }
                sift_rs_maint_segs_settle(relid, wkb, fam.as_ptr(), fam.len() as c_int);
            }
            sift_cpg_dir_free(all_snap);

            host_result!(sift_cpg_log_maint(
                index,
                c"refilled the scope segments of".as_ptr(),
                start,
                rows as i64,
                0
            ))?;
            Ok(true)
        })();
        sift_cpg_mcxt_switch(old);
        let dr = host_mcxt_delete(cx);
        res.and_then(|v| dr.map(|()| v))
    }
}

pub unsafe fn sift_rs_maint_scope_refill(
    index: *mut HostRel,
    report: bool,
    out_did: &mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(eb, || {
            let did = scope_refill_rs(index, report)?;
            *out_did = did;
            Ok(())
        })
    }
}
