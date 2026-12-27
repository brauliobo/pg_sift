//! Direct Rust implementations replacing `src/host_pg/agg_exec_shells_ext.c`:
//! OSA FP-contraction probes (`osa_round`, `osa_accum_fused`), `exec_agg_explain`,
//! `sift_agg_explain_{doc_reads,parts,preagg}`, `sift_agg_open_scan_run`,
//! `sift_agg_osa_eligible`, and `agg_osa_takes`.

use crate::host::sift_agg_star_cache;
use crate::host::sift_agg_star_found_stats;
use crate::host::sift_agg_star_key_filters;
use crate::host::sift_agg_star_leaf_reads;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{HostRel, PgExplainState, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::inline::{sift_agg_spec_part_is_table, sift_agg_spec_part_oid};
use crate::abi::pg_leaves::c_try;
use crate::abi::spec::{CSiftAggExplainStats, CSiftAggScanStats, CSiftAggSpec};
use crate::abi::vec::CSiftBatchSel;
use crate::common::pg_run;
use crate::group::summary::{
    sift_agg_group_budget, sift_agg_group_bytes, sift_agg_group_mode, sift_agg_group_spill_parts,
    sift_agg_group_spill_stats,
};
use crate::host::sift_agg_explain_index;
use crate::host::sift_agg_explain_parallel_strategy;
use crate::host::sift_rs_build_batch_sel_mask;
use crate::scan::open::{CSiftAggInCol, sift_rs_open_scan_bind_slots, sift_rs_open_scan_slot_of};
use crate::scan::stats::{sift_agg_explain_scan_stats, sift_rs_explain_merge_budget};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::topn::rows::{sift_agg_rows_coded_out, sift_agg_rows_simd_pruned};
use crate::topn::topk_run::sift_agg_topk_run_dropped;
use sift_col_am::osa::{osa_accum_fused_cached, osa_round_cached};
use sift_pg_core::sys::runtime::cpu_api::sift_simd_level_name;

use crate::abi::core_args::{SiftCoreBArgs, cb_scan};
use crate::common::{pg_list_len, pg_list_nth, pg_run_void};
use crate::pipe::exec::{pipe_new_inner, pipe_run_inner};

unsafe extern "C" {
    fn sift_osa_sample(
        arr: bool,
        frac: f64,
        n: i32,
        zeros: i32,
        lo: f64,
        hi: f64,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_osa_accum(out: *mut f64, err: *mut SiftErrBuf) -> SiftStatus;
}
pub fn osa_round_pair(array: bool) -> (bool, bool) {
    pg_run((false, false), || {
        let flags = osa_round_cached(array, |arr, frac, n, zeros, lo, hi| {
            // SAFETY: The guarded sample writes one double into the caller's stack slot.
            let out = sift_pg_base::guard::host_out(0.0, |out, err| unsafe {
                sift_osa_sample(arr, frac, n, zeros, lo, hi, out, err)
            })?;
            Ok(out)
        })?;
        Ok((flags.prop, flags.lerp))
    })
}
pub fn osa_accum_fused_val() -> bool {
    pg_run(false, || {
        osa_accum_fused_cached(|| {
            // SAFETY: The guarded accumulator writes one double into the caller's stack slot.
            let out =
                sift_pg_base::guard::host_out(0.0, |out, err| unsafe { sift_osa_accum(out, err) })?;
            Ok(out)
        })
    })
}
// ============================================================================
// 2. EXPLAIN helpers (`agg/ffi.h` & `agg/exec/int.h`)
// ============================================================================

use crate::abi::pg_sys::{
    ExplainPropertyInteger, ExplainPropertyList, ExplainPropertyText, ExplainPropertyUInteger,
    lappend, pstrdup,
};
use crate::pg::externs::get_rel_name;

unsafe extern "C" {
    fn sift_ordered_eligible(agg: *const c_void) -> bool;
    fn sift_ordered_hypothetical(agg: *const c_void) -> bool;
    fn sift_active_simd() -> c_int;
    fn sift_explain_snapshot(
        node: *mut c_void,
        es: *mut PgExplainState,
        snap: *mut ExplainStateSnap,
    );
    fn sift_explain_member(
        sp: *const CSiftAggSpec,
        desc: *mut c_void,
        index: c_int,
        name: *mut *const c_char,
        path: *mut *mut c_void,
        ty: *mut *const c_char,
    );
    fn sift_explain_string(elem: *const c_void) -> *const c_char;
    fn sift_explain_attribute(desc: *mut c_void, index: c_int) -> *const c_char;
    fn sift_explain_sources(node: *mut c_void, es: *mut PgExplainState);
    fn sift_explain_aggregates(node: *mut c_void, ancestors: *mut c_void, es: *mut PgExplainState);
    fn sift_explain_group_stats(node: *mut c_void, es: *mut PgExplainState, spills: u64);
    fn sift_explain_devices(node: *mut c_void, es: *mut PgExplainState, found: *const c_void);
}

/// Snapshot of `SiftAggState` + `ExplainState` fields read by `exec_agg_explain`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ExplainStateSnap {
    pub spec: *const CSiftAggSpec,
    pub stats: *const CSiftAggScanStats,
    pub fallback: *mut c_void,
    pub par: *mut c_void,
    pub rows: *mut c_void,
    pub topk: *mut c_void,
    pub group: *mut c_void,
    pub order: *mut c_void,
    pub star: *mut c_void,
    pub exec_budget_total: u64,
    pub exec_budget_peak: u64,
    pub exec_budget_comp_peak: *const u64,
    pub src0_desc: *mut c_void,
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

fn explain_text(
    es: *mut PgExplainState,
    label: &CStr,
    val: *const c_char,
) -> Result<(), SiftError> {
    unsafe { c_try(|| ExplainPropertyText(label.as_ptr(), val, es)) }
}

fn explain_int(es: *mut PgExplainState, label: &CStr, val: i64) -> Result<(), SiftError> {
    unsafe { c_try(|| ExplainPropertyInteger(label.as_ptr(), ptr::null(), val, es)) }
}

fn explain_uint(es: *mut PgExplainState, label: &CStr, val: u64) -> Result<(), SiftError> {
    unsafe { c_try(|| ExplainPropertyUInteger(label.as_ptr(), ptr::null(), val, es)) }
}

unsafe fn explain_doc_reads_inner(
    spec: *const CSiftAggSpec,
    desc: *mut c_void,
    es: *mut PgExplainState,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sp = &*spec;
        let mut expansion: Vec<String> = Vec::new();
        if !sp.ext.is_null() {
            let ext = &*sp.ext;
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
                        return Err(SiftError::Invariant {
                            msg: "invalid lateral expansion".into(),
                        });
                    }
                };
                let prefix = if ext.elem.left {
                    "Left lateral"
                } else {
                    "Lateral"
                };
                expansion.push(format!("{prefix} {name}"));
            }
            if ext.series.lo > 0 {
                expansion.push(if ext.series.left {
                    "Left lateral generate_series".to_owned()
                } else {
                    "Lateral generate_series".to_owned()
                });
            }
        }
        if !expansion.is_empty() {
            let mut list = ptr::null_mut();
            for item in &expansion {
                let cstr = std::ffi::CString::new(item.as_str()).unwrap_or_default();
                list = c_try(|| lappend(list, pstrdup(cstr.as_ptr()).cast()))?;
            }
            c_try(|| ExplainPropertyList(c"Expansion".as_ptr(), list.cast(), es))?;
        }
        if !sp.jmembers.is_null() {
            let nm = pg_list_len(sp.jmembers.cast())?;
            if nm > 0 {
                let mut buf = String::new();
                for m in 1..=nm {
                    let mut name = ptr::null();
                    let mut path = ptr::null_mut();
                    let mut ty = ptr::null();

                    c_try(|| {
                        sift_explain_member(spec, desc, m as c_int, &mut name, &mut path, &mut ty)
                    })?;
                    if m > 1 {
                        buf.push_str(", ");
                    }
                    let att = sift_pg_base::guard::cstr_or_empty(name);
                    buf.push_str(att);
                    let plen = pg_list_len(path.cast())?;
                    for pi in 0..plen {
                        let elem = pg_list_nth(path.cast(), pi)?;
                        let ks = sift_pg_base::guard::cstr_or_empty(sift_explain_string(elem));
                        buf.push_str("['");
                        buf.push_str(ks);
                        buf.push_str("']");
                    }
                    let ty = sift_pg_base::guard::cstr_or_empty(ty);
                    buf.push(' ');
                    buf.push_str(ty);
                }
                let cstr = std::ffi::CString::new(buf).unwrap_or_default();
                explain_text(es, c"JSONB Fields Read", cstr.as_ptr())?;
            }
        }
        if !sp.ext.is_null() {
            let ext = &*sp.ext;
            if ext.unnest && ext.elem.vread != 0 {
                let att = sift_pg_base::guard::cstr_or_empty(sift_explain_attribute(
                    desc,
                    c_int::from(ext.elem.attno) - 1,
                ));
                let text = std::ffi::CString::new(format!("{att}.*.value")).unwrap_or_default();
                explain_text(es, c"Expanded Value Source", text.as_ptr())?;
            }
        }
        Ok(())
    }
}

unsafe fn explain_parts_inner(
    spec: *const CSiftAggSpec,
    es: *mut PgExplainState,
) -> Result<(), SiftError> {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    if sp.nparts == 0 {
        return Ok(());
    }
    let parts_none = i64::from(sp.parts_none);
    explain_int(
        es,
        c"Partitions Considered",
        i64::from(sp.nparts) - parts_none,
    )?;
    let removed = i64::from(sp.parts_removed) + parts_none;
    if removed > 0 {
        explain_int(es, c"Partitions Removed", removed)?;
    }
    if sp.part_finish {
        explain_text(es, c"Group Finalization", c"Per partition".as_ptr())?;
    }
    Ok(())
}

unsafe fn explain_preagg_inner(
    spec: *const CSiftAggSpec,
    stats: *const CSiftAggScanStats,
    es: *mut PgExplainState,
    analyze: bool,
) -> Result<(), SiftError> {
    // SAFETY: `spec` and `stats` are valid.
    let (sp, st) = unsafe { (&*spec, &*stats) };
    let oid = if st.derived_preagg_oid != 0 {
        st.derived_preagg_oid
    } else {
        sp.derived_preagg
    };
    if oid != 0 && (!analyze || st.derived_preagg_used) {
        let name = unsafe { c_try(|| get_rel_name(oid))? };
        explain_text(es, c"Derived Index", name)?;
    }
    Ok(())
}

/// Emits EXPLAIN properties for a `SiftAggState` (`exec_agg_explain`).
///
/// # Safety
/// `node`, `ancestors`, and `es` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn exec_agg_explain(
    node: *mut c_void,
    ancestors: *mut c_void,
    es: *mut PgExplainState,
) {
    use sift_pg_base::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
    // SAFETY: runs under `pg_rs_call`; PG EXPLAIN calls run in `SIFT_HOST_TRY`.
    pg_run_void(|| unsafe {
        let mut snap = MaybeUninit::<ExplainStateSnap>::zeroed();
        sift_explain_snapshot(node, es, snap.as_mut_ptr());
        let s = snap.assume_init();
        if !s.fallback.is_null() && (s.analyze || (s.eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0) {
            return explain_text(es, c"Aggregate Source", c"PostgreSQL".as_ptr());
        }
        let sp = &*s.spec;
        let st = &*s.stats;
        let heap_reread_rows = st.heap_reread_rows + s.par_heap_reread_rows;

        c_try(|| {
            sift_agg_explain_index(
                es,
                sift_agg_spec_part_oid(sp, 0),
                sift_agg_spec_part_is_table(sp, 0),
            )
        })?;
        explain_parts_inner(s.spec, es)?;
        c_try(|| sift_explain_sources(node, es))?;
        if s.analyze && st.global_order_reads > 0 {
            explain_text(es, c"Read Order", c"Global index order".as_ptr())?;
            c_try(|| {
                crate::topn::node_exec::sift_agg_topn_explain_fetches(es, st.global_order_fetches)
            })?;
        }
        if s.analyze && st.run_heads > 0 {
            explain_uint(
                es,
                c"Storage Units Answered From Ordered Run Heads",
                st.run_heads,
            )?;
        }
        if s.analyze && !s.rows.is_null() {
            let coded = sift_agg_rows_coded_out(s.rows.cast());
            if coded > 0 {
                explain_uint(es, c"Rows Skipped Using Encoded Sort Keys", coded)?;
            }
            if s.verbose {
                let simd_pruned = sift_agg_rows_simd_pruned(s.rows.cast());
                if simd_pruned > 0 {
                    explain_uint(es, c"Top-N SIMD Pruned Rows", simd_pruned)?;
                }
            }
        }
        if !sp.rows {
            c_try(|| sift_explain_aggregates(node, ancestors, es))?;
            if s.analyze && (!s.topk.is_null() || (!s.par.is_null() && sp.topk > 0)) {
                let dropped = if s.par_ran {
                    s.par_topk_dropped
                } else if !s.topk.is_null() {
                    sift_agg_topk_run_dropped(s.topk.cast())
                } else {
                    0
                };
                explain_uint(es, c"Groups Dropped By Top-N", dropped)?;
            }
        }
        if sp.text_indexoid != 0 && s.analyze {
            explain_int(es, c"Candidate Row Batches", st.chunks as i64)?;
            explain_int(es, c"Candidate Tuple IDs", st.bridge_tids as i64)?;
            explain_int(es, c"Candidate Rows Read", st.bridge_rows as i64)?;
        }
        let has_unnest = !sp.ext.is_null() && (*sp.ext).unnest;
        if s.analyze && (has_unnest || !sp.jmembers.is_null() || heap_reread_rows > 0) {
            explain_uint(es, c"Rows Reread From Heap", heap_reread_rows)?;
        }
        let mut ex: CSiftAggExplainStats = core::mem::zeroed();
        if !s.group.is_null() {
            ex.group_mode = sift_agg_group_mode(s.group);
            ex.peak_mem_bytes = sift_agg_group_bytes(s.group);
            ex.budget_mem_bytes = sift_agg_group_budget(s.group);
            sift_agg_group_spill_stats(s.group, &mut ex.spill_count, &mut ex.spill_bytes);
            ex.spill_partitions = sift_agg_group_spill_parts(s.group);
        }
        c_try(|| sift_explain_group_stats(node, es, ex.spill_count))?;
        explain_preagg_inner(s.spec, s.stats, es, s.analyze)?;
        if s.nsources > 0 {
            explain_doc_reads_inner(s.src0_spec, s.src0_desc, es)?;
        }
        if s.star_passes > 1 {
            explain_int(es, c"Lookup Passes", i64::from(s.star_passes))?;
        }
        if !s.star.is_null() {
            let kf = sift_agg_star_key_filters(s.star);
            if kf > 0 {
                explain_int(es, c"Join Key Filters", i64::from(kf))?;
            }
            let (mut hits, mut built) = (0u32, 0u32);
            if sift_agg_star_cache(s.star, &mut hits, &mut built) {
                let msg = std::ffi::CString::new(format!("{hits} hit, {built} built"))
                    .unwrap_or_default();
                explain_text(es, c"Lookup Cache", msg.as_ptr())?;
            }
        }
        if s.star_shared > 0 {
            explain_int(es, c"Shared Lookup Relations", i64::from(s.star_shared))?;
        }
        c_try(|| {
            sift_explain_devices(
                node,
                es,
                if s.star.is_null() {
                    ptr::null()
                } else {
                    sift_agg_star_found_stats(s.star)
                },
            )
        })?;
        if !s.star.is_null() {
            let lr = sift_agg_star_leaf_reads(s.star);
            if lr > 0 {
                explain_int(es, c"Parent Index Leaf Reads", lr as i64)?;
            }
        }
        sift_agg_explain_scan_stats(s.stats, &mut ex);
        if !s.par.is_null() {
            crate::par::node_exec::sift_agg_par_node_explain(s.par.cast(), &mut ex);
            ex.par_strategy = sift_agg_explain_parallel_strategy(sp.par_strategy);
            explain_text(es, c"Parallel Strategy", ex.par_strategy)?;
        }
        sift_rs_explain_merge_budget(
            &mut ex,
            s.exec_budget_total,
            s.exec_budget_peak,
            s.exec_budget_comp_peak,
            sp.derived_preagg,
        );
        if s.verbose && !sp.serial_because.is_null() {
            explain_text(es, c"Parallel Restriction", sp.serial_because)?;
        }
        if s.analyze {
            let simd_name = sift_simd_level_name(sift_active_simd());
            c_try(|| crate::host::sift_agg_explain(es, &mut ex, simd_name, 0, 0))?;
        }
        Ok(())
    });
}

// ============================================================================
// 3. Open-scan driver (`agg/open_scan.h`, pub — zero external C callers)
// ============================================================================

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum OrderedSetScanOp {
    OpenScanInit = 1,
    OpenScanOpenBq = 2,
    OpenScanOpenSrc = 3,
    OpenScanNext = 4,
    OpenScanBqFilter = 5,
    OpenScanCloseSrc = 6,
}

const OPEN_SCAN_MAX_COLS: usize = 256;

#[repr(C)]
struct OpenScanRunCtx {
    ncols: c_int,
    indexoid: u32,
    cols: *mut CSiftAggInCol,
    vec: [CSiftVec; OPEN_SCAN_MAX_COLS],
    fact: [*mut CSiftVec; OPEN_SCAN_MAX_COLS],
}

unsafe extern "C" fn open_scan_bq_col(
    arg: *mut c_void,
    c: *const CSiftAggInCol,
) -> *const CSiftVec {
    // SAFETY: `arg` points to `OpenScanRunCtx` live for the duration of `open_scan_run`.
    unsafe {
        let os = &mut *arg.cast::<OpenScanRunCtx>();
        let sl = sift_rs_open_scan_slot_of(os.cols, &mut os.ncols, c);
        if sl < 0 {
            let oid = os.indexoid;
            pg_run_void(|| {
                Err(SiftError::Invariant {
                    msg: format!(
                        "the aggregate scan of relation {oid} reads more columns than a batch holds"
                    ),
                })
            });
            unreachable!();
        }
        &raw const os.vec[sl as usize]
    }
}

/// Runs a batch-source scan over an index or table without zone-scan ops.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn open_scan_run_inner(
    spec: *const CSiftAggSpec,
    group: *mut c_void,
    ops: *const c_void,
    estate: *mut sift_abi::PgExecutorState,
    heap: *mut HostRel,
    index: *mut HostRel,
    stats: *mut CSiftAggScanStats,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        // Allocate PG-backed SiftAggInput + OpenScanRunCtx via `OrderedSetScanOp::OpenScanInit as u32`.
        let mut init_a = SiftCoreBArgs {
            p0: estate.cast(),
            p1: heap.cast(),
            p2: index.cast(),
            ..SiftCoreBArgs::default()
        };
        cb_scan(OrderedSetScanOp::OpenScanInit as u32, &mut init_a)?;
        // p0 = &in (palloc0'd in CurrentMemoryContext), p1 = in.col, u0 = in.indexoid, i0 = in.ncols
        let inp = init_a.p0;
        let cols_ptr = init_a.p1.cast::<CSiftAggInCol>();
        let indexoid = init_a.u0 as u32;
        let mut os = Box::new(OpenScanRunCtx {
            ncols: init_a.i0 as c_int,
            indexoid,
            cols: cols_ptr,
            vec: core::mem::zeroed(),
            fact: [ptr::null_mut(); OPEN_SCAN_MAX_COLS],
        });
        let fits0 = sift_rs_open_scan_bind_slots(
            cols_ptr,
            &mut os.ncols,
            spec,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        if !fits0 {
            return Err(SiftError::Invariant {
                msg: format!(
                    "the aggregate scan of relation {indexoid} reads more columns than a batch holds"
                ),
            });
        }
        let mut bq = ptr::null_mut();
        if !(*spec).vqual.is_null() {
            let mut bqa = SiftCoreBArgs {
                p0: spec.cast_mut().cast::<c_void>(),
                p1: inp,
                p2: open_scan_bq_col as *const () as *mut c_void,
                p3: (&raw mut *os).cast::<c_void>(),
                ..SiftCoreBArgs::default()
            };
            cb_scan(OrderedSetScanOp::OpenScanOpenBq as u32, &mut bqa)?;
            bq = bqa.p0;
        }
        let ncols = os.ncols.max(0) as usize;
        let mut ftypes = [0u32; OPEN_SCAN_MAX_COLS];
        for (i, ft) in ftypes.iter_mut().enumerate().take(ncols) {
            *ft = (*cols_ptr.add(i)).r#type;
        }
        let cur_cx = crate::abi::vec::sift_host_current_mcxt().cast::<c_void>();
        let pipe = pipe_new_inner(
            cur_cx,
            spec,
            group,
            ptr::null_mut(),
            os.ncols,
            ftypes.as_ptr(),
        )?;
        let fits1 = sift_rs_open_scan_bind_slots(
            cols_ptr,
            &mut os.ncols,
            spec,
            (*pipe).key_slot,
            (*pipe).arg_slot,
        );
        if !fits1 {
            return Err(SiftError::Invariant {
                msg: format!(
                    "the aggregate scan of relation {indexoid} reads more columns than a batch holds"
                ),
            });
        }
        for i in 0..ncols {
            os.fact[i] = &raw mut os.vec[i];
        }
        // Sync os.ncols back into `in.ncols` and open source.
        let mut oa = SiftCoreBArgs {
            p0: ops.cast_mut(),
            p1: estate.cast(),
            p2: inp,
            i0: i64::from(os.ncols),
            ..SiftCoreBArgs::default()
        };
        cb_scan(OrderedSetScanOp::OpenScanOpenSrc as u32, &mut oa)?;
        let src = oa.p0;

        let mut bs: CSiftBatchSel = core::mem::zeroed();
        let run_res: Result<(), SiftError> = (|| {
            loop {
                let mut na = SiftCoreBArgs {
                    p0: src,
                    p1: os.vec.as_mut_ptr().cast::<c_void>(),
                    i0: i64::from(os.ncols),
                    ..SiftCoreBArgs::default()
                };
                cb_scan(OrderedSetScanOp::OpenScanNext as u32, &mut na)?;
                if !na.b0 {
                    break;
                }
                let b_n = na.u0 as u16;
                let b_mask = na.p2.cast::<u64>();
                bs.n_raw = b_n;
                bs.n_active = sift_rs_build_batch_sel_mask(
                    b_mask,
                    b_n,
                    bs.mask.as_mut_ptr(),
                    &mut bs.all_active,
                );
                bs.has_sel = false;
                if !bq.is_null() {
                    let mut fa = SiftCoreBArgs {
                        p0: bq,
                        p1: (&raw mut bs).cast::<c_void>(),
                        ..SiftCoreBArgs::default()
                    };
                    cb_scan(OrderedSetScanOp::OpenScanBqFilter as u32, &mut fa)?;
                }

                (*stats).batches += 1;
                (*stats).rows += u64::from(bs.n_active);

                pipe_run_inner(pipe, os.fact.as_ptr(), &mut bs)?;
            }
            Ok(())
        })();

        let mut ca = SiftCoreBArgs {
            p0: src,
            ..SiftCoreBArgs::default()
        };
        let close_res = cb_scan(OrderedSetScanOp::OpenScanCloseSrc as u32, &mut ca);
        run_res?;
        close_res
    }
}

// ============================================================================
// 4. Ordered-set / hypothetical-set eligibility (`agg/osa/ffi.h`)
// ============================================================================

/// Checks whether `Aggref *a` is an eligible ordered-set or hypothetical-set aggregate
/// (`sift_agg_osa_eligible`).
///
/// # Safety
/// `a` must be a valid PG `Aggref *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_osa_eligible(a: *const c_void) -> bool {
    unsafe { sift_ordered_eligible(a) }
}

/// # Safety
/// `ga` and `nulls` must be valid.
pub unsafe extern "C" fn agg_osa_takes(ga: *const c_void, nulls: *const bool) -> bool {
    unsafe { sift_ordered_hypothetical(ga) || !*nulls }
}
