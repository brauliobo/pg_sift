use crate::common::{err_failed, err_status, finish_out, host_alloc_in, sift_host_pg_mcxt_reset};
use crate::consts::{AGG_SCAN_SIZE, SPO_IN};
use crate::leaf::pg::{
    CF2Batch, CSiftStoreScanOpts, SiftF2asPgAggArmsFillColArgs, SiftF2asPgAggArmsScanRunArgs,
    sift_f2as_pg_agg_arms_batch_ctrl, sift_f2as_pg_agg_arms_consume_run,
    sift_f2as_pg_agg_arms_fill_col, sift_f2as_pg_agg_arms_scan_run, sift_f2as_pg_agg_clause_eval,
    sift_f2as_pg_agg_fuse_dispatch, sift_f2as_pg_agg_rows_bound_leaf, sift_f2as_pg_agg_scan_end,
    sift_f2as_pg_agg_scan_set_bound, sift_f2as_pg_agg_scan_setup, sift_f2as_pg_agg_scope_router,
    sift_f2as_pg_agg_store_key_preds, sift_f2as_pg_agg_zone_tests, sift_f2as_pg_arms_sink_fn,
    sift_f2as_pg_err_raise, sift_f2as_pg_filter_pred_zone_leaf, sift_f2as_pg_store_open,
    sift_f2as_pg_store_scan_sink,
};
use crate::proj::host_store::CSiftStoreQuals;
use crate::scan::fill::{CAggScan, col_dict_ok};
use crate::scan::zones::CSiftColPrune;
use crate::source::datum_sink::sift_f2_agg_flush_grans;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL,
    SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTNULL,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::CSiftAggScanArm;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::topn_rows::sift_agg_rows_bound;
use sift_pg_agg_exec::filter_eval::{CSiftClause, CSiftPred};
use sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseCohort;
use sift_pg_agg_plan::plan::consts::SIFT_CLAUSE_MAX_PREDS;
use sift_pg_base::abi::consts::{SPO_GT, SPO_IS_NULL, SPO_NE, SPO_NOT_NULL};
use sift_pg_base::abi::consts_shared::SPK_INT;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::consts::{SPO_EQ, SPO_GE, SPO_LE, SPO_LT};
use sift_pg_f2_storage::storage::abi::base::{CColPred, CColValue};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_vec::{VEC_LEN, VEC_WORDS};
const _: () = assert!(size_of::<CAggScan>() == AGG_SCAN_SIZE);
#[repr(C)]
struct ArmsCtx {
    s: *mut CAggScan,
    cohort: *mut c_void,
    b: *const CF2Batch,
    off: c_int,
    n: c_int,
    n_live: u16,
    live: [u64; VEC_WORDS],
}
#[inline]
fn arms_select(n: c_int, scan: &mut CAggScan, mask: &[u64; VEC_WORDS], na: u16) {
    scan.bs.mask = *mask;
    scan.bs.n_raw = n as u16;
    scan.bs.n_active = na;
    scan.bs.all_active = c_int::from(na) == n;
    scan.bs.has_sel = false;
}
fn predicates(clause: &CSiftClause) -> &[CSiftPred] {
    &clause.pred[..clause.npred.max(0) as usize]
}
pub unsafe extern "C" fn sift_r3_rs_arms_mask(
    ctx: *mut c_void,
    arm: c_int,
    live: *const u64,
    out: *mut u64,
    ret_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let n = (|| -> u16 {
            let a = &*(ctx.cast::<ArmsCtx>());
            let s = a.s.add(arm as usize).cast::<u8>();
            let agg_scan = s.cast::<CAggScan>();
            let gate = (*agg_scan).gate;
            if gate.is_null() {
                ptr::copy_nonoverlapping(live, out, VEC_WORDS);
                return a.n_live;
            }
            let scan = agg_scan;
            let spec = &*(*scan).spec;
            let fvec = sift_pg_agg_exec::common::spec_fvec(spec);
            let nfcols = spec.nfcols;
            let b = &*a.b;
            let pgen = if !b.part.is_null() {
                (*b.part).part_gen
            } else {
                0
            };
            let mut raises: *mut *mut u64 = ptr::null_mut();
            arms_select(a.n, &mut *scan, &*live.cast(), a.n_live);
            let batch_cx = (*scan).batch_cx;
            if !batch_cx.is_null() {
                sift_host_pg_mcxt_reset(batch_cx, err);
                return_on_error!(err, 0);
            }
            let preds = predicates(&*gate.cast());
            let argvec = (*scan).argvec.cast::<*const CSiftVec>();
            let vectors = opt_slice(argvec.add(fvec as usize), nfcols.max(0) as usize);
            for (p, pred) in preds.iter().enumerate() {
                let Some(&vec_ptr) = vectors.get(pred.vec as usize) else {
                    continue;
                };
                if preds[..p].iter().any(|prev| prev.vec == pred.vec) {
                    continue;
                }
                let cols = (*scan).columns();
                if let Some(i) = cols
                    .iter()
                    .position(|col| !col.lane && ptr::eq(&col.vec, vec_ptr))
                {
                    {
                        sift_f2as_pg_agg_arms_fill_col(SiftF2asPgAggArmsFillColArgs {
                            s: s.cast(),
                            i: i as c_int,
                            views: b.views,
                            tid: b.tid,
                            pgen,
                            off: a.off,
                            n: a.n,
                            live,
                            n_live: a.n_live,
                            raises_io: &mut raises,
                            err: &mut *err,
                        });
                    }
                    return_on_error!(err, 0);
                }
            }
            let mut allowed = [0u64; VEC_WORDS];
            {
                sift_f2as_pg_agg_clause_eval(
                    gate,
                    vectors.as_ptr(),
                    a.n,
                    allowed.as_mut_ptr(),
                    &mut *err,
                );
            }
            return_on_error!(err, 0);
            let mut kept = 0u16;
            let live = opt_slice(live, VEC_WORDS);
            for (bits, &mask) in allowed.iter_mut().zip(live) {
                *bits &= mask;
                kept += bits.count_ones() as u16;
            }
            sift_pg_base::guard::write_slice(out, &allowed);
            kept
        })();
        finish_out(ret_out, err, n)
    }
}
pub unsafe extern "C" fn sift_r3_rs_arms_consume(
    ctx: *mut c_void,
    arm: c_int,
    mask: *const u64,
    na: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let a = &*(ctx.cast::<ArmsCtx>());
        let s = a.s.add(arm as usize).cast::<u8>();
        let b = &*a.b;
        let pgen = if !b.part.is_null() {
            (*b.part).part_gen
        } else {
            0
        };
        {
            arms_select(a.n, &mut *s.cast(), &*mask.cast(), na);
            sift_f2as_pg_agg_arms_consume_run(
                s.cast(),
                b.views,
                b.tid,
                pgen,
                a.off,
                a.n,
                &mut *err,
            );
        }
        err_status(err)
    }
}
pub unsafe extern "C" fn sift_r3_rs_arms_sink(
    arg: *mut c_void,
    b_ptr: *const CF2Batch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| {
        let (a, b) = unsafe { (&mut *(arg.cast::<ArmsCtx>()), &*b_ptr) };
        let narms = unsafe { (*a.cohort.cast::<CSiftAggFuseCohort>()).narms }.max(0) as usize;
        let lead = a.s.cast::<u8>();
        let mut lead_vis = false;
        for i in 0..narms {
            let si = unsafe { a.s.add(i).cast() };
            let mut vis = false;
            unsafe {
                sift_f2as_pg_agg_arms_batch_ctrl(
                    si,
                    b_ptr,
                    true,
                    if i == 0 { &mut vis } else { ptr::null_mut() },
                    &mut *err,
                );
            }
            return_on_error!(err);
            if i == 0 {
                lead_vis = vis;
            }
        }
        let why = sift_pg_agg_exec::scan::vet::vet_why(lead_vis, !b.part.is_null()) as c_int;
        let lead_stats = unsafe { (*lead.cast::<CAggScan>()).stats.cast::<u64>() };
        let lead_bs_mask = unsafe { (&raw mut (*lead.cast::<CAggScan>()).bs.mask).cast::<u64>() };
        let mut off = 0i32;
        while off < b.n {
            let n = (VEC_LEN as c_int).min(b.n - off);
            unsafe { *lead_stats += 1 };
            a.b = b_ptr;
            a.off = off;
            a.n = n;
            a.n_live = unsafe {
                crate::leaf::pg::sift_f2as_pg_agg_vet_slice(
                    crate::leaf::pg::SiftF2asPgAggVetSliceArgs {
                        s: lead.cast(),
                        part: b.part,
                        live: b.live,
                        tid: b.tid,
                        why,
                        off,
                        n,
                        err: &mut *err,
                    },
                )
            };
            return_on_error!(err);
            unsafe {
                ptr::copy_nonoverlapping(lead_bs_mask, a.live.as_mut_ptr(), VEC_WORDS);
                sift_f2as_pg_agg_fuse_dispatch(
                    a.cohort,
                    ptr::from_mut(a).cast(),
                    a.live.as_ptr(),
                    a.n_live,
                    &mut *err,
                );
            }
            return_on_error!(err);
            off += VEC_LEN as c_int;
        }
        for i in 0..narms {
            let si = unsafe { a.s.add(i).cast::<c_void>() };
            unsafe {
                sift_f2as_pg_agg_arms_batch_ctrl(si, b_ptr, false, ptr::null_mut(), &mut *err)
            };
            return_on_error!(err);
        }
    })();
    err_status(err)
}
unsafe fn gate_pred_to_col(
    spec: *const sift_abi::handles::SiftAggSpec,
    first: *const c_int,
    schema: *const CSiftColSchema,
    pred: &CSiftPred,
    out: &mut CColPred,
) -> bool {
    unsafe {
        let mut leaf = -1i32;
        if !sift_f2as_pg_filter_pred_zone_leaf(
            spec,
            first,
            schema,
            ptr::from_ref(pred).cast(),
            &mut leaf,
        ) {
            return false;
        }
        *out = core::mem::zeroed();
        out.col = leaf;
        match pred.op {
            SPO_EQ => out.op = SIFT_COL_CMP_EQ as c_int,
            SPO_NE => out.op = SIFT_COL_CMP_NE as c_int,
            SPO_LT => out.op = SIFT_COL_CMP_LT as c_int,
            SPO_LE => out.op = SIFT_COL_CMP_LE as c_int,
            SPO_GT => out.op = SIFT_COL_CMP_GT as c_int,
            SPO_GE => out.op = SIFT_COL_CMP_GE as c_int,
            SPO_IS_NULL => {
                out.op = SIFT_COL_CMP_ISNULL as c_int;
                return true;
            }
            SPO_NOT_NULL => {
                out.op = SIFT_COL_CMP_NOTNULL as c_int;
                return true;
            }
            SPO_IN => {
                out.op = SIFT_COL_CMP_IN as c_int;
                let sn = pred.set.n;
                if pred.empty_array || pred.set.empty || sn == 0 {
                    return true;
                }
                if pred.set.has_nan {
                    return false;
                }
                let vals = host_alloc_in(
                    ptr::null_mut(),
                    (sn as usize) * size_of::<CColValue>(),
                    8,
                    true,
                )
                .cast::<CColValue>();
                let src = opt_slice(pred.set.values, sn as usize);
                for (dst, value) in opt_slice_mut(vals, src.len()).iter_mut().zip(src) {
                    dst.v_bits = if pred.kind == SPK_INT {
                        value.i as u64
                    } else {
                        value.f.to_bits()
                    };
                }
                out.vals = vals;
                out.nvals = sn as c_int;
                return true;
            }
            _ => return false,
        }
        let val =
            host_alloc_in(ptr::null_mut(), size_of::<CColValue>(), 8, true).cast::<CColValue>();
        (*val).v_bits = if pred.kind == SPK_INT {
            pred.i as u64
        } else {
            pred.f.to_bits()
        };
        out.vals = val;
        out.nvals = 1;
        true
    }
}
unsafe fn arms_zones(
    a: &ArmsCtx,
    arms: *const c_void,
    host: *mut c_void,
    schema: *const CSiftColSchema,
    first: *const c_int,
    nzones: &mut c_int,
    err: *mut SiftErrBuf,
) -> *const CSiftColPrune {
    let agg_scan_arm = arms.cast::<CSiftAggScanArm>();
    unsafe {
        let narms = ((*a.cohort.cast::<CSiftAggFuseCohort>()).narms).max(0) as usize;
        if narms == 1 {
            let s0 = a.s;
            let (spec0, stats0, star0) = (
                (*s0).spec.cast::<c_void>(),
                (*s0).stats.cast::<c_void>(),
                (*agg_scan_arm).star,
            );
            return sift_f2as_pg_agg_zone_tests(
                spec0.cast(),
                host,
                star0.cast(),
                nzones,
                stats0.cast(),
                &mut *err,
            );
        }
        let per_arm = host_alloc_in(ptr::null_mut(), narms * size_of::<CSiftColPrune>(), 8, true)
            .cast::<CSiftColPrune>();
        for (i, prune) in opt_slice_mut(per_arm, narms).iter_mut().enumerate() {
            let (si, arm_i) = (a.s.add(i), agg_scan_arm.add(i));
            let (spec_i, stats_i, star_i, gate_i) = (
                (*si).spec.cast(),
                (*si).stats.cast(),
                (*arm_i).star,
                (*arm_i).gate,
            );
            let mut nz = 0i32;
            let az = sift_f2as_pg_agg_zone_tests(
                spec_i,
                host,
                star_i.cast(),
                &mut nz,
                stats_i,
                &mut *err,
            );
            return_on_error!(err, ptr::null());
            let mut pbuf: Vec<CColPred> = Vec::with_capacity(SIFT_CLAUSE_MAX_PREDS);
            let mut kbuf: Vec<CSiftColPrune> = Vec::with_capacity(SIFT_CLAUSE_MAX_PREDS);
            let mut seen = 0u32;
            if !gate_i.is_null() {
                let preds = predicates(&*gate_i.cast());
                for pred in preds {
                    let grp = pred.group;
                    if grp == 0 {
                        let mut cp = CColPred::default();
                        if gate_pred_to_col(spec_i, first, schema, pred, &mut cp) {
                            pbuf.push(cp);
                        }
                        continue;
                    }
                    if !(0..32).contains(&grp) || ((seen >> grp) & 1) != 0 {
                        continue;
                    }
                    seen |= 1u32 << grp;
                    let mut gbuf: Vec<CColPred> = Vec::with_capacity(SIFT_CLAUSE_MAX_PREDS);
                    let mut ok = true;
                    for qp in preds {
                        if qp.group == grp {
                            let mut cp = CColPred::default();
                            if gate_pred_to_col(spec_i, first, schema, qp, &mut cp) {
                                gbuf.push(cp);
                            } else {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok && !gbuf.is_empty() {
                        let m = gbuf.len();
                        let gp =
                            host_alloc_in(ptr::null_mut(), m * size_of::<CColPred>(), 8, false)
                                .cast::<CColPred>();
                        let kids =
                            host_alloc_in(ptr::null_mut(), m * size_of::<CSiftColPrune>(), 8, true)
                                .cast::<CSiftColPrune>();
                        ptr::copy_nonoverlapping(gbuf.as_ptr(), gp, m);
                        for k in 0..m {
                            (*kids.add(k)).preds = gp.add(k);
                            (*kids.add(k)).npreds = 1;
                        }
                        let mut kp = CSiftColPrune::default();
                        kp.any = true;
                        kp.nkids = m as c_int;
                        kp.kids = kids;
                        kbuf.push(kp);
                    }
                }
            }
            let np = pbuf.len();
            let nk = kbuf.len();
            if (nz as usize) + np + nk == 0 {
                *nzones = 0;
                return ptr::null();
            }
            if np > 0 {
                let ap = host_alloc_in(ptr::null_mut(), np * size_of::<CColPred>(), 8, false)
                    .cast::<CColPred>();
                ptr::copy_nonoverlapping(pbuf.as_ptr(), ap, np);
                prune.preds = ap;
                prune.npreds = np as c_int;
            }
            let ntot = (nz as usize) + nk;
            if ntot > 0 {
                let ak =
                    host_alloc_in(ptr::null_mut(), ntot * size_of::<CSiftColPrune>(), 8, false)
                        .cast::<CSiftColPrune>();
                if nz > 0 {
                    ptr::copy_nonoverlapping(az, ak, nz as usize);
                }
                if nk > 0 {
                    ptr::copy_nonoverlapping(kbuf.as_ptr(), ak.add(nz as usize), nk);
                }
                prune.kids = ak;
                prune.nkids = ntot as c_int;
            }
        }
        let uni = host_alloc_in(ptr::null_mut(), size_of::<CSiftColPrune>(), 8, true)
            .cast::<CSiftColPrune>();
        {
            (*uni).any = true;
            (*uni).nkids = narms as c_int;
            (*uni).kids = per_arm;
        }
        *nzones = 1;
        uni
    }
}
pub(crate) struct SiftR3RsAggScanRunArmsArgs {
    pub(crate) cohort: *mut c_void,
    pub(crate) arms: *const c_void,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) keys: *mut c_void,
    pub(crate) nkeys: c_int,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_run_arms(
    SiftR3RsAggScanRunArmsArgs {
        cohort,
        arms,
        heap,
        index,
        keys,
        nkeys,
        snap,
        err,
    }: SiftR3RsAggScanRunArmsArgs,
) -> SiftStatus {
    let agg_scan_arm = arms.cast::<CSiftAggScanArm>();
    unsafe {
        (|| {
            let is_table = index.is_null();
            let host = if is_table { heap } else { index };
            let store = sift_f2as_pg_store_open(host, err);
            if err_failed(err) || store.is_null() {
                return;
            }
            let (schema, first) = ((*store).schema, (*store).att_first);
            let narms = ((*cohort.cast::<CSiftAggFuseCohort>()).narms).max(0) as usize;
            let scans = host_alloc_in(ptr::null_mut(), narms.max(1) * AGG_SCAN_SIZE, 64, true)
                .cast::<CAggScan>();
            let mut a = ArmsCtx {
                s: scans,
                cohort,
                b: ptr::null(),
                off: 0,
                n: 0,
                n_live: 0,
                live: [0; VEC_WORDS],
            };
            let mut total_cols = 0usize;
            for i in 0..narms {
                let state = scans.add(i);
                let arm_i = agg_scan_arm.add(i);
                (*state).spec = (*arm_i).spec;
                (*state).group = (*arm_i).group.cast();
                (*state).stats = (*arm_i).stats;
                (*state).gate = (*arm_i).gate.cast();
                (*state).shared_batch = narms > 1;
                (*state).is_table = is_table;
                (*state).host = host.cast();
                (*state).rows_rel = heap.cast();
                (*state).rows_snap = snap.cast();
                sift_f2as_pg_agg_scan_setup(
                    state.cast(),
                    (*schema).cols,
                    first,
                    (*arm_i).star.cast(),
                    &mut *err,
                );
                return_on_error!(err);
                total_cols += (*state).ncols.max(0) as usize;
            }
            let mut leaves = Vec::with_capacity(total_cols.max(1));
            let mut dict_leaves = Vec::with_capacity(total_cols.max(1));
            for scan in opt_slice(scans, narms) {
                for col in scan.columns() {
                    if col.leaf >= 0 {
                        leaves.push(col.leaf);
                        dict_leaves.push(col_dict_ok(col) || col.member_key);
                    }
                }
            }
            let nleaves = leaves.len() as c_int;
            if is_table {
                let mut sq = CSiftStoreQuals::default();
                let sncols = (*schema).ncols.max(1) as usize;
                let nan_leaves = vec![true; sncols];
                let tids_unneeded = opt_slice(scans, narms)
                    .iter()
                    .all(|scan| scan.rows.is_null() && !scan.members && !(*scan.spec).tid_range);
                if nkeys >= 0 {
                    sift_f2as_pg_agg_store_key_preds(
                        heap,
                        store,
                        keys,
                        nkeys,
                        ptr::from_mut(&mut sq).cast(),
                        &mut *err,
                    );
                    return_on_error!(err);
                }
                if sq.recheck {
                    sift_f2as_pg_err_raise(
                        2,
                        ptr::null_mut(),
                        0,
                        c"sift: a fused aggregate scan of a table with a qual its store does not decide"
                            .as_ptr(),
                        c"".as_ptr(),
                        err,
                    );
                    return;
                }
                if sq.possible {
                    let mut nzones = 0i32;
                    let zones = arms_zones(&a, arms, heap.cast(), schema, first, &mut nzones, err);
                    return_on_error!(err);
                    let want_dict = opt_slice(scans, narms)
                        .iter()
                        .any(|scan| !scan.rows.is_null() || scan.members);
                    let mut tdict = Vec::new();
                    if want_dict {
                        let st_nc = (*store).ncols.max(1) as usize;
                        tdict.resize(st_nc, false);
                        for j in 0..leaves.len() {
                            tdict[leaves[j] as usize] |= dict_leaves[j];
                        }
                    }
                    let mut o = CSiftStoreScanOpts::default();
                    o.rel = heap;
                    o.store = store;
                    o.snap = snap;
                    o.preds = sq.preds.cast();
                    o.npreds = sq.npreds;
                    o.leaves = leaves.as_ptr();
                    o.nleaves = nleaves;
                    o.nan_leaves = nan_leaves.as_ptr();
                    o.dict_leaves = if tdict.is_empty() {
                        ptr::null()
                    } else {
                        tdict.as_ptr()
                    };
                    o.grans = (&raw mut (*scans).grans);
                    o.tids_unneeded = tids_unneeded;
                    o.deferred_leaves = true;
                    o.zones = zones.cast();
                    o.nzones = nzones;
                    sift_f2as_pg_store_scan_sink(
                        &o,
                        sift_f2as_pg_arms_sink_fn(),
                        ptr::from_mut(&mut a).cast(),
                        &mut *err,
                    );
                    if !err_failed(err) {
                        sift_f2_agg_flush_grans(scans.cast());
                    }
                }
            } else {
                let lead = scans.cast::<c_void>();
                let spec0 = { (*agg_scan_arm).spec.cast::<c_void>() };
                let router = sift_f2as_pg_agg_scope_router(spec0.cast(), &mut *err);
                return_on_error!(err);
                (*lead.cast::<CAggScan>()).router = router;
                let mut nzones = 0i32;
                let zones = arms_zones(&a, arms, index.cast(), schema, first, &mut nzones, err);
                return_on_error!(err);
                sift_f2as_pg_agg_arms_scan_run(SiftF2asPgAggArmsScanRunArgs {
                    lead: lead.cast(),
                    cohort,
                    heap,
                    index,
                    keys,
                    nkeys,
                    snap,
                    zones,
                    nzones,
                    dict_leaves: dict_leaves.as_ptr(),
                    leaves: leaves.as_ptr(),
                    nleaves,
                    arms_ctx: ptr::from_mut(&mut a).cast(),
                    err: &mut *err,
                });
            }
            if !err_failed(err) {
                for i in 0..narms {
                    let si = scans.add(i).cast();
                    let arm_i = agg_scan_arm.add(i);
                    let star_i = (*arm_i).star;
                    sift_f2as_pg_agg_scan_end(si, star_i.cast(), &mut *err);
                    return_on_error!(err);
                }
            }
        })();
        err_status(err)
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_set_rows_bound(
    s: *const c_void,
    scan: *mut sift_abi::HostIndexScan,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let col = sift_f2as_pg_agg_rows_bound_leaf(s);
        if col >= 0 {
            let s = &*s.cast::<CAggScan>();
            let cols = &s.columns()[..col as usize];
            let sink_leaf = cols.iter().filter(|c| c.leaf >= 0).count() as c_int;
            let rows = s.rows;
            let bound = sift_agg_rows_bound(rows.cast());
            sift_f2as_pg_agg_scan_set_bound(scan, sink_leaf, bound.cast(), err);
        }
        err_status(err)
    }
}
