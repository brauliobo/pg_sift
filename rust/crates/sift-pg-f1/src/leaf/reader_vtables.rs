use crate::abi::ws::{
    SiftAggGranCountsC, SiftCHeadEntC, SiftParPlanC, SiftSrcHistC, SiftSrcPresenceC,
    SiftSrcRollupC, SiftSrcRollupNeedC, SiftSrcUnitAggC, SiftSrcUnitC, SiftSrcVecC, SiftSrcZoneC,
    SiftStoreSchemaC, SiftStoreStatsC, SiftUnitZoneC,
};
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::reader::meta::{sift_rs_f1_idx_layout, sift_rs_f1_idx_stats};
use crate::reader::ops::{
    SiftRsF1IdxFilterTextArgs, SiftRsF1IdxSegRangeCountArgs, sift_rs_f1_idx_dict_match,
    sift_rs_f1_idx_filter_text, sift_rs_f1_idx_filter_types, sift_rs_f1_idx_read,
    sift_rs_f1_idx_seg_count, sift_rs_f1_idx_seg_elem_count, sift_rs_f1_idx_seg_hist,
    sift_rs_f1_idx_seg_range_count, sift_rs_f1_idx_split, sift_rs_f1_idx_unit_agg,
    sift_rs_f1_idx_unit_bridge, sift_rs_f1_idx_unit_except, sift_rs_f1_idx_unit_head,
    sift_rs_f1_idx_unit_hist, sift_rs_f1_idx_unit_hll, sift_rs_f1_idx_unit_keeps_except,
    sift_rs_f1_idx_unit_presence, sift_rs_f1_idx_unit_rollup, sift_rs_f1_idx_unit_rows,
    sift_rs_f1_idx_zone,
};
use crate::reader::{
    sift_rs_f1_idx_begin, sift_rs_f1_idx_close, sift_rs_f1_idx_elems, sift_rs_f1_idx_live,
    sift_rs_f1_idx_next, sift_rs_f1_idx_nsb, sift_rs_f1_idx_open_keys, sift_rs_f1_idx_pruned,
    sift_rs_f1_idx_select, sift_rs_f1_idx_source_layout, sift_rs_f1_idx_super, sift_rs_f1_idx_tids,
    sift_rs_f1_idx_unit_seg, sift_rs_f1_idx_vet, sift_rs_f1_idx_vet_needed,
    sift_rs_f1_idx_view_export, sift_rs_f1_idx_view_size,
};
use crate::scan::SiftColRangeC;
use crate::store::eng_tbl::{sift_f1_idx_key_leaf, sift_f1_idx_preagg};
use crate::store_run::batch::sift_rs_f1_granules;
use crate::store_run::open::sift_rs_f1_close;
use crate::store_run::par::{
    SiftRsF1ParBeginArgs, sift_rs_f1_par_begin, sift_rs_f1_par_end, sift_rs_f1_par_morsel,
    sift_rs_f1_par_morsel_begin, sift_rs_f1_par_plan_cb, sift_rs_f1_par_unmatched,
    sift_rs_f1_par_zones,
};
use crate::store_run::zone::{
    SiftRsF1ZoneScanRunArgs, SiftRsF1ZoneScanTableArgs, sift_rs_f1_zone_compile_quals,
    sift_rs_f1_zone_scan_arms, sift_rs_f1_zone_scan_run, sift_rs_f1_zone_scan_table,
};
use crate::store_run::{
    sift_rs_f1_leaf_holds, sift_rs_f1_owns_rel, sift_rs_f1_schema, sift_rs_f1_stats,
};
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::SiftAggSource;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out, pg_rs_call_out};
pub unsafe extern "C" fn sift_f1_idx_layout(index: *mut HostRel) -> *mut SiftSrcLayoutC {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            sift_rs_f1_idx_layout(index, out)
        })
    }
}
pub unsafe extern "C" fn sift_f1_idx_stats(index: *mut HostRel, st: *mut SiftSrcStatsC) {
    unsafe { pg_result(index, || sift_rs_f1_idx_stats(index, st)) };
}
pub unsafe fn sift_f1_idx_open_keys(
    heap: *mut HostRel,
    index: *mut HostRel,
    snapshot: *mut sift_abi::HostSnap,
    mcxt: *mut HostMemCtx,
    view: *const c_void,
    keys: *const SiftKeyRangeC,
) -> *mut c_void {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            sift_rs_f1_idx_open_keys(heap, index, snapshot, mcxt, view, keys, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_open(
    heap: *mut HostRel,
    index: *mut HostRel,
    snapshot: *mut sift_abi::HostSnap,
    mcxt: *mut HostMemCtx,
    view: *const c_void,
) -> *mut c_void {
    unsafe {
        sift_f1_idx_open_keys(
            heap.cast(),
            index.cast(),
            snapshot.cast(),
            mcxt.cast(),
            view,
            ptr::null(),
        )
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_view_export(impl_p: *mut c_void, buf: *mut c_void) {
    unsafe { pg_global::result(|| sift_rs_f1_idx_view_export(impl_p.cast(), buf.cast())) };
}
pub(crate) unsafe extern "C" fn sift_b3_idx_close(impl_p: *mut c_void) {
    unsafe { pg_global::result(|| sift_rs_f1_idx_close(impl_p.cast())) };
}
pub(crate) unsafe extern "C" fn sift_b3_idx_begin(
    impl_p: *mut c_void,
    sb_lo: u32,
    sb_hi: u32,
    prune: *const SiftSrcPruneC,
    nprune: c_int,
) {
    unsafe {
        pg_global::result(|| sift_rs_f1_idx_begin(impl_p.cast(), sb_lo, sb_hi, prune, nprune));
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_next(
    impl_p: *mut c_void,
    unit: *mut SiftSrcUnitC,
) -> bool {
    unsafe { pg_global::result_out(false, |out| sift_rs_f1_idx_next(impl_p.cast(), unit, out)) }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_zone(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    z: *mut SiftSrcZoneC,
) {
    unsafe { pg_global::result(|| sift_rs_f1_idx_zone(impl_p.cast(), unit, leaf, z)) };
}
pub(crate) unsafe extern "C" fn sift_b3_idx_live(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    bits: *mut u64,
) {
    unsafe { pg_global::result(|| sift_rs_f1_idx_live(impl_p.cast(), unit, bits)) };
}
pub(crate) unsafe extern "C" fn sift_b3_idx_vet_needed(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_vet_needed(impl_p.cast(), unit, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_vet(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    bits: *mut u64,
) {
    unsafe { pg_global::result(|| sift_rs_f1_idx_vet(impl_p.cast(), unit, bits)) };
}
pub(crate) unsafe extern "C" fn sift_b3_idx_filter_types(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    types: u32,
    bits: *mut u64,
    known: *mut bool,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_filter_types(impl_p.cast(), unit, leaf, types, bits, known, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_read(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    vec: *mut SiftSrcVecC,
) {
    unsafe { pg_global::result(|| sift_rs_f1_idx_read(impl_p.cast(), unit, leaf, vec)) };
}
pub(crate) unsafe extern "C" fn sift_b3_idx_dict_match(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    lut: *mut u64,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_dict_match(impl_p.cast(), unit, leaf, op, c, lut, out)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_b3_idx_filter_text(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    negate: bool,
    bits: *mut u64,
    left: *mut bool,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_filter_text(SiftRsF1IdxFilterTextArgs {
                impl_ptr: impl_p.cast(),
                unit,
                leaf,
                op,
                c,
                negate,
                bits,
                left,
                out,
            })
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_tids(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    rows: *const u32,
    n: c_int,
    tids: *mut CItemPointerData,
) {
    unsafe {
        pg_global::result(|| sift_rs_f1_idx_tids(impl_p.cast(), unit, rows, n, tids));
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_unit_head(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    desc: bool,
    want: u32,
    out_ent: *mut SiftCHeadEntC,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_unit_head(impl_p.cast(), unit, leaf, desc, want, out_ent, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_unit_rows(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
) -> c_int {
    unsafe { pg_global::result_out(-1, |out| sift_rs_f1_idx_unit_rows(impl_p.cast(), unit, out)) }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_unit_agg(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    agg: *mut SiftSrcUnitAggC,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_unit_agg(impl_p.cast(), unit, leaf, &mut *agg, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_unit_hist(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    dim: c_int,
    need: *const SiftSrcRollupNeedC,
    h: *mut SiftSrcHistC,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_unit_hist(impl_p.cast(), unit, dim, need, h, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_unit_rollup(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    list: c_int,
    need: *const SiftSrcRollupNeedC,
    out_r: *mut SiftSrcRollupC,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_unit_rollup(impl_p.cast(), unit, list, need, out_r, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_unit_presence(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    p: *mut SiftSrcPresenceC,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_unit_presence(impl_p.cast(), unit, leaf, p, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_split(impl_p: *mut c_void, unit: *const SiftSrcUnitC) {
    unsafe { pg_global::result(|| sift_rs_f1_idx_split(impl_p.cast(), unit)) };
}
pub(crate) unsafe extern "C" fn sift_b3_idx_unit_except(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_unit_except(impl_p.cast(), unit, leaf, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_unit_keeps_except(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_unit_keeps_except(impl_p.cast(), unit, leaf, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_unit_hll(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    blob: *mut *const u8,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_unit_hll(impl_p.cast(), unit, leaf, blob, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_unit_bridge(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    bridge: *const c_void,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_unit_bridge(impl_p.cast(), unit, bridge, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_seg_count(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_seg_count(impl_p.cast(), unit, leaf, op, c, rows, out)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_seg_elem_count(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    p: *const SiftColPredC,
    rows: *mut u64,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_seg_elem_count(impl_p.cast(), unit, p, rows, out)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_b3_idx_seg_range_count(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    range: *const SiftColRangeC,
    cx: *mut HostMemCtx,
    rows: *mut u64,
    read: *mut *mut c_void,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_seg_range_count(SiftRsF1IdxSegRangeCountArgs {
                impl_ptr: impl_p.cast(),
                _unit: unit,
                leaf,
                range: range.cast(),
                cx,
                rows,
                read,
                out,
            })
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_idx_seg_hist(
    impl_p: *mut c_void,
    unit: *const SiftSrcUnitC,
    dim: c_int,
    h: *mut SiftSrcHistC,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            sift_rs_f1_idx_seg_hist(impl_p.cast(), unit, dim, h, out)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_b3_par_begin(
    spec: *const sift_abi::handles::SiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *const c_void,
    nkeys: c_int,
    quals: *const sift_abi::PgList,
    snap: *mut sift_abi::HostSnap,
    stats: *mut c_void,
    star: *mut c_void,
    _rows: *mut c_void,
    emit: *const c_void,
    emit_arg: *mut c_void,
) -> *mut c_void {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            sift_rs_f1_par_begin(SiftRsF1ParBeginArgs {
                spec: spec.cast(),
                heap,
                index,
                keys: keys.cast_mut(),
                nkeys,
                quals: quals.cast(),
                snap,
                stats: stats.cast(),
                star,
                emit,
                emit_arg,
                out,
            })
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_par_plan(
    scan: *mut sift_abi::handles::SiftAggScan,
    _router: *const c_void,
    out: *mut SiftParPlanC,
) {
    unsafe { pg_global::result(|| sift_rs_f1_par_plan_cb(scan.cast(), out)) };
}
pub(crate) unsafe extern "C" fn sift_b3_par_morsel_begin(
    scan: *mut sift_abi::handles::SiftAggScan,
    view: *const u64,
    nview: u32,
) {
    unsafe {
        pg_global::call(|eb| sift_rs_f1_par_morsel_begin(scan, view, nview, eb));
    }
}
pub(crate) unsafe extern "C" fn sift_b3_par_morsel(
    scan: *mut sift_abi::handles::SiftAggScan,
    into: *mut c_void,
    _ref_p: *const c_void,
    first: u32,
    n: u32,
) {
    unsafe {
        pg_global::call(|eb| sift_rs_f1_par_morsel(scan, into, first, n, eb));
    }
}
pub(crate) unsafe extern "C" fn sift_b3_par_unmatched(scan: *mut sift_abi::handles::SiftAggScan) {
    unsafe { pg_global::call(|eb| sift_rs_f1_par_unmatched(scan, eb)) };
}
pub(crate) unsafe extern "C" fn sift_b3_par_end(scan: *mut sift_abi::handles::SiftAggScan) {
    unsafe { pg_global::call(|eb| sift_rs_f1_par_end(scan, eb)) };
}
pub(crate) unsafe extern "C" fn sift_b3_par_zones(
    scan: *mut sift_abi::handles::SiftAggScan,
    plan: *const SiftParPlanC,
    attno: i16,
    out: *mut SiftUnitZoneC,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            sift_rs_f1_par_zones(scan.cast(), plan, attno, out, ok)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_b3_zone_compile(
    heap: *mut HostRel,
    indexqual: *mut c_void,
    jsonqual: *mut c_void,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(heap, ptr::null_mut(), |out, eb| {
            sift_rs_f1_zone_compile_quals(heap, indexqual.cast(), jsonqual.cast(), cx, out, eb)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_b3_zone_scan_table(
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut c_void,
    rel: *mut HostRel,
    quals: *const sift_abi::PgList,
    snap: *mut sift_abi::HostSnap,
    _skip: *const u64,
    nskip: c_int,
    stats: *mut c_void,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
) {
    unsafe {
        pg_result(rel, || {
            sift_rs_f1_zone_scan_table(SiftRsF1ZoneScanTableArgs {
                spec: spec.cast(),
                g,
                rel,
                quals: quals.cast(),
                snap,
                nskip,
                stats: stats.cast(),
                star,
                next_chunk,
                chunk_arg,
            })
        });
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_b3_zone_scan_run(
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut c_void,
    _heap: *mut HostRel,
    index: *mut HostRel,
    keys: *const c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    _skip: *const u64,
    nskip: c_int,
    router: *const c_void,
    stats: *mut c_void,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
) {
    unsafe {
        pg_result(index, || {
            sift_rs_f1_zone_scan_run(SiftRsF1ZoneScanRunArgs {
                spec: spec.cast(),
                g,
                index,
                keys,
                nkeys,
                snap,
                nskip,
                router,
                stats: stats.cast(),
                star,
                next_chunk,
                chunk_arg,
            })
        });
    }
}
pub(crate) unsafe extern "C" fn sift_b3_zone_scan_arms(
    cohort: *mut c_void,
    arms: *const c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *const c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe {
        pg_result(index, || {
            sift_rs_f1_zone_scan_arms(cohort, arms, heap, index, keys, nkeys, snap)
        });
    }
}
pub unsafe extern "C" fn sift_b3_f1_granules(
    base: *mut SiftAggSource,
    out: *mut SiftAggGranCountsC,
) {
    unsafe { pg_global::result(|| sift_rs_f1_granules(base.cast(), out)) };
}
pub unsafe extern "C" fn sift_b3_f1_close(base: *mut SiftAggSource) {
    unsafe { pg_global::result(|| sift_rs_f1_close(base.cast())) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_b3_f1_owns_rel(relid: u32, is_table: bool) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            sift_rs_f1_owns_rel(relid, is_table, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_b3_f1_schema(
    relid: u32,
    is_table: bool,
    out: *mut SiftStoreSchemaC,
) -> bool {
    unsafe { pg_global::result_out(false, |ok| sift_rs_f1_schema(relid, is_table, out, ok)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_b3_f1_stats(
    relid: u32,
    is_table: bool,
    out: *mut SiftStoreStatsC,
) -> bool {
    unsafe { pg_global::result_out(false, |ok| sift_rs_f1_stats(relid, is_table, out, ok)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_b3_f1_leaf_holds(
    relid: u32,
    is_table: bool,
    att: c_int,
    cls: c_int,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            sift_rs_f1_leaf_holds(relid, is_table, att, cls, ok)
        })
    }
}
/// C-ABI mirror of `SiftF1ReaderOps` (41 function pointers).
#[repr(C)]
#[derive(Debug)]
pub struct SiftF1ReaderOpsC {
    pub layout: unsafe extern "C" fn(*mut HostRel) -> *mut SiftSrcLayoutC,
    pub stats: unsafe extern "C" fn(*mut HostRel, *mut SiftSrcStatsC),
    pub preagg: unsafe extern "C" fn(*mut HostRel, *mut c_void),
    pub key_leaf: Option<unsafe extern "C" fn(*mut HostRel) -> c_int>,
    pub open: unsafe extern "C" fn(
        *mut HostRel,
        *mut HostRel,
        *mut sift_abi::HostSnap,
        *mut HostMemCtx,
        *const c_void,
    ) -> *mut c_void,
    pub view_size: unsafe extern "C" fn(*mut c_void) -> usize,
    pub view_export: unsafe extern "C" fn(*mut c_void, *mut c_void),
    pub close: unsafe extern "C" fn(*mut c_void),
    pub pruned: unsafe extern "C" fn(*mut c_void, *mut SiftAggGranCountsC),
    pub source_layout: unsafe extern "C" fn(*const c_void) -> *const SiftSrcLayoutC,
    pub nsb: unsafe extern "C" fn(*mut c_void) -> u32,
    pub select: unsafe extern "C" fn(*mut c_void, *const c_void),
    pub begin: unsafe extern "C" fn(*mut c_void, u32, u32, *const SiftSrcPruneC, c_int),
    pub elems: Option<unsafe extern "C" fn(*mut c_void, *const SiftColPruneC)>,
    pub next: unsafe extern "C" fn(*mut c_void, *mut SiftSrcUnitC) -> bool,
    pub zone:
        Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut SiftSrcZoneC)>,
    pub live: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, *mut u64),
    pub vet_needed: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC) -> bool,
    pub vet: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, *mut u64),
    pub filter_types: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        c_int,
        u32,
        *mut u64,
        *mut bool,
    ) -> bool,
    pub read: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut SiftSrcVecC),
    pub dict_match: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        c_int,
        c_int,
        *const SiftColValueC,
        *mut u64,
    ) -> bool,
    pub filter_text: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        c_int,
        c_int,
        *const SiftColValueC,
        bool,
        *mut u64,
        *mut bool,
    ) -> bool,
    pub tids: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        *const u32,
        c_int,
        *mut CItemPointerData,
    ),
    pub unit_head: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        c_int,
        bool,
        u32,
        *mut SiftCHeadEntC,
    ) -> bool,
    pub unit_rows: unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC) -> c_int,
    pub unit_agg:
        unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut SiftSrcUnitAggC) -> bool,
    pub unit_hist: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        c_int,
        *const SiftSrcRollupNeedC,
        *mut SiftSrcHistC,
    ) -> bool,
    pub unit_rollup: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        c_int,
        *const SiftSrcRollupNeedC,
        *mut SiftSrcRollupC,
    ) -> bool,
    pub unit_presence: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
        c_int,
        *mut SiftSrcPresenceC,
    ) -> bool,
    pub unit_seg: unsafe extern "C" fn(
        *mut c_void,
        *const SiftSrcUnitC,
    ) -> *const sift_pg_col::host::types::SiftColSegmentC,
    pub super_fn: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub split: Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC)>,
    pub unit_except: Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int) -> bool>,
    pub unit_keeps_except:
        Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int) -> bool>,
    pub unit_hll: Option<
        unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut *const u8) -> bool,
    >,
    pub unit_bridge:
        Option<unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, *const c_void) -> bool>,
    pub seg_count: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const SiftSrcUnitC,
            c_int,
            c_int,
            *const SiftColValueC,
            *mut u64,
        ) -> bool,
    >,
    pub seg_elem_count: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const SiftSrcUnitC,
            *const SiftColPredC,
            *mut u64,
        ) -> bool,
    >,
    pub seg_range_count: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const SiftSrcUnitC,
            c_int,
            *const SiftColRangeC,
            *mut HostMemCtx,
            *mut u64,
            *mut *mut c_void,
        ) -> bool,
    >,
    pub seg_hist:
        unsafe extern "C" fn(*mut c_void, *const SiftSrcUnitC, c_int, *mut SiftSrcHistC) -> bool,
}
#[unsafe(no_mangle)]
pub static sift_f1_idx_reader: SiftF1ReaderOpsC = SiftF1ReaderOpsC {
    layout: sift_f1_idx_layout,
    stats: sift_f1_idx_stats,
    preagg: sift_f1_idx_preagg,
    key_leaf: Some(sift_f1_idx_key_leaf),
    open: sift_b3_idx_open,
    view_size: sift_rs_f1_idx_view_size,
    view_export: sift_b3_idx_view_export,
    close: sift_b3_idx_close,
    pruned: sift_rs_f1_idx_pruned,
    source_layout: sift_rs_f1_idx_source_layout,
    nsb: sift_rs_f1_idx_nsb,
    select: sift_rs_f1_idx_select,
    begin: sift_b3_idx_begin,
    elems: Some(sift_rs_f1_idx_elems),
    next: sift_b3_idx_next,
    zone: Some(sift_b3_idx_zone),
    live: sift_b3_idx_live,
    vet_needed: sift_b3_idx_vet_needed,
    vet: sift_b3_idx_vet,
    filter_types: sift_b3_idx_filter_types,
    read: sift_b3_idx_read,
    dict_match: sift_b3_idx_dict_match,
    filter_text: sift_b3_idx_filter_text,
    tids: sift_b3_idx_tids,
    unit_head: sift_b3_idx_unit_head,
    unit_rows: sift_b3_idx_unit_rows,
    unit_agg: sift_b3_idx_unit_agg,
    unit_hist: sift_b3_idx_unit_hist,
    unit_rollup: sift_b3_idx_unit_rollup,
    unit_presence: sift_b3_idx_unit_presence,
    unit_seg: sift_rs_f1_idx_unit_seg,
    super_fn: Some(sift_rs_f1_idx_super),
    split: Some(sift_b3_idx_split),
    unit_except: Some(sift_b3_idx_unit_except),
    unit_keeps_except: Some(sift_b3_idx_unit_keeps_except),
    unit_hll: Some(sift_b3_idx_unit_hll),
    unit_bridge: Some(sift_b3_idx_unit_bridge),
    seg_count: Some(sift_b3_idx_seg_count),
    seg_elem_count: Some(sift_b3_idx_seg_elem_count),
    seg_range_count: Some(sift_b3_idx_seg_range_count),
    seg_hist: sift_b3_idx_seg_hist,
};
