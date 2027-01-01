use crate::scan::fill::ScanSchema;
use crate::scan::fill::pg_scan::{mcxt_cur, sift_pg_scan_rel_meta};
use crate::scan::fill::scan::run::scan_run;
use crate::scan::fill::scan::setup::{scan_end_impl, scan_setup_impl, spec_distinct};
use crate::scan::fill::scan::{
    CSiftParPartRef, SIFT_PAR_PART_ALL_VISIBLE, SIFT_PAR_PART_L0_SLAB, attach_preagg_gran_sink,
};
use crate::scan::fill::{CAggScan, SIFT_VEC_ALIGN, sift_f2_agg_dict_leaves};
use crate::scan::layout::scan_state;
use crate::scan::zones::agg_zones::zone_tests_impl;
use crate::scan::zones::ext_preds::scan_set_ext_impl;
use crate::source::datum_sink::sift_f2_agg_scan_leaves;
use crate::source::qual_dim::sift_r3_rs_agg_scan_set_dyn;
use crate::source::table_arms::{
    sift_r3_rs_agg_scan_set_rows_bound, sift_r3_rs_agg_scan_table_morsels, sift_r3_rs_agg_scan_table_run,
};
use crate::stats::vis::{VisMap, ask_index_ver, part_visible, sift_agg_vis_trusted};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence;
use sift_pg_agg_exec::group::abi::CSiftAggGroup;
use sift_pg_agg_exec::store_scan::{ParUnit, ScanArgs};
use sift_pg_base::abi::CSiftPartDesc;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::gateway::palloc_aligned_in_checked;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::storage::leaf;
pub unsafe extern "C" fn sift_rs_agg_scan_run_ext(
    spec: *const CSiftAggSpec,
    g: *mut sift_abi::handles::SiftAggGroup,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: c_int,
    snap: *mut HostSnap,
    skip: *const u64,
    nskip: c_int,
    router: *const sift_abi::handles::SiftScopeRouter,
    stats: *mut CSiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut slot = Box::<CAggScan<'_>>::new_uninit();
            let s = CAggScan::init_at(&mut slot, &*spec, core::ptr::NonNull::new(stats))?;
            s.group = core::ptr::NonNull::new(g.cast());
            s.router = router.cast::<sift_abi::handles::SiftScopeRouter>().as_ref();
            scan_run(
                s,
                &*heap,
                &*index,
                sift_pg_base::guard::opt_slice(keys, nkeys.max(0) as usize),
                snap.as_ref(),
                sift_pg_base::guard::opt_slice(skip, nskip.max(0) as usize),
                star.as_ref(),
                ptr::NonNull::new(next_chunk.cast_mut())
                    .map(|cb| sift_pg_agg_exec::store_scan::ScanCallback::new(cb, chunk_arg)),
            )
        })
    }
}
pub(crate) unsafe fn open_scan<'a>(args: ScanArgs<'a>) -> Result<&'a mut CAggScan<'a>, SiftError> {
    unsafe {
        let spec = args.spec;
        spec.check_counts()?;
        let heap = args.heap.ok_or_else(|| SiftError::invariant("aggregate scan requires a heap"))?;
        let snap = args.snap.map_or(core::ptr::null_mut(), |h| h.as_ptr());
        let star = args.star.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast();
        let stats = args.stats;
        let s = palloc_aligned_in_checked(ptr::null_mut(), size_of::<CAggScan<'_>>(), SIFT_VEC_ALIGN, true)?
            .cast::<CAggScan<'_>>();
        let sr = CAggScan::init_at(&mut *s.cast(), spec, core::ptr::NonNull::new(stats))?;
        sr.rows = args.rows;
        if let Some((emit, arg)) = args.emit {
            sr.emit = Some(emit);
            sr.emit_arg = arg;
        }
        let Some(index) = args.index else {
            let quals = args.quals.ok_or_else(|| SiftError::invariant("table scan requires store quals"))?;
            sift_r3_rs_agg_scan_table_morsels(sr, heap, &*ptr::from_ref(quals).cast(), args.snap, star)?;
            return Ok(sr);
        };
        sr.host = Some(index);
        let index = index.as_ptr();
        let nkeys = args.keys.len() as c_int;
        let keys = args.keys.as_ptr().cast_mut().cast();
        let meta = sift_pg_scan_rel_meta(index, false)?;
        scan_setup_impl(sr, ScanSchema::from_meta(&meta), args.star)?;
        sr.leaves = sift_f2_agg_scan_leaves(
            sr,
            McxtRef::from_raw(sr.cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr())),
        )?;
        pg_try(|eb| {
            leaf::custom_scan::agg_vet_begin(ptr::addr_of_mut!(sr.vet).cast(), heap.as_ptr(), snap, stats.cast(), eb)
        })?;
        sr.rows_rel = Some(heap);
        sr.rows_snap = args.snap;
        let cur_cx = mcxt_cur();
        sr.vis = VisMap::new(cur_cx.cast::<sift_abi::HostMemCtx>().as_ref());
        let ver = ask_index_ver(&mut sr.vet, &*index)?;
        sr.vis.fence(&*index, snap.as_ref(), ver);
        sift_agg_vet_fence(
            &mut sr.vet,
            Some(sift_agg_vis_trusted),
            sift_pg_base::pg::borrow::PgRef::from_raw(&raw mut sr.vis),
        );
        let mut ib = leaf::custom_scan::IndexBeginscan::new(nkeys, heap.as_ptr(), index, snap);
        pg_try(|eb| ib.call(eb))?;
        sr.scan = ib.arg0.cast::<sift_abi::HostIndexScan>().as_ref();
        let opened = sr.index_scan()?;
        pg_try(|eb| leaf::preaggregate::index_rescan(opened.as_ptr().cast(), keys, nkeys, eb))?;
        let state = scan_state(sr.index_scan()?);
        state.sink_dict.set(sift_f2_agg_dict_leaves(sr)?.as_ptr());
        state.sink_deferred.set(true);
        state.grans.set(&raw mut sr.grans);
        sift_r3_rs_agg_scan_set_rows_bound(s.cast(), sr.index_scan()?)?;
        let zones = zone_tests_impl(spec, &*index, sr.star, Some(sr.stats.as_mut()))?;
        let state = scan_state(sr.index_scan()?);
        state.zones.set(if zones.is_empty() { ptr::null() } else { zones.as_ptr() });
        state.nzones.set(zones.len() as c_int);
        scan_set_ext_impl(sr.index_scan()?, &*spec, &*index)?;
        sift_r3_rs_agg_scan_set_dyn(sr.index_scan()?, &*ptr::from_ref(spec).cast(), &*index)?;
        let spec_r = &*spec;
        if sr.emit.is_some() && !spec_r.tid_range && !spec_distinct(spec_r) {
            let mut preagg: *mut c_void = crate::common::host_arg(spec);
            pg_try(|eb| {
                leaf::preaggregate::agg_preagg_begin(
                    &mut preagg,
                    ptr::null_mut(),
                    crate::common::host_arg(meta.first),
                    ptr::addr_of_mut!(sr.vet).cast(),
                    ptr::addr_of_mut!(sr.vis).cast(),
                    stats.cast(),
                    ptr::null_mut(),
                    eb,
                )
            })?;
            sr.preagg = preagg.cast::<sift_abi::handles::SiftAggPreagg>().as_ref();
        }
        attach_preagg_gran_sink(sr, sr.index_scan()?)?;
        Ok(sr)
    }
}
pub(crate) unsafe fn read_unit(
    sr: &mut CAggScan<'_>,
    into: Option<&mut CSiftAggGroup>,
    unit: ParUnit<'_>,
    first: u32,
    n: u32,
) -> Result<(), SiftError> {
    unsafe {
        let hdr = unit.header().as_ptr().cast_const();
        let into = into.map_or(ptr::null_mut(), ptr::from_mut);
        let s = ptr::from_mut(sr);
        sr.into = into.cast::<sift_abi::handles::SiftAggGroup>().as_ref();
        if let Some(preagg) = sr.preagg {
            pg_try(|eb| leaf::preaggregate::agg_preagg_set_group(preagg.as_ptr().cast(), into.cast(), eb))?;
        }
        if sr.scan.is_none() {
            let store = sr.store_scan.ok_or_else(|| SiftError::invariant("missing store for aggregate morsel"))?;
            let mut sink_fn = ptr::null_mut();
            pg_try(|eb| leaf::preaggregate::agg_preagg_try_granule(&mut sink_fn, 1, eb))?;
            sift_pg_base::pg::pg_try_call(|| {
                sift_pg_f2_storage::storage::store::scan::sift_f2_store_scan_morsel(
                    &mut *store.as_ptr().cast(),
                    &*hdr.cast(),
                    first,
                    n,
                    sift_pg_f2_storage::storage::store::types_scan::BatchSink::from_raw(sink_fn.cast(), s.cast()),
                )
            })?;
            sr.flush_grans();
            return Ok(());
        }
        let pref = &*hdr.cast::<CSiftParPartRef>();
        if !sr.plan_fenced {
            sr.vis.fence(sr.host()?, sr.rows_snap, pref.manifest_ver);
            sr.plan_fenced = true;
        }
        sr.all_visible = (pref.hdr.flags & SIFT_PAR_PART_ALL_VISIBLE) != 0
            || ((pref.hdr.flags & SIFT_PAR_PART_L0_SLAB) == 0
                && part_visible(&mut sr.vis, &sr.vet, ptr::addr_of!(pref.desc).cast::<CSiftPartDesc>().as_ref())?);
        let tids_unneeded = sr.all_visible && sr.rows.is_none() && !sr.members && !(&*sr.spec).tid_range;
        sift_pg_f2_storage::storage::root::scan::par::sift_f2_scan_morsel_set_tids_unneeded(
            sr.index_scan()?,
            tids_unneeded,
        );
        let index_scan = sr.index_scan()?;
        let res = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_f2_storage::storage::root::scan::par::sift_f2_scan_morsel(index_scan, pref, first, n)
        });
        if res.is_ok() {
            sr.flush_grans();
        }
        sr.all_visible = false;
        res
    }
}
pub(crate) unsafe fn release(sr: &mut CAggScan<'_>) -> Result<(), SiftError> {
    unsafe {
        let cubes = sr.emit.is_some() && sr.rows.is_none() && !spec_distinct(&*sr.spec);
        pg_try(|eb| {
            leaf::preaggregate::agg_preagg_finish(
                crate::common::host_arg(sr.spec),
                sr.preagg.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                if sr.scan.is_none() {
                    ptr::null_mut()
                } else {
                    sr.host.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast()
                },
                (&*sr.stats.as_ptr()).grans.saturating_sub(sr.grans0),
                c_int::from(cubes),
                eb,
            )
        })?;
        if sr.scan.is_none() {
            pg_try(|eb| {
                leaf::preaggregate::f2_store_scan_close(
                    sr.store_scan.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                    eb,
                )
            })?;
        } else {
            pg_try(|eb| {
                leaf::custom_scan::index_endscan(sr.scan.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(), eb)
            })?;
            sr.vis.close()?;
            pg_try(|eb| leaf::preaggregate::agg_vet_end(ptr::addr_of_mut!(sr.vet).cast(), eb))?;
        }
        scan_end_impl(sr)
    }
}
pub unsafe extern "C" fn sift_agg_scan_rows(
    spec: *const CSiftAggSpec,
    rows: *mut sift_abi::handles::SiftAggRows,
    totals: *mut sift_abi::handles::SiftAggGroup,
    star: *mut sift_abi::handles::SiftAggStarRun,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: c_int,
    quals: *const sift_abi::handles::SiftStoreQuals,
    snap: *mut HostSnap,
    router: *const sift_abi::handles::SiftScopeRouter,
    stats: *mut CSiftAggScanStats,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    _keep: *mut sift_abi::handles::SiftRowsKeep,
) {
    unsafe {
        pg_global::result(|| {
            if (&*spec).ext.as_ref().is_some_and(|ex| ex.unnest) {
                let (spec, stats) = (spec.cast(), stats.cast());
                return sift_pg_f2_scope::scope::unnest::run::agg_unnest_scan_rows(
                    spec, rows, totals, star, heap, index, keys, nkeys, snap, router, stats,
                );
            }
            let mut slot = Box::<CAggScan<'_>>::new_uninit();
            let s = CAggScan::init_at(&mut slot, &*spec, core::ptr::NonNull::new(stats))?;
            s.rows = rows.cast::<sift_abi::handles::SiftAggRows>().as_ref();
            s.group = core::ptr::NonNull::new(totals.cast());
            s.router = router.cast::<sift_abi::handles::SiftScopeRouter>().as_ref();
            let heap = heap.as_ref().ok_or_else(|| SiftError::invariant("aggregate scan requires a heap"))?;
            if let Some(index) = index.as_ref() {
                scan_run(
                    s,
                    heap,
                    index,
                    sift_pg_base::guard::opt_slice(keys, nkeys.max(0) as usize),
                    snap.as_ref(),
                    &[],
                    star.as_ref(),
                    ptr::NonNull::new(next_chunk.cast_mut())
                        .map(|cb| sift_pg_agg_exec::store_scan::ScanCallback::new(cb, chunk_arg)),
                )
            } else {
                let quals = quals
                    .cast::<crate::preagg::core::abi::CSiftStoreQuals>()
                    .as_ref()
                    .ok_or_else(|| SiftError::invariant("table scan requires store quals"))?;
                sift_r3_rs_agg_scan_table_run(
                    s,
                    heap,
                    quals,
                    snap.as_ref(),
                    ptr::null(),
                    0,
                    star.cast(),
                    next_chunk,
                    chunk_arg,
                )
            }
        });
    }
}
