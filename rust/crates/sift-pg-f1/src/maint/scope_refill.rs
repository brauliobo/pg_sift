use crate::abi::F1SchemaView;
use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::build::pg::choices_par::sift_colb_peak_note;
use crate::col::pg_prim::{
    sift_cpg_log_maint, sift_cpg_mcxt_current, sift_cpg_mem_budget, sift_cpg_wt_begin, sift_cpg_wt_expect,
    sift_cpg_wt_finish,
};
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowRefC, sift_cbatch_create};
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::core::rows::Columns;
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
use crate::order::UnitWriters;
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
use crate::store::ops::Directory;
use crate::table::col::api::SiftColSchema;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
use sift_pg_sys::pg::GetCurrentTimestamp;
pub(super) struct ScopeRunRs<'a> {
    index: &'a HostRel,
    sf: PgRef<'a, c_void>,
    info: MergeRelInfoC<'a>,
    cx: PgMemCtx<'a>,
    slice: PgMemCtx<'a>,
    rep: Vec<NonNull<SiftColBatchC>>,
}
pub(super) fn sift_rs_maint_scope_run_begin<'a>(
    index: &'a HostRel,
    sf: PgRef<'a, c_void>,
    parent: &'a HostMemCtx,
) -> Result<ScopeRunRs<'a>, SiftError> {
    let info = sift_cpg_mrg_rel_info(index, parent)?;
    let schema = info.schema.ok_or_else(|| SiftError::invalid("missing scope run schema"))?;
    let cx = PgMemCtx::growing(parent, c"sift_col scope run")?;
    let slice = PgMemCtx::growing(parent, c"sift_col scope run slice")?;
    let mut rep = Vec::with_capacity(info.nscope as usize);
    for _ in 0..info.nscope {
        let b = unsafe { &mut *sift_cbatch_create(cx.mcxt().as_ptr(), schema) };
        b.keyed = true;
        b.unsorted = true;
        rep.push(NonNull::from(b));
    }
    Ok(ScopeRunRs { index, sf, info, cx, slice, rep })
}
pub(super) fn sift_rs_maint_scope_run_batch(r: &mut ScopeRunRs<'_>, b: &SiftColBatchC) -> Result<(), SiftError> {
    unsafe {
        r.slice.reset()?;
        let (mut row, mut key, mut cap) = (ptr::null_mut(), ptr::null_mut(), 0);
        for (s, rep) in r.rep.iter().enumerate() {
            let st = ScopeFillState::borrow_mut(&mut *r.sf.as_ptr().cast());
            let fk = sift_rs_scope_fill_members(st, s as i32, b)?.as_ptr();
            let fkl = sift_scope_fill_fk_leaf(st, s as i32) as usize;
            let nulls = (*b.col.add(fkl)).nulls.words(b.nrows);
            let mut n = 0;
            {
                let _current = PgMcxtGuard::switch(r.slice.mcxt().as_ptr());
                sift_rs_scope_fill_expand(crate::scope::fill_expand::SiftRsScopeFillExpandArgs {
                    st,
                    scope: s as i32,
                    fk,
                    nulls,
                    nrows: b.nrows,
                    row_out: &mut row,
                    key_out: &mut key,
                    cap_io: &mut cap,
                    out_n: &mut n,
                })?;
            }
            for (&row, &key) in opt_slice(row, n as usize).iter().zip(opt_slice(key, n as usize)) {
                let rr = SiftColRowRefC { b, row };
                host_result!(sift_rs_cbatch_add_scoped_rows(
                    rep.as_ptr(),
                    &rr,
                    size_of::<SiftColRowRefC>(),
                    1,
                    r.info.scope_leaf[s],
                    key,
                    r.info.scope_cols[s].as_ptr()
                ))?;
            }
        }
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub(super) fn sift_rs_maint_scope_run_write_wrap(
    r: ScopeRunRs<'_>,
    wt: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    fill: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    idx_rows: u64,
    fmt: c_int,
    out: &mut [SiftSegEntry],
) -> Result<c_int, SiftError> {
    unsafe {
        let ns = r.info.nscope.max(0) as usize;
        let schema = r.info.schema.ok_or_else(|| SiftError::invalid("missing scope run schema"))?;
        let bud = sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 2);
        maint_scope_run_write(
            &ScopeRunWriteSpec {
                index: r.index,
                r: r.info.router()?,
                schema,
                policy: r.info.policy,
                pagg_base: r.info.aggregates()?,
                scope_cols: &r.info.scope_cols[..ns],
                cx: r.cx.mcxt(),
                wt,
                fill,
                idx_rows,
                fmt,
                aim: r.info.aim_rows,
                budget: bud,
            },
            r.rep.iter().map(|b| b.as_ref()),
            out,
        )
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
    fill: Option<PgRef<'a, c_void>>,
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
            sift_rs_colw_finish(self.w.ok_or_else(|| SiftError::invariant("missing scope writer"))?.as_mut(), &mut e)?;
            e.flags |= SIFT_SEG_SCOPE | if self.roots { SIFT_SEG_ROOTS } else { 0 };
            e.pad = self.scope as u32;
            self.out.push(e);
            if let Some(wt) = self.wt {
                host_result!(sift_cpg_wt_finish(wt.as_ptr()))?;
            }
            self.w = None;
            self.wt = None;
            self.pcx = None;
            Ok(())
        }
    }
}
impl UnitWriters for ScopeOutRs<'_> {
    fn next_writer(&mut self, open: bool) -> Result<&mut ColSegWriter, SiftError> {
        unsafe {
            if let Some(mut wp) = self.w {
                let wr = wp.as_mut();
                if maint_out_full(wr, self.budget, 0, self.rows_done, self.live_rows, open) {
                    self.rows_done += sift_colw_rows(wr);
                    self.finish()?;
                }
            }
            if self.w.is_none() {
                let pcx = crate::common::allocset_create(Some(self.cx), c"sift_col scope refill segment")?.into_raw();
                self.pcx = PgMemCtx::from_owned(pcx);
                let mut wt = ptr::null_mut();
                host_result!(sift_cpg_wt_begin(self.index, SIFT_WRITE_SHARED, &mut wt))?;
                self.wt = NonNull::new(wt);
                if let Some(last) = self.out.last() {
                    sift_cpg_wt_expect(wt, last.bytes);
                }
                let nw = begin_colw_with_fill(
                    self.index,
                    sift_pg_base::pg::borrow::PgRef::from_raw(wt),
                    self.schema,
                    self.info.policy,
                    self.format,
                    &*pcx,
                    self.budget,
                    self.fill,
                )?;
                sift_colw_set_index_rows(nw, self.index_rows);
                sift_rs_colw_set_preagg(nw, &self.pagg)?;
                sift_rs_colw_set_keyed(nw, self.info.aim_rows, &self.cut[..(self.ncut).max(0) as usize])?;
                self.w = NonNull::new(nw);
            }
            self.w.map(|mut w| w.as_mut()).ok_or_else(|| SiftError::invariant("no segment writer"))
        }
    }
}
pub(crate) fn scope_refill_ref(index: &HostRel, report: bool) -> Result<bool, SiftError> {
    unsafe {
        let caller = sift_cpg_mcxt_current();
        let cx_raw = crate::common::allocset_create(caller.as_ref(), c"sift_col scope refill")?.into_raw();
        let cx_guard = PgMemCtx::from_owned(cx_raw);
        let cx_ref = &*cx_raw;
        let res = {
            let _old_mcxt = PgMcxtGuard::switch(cx_raw);
            (|| -> Result<bool, SiftError> {
                let info = sift_cpg_mrg_rel_info(index, sift_pg_base::pg::context(cx_raw))?;
                let schema = info.schema.ok_or_else(|| SiftError::invalid("missing scope refill schema"))?;
                let dir = Directory::read(index)?;
                let (mut ents, mut scopes, mut egen, mut rows) = (Vec::new(), Vec::new(), Vec::new(), 0u64);
                for &e in dir.columns() {
                    if (e.flags & SIFT_SEG_SCOPE) != 0 {
                        scopes.push(e);
                    } else if e.kind == SIFT_SEG_IMMUTABLE {
                        egen.push(e.seg_gen);
                        rows += e.ndocs;
                        ents.push(e);
                    }
                }
                drop(dir);
                if ents.is_empty() {
                    return Ok(false);
                }
                let start = GetCurrentTimestamp();
                let (fill, sf) = crate::maint::merge::hooks::maint_scope_fill_begin_rs(index, &*cx_raw, rows)?;
                let sf = sf.ok_or_else(|| SiftError::invariant("missing scope fill"))?;
                let slice_raw =
                    crate::common::allocset_create(cx_raw.as_ref(), c"sift_col scope run slice")?.into_raw();
                let slice_guard = PgMemCtx::from_owned(slice_raw);
                let mb = sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 1);
                let skb = (mb / 2 / 1024) as c_int;
                let ns = info.nscope.max(0) as usize;
                let mut sorters = Vec::with_capacity(ns);
                let columns = Columns::of(schema);
                let mut fk_l = [0 as c_int; SIFT_SCOPE_MAX];
                for s in 0..ns {
                    let mut cut = [0 as c_int; SIFT_COL_CUT_MAX];
                    let ncut = crate::scope::fill::sift_scope_cut(&*info.router()?.as_ptr().cast(), s as i32, &mut cut);
                    sorters.push(MergeSorter::new(cx_ref, columns, &cut[..ncut as usize], skb / (ns as c_int))?);
                    fk_l[s] = sift_scope_fill_fk_leaf(ScopeFillState::borrow(&*sf.as_ptr().cast()), s as c_int);
                }
                let run_pass =
                    |sorters: &mut [MergeSorter<'_>], is_sample: bool, counts: &mut [u64]| -> Result<u64, SiftError> {
                        maint_scope_refill_pass(
                            &ScopeRefillPassSpec {
                                index,
                                cx: cx_ref,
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
                    let mcx_raw =
                        crate::common::allocset_create(cx_raw.as_ref(), c"sift_col scope refill merge")?.into_raw();
                    let mcx_guard = PgMemCtx::from_owned(mcx_raw);
                    if count[s] == 0 {
                        drop(mcx_guard);
                        continue;
                    }
                    let mut pagg = *info.aggregates()?;
                    pagg.lean = true;
                    sift_cpagg_spec_keep(&mut pagg, Some(F1SchemaView::from_ref(schema)), info.scope_cols[s]);
                    let mut cut = [0 as c_int; SIFT_COL_CUT_MAX];
                    let ncut = crate::scope::fill::sift_scope_cut(&*info.router()?.as_ptr().cast(), s as i32, &mut cut);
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
                    let (cut, ncut) = (o.cut, o.ncut);
                    let _ = colk_merge_rs(
                        crate::order::UnitSink::Cut(&mut o),
                        &[],
                        None,
                        &*schema,
                        &cut[..ncut as usize],
                        urows,
                        (mb / 1024) as u64,
                        &*mcx_raw,
                        0,
                        1,
                        0,
                        &[],
                        None,
                        Some(sorter),
                        None,
                    )?;
                    if o.w.is_some() {
                        o.finish()?;
                    }
                    out_all.extend_from_slice(&o.out);
                    drop(mcx_guard);
                }
                if report {
                    let eb_sum: u64 = ents.iter().map(|e| e.bytes).sum();
                    if info.r.is_some() {
                        for (s, &cnt) in count.iter().enumerate().take(ns) {
                            let ab: u64 = out_all.iter().filter(|e| e.pad == s as u32).map(|e| e.bytes).sum();
                            crate::build::pg::spill::sift_r3_ch_scope_report(index, s as c_int, rows, cnt, eb_sum, ab)?;
                        }
                    }
                }
                {
                    let sf_ref = sf;
                    crate::maint::merge::hooks::update_scope(index, sf_ref, fill, &scopes, &out_all, &egen)?;
                }
                let all = Directory::read(index)?;
                let relid = index.oid();
                let wkb = (mb / 1024) as c_int;
                for s in 0..ns {
                    let fam: Vec<SiftSegEntry> = all
                        .columns()
                        .iter()
                        .copied()
                        .filter(|e| (e.flags & SIFT_SEG_SCOPE) != 0 && e.pad == s as u32)
                        .collect();
                    sift_rs_maint_segs_settle(relid, wkb, &fam);
                }
                host_result!(sift_cpg_log_maint(
                    index,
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
