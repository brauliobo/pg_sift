//! Planner and maintenance hook dispatch and join source caching.

use super::host;
#[cfg(feature = "testing")]
use core::ffi::c_char;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::abi::consts::SIFT_META_BM25_64BIT;
use sift_pg_base::sys::pg_layout;
use std::cell::RefCell;

use sift_host::SiftError;

use crate::SiftAnalyzerConfig;
use crate::analyze_api::sift_analyzer_config_from_options;
use crate::bm25::sift_agg_materialize_inner;
use crate::bm25::sift_agg_path_has_sift_op;
use crate::bm25::sift_agg_rels_have_index;
use crate::bm25::sift_damage_caught;
use crate::bm25::sift_db_has_extension;
use crate::bm25::sift_par_enter;
use crate::bm25::sift_par_launch;
use crate::bm25::sift_par_setup;
use crate::bm25::sift_recycle;
use crate::bm25::sift_store_meta_has_flag;
use crate::bm25::sift_store_new_gen;
use crate::bm25::sift_store_ops_any;
use crate::bm25::sift_subxact_must_rethrow;
use crate::bm25::sift_try_open_index;
use crate::bm25::sift_wt_abort;
use crate::bm25::sift_wt_begin;
use crate::host::{pg_mcxt_switch, rs_register_drop};
use crate::index_access::host::ranges::bm25a_extract_tsort_bytea_put_try;
use crate::planner_maintenance::exports_plan::sift_bm25_scans_only;
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, BufferGetBlockNumber, CommitTransactionCommand, GetCurrentTransactionId,
    GetTransactionSnapshot, PopActiveSnapshot, PushActiveSnapshot, ReleaseSysCache,
    SearchSysCache3, UnlockReleaseBuffer, adjust_appendrel_attrs_multilevel,
    bm25_pg_start_xact_cmd, bm25_pg_tbm_calculate_entries, bms_add_member, bms_membership,
    clamp_row_est, compute_bitmap_pages, compute_parallel_worker, cost_bitmap_tree_node,
    deconstruct_array, fmgr_info, get_op_opfamily_strategy, get_opfamily_proc,
    get_sortgroupclause_expr, get_typlenbyvalalign, index_close, lappend, list_member, pg_try,
};
#[cfg(feature = "testing")]
use crate::planner_maintenance::pg_syms::{
    InitMaterializedSRF, MemoryContextMemAllocated, TIDOID, cstring_to_text, index_open, palloc,
    sift_rel_must_exist,
};
use crate::planner_maintenance::plan::ast::list_len;
use crate::planner_maintenance::plan::ast::list_nth;

use sift_pg_base::abi::consts::SIFT_WRITE_SHARED;

#[derive(Copy, Clone)]
struct JoinSourcesCache {
    root: *mut sift_abi::HostPlannerInfo,
    scored: *mut sift_abi::PgList,
    op_rels: *mut c_void,
    aggregate: bool,
}

thread_local! {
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

fn ensure_join_sources(rt: *mut sift_abi::HostPlannerInfo) -> Result<JoinSourcesCache, SiftError> {
    if let Some(cur) = JS_CACHE.with(|cell| *cell.borrow())
        && cur.root == rt
    {
        return Ok(cur);
    }
    pg_try(|| unsafe {
        let rt_info = host::root_rels(rt);
        let planner_cxt = rt_info.context;
        let all_baserels = rt_info.baserels;
        let arr_size = rt_info.size as usize;
        let old = pg_mcxt_switch(planner_cxt);
        let aggregate = sift_agg_rels_have_index(rt, all_baserels.cast());
        let mut scored = ptr::null_mut();
        let mut op_rels = ptr::null_mut();
        let check_ops = !aggregate && sift_store_ops_any() && sift_db_has_extension();
        for i in 1..arr_size {
            let ri = host::simple_rel(rt, i as i64);
            let r = ri.rel;
            if r.is_null() || ri.kind != i64::from(pg_layout().relopt_baserel) {
                continue;
            }
            let plist = ri.paths;
            for j in 0..list_len(plist) {
                let p = list_nth(plist, j);
                if sift_bm25_scans_only(p) {
                    scored = lappend(scored, r.cast());
                    break;
                }
            }
            let cheap = ri.cheapest;
            if check_ops && !cheap.is_null() && sift_agg_path_has_sift_op(rt, cheap) {
                op_rels = bms_add_member(op_rels, i as c_int);
            }
        }
        let _ = pg_mcxt_switch(old);
        rs_register_drop(planner_cxt, rt.cast(), clear_js_cache);
        let entry = JoinSourcesCache {
            root: rt,
            scored,
            op_rels: op_rels.cast(),
            aggregate,
        };
        JS_CACHE.with(|cell| *cell.borrow_mut() = Some(entry));
        entry
    })
}

pub(super) struct BufferOptions {
    pub narrow: bool,
    pub positions: bool,
    pub fields: bool,
}
pub(super) fn buffer_options(index: *mut sift_abi::HostRel) -> Result<BufferOptions, SiftError> {
    pg_try(|| unsafe {
        let inf = host::wbuf_options(index);
        let mut pos = sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT) && inf.positions;
        if pos {
            let mut cfg = SiftAnalyzerConfig::zeroed();
            sift_analyzer_config_from_options(inf.options, &mut cfg);
            pos = !cfg.keyword;
        }
        BufferOptions {
            narrow: inf.narrow,
            positions: pos,
            fields: inf.fields,
        }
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

pub(super) fn sort_put(sort: *mut c_void, data: *mut c_void, size: u64) -> Result<(), SiftError> {
    let (sort, raw, len) = (sort, data.cast::<u8>(), size as usize);
    host_status!(bm25a_extract_tsort_bytea_put_try, sort, raw, len)
}

pub(super) fn report_exhaustion(
    index: *mut sift_abi::HostRel,
    snapshot: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    queue: *mut c_void,
    bytes: u64,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let mut nsegs: c_int = 0;
        let _ = crate::dispatch::live::pg_dir_segs(snapshot, &mut nsegs);
        let lim = host::queue_limits(index, queue);
        if i64::from(nsegs) > lim.entries {
            let irred = if !queue.is_null() {
                lim.irreducible as c_int
            } else {
                crate::caches_api::sift_merge_irreducible(snapshot, bytes)
            };
            if irred > 0 {
                host::warn_exhausted(index, bytes, i64::from(irred), i64::from(nsegs));
            }
        }
    })
}

pub(super) fn index_correlation(
    root: *mut sift_abi::HostPlannerInfo,
    relation: *mut sift_abi::HostRelOptInfo,
    index: *mut sift_abi::HostIndexOptInfo,
) -> Result<f64, SiftError> {
    pg_try(|| unsafe {
        let inf = host::index_key(root, relation, index);
        let ii_info = host::idx_info(index);
        let mut corr = 0.0f64;
        if ii_info.am == 403 && inf.key != 0 {
            let tup = SearchSysCache3(
                host::correlation(core::ptr::null_mut()).cache as c_int,
                inf.oid as usize,
                (inf.key as i16) as u16 as usize,
                0,
            );
            if !tup.is_null() {
                corr = host::correlation(tup).value;
                ReleaseSysCache(tup);
            }
        }
        corr
    })
}

pub(super) struct BitmapCost {
    pub pages: f64,
    pub cost: f64,
    pub selectivity: f64,
    pub rows: f64,
    pub qual: *mut sift_abi::PgNode,
    pub tuples: u64,
    pub rel_pages: u64,
    pub entries: u64,
}
pub(super) fn bitmap_cost(
    root: *mut sift_abi::HostPlannerInfo,
    relation: *mut sift_abi::HostRelOptInfo,
    path: *mut sift_abi::PgNode,
) -> Result<BitmapCost, SiftError> {
    pg_try(|| unsafe {
        let rinf = host::rel_stats(relation);
        let bmqual = host::node_info(path).child;
        let wm = host::settings().work_mem as usize;
        let (mut ic, mut tups, mut bsel) = (0.0f64, 0.0f64, 0.0f64);
        let pg = compute_bitmap_pages(root, relation, bmqual, 1.0, &mut ic, &mut tups);
        cost_bitmap_tree_node(bmqual, &mut ic, &mut bsel);
        BitmapCost {
            qual: bmqual,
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
pub(super) fn qual_range(
    index: *mut sift_abi::HostIndexOptInfo,
    clause: *mut sift_abi::PgNode,
) -> Result<QualRange, SiftError> {
    let mut result: QualRange = Default::default();
    pg_try(|| unsafe {
        let inf = host::qual_info(index, clause);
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
        let (mut tl, mut bv, mut al) = (0i16, false, 0 as _);
        get_typlenbyvalalign(et, &mut tl, &mut bv, &mut al);
        let (mut el, mut nl, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i32);
        deconstruct_array(
            inf.array,
            et,
            c_int::from(tl),
            bv,
            al,
            &mut el,
            &mut nl,
            &mut n,
        );
        let mut fl = [0usize; 8];
        fmgr_info(cmp, fl.as_mut_ptr().cast());
        let (mut mn, mut mx, mut any) = (0usize, 0usize, false);
        for i in 0..(n.max(0) as usize) {
            if *nl.add(i) {
                continue;
            }
            let v = *el.add(i);
            if !any
                || host::compare_values(
                    fl.as_mut_ptr().cast(),
                    u64::from(coll),
                    v as u64,
                    mn as u64,
                ) < 0
            {
                mn = v;
            }
            if !any
                || host::compare_values(
                    fl.as_mut_ptr().cast(),
                    u64::from(coll),
                    v as u64,
                    mx as u64,
                ) > 0
            {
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

pub(super) fn worker_failure(
    label: *mut c_void,
    relname: *mut c_void,
    error: *mut sift_abi::PgErrorData,
    index_oid: u64,
) -> Result<bool, SiftError> {
    pg_try(|| unsafe {
        let (kind, name, err_p, oid) = (label, relname, error, index_oid as u32);
        let damaged = sift_damage_caught(err_p);
        bm25_pg_start_xact_cmd();
        let idx = sift_try_open_index(oid, ACCESS_SHARE_LOCK);
        host::warn_failure(kind, name, idx, err_p, damaged);
        if !idx.is_null() {
            index_close(idx, ACCESS_SHARE_LOCK);
        }
        CommitTransactionCommand();
        damaged
    })
}

pub(super) struct StepTransaction {
    pub rethrow: bool,
    pub damaged: bool,
    pub error: *mut sift_abi::PgErrorData,
}
pub(super) fn step_transaction(
    index: *mut sift_abi::HostRel,
    callback: *mut c_void,
    arg: *mut c_void,
) -> Result<StepTransaction, SiftError> {
    pg_try(|| unsafe {
        sift_recycle(index);
        let wt = sift_wt_begin(index, SIFT_WRITE_SHARED);
        let e = host::run_subxact(index, wt, callback, arg);
        if !e.is_null() {
            sift_wt_abort(wt);
        }
        StepTransaction {
            error: e,
            rethrow: !e.is_null() && sift_subxact_must_rethrow(e),
            damaged: !e.is_null() && sift_damage_caught(e),
        }
    })
}

#[derive(Default)]
pub(super) struct LaunchRanges {
    pub launched: bool,
    pub leader: *mut sift_abi::HostParallelLeader,
    pub shared: *mut c_void,
    pub generation: u64,
}
pub(super) fn launch_ranges(
    index: *mut sift_abi::HostRel,
    writer: *mut sift_abi::HostWriteTarget,
    entries: *mut c_void,
    ranges: *mut c_void,
    live: i64,
    count: i64,
    workers: i64,
) -> Result<LaunchRanges, SiftError> {
    let mut result: LaunchRanges = Default::default();
    pg_try(|| unsafe {
        let (nlive, ncuts, nw) = (live as c_int, count as c_int, workers as c_int);
        let _ = GetCurrentTransactionId();
        PushActiveSnapshot(GetTransactionSnapshot());
        let ldr = sift_par_enter(false);
        let sh_sz = host::shared_size() as usize;
        if !sift_par_setup(
            ldr,
            c"sift_merge_worker".as_ptr(),
            nw,
            sh_sz,
            size_of::<c_int>(),
            ptr::null_mut(),
        ) {
            PopActiveSnapshot();
            result.launched = false;
            return;
        }
        let sh = host::init_shared(
            ldr,
            index,
            writer,
            entries,
            ranges,
            i64::from(nlive),
            i64::from(ncuts),
            i64::from(nw),
        );
        if !sift_par_launch(ldr, c"sift merge for".as_ptr(), index, nw, ptr::null_mut()) {
            PopActiveSnapshot();
            result.launched = false;
            return;
        }

        result.leader = ldr;
        result.shared = sh;
        result.generation = sift_store_new_gen(index);
        result.launched = true;
    })?;
    Ok(result)
}

pub(super) fn adjust_attrs(
    root: *mut sift_abi::HostPlannerInfo,
    node: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg_try(|| unsafe {
        let tp = host::rel_stats(rel).parent;
        adjust_appendrel_attrs_multilevel(root, node, rel.cast(), tp)
    })
}

pub(super) fn parallel_workers(
    rel: *mut sift_abi::HostRelOptInfo,
    index: *mut sift_abi::HostIndexOptInfo,
) -> Result<i64, SiftError> {
    pg_try(|| unsafe {
        let ii_info = host::idx_info(index);
        let guc = host::settings();
        i64::from(compute_parallel_worker(
            rel,
            -1.0,
            ii_info.pages as f64,
            guc.max_parallel_workers_per_gather,
        ))
    })
}

pub(super) fn add_target(
    path: *mut sift_abi::PgNode,
    expr: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let pt = host::inspect_target(path, false);
        if !list_member(pt.exprs, expr.cast()) {
            let target = if pt.shared {
                host::inspect_target(path, true).target
            } else {
                pt.target
            };
            crate::planner_maintenance::pg_syms::add_column_to_pathtarget(target, expr, 0);
        }
    })
}

pub(super) fn rewrite_returning(plan: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let rlists = host::node_info(plan).lists;
    let n = list_len(rlists);
    let mut out = ptr::null_mut();
    for i in 0..n {
        let rl = list_nth(rlists, i);
        let m = host::mutate_returning(plan, rl)?;
        out = pg_try(|| unsafe { lappend(out, m) })?;
    }
    host::set_returning(plan, out.cast());
    Ok(())
}

#[derive(Default)]
pub(super) struct JoinSources {
    pub aggregate: bool,
    pub scored: *mut sift_abi::PgList,
    pub op_rels: *mut c_void,
}
pub(super) fn join_sources(
    root: *mut sift_abi::HostPlannerInfo,
    join: *mut c_void,
    outer: *mut sift_abi::HostRelOptInfo,
    inner: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
    kind: i64,
) -> Result<JoinSources, SiftError> {
    let mut result: JoinSources = Default::default();
    let (rt, jr, o, i, jt, ex) = (root, join, outer, inner, kind as c_int, extra);
    pg_try(|| {
        sift_agg_materialize_inner(rt, jr, o, i, jt, ex);
        host::semi_paths(rt, jr, o, i, ex, i64::from(jt));
    })?;
    let js = ensure_join_sources(rt)?;

    result.scored = js.scored;
    result.op_rels = js.op_rels;
    result.aggregate = js.aggregate;
    Ok(result)
}

#[derive(Default)]
pub(super) struct GroupKeys {
    pub valid: bool,
    pub planner: *mut sift_abi::HostPlannerInfo,
    pub source: *mut c_void,
    pub target: *mut c_void,
    pub exprs: *mut sift_abi::PgList,
    pub targets: *mut sift_abi::PgList,
    pub oid: u64,
}
pub(super) fn group_keys(
    root: *mut sift_abi::HostPlannerInfo,
    input: *mut c_void,
    output: *mut c_void,
) -> Result<GroupKeys, SiftError> {
    let mut result: GroupKeys = Default::default();

    let info = host::agg_query(root, input, output);
    if !info.eligible
        || pg_try(|| unsafe { bms_membership(info.relids) })? != pg_layout().bms_singleton
    {
        result.valid = false;
        return Ok(result);
    }
    let gclause = info.group;
    let tlist = info.targets;
    let ng = list_len(gclause);
    let mut gexprs = ptr::null_mut();
    for idx in 0..ng {
        let sgc = list_nth(gclause, idx);
        let ge = pg_try(|| unsafe { get_sortgroupclause_expr(sgc.cast(), tlist) })?;
        if ge.is_null() {
            result.valid = false;
            return Ok(result);
        }
        gexprs = pg_try(|| unsafe { lappend(gexprs, ge.cast()) })?;
    }

    result.planner = root;
    result.source = input;
    result.target = output;
    result.exprs = gexprs;
    result.targets = info.exprs;
    result.oid = info.oid;
    result.valid = true;
    Ok(result)
}

#[derive(Default)]
pub(super) struct Inheritance {
    pub inherit: bool,
    pub kind: i64,
    pub scored: *mut sift_abi::PgList,
}
pub(super) fn inheritance(
    root: *mut sift_abi::HostPlannerInfo,
    relation: *mut sift_abi::HostRelOptInfo,
) -> Result<Inheritance, SiftError> {
    let mut result: Inheritance = Default::default();

    let js = ensure_join_sources(root)?;
    let rinfo = host::inherited(root, relation);

    result.scored = js.scored;
    result.kind = rinfo.kind;
    result.inherit = rinfo.inherit;
    Ok(result)
}

#[cfg(feature = "testing")]
pub(super) fn stats(
    fcinfo: *mut sift_abi::HostCallInfo,
    data: *mut c_void,
    reset: bool,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let (fcinfo, o, reset) = (fcinfo, data.cast::<u64>(), reset);
        InitMaterializedSRF(fcinfo, 0);
        let (mut us, mut uh) = (0u64, 0u64);
        crate::bm25::sift_uniq_persist_stats(&mut us, &mut uh);
        host::read_stats(o.cast(), reset);
        *o.add(25) = us;
        *o.add(26) = uh;
        *o.add(31) = crate::entry::cache_api::sift_segcache_bytes() as u64;
        *o.add(32) = crate::bm25::sift_cache_total_bytes() as u64;
    })
}

#[cfg(feature = "testing")]
pub(super) fn sample(
    context: *mut c_void,
    tracker: *mut c_void,
    shared: *mut c_void,
    slot: i64,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let local = if context.is_null() {
            0
        } else {
            MemoryContextMemAllocated(context.cast(), true)
        };
        if !tracker.is_null() {
            crate::bm25::sift_memtrack_note(tracker, local);
        }
        host::build_peak(
            shared,
            local as u64,
            (local.saturating_add(1023) / 1024).min(i32::MAX as usize) as u64,
            slot,
        );
    })
}

#[cfg(feature = "testing")]
pub(super) struct Bridge {
    pub count: i64,
    pub limit: i64,

    pub index: *mut sift_abi::HostRel,
    pub query: *mut c_void,
    pub tids: *mut c_void,
    pub len: u64,
    pub flags: u64,
}
#[cfg(feature = "testing")]
pub(super) fn bridge(fcinfo: *mut sift_abi::HostCallInfo) -> Result<Bridge, SiftError> {
    pg_try(|| unsafe {
        InitMaterializedSRF(fcinfo, 0);
        let args = host::bridge_args(fcinfo);
        let idx = index_open(sift_rel_must_exist(args.oid as u32), ACCESS_SHARE_LOCK);
        let mut el = ptr::null_mut();
        let mut n: c_int = 0;
        deconstruct_array(
            args.array,
            TIDOID,
            6,
            false,
            b's' as c_char,
            &mut el,
            ptr::null_mut(),
            &mut n,
        );
        let tids = palloc((n.max(1) as usize) * 6).cast::<u8>();
        for i in 0..(n.max(0) as usize) {
            let src = (*el.add(i)) as *const u8;
            ptr::copy_nonoverlapping(src, tids.add(i * 6), 6);
        }
        Bridge {
            index: idx,
            query: args.query,
            tids: tids.cast(),
            count: i64::from(n),
            limit: args.limit,
            len: args.len,
            flags: args.flags,
        }
    })
}

#[cfg(feature = "testing")]
pg_function!(text_datum(data: *mut c_void) -> u64 => cstring_to_text(data.cast()) as usize as u64);
