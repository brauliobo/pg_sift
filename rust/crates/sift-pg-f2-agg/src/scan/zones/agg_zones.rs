use super::CSiftColPrune;
use crate::consts::F2_MAX_SCAN_BOUNDS;
use crate::preagg::core::host::sift_host_current_mcxt;
use crate::proj::qual::{sift_r3_pg_agg_range_test, sift_r3_pg_agg_time_bound_zones};
use crate::scan::batch::bound_preds_rust;
use crate::scan::fill::pg_scan::{sift_pg_scan_rel_meta, sift_pg_zones_or_and_ranges, zones_init_input};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COLS_INT, SIFT_COLS_VAR};
use sift_abi::handles::SiftAggStarRun;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
/// C-ABI mirror of `SiftAggRange` (`src/agg/vexpr.h`, 264 bytes).
use sift_pg_agg_exec::periodic::CSiftAggRange;
/// C-ABI mirror of `SiftAggRangeSet` (`src/agg/vexpr.h`, 24 bytes).
use sift_pg_agg_exec::periodic::CSiftAggRangeSet;
use sift_pg_agg_plan::plan::abi::star::{CSiftStarPush, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_base::abi::consts::{SSP_EXACT, SSP_RANGE_LIST};
use sift_pg_base::abi::consts_shared::SIFT_COL_SHAPE_INET;
use sift_pg_base::guard;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_core::sys::root::col::abi::SiftColWTest;
use sift_pg_f2_storage::consts::SIFT_AGG_MAX_SETS;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColPred, SiftColValUnion, SiftColValue};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_table::col::api::SiftColSchema;
use sift_pg_table::col_am::preds::sift_col_shape_op;
const _: () = {
    assert!(size_of::<CSiftAggRange>() == 264);
    assert!(size_of::<CSiftAggRangeSet>() == 24);
    assert!(core::mem::offset_of!(CSiftColRel, schema) == 8);
    assert!(core::mem::offset_of!(CSiftColRel, first) == 704);
};
#[inline]
pub(crate) const fn col_def_is_wide(d: &SiftColDef) -> bool {
    d.store == SIFT_COLS_VAR
}
#[inline]
pub(crate) fn zero_prune() -> CSiftColPrune {
    sift_pg_base::zero::FromZeros::new_zeroed()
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
crate::scan::pg_safe_fns! {
    alloc_ge_le_preds(leaf: c_int, lo: i64, hi: i64) -> Result<ptr::NonNull<SiftColPred>, SiftError> => {
        let preds = alloc_typed::<SiftColPred>(2, false)?;
        let vals = alloc_typed::<SiftColValue>(2, true)?;
        let (preds_sl, vals_sl) =
            (sift_pg_base::guard::opt_slice_mut(preds, 2), sift_pg_base::guard::opt_slice_mut(vals, 2));
        vals_sl[0].v = SiftColValUnion { i: lo };
        vals_sl[1].v = SiftColValUnion { i: hi };
        preds_sl[0] = SiftColPred { col: leaf, op: SIFT_COL_CMP_GE, nvals: 1, vals: &vals_sl[0], collid: 0, exc_pass: false };
        preds_sl[1] = SiftColPred { col: leaf, op: SIFT_COL_CMP_LE, nvals: 1, vals: &vals_sl[1], collid: 0, exc_pass: false };
        Ok(ptr::NonNull::from(&mut preds_sl[0]))
    };
}
crate::scan::pg_safe_fns! {
    range_test(in_r: &CSiftAggInput, first: &[c_int], r: &CSiftAggRange) -> Result<Option<CSiftColPrune>, SiftError> => {
        let nb = r.nbounds.max(0) as usize;
        let preds = alloc_typed::<SiftColPred>(3 * nb, false)?;
        let vals = alloc_typed::<SiftColValue>(3 * nb, true)?;
        let mut leaf = [0i32; F2_MAX_SCAN_BOUNDS];
        for b in 0..nb {
            let att = in_r.col[r.bound[b].slot as usize].attno as usize;
            leaf[b] = first[att - 1];
        }
        let preds_sl = sift_pg_base::guard::opt_slice_mut(preds, 3 * nb);
        let n = bound_preds_rust(&r.bound[..nb], &leaf, sift_pg_base::guard::opt_slice_mut(vals, 3 * nb), |i, p| {
            preds_sl[i] = p;
        }) as c_int;
        let mut z = zero_prune();
        z.preds = preds.cast();
        z.npreds = n;
        Ok((n > 0).then_some(z))
    };
}
fn net_ways(
    index: &HostRel,
    cr: &CSiftColRel,
    in_r: &CSiftAggInput,
    q: &sift_abi::PgNode,
    ways: &mut Vec<CSiftColPrune>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut io = leaf::primitives::IsOrclause404::new(crate::common::host_arg(q));
        sift_pg_base::pg::error::pg_try(|eb| io.call(eb))?;
        if io.flag0 {
            for arm in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(io.arg0.cast()) {
                if !net_ways(index, cr, in_r, &*arm.cast(), ways)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let mut oc = leaf::preaggregate::ColOrConsts::new(2, 2, crate::common::host_arg(q));
        sift_pg_base::pg::error::pg_try(|eb| oc.call(eb))?;
        if !oc.flag0 {
            return Ok(false);
        }
        let (opno, vartype, varattno) = (oc.oid0, oc.oid1, oc.oid2 as i16);
        let (args_or_vals, nvals) = (oc.arg1, oc.index1);
        let col = index_col(in_r, varattno);
        if col < 0 {
            return Ok(false);
        }
        let leaf = guard::opt_slice(cr.first, cr.natts.max(0) as usize + 1)[(col + 1) as usize] as usize;
        let def = &(*cr.schema).cols()[leaf];
        if def.shape() != SIFT_COL_SHAPE_INET {
            return Ok(false);
        }
        let mut st_req = leaf::primitives::OidIsValid3013::new(13, opno, col + 1, index.as_ptr().cast());
        sift_pg_base::pg::error::pg_try(|eb| st_req.call(eb))?;
        let strat = st_req.index1;
        let shop = sift_col_shape_op(def, strat as u16);
        if shop == 0 {
            return Ok(false);
        }
        let vals = guard::opt_slice(args_or_vals, nvals.max(0) as usize);
        for &value in vals {
            let t = alloc_typed::<SiftColWTest>(1, true)?;
            (crate::host().sift_col_shape_test)(
                ptr::from_ref(def),
                vartype,
                shop,
                value as usize,
                sift_host_current_mcxt(),
                t,
            );
            let mut alt: [*const SiftColPred; 2] = [ptr::null(); 2];
            let mut npred = [0i32; 2];
            let nalt = (crate::host().sift_colw_alts)(t, alt.as_mut_ptr().cast(), npred.as_mut_ptr());
            for a in 0..(nalt.max(0) as usize) {
                let mut z = zero_prune();
                z.preds = alt[a].cast();
                z.npreds = npred[a];
                ways.push(z);
            }
        }
        Ok(true)
    }
}
crate::scan::pg_safe_fns! {
    net_test(index: &HostRel, cr: &CSiftColRel, in_r: &CSiftAggInput, q: &sift_abi::PgNode,) -> Result<Option<CSiftColPrune>, SiftError> => {
        let mut ways = Vec::new();
        if !net_ways(index, cr, in_r, q, &mut ways)? || ways.is_empty() {
            return Ok(None);
        }
        let kids = alloc_typed::<CSiftColPrune>(ways.len(), false)?;
        guard::write_slice(kids, ways.as_ref());
        let mut z = zero_prune();
        z.any = true;
        z.nkids = ways.len() as c_int;
        z.kids = kids;
        Ok(Some(z))
    };
}
fn star_zone_tests_impl(
    star: &SiftAggStarRun,
    schema: &SiftColSchema,
    first: &[c_int],
    table: bool,
    zones: &mut [CSiftColPrune],
    n: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        const MAX_PUSHED_KEYS: usize = SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS;
        let mut att = [0i32; MAX_PUSHED_KEYS];
        let mut key = [0i32; MAX_PUSHED_KEYS];
        let mut xdim = [ptr::null::<u8>(); MAX_PUSHED_KEYS];
        let mut dim = [ptr::null::<u8>(); MAX_PUSHED_KEYS];
        let mut push: [CSiftStarPush; MAX_PUSHED_KEYS] = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut ap = leaf::preaggregate::AggStarAttrPushes::new(
            crate::common::host_arg(star),
            att.as_mut_ptr().cast(),
            xdim.as_mut_ptr().cast(),
            dim.as_mut_ptr().cast(),
            key.as_mut_ptr().cast(),
            push.as_mut_ptr().cast(),
        );
        sift_pg_base::pg::error::pg_try(|eb| ap.call(eb))?;
        let np = ap.index1;

        let defs = schema.cols();
        for i in 0..(np.max(0) as usize) {
            let leaf = if att[i] > 0 { first[att[i] as usize - 1] } else { -1 };
            let Some(d) = usize::try_from(leaf).ok().and_then(|l| defs.get(l)) else {
                continue;
            };
            if d.store != SIFT_COLS_INT || col_def_is_wide(d) {
                continue;
            }
            let p = &push[i];
            if p.empty {
                let pred = alloc_typed::<SiftColPred>(1, true)?;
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
                zones[*n as usize] = z;
                *n += 1;
            } else if p.kind == SSP_RANGE_LIST {
                let nr = p.nranges.max(0) as usize;
                let kids = alloc_typed::<CSiftColPrune>(nr, false)?;
                for (dst, r) in guard::opt_slice_mut(kids, nr).iter_mut().zip(guard::opt_slice(p.ranges, nr)) {
                    let mut kz = zero_prune();
                    kz.preds = alloc_ge_le_preds(leaf, r.lo, r.hi)?.as_ptr().cast();
                    kz.npreds = 2;
                    *dst = kz;
                }
                let mut z = zero_prune();
                z.any = true;
                z.nkids = p.nranges;
                z.kids = kids;
                zones[*n as usize] = z;
                *n += 1;
            } else if table || p.kind == SSP_EXACT {
                let exact = p.kind == SSP_EXACT;
                let mut z = zero_prune();
                z.preds = if table { alloc_ge_le_preds(leaf, p.lo, p.hi)?.as_ptr().cast() } else { ptr::null() };
                z.npreds = if table { 2 } else { 0 };
                z.set = if exact { p.keys } else { ptr::null() };
                z.nset = if exact { p.nkeys } else { 0 };
                z.key_col = leaf;
                zones[*n as usize] = z;
                *n += 1;
            }
        }
        Ok(())
    }
}
pub(crate) fn zone_tests_impl<'a>(
    spec: &'a CSiftAggSpec,
    host: &HostRel,
    star: Option<&SiftAggStarRun>,
    mut stats: Option<&mut CSiftAggScanStats>,
) -> Result<&'a [CSiftColPrune], SiftError> {
    unsafe {
        let cap = SIFT_AGG_MAX_SETS + SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS;
        let zones = guard::opt_slice_mut(alloc_typed::<CSiftColPrune>(cap, true)?, cap);
        let mut n = 0;
        let mut in_b: Box<CSiftAggInput> = Box::new(sift_pg_base::zero::FromZeros::new_zeroed());
        let mut estate: *mut sift_abi::PgExecutorState = ptr::null_mut();
        let mut params: *mut c_void = ptr::null_mut();
        let table = zones_init_input(
            host.as_ptr().cast(),
            spec,
            (in_b.as_mut() as *mut CSiftAggInput).cast(),
            Some(&mut estate),
            Some(&mut params),
        )?;
        let (schema, first, natts, store, index_rel) = if table {
            let meta = sift_pg_scan_rel_meta(host.as_ptr(), true)?;
            (meta.schema, meta.first, meta.natts, meta.store, None)
        } else {
            let mut sm =
                leaf::primitives::F2StoreOpen { arg0: host.as_ptr().cast(), flag1: true, ..Default::default() };
            sift_pg_base::pg::error::pg_try(|eb| sm.call(eb))?;
            let Some(cr) = sm.arg6.cast::<CSiftColRel>().as_ref() else {
                return Ok(&[]);
            };
            (cr.schema.cast_const(), cr.first.cast_const(), cr.natts as usize, ptr::null_mut(), Some(cr))
        };
        let first_sl = guard::opt_slice(first, natts + 1);
        let leaves = &first_sl[1..];
        let prune_n = spec.vqual_prune_n.max(0) as usize;
        for clause in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(spec.vqual.cast()).take(prune_n) {
            if (n as usize) >= SIFT_AGG_MAX_SETS {
                break;
            }
            let rt_ok = sift_r3_pg_agg_range_test(
                in_b.as_ref(),
                &*schema.cast(),
                first_sl,
                clause.cast::<sift_abi::PgNode>().as_ref(),
                &mut zones[n as usize],
            )?;
            if rt_ok {
                n += 1;
                continue;
            }
            if let Some(cr) = index_rel
                && let Some(net) = net_test(host, cr, &in_b, &*clause.cast())?
            {
                zones[n as usize] = net;
                n += 1;
                continue;
            }
            let mut z = zero_prune();
            let mut set = CSiftAggRangeSet { nranges: 0, range: ptr::null_mut(), periodic: false };
            let (has_set, has_or) = sift_pg_zones_or_and_ranges(
                host.as_ptr().cast(),
                store,
                schema.cast(),
                first,
                estate.as_ref(),
                params,
                (in_b.as_mut() as *mut CSiftAggInput as *mut u8).cast(),
                clause.cast(),
                ptr::addr_of_mut!(z).cast(),
                ptr::addr_of_mut!(set).cast(),
            )?;
            let mut ok = false;
            if has_set && set.nranges > 0 {
                let nr = set.nranges as usize;
                let kids = alloc_typed::<CSiftColPrune>(nr, false)?;
                ok = true;
                for (dst, range) in guard::opt_slice_mut(kids, nr).iter_mut().zip(guard::opt_slice(set.range, nr)) {
                    let Some(child) = range_test(&in_b, leaves, range)? else {
                        ok = false;
                        break;
                    };
                    *dst = child;
                }
                if ok {
                    z.any = true;
                    z.nkids = set.nranges;
                    z.kids = kids;
                }
            }
            if has_or || ok {
                zones[n as usize] = z;
                n += 1;
            }
            if ok
                && set.periodic
                && let Some(stats) = stats.as_deref_mut()
            {
                stats.src_filters += 1;
            }
        }
        sift_r3_pg_agg_time_bound_zones(
            spec,
            in_b.as_ref(),
            &*schema.cast(),
            first_sl,
            params.as_mut(),
            zones,
            &mut n,
        )?;
        if let Some(star) = star {
            star_zone_tests_impl(star, &*schema, leaves, table, zones, &mut n)?;
        }
        Ok(&zones[..n as usize])
    }
}
pub extern "C" fn sift_f2_agg_zone_tests(
    spec: Option<&CSiftAggSpec>,
    host: Option<&mut sift_abi::HostRel>,
    star: Option<&SiftAggStarRun>,
    n: Option<&mut c_int>,
    stats: Option<&mut CSiftAggScanStats>,
) -> *const CSiftColPrune {
    let (Some(spec), Some(host), Some(n)) = (spec, host, n) else { return ptr::null() };
    unsafe {
        pg_global::result_out(ptr::null(), |out| {
            let zones = zone_tests_impl(spec, host, star, stats)?;
            *n = zones.len() as c_int;
            *out = if zones.is_empty() { ptr::null() } else { zones.as_ptr() };
            Ok(())
        })
    }
}
