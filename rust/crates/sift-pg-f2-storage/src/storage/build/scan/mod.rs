pub mod exec_gran;
pub mod exec_walk;
pub(crate) mod f2_scan_pg;
mod filters;
pub mod op_dispatch;
mod op_dispatch_ops;
pub use op_dispatch_ops::decoded_bytes;
pub mod sparse_gran;
pub mod sparse_part;
pub mod sparse_run;
pub mod types;
use crate::f2::manifest::col_delta_idx::CColView;
use crate::f2::storage::abi::base::{CColPred, CVariantExcSummary};
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::proj_scan::CF2Bound;
use crate::f2::storage::build::scan::op_dispatch::scan_col_flags;
use crate::f2::storage::build::scan::types::{
    COL_CMP_EQ, COL_CMP_IN, COL_CMP_PREFIX, CPartPreds, CScanBatchView, CScanPgInfo, CSiftCfiltPred, CSiftLazyGranule,
    FLG_HAS_SINK, FLG_RECHECK_ALL, FLG_TIDS_UNNEEDED, GSTAT_DIRTY, SIFT_CFILT_WORDS, SIFT_COL_CMP_EXT_BASE,
    SIFT_DV_MASK_WORDS, STAT_EXACT, STAT_RECHECK, V_MAYBE, load_chunks_and_stat, load_dead_mask, scan_pg_set,
    sift_scan_pg_gran_stat, sift_scan_pg_stat,
};
use crate::f2::storage::col_delta::{CPlanSnapshotPrefix, run_pg, run_pg_out};
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::cube::scope::sift_scope_router_wants_part;
use crate::f2::storage::l0::delvec::CDvGran;
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::f2::storage::part::prune::{CF2TimeWin, sift_f2_part_overlaps};
use crate::f2::storage::part::pull_prune::sift_f2_time_window_clean_flags;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_f2_l0::scan_algo::{
    TopNBound, active_rows_sparse, apply_dead_to_live, bound_excludes, collect_payload_chunks, collect_pred_chunks,
    first_reaching_partition, last_overlapping_partition, part_skipped_bsearch, scan_bitmap_answers,
};
use sift_f2_l0::wire::SIFT_BOUND_BYTES;
use sift_host::SiftError;
pub(crate) fn cur_mcxt() -> *mut sift_abi::HostMemCtx {
    unsafe { sift_pg_base::pg::externs::CurrentMemoryContext }
}
pub(crate) fn scan_emit_impl(
    s: &sift_abi::HostF2Scan,
    schema: &CSiftColSchema,
    tid: u64,
    v: c_int,
    views: Option<&[CColView]>,
    r: c_int,
) -> Result<(), SiftError> {
    let info = CScanPgInfo::load(s);
    let maybe = v == V_MAYBE as i32 || info.flag(FLG_RECHECK_ALL);
    sift_scan_pg_stat(if maybe { STAT_RECHECK } else { STAT_EXACT }, 1);
    filters::put(s, schema, tid, maybe, views, r)?;
    scan_pg_set(s, 7, 1);
    Ok(())
}
pub(crate) fn f2_bound_excludes(b: Option<&CF2Bound>, z: Option<&SiftZone>, exceptions: bool) -> bool {
    match (b, z) {
        (Some(br), Some(zr)) => {
            let bound = TopNBound {
                active: br.active,
                desc: br.desc,
                nulls_first: br.nulls_first,
                ties: br.ties,
                worst_null: br.worst_null,
                value: br.value,
            };
            bound_excludes(&bound, zr.min_bits, zr.max_bits, zr.nnull, zr.flags, exceptions)
        }
        _ => false,
    }
}
pub unsafe fn sift_f2_bound_excludes(b: *const CF2Bound, z: *const SiftZone, exceptions: bool) -> bool {
    unsafe { f2_bound_excludes(b.as_ref(), z.as_ref(), exceptions) }
}
pub(crate) fn sift_f2_scan_active_rows(active: &[u64], live: u32, n: c_int, rows: &mut [u16]) -> c_int {
    active_rows_sparse(active, live, n.max(0) as usize, rows) as i32
}
pub(crate) fn sift_f2_scan_bitmap_answers(
    s: &sift_abi::HostF2Scan,
    decided: &[bool],
    pend_hit: bool,
    few: bool,
) -> bool {
    let info = CScanPgInfo::load(s);
    scan_bitmap_answers(
        info.flag(FLG_HAS_SINK),
        info.nsink_leaves,
        !info.bridge.is_null(),
        info.flag(FLG_TIDS_UNNEEDED),
        pend_hit,
        few,
        decided,
    )
}
pub(crate) fn scan_sink_bitmap_impl(
    s: &sift_abi::HostF2Scan,
    schema: &CSiftColSchema,
    dg: Option<&CDvGran>,
    snap: Option<&sift_abi::HostSnap>,
    active: &[u64],
    n: c_int,
) -> Result<(), SiftError> {
    let mut dead = [0u64; SIFT_DV_MASK_WORDS];
    let mut live = [0u64; SIFT_CFILT_WORDS + 2];
    let maybe = [0u64; SIFT_CFILT_WORDS + 2];
    let nw = (n.max(0) as usize).div_ceil(64);
    let has_dead = load_dead_mask(dg, snap, &mut dead)?;
    if has_dead {
        sift_scan_pg_gran_stat(s, GSTAT_DIRTY, n.max(0) as u64);
    }
    apply_dead_to_live(active, has_dead.then_some(&dead[..nw]), nw, &mut live[..nw]);
    let nc = schema.ncols();
    let views = pg_alloc_cur(nc.max(1) * size_of::<CColView>(), true)?.cast::<CColView>();
    let info = CScanPgInfo::load(s);
    let batch = CScanBatchView {
        views,
        tid: ptr::null(),
        live: live.as_ptr(),
        scores: info.bscores,
        maybe: maybe.as_ptr(),
        part: info.part,
        n,
        batch_flags: 0,
        ..CScanBatchView::default()
    };
    op_dispatch_ops::scan_call_sink(s, &batch)
}
pub unsafe extern "C" fn compile_preds(s: *mut sift_abi::HostF2Scan, schema: *const CSiftColSchema) {
    unsafe { run_pg(None, || filters::compile(&*s, &*schema)) };
}

pub(crate) fn part_cfilt_typed(
    rel: &sift_abi::HostRel,
    part: &CSiftPart,
    schema: &CSiftColSchema,
    exc: &[CVariantExcSummary],
    preds: &[CColPred],
    cf_ok: &[bool],
    cf: &mut [CSiftCfiltPred],
) -> Result<bool, SiftError> {
    if preds.is_empty() {
        return Ok(true);
    }
    let sv = crate::f2::storage::abi::ColSchemaRef::from_ref(schema);
    let col_has_exc = (!exc.is_empty()).then(|| {
        let mut flags = vec![false; sv.ncols()];
        for e in exc {
            if let Some(f) = flags.get_mut(usize::from(e.col)) {
                *f = true;
            }
        }
        flags
    });
    for ((p, &ok_k), cfk) in preds.iter().zip(cf_ok).zip(cf) {
        let Some(col_def) = sv.col(p.col as usize) else {
            continue;
        };
        let is_ext = p.op >= SIFT_COL_CMP_EXT_BASE;
        let is_str = (is_ext || (ok_k && cfk.str))
            && !unsafe {
                (crate::host::bindings().agg.sift_f2_undecided)(
                    core::ptr::from_ref(col_def).cast(),
                    core::ptr::from_ref(p).cast(),
                )
            };
        if is_str {
            let (loaded, count) = op_dispatch_ops::scan_dict_pred_load(rel, part, p.col, cfk, p, false)?;
            if loaded {
                if count == 0 {
                    let blocked =
                        col_has_exc.as_ref().is_some_and(|flags| flags.get(p.col as usize).copied().unwrap_or(false))
                            && op_dispatch_ops::scan_exc_blocks_pred(rel, None, part, schema, p.col, p, exc, 0, true)?;
                    if !blocked {
                        return Ok(false);
                    }
                }
                continue;
            }
        }
        if ok_k && cfk.str && (p.op == COL_CMP_EQ || p.op == COL_CMP_IN || p.op == COL_CMP_PREFIX) {
            let _ = op_dispatch_ops::scan_dict_pred_load(rel, part, p.col, cfk, p, true)?;
        }
    }
    Ok(true)
}
pub unsafe extern "C" fn sift_f2_part_cfilt(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    schema: *const CSiftColSchema,
    exc: *const CVariantExcSummary,
    nexc: c_int,
    preds: *const CColPred,
    npreds: c_int,
    cf_ok: *const bool,
    cf: *mut CSiftCfiltPred,
) -> bool {
    if npreds <= 0 {
        return true;
    }
    let np = npreds as usize;
    unsafe {
        let open = sift_pg_base::pg::held(rel);
        run_pg_out(Some(open), false, || {
            part_cfilt_typed(
                open,
                &*part,
                &*schema,
                crate::guard::opt_slice(exc, nexc.max(0) as usize),
                crate::guard::opt_slice(preds, np),
                crate::guard::opt_slice(cf_ok, np),
                sift_pg_base::guard::opt_slice_mut(cf, np),
            )
        })
    }
}
pub(crate) fn scan_part_preds_impl(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    schema: &CSiftColSchema,
    part: &CSiftPart,
    exc: &[CVariantExcSummary],
    pp: &mut CPartPreds,
) -> Result<bool, SiftError> {
    pp.skip = ptr::null_mut();
    pp.sq = ptr::null_mut();
    pp.cf = ptr::null_mut();
    let info = CScanPgInfo::load(s);
    if info.npreds <= 0 {
        return Ok(true);
    }
    let np = info.npreds as usize;
    unsafe {
        let sq_ptr = pg_alloc_cur(np * size_of::<usize>(), true)?.cast::<*mut core::ffi::c_void>();
        let cf_ptr = pg_alloc_cur(np * size_of::<CSiftCfiltPred>(), false)?.cast::<CSiftCfiltPred>();
        sift_pg_base::guard::copy_opt(info.cf, cf_ptr, np);
        pp.sq = sq_ptr;
        pp.cf = cf_ptr;
        let preds = info.predicates();
        let cf_ok = sift_pg_base::guard::opt_slice(info.cf_ok, np);
        let cf_sl = sift_pg_base::guard::opt_slice_mut(cf_ptr, np);
        if !part_cfilt_typed(rel, part, schema, exc, preds, cf_ok, cf_sl)? {
            return Ok(false);
        }
        let skip_ptr = op_dispatch_ops::scan_skip_open(rel, part)?;
        pp.skip = skip_ptr.cast();
        if let Some(skip_ref) = skip_ptr.as_mut() {
            let sq_sl = sift_pg_base::guard::opt_slice_mut(sq_ptr, np);
            for (k, p) in preds.iter().enumerate() {
                let dc = cf_sl[k].part.cast::<crate::f2::storage::store::types_scan::CSiftDictPredCache>().as_ref();
                sq_sl[k] = op_dispatch_ops::scan_skip_query(s, schema, p.col, k, skip_ref, p, dc)?.cast();
            }
        }
    }
    Ok(true)
}
pub(crate) fn load_pred_chunks_impl(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    schema: &CSiftColSchema,
    lg: &mut CSiftLazyGranule,
    decided: &[bool],
) -> Result<(), SiftError> {
    let info = CScanPgInfo::load(s);
    let preds = info.predicates();
    let ld = unsafe { crate::guard::opt_slice(lg.loaded, schema.ncols() + 1) };
    let chunks = if preds.len() <= 16 {
        let (mut pcols, mut pnleaves) = ([0i32; 16], [0i32; 16]);
        for (i, p) in preds.iter().enumerate() {
            pcols[i] = p.col;
            pnleaves[i] = scan_col_flags(schema, p.col, Some(p)).0;
        }
        collect_pred_chunks(&pcols[..preds.len()], &pnleaves[..preds.len()], decided, ld)
    } else {
        let mut pcols = Vec::with_capacity(preds.len());
        let mut pnleaves = Vec::with_capacity(preds.len());
        for p in preds {
            pcols.push(p.col);
            pnleaves.push(scan_col_flags(schema, p.col, Some(p)).0);
        }
        collect_pred_chunks(&pcols, &pnleaves, decided, ld)
    };
    load_chunks_and_stat(rel, s, lg, &chunks)
}
pub(crate) fn load_payload_chunks_impl(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    lg: &mut CSiftLazyGranule,
    need_tids: bool,
) -> Result<(), SiftError> {
    let info = CScanPgInfo::load(s);
    let nloaded = lg.nchunks.max(0) as usize;
    let (rl, sl, ld) = unsafe {
        (
            crate::guard::opt_slice(info.ret_leaf, info.nret.max(0) as usize),
            crate::guard::opt_slice(info.sink_leaves, info.nsink_leaves.max(0) as usize),
            crate::guard::opt_slice(lg.loaded, nloaded),
        )
    };
    let chunks = collect_payload_chunks(need_tids, info.flag(FLG_HAS_SINK), rl, sl, ld);
    load_chunks_and_stat(rel, s, lg, &chunks)
}
pub unsafe extern "C" fn load_rest(
    rel: *mut sift_abi::HostRel,
    s: *const sift_abi::HostF2Scan,
    schema: *const CSiftColSchema,
    lg: *mut CSiftLazyGranule,
    decided: *const bool,
    need_tids: bool,
) {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_pg(Some(open), || {
            use sift_pg_base::view::{require_mut, require_ref};
            let s_ref = require_ref(s, "scan")?;
            let schema_ref = require_ref(schema, "schema")?;
            let lg_ref = require_mut(lg, "lazy granule")?;
            let np = CScanPgInfo::load(s_ref).npreds.max(0) as usize;
            let dec = crate::guard::opt_slice(decided, np);
            load_pred_chunks_impl(open, s_ref, schema_ref, lg_ref, dec)?;
            load_payload_chunks_impl(open, s_ref, lg_ref, need_tids)
        });
    }
}
fn partition_search_plan(
    parts: &[CSiftPartitionEntry],
    from: c_int,
    bound: Option<&[u8; SIFT_BOUND_BYTES]>,
    find_last: bool,
) -> c_int {
    if find_last {
        last_overlapping_partition(parts.len(), from.max(0) as usize, bound, |i| (&parts[i].key_lo, &parts[i].key_hi))
    } else {
        first_reaching_partition(parts.len(), bound, |i| (&parts[i].key_lo, &parts[i].key_hi)) as i32
    }
}
pub unsafe extern "C" fn sift_f2_first_reaching(plan: *const CPlanSnapshotPrefix, lo: *const u8) -> c_int {
    let (parts, bnd) = unsafe {
        let p = &*plan;
        (p.partitions(), lo.cast::<[u8; SIFT_BOUND_BYTES]>().as_ref())
    };
    partition_search_plan(parts, 0, bnd, false)
}
pub unsafe extern "C" fn sift_f2_last_overlapping(
    plan: *const CPlanSnapshotPrefix,
    from: c_int,
    hi: *const u8,
) -> c_int {
    let (parts, bnd) = unsafe {
        let p = &*plan;
        (p.partitions(), hi.cast::<[u8; SIFT_BOUND_BYTES]>().as_ref())
    };
    partition_search_plan(parts, from, bnd, true)
}
pub unsafe extern "C" fn sift_f2_part_wanted(
    s: *mut sift_abi::HostF2Scan,
    tv: *const CSiftPartTailView,
    d: *const CSiftPartDesc,
) -> bool {
    unsafe {
        let info = CScanPgInfo::load(&*s);
        let (desc, has_cd) = (&*d, (*tv).has_col_delta);
        let skip_sl = crate::guard::opt_slice(info.skip_gens, info.nskip_gens.max(0) as usize);
        (info.router.is_null()
            || sift_scope_router_wants_part(
                info.router.cast::<crate::storage::cube::scope::SiftScopeRouter>().as_ref(),
                desc.part_gen,
            ))
            && sift_f2_part_overlaps(d.cast(), info.keys_ptr.cast())
            && !part_skipped_bsearch(skip_sl, desc.part_gen)
            && !(crate::host::bindings().agg.sift_f2_scan_part_skip)(&*s, has_cd, desc)
    }
}
pub unsafe extern "C" fn sift_f2_select_entry(
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    keys: *const sift_abi::handles::SiftF2KeySet,
    time: *const CF2TimeWin,
    win: *mut CF2TimeWin,
) -> bool {
    unsafe {
        let flags = if (*tv).has_col_delta { crate::f2::storage::col_delta::cd_anchor_of(&*tv).flags } else { 0 };
        *win = sift_f2_time_window_clean_flags(flags, &*time);
        crate::storage::part::prune::entry_meets_keys(
            e.cast::<crate::storage::abi::structs::CSiftPartitionEntry>().as_ref(),
            keys.cast::<crate::storage::part::prune::CF2KeySet>().as_ref(),
        )
    }
}
pub unsafe extern "C" fn sift_f2_scan_count(scan: *mut sift_abi::HostIndexScan) {
    run_pg(None, || filters::count(unsafe { &*scan }));
}
pub unsafe extern "C" fn sift_f2_scan_plan_get(
    rel: *mut sift_abi::HostRel,
    s: *const sift_abi::HostF2Scan,
) -> *const CPlanSnapshotPrefix {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_pg_out(Some(open), ptr::null(), || op_dispatch_ops::scan_plan_hydrated_get_matching(open, &*s))
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_build_scan: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    exec_gran::part_open as *const (),
    exec_gran::part_open_slot as *const (),
    exec_gran::scan_span as *const (),
    exec_walk::scan_slab as *const (),
    exec_walk::sift_f2_scan_collect as *const (),
]);
