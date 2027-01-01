use super::host;
use crate::analyze_api::config_of_options;
use crate::bm25::{
    sift_agg_path_has_sift_op, sift_agg_rels_have_index, sift_db_has_extension, sift_store_meta_has_flag,
    sift_store_ops_any,
};
use crate::guard::opt_slice;
use crate::host::rs_register_drop;
use crate::host::unwrap_or_raise;
#[cfg(feature = "testing")]
use crate::planner_maintenance::pg_syms::MemoryContextMemAllocated;
use crate::planner_maintenance::pg_syms::{
    BufferGetBlockNumber, adjust_appendrel_attrs_multilevel, bm25_pg_tbm_calculate_entries, bms_add_member,
    bms_membership, clamp_row_est, compute_bitmap_pages, compute_parallel_worker, cost_bitmap_tree_node,
    deconstruct_array, fmgr_info, get_op_opfamily_strategy, get_opfamily_proc, get_sortgroupclause_expr,
    get_typlenbyvalalign, lappend, list_member, pg_try,
};
use sift_pg_base::pg::borrow::PgRefOpt;

use crate::planner_maintenance::plan::ast::{PlanIndex, PlanList, PlanNode, PlanRel, PlanRoot, PlanSet, plan_live};
use crate::planner_maintenance::plan::bm25_scans_only;
use crate::text_index::TextIndex;
use core::ffi::{c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_META_BM25_64BIT;
use sift_pg_base::pg::SysCacheId;
#[cfg(feature = "testing")]
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::catalog::{release_syscache, search_syscache3};
use sift_pg_base::sys::pg_layout;
use sift_pg_sys::pg::UnlockReleaseBuffer;
use std::cell::RefCell;
#[cfg(feature = "testing")]
pub(super) const READ_COUNTERS: usize = 59;
#[derive(Copy, Clone)]
struct JoinSourcesCache {
    root: *mut sift_abi::HostPlannerInfo,
    scored: *mut sift_abi::PgList,
    op_rels: *mut c_void,
    aggregate: bool,
}

sift_pg_base::pg_backend_local! {
    static JS_CACHE: RefCell<Option<JoinSourcesCache>> = const { RefCell::new(None) };
}
unsafe extern "C" fn clear_js_cache(root: *mut c_void) {
    JS_CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_some_and(|cur| cur.root == root.cast()) {
            *slot = None;
        }
    });
}
fn ensure_join_sources(rt: PlanRoot<'_>) -> Result<JoinSourcesCache, SiftError> {
    let rt_p = rt.as_ptr().cast();
    if let Some(cur) = JS_CACHE.with(|cell| *cell.borrow())
        && cur.root == rt_p
    {
        return Ok(cur);
    }
    pg_try(|| unsafe {
        let rt_info = host::root_rels(rt_p);
        let planner_cxt = rt_info.context;
        let arr_size = rt_info.size as usize;
        let _old_mcxt = crate::dispatch::switch_context(planner_cxt.as_ref());
        let aggregate = sift_agg_rels_have_index(rt, rt.all_baserels());
        let mut scored = ptr::null_mut();
        let mut op_rels = ptr::null_mut();
        let check_ops = !aggregate && sift_store_ops_any() && sift_db_has_extension();
        for i in 1..arr_size {
            let ri = host::simple_rel(rt_p, i as i64);
            let r = ri.rel;
            if r.is_null() || ri.kind != i64::from(pg_layout().relopt_baserel) {
                continue;
            }
            for p in super::plan::ast::PlanList::from_raw(ri.paths.cast()).iter().flatten() {
                if bm25_scans_only(p)? {
                    scored = lappend(scored, r.cast());
                    break;
                }
            }
            if check_ops
                && let Some(cheap) = rt.rel(i as u32).and_then(|r| r.cheapest_total_path())
                && sift_agg_path_has_sift_op(rt, Some(cheap))
            {
                op_rels = bms_add_member(op_rels, i as c_int);
            }
        }
        drop(_old_mcxt);
        rs_register_drop(planner_cxt, rt_p.cast(), clear_js_cache);
        let entry = JoinSourcesCache { root: rt_p, scored, op_rels: op_rels.cast(), aggregate };
        JS_CACHE.with(|cell| *cell.borrow_mut() = Some(entry));
        Ok(entry)
    })?
}
pub(super) struct BufferOptions {
    pub narrow: bool,
    pub positions: bool,
    pub fields: bool,
}
pub(super) fn buffer_options(index: &TextIndex) -> Result<BufferOptions, SiftError> {
    pg_try(|| unsafe {
        let inf = host::wbuf_options(index);
        let mut pos = sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT) && inf.positions;
        if pos {
            pos = !unwrap_or_raise(config_of_options(
                inf.options.cast::<sift_abi::handles::SiftOptions>().as_ref(),
                None,
            ))
            .keyword;
        }
        BufferOptions { narrow: inf.narrow, positions: pos, fields: inf.fields }
    })
}
pub(super) fn release_block(buffer: i64) -> Result<u64, SiftError> {
    pg_try(|| unsafe {
        let buf = buffer as i32;
        let block = u64::from(BufferGetBlockNumber(buf));
        UnlockReleaseBuffer(buf);
        block
    })
}
pub(super) fn index_correlation(
    root: PlanRoot<'_>,
    relation: PlanRel<'_>,
    index: PlanIndex<'_>,
) -> Result<f64, SiftError> {
    pg_try(|| unsafe {
        let inf = host::index_key(root.as_ptr().cast(), relation.as_ptr().cast(), index.as_ptr().cast());
        let ii_info = host::idx_info(index);
        let mut corr = 0.0f64;
        if ii_info.am == 403 && inf.key != 0 {
            let tup = search_syscache3(
                SysCacheId::statrelattinh(),
                inf.oid as usize,
                sift_abi::datum::from_i16(inf.key as i16),
                0,
            );
            if !tup.is_null() {
                corr = host::correlation(tup.cast()).value;
                release_syscache(tup);
            }
        }
        corr
    })
}
pub(super) struct BitmapCost<'a> {
    pub pages: f64,
    pub cost: f64,
    pub selectivity: f64,
    pub rows: f64,
    pub qual: Option<PlanNode<'a>>,
    pub tuples: u64,
    pub rel_pages: u64,
    pub entries: u64,
}
pub(super) fn bitmap_cost<'a>(
    root: PlanRoot<'a>,
    relation: PlanRel<'a>,
    path: PlanNode<'a>,
) -> Result<BitmapCost<'a>, SiftError> {
    pg_try(|| unsafe {
        let (root_p, rel_p) = (root.as_ptr().cast(), relation.as_ptr().cast());
        let rinf = host::rel_stats(rel_p);
        let bmqual = host::node_info(path.as_ptr().cast()).child;
        let wm = host::settings().work_mem as usize;
        let (mut ic, mut tups, mut bsel) = (0.0f64, 0.0f64, 0.0f64);
        let pg = compute_bitmap_pages(root_p, rel_p, bmqual.cast(), 1.0, &mut ic, &mut tups);
        cost_bitmap_tree_node(bmqual.cast(), &mut ic, &mut bsel);
        BitmapCost {
            qual: PlanNode::from_raw(bmqual.cast()),
            tuples: rinf.tuples as u64,
            rel_pages: rinf.pages,
            entries: bm25_pg_tbm_calculate_entries(wm * 1024),
            pages: pg,
            cost: ic,
            selectivity: bsel,
            rows: clamp_row_est(bsel * rinf.tuples),
        }
    })
}
#[derive(Default)]
pub(super) struct QualRange {
    pub valid: bool,
    pub strategy: i64,
    pub datatype: u64,
    pub min: u64,
    pub max: u64,
}
pub(super) fn qual_range(index: PlanIndex<'_>, clause: PlanNode<'_>) -> Result<QualRange, SiftError> {
    let mut result: QualRange = Default::default();
    pg_try(|| unsafe {
        let inf = host::qual_info(index.as_ptr().cast(), clause.as_ptr().cast());
        result.valid = false;
        if !inf.valid {
            return;
        }
        let (opno, opfam, coll) = (inf.operator as u32, inf.family as u32, inf.collation as u32);
        let strat = get_op_opfamily_strategy(opno, opfam);
        if strat == 0 {
            return;
        }
        if !inf.scalar_array {
            result.strategy = i64::from(strat);
            result.datatype = inf.datatype;
            result.min = inf.value;
            result.max = inf.value;
            result.valid = true;
            return;
        }
        let et = inf.datatype as u32;
        let cmp = get_opfamily_proc(opfam, et, et, 1);
        if strat != 3 || cmp == 0 {
            return;
        }
        let (mut tl, mut bv, mut al) = (0i16, false, 0);
        get_typlenbyvalalign(et, &mut tl, &mut bv, &mut al);
        let (mut el, mut nl, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i32);
        deconstruct_array(inf.array.cast(), et, c_int::from(tl), bv, al, &mut el, &mut nl, &mut n);
        let mut fl = [0usize; 8];
        fmgr_info(cmp, fl.as_mut_ptr().cast());
        let (mut mn, mut mx, mut any) = (0usize, 0usize, false);
        let count = n.max(0) as usize;
        for (&v, &is_null) in opt_slice(el, count).iter().zip(opt_slice(nl, count)) {
            if is_null {
                continue;
            }
            if !any || host::compare_values(fl.as_mut_ptr().cast(), u64::from(coll), v as u64, mn as u64) < 0 {
                mn = v;
            }
            if !any || host::compare_values(fl.as_mut_ptr().cast(), u64::from(coll), v as u64, mx as u64) > 0 {
                mx = v;
            }
            any = true;
        }

        result.strategy = i64::from(strat);
        result.datatype = u64::from(et);
        result.min = mn as u64;
        result.max = mx as u64;
        result.valid = any;
    })?;
    Ok(result)
}
pub(super) fn adjust_attrs<'a>(
    root: PlanRoot<'a>,
    node: PlanNode<'a>,
    rel: PlanRel<'a>,
) -> Result<PlanNode<'a>, SiftError> {
    let out = pg_try(|| unsafe {
        let tp = host::rel_stats(rel.as_ptr().cast()).parent;
        adjust_appendrel_attrs_multilevel(root.as_ptr().cast(), node.as_ptr().cast(), rel.as_ptr().cast(), tp.cast())
    })?;
    // SAFETY: `adjust_appendrel_attrs_multilevel` returns a live adjusted node.
    unsafe { plan_live(out) }
}
pub(super) fn parallel_workers(rel: PlanRel<'_>, index: PlanIndex<'_>) -> Result<i64, SiftError> {
    pg_try(|| unsafe {
        let ii_info = host::idx_info(index);
        let guc = host::settings();
        i64::from(compute_parallel_worker(
            rel.as_ptr().cast(),
            -1.0,
            ii_info.pages as f64,
            guc.max_parallel_workers_per_gather,
        ))
    })
}
pub(super) fn add_target(path: PlanNode<'_>, expr: PlanNode<'_>) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let pt = host::inspect_target(path.as_ptr().cast(), false);
        if !list_member(pt.exprs, expr.as_ptr().cast()) {
            let target = if pt.shared { host::inspect_target(path.as_ptr().cast(), true).target } else { pt.target };
            crate::planner_maintenance::pg_syms::add_column_to_pathtarget(target.cast(), expr.as_ptr().cast(), 0);
        }
    })
}
pub(super) fn rewrite_returning(plan: PlanNode<'_>) -> Result<(), SiftError> {
    let plan_p = plan.as_ptr().cast();
    let mut out = ptr::null_mut();
    for rl in unsafe { PlanList::from_raw(host::node_info(plan_p).lists.cast()) }
        .iter()
        .map(|node| node.as_ptr().cast::<sift_abi::PgNode>())
    {
        let m = host::mutate_returning(plan_p, rl)?;
        out = pg_try(|| unsafe { lappend(out, m) })?;
    }
    host::set_returning(plan_p, out.cast());
    Ok(())
}
pub(super) struct JoinSources<'a> {
    pub aggregate: bool,
    pub scored: PlanList<'a>,
    pub op_rels: PlanSet<'a>,
}
pub(super) fn join_sources<'a>(root: PlanRoot<'a>) -> Result<JoinSources<'a>, SiftError> {
    let js = ensure_join_sources(root)?;
    // SAFETY: `js.scored` and `js.op_rels` live in the planner context of `root`.
    unsafe {
        Ok(JoinSources {
            scored: PlanList::from_raw(js.scored.cast()),
            op_rels: PlanSet::from_raw(js.op_rels.cast()),
            aggregate: js.aggregate,
        })
    }
}
pub(super) struct RankGroupKeys<'a> {
    pub valid: bool,
    pub exprs: PlanList<'a>,
    pub targets: PlanList<'a>,
    pub oid: u64,
}
impl Default for RankGroupKeys<'_> {
    fn default() -> Self {
        Self { valid: false, exprs: PlanList::NIL, targets: PlanList::NIL, oid: 0 }
    }
}
pub(super) fn group_keys<'a>(
    root: PlanRoot<'a>,
    input: PlanRel<'a>,
    output: PlanRel<'a>,
) -> Result<RankGroupKeys<'a>, SiftError> {
    let mut result = RankGroupKeys::default();
    let info = host::agg_query(root.as_ptr().cast(), input.as_ptr().cast(), output.as_ptr().cast());
    if !info.eligible || pg_try(|| unsafe { bms_membership(info.relids) })? != pg_layout().bms_singleton {
        return Ok(result);
    }
    let gexprs = pg_try(|| unsafe {
        let mut gexprs = ptr::null_mut();
        for sgc in PlanList::from_raw(info.group.cast()).iter().map(|node| node.as_ptr().cast::<sift_abi::PgNode>()) {
            let ge = get_sortgroupclause_expr(sgc.cast(), info.targets);
            if ge.is_null() {
                return None;
            }
            gexprs = lappend(gexprs, ge.cast());
        }
        Some(gexprs)
    })?;
    let Some(gexprs) = gexprs else {
        return Ok(result);
    };
    // SAFETY: `gexprs` and `info.exprs` are NIL or live planner lists.
    unsafe {
        result.exprs = PlanList::from_raw(gexprs.cast());
        result.targets = PlanList::from_raw(info.exprs.cast());
    }
    result.oid = info.oid;
    result.valid = true;
    Ok(result)
}
pub(super) struct Inheritance<'a> {
    pub inherit: bool,
    pub kind: i64,
    pub scored: PlanList<'a>,
}
pub(super) fn inheritance<'a>(root: PlanRoot<'a>, relation: PlanRel<'a>) -> Result<Inheritance<'a>, SiftError> {
    let js = ensure_join_sources(root)?;
    let rinfo = host::inherited(root.as_ptr().cast(), relation.as_ptr().cast());
    // SAFETY: `js.scored` is NIL or a live planner list in `root`.
    Ok(Inheritance {
        scored: unsafe { PlanList::from_raw(js.scored.cast()) },
        kind: rinfo.kind,
        inherit: rinfo.inherit,
    })
}
/// The counters of reads that other parts keep, in the order of their names in `read_stats`.
#[cfg(feature = "testing")]
pub(super) fn stats(reset: bool) -> Result<[u64; READ_COUNTERS], SiftError> {
    let mut counters = [0; READ_COUNTERS];
    host::read_stats(&mut counters, reset);
    let facets = crate::index_access::facets::stats::read(reset);
    counters[..facets.len()].copy_from_slice(&facets);
    let (mut scans, mut hits) = (0, 0);
    // SAFETY: the function writes two counts.
    pg_try(|| unsafe { crate::bm25::sift_uniq_persist_stats(&mut scans, &mut hits) })?;
    (counters[25], counters[26]) = (scans, hits);
    counters[31] = crate::entry::cache_api::sift_segcache_bytes() as u64;
    // SAFETY: reads a counter.
    counters[32] = unsafe { crate::bm25::sift_cache_total_bytes() } as u64;
    Ok(counters)
}
#[cfg(feature = "testing")]
pub(super) fn sample(
    context: Option<&sift_abi::HostMemCtx>,
    tracker: Option<&sift_pg_base::abi::engine::CMemTracker>,
    shared: Option<&crate::index_access::shared_build::BuildShare>,
    slot: i64,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let local = context.map_or(0, |cx| MemoryContextMemAllocated(cx.as_ptr().cast(), true));
        if let Some(tracker) = tracker {
            crate::bm25::sift_memtrack_note(core::ptr::from_ref(tracker).cast_mut().cast(), local);
        }
        host::build_peak(
            shared.map_or(core::ptr::null_mut(), |s| core::ptr::from_ref(s).cast_mut().cast()),
            local as u64,
            (local.saturating_add(1023) / 1024).min(i32::MAX as usize) as u64,
            slot,
        );
    })
}
/// The rows that an array of `tid` names.
///
/// # Safety
/// `array` must be such an array.
#[cfg(feature = "testing")]
pub(super) unsafe fn array_tids(
    array: PgRef<'_, sift_pg_sys::pg::ArrayType>,
) -> Result<Vec<CItemPointerData>, SiftError> {
    crate::index_access::doc::with_elements(array, |values, nulls| {
        if nulls.contains(&true) {
            return Err(sift_pg_base::pg::PgError::new(
                crate::index_access::sqlstate::INVALID_PARAMETER_VALUE,
                "row identifier array cannot contain nulls",
            )
            .into());
        }
        Ok(values.iter().map(|&v| unsafe { *sift_pg_sys::pg::DatumGetPointer(v) }).collect())
    })
}
#[cfg(feature = "testing")]
pub(super) fn text_datum(text: &str) -> Result<u64, SiftError> {
    // SAFETY: `text` holds `text.len()` readable UTF-8 bytes copied by `cstring_to_text_with_len`.
    pg_try(|| unsafe {
        crate::pg::server::cstring_to_text_with_len(text.as_ptr().cast(), text.len() as c_int) as usize as u64
    })
}
