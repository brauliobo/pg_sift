//! Rust migration of `src/col/f2/agg/zones.c` (part 1):
//! OR / range / network / star-join / time-bound zone tests (`sift_f2_agg_zone_tests`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::col::{
    SIFT_COL_CMP_GE, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COLD_NET, SIFT_COLD_SHAPE,
    SIFT_COLS_INT, SIFT_COLS_VAR,
};
use sift_abi::{HostRel, SiftErrBuf};

use super::CSiftColPrune;
use crate::common::{err_failed, err_status, host_alloc_in};
use crate::preagg::core::host::sift_host_current_mcxt;
use crate::scan::batch::bound_preds_rust;
use crate::scan::fill::pg_scan::CF2ScanRelMeta;
use crate::scan::fill::pg_scan::pg_list_len;
use crate::scan::fill::pg_scan::pg_list_nth;
use crate::scan::fill::pg_scan::sift_pg_scan_rel_meta;
use crate::scan::fill::pg_scan::sift_pg_zones_eval_op;
use crate::scan::fill::pg_scan::sift_pg_zones_or_and_ranges;
use crate::source::qual_dim::{sift_r3_rs_agg_range_test, sift_r3_rs_agg_time_bound_zones};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_plan::plan::abi::star::{CSiftStarPush, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_core::sys::root::col::abi::SiftColWTest;
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue,
};
use sift_pg_table::col::api::SiftColSchema;
use sift_pg_table::col_am::preds::sift_col_shape_op;

use crate::consts::F2_MAX_SCAN_BOUNDS;

use sift_pg_base::abi::consts::{SSP_EXACT, SSP_RANGE_LIST};
use sift_pg_base::abi::consts_shared::SIFT_COL_SHAPE_INET;
use sift_pg_base::abi::consts_shared::SIFT_COL_SHAPE_RANGE;
use sift_pg_f2_storage::consts::SIFT_AGG_MAX_SETS;

/// C-ABI mirror of `SiftAggRange` (`src/agg/vexpr.h`, 264 bytes).
use sift_pg_agg_exec::periodic::CSiftAggRange;

/// C-ABI mirror of `SiftAggRangeSet` (`src/agg/vexpr.h`, 24 bytes).
use sift_pg_agg_exec::periodic::CSiftAggRangeSet;

pub(crate) use crate::scan::batch::bridge::CSiftColRelPrefix;

const _: () = {
    assert!(size_of::<CSiftAggRange>() == 264);
    assert!(size_of::<CSiftAggRangeSet>() == 24);
    assert!(core::mem::offset_of!(CSiftColRelPrefix, schema) == 8);
    assert!(core::mem::offset_of!(CSiftColRelPrefix, first) == 704);
};

#[inline]
pub(crate) const fn col_def_is_wide(d: &SiftColDef) -> bool {
    d.store == SIFT_COLS_VAR
}

#[inline]
const fn col_def_shape(d: &SiftColDef) -> u32 {
    if (d.flags & SIFT_COLD_SHAPE) == 0 {
        0
    } else if (d.flags & SIFT_COLD_NET) != 0 {
        SIFT_COL_SHAPE_INET as u32
    } else if d.lanes == 3 {
        SIFT_COL_SHAPE_RANGE as u32
    } else {
        0
    }
}

#[inline]
pub(crate) fn zero_prune() -> CSiftColPrune {
    // SAFETY: `CSiftColPrune` is a C POD struct of pointers, ints, and bools.
    unsafe { core::mem::zeroed() }
}

#[inline]
pub(crate) fn index_col(in_r: &CSiftAggInput, att: i16) -> c_int {
    for i in 0..(in_r.nkeys.max(0) as usize) {
        if in_r.keys[i] == att {
            return i as c_int;
        }
    }
    -1
}

#[inline]
fn alloc_ge_le_preds(leaf: c_int, lo: i64, hi: i64) -> *mut SiftColPred {
    // SAFETY: allocates 2 `SiftColPred` and 2 `SiftColValue` in `CurrentMemoryContext`.
    unsafe {
        let preds = host_alloc_in(ptr::null_mut(), 2 * size_of::<SiftColPred>(), 8, false)
            .cast::<SiftColPred>();
        let vals = host_alloc_in(ptr::null_mut(), 2 * size_of::<SiftColValue>(), 8, true)
            .cast::<SiftColValue>();
        (*vals).v = SiftColValUnion { i: lo };
        (*vals.add(1)).v = SiftColValUnion { i: hi };
        *preds = SiftColPred {
            col: leaf,
            op: SIFT_COL_CMP_GE,
            nvals: 1,
            vals,
            collid: 0,
            exc_pass: false,
        };
        *preds.add(1) = SiftColPred {
            col: leaf,
            op: SIFT_COL_CMP_LE,
            nvals: 1,
            vals: vals.add(1),
            collid: 0,
            exc_pass: false,
        };
        preds
    }
}

unsafe fn range_test(
    in_r: &CSiftAggInput,
    first: *const c_int,
    r: &CSiftAggRange,
    out: &mut CSiftColPrune,
) -> bool {
    // SAFETY: `in_r`, `first`, `out` are valid; allocates in `CurrentMemoryContext`.
    unsafe {
        let nb = r.nbounds.max(0) as usize;
        let preds = host_alloc_in(ptr::null_mut(), 3 * nb * size_of::<SiftColPred>(), 8, false)
            .cast::<SiftColPred>();
        let vals = host_alloc_in(ptr::null_mut(), 3 * nb * size_of::<SiftColValue>(), 8, true)
            .cast::<SiftColValue>();
        let mut leaf = [0i32; F2_MAX_SCAN_BOUNDS];
        for b in 0..nb {
            let att = in_r.col[r.bound[b].slot as usize].attno as usize;
            leaf[b] = *first.add(att);
        }
        let n = bound_preds_rust(r.bound.as_ptr(), leaf.as_ptr(), r.nbounds, preds, vals);
        let mut z = zero_prune();
        z.preds = preds.cast();
        z.npreds = n;
        *out = z;
        n > 0
    }
}

unsafe fn net_ways(
    index: *mut HostRel,
    cr: &CSiftColRelPrefix,
    in_r: &CSiftAggInput,
    q: *const c_void,
    ways: &mut Vec<CSiftColPrune>,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `index`, `cr`, `q` are valid PG objects.
    unsafe {
        let mut is_or = false;
        let mut args_or_vals: *mut c_void = ptr::null_mut();
        let mut nvals: c_int = 0;
        let mut info = [0u32; 3];
        if !sift_pg_zones_eval_op(
            9,
            index.cast(),
            q,
            info.as_mut_ptr().cast(),
            0,
            0,
            0,
            0,
            ptr::addr_of_mut!(is_or).cast(),
            ptr::addr_of_mut!(args_or_vals).cast(),
            ptr::addr_of_mut!(nvals).cast(),
            err,
        ) || err_failed(err)
        {
            return false;
        }
        if is_or {
            let len = pg_list_len(args_or_vals.cast());
            for idx in 0..len {
                let arm = pg_list_nth(args_or_vals.cast(), idx);
                if !net_ways(index, cr, in_r, arm, ways, err) {
                    return false;
                }
            }
            return true;
        }
        let (opno, vartype, varattno) = (info[0], info[1], info[2] as i16);
        let col = index_col(in_r, varattno);
        if col < 0 {
            return false;
        }
        let leaf = *cr.first.add((col + 1) as usize) as usize;
        let def = &*(*cr.schema).cols.add(leaf);
        if col_def_shape(def) != SIFT_COL_SHAPE_INET as u32 {
            return false;
        }
        let mut strat: c_int = 0;
        let _ = sift_pg_zones_eval_op(
            8,
            index.cast(),
            ptr::null(),
            ptr::null(),
            opno,
            0,
            col,
            0,
            ptr::addr_of_mut!(strat).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
        return_on_error!(err, false);
        let shop = sift_col_shape_op(def, strat as u16);
        if shop == 0 {
            return false;
        }
        let vals = args_or_vals.cast::<u64>();
        for i in 0..(nvals.max(0) as usize) {
            let t = host_alloc_in(ptr::null_mut(), size_of::<SiftColWTest>(), 8, true)
                .cast::<SiftColWTest>();
            (crate::host().sift_col_shape_test)(
                ptr::from_ref(def),
                vartype,
                shop,
                *vals.add(i) as usize,
                sift_host_current_mcxt(),
                t,
            );
            let mut alt: [*const SiftColPred; 2] = [ptr::null(); 2];
            let mut npred = [0i32; 2];
            let nalt =
                (crate::host().sift_colw_alts)(t, alt.as_mut_ptr().cast(), npred.as_mut_ptr());
            for a in 0..(nalt.max(0) as usize) {
                let mut z = zero_prune();
                z.preds = alt[a].cast();
                z.npreds = npred[a];
                ways.push(z);
            }
        }
        true
    }
}

unsafe fn net_test(
    index: *mut HostRel,
    cr: &CSiftColRelPrefix,
    in_r: &CSiftAggInput,
    q: *const c_void,
    out: &mut CSiftColPrune,
    err: *mut SiftErrBuf,
) -> bool {
    let mut ways = Vec::new();
    // SAFETY: `index`, `cr`, `q` are valid.
    if !unsafe { net_ways(index, cr, in_r, q, &mut ways, err) } || ways.is_empty() {
        return false;
    }
    // SAFETY: allocates `kids` in `CurrentMemoryContext` and copies `ways`.
    unsafe {
        let kids = host_alloc_in(
            ptr::null_mut(),
            ways.len() * size_of::<CSiftColPrune>(),
            8,
            false,
        )
        .cast::<CSiftColPrune>();
        sift_pg_base::guard::write_slice(kids, ways.as_ref());
        let mut z = zero_prune();
        z.any = true;
        z.nkids = ways.len() as c_int;
        z.kids = kids;
        *out = z;
    }
    true
}

/// Appends star-join dimension push zone tests (`sift_f2_agg_star_zone_tests`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn star_zone_tests_impl(
    star: *const c_void,
    schema: *const SiftColSchema,
    first: *const c_int,
    table: bool,
    zones: *mut CSiftColPrune,
    n: *mut c_int,
    err: *mut SiftErrBuf,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if star.is_null() {
            return;
        }
        const MAX_PUSHED_KEYS: usize = SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS;
        let mut att = [0i32; MAX_PUSHED_KEYS];
        let mut key = [0i32; MAX_PUSHED_KEYS];
        let mut xdim = [ptr::null::<c_void>(); MAX_PUSHED_KEYS];
        let mut dim = [ptr::null::<c_void>(); MAX_PUSHED_KEYS];
        let mut push: [CSiftStarPush; MAX_PUSHED_KEYS] = core::mem::zeroed();
        let mut np: c_int = 0;

        let _ = sift_pg_zones_eval_op(
            10,
            star,
            att.as_mut_ptr().cast(),
            xdim.as_mut_ptr().cast(),
            0,
            0,
            0,
            push.as_mut_ptr() as usize as u64,
            ptr::addr_of_mut!(np).cast(),
            dim.as_mut_ptr().cast(),
            key.as_mut_ptr().cast(),
            err,
        );
        return_on_error!(err);
        let sch = &*schema;
        let defs = sch.cols;
        for i in 0..(np.max(0) as usize) {
            let leaf = if att[i] > 0 {
                *first.add(att[i] as usize)
            } else {
                -1
            };
            if leaf < 0 || leaf >= sch.ncols {
                continue;
            }
            let d = &*defs.add(leaf as usize);
            if d.store != SIFT_COLS_INT || col_def_is_wide(d) {
                continue;
            }
            let p = &push[i];
            if p.empty {
                let pred = host_alloc_in(ptr::null_mut(), size_of::<SiftColPred>(), 8, true)
                    .cast::<SiftColPred>();
                *pred = SiftColPred {
                    col: leaf,
                    op: SIFT_COL_CMP_IN,
                    nvals: 0,
                    vals: ptr::null(),
                    collid: 0,
                    exc_pass: false,
                };
                let mut z = zero_prune();
                z.preds = pred.cast();
                z.npreds = 1;
                *zones.add(*n as usize) = z;
                *n += 1;
            } else if p.kind == SSP_RANGE_LIST {
                let nr = p.nranges.max(0) as usize;
                let kids =
                    host_alloc_in(ptr::null_mut(), nr * size_of::<CSiftColPrune>(), 8, false)
                        .cast::<CSiftColPrune>();
                for (j, r) in sift_pg_base::guard::opt_slice(p.ranges, nr)
                    .iter()
                    .enumerate()
                {
                    let mut kz = zero_prune();
                    kz.preds = alloc_ge_le_preds(leaf, r.lo, r.hi).cast();
                    kz.npreds = 2;
                    *kids.add(j) = kz;
                }
                let mut z = zero_prune();
                z.any = true;
                z.nkids = p.nranges;
                z.kids = kids;
                *zones.add(*n as usize) = z;
                *n += 1;
            } else if table || p.kind == SSP_EXACT {
                let exact = p.kind == SSP_EXACT;
                let mut z = zero_prune();
                z.preds = if table {
                    alloc_ge_le_preds(leaf, p.lo, p.hi).cast()
                } else {
                    ptr::null()
                };
                z.npreds = if table { 2 } else { 0 };
                z.set = if exact { p.keys } else { ptr::null() };
                z.nset = if exact { p.nkeys } else { 0 };
                z.key_col = leaf;
                *zones.add(*n as usize) = z;
                *n += 1;
            }
        }
    }
}

/// Builds zone-pruning trees for `spec->vqual`, time bounds, and star dimensions (`sift_f2_agg_zone_tests`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn zone_tests_impl(
    spec: *const CSiftAggSpec,
    host: *mut c_void,
    star: *const c_void,
    n: *mut c_int,
    stats: *mut CSiftAggScanStats,
    err: *mut SiftErrBuf,
) -> *const CSiftColPrune {
    // SAFETY: `spec`, `host`, `n`, `stats` are valid.
    unsafe {
        let cap = SIFT_AGG_MAX_SETS + SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS;
        let zones = host_alloc_in(ptr::null_mut(), cap * size_of::<CSiftColPrune>(), 8, true)
            .cast::<CSiftColPrune>();
        if zones.is_null() {
            return ptr::null();
        }
        let mut in_b: Box<CSiftAggInput> = Box::new(core::mem::zeroed());
        let mut estate: *mut sift_abi::PgExecutorState = ptr::null_mut();
        let mut params: *mut c_void = ptr::null_mut();
        let table = sift_pg_zones_eval_op(
            6,
            host,
            spec.cast(),
            ptr::null(),
            0,
            0,
            0,
            0,
            in_b.as_mut() as *mut CSiftAggInput as *mut c_void,
            ptr::addr_of_mut!(estate).cast(),
            ptr::addr_of_mut!(params).cast(),
            err,
        );
        return_on_error!(err, ptr::null());
        let mut cr: *const CSiftColRelPrefix = ptr::null();
        let mut meta = CF2ScanRelMeta::default();
        if table {
            if !sift_pg_scan_rel_meta(host.cast(), true, &mut meta, err) || err_failed(err) {
                return ptr::null();
            }
        } else {
            let _ = sift_pg_zones_eval_op(
                7,
                host,
                ptr::null(),
                ptr::null(),
                0,
                0,
                0,
                0,
                ptr::addr_of_mut!(cr).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            if err_failed(err) || cr.is_null() {
                return ptr::null();
            }
        }
        let schema = if table { meta.schema } else { (*cr).schema };
        let first = if table { meta.first } else { (*cr).first };
        let store = if table { meta.store } else { ptr::null_mut() };
        *n = 0;
        let prune_n = (*spec).vqual_prune_n.max(0) as usize;
        for i in 0..prune_n {
            if (*n as usize) >= SIFT_AGG_MAX_SETS {
                break;
            }
            let clause = pg_list_nth((*spec).vqual.cast(), i);
            let mut rt_ok = false;
            let _ = sift_r3_rs_agg_range_test(
                in_b.as_ref() as *const CSiftAggInput as *const c_void,
                schema.cast(),
                first,
                clause,
                zones.add(*n as usize).cast(),
                &mut rt_ok,
                err,
            );
            return_on_error!(err, ptr::null());
            if rt_ok
                || (!table
                    && net_test(
                        host.cast(),
                        &*cr,
                        in_b.as_ref(),
                        clause,
                        &mut *(zones.add(*n as usize)),
                        err,
                    ))
            {
                return_on_error!(err, ptr::null());
                *n += 1;
                continue;
            }
            return_on_error!(err, ptr::null());
            let mut z = zero_prune();
            let mut set = CSiftAggRangeSet {
                nranges: 0,
                range: ptr::null_mut(),
                periodic: false,
            };
            let mut has_or = false;
            let has_set = sift_pg_zones_or_and_ranges(
                host,
                store,
                schema.cast(),
                first,
                estate,
                params,
                in_b.as_mut() as *mut CSiftAggInput as *mut c_void,
                clause,
                ptr::addr_of_mut!(z).cast(),
                ptr::addr_of_mut!(set).cast(),
                &mut has_or,
                err,
            );
            return_on_error!(err, ptr::null());
            let mut ok = false;
            if has_set && set.nranges > 0 {
                let nr = set.nranges as usize;
                let kids =
                    host_alloc_in(ptr::null_mut(), nr * size_of::<CSiftColPrune>(), 8, false)
                        .cast::<CSiftColPrune>();
                ok = true;
                for r in 0..nr {
                    if !range_test(
                        in_b.as_ref(),
                        first,
                        &*set.range.add(r),
                        &mut *(kids.add(r)),
                    ) {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    z.any = true;
                    z.nkids = set.nranges;
                    z.kids = kids;
                }
            }
            if has_or || ok {
                *zones.add(*n as usize) = z;
                *n += 1;
            }
            if ok && set.periodic && !stats.is_null() {
                (*stats).src_filters += 1;
            }
        }
        let _ = sift_r3_rs_agg_time_bound_zones(
            spec.cast(),
            in_b.as_ref() as *const CSiftAggInput as *const c_void,
            schema.cast(),
            first,
            params,
            zones.cast(),
            n,
            err,
        );
        return_on_error!(err, ptr::null());
        star_zone_tests_impl(star, schema, first, table, zones, n, err);
        zones
    }
}

/// Direct C-ABI export of `sift_f2_agg_zone_tests` (called by `f2as_arms_hooks.c`, `unnest/pg_run.c`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_zone_tests` in `col/f2/agg/scan_int.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_zone_tests(
    spec: *const CSiftAggSpec,
    host: *mut c_void,
    star: *const c_void,
    n: *mut c_int,
    stats: *mut CSiftAggScanStats,
) -> *const CSiftColPrune {
    let mut out = ptr::null();
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            out = zone_tests_impl(spec, host, star, n, stats, eb);
            err_status(eb)
        });
    }
    out
}
