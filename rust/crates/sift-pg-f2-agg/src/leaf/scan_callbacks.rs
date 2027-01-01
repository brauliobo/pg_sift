use crate::preagg::core::host::run_pg_ret;
use crate::scan::am_exec::{
    pa_deferred_leaf_zone_impl, pa_deferred_load_elems_impl, pa_part_dicts_answer_impl, pa_prefetch_window_impl,
    scan_amendscan_impl, scan_amgetbitmap_impl, scan_amrescan_impl, scan_sink_run_impl,
};
use crate::scan::fetch_part::pa_zones_answer_impl;
use crate::scan::frontier::{
    sift_r3_rs_scan_point, sift_r3_rs_scan_stride_begin, sift_r3_rs_scan_stride_mask, sift_r3_rs_scan_survey,
    sift_r3_rs_walk_units_frontier,
};
use crate::scan::frontier_pin::sift_r3_rs_scan_pinned_frontier;
use crate::scan::layout::{PartPin, ScanState, scan_state};
use crate::scan::ord_stream::{
    sift_r3_rs_f2_ord_gettuple, sift_r3_rs_f2_ord_markpos, sift_r3_rs_f2_ord_restrpos, sift_r3_rs_f2_scan_sort_put,
};
use crate::sink::core::{sift_r3_rs_pull_begin, sift_r3_rs_pull_end};
use crate::sink::granule::sift_r3_rs_pull_next;
use crate::source::pred::CColView;
use crate::source::scan_arms::sift_r3_rs_agg_scan_run_arms;
use crate::source::store_ops_prefetch::{
    sift_r3_rs_store_prefetch_advance, sift_r3_rs_store_prefetch_close, sift_r3_rs_store_prefetch_morsel,
    sift_r3_rs_store_prefetch_window,
};
use crate::source::store_schema::{sift_r3_rs_ops_leaf_holds, sift_r3_rs_ops_sorted_by};
use crate::source::table_arms::{
    sift_r3_rs_agg_fold_batch_scored, sift_r3_rs_agg_fold_begin, sift_r3_rs_agg_fold_end, sift_r3_rs_agg_scan_table,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
/* ---- AM / scan_fetch_part / scan_ord_stream / agg_qual_dim ---- */
pub unsafe extern "C" fn sift_f2_ambeginscan(
    index: *mut sift_abi::HostRel,
    nkeys: c_int,
    norderbys: c_int,
) -> *mut c_void {
    unsafe { run_pg_ret(ptr::null_mut(), |eb| crate::leaf::pg::sift_f2as_pg_am_beginscan(index, nkeys, norderbys, eb)) }
}
pub unsafe extern "C" fn sift_f2_amrescan(
    scan: *mut c_void,
    scankey: *mut c_void,
    nscankeys: c_int,
    orderbys: *mut c_void,
    norderbys: c_int,
) {
    unsafe {
        pg_global::result(|| scan_amrescan_impl(&*scan.cast(), scankey, nscankeys, orderbys, norderbys));
    }
}
pub unsafe extern "C" fn sift_f2_scan_sink(
    scan: *mut sift_abi::HostF2Scan,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
) {
    unsafe {
        pg_global::result(|| scan_sink_run_impl(&*scan, sink, arg, leaves, nleaves, false));
    }
}
pub unsafe fn sift_f2_scan_sink_maybe(
    scan: *mut sift_abi::HostF2Scan,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
) {
    unsafe {
        pg_global::result(|| scan_sink_run_impl(&*scan, sink, arg, leaves, nleaves, true));
    }
}
pub unsafe extern "C" fn sift_f2_amgetbitmap(scan: *mut sift_abi::HostF2Scan, tbm: *mut c_void) -> i64 {
    unsafe {
        pg_global::result_out(0, |out| {
            *out = scan_amgetbitmap_impl(&*scan, tbm)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_amendscan(scan: *mut c_void) {
    unsafe {
        pg_global::result(|| scan_amendscan_impl(&*scan.cast()));
    }
}
pub unsafe extern "C" fn sift_f2_deferred_leaf_zone(
    ctx: *mut c_void,
    leaf: c_int,
    z: *mut SiftZone,
    nr: *mut u32,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            if let Some((zone, rows)) = pa_deferred_leaf_zone_impl(&*ctx.cast(), leaf)? {
                z.write(zone);
                nr.write(rows);
                *out = true;
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_deferred_load_elems(ctx: *mut c_void, leaf: c_int, elems: *const u16, nelems: c_int) {
    unsafe {
        pg_global::result(|| pa_deferred_load_elems_impl(&mut *ctx.cast(), leaf, elems, nelems));
    }
}
#[derive(Debug)]
pub struct SiftF2PrefetchWindowArgs {
    pub rel: *mut sift_abi::HostRel,
    pub s: *mut sift_abi::HostF2Scan,
    pub pin: *mut CSiftF2PartPin,
    pub pp: *const c_void,
    pub schema: *const CSiftColSchema,
    pub dir: *const CGranuleDesc,
    pub zones: *const *const SiftZone,
    pub bz: *const SiftZone,
    pub g0: u32,
    pub w: *mut c_void,
    pub tix: *const c_void,
    pub snap: *mut sift_abi::HostSnap,
    pub oz: *mut *const SiftZone,
    pub oe: *mut bool,
    pub px: *const sift_abi::HostPendingIndex,
}
unsafe fn held_pin(pin: *mut CSiftF2PartPin) -> PartPin {
    unsafe { PartPin::new_unchecked(pin) }
}
pub unsafe fn sift_f2_prefetch_window(
    SiftF2PrefetchWindowArgs {
        rel,
        s,
        pin,
        pp,
        schema,
        dir,
        zones,
        bz,
        g0,
        w,
        tix,
        snap,
        oz,
        oe,
        px,
    }: SiftF2PrefetchWindowArgs,
) {
    unsafe {
        pg_global::result(|| {
            pa_prefetch_window_impl(
                &*rel,
                ScanState::of(s),
                held_pin(pin),
                &*pp.cast(),
                &*schema.cast(),
                dir.cast(),
                zones,
                bz,
                g0,
                &mut *w.cast(),
                tix.cast(),
                snap.as_ref(),
                oz,
                oe,
                px.as_ref(),
            )
        });
    }
}
pub unsafe fn sift_f2_part_dicts_answer(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    _e: *const CSiftPartitionEntry,
    hcd: bool,
    pin: *mut CSiftF2PartPin,
    px: *const sift_abi::HostPendingIndex,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = pa_part_dicts_answer_impl(&*rel, ScanState::of(s), hcd, held_pin(pin), px)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_f2_zones_answer(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    pin: *mut CSiftF2PartPin,
    _e: *const CSiftPartitionEntry,
    hcd: bool,
    d: *const CSiftPartDesc,
    px: *const sift_abi::HostPendingIndex,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = pa_zones_answer_impl(&*rel, ScanState::of(s), held_pin(pin), hcd, &*d, px.as_ref())?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_ord_gettuple(scan: *mut sift_abi::HostF2Scan, dir: c_int) -> bool {
    unsafe {
        let state = scan_state(&*scan.cast());
        pg_global::result_out(false, |out| {
            *out = sift_r3_rs_f2_ord_gettuple(&*scan, state, dir)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_ord_markpos(scan: *mut c_void) {
    unsafe {
        let state = scan_state(&*scan.cast());
        pg_global::result(|| sift_r3_rs_f2_ord_markpos(state));
    }
}
pub unsafe extern "C" fn sift_f2_ord_restrpos(scan: *mut sift_abi::HostF2Scan) {
    unsafe {
        let state = scan_state(&*scan.cast());
        pg_global::result(|| sift_r3_rs_f2_ord_restrpos(&*scan, state));
    }
}
pub unsafe extern "C" fn sift_f2_scan_sort_put(
    s: *mut c_void,
    sc: *const CSiftColSchema,
    tid: u64,
    maybe: bool,
    v: *const CColView,
    r: c_int,
) {
    unsafe {
        pg_global::result(|| sift_r3_rs_f2_scan_sort_put(s, &*sc, tid, maybe, v.cast(), r));
    }
}
/* ---- agg_table_arms / agg_scan_arms / scan_frontier / store_ops_prefetch ---- */
pub(crate) unsafe extern "C" fn sift_agg_scan_table(
    sp: *const c_void,
    g: *mut c_void,
    rel: *mut sift_abi::HostRel,
    q: *const c_void,
    sn: *mut c_void,
    sk: *const u64,
    nsk: c_int,
    stats: *mut c_void,
    st: *mut c_void,
    nc: *const c_void,
    ca: *mut c_void,
) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rs_agg_scan_table(
                sp.cast(),
                g,
                &*rel,
                &*q.cast(),
                sn.cast::<sift_abi::HostSnap>().as_ref(),
                sk,
                nsk,
                stats.cast(),
                st,
                nc,
                ca,
            )
        });
    }
}
pub(crate) unsafe extern "C" fn sift_agg_fold_begin(
    sp: *const sift_pg_agg_exec::abi::spec::CSiftAggSpec,
    g: *mut sift_pg_agg_exec::group::abi::CSiftAggGroup,
    h: *mut sift_abi::HostRel,
    idx: *mut sift_abi::HostRel,
    sn: *mut sift_abi::HostSnap,
    st: *mut sift_pg_agg_exec::abi::spec::CSiftAggScanStats,
    rc: sift_pg_agg_exec::abi::spec::HybridRecheck,
    ra: *mut c_void,
) -> *mut sift_abi::handles::SiftAggScan {
    let mut f = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            f = sift_r3_rs_agg_fold_begin(sp.cast(), g.cast(), h.as_ref(), idx, sn.as_ref(), st.cast(), rc, ra)?;
            Ok(())
        });
    }
    f.cast()
}
pub(crate) unsafe extern "C" fn sift_agg_fold_batch_scored(
    s: *mut sift_abi::handles::SiftAggScan,
    t: *const u64,
    l: *const u64,
    m: *const u64,
    v: *const c_void,
    sc: *const f32,
    tot: c_int,
    vt: sift_pg_agg_exec::abi::spec::HybridTrusted,
    va: *mut c_void,
) {
    unsafe {
        pg_global::result(|| sift_r3_rs_agg_fold_batch_scored(&mut *s.cast(), t, l, m, v.cast(), sc, tot, vt, va));
    }
}
pub(crate) unsafe extern "C" fn sift_agg_fold_end(s: *mut sift_abi::handles::SiftAggScan) {
    unsafe { pg_global::result(|| sift_r3_rs_agg_fold_end(&mut *s.cast())) };
}
pub(crate) unsafe extern "C" fn sift_agg_scan_run_arms(
    c: *mut c_void,
    a: *const c_void,
    h: *mut c_void,
    idx: *mut sift_abi::HostRel,
    k: *mut c_void,
    nk: c_int,
    sn: *mut sift_abi::HostSnap,
) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rs_agg_scan_run_arms(c, a, h.cast::<sift_abi::HostRel>().as_ref(), idx, k, nk, sn.as_ref())
        });
    }
}
pub(crate) unsafe fn sift_f2_scan_survey(scan: *mut sift_abi::HostF2Scan) -> u64 {
    let mut r = 0u64;
    unsafe {
        pg_global::result(|| {
            r = sift_r3_rs_scan_survey(scan)?;
            Ok(())
        });
    }
    r
}
pub unsafe fn sift_f2_scan_stride_begin(
    rel: *mut sift_abi::HostRel,
    s: *const sift_abi::HostF2Scan,
    pin: *mut CSiftF2PartPin,
    pp: *mut c_void,
) {
    unsafe {
        pg_global::result(|| sift_r3_rs_scan_stride_begin(&*rel, ScanState::of(s), held_pin(pin), &mut *pp.cast()));
    }
}
pub unsafe fn sift_f2_scan_stride_mask(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    pp: *const c_void,
    g: u32,
    nrows: c_int,
    active: *mut u64,
) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rs_scan_stride_mask(
                &*rel,
                &*part.cast(),
                &*pp.cast(),
                g,
                nrows,
                sift_pg_base::guard::opt_slice_mut(active, (nrows.max(0) as usize).div_ceil(64)),
            )
        });
    }
}
pub unsafe fn sift_f2_scan_point(
    rel: *mut sift_abi::HostRel,
    s: *const sift_abi::HostF2Scan,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    patched: bool,
    cands: *mut c_void,
) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            r = sift_r3_rs_scan_point(
                &*rel,
                ScanState::of(s),
                schema.cast::<sift_pg_table::col::api::SiftColSchema>().as_ref(),
                held_pin(pin),
                patched,
                cands,
            )?;
            Ok(())
        });
    }
    r
}
#[derive(Debug)]
pub struct SiftF2WalkUnitsFrontierArgs {
    pub rel: *mut sift_abi::HostRel,
    pub s: *mut c_void,
    pub plan: *const c_void,
    pub snap: *mut sift_abi::HostSnap,
    pub staged: *const u64,
    pub nstaged: c_int,
    pub fn_cb: *const c_void,
    pub arg: *mut c_void,
}
pub unsafe fn sift_f2_walk_units_frontier(
    SiftF2WalkUnitsFrontierArgs { rel, s, plan, snap, staged, nstaged, fn_cb, arg }: SiftF2WalkUnitsFrontierArgs,
) {
    unsafe {
        pg_global::result(|| sift_r3_rs_walk_units_frontier(&*rel, s, plan.cast(), snap, staged, nstaged, fn_cb, arg));
    }
}
#[derive(Debug)]
pub struct SiftF2ScanPinnedFrontierArgs {
    pub rel: *mut sift_abi::HostRel,
    pub s: *mut sift_abi::HostF2Scan,
    pub schema: *const CSiftColSchema,
    pub pin: *mut CSiftF2PartPin,
    pub pp: *const c_void,
    pub spans: *const c_void,
    pub nspans: c_int,
    pub px: *const sift_abi::HostPendingIndex,
    pub snap: *mut sift_abi::HostSnap,
}
pub unsafe fn sift_f2_scan_pinned_frontier(
    SiftF2ScanPinnedFrontierArgs { rel, s, schema, pin, pp, spans, nspans, px, snap }: SiftF2ScanPinnedFrontierArgs,
) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rs_scan_pinned_frontier(
                &*rel,
                ScanState::of(s),
                schema.as_ref(),
                held_pin(pin),
                pp,
                spans,
                nspans,
                px.as_ref(),
                snap.as_ref(),
            )
        });
    }
}
pub unsafe fn sift_store_prefetch_window(p: *mut c_void, cur_g: u32) {
    unsafe {
        pg_global::result(|| sift_r3_rs_store_prefetch_window(p.cast(), cur_g));
    }
}
pub unsafe fn sift_store_prefetch_morsel(p: *mut c_void, g_lo: u32, g_hi: u32) {
    unsafe {
        pg_global::result(|| sift_r3_rs_store_prefetch_morsel(p.cast(), g_lo, g_hi));
    }
}
pub unsafe fn sift_store_prefetch_advance(p: *mut c_void, cur_g: u32) {
    unsafe {
        pg_global::result(|| sift_r3_rs_store_prefetch_advance(p.cast(), cur_g));
    }
}
pub unsafe fn sift_store_prefetch_close(p: *mut c_void) {
    unsafe {
        pg_global::result(|| sift_r3_rs_store_prefetch_close(p.cast()));
    }
}
/* ---- sink_ext / agg_read / store_schema_ops ---- */
pub unsafe extern "C" fn sift_f2_pull_begin(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    spec: *const c_void,
) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_r3_rs_pull_begin(&*rel, snap, &*spec.cast())?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_pull_end(p: *mut c_void) {
    unsafe { pg_global::result(|| sift_r3_rs_pull_end(p)) }
}
pub unsafe extern "C" fn sift_f2_pull_next(p: *mut c_void) -> *const c_void {
    unsafe {
        pg_global::result_out(ptr::null(), |out| {
            *out = sift_r3_rs_pull_next(p)?.cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_ops_leaf_holds(r: u32, t: bool, a: c_int, c: c_int) -> bool {
    unsafe { crate::preagg::core::host::run_pg_res(false, || sift_r3_rs_ops_leaf_holds(r, t, a, c)) }
}
pub unsafe extern "C" fn sift_f2_ops_sorted_by(r: u32, t: bool, a: *const c_int, n: c_int) -> bool {
    unsafe {
        crate::preagg::core::host::run_pg_res(false, || {
            let atts = sift_pg_base::guard::opt_slice(a, n.max(0) as usize);
            sift_r3_rs_ops_sorted_by(r, t, atts)
        })
    }
}

use sift_pg_f2_storage::storage::root::ops::{CSiftColFormatOps, ScanOps, format_ops};
#[unsafe(no_mangle)]
pub static sift_col_v2_ops: CSiftColFormatOps = format_ops(ScanOps {
    ambeginscan: sift_f2_ambeginscan,
    amrescan: sift_f2_amrescan,
    amgetbitmap: sift_f2_amgetbitmap,
    amgettuple: sift_f2_ord_gettuple,
    amendscan: sift_f2_amendscan,
    amcanreturn: crate::proj::ordered_tuples::sift_f2_amcanreturn,
    ammarkpos: sift_f2_ord_markpos,
    amrestrpos: sift_f2_ord_restrpos,
});
