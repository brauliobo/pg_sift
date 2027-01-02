pub mod access;
pub mod granules;
#[cfg(feature = "testing")]
pub mod testing;
pub mod values;
type Handle = *mut core::ffi::c_void;
type ErrorBuf = *mut sift_abi::SiftErrBuf;
use sift_abi::SiftStatus as Status;

#[cfg(feature = "host-pg")]
macro_rules! safe_leaf_fns {
    () => {};
    ($(#[$m:meta])* pub(crate) fn $name:ident ($($a:ident: $t:ty),* $(,)?) -> $ret:ty => plain $expr:expr; $($rest:tt)*) => {
        $(#[$m])*
        #[inline]
        pub(crate) fn $name($($a: $t),*) -> $ret {
            // SAFETY: caller supplies typed Rust values/references with no raw-pointer preconditions.
            unsafe { $expr }
        }
        safe_leaf_fns!($($rest)*);
    };
    ($(#[$m:meta])* pub(crate) fn $name:ident ($($a:ident: $t:ty),* $(,)?) -> $ret:ty => status $($call:ident)::+($($arg:expr),* $(,)?); $($rest:tt)*) => {
        $(#[$m])*
        #[inline]
        pub(crate) fn $name($($a: $t),*) -> $ret {
            // SAFETY: caller supplies typed Rust values/references; errors are returned via `SiftErrBuf`.
            unsafe { sift_pg_base::host_result!($($call)::+($($arg),*)) }
        }
        safe_leaf_fns!($($rest)*);
    };
    ($(#[$m:meta])* pub(crate) fn $name:ident ($($a:ident: $t:ty),* $(,)?) -> $ret:ty => out($init:expr) |$o:ident, $eb:ident| $expr:expr; $($rest:tt)*) => {
        $(#[$m])*
        #[inline]
        pub(crate) fn $name($($a: $t),*) -> $ret {
            // SAFETY: caller supplies typed Rust values/references; errors are returned via `SiftErrBuf`.
            sift_pg_base::guard::host_out($init, |$o, $eb| unsafe { $expr })
        }
        safe_leaf_fns!($($rest)*);
    };
}

#[cfg(feature = "host-pg")]
pub(crate) mod safe {
    use super::{access, granules, values};
    use crate::host::types::{CColPred, CPartBuf};
    use crate::ks::KsRelation;
    use core::ffi::{CStr, c_int};
    use core::ptr;
    use sift_abi::{HostCallInfo, HostRel, HostSnap, SiftErrBuf, SiftStatus};
    use sift_host::SiftError;
    use sift_pg_core::shred::SiftLikeNeedle;

    safe_leaf_fns! {
        pub(crate) fn am_oid() -> u32 => plain access::sift_cm_am_oid() as u32;
        pub(crate) fn lock_held(oid: u32, mode: c_int) -> bool => plain access::sift_cm_lock_held(oid, mode);
        pub(crate) fn relation_am(oid: u32) -> Result<u64, SiftError> => out(0u64) |o, eb| access::sift_cm_relation_am(u64::from(oid), o, eb);
        pub(crate) fn is_table(rel: &HostRel) -> Result<bool, SiftError> => out(false) |o, eb| access::sift_cm_is_table(rel.as_ptr().cast(), o, eb);
        pub(crate) fn rel_major(rel: &HostRel) -> Result<u64, SiftError> => out(0u64) |o, eb| access::sift_cm_major(rel.as_ptr().cast(), o, eb);
        pub(crate) fn check_acl(relid: u32, maintain: bool) -> Result<(), SiftError> => status access::sift_cm_check_acl(u64::from(relid), maintain);
        pub(crate) fn format_flags(ops: &sift_abi::handles::SiftColFormatOps) -> access::CmFormatFlags => plain access::sift_cm_format_flags(ptr::from_ref(ops).cast_mut().cast());
        pub(crate) fn snapshot(snap: Option<&HostSnap>) -> access::CmSnapshot => plain access::sift_cm_snapshot(snap.map_or(ptr::null_mut(), HostSnap::as_ptr).cast());
        pub(crate) fn trigger_info(fcinfo: &HostCallInfo) -> access::CmTriggerInfo => plain access::sift_cm_trigger_info(fcinfo.as_ptr().cast());
        pub(crate) fn register_swap_xact(on: bool) -> () => plain access::sift_cm_th_register_swap_xact(on);
        pub(crate) fn sql_callback(stored: bool, relid: u32, major: u16, sql_fn: c_int, fcinfo: &HostCallInfo) -> Result<u64, SiftError> => out(0u64) |o, eb| access::sift_cm_sql_callback(stored, u64::from(relid), u64::from(major), i64::from(sql_fn), fcinfo.as_ptr().cast(), o, eb);
        pub(crate) fn names_catalog_exists(name: &CStr) -> Result<bool, SiftError> => out(false) |o, eb| access::sift_cm_names_catalog_exists(name.as_ptr().cast_mut().cast(), o, eb);
        pub(crate) fn names_update_oid_text_text(relid: u32, a: &CStr, b: &CStr, sql: &CStr) -> Result<(), SiftError> => status access::sift_cm_names_update_oid_text_text(u64::from(relid), a.as_ptr().cast_mut().cast(), b.as_ptr().cast_mut().cast(), sql.as_ptr().cast_mut().cast());
        pub(crate) fn names_update_text_oid_text(a: &CStr, relid: u32, b: &CStr, sql: &CStr) -> Result<(), SiftError> => status access::sift_cm_names_update_text_oid_text(a.as_ptr().cast_mut().cast(), u64::from(relid), b.as_ptr().cast_mut().cast(), sql.as_ptr().cast_mut().cast());
        pub(crate) fn names_update_text_text(a: &CStr, b: &CStr, sql: &CStr) -> Result<(), SiftError> => status access::sift_cm_names_update_text_text(a.as_ptr().cast_mut().cast(), b.as_ptr().cast_mut().cast(), sql.as_ptr().cast_mut().cast());
        pub(crate) fn names_rekey(heap: &HostRel, index: &HostRel, bhash: u32, shash: u32) -> Result<(), SiftError> => status access::sift_cm_names_rekey(heap.as_ptr().cast(), index.as_ptr().cast(), u64::from(bhash), u64::from(shash));
        pub(crate) fn resolve_scope_rel(hoid: u32, schema: Option<&CStr>, name: &CStr, lockmode: c_int, missing_ok: bool) -> Result<u64, SiftError> => out(0u64) |o, eb| access::sift_cm_relation_oid(u64::from(hoid), schema.map_or(ptr::null(), CStr::as_ptr), name.as_ptr().cast(), i64::from(lockmode), missing_ok, o, eb);
        pub(crate) fn raise_err_cstr(code: c_int, msg: &CStr, detail: Option<&CStr>, hint: Option<&CStr>) -> Result<(), SiftError> => status crate::host::table::sift_r3_raise_err_try(code, msg.as_ptr(), detail.map_or(ptr::null(), CStr::as_ptr), hint.map_or(ptr::null(), CStr::as_ptr));
        pub(crate) fn types_key_numeric(key: i64, scale: c_int) -> Result<u64, SiftError> => out(0u64) |o, eb| values::sift_cm_types_key_numeric(key, i64::from(scale), o, eb);
        pub(crate) fn types_w128_numeric(txt: &CStr) -> Result<u64, SiftError> => out(0u64) |o, eb| values::sift_cm_types_w128_numeric(txt.as_ptr().cast_mut().cast(), o, eb);
        pub(crate) fn dc_rel_exists(spc_oid: u32, rel_number: u32) -> Result<bool, SiftError> => out(true) |o, eb| values::sift_cm_dc_rel_exists(u64::from(spc_oid), u64::from(rel_number), o, eb);
        pub(crate) fn shape_range_elem_oid(typid: u32) -> Result<u64, SiftError> => out(0u64) |o, eb| values::sift_cm_shape_range_elem_oid(u64::from(typid), o, eb);
        pub(crate) fn gran_xid_to_fxid(xid: u32) -> u64 => plain granules::sift_cm_gran_xid_to_fxid(false, u64::from(xid));
        pub(crate) fn gran_part_buf_zero(b: &mut CPartBuf, n: u64, err: &mut SiftErrBuf) -> SiftStatus => plain granules::sift_cm_gran_part_buf_zero(ptr::from_mut(b).cast(), n, err);
        pub(crate) fn gran_part_buf_pad8(b: &mut CPartBuf, err: &mut SiftErrBuf) -> SiftStatus => plain granules::sift_cm_gran_part_buf_pad8(ptr::from_mut(b).cast(), err);
        pub(crate) fn f2_icontains_utf8(collid: u32, nd: &SiftLikeNeedle<'_>, row: &[u8]) -> bool => plain crate::host::f2::sift_f2_icontains_utf8(collid, nd.as_abi(), row.as_ptr().cast(), row.len() as u32);
        pub(crate) fn f2_str_verdict(p: &CColPred, row: &[u8]) -> c_int => plain crate::host::f2::sift_f2_str_verdict(ptr::from_ref(p).cast(), row.as_ptr().cast(), row.len() as u32) as c_int;
        pub(crate) fn f2_str_pred(p: &CColPred, row: &[u8]) -> bool => plain crate::host::f2::sift_f2_str_pred(ptr::from_ref(p).cast(), row.as_ptr().cast(), row.len() as u32);
        pub(crate) fn col_range_span(image: &[u64; 4]) -> Option<(i64, i64)> => plain { let (mut lo, mut hi) = (0, 0); crate::host::sys::sift_col_range_span(image.as_ptr() as usize, &mut lo, &mut hi).then_some((lo, hi)) };
        pub(crate) fn ks_lock_catalog(oid: u32) -> Result<(), SiftError> => status crate::ks::sift_ks_lock_catalog(oid);
        pub(crate) fn ks_depend(oid: u32, parent: u32, kind: u8) -> Result<(), SiftError> => status crate::ks::sift_ks_depend(oid, parent, kind);
        pub(crate) fn ks_drop_relation(oid: u32) -> Result<(), SiftError> => status crate::ks::sift_ks_drop_relation(oid);
        pub(crate) fn ks_change_owner(oid: u32, owner: u32) -> Result<(), SiftError> => status crate::ks::sift_ks_change_owner(oid, owner);
        pub(crate) fn ks_binary_upgrade() -> bool => plain crate::ks::sift_ks_binary_upgrade();
        pub(crate) fn ks_relation(oid: u32) -> Result<KsRelation, SiftError> => out(KsRelation::default()) |o, eb| crate::ks::sift_ks_relation(oid, o, eb);
        pub(crate) fn rel_must_exist(oid: u32) -> Result<u32, SiftError> => out(0u32) |o, eb| crate::pg_prim::sift_cpg_rel_must_exist(oid, o, eb);
        pub(crate) fn unlock_oid(oid: u32, mode: c_int) -> Result<(), SiftError> => plain sift_pg_base::pg::pg_try_call(|| sift_pg_sys::pg::UnlockRelationOid(oid, mode));
        pub(crate) fn pg_usleep(usec: i64) -> () => plain sift_pg_base::pg::externs::pg_usleep(usec as core::ffi::c_long);
        pub(crate) fn command_counter_increment() -> Result<(), SiftError> => plain sift_pg_base::pg::guard(|| sift_pg_sys::pg::CommandCounterIncrement()).map_err(Into::into);
        pub(crate) fn create_rel_comment(oid: u32, text: &CStr) -> Result<(), SiftError> => plain sift_pg_base::pg::guard(|| sift_pg_sys::pg::CreateComments(oid, sift_pg_base::abi::consts::RELATION_RELATION_ID, 0, text.as_ptr())).map_err(Into::into);
        pub(crate) fn index_flags(oid: u32, attno: i16) -> Result<access::CmIndexFlags, SiftError> => out(access::CmIndexFlags::default()) |o, eb| access::sift_cm_index_flags(oid, attno, o, eb);
        pub(crate) fn derived_am(oid: u32) -> Result<(u64, bool), SiftError> => out((0u64, false)) |o, eb| access::sift_cm_derived_am(u64::from(oid), &mut o.0, &mut o.1, eb);
        pub(crate) fn peek_format(rel: &HostRel) -> Result<(u64, u64, u64), SiftError> => out((0u64, 0u64, 0u64)) |o, eb| access::sift_cm_peek_format(rel.as_ptr().cast(), &mut o.0, &mut o.1, &mut o.2, eb);
        pub(crate) fn names_capture_identity(heap: &HostRel, index: &HostRel) -> Result<(bool, u64, u64), SiftError> => out((false, 0u64, 0u64)) |o, eb| access::sift_cm_names_capture_identity(heap.as_ptr().cast(), index.as_ptr().cast(), &mut o.0, &mut o.1, &mut o.2, eb);
        pub(crate) fn fold_chunk(stats: &mut sift_abi::handles::SiftAggScanStats, bridge: &sift_abi::handles::SiftTidBridge) -> () => plain granules::sift_cm_fold_chunk(ptr::from_mut(stats), ptr::from_ref(bridge));
        pub(crate) fn mcxt_mem_allocated(cx: sift_pg_base::pg::McxtRef<'_>) -> usize => plain sift_pg_base::pg::externs::MemoryContextMemAllocated(cx.as_ptr(), true);
        pub(crate) fn text_datum_bytes(bytes: &[u8]) -> Result<usize, SiftError> => plain {
            let len = c_int::try_from(bytes.len()).map_err(|_| SiftError::invalid("text is too long"))?;
            Ok(sift_pg_base::pg::guard(|| sift_pg_base::pg::server::cstring_to_text_with_len(bytes.as_ptr().cast(), len))? as usize)
        };
        pub(crate) fn free_view(v: &HostRel) -> Result<(), SiftError> => status access::sift_cm_free_view(v.as_ptr().cast());
        pub(crate) fn close_relation(rel: &HostRel) -> Result<(), SiftError> => status access::sift_cm_close_relation(rel.as_ptr().cast());
        pub(crate) fn option_notice(new_name: Option<&CStr>, old_name: &CStr) -> Result<(), SiftError> => status access::sift_cm_option_notice(new_name.map_or(ptr::null(), CStr::as_ptr), old_name.as_ptr());
        pub(crate) fn option_fields(o: &mut sift_abi::handles::SiftColOptions) -> access::CmOptionFields => plain access::sift_cm_option_fields(ptr::from_mut(o).cast());
        pub(crate) fn relation_options(index: &HostRel) -> Result<(bool, u64), SiftError> => out((false, 0u64)) |o, eb| access::sift_cm_relation_options(index.as_ptr().cast(), &mut o.0, &mut o.1, eb);
        pub(crate) fn reindexing(index: &HostRel) -> bool => plain access::sift_cm_reindexing(index.as_ptr().cast());
        pub(crate) fn cache_stats_init(fcinfo: &HostCallInfo) -> Result<(), SiftError> => status access::sift_cm_cache_stats_init(fcinfo.as_ptr().cast());
        pub(crate) fn ix_att_pos_pg(ix: &HostRel, att: i64) -> Result<bool, SiftError> => out(false) |o, eb| access::sift_cm_ix_att_pos_pg(ix.as_ptr().cast(), att, o, eb);
        pub(crate) fn reset_workers() -> () => plain crate::am::relation_access::sift_cm_reset_workers();
        pub(crate) fn quarantine_skips(index: &HostRel, skip_kind: u32) -> bool => plain crate::host::agg::sift_quarantine_skips(index.as_ptr(), skip_kind);
        pub(crate) fn fold_scan_end(f: &sift_abi::handles::SiftSrcFold) -> Result<(), SiftError> => status granules::sift_cm_fold_scan_end(ptr::from_ref(f).cast_mut());
        pub(crate) fn fold_finish(f: &sift_abi::handles::SiftSrcFold) -> Result<(), SiftError> => status granules::sift_cm_fold_finish(ptr::from_ref(f).cast_mut());
        pub(crate) fn gp_phase_visit(which: bool) -> () => plain granules::sift_cm_gp_phase_visit(i64::from(which));
        pub(crate) fn gpw_phase_visit(which: bool) -> () => plain granules::sift_cm_gpw_phase_visit(i64::from(which));
        pub(crate) fn gran_xid_to_fxid_opt(flag: bool, xid: u32) -> u64 => plain granules::sift_cm_gran_xid_to_fxid(flag, u64::from(xid));
        pub(crate) fn ks_top_xid_valid() -> bool => plain crate::ks::sift_ks_top_xid_valid();
        pub(crate) fn sc_memo_begin(which: c_int) -> Result<u64, SiftError> => out(0u64) |o, eb| crate::scope::ffi::sift_sc_memo_begin(which, o, eb);
        pub(crate) fn sc_memo_valid(which: c_int, gen_val: u64) -> bool => plain crate::scope::ffi::sift_sc_memo_valid(which, gen_val);
        pub(crate) fn sc_column(rel: &HostRel, att: i16) -> Result<crate::scope::ffi::ScopeColumn, SiftError> => out(crate::scope::ffi::ScopeColumn::default()) |o, eb| crate::scope::ffi::sift_sc_column(rel.as_ptr(), att, o, eb);
        pub(crate) fn sc_rows(table: &HostRel) -> Result<f64, SiftError> => out(0.0f64) |o, eb| crate::scope::ffi::sift_sc_rows(table.as_ptr(), o, eb);
        pub(crate) fn index_get_relation(index: u32, missing_ok: bool) -> Result<u32, SiftError> => plain sift_pg_base::pg::pg_try_call(|| sift_pg_sys::pg::IndexGetRelation(index, missing_ok));
        pub(crate) fn stage_has_pending(rel: &HostRel) -> bool => plain crate::host::f2_store::sift_stage_has_pending(rel.as_ptr());
        pub(crate) fn shred_limit(which: c_int, def: u32) -> u32 => plain crate::shred::host::sift_r3_shred_limit(which, def);
        pub(crate) fn check_stack_depth() -> Result<(), SiftError> => plain sift_pg_base::pg::guard(|| sift_pg_sys::pg::check_stack_depth()).map_err(Into::into);
        pub(crate) fn numeric_scale(num: crate::shred::host::JbNumeric<'_>) -> Result<i64, SiftError> => out(0i64) |o, eb| values::sift_cm_numeric_scale(num.as_ptr().cast_mut().cast(), o, eb);
        pub(crate) fn numeric_float8(num: crate::shred::host::JbNumeric<'_>) -> Result<f64, SiftError> => out(0.0f64) |o, eb| crate::shred::host::sift_r3_numeric_float8(num.as_ptr(), o, eb);
        pub(crate) fn recheck_numeric_int8(num: crate::shred::host::JbNumeric<'_>) -> (i64, bool) => plain { let (mut out, mut err_flag) = (0i64, false); values::sift_cm_recheck_numeric_int8(num.as_ptr().cast_mut().cast(), &mut out, &mut err_flag); (out, err_flag) };
        pub(crate) fn recheck_json_null_cast_raises() -> bool => plain crate::shred::jsonb_values::sift_r3_recheck_json_null_cast_raises();
        pub(crate) fn th_track_function(missing_ok: bool) -> Result<u32, SiftError> => out(0u32) |o, eb| crate::track::host::sift_r3_th_track_function(missing_ok, o, eb);
        pub(crate) fn th_subscribed(tbl: u32) -> Result<bool, SiftError> => out(false) |o, eb| crate::track::host::sift_r3_th_subscribed(tbl, o, eb);
        pub(crate) fn th_is_binary_upgrade() -> bool => plain crate::track::host::sift_r3_th_is_binary_upgrade();
        pub(crate) fn ix_rel_can_ios(rel: &HostRel, snap: &HostSnap) -> bool => plain crate::am::relation_access::sift_r3_ix_rel_can_ios(rel.as_ptr(), snap.as_ptr());
        #[cfg(feature = "testing")]
        pub(crate) fn test_numeric_input(s: &CStr) -> Result<u64, SiftError> => out(0u64) |o, eb| super::testing::sift_cm_test_numeric_input(s.as_ptr().cast_mut().cast(), o, eb);
        pub(crate) fn numeric_fits(val: usize, scale: c_int) -> Result<bool, SiftError> => out(false) |o, eb| values::sift_cm_types_numeric_fits(val as u64, i64::from(scale), o, eb);
        pub(crate) fn numeric_is_nan(val: usize) -> Result<bool, SiftError> => out(false) |o, eb| values::sift_cm_types_numeric_is_nan(val as u64, o, eb);
        pub(crate) fn numeric_is_special_or_scale(val: usize, expected_scale: c_int) -> Result<bool, SiftError> => out(false) |o, eb| values::sift_cm_types_numeric_is_special_or_scale(val as u64, i64::from(expected_scale), o, eb);
        pub(crate) fn numeric_key_slow(val: usize, scale: c_int, round: c_int) -> Result<i64, SiftError> => out(0i64) |o, eb| values::sift_cm_types_numeric_key_slow(val as u64, i64::from(scale), i64::from(round), o, eb);
        pub(crate) fn shape_range_deser(d: usize) -> Result<(bool, bool, bool, bool, i64, i64, i64), SiftError> => out((false, false, false, false, 0i64, 0i64, 0i64)) |o, eb| values::sift_cm_shape_range_deser(d as u64, &mut o.0, &mut o.1, &mut o.2, &mut o.3, &mut o.4, &mut o.5, &mut o.6, eb);
        pub(crate) fn shape_inet_info(d: usize) -> Result<(bool, i64, u64), SiftError> => out((false, 0i64, 0u64)) |o, eb| values::sift_cm_shape_inet_info(d as u64, &mut o.0, &mut o.1, &mut o.2, eb);
        pub(crate) fn shape_elem_key(typid: u32, operand: usize) -> Result<i64, SiftError> => out(0i64) |o, eb| values::sift_cm_shape_elem_key(u64::from(typid), operand as u64, o, eb);
        pub(crate) fn shape_decide(unit: &sift_abi::handles::SiftColUnit, col: c_int, fn_info: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::FmgrInfo>, operand: usize, unary: bool, negate: bool, rows: &mut sift_pg_core::sys::root::col::abi::SiftColSel) -> Result<(), SiftError> => status values::sift_cm_shape_decide(ptr::from_mut(rows).cast(), ptr::from_ref(unit).cast_mut().cast(), i64::from(col), unary, fn_info.as_ptr().cast(), operand as u64, negate);
        pub(crate) fn present_attrs(index: &HostRel, which: c_int) -> u32 => plain crate::host::sys::sift_col_present_attrs(index.as_ptr().cast(), which);
        pub(crate) fn require_stats_reader(what: &CStr) -> Result<(), SiftError> => status crate::am::relation_access::sift_r3_require_stats_reader(what.as_ptr());
        pub(crate) fn kll_free(sketch: &mut sift_pg_core::kll::SiftKll) -> () => plain sift_pg_core::kll::sift_kll_free(sketch);
        pub(crate) fn kll_merge_wire(dst: &mut sift_pg_core::kll::SiftKll, blob: &[u8]) -> bool => plain sift_pg_core::kll::sift_kll_merge_wire(Some(dst), blob);
        pub(crate) fn unlock_page(rel: &HostRel, blkno: u32, mode: c_int) -> () => plain sift_pg_base::pg::externs::UnlockPage(rel.as_ptr(), blkno, mode);
        pub(crate) fn lock_page(rel: &HostRel, blkno: u32, mode: c_int) -> Result<(), SiftError> => plain sift_pg_base::pg::guard(|| sift_pg_sys::pg::LockPage(rel.as_ptr().cast(), blkno, mode)).map_err(Into::into);
        pub(crate) fn init_strinfo() -> Result<sift_pg_core::abi::CStringInfoData, SiftError> => plain {
            let mut s = sift_pg_core::abi::CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
            sift_pg_base::pg::guard(|| sift_pg_base::pg::externs::initStringInfo((&raw mut s).cast()))?;
            Ok(s)
        };
    }
}
