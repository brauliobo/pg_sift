use crate::abi::pg_leaves::c_try;
use crate::abi::spec::{CSiftAggExplainStats, CSiftAggScanStats, CSiftAggSpec};
use crate::abi::vec::CSiftBatchSel;
use crate::common::{pg_list_len, pg_run, pg_run_void};
use crate::group::summary::{
    sift_agg_group_budget, sift_agg_group_bytes, sift_agg_group_mode, sift_agg_group_spill_parts,
    sift_agg_group_spill_stats,
};
use crate::host::{
    sift_agg_explain_index, sift_agg_explain_parallel_strategy, sift_agg_star_found_stats, sift_agg_star_metrics,
    sift_rs_build_batch_sel_mask,
};
use crate::pipe::exec::{pipe_new_inner, pipe_run_inner};
use crate::scan::direct::{
    ScanVectors, batch_cols_err, load_scan_vectors, next_column_batch, open_scan_batch_quals, open_scan_close,
    open_scan_filter, open_scan_inputs, open_scan_source,
};
use crate::scan::open::sift_rs_open_scan_bind_slots;
use crate::scan::stats::{sift_agg_explain_scan_stats, sift_rs_explain_merge_budget};
use crate::topn::rows::CSiftAggRows;
use crate::topn::topk_run::sift_agg_topk_run_dropped;
use crate::win::partsort::CSiftAggBatch;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::handles::{AggGenAgg, SiftAggState};
use sift_abi::{HostRel, PgExplainState, SiftErrBuf, SiftStatus};
use sift_col_am::osa::{osa_accum_fused_cached, osa_round_cached};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_AGG_MAX_COLS;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::explain::Explain;
use sift_pg_base::sys::pg::Aggref;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::cpu_api::sift_simd_level_name;
use sift_pg_sys::pg::get_rel_name;
sift_pg_base::pg_status! {
    fn sift_osa_sample(arr: bool, frac: f64, n: i32, zeros: i32, lo: f64, hi: f64, out: *mut f64);
    fn sift_osa_accum(out: *mut f64);
}
crate::pg_safe_fns! {
    pub osa_round_pair(array: bool) -> (bool, bool) => {
    pg_run((false, false), || {
        let flags = osa_round_cached(array, |arr, frac, n, zeros, lo, hi| {
            let out = sift_pg_base::guard::host_out(0.0, |out, err| {
                sift_osa_sample(arr, frac, n, zeros, lo, hi, out, err)
            })?;
            Ok(out)
        })?;
        Ok((flags.prop, flags.lerp))
    })
};
    pub osa_accum_fused_val() -> bool => {
    pg_run(false, || {
        osa_accum_fused_cached(|| {
            let out = sift_pg_base::guard::host_out(0.0, |out, err| { sift_osa_accum(out, err) })?;
            Ok(out)
        })
    })
};
}
unsafe extern "C" {
    fn sift_ordered_eligible(agg: *const Aggref) -> bool;
    fn sift_ordered_hypothetical(agg: *const AggGenAgg) -> bool;
    fn sift_active_simd() -> c_int;
    fn sift_explain_snapshot(node: *mut SiftAggState, es: *mut PgExplainState, snap: *mut ExplainStateSnap);
    fn sift_explain_member(
        sp: *const CSiftAggSpec,
        desc: *mut sift_abi::PgTupleDesc,
        index: c_int,
        name: *mut *const c_char,
        path: *mut *mut PgList,
        ty: *mut *const c_char,
    );
    fn sift_explain_attribute(desc: *mut sift_abi::PgTupleDesc, index: c_int) -> *const c_char;
    fn sift_explain_sources(node: *mut SiftAggState, es: *mut PgExplainState);
    fn sift_explain_aggregates(node: *mut SiftAggState, ancestors: *mut PgList, es: *mut PgExplainState);
    fn sift_explain_group_stats(node: *mut SiftAggState, es: *mut PgExplainState, spills: u64);
    fn sift_explain_devices(
        node: *mut SiftAggState,
        es: *mut PgExplainState,
        found: *const sift_abi::handles::SiftAggFoundStats,
    );
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ExplainStateSnap {
    pub spec: *const CSiftAggSpec,
    pub stats: *const CSiftAggScanStats,
    pub fallback: *mut sift_pg_base::sys::pg::PlanState,
    pub par: *mut c_void,
    pub rows: *mut c_void,
    pub topk: *mut c_void,
    pub group: *mut c_void,
    pub order: *mut c_void,
    pub star: *mut c_void,
    pub exec_budget_total: u64,
    pub exec_budget_peak: u64,
    pub exec_budget_comp_peak: *const u64,
    pub src0_desc: *mut sift_abi::PgTupleDesc,
    pub src0_spec: *const CSiftAggSpec,
    pub nsources: c_int,
    pub eflags: c_int,
    pub star_passes: u32,
    pub star_shared: u32,
    pub star_multipass: bool,
    pub analyze: bool,
    pub verbose: bool,
    pub par_ran: bool,
    pub par_heap_reread_rows: u64,
    pub par_topk_dropped: u64,
}
crate::pg_safe_fns! {
    explain_doc_reads_inner(
    sp: &CSiftAggSpec,
    desc: Option<PgRef<'_, sift_abi::PgTupleDesc>>,
    es: &PgExplainState,
) -> Result<(), SiftError> => {
        let mut expansion: Vec<std::ffi::CString> = Vec::new();
        if let Some(ext) = sp.ext.as_ref() {
            if ext.unnest && !ext.row_tests {
                let name = match ext.elem.r#fn {
                    0 => "unnest",
                    1 => "jsonb_to_recordset",
                    3 => "jsonb_array_elements_text",
                    4 => "jsonb_object_keys",
                    6 => "jsonb_array_elements",
                    7 => "jsonb_each",
                    8 => "jsonb_each_text",
                    _ => {
                        return Err(SiftError::invariant("invalid lateral expansion"));
                    }
                };
                let prefix = if ext.elem.left { "Left lateral" } else { "Lateral" };
                expansion.push(sift_pg_base::cstr::cstring_lossy(format!("{prefix} {name}")));
            }
            if ext.series.lo > 0 {
                expansion.push(if ext.series.left {
                    c"Left lateral generate_series".to_owned()
                } else {
                    c"Lateral generate_series".to_owned()
                });
            }
        }
        if !expansion.is_empty() {
            es.list(c"Expansion", &expansion)?;
        }
        let desc_p = desc.map_or(ptr::null_mut(), PgRef::as_ptr);
        if !sp.jmembers.is_null() {
            let nm = pg_list_len(sp.jmembers.cast())?;
            if nm > 0 {
                let mut buf = String::new();
                for m in 1..=nm {
                    let (mut name, mut path, mut ty) = (ptr::null(), ptr::null_mut(), ptr::null());
                    c_try(|| sift_explain_member(sp, desc_p, m as i32, &mut name, &mut path, &mut ty))?;
                    if m > 1 {
                        buf.push_str(", ");
                    }
                    let att = sift_pg_base::guard::cstr_or_empty(name);
                    buf.push_str(att);
                    for elem in crate::abi::pg_leaves::list_iter_ptr::<u8>(path.cast()) {
                        let ks =
                            sift_pg_base::guard::cstr_or_empty((*elem.cast::<sift_pg_base::sys::pg::String>()).sval);
                        buf.push_str("['");
                        buf.push_str(ks);
                        buf.push_str("']");
                    }
                    let ty = sift_pg_base::guard::cstr_or_empty(ty);
                    buf.push(' ');
                    buf.push_str(ty);
                }
                es.words(c"JSONB Fields Read", &buf)?;
            }
        }
        if let Some(ext) = sp.ext.as_ref()
            && ext.unnest
            && ext.elem.vread != 0
        {
            let att =
                sift_pg_base::guard::cstr_or_empty(sift_explain_attribute(desc_p, c_int::from(ext.elem.attno) - 1));
            es.words(c"Expanded Value Source", &format!("{att}.*.value"))?;
        }
        Ok(())
    };
}
fn explain_parts_inner(sp: &CSiftAggSpec, es: &PgExplainState) -> Result<(), SiftError> {
    if sp.parts.is_empty() {
        return Ok(());
    }
    let parts_none = i64::from(sp.parts_none);
    es.integer(c"Partitions Considered", i64::from(sp.parts.count()) - parts_none)?;
    let removed = i64::from(sp.parts_removed) + parts_none;
    if removed > 0 {
        es.integer(c"Partitions Removed", removed)?;
    }
    if sp.part_finish {
        es.text(c"Group Finalization", c"Per partition")?;
    }
    Ok(())
}
crate::pg_safe_fns! {
    explain_preagg_inner(
    sp: &CSiftAggSpec,
    st: &CSiftAggScanStats,
    es: &PgExplainState,
    analyze: bool,
) -> Result<(), SiftError> => {
    let oid = if st.derived_preagg_oid != 0 { st.derived_preagg_oid } else { sp.derived_preagg };
    if oid != 0 && (!analyze || st.derived_preagg_used) {
        {
            let name = c_try(|| get_rel_name(oid))?;
            if !name.is_null() {
                es.text(c"Derived Index", CStr::from_ptr(name))?;
            }
        }
    }
    Ok(())
};
}
pub unsafe extern "C" fn exec_agg_explain(
    node: *mut sift_abi::PgCustomScanState,
    ancestors: *mut sift_abi::PgList,
    es_raw: *mut PgExplainState,
) {
    use sift_pg_base::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
    pg_run_void(|| unsafe {
        let es = &*es_raw;
        let mut s = ExplainStateSnap::default();
        sift_explain_snapshot(node.cast(), es.as_ptr(), &mut s);
        if !s.fallback.is_null() && (s.analyze || (s.eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0) {
            return Ok(es.text(c"Aggregate Source", c"PostgreSQL")?);
        }
        let sp = &*s.spec;
        let st = &*s.stats;
        let heap_reread_rows = st.heap_reread_rows + s.par_heap_reread_rows;
        c_try(|| sift_agg_explain_index(es.as_ptr(), sp.source_relid(0), sp.source_is_table(0)))?;
        explain_parts_inner(sp, es)?;
        c_try(|| sift_explain_sources(node.cast(), es.as_ptr()))?;
        if s.analyze && st.global_order_reads > 0 {
            es.text(c"Read Order", c"Global index order")?;
            crate::topn::explain::sift_agg_topn_explain_fetches(es, st.global_order_fetches)?;
        }
        if s.analyze && st.run_heads > 0 {
            es.unsigned(c"Storage Units Answered From Ordered Run Heads", st.run_heads)?;
        }
        if s.analyze
            && let Some(rows) = s.rows.cast::<CSiftAggRows>().as_ref()
        {
            let coded = rows.coded_out();
            if coded > 0 {
                es.unsigned(c"Rows Skipped Using Encoded Sort Keys", coded)?;
            }
            if s.verbose {
                let simd_pruned = rows.simd_pruned();
                if simd_pruned > 0 {
                    es.unsigned(c"Top-N SIMD Pruned Rows", simd_pruned)?;
                }
            }
        }
        if !sp.rows {
            c_try(|| sift_explain_aggregates(node.cast(), ancestors.cast(), es.as_ptr()))?;
            if s.analyze && (!s.topk.is_null() || (!s.par.is_null() && sp.topk > 0)) {
                let dropped = if s.par_ran {
                    s.par_topk_dropped
                } else if !s.topk.is_null() {
                    sift_agg_topk_run_dropped(&*s.topk.cast())
                } else {
                    0
                };
                es.unsigned(c"Groups Dropped By Top-N", dropped)?;
            }
        }
        if sp.text_indexoid != 0 && s.analyze {
            es.integer(c"Candidate Row Batches", st.chunks as i64)?;
            es.integer(c"Candidate Tuple IDs", st.bridge_tids as i64)?;
            es.integer(c"Candidate Rows Read", st.bridge_rows as i64)?;
        }
        let has_unnest = !sp.ext.is_null() && (*sp.ext).unnest;
        if s.analyze && (has_unnest || !sp.jmembers.is_null() || heap_reread_rows > 0) {
            es.unsigned(c"Rows Reread From Heap", heap_reread_rows)?;
        }
        let mut ex: CSiftAggExplainStats = FromZeros::new_zeroed();
        if !s.group.is_null() {
            let g_r = &*s.group.cast::<crate::group::abi::CSiftAggGroup>();
            ex.group_mode = sift_agg_group_mode(&*s.group.cast());
            ex.peak_mem_bytes = sift_agg_group_bytes(g_r);
            ex.budget_mem_bytes = sift_agg_group_budget(g_r);
            sift_agg_group_spill_stats(&*s.group.cast(), &mut ex.spill_count, &mut ex.spill_bytes);
            ex.spill_partitions = sift_agg_group_spill_parts(g_r);
        }
        c_try(|| sift_explain_group_stats(node.cast(), es.as_ptr(), ex.spill_count))?;
        explain_preagg_inner(sp, st, es, s.analyze)?;
        if s.nsources > 0
            && let Some(src0_spec) = s.src0_spec.as_ref()
        {
            explain_doc_reads_inner(src0_spec, PgRef::from_raw(s.src0_desc.cast()), es)?;
        }
        if s.star_passes > 1 {
            es.integer(c"Lookup Passes", i64::from(s.star_passes))?;
        }
        let star = PgRef::from_raw(s.star.cast());
        let metrics = star.map(sift_agg_star_metrics);
        if let Some((kf, _, cache)) = metrics {
            if kf > 0 {
                es.integer(c"Join Key Filters", i64::from(kf))?;
            }
            if let Some((hits, built)) = cache {
                let msg = std::ffi::CString::new(format!("{hits} hit, {built} built")).unwrap_or_default();
                es.text(c"Lookup Cache", &msg)?;
            }
        }
        if s.star_shared > 0 {
            es.integer(c"Shared Lookup Relations", i64::from(s.star_shared))?;
        }
        c_try(|| {
            sift_explain_devices(
                node.cast(),
                es.as_ptr(),
                star.and_then(sift_agg_star_found_stats).map_or(ptr::null(), |stats| stats.as_ptr().cast()),
            )
        })?;
        if let Some((_, lr, _)) = metrics {
            if lr > 0 {
                es.integer(c"Parent Index Leaf Reads", lr as i64)?;
            }
        }
        if let Some(stats) = s.stats.as_ref() {
            sift_agg_explain_scan_stats(stats, &mut ex);
        }
        if !s.par.is_null() {
            crate::par::node_exec::sift_agg_par_node_explain(&*s.par.cast(), &mut ex);
            ex.par_strategy = sift_agg_explain_parallel_strategy(sp.par_strategy);
            if !ex.par_strategy.is_null() {
                es.text(c"Parallel Strategy", CStr::from_ptr(ex.par_strategy))?;
            }
        }
        let comp_peak = (!s.exec_budget_comp_peak.is_null())
            .then(|| sift_pg_base::guard::opt_slice(s.exec_budget_comp_peak, ex.mem_comp_peak.len()));
        sift_rs_explain_merge_budget(&mut ex, s.exec_budget_total, s.exec_budget_peak, comp_peak, sp.derived_preagg);
        if s.verbose && !sp.serial_because.is_null() {
            es.text(c"Parallel Restriction", CStr::from_ptr(sp.serial_because))?;
        }
        if s.analyze {
            let simd_name = sift_simd_level_name(sift_active_simd());
            c_try(|| crate::host::sift_agg_explain(es.as_ptr(), &mut ex, simd_name, 0, 0))?;
        }
        Ok(())
    });
}
crate::pg_safe_fns! {
    pub open_scan_run_inner(
    spec: &CSiftAggSpec,
    group: Option<PgRef<'_, c_void>>,
    ops: &crate::abi::win_topn::CSiftStoreOps,
    estate: PgRef<'_, sift_abi::PgExecutorState>,
    heap: &HostRel,
    index: Option<&HostRel>,
    stats: &mut CSiftAggScanStats,
) -> Result<(), SiftError> => {
        let inp = open_scan_inputs(estate, heap, index)?;
        let vectors: Box<ScanVectors> = Box::new(core::array::from_fn(|_| Default::default()));
        if !sift_rs_open_scan_bind_slots(&mut inp.col, &mut inp.ncols, spec, None, None) {
            return Err(batch_cols_err(inp.indexoid));
        }
        let bq = if !spec.vqual.is_null() { open_scan_batch_quals(spec, inp, &vectors)? } else { None };
        let ncols = inp.ncols.max(0) as usize;
        let mut ftypes = [0u32; SIFT_AGG_MAX_COLS];
        for (ft, col) in ftypes.iter_mut().zip(&inp.col[..ncols]) {
            *ft = col.r#type;
        }
        let cur_cx = sift_pg_base::pg::McxtRef::from_raw(crate::abi::vec::sift_host_current_mcxt());
        let pipe = pipe_new_inner(
            cur_cx,
            spec,
            group.and_then(|g| PgRef::from_raw(g.as_ptr().cast())),
            None,
            &ftypes[..ncols],
        )?
        .into_raw();
        let key_slots = sift_pg_base::guard::opt_slice_mut((*pipe).key_slot, spec.keys.len());
        let arg_slots = sift_pg_base::guard::opt_slice_mut((*pipe).arg_slot, spec.vectors());
        if !sift_rs_open_scan_bind_slots(&mut inp.col, &mut inp.ncols, spec, Some(key_slots), Some(arg_slots)) {
            return Err(batch_cols_err(inp.indexoid));
        }
        let mut fact = [None; SIFT_AGG_MAX_COLS];
        for (slot, vec) in fact[..ncols].iter_mut().zip(vectors.iter()) {
            *slot = PgRef::from_raw(vec.as_ptr());
        }
        let src = open_scan_source(ops, estate, inp)?;
        let mut bs: CSiftBatchSel = FromZeros::new_zeroed();
        let run_res: Result<(), SiftError> = (|| {
            loop {
                let mut batch: CSiftAggBatch = FromZeros::new_zeroed();
                if !next_column_batch(src, &mut batch)? {
                    break;
                }
                load_scan_vectors(&vectors[..ncols], sift_pg_base::guard::opt_slice(batch.col, ncols));
                bs.n_raw = batch.n;
                let words = usize::from(batch.n).div_ceil(64).min(sift_vec::VEC_WORDS);
                let src_mask = (!batch.mask.is_null()).then(|| sift_pg_base::guard::opt_slice(batch.mask, words));
                (bs.n_active, bs.all_active) = sift_rs_build_batch_sel_mask(src_mask, batch.n, &mut bs.mask);
                bs.has_sel = false;
                if let Some(bq_ref) = bq {
                    open_scan_filter(bq_ref, &mut bs)?;
                }
                stats.batches += 1;
                stats.rows += u64::from(bs.n_active);
                pipe_run_inner(&mut *pipe, &fact[..ncols], &mut bs)?;
            }
            Ok(())
        })();
        let close_res = open_scan_close(src);
        run_res?;
        close_res
    };
/// Whether the ordered-set aggregate can read its input as columns.
    pub osa_eligible(agg: PgRef<'_, Aggref>) -> Result<bool, SiftError> => { c_try(|| sift_ordered_eligible(agg.as_ptr())) };
}
pub unsafe extern "C" fn sift_agg_osa_eligible(a: *const Aggref) -> bool {
    pg_run(false, || unsafe { PgRef::from_raw(a) }.map_or(Ok(false), osa_eligible))
}
crate::pg_safe_fns! {
/// Whether the aggregate takes a row, whose first argument may be NULL.
    pub osa_takes(ga: &AggGenAgg, first_null: bool) -> Result<bool, SiftError> => {
    Ok({ c_try(|| sift_ordered_hypothetical(ga))? } || !first_null)
};
}
pub unsafe fn agg_osa_takes(ga: *const AggGenAgg, nulls: *const bool) -> bool {
    pg_run(false, || match unsafe { (ga.as_ref(), nulls.as_ref()) } {
        (Some(ga), Some(&first_null)) => osa_takes(ga, first_null),
        _ => Ok(false),
    })
}
