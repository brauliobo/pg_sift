use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::build::pg::choices_par::sift_colb_peak_note;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_log_maint, sift_cpg_mcxt_create,
    sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_mem_budget, sift_cpg_now_ts,
    sift_cpg_rel_oid, sift_cpg_wt_begin, sift_cpg_wt_expect, sift_cpg_wt_finish,
};
use crate::common::host_out;
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowRefC, sift_cbatch_create};
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::guard::run_ffi;
use crate::leaf::helpers::create_context;
use crate::maint::merge::exec::{
    MergeRelInfoC, SIFT_BUDGET_MAINT_MEM, SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX, SIFT_SEG_ROOTS,
    SIFT_SEG_SCOPE, SIFT_WRITE_SHARED, merge_writer_budget, sift_cpg_mrg_rel_info,
};
use crate::maint::merge::orch::{
    begin_colw_with_fill, sift_rs_maint_out_full, sift_rs_maint_scope_refill_pass,
    sift_rs_maint_scope_run_write,
};
use crate::maint::pick::sift_rs_maint_segs_settle;
use crate::maint::sift_rs_maint_segs_roots;
use crate::order::merge::colk_merge_rs;
use crate::order::sort::{
    sift_colsort_may_range, sift_rs_colsort_begin, sift_rs_colsort_done, sift_rs_colsort_end,
    sift_rs_colsort_sample_end,
};
use crate::pagg::build::sift_cpagg_spec_keep;
use crate::pagg::types::SiftCPaggSpecC;
use crate::pg::mcxt::host_mcxt_delete;
use crate::root::am::sift_col_format_minor;
use crate::scope::fill::{sift_rs_scope_fill_members, sift_scope_fill_fk_leaf};
use crate::scope::fill_expand::sift_rs_scope_fill_expand;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{ColSegWriter, sift_colw_rows, sift_colw_set_index_rows};
use crate::seg_write::{sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
unsafe fn sr_sample_next(at: u64, stride: u32) -> u64 {
    at.wrapping_add(1)
        .wrapping_add(sift_abi::hash::fmix64(at) % (2u64 * (stride as u64) - 1))
}
#[allow(missing_debug_implementations)]
pub struct ScopeRunRs {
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
    out: &mut *mut c_void,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let info = host_out(MergeRelInfoC::default(), |output, err| {
                sift_cpg_mrg_rel_info(index, parent, output, err)
            })?;
            let (mut cx, mut slice) = (ptr::null_mut(), ptr::null_mut());
            (host_result!(sift_cpg_mcxt_create(
                parent,
                c"sift_col scope run".as_ptr(),
                false,
                &mut cx
            )))?;
            (host_result!(sift_cpg_mcxt_create(
                parent,
                c"sift_col scope run slice".as_ptr(),
                false,
                &mut slice
            )))?;
            let mut rep = [ptr::null_mut(); SIFT_SCOPE_MAX];
            for slot in rep.iter_mut().take(info.nscope.max(0) as usize) {
                let b = sift_cbatch_create(cx, info.schema);
                {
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
            *out = Box::into_raw(b).cast();
            Ok(())
        };
        run_ffi(eb, _f)
    }
}
pub unsafe fn sift_rs_maint_scope_run_end(
    run_p: *mut ScopeRunRs,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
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
    run_p: *mut ScopeRunRs,
    b: *const SiftColBatchC,
    eb: &mut SiftErrBuf,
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
    run_p: *mut ScopeRunRs,
    b: *const SiftColBatchC,
    from: u32,
    to: u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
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
                    crate::scope::fill_expand::SiftRsScopeFillExpandArgs {
                        f: r.sf.cast(),
                        scope: s as c_int,
                        fk: r.members[s].add(from as usize),
                        nulls,
                        nrows: to - from,
                        row_out: &mut r.row,
                        key_out: &mut r.key,
                        cap_io: &mut r.cap,
                        out_n: &mut n,
                    },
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
#[derive(Debug)]
pub struct SiftRsMaintScopeRunWriteWrapArgs<'a0, 'a1> {
    pub run_p: *mut ScopeRunRs,
    pub wt: *mut c_void,
    pub fill: *mut c_void,
    pub idx_rows: u64,
    pub fmt: c_int,
    pub out: *mut SiftSegEntry,
    pub n_out: &'a0 mut c_int,
    pub eb: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_maint_scope_run_write_wrap(
    SiftRsMaintScopeRunWriteWrapArgs {
        run_p,
        wt,
        fill,
        idx_rows,
        fmt,
        out,
        n_out,
        eb,
    }: SiftRsMaintScopeRunWriteWrapArgs<'_, '_>,
) -> SiftStatus {
    let _f = || {
        let r = unsafe { &mut *run_p.cast::<ScopeRunRs>() };
        let bud = unsafe { sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 2) };
        unsafe {
            sift_rs_maint_scope_run_write(crate::maint::merge::orch::SiftRsMaintScopeRunWriteArgs {
                index: r.index,
                r: r.info.r,
                schema: r.info.schema,
                policy: r.info.policy,
                pagg_base: r.info.pagg,
                scope_cols: r.info.scope_cols.as_ptr(),
                nscope: r.info.nscope,
                rep: r.rep.as_mut_ptr(),
                cx: r.cx,
                wt,
                fill,
                idx_rows,
                fmt,
                aim: r.info.aim_rows,
                budget: bud,
                out,
                n_out,
            })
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
    unsafe {
        let mut e = SiftSegEntry::default();
        (sift_rs_colw_finish(o.w, &mut e))?;
        e.flags |= SIFT_SEG_SCOPE | if o.roots { SIFT_SEG_ROOTS } else { 0 };
        e.pad = o.scope as u32;
        o.out.push(e);
        host_result!(sift_cpg_wt_finish(o.wt))?;
        o.w = ptr::null_mut();
        host_mcxt_delete(o.pcx)
    }
}
fn sout_next_rs(
    arg: *mut c_void,
    w: *mut ColSegWriter,
    open: bool,
) -> Result<*mut ColSegWriter, SiftError> {
    unsafe {
        let o = &mut *arg.cast::<ScopeOutRs>();
        if w.is_null() {
            let pcx = create_context(o.cx, c"sift_col scope refill segment", false)?;
            o.pcx = pcx;
            (host_result!(sift_cpg_wt_begin(o.index, SIFT_WRITE_SHARED, &mut o.wt)))?;
            if let Some(last) = o.out.last() {
                sift_cpg_wt_expect(o.wt, last.bytes);
            }
            let nw = begin_colw_with_fill(crate::maint::merge::orch::BeginColwWithFillArgs {
                index: o.index,
                wt: o.wt,
                schema: o.info.schema,
                policy: o.info.policy,
                fmt: o.format,
                cx: o.pcx,
                budget: o.budget,
                fill: o.fill,
            })?;
            sift_colw_set_index_rows(nw, o.index_rows);
            (sift_rs_colw_set_preagg(nw, &o.pagg))?;
            sift_rs_colw_set_keyed(nw, o.info.aim_rows, o.cut.as_ptr(), o.ncut)?;
            o.w = nw;
        } else if sift_rs_maint_out_full(&mut *w, o.budget, 0, o.rows_done, o.live_rows, open) {
            o.rows_done += sift_colw_rows(&*w);
            sout_finish(o)?;
        }
        Ok(o.w)
    }
}
unsafe fn sr_members_tramp(
    sf: *mut c_void,
    s: c_int,
    b: *const SiftColBatchC,
    out: *mut *const i64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_scope_fill_members(sf.cast(), s, b, out, &mut *eb) }
}
pub(crate) fn scope_refill_rs(index: *mut HostRel, report: bool) -> Result<bool, SiftError> {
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
            for &e in opt_slice(segs, nsegs.max(0) as usize) {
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
                    crate::maint::merge::orch::SiftRsMaintScopeRefillPassArgs {
                        index,
                        cx,
                        ucx,
                        slice_cx,
                        schema: info.schema,
                        ents: ents.as_ptr(),
                        nents: ents.len() as c_int,
                        nscope: info.nscope,
                        sf,
                        fk_leaves: fk_l.as_ptr(),
                        scope_leaf: info.scope_leaf.as_ptr(),
                        scope_cols: info.scope_cols.as_ptr(),
                        sorters: sorters.as_ptr(),
                        is_sample,
                        budget: mb,
                        members_cb: sr_members_tramp,
                        peak_cb: Some(sift_colb_peak_note),
                        sample_next_cb: sr_sample_next,
                        counts_io: counts.as_mut_ptr(),
                        sampled_out: sampled_p,
                    },
                )
            };
            if sift_colsort_may_range(rows, skb / (ns as c_int)) {
                let mut entries = [0u64; SIFT_SCOPE_MAX];
                let mut sampled = 0u64;
                run_pass(true, &mut entries, &mut sampled)?;
                if sampled > 0 {
                    for s in 0..ns {
                        let est = ((entries[s] as f64) * (rows as f64) / (sampled as f64)) as u64;
                        sift_rs_colsort_sample_end(sorters[s].cast(), est)?;
                    }
                }
            }
            let mut count = [0u64; SIFT_SCOPE_MAX];
            run_pass(false, &mut count, ptr::null_mut())?;
            host_mcxt_delete(slice_cx)?;
            let ob = merge_writer_budget(1);
            #[cfg(feature = "testing")]
            let ob = {
                let skb_t = crate::build::SIFT_TEST_COL_SEGMENT_KB.load(Ordering::Relaxed);
                if skb_t > 0 {
                    (skb_t as usize) * 1024
                } else {
                    ob
                }
            };
            let roots = sift_rs_maint_segs_roots(
                opt_slice(ents.as_ptr(), (ents.len() as c_int) as usize),
                ents.len() as c_int,
            );
            let fmt = sift_col_format_minor.load(Ordering::Relaxed);
            let mut out_all = Vec::new();
            for s in 0..ns {
                let mcx = create_context(cx, c"sift_col scope refill merge", false)?;
                if count[s] == 0 {
                    sift_rs_colsort_end(sorters[s].cast())?;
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
                sift_rs_colsort_done(sorters[s].cast())?;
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
                let _ = colk_merge_rs(crate::order::merge::ColkMergeRsArgs {
                    w: ptr::null_mut(),
                    ent: ptr::null(),
                    seg: ptr::null(),
                    n: 0,
                    freeze: ptr::null(),
                    freeze_arg: ptr::null_mut(),
                    schema: info.schema,
                    leaf: o.cut.as_ptr(),
                    nleaf: o.ncut,
                    unit_rows: urows,
                    memory_kb: (mb / 1024) as u64,
                    cx: mcx,
                    cutfn: Some(sout_next_rs),
                    cutarg: (&raw mut o).cast(),
                    slice: 0,
                    nslices: 1,
                    unit_base: 0,
                    stream: ptr::null(),
                    win: ptr::null(),
                    sorted: sorters[s],
                    inputs: ptr::null_mut(),
                })?;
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
            sift_cpg_dir_free(all_snap.cast());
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
