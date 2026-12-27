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

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::inline::{sift_agg_spec_part_is_table, sift_agg_spec_part_oid};
use crate::abi::pg_leaves::c_try;
use crate::abi::spec::{CSiftAggExplainStats, CSiftAggScanStats, CSiftAggSpec};
use crate::abi::vec::CSiftBatchSel;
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
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_core::sys::crt::osa_order::{sift_rs_osa_accum_fused_probe, sift_rs_osa_round_probe};
use sift_pg_core::sys::runtime::cpu_api::sift_simd_level_name;

use crate::abi::core_args::{
    CB_MISC_LEAF, CB_OSA_AGG_INFO, SiftCoreBArgs, cb_core, cb_explain, cb_scan,
};
use crate::common::{pg_list_len, pg_list_nth, pg_run_void};
use crate::pipe::exec::{pipe_new_inner, pipe_run_inner};

unsafe extern "C" {
    fn sift_cb_osa_round(
        ctx: *mut c_void,
        op: u32,
        a: u64,
        b: u64,
        c: i64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

// ============================================================================
// 1. OSA FP-contraction probes (`agg/osa/round.h`)
// ============================================================================

/// Returns `(prop, lerp)` FP-contraction flags for `percentile_cont` (`osa_round`).
pub fn osa_round_pair(array: bool) -> (bool, bool) {
    let mut prop = false;
    let mut lerp = false;
    // SAFETY: runs under `pg_rs_call`; `sift_cb_osa_round` wraps PG calls in `SIFT_HOST_TRY`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_osa_round_probe(
                ptr::null_mut(),
                sift_cb_osa_round,
                array,
                &mut prop,
                &mut lerp,
                eb,
            )
        });
    }
    (prop, lerp)
}

/// Returns whether `float8_accum` fuses its update (`osa_accum_fused`).
pub fn osa_accum_fused_val() -> bool {
    let mut fused = false;
    // SAFETY: runs under `pg_rs_call`; `sift_cb_osa_round` wraps PG calls in `SIFT_HOST_TRY`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_osa_accum_fused_probe(ptr::null_mut(), sift_cb_osa_round, &mut fused, eb)
        });
    }
    fused
}

// ============================================================================
// 2. EXPLAIN helpers (`agg/ffi.h` & `agg/exec/int.h`)
// ============================================================================

// `sift_cb_explain_op` opcodes
pub const EXP_OP_TEXT: u32 = 1;
pub const EXP_OP_INT: u32 = 2;
pub const EXP_OP_UINT: u32 = 3;
pub const EXP_OP_LIST_NEW_ADD: u32 = 4;
pub const EXP_OP_LIST_EMIT: u32 = 5;
pub const EXP_OP_STATE_SNAP: u32 = 6;
pub const EXP_OP_PREAMBLE: u32 = 7;
pub const EXP_OP_GROUPS_AND_AGGS: u32 = 8;
pub const EXP_OP_POST_GROUP: u32 = 9;
pub const EXP_OP_STAR_AND_GPU: u32 = 10;
pub const EXP_OP_PAR_AND_FINAL: u32 = 11;
pub const EXP_OP_DOC_MEMBERS: u32 = 12;
pub const EXP_OP_ATTNAME: u32 = 13;
pub const EXP_OP_REL_NAME: u32 = 14;
pub const EXP_OP_TOP_N_FETCHES: u32 = 15;
pub const EXP_OP_PAR_SUMMARY: u32 = 16;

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

fn explain_text(es: *mut c_void, label: &CStr, val: *const c_char) -> Result<(), SiftError> {
    let mut a = SiftCoreBArgs {
        p0: es,
        p1: label.as_ptr().cast_mut().cast::<c_void>(),
        p2: val.cast_mut().cast::<c_void>(),
        ..SiftCoreBArgs::default()
    };
    cb_explain(EXP_OP_TEXT, &mut a)
}

fn explain_int(es: *mut c_void, label: &CStr, val: i64) -> Result<(), SiftError> {
    let mut a = SiftCoreBArgs {
        p0: es,
        p1: label.as_ptr().cast_mut().cast::<c_void>(),
        i0: val,
        ..SiftCoreBArgs::default()
    };
    cb_explain(EXP_OP_INT, &mut a)
}

fn explain_uint(es: *mut c_void, label: &CStr, val: u64) -> Result<(), SiftError> {
    let mut a = SiftCoreBArgs {
        p0: es,
        p1: label.as_ptr().cast_mut().cast::<c_void>(),
        u0: val,
        ..SiftCoreBArgs::default()
    };
    cb_explain(EXP_OP_UINT, &mut a)
}

unsafe fn explain_doc_reads_inner(
    spec: *const CSiftAggSpec,
    desc: *mut c_void,
    es: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    let mut expansion: Vec<String> = Vec::new();
    if !sp.ext.is_null() {
        // SAFETY: `sp.ext` is valid when non-null.
        let ext = unsafe { &*sp.ext };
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
            let mut a = SiftCoreBArgs {
                p0: list,
                p1: cstr.as_ptr().cast_mut().cast::<c_void>(),
                ..SiftCoreBArgs::default()
            };
            cb_explain(EXP_OP_LIST_NEW_ADD, &mut a)?;
            list = a.p0;
        }
        let mut a = SiftCoreBArgs {
            p0: es,
            p1: c"Expansion".as_ptr().cast_mut().cast::<c_void>(),
            p2: list,
            ..SiftCoreBArgs::default()
        };
        cb_explain(EXP_OP_LIST_EMIT, &mut a)?;
    }
    if !sp.jmembers.is_null() {
        let nm = pg_list_len(sp.jmembers)?;
        if nm > 0 {
            let mut buf = String::new();
            for m in 1..=nm {
                let mut a = SiftCoreBArgs {
                    p0: spec.cast_mut().cast::<c_void>(),
                    p1: desc,
                    i0: m as i64,
                    ..SiftCoreBArgs::default()
                };
                cb_explain(EXP_OP_DOC_MEMBERS, &mut a)?;
                // p0 = attname, p1 = path List*, p2 = format_type_be(c.typid)
                if m > 1 {
                    buf.push_str(", ");
                }
                let att = unsafe { sift_pg_base::guard::cstr_or_empty(a.p0.cast::<c_char>()) };
                buf.push_str(att);
                let plen = pg_list_len(a.p1)?;
                for pi in 0..plen {
                    let elem = pg_list_nth(a.p1, pi)?;
                    let mut sa = SiftCoreBArgs {
                        p0: elem,
                        b0: true,
                        ..SiftCoreBArgs::default()
                    };
                    cb_explain(EXP_OP_DOC_MEMBERS, &mut sa)?;
                    let ks = unsafe { sift_pg_base::guard::cstr_or_empty(sa.p0.cast::<c_char>()) };
                    buf.push_str("['");
                    buf.push_str(ks);
                    buf.push_str("']");
                }
                let ty = unsafe { sift_pg_base::guard::cstr_or_empty(a.p2.cast::<c_char>()) };
                buf.push(' ');
                buf.push_str(ty);
            }
            let cstr = std::ffi::CString::new(buf).unwrap_or_default();
            explain_text(es, c"JSONB Fields Read", cstr.as_ptr())?;
        }
    }
    if !sp.ext.is_null() {
        // SAFETY: `sp.ext` is valid.
        let ext = unsafe { &*sp.ext };
        if ext.unnest && ext.elem.vread != 0 {
            let mut a = SiftCoreBArgs {
                p0: desc,
                i0: i64::from(ext.elem.attno - 1),
                ..SiftCoreBArgs::default()
            };
            cb_explain(EXP_OP_ATTNAME, &mut a)?;
            // SAFETY: `a.p1` is a NUL-terminated PG attribute name.
            let att = unsafe { sift_pg_base::guard::cstr_or_empty(a.p1.cast::<c_char>()) };
            let text = std::ffi::CString::new(format!("{att}.*.value")).unwrap_or_default();
            explain_text(es, c"Expanded Value Source", text.as_ptr())?;
        }
    }
    Ok(())
}

unsafe fn explain_parts_inner(spec: *const CSiftAggSpec, es: *mut c_void) -> Result<(), SiftError> {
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
    es: *mut c_void,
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
        let mut a = SiftCoreBArgs {
            u0: u64::from(oid),
            ..SiftCoreBArgs::default()
        };
        cb_explain(EXP_OP_REL_NAME, &mut a)?;
        explain_text(es, c"Derived Index", a.p0.cast::<c_char>())?;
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
    es: *mut c_void,
) {
    use sift_pg_base::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
    // SAFETY: runs under `pg_rs_call`; PG EXPLAIN calls run in `SIFT_HOST_TRY`.
    pg_run_void(|| unsafe {
        let mut snap = MaybeUninit::<ExplainStateSnap>::zeroed();
        let mut sa = SiftCoreBArgs {
            p0: node,
            p1: es,
            p2: snap.as_mut_ptr().cast::<c_void>(),
            ..SiftCoreBArgs::default()
        };
        cb_explain(EXP_OP_STATE_SNAP, &mut sa)?;
        let s = snap.assume_init();
        if !s.fallback.is_null() && (s.analyze || (s.eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0) {
            return explain_text(es, c"Aggregate Source", c"PostgreSQL".as_ptr());
        }
        let sp = &*s.spec;
        let st = &*s.stats;
        let heap_reread_rows = st.heap_reread_rows + s.par_heap_reread_rows;

        let mut pa = SiftCoreBArgs {
            p0: node,
            p1: es,
            ..SiftCoreBArgs::default()
        };
        c_try(|| {
            sift_agg_explain_index(
                es,
                sift_agg_spec_part_oid(sp, 0),
                sift_agg_spec_part_is_table(sp, 0),
            )
        })?;
        explain_parts_inner(s.spec, es)?;
        cb_explain(EXP_OP_PREAMBLE, &mut pa)?;
        if s.analyze && st.global_order_reads > 0 {
            explain_text(es, c"Read Order", c"Global index order".as_ptr())?;
            let mut fa = SiftCoreBArgs {
                p0: es,
                u0: st.global_order_fetches,
                ..SiftCoreBArgs::default()
            };
            cb_explain(EXP_OP_TOP_N_FETCHES, &mut fa)?;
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
            let mut ga = SiftCoreBArgs {
                p0: node,
                p1: ancestors,
                p2: es,
                b0: s.star_multipass,
                ..SiftCoreBArgs::default()
            };
            cb_explain(EXP_OP_GROUPS_AND_AGGS, &mut ga)?;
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
            ex.group_mode = sift_agg_group_mode(s.group.cast());
            ex.peak_mem_bytes = sift_agg_group_bytes(s.group.cast());
            ex.budget_mem_bytes = sift_agg_group_budget(s.group.cast());
            sift_agg_group_spill_stats(s.group.cast(), &mut ex.spill_count, &mut ex.spill_bytes);
            ex.spill_partitions = sift_agg_group_spill_parts(s.group.cast());
        }
        let mut pg_a = SiftCoreBArgs {
            p0: node,
            p1: es,
            u0: ex.spill_count,
            ..SiftCoreBArgs::default()
        };
        cb_explain(EXP_OP_POST_GROUP, &mut pg_a)?;
        explain_preagg_inner(s.spec, s.stats, es, s.analyze)?;
        if s.nsources > 0 {
            explain_doc_reads_inner(s.src0_spec, s.src0_desc, es)?;
        }
        if s.star_passes > 1 {
            explain_int(es, c"Lookup Passes", i64::from(s.star_passes))?;
        }
        if !s.star.is_null() {
            let kf = sift_agg_star_key_filters(s.star.cast());
            if kf > 0 {
                explain_int(es, c"Join Key Filters", i64::from(kf))?;
            }
            let (mut hits, mut built) = (0u32, 0u32);
            if sift_agg_star_cache(s.star.cast(), &mut hits, &mut built) {
                let msg = std::ffi::CString::new(format!("{hits} hit, {built} built"))
                    .unwrap_or_default();
                explain_text(es, c"Lookup Cache", msg.as_ptr())?;
            }
        }
        if s.star_shared > 0 {
            explain_int(es, c"Shared Lookup Relations", i64::from(s.star_shared))?;
        }
        let mut sg = SiftCoreBArgs {
            p0: node,
            p1: es,
            p2: if s.star.is_null() {
                ptr::null_mut()
            } else {
                sift_agg_star_found_stats(s.star.cast()).cast_mut().cast()
            },
            ..SiftCoreBArgs::default()
        };
        cb_explain(EXP_OP_STAR_AND_GPU, &mut sg)?;
        if !s.star.is_null() {
            let lr = sift_agg_star_leaf_reads(s.star.cast());
            if lr > 0 {
                explain_int(es, c"Parent Index Leaf Reads", lr as i64)?;
            }
        }
        sift_agg_explain_scan_stats(s.stats, &mut ex);
        let mut pf = SiftCoreBArgs {
            p0: node,
            p1: es,
            p2: (&raw mut ex).cast::<c_void>(),
            ..SiftCoreBArgs::default()
        };
        if !s.par.is_null() {
            cb_explain(EXP_OP_PAR_SUMMARY, &mut pf)?;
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
            let mut ca = SiftCoreBArgs {
                u1: 2,
                ..SiftCoreBArgs::default()
            };
            cb_core(CB_MISC_LEAF, &mut ca)?;
            let simd_name = sift_simd_level_name(ca.i0 as c_int);
            pf.p3 = simd_name.cast_mut().cast::<c_void>();
            cb_explain(EXP_OP_PAR_AND_FINAL, &mut pf)?;
        }
        Ok(())
    });
}

// ============================================================================
// 3. Open-scan driver (`agg/open_scan.h`, pub — zero external C callers)
// ============================================================================

pub const SCAN_OP_OPEN_SCAN_INIT: u32 = 1;
pub const SCAN_OP_OPEN_SCAN_OPEN_BQ: u32 = 2;
pub const SCAN_OP_OPEN_SCAN_OPEN_SRC: u32 = 3;
pub const SCAN_OP_OPEN_SCAN_NEXT: u32 = 4;
pub const SCAN_OP_OPEN_SCAN_BQ_FILTER: u32 = 5;
pub const SCAN_OP_OPEN_SCAN_CLOSE_SRC: u32 = 6;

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
    estate: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    stats: *mut CSiftAggScanStats,
) -> Result<(), SiftError> {
    // Allocate PG-backed SiftAggInput + OpenScanRunCtx via `SCAN_OP_OPEN_SCAN_INIT`.
    let mut init_a = SiftCoreBArgs {
        p0: estate,
        p1: heap,
        p2: index,
        ..SiftCoreBArgs::default()
    };
    cb_scan(SCAN_OP_OPEN_SCAN_INIT, &mut init_a)?;
    // p0 = &in (palloc0'd in CurrentMemoryContext), p1 = in.col, u0 = in.indexoid, i0 = in.ncols
    let inp = init_a.p0;
    let cols_ptr = init_a.p1.cast::<CSiftAggInCol>();
    let indexoid = init_a.u0 as u32;
    let mut os = Box::new(OpenScanRunCtx {
        ncols: init_a.i0 as c_int,
        indexoid,
        cols: cols_ptr,
        // SAFETY: `CSiftVec` is POD and zero-initializable.
        vec: unsafe { core::mem::zeroed() },
        fact: [ptr::null_mut(); OPEN_SCAN_MAX_COLS],
    });
    // SAFETY: binds slots for `spec` into `in.col`.
    let fits0 = unsafe {
        sift_rs_open_scan_bind_slots(
            cols_ptr,
            &mut os.ncols,
            spec,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if !fits0 {
        return Err(SiftError::Invariant {
            msg: format!(
                "the aggregate scan of relation {indexoid} reads more columns than a batch holds"
            ),
        });
    }
    let mut bq = ptr::null_mut();
    // SAFETY: `spec` is valid.
    if unsafe { !(*spec).vqual.is_null() } {
        let mut bqa = SiftCoreBArgs {
            p0: spec.cast_mut().cast::<c_void>(),
            p1: inp,
            p2: open_scan_bq_col as *const () as *mut c_void,
            p3: (&raw mut *os).cast::<c_void>(),
            ..SiftCoreBArgs::default()
        };
        cb_scan(SCAN_OP_OPEN_SCAN_OPEN_BQ, &mut bqa)?;
        bq = bqa.p0;
    }
    let ncols = os.ncols.max(0) as usize;
    let mut ftypes = [0u32; OPEN_SCAN_MAX_COLS];
    for (i, ft) in ftypes.iter_mut().enumerate().take(ncols) {
        // SAFETY: `i < ncols`.
        *ft = unsafe { (*cols_ptr.add(i)).r#type };
    }
    let cur_cx = unsafe { crate::abi::vec::sift_host_current_mcxt().cast::<c_void>() };
    // SAFETY: creates pipe and binds key/arg slots without `pg_rs_call`.
    let pipe = unsafe {
        pipe_new_inner(
            cur_cx,
            spec,
            group,
            ptr::null_mut(),
            os.ncols,
            ftypes.as_ptr(),
        )?
    };
    // SAFETY: binds pipe key/arg slots.
    let fits1 = unsafe {
        sift_rs_open_scan_bind_slots(
            cols_ptr,
            &mut os.ncols,
            spec,
            (*pipe).key_slot,
            (*pipe).arg_slot,
        )
    };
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
        p1: estate,
        p2: inp,
        i0: i64::from(os.ncols),
        ..SiftCoreBArgs::default()
    };
    cb_scan(SCAN_OP_OPEN_SCAN_OPEN_SRC, &mut oa)?;
    let src = oa.p0;

    let mut bs: CSiftBatchSel = unsafe { core::mem::zeroed() };
    let run_res: Result<(), SiftError> = (|| {
        loop {
            let mut na = SiftCoreBArgs {
                p0: src,
                p1: os.vec.as_mut_ptr().cast::<c_void>(),
                i0: i64::from(os.ncols),
                ..SiftCoreBArgs::default()
            };
            cb_scan(SCAN_OP_OPEN_SCAN_NEXT, &mut na)?;
            if !na.b0 {
                break;
            }
            let b_n = na.u0 as u16;
            let b_mask = na.p2.cast::<u64>();
            bs.n_raw = b_n;
            // SAFETY: `bs.mask` holds `VEC_WORDS` entries.
            bs.n_active = unsafe {
                sift_rs_build_batch_sel_mask(b_mask, b_n, bs.mask.as_mut_ptr(), &mut bs.all_active)
            };
            bs.has_sel = false;
            if !bq.is_null() {
                let mut fa = SiftCoreBArgs {
                    p0: bq,
                    p1: (&raw mut bs).cast::<c_void>(),
                    ..SiftCoreBArgs::default()
                };
                cb_scan(SCAN_OP_OPEN_SCAN_BQ_FILTER, &mut fa)?;
            }
            // SAFETY: `stats` is valid.
            unsafe {
                (*stats).batches += 1;
                (*stats).rows += u64::from(bs.n_active);
            }
            // SAFETY: runs pipe over `os.fact` and `bs` without `pg_rs_call`.
            unsafe {
                pipe_run_inner(pipe, os.fact.as_ptr().cast(), &mut bs)?;
            }
        }
        Ok(())
    })();

    let mut ca = SiftCoreBArgs {
        p0: src,
        ..SiftCoreBArgs::default()
    };
    let close_res = cb_scan(SCAN_OP_OPEN_SCAN_CLOSE_SRC, &mut ca);
    run_res?;
    close_res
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
    let mut ok = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        let mut args = SiftCoreBArgs {
            p0: a.cast_mut(),
            ..SiftCoreBArgs::default()
        };
        cb_core(CB_OSA_AGG_INFO, &mut args)?;
        ok = args.b0;
        Ok(())
    });
    ok
}

/// Prefix of `AggGenAgg` (`src/agg/gen/gen.h`) — wait: let's read `ga->hyp` via leaf
/// or check exact offset. Using `CB_OSA_ELIGIBLE` sub-op avoids duplicating `AggGenAgg` layout.
///
/// # Safety
/// `ga` and `nulls` must be valid.
pub unsafe extern "C" fn agg_osa_takes(ga: *const c_void, nulls: *const bool) -> bool {
    let mut a = SiftCoreBArgs {
        p0: ga.cast_mut(),
        b0: true,
        ..SiftCoreBArgs::default()
    };
    let _ = cb_core(CB_OSA_AGG_INFO, &mut a);
    // SAFETY: `nulls` points to at least 1 `bool`.
    a.b0 || unsafe { !*nulls }
}
