use crate::preagg::core::host::run_pg_ret;
use crate::scan::am_exec::{
    pa_part_dicts_answer_impl, scan_amendscan_impl, scan_amrescan_impl, scan_collected, scan_sink_run_impl,
};
use crate::scan::fetch_part::pa_zones_answer_impl;
use crate::scan::layout::{PartPin, ScanState, scan_state};
use crate::scan::ord_stream::{sift_r3_rs_f2_ord_gettuple, sift_r3_rs_f2_ord_markpos, sift_r3_rs_f2_ord_restrpos};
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
use sift_pg_f2_storage::storage::abi::structs::{CSiftColSchema, CSiftF2PartPin, CSiftPartDesc, CSiftPartitionEntry};
/* ---- AM / scan_fetch_part / scan_ord_stream / agg_qual_dim ---- */
pub unsafe extern "C" fn sift_f2_ambeginscan(
    index: *mut sift_abi::HostRel,
    nkeys: c_int,
    norderbys: c_int,
) -> *mut c_void {
    unsafe {
        run_pg_ret(ptr::null_mut(), |eb| {
            crate::leaf::pg::sift_f2as_pg_am_beginscan(&*index, nkeys, norderbys, &mut *eb)
        })
    }
}
pub unsafe extern "C" fn sift_f2_amrescan(
    scan: *mut c_void,
    scankey: *mut c_void,
    nscankeys: c_int,
    _orderbys: *mut c_void,
    norderbys: c_int,
) {
    unsafe {
        let keys = (nscankeys == 0 || !scankey.is_null())
            .then(|| sift_pg_base::guard::opt_slice(scankey.cast(), nscankeys.max(0) as usize));
        pg_global::result(|| scan_amrescan_impl(&*scan.cast(), keys, norderbys));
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
        pg_global::result(|| {
            scan_sink_run_impl(
                &*scan,
                sift_pg_agg_exec::store_scan::ScanCallback::new(ptr::NonNull::new(sink.cast_mut()), arg),
                (!leaves.is_null()).then(|| sift_pg_base::guard::opt_slice(leaves, nleaves.max(0) as usize)),
                false,
            )
        });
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
        pg_global::result(|| {
            scan_sink_run_impl(
                &*scan,
                sift_pg_agg_exec::store_scan::ScanCallback::new(ptr::NonNull::new(sink.cast_mut()), arg),
                (!leaves.is_null()).then(|| sift_pg_base::guard::opt_slice(leaves, nleaves.max(0) as usize)),
                true,
            )
        });
    }
}
pub unsafe extern "C" fn sift_f2_amgetbitmap(scan: *mut sift_abi::HostF2Scan, tbm: *mut c_void) -> i64 {
    unsafe {
        pg_global::result_out(0, |out| {
            *out = scan_collected(&*scan, ptr::NonNull::new(tbm.cast()))?.ntids.get();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_amendscan(scan: *mut c_void) {
    unsafe {
        pg_global::result(|| scan_amendscan_impl(&*scan.cast()));
    }
}
unsafe fn held_pin(pin: *mut CSiftF2PartPin) -> PartPin {
    unsafe { PartPin::new_unchecked(pin) }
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
            *out = pa_part_dicts_answer_impl(&*rel, ScanState::of(&*s.cast()), hcd, held_pin(pin), !px.is_null())?;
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
            *out = pa_zones_answer_impl(&*rel, ScanState::of(&*s.cast()), held_pin(pin), hcd, &*d, px.as_ref())?;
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
        let schema = &*sc;
        let views = (!v.is_null()).then(|| sift_pg_base::guard::opt_slice(v, schema.ncols_raw().max(0) as usize));
        pg_global::result(|| {
            crate::scan::ord_exec::scan_sort_put_impl(ScanState::of(&*s.cast()), schema, tid, maybe, views, r)
        });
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
    if scan.is_null() {
        return 0;
    }
    let mut r = 0u64;
    unsafe {
        pg_global::result(|| {
            r = crate::common::call_eb(|eb| crate::leaf::pg::sift_f2as_pg_scan_survey(&mut *scan, eb))?;
            Ok(())
        });
    }
    r
}
pub unsafe fn sift_store_prefetch_window(p: *mut c_void, cur_g: u32) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rs_store_prefetch_window(
                p.cast::<sift_pg_f2_storage::storage::store::types_scan::CSiftStorePart>().as_mut(),
                cur_g,
            )
        });
    }
}
pub unsafe fn sift_store_prefetch_morsel(p: *mut c_void, g_lo: u32, g_hi: u32) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rs_store_prefetch_morsel(
                p.cast::<sift_pg_f2_storage::storage::store::types_scan::CSiftStorePart>().as_mut(),
                g_lo,
                g_hi,
            )
        });
    }
}
pub unsafe fn sift_store_prefetch_advance(p: *mut c_void, cur_g: u32) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rs_store_prefetch_advance(
                p.cast::<sift_pg_f2_storage::storage::store::types_scan::CSiftStorePart>().as_mut(),
                cur_g,
            )
        });
    }
}
pub unsafe fn sift_store_prefetch_close(p: *mut c_void) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rs_store_prefetch_close(
                p.cast::<sift_pg_f2_storage::storage::store::types_scan::CSiftStorePart>().as_mut(),
            )
        });
    }
}
/* ---- sink_ext / agg_read / store_schema_ops ---- */
pub extern "C" fn sift_f2_pull_begin(
    rel: &sift_abi::HostRel,
    snap: Option<&sift_abi::HostSnap>,
    spec: &sift_pg_f2_storage::storage::part::pull_prune::abi::CSiftF2PullSpec,
) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_r3_rs_pull_begin(rel, snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr), spec)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_f2_pull_end(p: Option<&mut sift_abi::handles::SiftF2Pull>) {
    unsafe { pg_global::result(|| sift_r3_rs_pull_end(p.map_or(ptr::null_mut(), |p| ptr::from_mut(p).cast()))) }
}
pub extern "C" fn sift_f2_pull_next(p: Option<&mut sift_abi::handles::SiftF2Pull>) -> *const c_void {
    unsafe {
        pg_global::result_out(ptr::null(), |out| {
            *out = sift_r3_rs_pull_next(p.map_or(ptr::null_mut(), |p| ptr::from_mut(p).cast()))?.cast();
            Ok(())
        })
    }
}
pub extern "C" fn sift_f2_ops_leaf_holds(r: u32, t: bool, a: c_int, c: c_int) -> bool {
    crate::preagg::core::host::run_pg_res(false, || sift_r3_rs_ops_leaf_holds(r, t, a, c))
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
