//! C-caller trampolines, AM callbacks, reloption validators, and option accessors
//! replacing `col_admin.c`, `col_am_ext.c`, `col_am_meta.c`, and `col_am_pg.c`.

use crate::am::relation_access::attribute_info;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;

use crate::admin::{
    CSiftIxScan, sift_rs_ix_att_pos, sift_rs_ixscan_init, sift_rs_ixscan_next,
    sift_rs_ixscan_next_slot, sift_rs_ixscan_rescan,
};
use crate::am::relation_access::{cm_opt_str_raw, cm_rel_info};
use crate::host::agg::{
    sift_rs_col_is_scope_journal, sift_rs_col_key_cut_auto, sift_rs_col_key_order_auto,
    sift_rs_col_key_order_auto_pending, sift_rs_col_paths_unresolved,
};
use crate::host::table::{
    sift_rs_col_amoptions, sift_rs_col_drain_writers, sift_rs_col_flush_held,
    sift_rs_col_key_cut_strip, sift_rs_col_ops_of_major, sift_rs_col_option_error,
    sift_rs_col_route_ambeginscan, sift_rs_col_route_ambuild, sift_rs_col_route_ambuildempty,
    sift_rs_col_route_ambuildphasename, sift_rs_col_route_ambulkdelete,
    sift_rs_col_route_amcanreturn, sift_rs_col_route_amcostestimate, sift_rs_col_route_aminsert,
    sift_rs_col_route_amvacuumcleanup, sift_rs_col_validate_opt, sift_rs_col_warn_f2_build_relopts,
    sift_rs_col_warn_f2_deprecated_relopts,
};
use crate::{pg_rs_call, pg_rs_call_out};
use sift_abi::pg::JSONBOID;

pub use crate::am::connection_api::{col_track_entry_try, sift_col_track_ctid};
pub use crate::am::index_api::{
    sift_col_am_oid, sift_col_is_index, sift_col_is_index_oid, sift_col_rekey,
};

pub(super) use crate::am::index_options::SIFT_KLL_COLUMNS_PER_PART;

// ---- AM callbacks + table ----

pub(super) unsafe extern "C" fn route_ambuild(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    info: *mut c_void,
) -> *mut c_void {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, ptr::null_mut(), |out| {
            sift_rs_col_route_ambuild(heap, index, info, out)
        })
    }
}
pub(super) unsafe extern "C" fn route_ambuildempty(index: *mut sift_abi::HostRel) {
    unsafe { sift_pg_base::pg::frame::pg_result(index, || sift_rs_col_route_ambuildempty(index)) };
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn route_aminsert(
    index: *mut sift_abi::HostRel,
    v: *mut c_void,
    n: *mut bool,
    tid: *mut c_void,
    heap: *mut sift_abi::HostRel,
    u: c_int,
    ch: bool,
    ii: *mut c_void,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, false, |out| {
            sift_rs_col_route_aminsert(index, v, n, tid, heap, u, ch, ii, out)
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
        sift_pg_base::pg::frame::pg_result_out(idx.cast(), ptr::null_mut(), |out| {
            sift_rs_col_route_ambulkdelete(idx.cast(), info, s, cb, cs, out)
        })
    }
}
pub(super) unsafe extern "C" fn route_amvacuumcleanup(
    info: *mut c_void,
    s: *mut c_void,
) -> *mut c_void {
    let idx = unsafe { *(info.cast::<*mut c_void>()) };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(idx.cast(), ptr::null_mut(), |out| {
            sift_rs_col_route_amvacuumcleanup(idx.cast(), info, s, out)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn route_amcostestimate(
    root: *mut sift_abi::HostPlannerInfo,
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
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |out| {
            sift_rs_col_route_ambuildphasename(phase, out)
        })
    }
}
pub(super) unsafe extern "C" fn col_amvalidate(_opclassoid: u32) -> bool {
    true
}
pub(super) unsafe extern "C" fn route_ambeginscan(
    index: *mut sift_abi::HostRel,
    nk: c_int,
    no: c_int,
) -> *mut c_void {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, ptr::null_mut(), |out| {
            sift_rs_col_route_ambeginscan(index, nk, no, out)
        })
    }
}
pub(super) unsafe extern "C" fn route_amcanreturn(
    index: *mut sift_abi::HostRel,
    attno: c_int,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, false, |out| {
            sift_rs_col_route_amcanreturn(index, attno, out)
        })
    }
}

// ---- Reloption string validators ----

unsafe extern "C" fn validate_option<const ID: c_int>(v: *const c_char) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_col_validate_opt(ID, v))
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_validate_compression(v: *const c_char) {
    unsafe { validate_option::<1>(v) };
}

// ---- Reloption string accessors ----

macro_rules! col_opt_str {
    ($name:ident, $id:expr, $def:expr) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(index: *mut sift_abi::HostRel) -> *const c_char {
            let (p, _) = unsafe { cm_opt_str_raw(index, $id) };
            if p.is_null() { $def } else { p }
        }
    };
}
col_opt_str!(sift_col_options_paths_raw, 0, c"".as_ptr());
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
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |out| {
            sift_rs_col_amoptions(ro, validate, out)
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
        2 => validate_option::<2> as *const c_void,
        3 => validate_option::<3> as *const c_void,
        4 => validate_option::<4> as *const c_void,
        5 => validate_option::<5> as *const c_void,
        6 => validate_option::<6> as *const c_void,
        7 => validate_option::<7> as *const c_void,
        8 => validate_option::<8> as *const c_void,
        9 => validate_option::<9> as *const c_void,
        10 => validate_option::<10> as *const c_void,
        11 => validate_option::<11> as *const c_void,
        12 => validate_option::<12> as *const c_void,
        13 => validate_option::<13> as *const c_void,
        14 => validate_option::<14> as *const c_void,
        15 => validate_option::<15> as *const c_void,
        16 => validate_option::<16> as *const c_void,
        17 => validate_option::<17> as *const c_void,
        18 => validate_option::<18> as *const c_void,
        19 => validate_option::<19> as *const c_void,
        20 => validate_option::<20> as *const c_void,
        21 => validate_option::<21> as *const c_void,
        22 => validate_option::<22> as *const c_void,
        23 => validate_option::<23> as *const c_void,
        24 => validate_option::<24> as *const c_void,
        25 => validate_option::<25> as *const c_void,
        _ => ptr::null(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_order_array_group(
    index: *mut sift_abi::HostRel,
) -> *const c_char {
    let (p, _) = unsafe { cm_opt_str_raw(index, 11) };
    if !p.is_null() && unsafe { *p } != 0 {
        return p;
    }
    let (ko, _) = unsafe { cm_opt_str_raw(index, 25) };
    if ko.is_null() { c"".as_ptr() } else { ko }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_order_array_columns(
    index: *mut sift_abi::HostRel,
) -> *const c_char {
    let (p, _) = unsafe { cm_opt_str_raw(index, 12) };
    if !p.is_null() {
        return p;
    }
    let (ko, _) = unsafe { cm_opt_str_raw(index, 24) };
    ko
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_key_order_auto(index: *mut sift_abi::HostRel) -> bool {
    unsafe { sift_rs_col_key_order_auto(sift_col_options_key_order(index)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_key_order_auto_pending(index: *mut sift_abi::HostRel) -> bool {
    unsafe { sift_rs_col_key_order_auto_pending(sift_col_options_key_order(index)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_is_scope_journal(index: *mut sift_abi::HostRel) -> bool {
    unsafe {
        sift_rs_col_is_scope_journal(
            sift_col_options_row_key(index),
            sift_col_options_connect(index),
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_options_key_cut(index: *mut sift_abi::HostRel) -> *const c_char {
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
pub unsafe extern "C" fn sift_col_options_key_cut_auto(index: *mut sift_abi::HostRel) -> bool {
    let (kc_p, kc_off) = unsafe { cm_opt_str_raw(index, 22) };
    let (_, kk_off) = unsafe { cm_opt_str_raw(index, 26) };
    unsafe { sift_rs_col_key_cut_auto(kc_off as c_int, kk_off as c_int, kc_p) }
}

pub unsafe fn sift_col_paths_unresolved(index: *mut sift_abi::HostRel) -> bool {
    unsafe { sift_rs_col_paths_unresolved(sift_col_options_paths_raw(index)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_paths_redecide(index: *mut sift_abi::HostRel) -> bool {
    if !unsafe { sift_col_paths_unresolved(index) } {
        return false;
    }
    let info = unsafe { cm_rel_info(index) };
    for i in 1..=info.natts {
        let aq = unsafe { attribute_info(info.desc, i) };
        if aq.type_oid == JSONBOID {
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
pub unsafe extern "C" fn sift_col_flush_held() {
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_col_flush_held()) };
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
    unsafe { pg_result_out(ix.cast(), 0, |out| sift_rs_ix_att_pos(ix, att, out)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ixscan_init(
    s: *mut CSiftIxScan,
    rel: *mut sift_abi::HostRel,
    ix: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    nkeys: c_int,
    atts: *const i16,
    natts: c_int,
) {
    unsafe {
        pg_result(ix.cast(), || {
            sift_rs_ixscan_init(s, rel, ix, snap, nkeys, atts, natts)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ixscan_init2(
    s: *mut CSiftIxScan,
    rel: *mut sift_abi::HostRel,
    ix: *mut c_void,
    snap: *mut sift_abi::HostSnap,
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
    unsafe { pg_result(ix.cast(), || sift_rs_ixscan_rescan(s, keys)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ixscan_next_slot(s: *mut CSiftIxScan) -> *mut sift_abi::HostSlot {
    let ix = unsafe { (*s).ix };
    unsafe {
        pg_result_out(ix.cast(), ptr::null_mut(), |out| {
            sift_rs_ixscan_next_slot(s, out)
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
        pg_result_out(ix.cast(), false, |out| {
            sift_rs_ixscan_next(s, a, na, b, nb, out)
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
pub unsafe extern "C" fn sift_col_warn_f2_deprecated_relopts(
    idx: *mut sift_abi::HostRel,
    before: usize,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(idx, || {
            sift_rs_col_warn_f2_deprecated_relopts(idx, before)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_warn_f2_build_relopts(
    h: *mut c_void,
    idx: *mut sift_abi::HostRel,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(idx, || sift_rs_col_warn_f2_build_relopts(h.cast(), idx))
    };
}
