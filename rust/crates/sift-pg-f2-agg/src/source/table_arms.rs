use crate::common::call_eb;
use crate::consts::{SIFT_VET_VM, SK_ROW_HEADER};
use crate::leaf::pg::sift_f2as_pg_agg_dyn_preds;
use crate::leaf::pg::{
    CSiftStoreScanOpts, sift_f2as_pg_agg_par_attach, sift_f2as_pg_agg_preagg_setup, sift_f2as_pg_agg_recheck_row,
    sift_f2as_pg_agg_scan_end, sift_f2as_pg_agg_scope_router, sift_f2as_pg_agg_spec_distinct,
    sift_f2as_pg_agg_star_joins_none, sift_f2as_pg_call_chunk_fn, sift_f2as_pg_col_rel, sift_f2as_pg_err_raise,
    sift_f2as_pg_preagg_try_granule_fn, sift_f2as_pg_store_open, sift_f2as_pg_store_scan_open, sift_f2as_pg_vet_begin,
    sift_f2as_pg_vet_end,
};
use crate::preagg::core::abi::CSiftStoreQuals;
use crate::preagg::core::views::{AggSpecView, StoreView, ValidMut, ValidRef};
use crate::scan::fill::CAggScan;
use crate::scan::fill::CFoldCol;
use crate::scan::fill::ScanSchema;
use crate::scan::fill::array::ScanArray;
use crate::scan::fill::scan::setup::scan_setup_impl;
use crate::source::datum_sink::{sift_f2_agg_can_part_dict, sift_f2_agg_scan_leaves};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::col::SIFT_COL_CMP_IN;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_f2_agg::scan::table_dict_leaves_mask;
use sift_host::SiftError;
use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::topn_rows::sift_agg_rows_bound;
use sift_pg_agg_plan::plan::consts::SIFT_AGG_SCORE_ATTNO;
use sift_pg_base::abi::agg_types::CSiftScanRowMask;
use sift_pg_base::abi::agg_types::CSiftScopeWeights;
use sift_pg_base::guard::copy_opt;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::gateway::palloc_aligned_in_checked;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_f2_storage::storage::abi::base::{CColPred, CColValue};
use sift_pg_sys::pg::ScanKeyData;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) fn sift_f2_agg_unit_weights(w: &CSiftScopeWeights) -> bool {
    unsafe { !w.entries.is_null() && opt_slice(w.entries, w.mask as usize + 1).iter().all(|entry| entry.count <= 1) }
}
pub(crate) fn sift_f2_agg_has_key(keys: &[ScanKeyData], attno: i16) -> bool {
    keys.iter().any(|key| key.sk_attno == attno && key.sk_flags & SK_ROW_HEADER == 0)
}
pub unsafe extern "C" fn sift_agg_fold_cols(
    s: *const sift_abi::handles::SiftAggScan,
    n: *mut c_int,
) -> *const sift_pg_agg_exec::abi::spec::CSiftAggFoldCol {
    unsafe {
        let scan = &*s.cast::<CAggScan<'_>>();
        *n = scan.fold_cols.count();
        scan.fold_cols.as_ptr().cast_mut().cast()
    }
}
type AggScanRef<'a> = ValidRef<'a, CAggScan<'a>>;
fn alloc_table_nan_leaves(scan: AggScanRef<'_>, nleaves: c_int) -> Result<*mut bool, SiftError> {
    let scan = scan.0;
    unsafe {
        let nl = nleaves.max(1) as usize;
        let out = palloc_aligned_in_checked(ptr::null_mut(), nl, 1, true)?.cast::<bool>();

        let leaves = opt_slice_mut(out, nl);
        for col in &*scan.cols {
            if let Some(flag) = leaves.get_mut(col.leaf as usize) {
                *flag = col.nan_ok;
            }
        }
        Ok(out)
    }
}
fn alloc_table_dict_leaves(scan: &CAggScan<'_>, nleaves: c_int) -> Result<*const bool, SiftError> {
    let n = nleaves.max(0) as usize;
    let out = palloc_aligned_in_checked(ptr::null_mut(), n.max(1), 1, true)?.cast::<bool>();
    let leaves = unsafe { opt_slice_mut(out, n) };
    table_dict_leaves_mask(
        scan.cols.iter().map(|c| (c.leaf, crate::scan::fill::col_dict_ok(c) || c.member_key)),
        leaves,
    );
    Ok(out)
}
fn table_merge_ext(spec: AggSpecView<'_>, rel: &HostRel, o: &mut CSiftStoreScanOpts) -> Result<(), SiftError> {
    unsafe {
        let ext = crate::scan::zones::agg_ext_preds(spec.raw(), rel, None)?;
        let next = ext.len() as i32;
        if next <= 0 {
            return Ok(());
        }
        let total = (o.npreds + next) as usize;
        let all = alloc_typed::<CColPred>(total, false)?;
        let base = o.npreds as usize;
        let all_sl = sift_pg_base::guard::opt_slice_mut(all, base + ext.len());
        if base > 0 {
            all_sl[..base].copy_from_slice(sift_pg_base::guard::opt_slice(o.preds, base));
        }
        copy_opt(ext.as_ptr().cast(), all_sl[base..].as_mut_ptr(), ext.len());
        o.preds = all;
        o.npreds += next;
        o.ext_recheck = true;
        Ok(())
    }
}
pub(crate) fn scan_rows_bound(s: &CAggScan<'_>) -> Option<(usize, *const c_void)> {
    unsafe {
        let col = crate::scan::fill::scan::sift_f2_agg_rows_bound_leaf(s);
        (col >= 0).then(|| {
            let rows = s.rows.map_or(ptr::null_mut(), |h| h.as_ptr());
            let bound = sift_agg_rows_bound(sift_pg_base::pg::borrow::PgRef::from_raw(rows.cast()))
                .map_or(ptr::null(), |b| b.as_ptr().cast());
            (col as usize, bound)
        })
    }
}
fn table_set_bound(s: AggScanRef<'_>, o: &mut CSiftStoreScanOpts) {
    if let Some((col, bound)) = scan_rows_bound(s.0) {
        o.bound = bound.cast();
        o.bound_leaf = s.0.cols[col].leaf;
    }
}
fn scope_table_unit_quals<'a>(
    s: AggScanMut<'_, 'a>,
    store: StoreView<'_>,
    quals: &CSiftStoreQuals,
    original: &mut Option<&'a CSiftAggSpec>,
    quals_out: &mut CSiftStoreQuals,
) -> Result<bool, SiftError> {
    let s = s.0;
    unsafe {
        let scan = &mut *s;
        let spec = &*scan.spec;
        let Some(weights) = spec.scope_weights.as_ref() else {
            return Ok(false);
        };
        if !sift_f2_agg_unit_weights(weights) {
            return Ok(false);
        }
        let (byval, attno, typid, scale, jleaf) =
            (weights.byval, weights.col.attno, weights.col.typid, weights.col.scale, weights.col.jleaf);
        if !byval || jleaf != 0 || scale != 0 || attno <= 0 {
            return Ok(false);
        }
        if typid != INT2OID && typid != INT4OID && typid != INT8OID {
            return Ok(false);
        }
        let leaf = opt_slice(store.att_first, attno as usize + 1)[attno as usize];
        if leaf < 0 {
            return Ok(false);
        }
        let entries = opt_slice(weights.entries, weights.mask as usize + 1);
        let n = entries.iter().filter(|entry| entry.count != 0).count();
        *original = Some(scan.drop_scope_weights()?);
        *quals_out = *quals;
        if n == 0 {
            quals_out.possible = false;
            return Ok(true);
        }
        let vals = alloc_typed::<CColValue>(n, true)?;
        let output = opt_slice_mut(vals, n);
        for (val, entry) in output.iter_mut().zip(entries.iter().filter(|e| e.count != 0)) {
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
        let preds = alloc_typed::<CColPred>(qn + 1, true)?;
        if qn > 0 {
            copy_opt(quals_out.preds.cast::<CColPred>(), preds, qn);
        }
        let pred = &mut opt_slice_mut(preds, qn + 1)[qn];
        pred.col = leaf;
        pred.op = SIFT_COL_CMP_IN as c_int;
        pred.nvals = n as c_int;
        pred.vals = vals;
        quals_out.preds = preds.cast();
        quals_out.npreds = (qn + 1) as c_int;
        Ok(true)
    }
}
fn scan_prune_inputs(
    o: &mut CSiftStoreScanOpts,
    spec: &sift_abi::handles::SiftAggSpec,
    rel: &HostRel,
    star: Option<&sift_abi::handles::SiftAggStarRun>,
    stats: Option<&mut sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats>,
) -> Result<(), SiftError> {
    unsafe {
        let zones = crate::scan::zones::zone_tests_impl(&*ptr::from_ref(spec).cast(), rel, star, stats)?;
        o.nzones = zones.len() as c_int;
        o.zones = if zones.is_empty() { ptr::null() } else { zones.as_ptr().cast() };
        let preds = sift_f2as_pg_agg_dyn_preds(spec, rel)?;
        o.ndyn_preds = preds.len() as i32;
        o.dyn_preds = if preds.is_empty() { ptr::null() } else { preds.as_ptr().cast() };
        Ok(())
    }
}
type AggScanMut<'a, 'b> = ValidMut<'a, CAggScan<'b>>;
fn bind_table_rows<'a>(
    s: AggScanMut<'_, 'a>,
    store: StoreView<'_>,
    rel: &'a HostRel,
    snap: Option<&'a sift_abi::HostSnap>,
    star: Option<&'a sift_abi::handles::SiftAggStarRun>,
) -> Result<(), SiftError> {
    let s = s.0;
    let scan = &mut *s;
    scan.host = Some(rel);
    scan.is_table = true;
    scan.rows_rel = Some(rel);
    scan.rows_snap = snap;
    scan_setup_impl(&mut *scan, ScanSchema::from_store(store.raw()), star)
}
fn reject_table_recheck_qual() -> Result<(), SiftError> {
    call_eb(|eb| unsafe {
        sift_f2as_pg_err_raise(
            2,
            ptr::null_mut(),
            0,
            c"sift: an aggregate scan of a table with a qual its store does not decide exactly (core/store/table_qual.c)".as_ptr(),
            c"".as_ptr(),
            eb,
        );
    })
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_table_morsels<'a>(
    s: &mut CAggScan<'a>,
    rel: &'a HostRel,
    quals: &CSiftStoreQuals,
    snap: Option<&'a sift_abi::HostSnap>,
    star: *mut c_void,
) -> Result<(), SiftError> {
    let s: *mut c_void = ptr::from_mut(s).cast();
    let snapshot = snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr);
    unsafe {
        let agg_scan = &mut *s.cast::<CAggScan<'_>>();
        let store = call_eb(|eb| sift_f2as_pg_store_open(rel, eb))?;
        let store_ref = store.as_ref().ok_or_else(|| SiftError::invariant("aggregate scan requires a table store"))?;
        let q = quals;
        if q.recheck {
            return reject_table_recheck_qual();
        }
        let o = &mut *alloc_typed::<CSiftStoreScanOpts>(1, true)?;
        bind_table_rows(
            AggScanMut::new(agg_scan),
            StoreView::new(store_ref),
            rel,
            snap,
            star.cast::<sift_abi::handles::SiftAggStarRun>().as_ref(),
        )?;
        agg_scan.leaves = sift_f2_agg_scan_leaves(
            agg_scan,
            McxtRef::from_raw(agg_scan.cx.as_ref().map_or(ptr::null_mut(), |c| c.mcxt().as_ptr())),
        )?;
        let spec = agg_scan.spec;
        let stats = agg_scan.stats.as_ptr();
        let tid_range = (*spec).tid_range;
        let nan_leaves = alloc_table_nan_leaves(AggScanRef::new(agg_scan), store_ref.ncols)?;
        let dict_leaves = alloc_table_dict_leaves(agg_scan, store_ref.ncols)?;
        o.rel = rel.as_ptr();
        o.store = store;
        o.snap = snapshot;
        o.preds = q.preds.cast();
        o.npreds = q.npreds;
        (o.leaves, o.nleaves) = (agg_scan.leaves.as_ptr().cast_mut(), agg_scan.leaves.count());
        o.nan_leaves = nan_leaves;
        o.dict_leaves = dict_leaves;
        o.router = agg_scan.router.map_or(ptr::null_mut(), |h| h.as_ptr()).cast();
        o.grans = &raw mut agg_scan.grans;
        o.tids_unneeded = agg_scan.rows.is_none() && !agg_scan.members && !tid_range;
        o.deferred_leaves = true;
        table_merge_ext(AggSpecView::new(spec), rel, o)?;
        table_set_bound(AggScanRef::new(agg_scan), o);
        scan_prune_inputs(
            o,
            &*ptr::from_ref(spec).cast(),
            rel,
            star.cast::<sift_abi::handles::SiftAggStarRun>().as_ref(),
            stats.cast::<sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats>().as_mut(),
        )?;
        let preagg =
            if agg_scan.emit.is_some() && !tid_range && !sift_f2as_pg_agg_spec_distinct(&*ptr::from_ref(spec).cast()) {
                let (mut sk, mut nsk, mut pl) = (ptr::null(), 0i32, ptr::null());
                call_eb(|eb| {
                    sift_f2as_pg_agg_preagg_setup(
                        agg_scan,
                        None,
                        snap,
                        store_ref.att_first.as_ref(),
                        None,
                        false,
                        &[],
                        &mut sk,
                        &mut nsk,
                        &mut pl,
                        eb,
                    )
                })?
            } else {
                ptr::null_mut()
            };
        agg_scan.preagg = preagg.cast::<sift_abi::handles::SiftAggPreagg>().as_ref();
        o.gran_sink = if !preagg.is_null() { sift_f2as_pg_preagg_try_granule_fn().cast_mut() } else { ptr::null_mut() };
        o.gran_arg = preagg;
        let opened = call_eb(|eb| sift_f2as_pg_store_scan_open(o, eb))?.cast::<sift_abi::handles::SiftStoreScan>();
        agg_scan.store_scan = Some(opened.as_ref().ok_or_else(|| SiftError::invariant("table scan did not open"))?);
        agg_scan.unsatisfiable = !q.possible;
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_table_run<'a>(
    s: &mut CAggScan<'a>,
    rel: &'a HostRel,
    quals: &CSiftStoreQuals,
    snap: Option<&'a sift_abi::HostSnap>,
    skip: *const u64,
    nskip: c_int,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
) -> Result<(), SiftError> {
    let s: *mut c_void = ptr::from_mut(s).cast();
    let snapshot = snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr);
    unsafe {
        let mut original = None;
        let scan = s.cast::<CAggScan<'_>>();
        let res = (|| -> Result<(), SiftError> {
            let store = call_eb(|eb| sift_f2as_pg_store_open(rel, eb))?;
            if store.is_null() {
                return Ok(());
            }
            let store_ref = &*store;
            let qr = quals;
            let mut quals_copy = CSiftStoreQuals::default();
            let use_q = if scope_table_unit_quals(
                AggScanMut::new(&mut *s.cast()),
                StoreView::new(store_ref),
                qr,
                &mut original,
                &mut quals_copy,
            )? {
                &quals_copy
            } else {
                qr
            };
            if qr.recheck {
                return reject_table_recheck_qual();
            }
            let agg_scan = &mut *scan;
            let spec = &*agg_scan.spec;
            let stats = agg_scan.stats.as_ptr();
            let tid_range = spec.tid_range;
            let mut o = CSiftStoreScanOpts {
                rel: rel.as_ptr(),
                store,
                snap: snapshot,
                preds: use_q.preds.cast(),
                npreds: use_q.npreds,
                skip_gens: skip,
                nskip_gens: nskip,
                row_mask: spec.cpu_rows,
                plan: spec.cpu_rows.cast::<CSiftScanRowMask>().as_ref().map_or(ptr::null(), |left| left.plan.cast()),
                router: agg_scan.router.map_or(ptr::null_mut(), |h| h.as_ptr()).cast(),
                grans: &raw mut agg_scan.grans,
                tid_range,
                tid_lo: spec.tid_lo,
                tid_hi: spec.tid_hi,
                ..Default::default()
            };
            bind_table_rows(
                AggScanMut::new(&mut *s.cast()),
                StoreView::new(store_ref),
                rel,
                snap,
                star.cast::<sift_abi::handles::SiftAggStarRun>().as_ref(),
            )?;
            let pipe = agg_scan.pipe.map_or(ptr::null_mut(), ptr::NonNull::as_ptr).cast::<core::ffi::c_void>();
            let reads = use_q.possible && (pipe.is_null() || !sift_f2as_pg_agg_star_joins_none(star.as_ref()));
            agg_scan.leaves = sift_f2_agg_scan_leaves(
                agg_scan,
                McxtRef::from_raw(agg_scan.cx.as_ref().map_or(ptr::null_mut(), |c| c.mcxt().as_ptr())),
            )?;
            (o.leaves, o.nleaves) = (agg_scan.leaves.as_ptr().cast_mut(), agg_scan.leaves.count());
            scan_prune_inputs(
                &mut o,
                &*ptr::from_ref(agg_scan.spec).cast(),
                rel,
                star.cast::<sift_abi::handles::SiftAggStarRun>().as_ref(),
                stats.cast::<sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats>().as_mut(),
            )?;
            table_merge_ext(AggSpecView::new(agg_scan.spec), rel, &mut o)?;
            o.nan_leaves = alloc_table_nan_leaves(AggScanRef::new(agg_scan), store_ref.ncols)?;
            o.dict_leaves = alloc_table_dict_leaves(agg_scan, store_ref.ncols)?;
            let use_dict = next_chunk.is_null() && sift_f2_agg_can_part_dict(agg_scan);
            let (rows, group) = (agg_scan.rows.is_some(), agg_scan.group.is_some());
            let scope_member = agg_scan.scope_member_col;
            o.tids_unneeded = !rows && !agg_scan.members && !tid_range;
            o.deferred_leaves = true;
            let want_preagg = scope_member.is_none() && use_q.possible && !tid_range && !rows && group;
            let want_cover = reads && next_chunk.is_null() && o.ndyn_preds == 0 && o.row_mask.is_null();
            if want_preagg {
                let pa = call_eb(|eb| {
                    let mut plan_p = o.plan.cast();
                    let p = sift_f2as_pg_agg_preagg_setup(
                        agg_scan,
                        Some(rel),
                        snap,
                        store_ref.att_first.as_ref(),
                        star.cast::<sift_abi::handles::SiftAggStarRun>().as_mut(),
                        want_cover,
                        opt_slice(o.preds, o.npreds.max(0) as usize),
                        &mut o.skip_gens,
                        &mut o.nskip_gens,
                        &mut plan_p,
                        eb,
                    );
                    o.plan = plan_p.cast();
                    p
                })?;
                agg_scan.preagg = pa.cast::<sift_abi::handles::SiftAggPreagg>().as_ref();
                if !pa.is_null() {
                    o.gran_sink = sift_f2as_pg_preagg_try_granule_fn().cast_mut();
                    o.gran_arg = pa;
                }
            }
            table_set_bound(AggScanRef::new(agg_scan), &mut o);
            if spec.derived_preagg == 0
                && o.row_mask.is_null()
                && scope_member.is_none()
                && use_q.possible
                && !tid_range
                && next_chunk.is_null()
                && pipe.is_null()
                && group != rows
            {
                call_eb(|eb| {
                    sift_f2as_pg_agg_par_attach(
                        agg_scan,
                        rel,
                        snapshot.as_ref(),
                        store_ref.att_first.as_ref(),
                        &mut o,
                        eb,
                    );
                })?;
            }
            let par = agg_scan.par;
            let mut run = |opts: &CSiftStoreScanOpts| {
                sift_pg_f2_storage::storage::store::scan::scan_table(
                    opts,
                    |batch| agg_scan.consume_batch(batch),
                    use_dict.then_some(&|desc, dicts| {
                        crate::scan::fill::scan::sift_f2_agg_part_dict_offer(
                            s,
                            ptr::from_ref(desc).cast(),
                            dicts.as_ptr().cast(),
                        )
                    }),
                    || crate::common::sift_agg_par_end(par.map_or(ptr::null_mut(), |h| h.as_ptr()).cast()),
                )
            };
            if reads && next_chunk.is_null() {
                run(&o)?;
                if !o.pinwin.is_null() {
                    agg_scan.par = None;
                }
            } else if reads {
                let mut bridge = ptr::null();
                while call_eb(|eb| {
                    sift_f2as_pg_call_chunk_fn(next_chunk.as_ref(), chunk_arg.as_mut(), &mut bridge, eb)
                })? {
                    let ntids = (*bridge.cast::<sift_pg_base::abi::engine::SiftTidBridge>()).ntids;
                    let st = &mut *stats;
                    st.chunks += 1;
                    st.bridge_tids += ntids;
                    o.bridge = bridge.cast();
                    run(&o)?;
                }
            }
            agg_scan.flush_grans();
            call_eb(|eb| sift_f2as_pg_agg_scan_end(agg_scan, star.as_mut(), eb))
        })();
        if let Some(original) = original {
            (*scan).spec = original;
        }
        res
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_table(
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut c_void,
    rel: &HostRel,
    quals: &CSiftStoreQuals,
    snap: Option<&sift_abi::HostSnap>,
    skip: *const u64,
    nskip: c_int,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let router = call_eb(|eb| sift_f2as_pg_agg_scope_router(&*spec, eb))?;
        let mut slot = Box::<CAggScan<'_>>::new_uninit();
        let s_buf = CAggScan::init_at(&mut slot, &*spec.cast(), ptr::NonNull::new(stats.cast()))?;
        s_buf.group = ptr::NonNull::new(g.cast());
        s_buf.router = router.cast::<sift_abi::handles::SiftScopeRouter>().as_ref();
        sift_r3_rs_agg_scan_table_run(s_buf, rel, quals, snap, skip, nskip, star, next_chunk, chunk_arg)
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_fold_begin<'a>(
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut c_void,
    heap: Option<&'a HostRel>,
    index: *mut HostRel,
    snap: Option<&'a sift_abi::HostSnap>,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    recheck: sift_pg_agg_exec::abi::spec::HybridRecheck,
    recheck_arg: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let snapshot = snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr);
    unsafe {
        let s = palloc_aligned_in_checked(ptr::null_mut(), size_of::<CAggScan<'_>>(), 64, true)?;
        let agg_scan = CAggScan::init_at(&mut *s.cast(), &*spec.cast(), ptr::NonNull::new(stats.cast()))?;
        let rows_rel = heap;
        let heap = heap.map_or(ptr::null_mut(), HostRel::as_ptr);
        let is_table = index.is_null();
        let host = if is_table { heap } else { index };
        agg_scan.group = ptr::NonNull::new(g.cast());
        agg_scan.recheck = recheck;
        agg_scan.recheck_arg = recheck_arg;
        agg_scan.host = host.cast::<sift_abi::HostRel>().as_ref();
        agg_scan.is_table = is_table;
        agg_scan.rows_rel = rows_rel;
        agg_scan.rows_snap = snap;
        let schema = if !is_table {
            let cr = call_eb(|eb| sift_f2as_pg_col_rel(index, false, ptr::null_mut(), eb))?;
            let Some(rel) = cr.cast::<CSiftColRel>().as_ref() else { return Ok(ptr::null_mut()) };
            ScanSchema::new(rel.schema.as_ref(), &opt_slice(rel.first, rel.natts as usize + 1)[1..])
        } else {
            let Some(heap_ref) = rows_rel else {
                return Ok(ptr::null_mut());
            };
            let Some(store) = call_eb(|eb| sift_f2as_pg_store_open(heap_ref, eb))?.as_ref() else {
                return Ok(ptr::null_mut());
            };
            ScanSchema::from_store(store)
        };
        scan_setup_impl(agg_scan, schema, None)?;
        call_eb(|eb| {
            sift_f2as_pg_vet_begin::<_, c_void>(
                &mut agg_scan.vet,
                heap.as_ref(),
                snapshot.as_ref(),
                stats.as_mut(),
                None,
                eb,
            );
        })?;
        let cols = &*agg_scan.cols;
        let mut fold = ScanArray::with_capacity_in(
            McxtRef::from_raw(agg_scan.cx.as_ref().map_or(ptr::null_mut(), |c| c.mcxt().as_ptr())),
            cols.len(),
        )?;
        for col in cols.iter().filter(|col| col.attno != SIFT_AGG_SCORE_ATTNO) {
            fold.push(CFoldCol { attno: col.attno, leaf: col.leaf, cls: col.cls as c_int, scale: col.scale })?;
        }
        agg_scan.fold_cols = fold;
        Ok(s.cast())
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_fold_batch_scored(
    s: &mut CAggScan<'_>,
    tid: *const u64,
    live: *const u64,
    maybe: *const u64,
    views: *const crate::source::pred::CColView,
    score: *const f32,
    total: c_int,
    vm_trusted: sift_pg_agg_exec::abi::spec::HybridTrusted,
    vm_arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence(
            &mut s.vet,
            vm_trusted,
            sift_pg_base::pg::borrow::PgRef::from_raw(vm_arg),
        );
        s.begin_batch(None)?;
        let raw =
            crate::scan::fill::F2ScanBatch { tid, live, maybe, views, scores: score, n: total, ..Default::default() };
        let batch = crate::views::ScanBatchView::from_ref(&raw, s.schema.ncols());
        let (stats, recheck, recheck_arg) = (s.stats.as_ptr(), s.recheck, s.recheck_arg);
        let total_u = total.max(0) as usize;
        let tids = opt_slice(tid, total_u);
        let maybes = opt_slice(maybe, if maybe.is_null() { 0 } else { total_u.div_ceil(64) });
        for off in (0..total).step_by(VEC_LEN) {
            let n = (VEC_LEN as c_int).min(total - off);
            (*stats).batches += 1;
            s.vet_slice(&batch, SIFT_VET_VM as u32, off, n)?;
            let bs = &mut s.bs;
            if !maybes.is_empty() {
                let words = (n as usize).div_ceil(64).min(VEC_WORDS);
                let mut n_active = bs.n_active;
                for w in 0..words {
                    let rem = (n as usize) - w * 64;
                    let lim = if rem >= 64 { !0u64 } else { (1u64 << rem) - 1 };
                    let mut bits = maybes[(off as usize) / 64 + w] & lim;
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let r = w * 64 + bit;
                        let t = tids[(off as usize) + r];
                        if call_eb(|eb| sift_f2as_pg_agg_recheck_row(recheck, recheck_arg.as_mut(), t, eb))? {
                            bs.mask[w] |= 1u64 << (r & 63);
                            n_active += 1;
                        }
                    }
                }
                bs.n_active = n_active;
                bs.all_active = i32::from(n_active) == n;
            }
            if bs.n_active > 0 {
                s.fold_slice(&batch, off, n)?;
            }
        }
        Ok(())
    }
}
pub(crate) fn sift_r3_rs_agg_fold_end(s: &mut CAggScan<'_>) -> Result<(), SiftError> {
    call_eb(|eb| sift_f2as_pg_vet_end(&mut s.vet, eb))
        .and_then(|()| call_eb(|eb| sift_f2as_pg_agg_scan_end::<c_void>(s, None, eb)))
}
pub(crate) use crate::source::part_reads::{
    f2agg_part_why, sift_r3_rs_f2agg_fetch, sift_r3_rs_f2agg_slab, sift_r3_rs_f2agg_vet, sift_r3_rs_f2agg_zones,
};
pub(crate) use crate::source::read::{
    sift_r3_rs_f2agg_begin, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_entry_meets_time, sift_r3_rs_f2agg_granule,
    sift_r3_rs_f2agg_granule_begin, sift_r3_rs_f2agg_granule_tids_rows, sift_r3_rs_f2agg_granule_views_rows,
    sift_r3_rs_f2agg_part_close, sift_r3_rs_f2agg_part_meets_time, sift_r3_rs_f2agg_part_open,
    sift_r3_rs_f2agg_pending, sift_r3_rs_f2agg_time_window,
};
pub(crate) use crate::source::scan_arms::sift_r3_rs_agg_scan_set_rows_bound;
