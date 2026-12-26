//! C-caller trampolines, AM callbacks, reloption validators, and option accessors
//! replacing `col_admin.c`, `col_am_ext.c`, `col_am_meta.c`, and `col_am_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::host::table::sift_rs_col_key_cut_strip;
use crate::pg_prim::CpgCall;
use crate::{
    admin::CSiftIxScan, admin::sift_rs_ix_att_pos, admin::sift_rs_ixscan_init,
    admin::sift_rs_ixscan_next, admin::sift_rs_ixscan_next_slot, admin::sift_rs_ixscan_rescan,
};
use crate::{am::host_a::cm_opt_str_raw, am::host_a::cm_q, am::host_a::cm_rel_info};
use crate::{
    host::agg::sift_rs_col_is_scope_journal, host::agg::sift_rs_col_key_cut_auto,
    host::agg::sift_rs_col_key_order_auto, host::agg::sift_rs_col_key_order_auto_pending,
    host::agg::sift_rs_col_paths_unresolved,
};
use crate::{
    host::table::sift_rs_col_am_return_walk, host::table::sift_rs_col_amoptions,
    host::table::sift_rs_col_option_error, host::table::sift_rs_col_validate_opt,
    host::table::sift_rs_col_warn_f2_build_relopts,
    host::table::sift_rs_col_warn_f2_deprecated_relopts,
};
use crate::{host::table::sift_rs_col_drain_writers, host::table::sift_rs_col_prepare_connect};
use crate::{
    host::table::sift_rs_col_flush_held, host::table::sift_rs_col_ops_for_build,
    host::table::sift_rs_col_ops_of_major, host::table::sift_rs_col_route_ambeginscan,
    host::table::sift_rs_col_route_ambuild, host::table::sift_rs_col_route_ambuildempty,
    host::table::sift_rs_col_route_ambuildphasename, host::table::sift_rs_col_route_ambulkdelete,
    host::table::sift_rs_col_route_amcanreturn, host::table::sift_rs_col_route_amcostestimate,
    host::table::sift_rs_col_route_aminsert, host::table::sift_rs_col_route_amvacuumcleanup,
};
use crate::{pg_rs_call, pg_rs_call_out};
use sift_abi::pg::JSONBOID;

pub use crate::{
    am::tramps_b::sift_col_am_oid, am::tramps_b::sift_col_is_index,
    am::tramps_b::sift_col_is_index_oid, am::tramps_b::sift_col_rekey,
};
pub use crate::{am::tramps_c::col_track_entry_try, am::tramps_c::sift_col_track_ctid};

pub(super) use crate::am::host_b::SIFT_KLL_COLUMNS_PER_PART;

// ---- AM callbacks + table ----

pub(super) unsafe extern "C" fn route_ambuild(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_col_route_ambuild(heap, index, info, out, eb)
        })
    }
}
pub(super) unsafe extern "C" fn route_ambuildempty(index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_col_route_ambuildempty(index, eb)) };
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn route_aminsert(
    index: *mut c_void,
    v: *mut c_void,
    n: *mut bool,
    tid: *mut c_void,
    heap: *mut c_void,
    u: c_int,
    ch: bool,
    ii: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_col_route_aminsert(index, v, n, tid, heap, u, ch, ii, out, eb)
        })
    }
}
pub(super) unsafe extern "C" fn route_ambulkdelete(
    info: *mut c_void,
    s: *mut c_void,
    cb: *mut c_void,
    cs: *mut c_void,
) -> *mut c_void {
    let idx = unsafe { *(info.cast::<*mut c_void>()) };
    unsafe {
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            sift_rs_col_route_ambulkdelete(idx, info, s, cb, cs, out, eb)
        })
    }
}
pub(super) unsafe extern "C" fn route_amvacuumcleanup(
    info: *mut c_void,
    s: *mut c_void,
) -> *mut c_void {
    let idx = unsafe { *(info.cast::<*mut c_void>()) };
    unsafe {
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            sift_rs_col_route_amvacuumcleanup(idx, info, s, out, eb)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn route_amcostestimate(
    root: *mut c_void,
    path: *mut c_void,
    lc: f64,
    st: *mut f64,
    tot: *mut f64,
    sel: *mut f64,
    cor: *mut f64,
    pgs: *mut f64,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_route_amcostestimate(root, path, lc, st, tot, sel, cor, pgs, eb)
        });
    }
}
pub(super) unsafe extern "C" fn route_ambuildphasename(phase: i64) -> *mut c_char {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_col_route_ambuildphasename(phase, out, eb)
        })
    }
}
pub(super) unsafe extern "C" fn col_amvalidate(_opclassoid: u32) -> bool {
    true
}
pub(super) unsafe extern "C" fn route_ambeginscan(
    index: *mut c_void,
    nk: c_int,
    no: c_int,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_col_route_ambeginscan(index, nk, no, out, eb)
        })
    }
}
pub(super) unsafe extern "C" fn route_amcanreturn(index: *mut c_void, attno: c_int) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_col_route_amcanreturn(index, attno, out, eb)
        })
    }
}

// ---- Reloption string validators ----

macro_rules! col_val_fn {
    ($name:ident, $id:expr) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(v: *const c_char) {
            unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_validate_opt($id, v, eb)) };
        }
    };
}
col_val_fn!(sift_col_validate_compression, 1);
pub(super) unsafe extern "C" fn validate_key_columns(v: *const c_char) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_validate_opt(2, v, eb)) };
}
col_val_fn!(sift_col_validate_preagg, 3);
col_val_fn!(sift_col_validate_rollup, 4);
col_val_fn!(sift_col_validate_rollup_dims, 5);
col_val_fn!(sift_col_validate_rollup_leaves, 6);
col_val_fn!(sift_col_validate_rollup_columns, 7);
col_val_fn!(sift_col_validate_calendar_columns, 8);
col_val_fn!(sift_col_validate_return_columns, 9);
col_val_fn!(sift_col_validate_order_array_group, 10);
col_val_fn!(sift_col_validate_order_layout, 11);
col_val_fn!(sift_col_validate_order_array_columns, 12);
col_val_fn!(sift_col_validate_hll_columns, 13);
col_val_fn!(sift_col_validate_sketches, 14);
pub(super) unsafe extern "C" fn validate_paths(v: *const c_char) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_validate_opt(15, v, eb)) };
}
col_val_fn!(sift_col_validate_time_slice, 16);
col_val_fn!(sift_col_validate_buckets, 17);
col_val_fn!(sift_col_validate_count_columns, 18);
col_val_fn!(sift_col_validate_point_tid_columns, 19);
col_val_fn!(sift_col_validate_track_changes, 20);
col_val_fn!(sift_col_validate_skip_index, 21);
col_val_fn!(sift_col_validate_connect, 22);
col_val_fn!(sift_col_validate_scope, 23);
col_val_fn!(sift_col_validate_projection, 24);
col_val_fn!(sift_col_validate_key_order, 25);

// ---- Reloption string accessors ----

macro_rules! col_opt_str {
    ($name:ident, $id:expr, $def:expr) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(index: *mut c_void) -> *const c_char {
            let (p, _) = unsafe { cm_opt_str_raw(index, $id) };
            if p.is_null() { $def } else { p }
        }
    };
}
col_opt_str!(sift_col_options_paths_raw, 0, c"".as_ptr());
col_opt_str!(sift_col_options_compression, 1, c"".as_ptr());
col_opt_str!(sift_col_options_buckets, 3, c"".as_ptr());
col_opt_str!(sift_col_options_key_columns, 4, ptr::null());
col_opt_str!(sift_col_options_count_columns, 5, c"".as_ptr());
col_opt_str!(sift_col_options_point_tid_columns, 6, c"".as_ptr());
col_opt_str!(sift_col_options_key_order, 7, c"".as_ptr());
col_opt_str!(sift_col_options_connect, 8, c"".as_ptr());
col_opt_str!(sift_col_options_scope, 9, c"".as_ptr());
col_opt_str!(sift_col_options_time_slice, 10, c"".as_ptr());
col_opt_str!(sift_col_options_order_layout, 13, c"".as_ptr());
col_opt_str!(sift_col_options_hll_columns, 14, c"".as_ptr());
col_opt_str!(sift_col_options_sketches, 15, c"".as_ptr());
col_opt_str!(sift_col_options_skip_index, 16, c"".as_ptr());
col_opt_str!(sift_col_options_return_columns, 17, c"".as_ptr());
col_opt_str!(sift_col_options_rollup_leaves, 18, c"".as_ptr());
col_opt_str!(sift_col_options_rollup_columns, 19, c"".as_ptr());
col_opt_str!(sift_col_options_calendar_columns, 20, c"".as_ptr());
col_opt_str!(sift_col_options_row_key, 21, c"auto".as_ptr());

#[repr(C)]
#[derive(Debug)]
pub struct CChainRootsPrefix {
    pub(super) rel: u32,
    pub(super) relnumber: u32,
    pub(super) blk: u32,
    pub(super) cid: u32,
    pub(super) roots_read: bool,
    pub(super) _pad: u8,
    pub(super) roots: [u16; 1],
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn am_col_amoptions(ro: usize, validate: bool) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_col_amoptions(ro, validate, out, eb)
        })
    }
}

const COL_AM_FNS: [*const c_void; 11] = [
    route_ambuild as *const c_void,
    route_ambuildempty as *const c_void,
    route_aminsert as *const c_void,
    route_ambulkdelete as *const c_void,
    route_amvacuumcleanup as *const c_void,
    route_amcostestimate as *const c_void,
    am_col_amoptions as *const c_void,
    route_ambuildphasename as *const c_void,
    col_amvalidate as *const c_void,
    route_ambeginscan as *const c_void,
    route_amcanreturn as *const c_void,
];

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_am_fns(fns: *mut *mut c_void) {
    unsafe { crate::common::write_fn_table(fns, &COL_AM_FNS) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_opt_validator_fn(id: c_int) -> *const c_void {
    match id {
        1 => sift_col_validate_compression as *const c_void,
        2 => validate_key_columns as *const c_void,
        3 => sift_col_validate_preagg as *const c_void,
        4 => sift_col_validate_rollup as *const c_void,
        5 => sift_col_validate_rollup_dims as *const c_void,
        6 => sift_col_validate_rollup_leaves as *const c_void,
        7 => sift_col_validate_rollup_columns as *const c_void,
        8 => sift_col_validate_calendar_columns as *const c_void,
        9 => sift_col_validate_return_columns as *const c_void,
        10 => sift_col_validate_order_array_group as *const c_void,
        11 => sift_col_validate_order_layout as *const c_void,
        12 => sift_col_validate_order_array_columns as *const c_void,
        13 => sift_col_validate_hll_columns as *const c_void,
        14 => sift_col_validate_sketches as *const c_void,
        15 => validate_paths as *const c_void,
        16 => sift_col_validate_time_slice as *const c_void,
        17 => sift_col_validate_buckets as *const c_void,
        18 => sift_col_validate_count_columns as *const c_void,
        19 => sift_col_validate_point_tid_columns as *const c_void,
        20 => sift_col_validate_track_changes as *const c_void,
        21 => sift_col_validate_skip_index as *const c_void,
        22 => sift_col_validate_connect as *const c_void,
        23 => sift_col_validate_scope as *const c_void,
        24 => sift_col_validate_projection as *const c_void,
        25 => sift_col_validate_key_order as *const c_void,
        _ => ptr::null(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_order_array_group(index: *mut c_void) -> *const c_char {
    let (p, _) = unsafe { cm_opt_str_raw(index, 11) };
    if !p.is_null() && unsafe { *p } != 0 {
        return p;
    }
    let (ko, _) = unsafe { cm_opt_str_raw(index, 25) };
    if ko.is_null() { c"".as_ptr() } else { ko }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_order_array_columns(index: *mut c_void) -> *const c_char {
    let (p, _) = unsafe { cm_opt_str_raw(index, 12) };
    if !p.is_null() {
        return p;
    }
    let (ko, _) = unsafe { cm_opt_str_raw(index, 24) };
    ko
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_key_order_auto(index: *mut c_void) -> bool {
    unsafe { sift_rs_col_key_order_auto(sift_col_options_key_order(index)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_key_order_auto_pending(index: *mut c_void) -> bool {
    unsafe { sift_rs_col_key_order_auto_pending(sift_col_options_key_order(index)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_is_scope_journal(index: *mut c_void) -> bool {
    unsafe {
        sift_rs_col_is_scope_journal(
            sift_col_options_row_key(index),
            sift_col_options_connect(index),
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_key_cut(index: *mut c_void) -> *const c_char {
    let (kc, _) = unsafe { cm_opt_str_raw(index, 22) };
    let v = if !kc.is_null() {
        kc
    } else {
        let (kk, _) = unsafe { cm_opt_str_raw(index, 26) };
        if !kk.is_null() { kk } else { c"".as_ptr() }
    };
    unsafe { sift_rs_col_key_cut_strip(v) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_key_cut_auto(index: *mut c_void) -> bool {
    let (kc_p, kc_off) = unsafe { cm_opt_str_raw(index, 22) };
    let (_, kk_off) = unsafe { cm_opt_str_raw(index, 26) };
    unsafe { sift_rs_col_key_cut_auto(kc_off as c_int, kk_off as c_int, kc_p) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_paths_unresolved(index: *mut c_void) -> bool {
    unsafe { sift_rs_col_paths_unresolved(sift_col_options_paths_raw(index)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_paths_redecide(index: *mut c_void) -> bool {
    if !unsafe { sift_col_paths_unresolved(index) } {
        return false;
    }
    let info = unsafe { cm_rel_info(index) };
    for i in 1..=info.i[0] {
        let mut aq = CpgCall::default();
        aq.p[0] = info.p[1];
        aq.i[0] = i;
        unsafe { cm_q(20, &mut aq) };
        if aq.u[0] as u32 == JSONBOID {
            return true;
        }
    }
    false
}

// ---- Core rel / ops / meta / admin / pred / conn trampolines ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ops_of_major(major: u16) -> *const c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_col_ops_of_major(major, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ops_for_build() -> *const c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_col_ops_for_build(out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_flush_held() {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_flush_held(eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_prepare_connect(parse: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_prepare_connect(parse, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_drain_writers(relid: u32, mode: c_int) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_drain_writers(relid, mode, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ix_att_pos(ix: *mut c_void, att: i16) -> c_int {
    unsafe { pg_rs_call_out(ix, 0, |out, eb| sift_rs_ix_att_pos(ix, att, out, eb)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ixscan_init(
    s: *mut CSiftIxScan,
    rel: *mut c_void,
    ix: *mut c_void,
    snap: *mut c_void,
    nkeys: c_int,
    atts: *const i16,
    natts: c_int,
) {
    unsafe {
        pg_rs_call(ix, |eb| {
            sift_rs_ixscan_init(s, rel, ix, snap, nkeys, atts, natts, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ixscan_init2(
    s: *mut CSiftIxScan,
    rel: *mut c_void,
    ix: *mut c_void,
    snap: *mut c_void,
    nkeys: c_int,
    a: i16,
    b: i16,
) {
    let atts = [a, b];
    unsafe { sift_ixscan_init(s, rel, ix, snap, nkeys, atts.as_ptr(), 2) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ixscan_rescan(s: *mut CSiftIxScan, keys: *mut c_void) {
    let ix = unsafe { (*s).ix };
    unsafe { pg_rs_call(ix, |eb| sift_rs_ixscan_rescan(s, keys, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ixscan_next_slot(s: *mut CSiftIxScan) -> *mut c_void {
    let ix = unsafe { (*s).ix };
    unsafe {
        pg_rs_call_out(ix, ptr::null_mut(), |out, eb| {
            sift_rs_ixscan_next_slot(s, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ixscan_next(
    s: *mut CSiftIxScan,
    a: *mut usize,
    na: *mut bool,
    b: *mut usize,
    nb: *mut bool,
) -> bool {
    let ix = unsafe { (*s).ix };
    unsafe {
        pg_rs_call_out(ix, false, |out, eb| {
            sift_rs_ixscan_next(s, a, na, b, nb, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn am_return_walk(
    opt: *const c_char,
    r: *mut c_void,
    desc: *mut c_void,
) -> *const c_char {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_col_am_return_walk(opt, r, desc, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_option_error(
    opt: *const c_char,
    val: *const c_char,
    why: *const c_char,
) -> ! {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_option_error(opt, val, why, eb)
        })
    };
    unreachable!()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_warn_f2_deprecated_relopts(idx: *mut c_void, before: usize) {
    unsafe {
        pg_rs_call(idx, |eb| {
            sift_rs_col_warn_f2_deprecated_relopts(idx, before, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_warn_f2_build_relopts(h: *mut c_void, idx: *mut c_void) {
    unsafe { pg_rs_call(idx, |eb| sift_rs_col_warn_f2_build_relopts(h, idx, eb)) };
}
