use crate::admin::{
    CSiftIxScan, sift_rs_ix_att_pos, sift_rs_ixscan_init, sift_rs_ixscan_next, sift_rs_ixscan_next_slot,
    sift_rs_ixscan_rescan,
};
pub use crate::am::connection_api::{col_track_entry_try, sift_col_track_ctid};
pub use crate::am::index_api::{sift_col_am_oid, sift_col_is_index, sift_col_is_index_oid};
pub(super) use crate::am::index_options::SIFT_KLL_COLUMNS_PER_PART;
use crate::am::relation_access::{attribute_info, cm_rel_info, option_text};

use crate::host::table::{
    sift_rs_col_amoptions, sift_rs_col_drain_writers, sift_rs_col_flush_held, sift_rs_col_key_cut_strip,
    sift_rs_col_ops_of_major, sift_rs_col_option_error, sift_rs_col_route_ambeginscan, sift_rs_col_route_ambuild,
    sift_rs_col_route_ambuildempty, sift_rs_col_route_ambuildphasename, sift_rs_col_route_ambulkdelete,
    sift_rs_col_route_amcanreturn, sift_rs_col_route_aminsert, sift_rs_col_route_amvacuumcleanup,
    sift_rs_col_validate_opt, sift_rs_col_warn_f2_build_relopts, sift_rs_col_warn_f2_deprecated_relopts,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftColFormatOps;
use sift_abi::pg::JSONBOID;
use sift_col_am::am_orch::{key_cut_is_auto, key_order_is_auto, key_order_is_auto_pending, paths_is_unresolved};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::sys::pg::ScanKeyData;
macro_rules! col_route_tramp {
    (out $($name:ident($($arg:ident: $ty:ty),* $(,)?) [rel = $rel:expr] -> ($ret:ty, $def:expr) => |$out:ident| $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub(super) unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller passes valid PG index AM handles.
                unsafe { sift_pg_base::pg::frame::pg_result_out($rel, $def, |$out| $body) }
            }
        )*
    };
}

col_route_tramp! { out
    route_ambuild(heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, info: *mut sift_abi::PgIndexInfo) [rel = index] -> (*mut c_void, ptr::null_mut()) => |out| sift_rs_col_route_ambuild(&*heap, &*index, info.cast(), out);
    route_aminsert(index: *mut sift_abi::HostRel, v: *mut c_void, n: *mut bool, tid: *mut c_void, heap: *mut sift_abi::HostRel, u: c_int, ch: bool, ii: *mut sift_abi::PgIndexInfo) [rel = index] -> (bool, false) => |out| sift_rs_col_route_aminsert(&*index, v, n, tid, &*heap, u, ch, ii.cast(), out);
    route_ambulkdelete(info: *mut sift_pg_base::sys::pg::IndexVacuumInfo, s: *mut sift_pg_base::sys::pg::IndexBulkDeleteResult, cb: *mut c_void, cs: *mut c_void) [rel = (*(info.cast::<*mut c_void>())).cast()] -> (*mut c_void, ptr::null_mut()) => |out| sift_rs_col_route_ambulkdelete(&*((*(info.cast::<*mut c_void>())).cast()), info.cast(), s.cast(), cb, cs, out);
    route_amvacuumcleanup(info: *mut sift_pg_base::sys::pg::IndexVacuumInfo, s: *mut sift_pg_base::sys::pg::IndexBulkDeleteResult) [rel = (*(info.cast::<*mut c_void>())).cast()] -> (*mut c_void, ptr::null_mut()) => |out| sift_rs_col_route_amvacuumcleanup(&*((*(info.cast::<*mut c_void>())).cast()), info.cast(), s.cast(), out);
    route_ambeginscan(index: *mut sift_abi::HostRel, nk: c_int, no: c_int) [rel = index] -> (*mut c_void, ptr::null_mut()) => |out| sift_rs_col_route_ambeginscan(&*index, nk, no, out);
    route_amcanreturn(index: *mut sift_abi::HostRel, attno: c_int) [rel = index] -> (bool, false) => |out| sift_rs_col_route_amcanreturn(&*index, attno, out);
}
pub(super) extern "C" fn route_ambuildempty(index: Option<&sift_abi::HostRel>) {
    let Some(index) = index else { return };
    // SAFETY: caller passes valid index relation.
    unsafe { sift_pg_base::pg::frame::pg_result(index.as_ptr(), || sift_rs_col_route_ambuildempty(index)) };
}
pub(super) extern "C" fn route_ambuildphasename(phase: i64) -> *mut c_char {
    // SAFETY: returns phase name string for build phase `phase`.
    unsafe { pg_global::result_out(ptr::null_mut(), |out| sift_rs_col_route_ambuildphasename(phase, out)) }
}
pub(super) extern "C" fn col_amvalidate(_opclassoid: u32) -> bool {
    true
}
unsafe extern "C" fn validate_option<const ID: c_int>(v: *const c_char) {
    unsafe { pg_global::result(|| sift_rs_col_validate_opt(ID, v)) };
}
pub unsafe extern "C" fn sift_col_validate_compression(v: *const c_char) {
    unsafe { validate_option::<1>(v) };
}
macro_rules! col_opt_str {
    ($name:ident, $id:expr, $def:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(index: Option<&sift_abi::HostRel>) -> *const c_char {
            let Some(index) = index else { return $def };
            let (p, _) = unsafe { option_text(index, $id) };
            p.map_or($def, core::ffi::CStr::as_ptr)
        }
    };
}
macro_rules! col_opt_str_raw {
    ($name:ident, $id:expr, $def:expr) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(index: *mut sift_abi::HostRel) -> *const c_char {
            let (p, _) = unsafe { option_text(&*index, $id) };
            p.map_or($def, core::ffi::CStr::as_ptr)
        }
    };
}
col_opt_str_raw!(sift_col_options_paths_raw, 0, c"".as_ptr());
col_opt_str!(sift_col_options_buckets, 3, c"".as_ptr());
col_opt_str_raw!(sift_col_options_key_columns, 4, ptr::null());
col_opt_str!(sift_col_options_count_columns, 5, c"".as_ptr());
col_opt_str_raw!(sift_col_options_point_tid_columns, 6, c"".as_ptr());
col_opt_str_raw!(sift_col_options_key_order, 7, c"".as_ptr());
col_opt_str!(sift_col_options_connect, 8, c"".as_ptr());
col_opt_str!(sift_col_options_scope, 9, c"".as_ptr());
col_opt_str!(sift_col_options_time_slice, 10, c"".as_ptr());
col_opt_str!(sift_col_options_order_layout, 13, c"".as_ptr());
col_opt_str!(sift_col_options_hll_columns, 14, c"".as_ptr());
col_opt_str!(sift_col_options_sketches, 15, c"".as_ptr());
col_opt_str!(sift_col_options_skip_index, 16, c"".as_ptr());
col_opt_str!(sift_col_options_rollup_leaves, 18, c"".as_ptr());
col_opt_str_raw!(sift_col_options_rollup_columns, 19, c"".as_ptr());
col_opt_str!(sift_col_options_calendar_columns, 20, c"".as_ptr());
col_opt_str_raw!(sift_col_options_row_key, 21, c"auto".as_ptr());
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
pub extern "C" fn am_col_amoptions(ro: usize, validate: bool) -> *mut c_void {
    unsafe { pg_global::result_out(ptr::null_mut(), |out| sift_rs_col_amoptions(ro, validate, out)) }
}
const COL_AM_FNS: [*const c_void; 11] = [
    route_ambuild as *const _,
    route_ambuildempty as *const _,
    route_aminsert as *const _,
    route_ambulkdelete as *const _,
    route_amvacuumcleanup as *const _,
    super::index_maintenance::route_amcostestimate as *const _,
    am_col_amoptions as *const _,
    route_ambuildphasename as *const _,
    col_amvalidate as *const _,
    route_ambeginscan as *const _,
    route_amcanreturn as *const _,
];
pub unsafe extern "C" fn sift_rs_col_am_fns(fns: *mut *mut c_void) {
    unsafe { fns.cast::<*const c_void>().copy_from_nonoverlapping(COL_AM_FNS.as_ptr(), COL_AM_FNS.len()) };
}
pub extern "C" fn sift_rs_col_opt_validator_fn(id: c_int) -> *const c_void {
    const TABLE: [*const c_void; 25] = [
        sift_col_validate_compression as *const _,
        validate_option::<2> as *const _,
        validate_option::<3> as *const _,
        validate_option::<4> as *const _,
        validate_option::<5> as *const _,
        validate_option::<6> as *const _,
        validate_option::<7> as *const _,
        validate_option::<8> as *const _,
        validate_option::<9> as *const _,
        validate_option::<10> as *const _,
        validate_option::<11> as *const _,
        validate_option::<12> as *const _,
        validate_option::<13> as *const _,
        validate_option::<14> as *const _,
        validate_option::<15> as *const _,
        validate_option::<16> as *const _,
        validate_option::<17> as *const _,
        validate_option::<18> as *const _,
        validate_option::<19> as *const _,
        validate_option::<20> as *const _,
        validate_option::<21> as *const _,
        validate_option::<22> as *const _,
        validate_option::<23> as *const _,
        validate_option::<24> as *const _,
        validate_option::<25> as *const _,
    ];
    TABLE.get(id.wrapping_sub(1) as usize).copied().unwrap_or(ptr::null())
}
pub unsafe extern "C" fn sift_col_options_order_array_group(index: *mut sift_abi::HostRel) -> *const c_char {
    unsafe {
        option_text(&*index, 11)
            .0
            .filter(|p| !p.is_empty())
            .or_else(|| option_text(&*index, 25).0)
            .unwrap_or(c"")
            .as_ptr()
    }
}
pub unsafe extern "C" fn sift_col_options_order_array_columns(index: *mut sift_abi::HostRel) -> *const c_char {
    unsafe {
        option_text(&*index, 12).0.or_else(|| option_text(&*index, 24).0).map_or(ptr::null(), core::ffi::CStr::as_ptr)
    }
}
pub unsafe extern "C" fn sift_col_options_key_order_auto(index: *mut sift_abi::HostRel) -> bool {
    unsafe { key_order_is_auto(option_text(&*index, 7).0.and_then(|p| p.to_str().ok()).unwrap_or("")) }
}
pub unsafe extern "C" fn sift_col_key_order_auto_pending(index: *mut sift_abi::HostRel) -> bool {
    unsafe { key_order_is_auto_pending(option_text(&*index, 7).0.and_then(|p| p.to_str().ok()).unwrap_or("")) }
}
pub unsafe extern "C" fn sift_col_is_scope_journal(index: *mut sift_abi::HostRel) -> bool {
    unsafe {
        let rk = option_text(&*index, 21).0.unwrap_or(c"auto");
        let cn = option_text(&*index, 8).0.unwrap_or(c"");
        sift_col_am::am_orch::is_scope_journal_opts(rk.to_str().unwrap_or(""), cn.to_str().unwrap_or(""))
    }
}
pub unsafe extern "C" fn sift_col_options_key_cut(index: *mut sift_abi::HostRel) -> *const c_char {
    unsafe {
        let v = option_text(&*index, 22).0.or_else(|| option_text(&*index, 26).0).unwrap_or(c"");
        sift_rs_col_key_cut_strip(v).as_ptr()
    }
}
pub extern "C" fn sift_col_options_key_cut_auto(index: Option<&sift_abi::HostRel>) -> bool {
    let Some(index) = index else { return false };
    unsafe {
        let (kc_p, kc_off) = option_text(index, 22);
        let (_, kk_off) = option_text(index, 26);
        key_cut_is_auto(kc_off as i32, kk_off as i32, kc_p.map(|p| p.to_str().unwrap_or("")))
    }
}
pub fn sift_col_paths_unresolved(index: &sift_abi::HostRel) -> bool {
    paths_is_unresolved(option_text(index, 0).0.and_then(|p| p.to_str().ok()).unwrap_or(""))
}
pub unsafe extern "C" fn sift_col_paths_redecide(index: *mut sift_abi::HostRel) -> bool {
    unsafe {
        if !sift_col_paths_unresolved(&*index) {
            return false;
        }
        let info = cm_rel_info(index);
        for i in 1..=info.natts {
            let aq = attribute_info(info.desc, i);
            if aq.type_oid == JSONBOID {
                return true;
            }
        }
        false
    }
}
pub unsafe extern "C" fn sift_col_ops_of_major(major: u16) -> *const SiftColFormatOps {
    unsafe {
        pg_global::call_out(ptr::null(), |out, eb| sift_rs_col_ops_of_major(major, core::ptr::from_mut(out).cast(), eb))
    }
}
pub extern "C" fn sift_col_flush_held() {
    unsafe { pg_global::result(|| sift_rs_col_flush_held()) };
}
pub unsafe extern "C" fn sift_col_drain_writers(relid: u32, mode: c_int) {
    unsafe { pg_global::call(|eb| sift_rs_col_drain_writers(relid, mode, eb)) };
}
pub extern "C" fn sift_ix_att_pos(ix: Option<&sift_abi::HostRel>, att: i16) -> c_int {
    let Some(ix) = ix else { return 0 };
    unsafe {
        pg_result_out(ix.as_ptr(), 0, |out| {
            *out = sift_rs_ix_att_pos(ix, att)?;
            Ok(())
        })
    }
}
pub fn sift_ixscan_init(
    rel: &sift_abi::HostRel,
    ix: &sift_abi::HostRel,
    snap: &sift_abi::HostSnap,
    nkeys: c_int,
    atts: Option<&[i16]>,
) -> CSiftIxScan {
    unsafe { sift_pg_base::pg::entry::run(ix.as_ptr(), || Ok(sift_rs_ixscan_init(rel, ix, snap, nkeys, atts)?)) }
}
pub unsafe extern "C" fn sift_ixscan_init2(
    s: *mut CSiftIxScan,
    rel: *mut sift_abi::HostRel,
    ix: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    nkeys: c_int,
    a: i16,
    b: i16,
) {
    let atts = [a, b];
    unsafe { s.write(sift_ixscan_init(&*rel, &*ix, &*snap, nkeys, Some(&atts))) };
}
pub unsafe extern "C" fn sift_ixscan_rescan(s: *mut CSiftIxScan, keys: *mut ScanKeyData) {
    let ix = unsafe { (*s).ix };
    unsafe {
        let keys = opt_slice_mut(keys, (*s).nkeys as usize);
        pg_result(ix, || sift_rs_ixscan_rescan(&mut *s, keys))
    };
}
pub extern "C" fn sift_ixscan_next_slot(s: Option<&mut CSiftIxScan>) -> *mut sift_abi::HostSlot {
    let Some(s) = s else { return ptr::null_mut() };
    unsafe {
        let ix = s.ix;
        pg_result_out(ix, ptr::null_mut(), |out| {
            *out = sift_rs_ixscan_next_slot(s)?.map_or(ptr::null_mut(), sift_abi::HostSlot::as_ptr);
            Ok(())
        })
    }
}
pub extern "C" fn sift_ixscan_next(
    s: Option<&mut CSiftIxScan>,
    a: Option<&mut usize>,
    na: Option<&mut bool>,
    b: Option<&mut usize>,
    nb: Option<&mut bool>,
) -> bool {
    let (Some(s), Some(a), Some(na), Some(b), Some(nb)) = (s, a, na, b, nb) else {
        return false;
    };
    unsafe {
        let ix = s.ix;
        pg_result_out(ix, false, |out| {
            if let Some([left, right]) = sift_rs_ixscan_next(s)? {
                (*a, *na) = left;
                (*b, *nb) = right;
                *out = true;
            }
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_option_error(opt: *const c_char, val: *const c_char, why: *const c_char) -> ! {
    let mut eb = sift_abi::SiftErrBuf::default();
    unsafe {
        let st = sift_rs_col_option_error(opt, val, why, &mut eb);
        sift_pg_base::pg::externs::sift_pg_raise_status(ptr::null_mut(), st, &eb)
    }
}
pub extern "C" fn sift_col_warn_f2_deprecated_relopts(idx: Option<&sift_abi::HostRel>, before: usize) {
    let Some(idx) = idx else { return };
    unsafe { sift_pg_base::pg::frame::pg_result(idx.as_ptr(), || sift_rs_col_warn_f2_deprecated_relopts(idx, before)) };
}
pub unsafe extern "C" fn sift_col_warn_f2_build_relopts(h: *mut sift_abi::HostRel, idx: *mut sift_abi::HostRel) {
    unsafe { sift_pg_base::pg::frame::pg_result(idx, || sift_rs_col_warn_f2_build_relopts(&*h, &*idx)) };
}
