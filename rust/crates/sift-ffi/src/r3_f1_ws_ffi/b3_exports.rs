//! Direct Rust C-ABI entrypoints replacing `CF_CALL`/`CF_RET` trampolines in `f1_pg_reader.c`.
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::ffi::CItemPointerData;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::flip2_f1::src_zone::SiftColPruneC;
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_ws_ffi::abi::{
    SiftCHeadEntC, SiftColSelC, SiftColUnitC, SiftColVecC, SiftColWTestC, SiftF1RangeC,
    SiftF1ScanC, SiftParPlanC, SiftSrcBufC, SiftSrcDictC, SiftSrcHistC, SiftSrcLeafBufC,
    SiftSrcPresenceC, SiftSrcRollupC, SiftSrcRollupNeedC, SiftSrcSelC, SiftSrcUnitAggC,
    SiftSrcVecC,
};
use crate::r3_f1_ws_ffi::reader_meta::{sift_rs_f1_idx_scope_stats, sift_rs_src_def_leaf};
use crate::r3_f1_ws_ffi::reader_unit::{
    sift_rs_f1_seg_hist, sift_rs_f1_unit_agg, sift_rs_f1_unit_head, sift_rs_f1_unit_hist,
    sift_rs_f1_unit_presence, sift_rs_f1_unit_rollup, sift_rs_f1_unit_rows,
};
use crate::r3_f1_ws_ffi::scan::ColUnitC;
use crate::r3_f1_ws_ffi::scan::filter::{
    sift_rs_col_filter, sift_rs_col_filter_group, sift_rs_col_filter_points, sift_rs_col_vet,
};
use crate::r3_f1_ws_ffi::scan::point_scope::{
    sift_rs_col_wbuf_lookup, sift_rs_scope_columns, sift_rs_scope_groups, sift_rs_scope_key_pairs,
    sift_rs_scope_members,
};
use crate::r3_f1_ws_ffi::scan::read::ops::{
    sift_rs_col_lane_n, sift_rs_col_leaf_windowed, sift_rs_col_read, sift_rs_col_read_rows,
    sift_rs_col_read_text, sift_rs_col_row_tids, sift_rs_col_tids, sift_rs_col_unit_dict_match,
    sift_rs_col_unit_filter_inline_text, sift_rs_col_unit_index, sift_rs_col_unit_index_find,
};
use crate::r3_f1_ws_ffi::scan::source::ops::{
    sift_rs_col_add_batches, sift_rs_col_begin_zones, sift_rs_col_check_access, sift_rs_col_close,
    sift_rs_col_current, sift_rs_col_next, sift_rs_col_open, sift_rs_col_open_table,
    sift_rs_col_rescan, sift_rs_col_sel_all,
};
use crate::r3_f1_ws_ffi::scan::unit::seg::{
    sift_rs_col_hf_open, sift_rs_col_unit_allvisible, sift_rs_segments_pin,
    sift_rs_unit_pages_allvisible,
};
use crate::r3_f1_ws_ffi::scan::view_mem::{sift_rs_col_dv_open, sift_rs_scan_view_load};
use crate::r3_f1_ws_ffi::scan::{SiftColGroupPredC, SiftColVisibilityC};
use crate::r3_f1_ws_ffi::src_sel::{
    sift_rs_srcsel_fill, sift_rs_srcsel_filter_types, sift_rs_srcsel_leaf_buf, sift_rs_srcsel_live,
    sift_rs_srcsel_ords, sift_rs_srcsel_read, sift_rs_srcsel_read_lane, sift_rs_srcsel_unit,
    sift_rs_srcsel_vet, sift_rs_srcsel_vet_needed,
};
use crate::r3_f1_ws_ffi::store_ops::open::sift_rs_f1_open_reader;
use crate::r3_f1_ws_ffi::store_ops::sift_rs_f1_att_typid;
use crate::r3_f1_ws_ffi::store_ops_batch::sift_rs_f1_src_fetch;
use crate::r3_f1_ws_ffi::store_ops_member::SiftF1MemberC;
use crate::r3_f1_ws_ffi::store_ops_member::{
    sift_rs_f1_member_doc, sift_rs_f1_member_raise, sift_rs_f1_member_value_leaf,
};
use crate::r3_f1_ws_ffi::store_ops_par::sift_rs_f1_par_plan;
use crate::r3_f1_ws_ffi::store_ops_zone::{sift_rs_f1_key_scan, sift_rs_f1_star_prunes};
use crate::r3_f1_ws_ffi::store_prune::sift_rs_f1_source_range;
use crate::r3_f1_ws_ffi::widescan::{
    sift_rs_col_read_lanes, sift_rs_colw_ovf_rows, sift_rs_colw_sel_copy, sift_rs_colw_test,
};
use sift_abi::ffi::CSiftScopePair;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_unit(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    nrow: *mut u32,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_srcsel_unit(a, cu, nrow, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_read(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    col: c_int,
    vec: *mut SiftColVecC,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_srcsel_read(a, cu, col, vec, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_live(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    bits: *mut u64,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_srcsel_live(a, cu, bits, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_vet_needed(cu: *const SiftColUnitC) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_srcsel_vet_needed(cu, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_vet(
    a: *mut SiftSrcSelC,
    src: *mut c_void,
    cu: *const SiftColUnitC,
    bits: *mut u64,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_srcsel_vet(a, src, cu, bits, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_leaf_buf(
    cxt: *mut HostMemCtx,
    b: *mut SiftSrcLeafBufC,
    n: usize,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_srcsel_leaf_buf(cxt, b, n, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_fill(
    a: *mut SiftSrcSelC,
    l: *const SiftSrcLeafC,
    v: *const SiftColVecC,
    buf: *const SiftSrcBufC,
    dict: *mut SiftSrcDictC,
    vec: *mut SiftSrcVecC,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_srcsel_fill(a, l, v, buf, dict, vec, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_ords(
    a: *const SiftSrcSelC,
    rows: *const u32,
    n: c_int,
) -> *mut u32 {
    let mut o = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_srcsel_ords(a, rows, n, &mut o, eb)
        })
    };
    o
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_read_lane(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    col: c_int,
    l: *const SiftSrcLeafC,
    buf: *const SiftSrcBufC,
    dict: *mut SiftSrcDictC,
    vec: *mut SiftSrcVecC,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_srcsel_read_lane(a, cu, col, l, buf, dict, vec, eb)
        })
    };
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_filter_types(
    a: *mut SiftSrcSelC,
    cs: *mut c_void,
    cu: *const SiftColUnitC,
    col: c_int,
    typid: u32,
    astext: bool,
    types: u32,
    bits: *mut u64,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_srcsel_filter_types(a, cs, cu, col, typid, astext, types, bits, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_sel_copy(
    unit: *const SiftColUnitC,
    base: *const SiftColSelC,
) -> *mut SiftColSelC {
    let mut o = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_colw_sel_copy(unit, base, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_read_lanes(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    vecs: *mut SiftColVecC,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_read_lanes(unit, col, sel, vecs, eb)
        })
    };
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_test(
    def: *const SiftColDef,
    typid: u32,
    op: c_int,
    nvals: c_int,
    vals: *const usize,
    isnull: *const bool,
    mcxt: *mut HostMemCtx,
    t: *mut SiftColWTestC,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_colw_test(def, typid, op, nvals, vals, isnull, mcxt, t, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_ovf_rows(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    out: *mut u64,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_colw_ovf_rows(unit, col, sel, out, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_unit_rows(unit: *mut SiftColUnitC) -> c_int {
    let mut o = -1 as c_int;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f1_unit_rows(unit, &mut o, eb)) };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_unit_head(
    unit: *const SiftColUnitC,
    col: c_int,
    desc: bool,
    want: u32,
    out: *mut SiftCHeadEntC,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_unit_head(unit, col, desc, want, out, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_unit_agg(
    unit: *const SiftColUnitC,
    col: c_int,
    def: *const SiftColDef,
    agg: *mut SiftSrcUnitAggC,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_unit_agg(unit, col, def, agg, &mut o, eb)
        })
    };
    o
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_unit_hist(
    unit: *const SiftColUnitC,
    col: c_int,
    def: *const SiftColDef,
    mcxt: *mut HostMemCtx,
    col_of_leaf: *const c_int,
    leaf_of_col: *const c_int,
    need: *const SiftSrcRollupNeedC,
    hdict: *mut SiftSrcDictC,
    h: *mut SiftSrcHistC,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_unit_hist(
                unit,
                col,
                def,
                mcxt,
                col_of_leaf,
                leaf_of_col,
                need,
                hdict,
                h,
                &mut o,
                eb,
            )
        })
    };
    o
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_unit_rollup(
    unit: *const SiftColUnitC,
    list: c_int,
    mcxt: *mut HostMemCtx,
    col_of_leaf: *const c_int,
    leaf_of_col: *const c_int,
    need: *const SiftSrcRollupNeedC,
    rdict: *mut SiftSrcDictC,
    r: *mut SiftSrcRollupC,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_unit_rollup(
                unit,
                list,
                mcxt,
                col_of_leaf,
                leaf_of_col,
                need,
                rdict,
                r,
                &mut o,
                eb,
            )
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_unit_presence(
    unit: *const SiftColUnitC,
    col: c_int,
    mcxt: *mut HostMemCtx,
    p: *mut SiftSrcPresenceC,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_unit_presence(unit, col, mcxt, p, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_seg_hist(
    unit: *const SiftColUnitC,
    col: c_int,
    leaf_of_col: *const c_int,
    h: *mut SiftSrcHistC,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_seg_hist(unit, col, leaf_of_col, h, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_src_def_leaf(
    cols: *const SiftColDef,
    i: c_int,
    desc: *const c_void,
    l: *mut SiftSrcLeafC,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_src_def_leaf(cols, i, desc, l, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_idx_scope_stats(
    index: *mut c_void,
    st: *mut SiftSrcStatsC,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_idx_scope_stats(index, st, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn scan_view_load(
    s: *mut c_void,
    h: *mut c_void,
    v: *const c_void,
    k: *const SiftKeyRangeC,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_scan_view_load(s, h, v, k, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn col_dv_open(s: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_dv_open(s, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_wbuf_lookup(
    s: *mut c_void,
    p: *const SiftColPredC,
    mcxt: *mut HostMemCtx,
    n: *mut u32,
) -> *mut CItemPointerData {
    let mut o = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_wbuf_lookup(s, p, mcxt, n, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_columns(
    i: *mut c_void,
    kn: *const c_char,
    k: *mut c_int,
    a: *mut c_int,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_scope_columns(i, kn, k, a, eb)) };
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_groups(
    h: *mut c_void,
    i: *mut c_void,
    ord: c_int,
    km: *mut c_void,
    sn: *mut c_void,
    k: *const i64,
    nk: u32,
    n: *mut u32,
) -> *mut i64 {
    let mut o = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_scope_groups(h, i, ord, km, sn, k, nk, n, &mut o, eb)
        })
    };
    o
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_members(
    h: *mut c_void,
    i: *mut c_void,
    kn: *const c_char,
    km: *mut c_void,
    sn: *mut c_void,
    k: *const i64,
    nk: c_int,
    n: *mut u32,
) -> *mut i64 {
    let mut o = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_scope_members(h, i, kn, km, sn, k, nk, n, &mut o, eb)
        })
    };
    o
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_pairs(
    h: *mut c_void,
    i: *mut c_void,
    kn: *const c_char,
    km: *mut c_void,
    sn: *mut c_void,
    k: *const i64,
    nk: c_int,
    n: *mut u32,
) -> *mut CSiftScopePair {
    let mut o = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_scope_key_pairs(h, i, kn, km, sn, k, nk, n, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn segments_pin(s: *mut c_void, f: u32) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_segments_pin(s, f, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn col_hf_open(s: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_hf_open(s, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unit_pages_allvisible(cu: *mut ColUnitC) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_unit_pages_allvisible(cu, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_exact(u: *const SiftColUnitC) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_unit_allvisible(u, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_read(
    u: *const SiftColUnitC,
    c: c_int,
    s: *const SiftColSelC,
    v: *mut SiftColVecC,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_read(u, c, s, v, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_dict_match(
    u: *const SiftColUnitC,
    c: c_int,
    op: c_int,
    v: *const SiftColValueC,
    lut: *mut u64,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_unit_dict_match(u, c, op, v, lut, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_filter_inline_text(
    u: *const SiftColUnitC,
    c: c_int,
    op: c_int,
    v: *const SiftColValueC,
    neg: bool,
    bits: *mut u64,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_unit_filter_inline_text(u, c, op, v, neg, bits, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_read_text(
    u: *const SiftColUnitC,
    c: c_int,
    s: *const SiftColSelC,
    v: *mut SiftColVecC,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_read_text(u, c, s, v, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_windowed(u: *const SiftColUnitC, c: c_int) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_leaf_windowed(u, c, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_read_rows(
    u: *const SiftColUnitC,
    c: c_int,
    lo: u32,
    m: u32,
    v: *mut SiftColVecC,
    cx: *mut HostMemCtx,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_read_rows(u, c, lo, m, v, cx, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_lane_n(u: *const SiftColUnitC, c: c_int) -> u32 {
    let mut o = 0u32;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_lane_n(u, c, &mut o, eb)) };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_row_tids(
    u: *const SiftColUnitC,
    o: *const u32,
    n: u32,
    t: *mut CItemPointerData,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_row_tids(u, o, n, t, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_tids(
    u: *const SiftColUnitC,
    s: *const SiftColSelC,
    t: *mut CItemPointerData,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_tids(u, s, t, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_index(u: *const SiftColUnitC) -> *mut c_void {
    let mut o = ptr::null_mut();
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_unit_index(u, &mut o, eb)) };
    o.cast()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_index_find(ix: *const c_void, sb: u32, k: u64) -> u32 {
    let mut o = u32::MAX;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_unit_index_find(ix.cast(), sb, k, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_filter(
    u: *const SiftColUnitC,
    p: *const SiftColPredC,
    n: c_int,
    s: *mut SiftColSelC,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_filter(u, p, n, s, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_filter_points(
    u: *const SiftColUnitC,
    p: *const SiftColPredC,
    n: c_int,
    s: *mut SiftColSelC,
    used: *mut bool,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_filter_points(u, p, n, s, used, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_filter_group(
    u: *const SiftColUnitC,
    gp: *const SiftColGroupPredC,
    s: *mut SiftColSelC,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_filter_group(u, gp, s, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_vet(u: *const SiftColUnitC, s: *mut SiftColSelC) -> bool {
    let mut o = false;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_vet(u, s, &mut o, eb)) };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_check_access(h: *mut c_void, f: u32) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_check_access(h, f, eb)) };
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_open_table(
    rel: *mut c_void,
    sc: *const SiftColSchema,
    d: *mut c_void,
    l: *const *const SiftColSchema,
    v: *const SiftColVisibilityC,
    hs: u32,
    mc: *mut HostMemCtx,
) -> *mut c_void {
    let mut o = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_open_table(rel, sc, d, l, v, hs, mc, &mut o, eb)
        })
    };
    o
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_open(
    h: *mut c_void,
    i: *mut c_void,
    sn: *mut c_void,
    mc: *mut HostMemCtx,
    f: u32,
    v: *const c_void,
    k: *const SiftKeyRangeC,
) -> *mut c_void {
    let mut o = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_open(h, i, sn, mc, f, v, k, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_close(s: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_close(s, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_current(s: *mut c_void) -> bool {
    let mut o = false;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_current(s, &mut o, eb)) };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rescan(s: *mut c_void) -> bool {
    let mut o = false;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_rescan(s, &mut o, eb)) };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_add_batches(
    s: *mut c_void,
    b: *const *mut SiftColBatchC,
    n: c_int,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_add_batches(s, b, n, eb)) };
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_begin_zones(
    s: *mut c_void,
    p: *const SiftColPredC,
    np: c_int,
    z: *const SiftColPruneC,
    nz: c_int,
    lo: u32,
    hi: u32,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_begin_zones(s, p, np, z, nz, lo, hi, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_begin(
    s: *mut c_void,
    p: *const SiftColPredC,
    np: c_int,
    lo: u32,
    hi: u32,
) {
    unsafe { sift_col_begin_zones(s, p, np, ptr::null(), 0, lo, hi) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_next(s: *mut c_void, u: *mut SiftColUnitC) -> bool {
    let mut o = false;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_next(s, u, &mut o, eb)) };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_sel_all(u: *const SiftColUnitC, sel: *mut SiftColSelC) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_sel_all(u, sel, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_source_range(
    base: *mut c_void,
    range: *const SiftF1RangeC,
    cube: *const c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_source_range(base, range, cube, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_member_value_leaf(
    lay: *const SiftSrcLayoutC,
    att: c_int,
    path: *const c_void,
) -> c_int {
    let mut o = -1 as c_int;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_member_value_leaf(lay, att, path, &mut o, eb)
        })
    };
    o
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_member_doc(
    m: *const SiftF1MemberC,
    doc: usize,
    cx: *mut HostMemCtx,
    data: *mut c_void,
    n: u32,
    raises: *mut u64,
    has_raises: *mut bool,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_member_doc(m, doc, cx, data, n, raises, has_raises, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_member_raise(
    m: *const SiftF1MemberC,
    doc: usize,
    cx: *mut HostMemCtx,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_member_raise(m, doc, cx, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_par_plan(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut SiftParPlanC,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_par_plan(heap, index, snap, cx, out, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_key_scan(
    index: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    spec: *const c_void,
) -> SiftF1ScanC {
    let mut r: SiftF1ScanC = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_key_scan(index, keys, nkeys, spec, &mut r, eb)
        })
    };
    r
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_star_prunes(
    index: *mut c_void,
    star: *const c_void,
    scan: *mut SiftF1ScanC,
) {
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_star_prunes(index, star, scan, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_att_typid(lay: *const SiftSrcLayoutC, att: c_int) -> u32 {
    let mut o = 0u32;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_att_typid(lay, att, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_fetch(
    base: *mut c_void,
    tag: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut usize,
    isnull: *mut bool,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_src_fetch(base, tag, attnos, n, values, isnull, &mut o, eb)
        })
    };
    o
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_open_reader(
    s: *mut c_void,
    range: *const SiftF1RangeC,
) -> *mut c_void {
    let mut o = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_open_reader(s, range, &mut o, eb)
        })
    };
    o
}
