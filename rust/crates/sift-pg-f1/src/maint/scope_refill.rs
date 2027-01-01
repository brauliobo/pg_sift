use crate::abi::F1SchemaView;
use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::build::pg::choices_par::sift_colb_peak_note;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_log_maint, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_mem_budget, sift_cpg_now_ts, sift_cpg_wt_begin, sift_cpg_wt_expect, sift_cpg_wt_finish,
};
use crate::common::host_out;
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowRefC, sift_cbatch_create};
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::core::rows::Columns;
use crate::guard::run_ffi;
use crate::leaf::helpers::create_context;
use crate::maint::merge::exec::{
    MergeRelInfoC, SIFT_BUDGET_MAINT_MEM, SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX, SIFT_SEG_ROOTS, SIFT_SEG_SCOPE,
    SIFT_WRITE_SHARED, merge_writer_budget, sift_cpg_mrg_rel_info,
};
use crate::maint::merge::orch::{
    ScopeRefillPassSpec, ScopeRunWriteSpec, begin_colw_with_fill, maint_out_full, maint_scope_refill_pass,
    maint_scope_run_write,
};
use crate::maint::pick::sift_rs_maint_segs_settle;
use crate::maint::sift_rs_maint_segs_roots;
use crate::order::merge::colk_merge_rs;
use crate::order::sort::{MergeSorter, may_need_ranges};
use crate::pagg::build::sift_cpagg_spec_keep;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::scope::fill::ScopeFillState;
use crate::scope::fill::{sift_rs_scope_fill_members, sift_scope_fill_fk_leaf};
use crate::scope::fill_expand::sift_rs_scope_fill_expand;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{ColSegWriter, sift_colw_rows, sift_colw_set_index_rows};
use crate::seg_write::{sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use crate::table::col::api::SiftColSchema;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
fn sr_sample_next(at: u64, stride: u32) -> u64 {
    at.wrapping_add(1).wrapping_add(sift_abi::hash::fmix64(at) % (2u64 * u64::from(stride) - 1))
}
#[allow(missing_debug_implementations)]
pub struct ScopeRunRs<'a> {
    index: NonNull<HostRel>,
    sf: *mut c_void,
    info: MergeRelInfoC<'a>,
    _cx: Option<PgMemCtx<'static>>,
    cx_raw: *mut HostMemCtx,
    _slice: Option<PgMemCtx<'static>>,
    slice_raw: *mut HostMemCtx,
    rep: [*mut SiftColBatchC; SIFT_SCOPE_MAX],
    members: [*const i64; SIFT_SCOPE_MAX],
    row: *mut u32,
    key: *mut i64,
    cap: u32,
}
pub unsafe fn sift_rs_maint_scope_run_begin(
    index: *mut HostRel,
    sf: *mut c_void,
    parent: &HostMemCtx,
    out: &mut *mut c_void,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(eb, || {
            let idx = NonNull::new(index).ok_or_else(|| SiftError::invalid("null index"))?;
            let info = sift_cpg_mrg_rel_info(&*index, parent)?;
            let schema = info.schema.ok_or_else(|| SiftError::invalid("missing scope run schema"))?;
            let (mut cx_raw, mut slice_raw) = (ptr::null_mut(), ptr::null_mut());
            host_result!(sift_cpg_mcxt_create(parent.as_ptr(), c"sift_col scope run".as_ptr(), false, &mut cx_raw))?;
            let cx = PgMemCtx::from_owned(cx_raw);
            host_result!(sift_cpg_mcxt_create(
                parent.as_ptr(),
                c"sift_col scope run slice".as_ptr(),
                false,
                &mut slice_raw
            ))?;
            let slice = PgMemCtx::from_owned(slice_raw);
            let mut rep = [ptr::null_mut(); SIFT_SCOPE_MAX];
            for slot in rep.iter_mut().take(info.nscope.max(0) as usize) {
                let b = sift_cbatch_create(cx_raw, schema);
                (*b).keyed = true;
                (*b).unsorted = true;
                *slot = b;
            }
            let b = Box::new(ScopeRunRs {
                index: idx,
                sf,
                info,
                _cx: cx,
                cx_raw,
                _slice: slice,
                slice_raw,
                rep,
                members: [ptr::null(); SIFT_SCOPE_MAX],
                row: ptr::null_mut(),
                key: ptr::null_mut(),
                cap: 0,
            });
            *out = Box::into_raw(b).cast();
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_maint_scope_run_end(run_p: *mut ScopeRunRs<'_>, eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(eb, || {
            sift_pg_base::guard::drop_raw_box(run_p);
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_maint_scope_run_batch(
    run_p: *mut ScopeRunRs<'_>,
    b: *const SiftColBatchC,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(eb, || {
            let r = &mut *run_p;
            for s in 0..(r.info.nscope.max(0) as usize) {
                r.members[s] = host_out(ptr::null(), |output, err| {
                    sift_rs_scope_fill_members(
                        ScopeFillState::borrow_mut(&mut *r.sf.cast()),
                        s as c_int,
                        &*b,
                        &mut *output,
                        err,
                    )
                })?;
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_maint_scope_run_add(
    run_p: *mut ScopeRunRs<'_>,
    b: *const SiftColBatchC,
    from: u32,
    to: u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(eb, || {
            let r = &mut *run_p;
            for s in 0..(r.info.nscope.max(0) as usize) {
                let fkl = sift_scope_fill_fk_leaf(ScopeFillState::borrow(&*r.sf.cast()), s as c_int) as usize;
                let fk = &*(*b).col.add(fkl);
                let nulls = if fk.nulls.is_null() { ptr::null() } else { fk.nulls.add((from / 64) as usize) };
                let mut n = 0u32;
                {
                    let _old_mcxt = PgMcxtGuard::switch(r.slice_raw);
                    sift_rs_scope_fill_expand(crate::scope::fill_expand::SiftRsScopeFillExpandArgs {
                        st: ScopeFillState::borrow_mut(&mut *r.sf.cast()),
                        scope: s as c_int,
                        fk: r.members[s].add(from as usize),
                        nulls,
                        nrows: to - from,
                        row_out: &mut r.row,
                        key_out: &mut r.key,
                        cap_io: &mut r.cap,
                        out_n: &mut n,
                    })?;
                }
                let rows_sl = opt_slice(r.row, n as usize);
                let keys_sl = opt_slice(r.key, n as usize);
                for (&row_off, &kv) in rows_sl.iter().zip(keys_sl) {
                    let rref = SiftColRowRefC { b, row: from + row_off };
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
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_maint_scope_run_write_wrap(
    run_p: *mut ScopeRunRs<'_>,
    wt: *mut c_void,
    fill: *mut c_void,
    idx_rows: u64,
    fmt: c_int,
    out: *mut SiftSegEntry,
    n_out: &mut c_int,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(eb, || {
            let r = &mut *run_p;
            let ns = r.info.nscope.max(0) as usize;
            let bud = sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 2);
            let schema = r.info.schema.ok_or_else(|| SiftError::invalid("missing scope run schema"))?;
            *n_out = maint_scope_run_write(
                &ScopeRunWriteSpec {
                    index: r.index.as_ref(),
                    r: r.info.r,
                    schema,
                    policy: r.info.policy,
                    pagg_base: &*r.info.pagg,
                    scope_cols: &r.info.scope_cols[..ns],
                    cx: &*r.cx_raw,
                    wt,
                    fill,
                    idx_rows,
                    fmt,
                    aim: r.info.aim_rows,
                    budget: bud,
                },
                &mut r.rep[..ns],
                out,
            )?;
            Ok(())
        })
    }
}
struct ScopeOutRs<'a> {
    index: &'a HostRel,
    info: MergeRelInfoC<'a>,
    schema: &'a SiftColSchema,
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
    wt: Option<NonNull<c_void>>,
    w: Option<NonNull<ColSegWriter>>,
    cx: &'a HostMemCtx,
    pcx: Option<PgMemCtx<'a>>,
    out: Vec<SiftSegEntry>,
}
impl ScopeOutRs<'_> {
    fn finish(&mut self) -> Result<(), SiftError> {
        unsafe {
            let mut e = SiftSegEntry::default();
            sift_rs_colw_finish(self.w.map_or(ptr::null_mut(), NonNull::as_ptr), &mut e)?;
            e.flags |= SIFT_SEG_SCOPE | if self.roots { SIFT_SEG_ROOTS } else { 0 };
            e.pad = self.scope as u32;
            self.out.push(e);
            host_result!(sift_cpg_wt_finish(self.wt.map_or(ptr::null_mut(), NonNull::as_ptr)))?;
            self.w = None;
            self.wt = None;
            self.pcx = None;
            Ok(())
        }
    }
    fn next_writer(&mut self, w: Option<NonNull<ColSegWriter>>, open: bool) -> Result<*mut ColSegWriter, SiftError> {
        unsafe {
            if let Some(mut wp) = w {
                let wr = wp.as_mut();
                if maint_out_full(wr, self.budget, 0, self.rows_done, self.live_rows, open) {
                    self.rows_done += sift_colw_rows(wr);
                    self.finish()?;
                }
            } else {
                let pcx = create_context(self.cx.as_ptr(), c"sift_col scope refill segment", false)?;
                self.pcx = PgMemCtx::from_owned(pcx);
                let mut wt = ptr::null_mut();
                host_result!(sift_cpg_wt_begin(self.index.as_ptr(), SIFT_WRITE_SHARED, &mut wt))?;
                self.wt = NonNull::new(wt);
                if let Some(last) = self.out.last() {
                    sift_cpg_wt_expect(wt, last.bytes);
                }
                let nw = begin_colw_with_fill(
                    self.index,
                    wt,
                    self.schema,
                    self.info.policy,
                    self.format,
                    sift_pg_base::pg::context(pcx),
                    self.budget,
                    self.fill,
                )?;
                sift_colw_set_index_rows(nw, self.index_rows);
                sift_rs_colw_set_preagg(nw, &self.pagg)?;
                sift_rs_colw_set_keyed(nw, self.info.aim_rows, self.cut.as_ptr(), self.ncut)?;
                self.w = NonNull::new(nw);
            }
            Ok(self.w.map_or(ptr::null_mut(), NonNull::as_ptr))
        }
    }
}
fn sout_next_rs(arg: *mut c_void, w: *mut ColSegWriter, open: bool) -> Result<*mut ColSegWriter, SiftError> {
    let o = unsafe { &mut *arg.cast::<ScopeOutRs<'_>>() };
    o.next_writer(NonNull::new(w), open)
}
unsafe fn sr_members_tramp(
    sf: *mut c_void,
    s: c_int,
    b: *const SiftColBatchC,
    out: *mut *const i64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_scope_fill_members(ScopeFillState::borrow_mut(&mut *sf.cast()), s, &*b, &mut *out, &mut *eb) }
}
pub(crate) fn scope_refill_ref(index: &HostRel, report: bool) -> Result<bool, SiftError> {
    unsafe {
        let index_p = index.as_ptr();
        let caller = sift_cpg_mcxt_current();
        let cx_raw = create_context(caller, c"sift_col scope refill", false)?;
        let cx_guard = PgMemCtx::from_owned(cx_raw);
        let cx_ref = &*cx_raw;
        let res = {
            let _old_mcxt = PgMcxtGuard::switch(cx_raw);
            (|| -> Result<bool, SiftError> {
                let info = sift_cpg_mrg_rel_info(index, sift_pg_base::pg::context(cx_raw))?;
                let schema = info.schema.ok_or_else(|| SiftError::invalid("missing scope refill schema"))?;
                let ucx_raw = create_context(cx_raw, c"sift_col scope refill unit", false)?;
                let (_snap, segs, nsegs, _ver, _meta) = host_out(
                    (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut()),
                    |(snap, segs, nsegs, ver, meta), eb| sift_cpg_dir_read(index_p, snap, segs, nsegs, ver, meta, eb),
                )?;
                let (mut ents, mut scopes, mut egen, mut rows) = (Vec::new(), Vec::new(), Vec::new(), 0u64);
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
                let (fill, sf) = crate::maint::merge::hooks::maint_scope_fill_begin_rs(
                    index,
                    sift_pg_base::pg::context(cx_raw),
                    rows,
                )?;
                let slice_raw = create_context(cx_raw, c"sift_col scope run slice", false)?;
                let slice_guard = PgMemCtx::from_owned(slice_raw);
                let mb = sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 1);
                let skb = (mb / 2 / 1024) as c_int;
                let ns = info.nscope.max(0) as usize;
                let mut sorters = Vec::with_capacity(ns);
                let columns = Columns::of(schema);
                let mut fk_l = [0 as c_int; SIFT_SCOPE_MAX];
                for s in 0..ns {
                    let mut cut = [0 as c_int; SIFT_COL_CUT_MAX];
                    let ncut = crate::scope::fill::sift_scope_cut(info.r.cast_mut(), s as i32, cut.as_mut_ptr());
                    sorters.push(MergeSorter::new(cx_ref, columns, &cut[..ncut as usize], skb / (ns as c_int))?);
                    fk_l[s] = sift_scope_fill_fk_leaf(ScopeFillState::borrow(&*sf.cast()), s as c_int);
                }
                let run_pass =
                    |sorters: &mut [MergeSorter<'_>], is_sample: bool, counts: &mut [u64]| -> Result<u64, SiftError> {
                        maint_scope_refill_pass(
                            &ScopeRefillPassSpec {
                                index,
                                cx: cx_ref,
                                ucx: &*ucx_raw,
                                slice_cx: &*slice_raw,
                                schema,
                                ents: &ents,
                                sf,
                                fk_leaves: &fk_l[..ns],
                                scope_leaf: &info.scope_leaf[..ns],
                                scope_cols: &info.scope_cols[..ns],
                                is_sample,
                                budget: mb,
                            },
                            sorters,
                            sr_members_tramp,
                            Some(sift_colb_peak_note),
                            sr_sample_next,
                            counts,
                        )
                    };
                if may_need_ranges(rows, skb / (ns as c_int)) {
                    let mut entries = [0u64; SIFT_SCOPE_MAX];
                    let sampled = run_pass(&mut sorters, true, &mut entries[..ns])?;
                    if sampled > 0 {
                        for s in 0..ns {
                            let est = ((entries[s] as f64) * (rows as f64) / (sampled as f64)) as u64;
                            sorters[s].sample_end(est)?;
                        }
                    }
                }
                let mut count = [0u64; SIFT_SCOPE_MAX];
                let _ = run_pass(&mut sorters, false, &mut count[..ns])?;
                drop(slice_guard);
                let ob = merge_writer_budget(1);
                #[cfg(feature = "testing")]
                let ob = {
                    let skb_t = crate::build::SIFT_TEST_COL_SEGMENT_KB.load(Ordering::Relaxed);
                    if skb_t > 0 { (skb_t as usize) * 1024 } else { ob }
                };
                let roots = sift_rs_maint_segs_roots(&ents, ents.len() as c_int);
                let fmt = sift_col_format_minor.load(Ordering::Relaxed);
                let mut out_all = Vec::new();
                for (s, mut sorter) in sorters.into_iter().enumerate() {
                    let mcx_raw = create_context(cx_raw, c"sift_col scope refill merge", false)?;
                    let mcx_guard = PgMemCtx::from_owned(mcx_raw);
                    if count[s] == 0 {
                        drop(mcx_guard);
                        continue;
                    }
                    let mut pagg = *info.pagg;
                    pagg.lean = true;
                    sift_cpagg_spec_keep(&mut pagg, F1SchemaView::from_ptr(schema), info.scope_cols[s]);
                    let mut cut = [0 as c_int; SIFT_COL_CUT_MAX];
                    let ncut = crate::scope::fill::sift_scope_cut(info.r.cast_mut(), s as i32, cut.as_mut_ptr());
                    sorter.done()?;
                    sift_colb_peak_note();
                    let mut o = ScopeOutRs {
                        index,
                        info,
                        schema,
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
                        wt: None,
                        w: None,
                        cx: &*mcx_raw,
                        pcx: None,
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
                        schema,
                        o.cut.as_ptr(),
                        o.ncut,
                        urows,
                        (mb / 1024) as u64,
                        &*mcx_raw,
                        Some(sout_next_rs),
                        (&raw mut o).cast(),
                        0,
                        1,
                        0,
                        ptr::null(),
                        ptr::null(),
                        Some(sorter),
                        ptr::null_mut(),
                    )?;
                    if o.w.is_some() {
                        o.finish()?;
                    }
                    out_all.extend_from_slice(&o.out);
                    drop(mcx_guard);
                }
                if report {
                    let eb_sum: u64 = ents.iter().map(|e| e.bytes).sum();
                    for (s, &cnt) in count.iter().enumerate().take(ns) {
                        let ab: u64 = out_all.iter().filter(|e| e.pad == s as u32).map(|e| e.bytes).sum();
                        crate::maint::merge::hooks::report_scope(
                            index,
                            info.r.cast_mut(),
                            s as c_int,
                            rows,
                            cnt,
                            eb_sum,
                            ab,
                        )?;
                    }
                }
                crate::maint::merge::hooks::update_scope(
                    index,
                    sf,
                    fill,
                    scopes.as_mut_ptr(),
                    scopes.len() as c_int,
                    out_all.as_ptr(),
                    out_all.len() as c_int,
                    egen.as_ptr(),
                    egen.len() as c_int,
                )?;
                let (mut all_snap, mut all_segs) = (ptr::null_mut(), ptr::null_mut());
                let all_n: c_int = host_out(0, |output, eb| {
                    sift_cpg_dir_read(
                        index_p,
                        &mut all_snap,
                        &mut all_segs,
                        output,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        eb,
                    )
                })?;
                let relid = (*index_p).oid();
                let wkb = (mb / 1024) as c_int;
                let all_sl = opt_slice(all_segs, all_n.max(0) as usize);
                for s in 0..ns {
                    let fam: Vec<SiftSegEntry> = all_sl
                        .iter()
                        .copied()
                        .filter(|e| (e.flags & SIFT_SEG_SCOPE) != 0 && e.pad == s as u32)
                        .collect();
                    sift_rs_maint_segs_settle(relid, wkb, fam.as_ptr(), fam.len() as c_int);
                }
                sift_cpg_dir_free(all_snap.cast());
                host_result!(sift_cpg_log_maint(
                    index_p,
                    c"refilled the scope segments of".as_ptr(),
                    start,
                    rows as i64,
                    0
                ))?;
                Ok(true)
            })()
        };
        drop(cx_guard);
        res
    }
}
pub unsafe fn sift_rs_maint_scope_refill(
    index: &HostRel,
    report: bool,
    out_did: &mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(eb, || {
            *out_did = scope_refill_ref(&*index.as_ptr(), report)?;
            Ok(())
        })
    }
}
