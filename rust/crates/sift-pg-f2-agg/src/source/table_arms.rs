use crate::common::{err_failed, err_status, finish_out, host_alloc_in};
use crate::consts::{AGG_SCAN_SIZE, SIFT_VET_VM, SK_ROW_HEADER};
use crate::leaf::pg::{
    CSiftStoreScanOpts, SiftF2asPgAggFoldSliceArgs, SiftF2asPgAggPreaggSetupArgs,
    SiftF2asPgAggVetSliceArgs, sift_f2as_pg_agg_dict_leaves, sift_f2as_pg_agg_ext_preds,
    sift_f2as_pg_agg_fold_batch_begin, sift_f2as_pg_agg_fold_slice, sift_f2as_pg_agg_par_attach,
    sift_f2as_pg_agg_preagg_setup, sift_f2as_pg_agg_recheck_row, sift_f2as_pg_agg_rows_bound_leaf,
    sift_f2as_pg_agg_scan_end, sift_f2as_pg_agg_scan_setup, sift_f2as_pg_agg_scope_router,
    sift_f2as_pg_agg_sink_fn, sift_f2as_pg_agg_spec_distinct, sift_f2as_pg_agg_star_joins_none,
    sift_f2as_pg_agg_vet_slice, sift_f2as_pg_agg_zone_tests, sift_f2as_pg_call_chunk_fn,
    sift_f2as_pg_col_rel, sift_f2as_pg_err_raise, sift_f2as_pg_part_dict_offer_fn,
    sift_f2as_pg_preagg_try_granule_fn, sift_f2as_pg_store_open, sift_f2as_pg_store_scan_open,
    sift_f2as_pg_store_scan_sink, sift_f2as_pg_vet_begin, sift_f2as_pg_vet_end,
};
use crate::proj::host_store::CSiftStoreQuals;
use crate::scan::batch::bridge::CSiftColRelPrefix;
use crate::scan::fill::CAggScan;
use crate::source::datum_sink::{
    sift_f2_agg_can_part_dict, sift_f2_agg_flush_grans, sift_f2_agg_scan_leaves,
};
use crate::source::qual_dim::sift_r3_rs_agg_dyn_preds;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COL_CMP_IN;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::table_dict_leaves_mask;
use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
use sift_pg_agg_exec::abi::win_topn::CSiftScopeWeights;
use sift_pg_agg_exec::compat::execution_kernels::topn_rows::sift_agg_rows_bound;
use sift_pg_agg_plan::plan::consts::SIFT_AGG_SCORE_ATTNO;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_slice};
use sift_pg_f2_scope::scope::unnest::run::abi::CScanKeyData;
use sift_pg_f2_storage::storage::abi::base::{CColPred, CColValue};
use sift_pg_f2_storage::storage::abi::structs::CSiftF2Store;
use sift_vec::{VEC_LEN, VEC_WORDS};
#[repr(C)]
#[derive(Copy, Clone)]
struct CFoldCol {
    attno: c_int,
    leaf: c_int,
    cls: c_int,
    scale: c_int,
}
pub(crate) unsafe fn sift_f2_agg_unit_weights(w: *const c_void) -> bool {
    unsafe {
        let Some(w) = w.cast::<CSiftScopeWeights>().as_ref() else {
            return false;
        };
        !w.entries.is_null()
            && opt_slice(w.entries, w.mask as usize + 1)
                .iter()
                .all(|entry| entry.count <= 1)
    }
}
pub(crate) unsafe fn sift_f2_agg_has_key(keys: *const c_void, nkeys: c_int, attno: i16) -> bool {
    unsafe {
        let keys = keys.cast::<CScanKeyData>();
        (0..nkeys.max(0) as usize).any(|i| {
            let key = keys.add(i);
            (*key).sk_attno == attno && (*key).sk_flags & SK_ROW_HEADER == 0
        })
    }
}
pub unsafe extern "C" fn sift_agg_fold_cols(
    s: *const sift_abi::handles::SiftAggScan,
    n: *mut c_int,
) -> *const sift_pg_agg_exec::abi::spec::CSiftAggFoldCol {
    let scan = s.cast::<CAggScan>();

    unsafe {
        *n = (*scan).nstore;
        (*scan).fold_cols.cast()
    }
}
unsafe fn alloc_table_nan_leaves(s: *const c_void, nleaves: c_int) -> *mut bool {
    unsafe {
        let nl = nleaves.max(1) as usize;
        let out = host_alloc_in(ptr::null_mut(), nl, 1, true).cast::<bool>();
        let scan = &*s.cast::<CAggScan>();
        let leaves = opt_slice_mut(out, nl);
        for col in scan.columns() {
            if let Some(flag) = leaves.get_mut(col.leaf as usize) {
                *flag = col.nan_ok;
            }
        }
        out
    }
}
unsafe fn alloc_table_dict_leaves(
    s: *const c_void,
    nleaves: c_int,
    err: *mut SiftErrBuf,
) -> *const bool {
    unsafe {
        let by_col = sift_f2as_pg_agg_dict_leaves(s, &mut *err);
        return_on_error!(err, ptr::null());
        let nl = nleaves.max(1) as usize;
        let out = host_alloc_in(ptr::null_mut(), nl, 1, true).cast::<bool>();
        let cols = (*s.cast::<CAggScan>()).columns();
        let leaves: Vec<_> = cols.iter().map(|col| col.leaf).collect();
        let ok = opt_slice(by_col, cols.len());
        let res = table_dict_leaves_mask(&leaves, ok, nleaves.max(0) as usize);
        write_slice(out, &res);
        out
    }
}
unsafe fn table_merge_ext(
    spec: *const sift_abi::handles::SiftAggSpec,
    rel: *mut HostRel,
    store: &CSiftF2Store,
    o: &mut CSiftStoreScanOpts,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let (mut ext, mut next) = (ptr::null_mut(), 0i32);
        sift_f2as_pg_agg_ext_preds(
            spec,
            rel,
            store.schema,
            store.att_first,
            &mut ext,
            &mut next,
            err,
        );
        if err_failed(err) || next <= 0 {
            return;
        }
        let total = (o.npreds + next) as usize;
        let all = (host_alloc_in(ptr::null_mut(), total * size_of::<CColPred>(), 8, false))
            .cast::<CColPred>();
        if o.npreds > 0 {
            ptr::copy_nonoverlapping(o.preds, all, o.npreds as usize);
        }
        ptr::copy_nonoverlapping(ext, all.add(o.npreds as usize), next as usize);
        o.preds = all;
        o.npreds += next;
        o.ext_recheck = true;
    }
}
unsafe fn table_set_bound(s: *const c_void, o: &mut CSiftStoreScanOpts) {
    unsafe {
        let col = sift_f2as_pg_agg_rows_bound_leaf(s);
        if col >= 0 {
            let scan = &*s.cast::<CAggScan>();
            o.bound = sift_agg_rows_bound(scan.rows.cast());
            o.bound_leaf = scan.columns()[col as usize].leaf;
        }
    }
}
unsafe fn scope_table_unit_quals(
    s: *mut c_void,
    store: &CSiftF2Store,
    quals: &CSiftStoreQuals,
    spec_buf: &mut Option<Box<CSiftAggSpec>>,
    quals_out: &mut CSiftStoreQuals,
) -> bool {
    unsafe {
        let scan = s.cast::<CAggScan>();
        let spec = (*scan).spec;
        let w = (*spec).scope_weights;
        if !sift_f2_agg_unit_weights(w) {
            return false;
        }
        let weights = &*w.cast::<CSiftScopeWeights>();
        let (byval, attno, typid, scale, jleaf) = (
            weights.byval,
            weights.col.attno,
            weights.col.typid,
            weights.col.scale,
            weights.col.jleaf,
        );
        if !byval || jleaf != 0 || scale != 0 || attno <= 0 {
            return false;
        }
        if typid != INT2OID && typid != INT4OID && typid != INT8OID {
            return false;
        }
        let leaf = *store.att_first.add(attno as usize);
        if leaf < 0 {
            return false;
        }
        let entries = opt_slice(weights.entries, weights.mask as usize + 1);
        let n = entries.iter().filter(|entry| entry.count != 0).count();
        let mut copy = Box::<CSiftAggSpec>::new_uninit();
        ptr::copy_nonoverlapping(spec, copy.as_mut_ptr(), 1);
        let copy = spec_buf.insert(copy.assume_init());
        copy.scope_weights = ptr::null();
        (*scan).spec = &**copy;
        *quals_out = *quals;
        if n == 0 {
            quals_out.possible = false;
            return true;
        }
        let vals =
            host_alloc_in(ptr::null_mut(), n * size_of::<CColValue>(), 8, true).cast::<CColValue>();
        let output = opt_slice_mut(vals, n);
        for (val, entry) in output
            .iter_mut()
            .zip(entries.iter().filter(|e| e.count != 0))
        {
            let d = entry.member;
            let iv = if typid == INT2OID {
                i64::from(d as i16)
            } else if typid == INT4OID {
                i64::from(d as i32)
            } else {
                d as i64
            };
            val.v_bits = iv as u64;
        }
        let qn = quals_out.npreds.max(0) as usize;
        let preds = host_alloc_in(ptr::null_mut(), (qn + 1) * size_of::<CColPred>(), 8, true)
            .cast::<CColPred>();
        if qn > 0 {
            ptr::copy_nonoverlapping(quals_out.preds.cast::<CColPred>(), preds, qn);
        }
        let pred = &mut *preds.add(qn);
        pred.col = leaf;
        pred.op = SIFT_COL_CMP_IN as c_int;
        pred.nvals = n as c_int;
        pred.vals = vals;
        quals_out.preds = preds.cast();
        quals_out.npreds = (qn + 1) as c_int;
        true
    }
}
unsafe fn scan_prune_inputs(
    o: &mut CSiftStoreScanOpts,
    spec: *const sift_abi::handles::SiftAggSpec,
    rel: *mut HostRel,
    star: *mut c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let zones =
            sift_f2as_pg_agg_zone_tests(spec, rel.cast(), star, &mut o.nzones, stats, &mut *err);
        o.zones = zones.cast();
        return_on_error!(err, false);
        let preds = (&raw mut o.dyn_preds).cast();
        let _ = sift_r3_rs_agg_dyn_preds(spec, rel.cast(), &mut o.ndyn_preds, preds, &mut *err);
        !err_failed(err)
    }
}
unsafe fn bind_table_rows(
    s: *mut c_void,
    store: &CSiftF2Store,
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    star: *mut c_void,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let scan = &mut *s.cast::<CAggScan>();
        scan.host = rel.cast();
        scan.is_table = true;
        scan.rows_rel = rel.cast();
        scan.rows_snap = snap.cast();
        sift_f2as_pg_agg_scan_setup(s, (*store.schema).cols, store.att_first, star, err);
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_table_morsels(
    s: *mut c_void,
    rel: *mut HostRel,
    quals: *const CSiftStoreQuals,
    snap: *mut sift_abi::HostSnap,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let agg_scan = s.cast::<CAggScan>();
    unsafe {
        (|| {
            let store = sift_f2as_pg_store_open(rel, err);
            if err_failed(err) || store.is_null() {
                return;
            }
            let q = &*quals;
            if q.recheck {
                sift_f2as_pg_err_raise(
                    2,
                    ptr::null_mut(),
                    0,
                    c"sift: an aggregate scan of a table with a qual its store does not decide exactly (core/store/table_qual.c)".as_ptr(),
                    c"".as_ptr(),
                    err,
                );
                return;
            }
            let o_ptr = host_alloc_in(ptr::null_mut(), size_of::<CSiftStoreScanOpts>(), 8, true)
                .cast::<CSiftStoreScanOpts>();
            bind_table_rows(s, &*store, rel, snap, star, &mut *err);
            return_on_error!(err);
            let mut nleaves = 0i32;
            let leaves = sift_f2_agg_scan_leaves(s, &mut nleaves);
            (*agg_scan).leaves = leaves;
            let spec = (*agg_scan).spec;
            let stats = (*agg_scan).stats;
            let tid_range = (*spec).tid_range;
            let nan_leaves = alloc_table_nan_leaves(s, (*store).ncols);
            let dict_leaves = alloc_table_dict_leaves(s, (*store).ncols, err);
            return_on_error!(err);
            let o = &mut *o_ptr;
            o.rel = rel;
            o.store = store;
            o.snap = snap;
            o.preds = q.preds.cast();
            o.npreds = q.npreds;
            o.leaves = leaves;
            o.nleaves = nleaves;
            o.nan_leaves = nan_leaves;
            o.dict_leaves = dict_leaves;
            o.router = (*agg_scan).router;
            o.grans = (&raw mut (*agg_scan).grans);
            o.tids_unneeded = (*agg_scan).rows.is_null() && !(*agg_scan).members && !tid_range;
            o.deferred_leaves = true;
            table_merge_ext(spec.cast(), rel, &*(store), o, &mut *err);
            return_on_error!(err);
            table_set_bound(s, o);
            if !scan_prune_inputs(o, spec.cast(), rel, star, stats.cast(), err) {
                return;
            }
            let emit = { (*agg_scan).emit };
            let preagg =
                if emit.is_some() && !tid_range && !sift_f2as_pg_agg_spec_distinct(spec.cast()) {
                    let (mut sk, mut nsk, mut pl) = (ptr::null(), 0i32, ptr::null());
                    let pa = sift_f2as_pg_agg_preagg_setup(SiftF2asPgAggPreaggSetupArgs {
                        s,
                        rel: ptr::null_mut(),
                        snap,
                        first: (*store).att_first,
                        star: ptr::null_mut(),
                        cover: false,
                        preds: ptr::null(),
                        npreds: 0,
                        skip_io: &mut sk,
                        nskip_io: &mut nsk,
                        plan_out: &mut pl,
                        err: &mut *err,
                    });
                    return_on_error!(err);
                    pa
                } else {
                    ptr::null_mut()
                };
            (*agg_scan).preagg = preagg;
            o.gran_sink = if !preagg.is_null() {
                sift_f2as_pg_preagg_try_granule_fn().cast_mut()
            } else {
                ptr::null_mut()
            };
            o.gran_arg = preagg;
            let sc = sift_f2as_pg_store_scan_open(o, err);
            return_on_error!(err);
            (*agg_scan).store_scan = sc;
            (*agg_scan).unsatisfiable = !q.possible;
        })();
        err_status(err)
    }
}
pub(crate) struct SiftR3RsAggScanTableRunArgs {
    pub(crate) s: *mut c_void,
    pub(crate) rel: *mut HostRel,
    pub(crate) quals: *const CSiftStoreQuals,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) skip: *const u64,
    pub(crate) nskip: c_int,
    pub(crate) star: *mut c_void,
    pub(crate) next_chunk: *const c_void,
    pub(crate) chunk_arg: *mut c_void,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_table_run(
    SiftR3RsAggScanTableRunArgs {
        s,
        rel,
        quals,
        snap,
        skip,
        nskip,
        star,
        next_chunk,
        chunk_arg,
        err,
    }: SiftR3RsAggScanTableRunArgs,
) -> SiftStatus {
    let agg_scan = s.cast::<CAggScan>();
    unsafe {
        let mut spec_buf = None;
        let scan = agg_scan;
        let original = (*scan).spec;
        (|| {
            let store = sift_f2as_pg_store_open(rel, err);
            if err_failed(err) || store.is_null() {
                return;
            }
            let mut quals_copy = CSiftStoreQuals::default();
            let use_q = if scope_table_unit_quals(
                s,
                &*(store),
                &*(quals),
                &mut spec_buf,
                &mut quals_copy,
            ) {
                &quals_copy
            } else {
                &*quals
            };
            if (*quals).recheck {
                sift_f2as_pg_err_raise(
                    2,
                    ptr::null_mut(),
                    0,
                    c"sift: an aggregate scan of a table with a qual its store does not decide exactly (core/store/table_qual.c)".as_ptr(),
                    c"".as_ptr(),
                    err,
                );
                return;
            }
            let spec = (*agg_scan).spec;
            let stats = (*agg_scan).stats;
            let tid_range = (*spec).tid_range;
            let mut o = CSiftStoreScanOpts::default();
            o.rel = rel;
            o.store = store;
            o.snap = snap;
            o.preds = use_q.preds.cast();
            o.npreds = use_q.npreds;
            o.skip_gens = skip;
            o.nskip_gens = nskip;
            o.row_mask = (*spec).cpu_rows;
            o.router = (*agg_scan).router;
            o.grans = (&raw mut (*agg_scan).grans);
            o.tid_range = tid_range;
            o.tid_lo = (*spec).tid_lo;
            o.tid_hi = (*spec).tid_hi;
            bind_table_rows(s, &*store, rel, snap, star, &mut *err);
            return_on_error!(err);
            let pipe = (*agg_scan).pipe;
            let reads =
                use_q.possible && (pipe.is_null() || !sift_f2as_pg_agg_star_joins_none(star));
            o.leaves = sift_f2_agg_scan_leaves(s, &mut o.nleaves);
            if !scan_prune_inputs(&mut o, spec.cast(), rel, star, stats.cast(), err) {
                return;
            }
            table_merge_ext(spec.cast(), rel, &*(store), &mut o, &mut *err);
            return_on_error!(err);
            o.nan_leaves = alloc_table_nan_leaves(s, (*store).ncols);
            o.dict_leaves = alloc_table_dict_leaves(s, (*store).ncols, err);
            return_on_error!(err);
            if next_chunk.is_null() && sift_f2_agg_can_part_dict(s) {
                o.part_dict_sink = sift_f2as_pg_part_dict_offer_fn().cast_mut();
            }
            let (rows, group, scope_member) = (
                (*agg_scan).rows,
                (*agg_scan).group,
                (*agg_scan).scope_member.cast_mut().cast::<u8>(),
            );
            o.tids_unneeded = rows.is_null() && !((*agg_scan).members) && !tid_range;
            o.deferred_leaves = true;
            let want_preagg = scope_member.is_null()
                && use_q.possible
                && !tid_range
                && rows.is_null()
                && !group.is_null();
            let want_cover =
                reads && next_chunk.is_null() && o.ndyn_preds == 0 && o.row_mask.is_null();
            if want_preagg {
                let pa = sift_f2as_pg_agg_preagg_setup(SiftF2asPgAggPreaggSetupArgs {
                    s,
                    rel,
                    snap,
                    first: (*store).att_first,
                    star,
                    cover: want_cover,
                    preds: o.preds,
                    npreds: o.npreds,
                    skip_io: &mut o.skip_gens,
                    nskip_io: &mut o.nskip_gens,
                    plan_out: (&raw mut o.plan).cast(),
                    err: &mut *err,
                });
                return_on_error!(err);
                (*agg_scan).preagg = pa;
                if !pa.is_null() {
                    o.gran_sink = sift_f2as_pg_preagg_try_granule_fn().cast_mut();
                    o.gran_arg = pa;
                }
            }
            table_set_bound(s, &mut o);
            let derived_preagg = (*spec).derived_preagg;
            if derived_preagg == 0
                && o.row_mask.is_null()
                && scope_member.is_null()
                && use_q.possible
                && !tid_range
                && next_chunk.is_null()
                && pipe.is_null()
                && (!group.is_null()) != (!rows.is_null())
            {
                sift_f2as_pg_agg_par_attach(s, rel, snap, (*store).att_first, &mut o, &mut *err);
                return_on_error!(err);
            }
            let sink_fn = sift_f2as_pg_agg_sink_fn();
            if reads && next_chunk.is_null() {
                sift_f2as_pg_store_scan_sink(&o, sink_fn, s, &mut *err);
            } else if reads {
                let mut bridge = ptr::null();
                while sift_f2as_pg_call_chunk_fn(next_chunk, chunk_arg, &mut bridge, &mut *err) {
                    return_on_error!(err);
                    let ntids = (*bridge.cast::<sift_pg_base::abi::engine::SiftTidBridge>()).ntids;
                    (*stats).chunks += 1;
                    (*stats).bridge_tids += ntids;
                    o.bridge = bridge.cast();
                    sift_f2as_pg_store_scan_sink(&o, sink_fn, s, &mut *err);
                    return_on_error!(err);
                }
            }
            if !err_failed(err) {
                sift_f2_agg_flush_grans(s.cast());
                sift_f2as_pg_agg_scan_end(s, star, &mut *err);
            }
        })();
        if spec_buf.is_some() {
            (*scan).spec = original;
        }
        err_status(err)
    }
}
pub(crate) struct SiftR3RsAggScanTableArgs<'a0> {
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) g: *mut c_void,
    pub(crate) rel: *mut HostRel,
    pub(crate) quals: *const CSiftStoreQuals,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) skip: *const u64,
    pub(crate) nskip: c_int,
    pub(crate) stats: *mut sift_abi::handles::SiftAggScanStats,
    pub(crate) star: *mut c_void,
    pub(crate) next_chunk: *const c_void,
    pub(crate) chunk_arg: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_table(
    SiftR3RsAggScanTableArgs {
        spec,
        g,
        rel,
        quals,
        snap,
        skip,
        nskip,
        stats,
        star,
        next_chunk,
        chunk_arg,
        err,
    }: SiftR3RsAggScanTableArgs<'_>,
) -> SiftStatus {
    unsafe {
        let router = sift_f2as_pg_agg_scope_router(spec, err);
        sift_pg_base::try_status!(err_status(err));
        let mut s_buf = Box::new(core::mem::zeroed::<crate::scan::fill::CAggScan>());
        let s = ptr::from_mut(s_buf.as_mut()).cast::<u8>();
        let agg_scan = s.cast::<CAggScan>();
        (*agg_scan).spec = spec.cast();
        (*agg_scan).group = g;
        (*agg_scan).stats = stats.cast();
        (*agg_scan).router = router;
        sift_r3_rs_agg_scan_table_run(SiftR3RsAggScanTableRunArgs {
            s: s.cast(),
            rel,
            quals,
            snap,
            skip,
            nskip,
            star,
            next_chunk,
            chunk_arg,
            err,
        })
    }
}
pub(crate) struct SiftR3RsAggFoldBeginArgs<'a0> {
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) g: *mut c_void,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) stats: *mut sift_abi::handles::SiftAggScanStats,
    pub(crate) recheck: sift_pg_agg_exec::abi::spec::HybridRecheck,
    pub(crate) recheck_arg: *mut c_void,
    pub(crate) out: &'a0 mut *mut c_void,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_agg_fold_begin(
    SiftR3RsAggFoldBeginArgs {
        spec,
        g,
        heap,
        index,
        snap,
        stats,
        recheck,
        recheck_arg,
        out,
        err,
    }: SiftR3RsAggFoldBeginArgs<'_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> *mut c_void {
            let s = host_alloc_in(ptr::null_mut(), AGG_SCAN_SIZE, 64, true);
            let agg_scan = s.cast::<CAggScan>();
            let is_table = index.is_null();
            let host = if is_table { heap } else { index };
            (*agg_scan).spec = spec.cast();
            (*agg_scan).group = g;
            (*agg_scan).stats = stats.cast();
            (*agg_scan).recheck = recheck;
            (*agg_scan).recheck_arg = recheck_arg;
            (*agg_scan).host = host.cast();
            (*agg_scan).is_table = is_table;
            (*agg_scan).rows_rel = heap.cast();
            (*agg_scan).rows_snap = snap.cast();
            let (cols, first) = if !is_table {
                let cr = sift_f2as_pg_col_rel(index, false, ptr::null_mut(), err);
                if err_failed(err) || cr.is_null() {
                    return ptr::null_mut();
                }
                let rel = cr.cast::<CSiftColRelPrefix>();
                let sc = (*rel)
                    .schema
                    .cast::<sift_pg_f2_storage::storage::abi::structs::CSiftColSchema>();
                let fi = (*rel).first;
                ((*sc).cols, fi)
            } else {
                let st = sift_f2as_pg_store_open(heap, err);
                if err_failed(err) || st.is_null() {
                    return ptr::null_mut();
                }
                ((*(*st).schema).cols, (*st).att_first.cast_const())
            };
            sift_f2as_pg_agg_scan_setup(s.cast(), cols, first, ptr::null_mut(), &mut *err);
            return_on_error!(err, ptr::null_mut());
            sift_f2as_pg_vet_begin(
                (&raw mut (*agg_scan).vet).cast(),
                heap,
                snap,
                stats,
                ptr::null_mut(),
                &mut *err,
            );
            return_on_error!(err, ptr::null_mut());
            let cols = (*agg_scan).columns();
            let pub_arr = host_alloc_in(
                ptr::null_mut(),
                cols.len().max(1) * size_of::<CFoldCol>(),
                8,
                false,
            )
            .cast::<CFoldCol>();
            let mut nstore = 0i32;
            for col in cols.iter().filter(|col| col.attno != SIFT_AGG_SCORE_ATTNO) {
                pub_arr.add(nstore as usize).write(CFoldCol {
                    attno: col.attno,
                    leaf: col.leaf,
                    cls: col.cls as c_int,
                    scale: col.scale,
                });
                nstore += 1;
            }
            (*agg_scan).fold_cols = pub_arr.cast();
            (*agg_scan).nstore = nstore;
            s.cast()
        })();
        finish_out(out, err, res)
    }
}
pub(crate) struct SiftR3RsAggFoldBatchScoredArgs {
    pub(crate) s: *mut c_void,
    pub(crate) tid: *const u64,
    pub(crate) live: *const u64,
    pub(crate) maybe: *const u64,
    pub(crate) views: *const c_void,
    pub(crate) score: *const f32,
    pub(crate) total: c_int,
    pub(crate) vm_trusted: sift_pg_agg_exec::abi::spec::HybridTrusted,
    pub(crate) vm_arg: *mut c_void,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_agg_fold_batch_scored(
    SiftR3RsAggFoldBatchScoredArgs {
        s,
        tid,
        live,
        maybe,
        views,
        score,
        total,
        vm_trusted,
        vm_arg,
        err,
    }: SiftR3RsAggFoldBatchScoredArgs,
) -> SiftStatus {
    let scan = s.cast::<CAggScan>();

    unsafe {
        (|| {
            sift_f2as_pg_agg_fold_batch_begin(s, vm_trusted, vm_arg, &mut *err);
            return_on_error!(err);
            let (stats, recheck, recheck_arg, bs) = (
                (*scan).stats,
                (*scan).recheck,
                (*scan).recheck_arg,
                &raw mut (*scan).bs,
            );
            let bs_mask = (&raw mut (*bs).mask).cast::<u64>();
            let mut off = 0i32;
            while off < total {
                let n = (VEC_LEN as c_int).min(total - off);
                (*stats).batches += 1;
                sift_f2as_pg_agg_vet_slice(SiftF2asPgAggVetSliceArgs {
                    s,
                    part: ptr::null(),
                    live,
                    tid,
                    why: SIFT_VET_VM,
                    off,
                    n,
                    err: &mut *err,
                });
                return_on_error!(err);
                if !maybe.is_null() {
                    let words = (n as usize).div_ceil(64).min(VEC_WORDS);
                    let mut n_active = (*bs).n_active;
                    for w in 0..words {
                        let rem = (n as usize) - w * 64;
                        let lim = if rem >= 64 { !0u64 } else { (1u64 << rem) - 1 };
                        let mut bits = (*maybe.add((off as usize) / 64 + w)) & lim;
                        while bits != 0 {
                            let bit = bits.trailing_zeros() as usize;
                            bits &= bits - 1;
                            let r = w * 64 + bit;
                            let t = *tid.add((off as usize) + r);
                            let keep =
                                sift_f2as_pg_agg_recheck_row(recheck, recheck_arg, t, &mut *err);
                            return_on_error!(err);
                            if keep {
                                *bs_mask.add(w) |= 1u64 << (r & 63);
                                n_active += 1;
                            }
                        }
                    }
                    (*bs).n_active = n_active;
                    (*bs).all_active = i32::from(n_active) == n;
                }
                if (*bs).n_active > 0 {
                    sift_f2as_pg_agg_fold_slice(SiftF2asPgAggFoldSliceArgs {
                        s,
                        views,
                        score,
                        tid,
                        pgen: 0,
                        off,
                        n,
                        err: &mut *err,
                    });
                    return_on_error!(err);
                }
                off += VEC_LEN as c_int;
            }
        })();
        err_status(err)
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_fold_end(s: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        sift_f2as_pg_vet_end((&raw mut (*s.cast::<CAggScan>()).vet).cast(), err);
        if !err_failed(err) {
            sift_f2as_pg_agg_scan_end(s, ptr::null_mut(), err);
        }
    }
    err_status(err)
}
pub(crate) use crate::source::part_reads::{
    SiftR3RsF2aggFetchArgs, SiftR3RsF2aggSlabArgs, f2agg_part_why, sift_r3_rs_f2agg_fetch,
    sift_r3_rs_f2agg_slab, sift_r3_rs_f2agg_vet, sift_r3_rs_f2agg_zones,
};
pub(crate) use crate::source::read::{
    sift_r3_rs_f2agg_begin, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_entry_meets_time,
    sift_r3_rs_f2agg_granule, sift_r3_rs_f2agg_granule_begin, sift_r3_rs_f2agg_granule_tids_rows,
    sift_r3_rs_f2agg_granule_views_rows, sift_r3_rs_f2agg_part_close,
    sift_r3_rs_f2agg_part_meets_time, sift_r3_rs_f2agg_part_open, sift_r3_rs_f2agg_pending,
    sift_r3_rs_f2agg_time_window,
};
pub(crate) use crate::source::scan_arms::sift_r3_rs_agg_scan_set_rows_bound;
