macro_rules! leaf {
    (@result $one:ty) => { $one };
    (@result $($ty:ty),*) => { ($($ty,)*) };
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) -> ($($out:ident: $ret:ty),*)) => {
        #[inline]
        pub(super) fn $name($($arg:$ty),*) -> Result<leaf!(@result $( $ret ),*), SiftError> {
            unsafe extern "C" {
                fn $name($($arg:$ty,)* $($out:*mut $ret,)* error:*mut SiftErrBuf) -> SiftStatus;
            }
            $(let mut $out:$ret = Default::default();)*
            unsafe { sift_pg_base::host_result!($name($($arg,)* $(&raw mut $out),*)) }?;
            Ok(($($out),*))
        }
    }
}

mod pg_access;
mod pg_derived;
mod pg_lookup;
use crate::preagg::pdl::pg_access::*;
use crate::preagg::pdl::pg_derived::*;
use crate::preagg::pdl::pg_lookup::*;
mod reads;
use crate::preagg::pdl::reads::*;
pub mod abi;
pub mod derived_am;
pub(crate) use crate::preagg::pdl::abi::*;
pub mod derived_bind;
pub mod derived_par;
pub mod derived_run;
pub mod lookup;
pub mod lookup_ddl;
pub mod lookup_probe;
pub mod preagg;
pub mod preagg_spec;
#[cfg(feature = "testing")]
pub mod test_sql;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, PgBitmapset, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

#[inline]
pub(crate) fn pg_call(f: impl FnOnce() -> Result<(), SiftError>) {
    // SAFETY: `pg_rs_call` runs `f` inside `ffi_guard`, dropping all locals before any raise.
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            crate::guard::run_ffi(eb, || f())
        });
    }
}

#[inline]
pub(crate) fn pg_call_val<T: Default>(f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut out = T::default();
    pg_call(|| {
        out = f()?;
        Ok(())
    });
    out
}

#[inline]
pub(crate) fn ereport_pg(
    elevel: i64,
    code: u64,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    let cm = CString::new(msg).unwrap_or_else(|_| CString::new("sift error").unwrap());
    let opt_ptr = |opt: Option<&str>| -> (Option<CString>, *mut c_void) {
        let cs = opt.and_then(|s| CString::new(s).ok());
        let p = cs
            .as_ref()
            .map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
        (cs, p)
    };
    let (_cd, p1) = opt_ptr(detail);
    let (_ch, p2) = opt_ptr(hint);

    sift_pdl_pg_ereport(elevel, cm.as_ptr().cast_mut().cast(), p1, p2, code)
}

#[inline]
pub(crate) fn ereport_err(
    code: u64,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    ereport_pg(PDL_ELEVEL_ERROR, code, msg, detail, hint)
}

#[inline]
pub(crate) unsafe fn cstr_to_str<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p).to_str().unwrap_or("") }
}

#[inline]
pub(crate) fn rel_oid(rel: *const c_void) -> u32 {
    sift_pdl_rel_oid(rel)
}

#[inline]
pub(crate) fn rel_am(rel: *const c_void) -> u32 {
    sift_pdl_rel_am(rel)
}

#[inline]
pub(crate) fn rel_kind(rel: *const c_void) -> u64 {
    sift_pdl_rel_kind(rel)
}

#[inline]
pub(crate) fn rel_name_ptr(rel: *const c_void) -> *const c_char {
    sift_pdl_rel_name(rel)
}

#[inline]
pub(crate) fn rel_name(rel: *const c_void) -> String {
    // SAFETY: `RelationGetRelationName` returns a valid NUL-terminated string.
    unsafe { cstr_to_str(rel_name_ptr(rel)).to_owned() }
}

#[inline]
pub(crate) fn rel_options(rel: *const c_void) -> *const c_void {
    sift_pdl_rel_options(rel)
}

#[inline]
pub(crate) fn rel_indrelid(rel: *const c_void) -> u32 {
    sift_pdl_indrelid(rel)
}

#[inline]
pub(crate) fn rel_indflags(rel: *const c_void) -> u64 {
    sift_pdl_index_flags(rel)
}

#[inline]
pub(crate) fn rel_natts(rel: *const c_void) -> i32 {
    sift_pdl_natts(rel)
}

#[inline]
pub(crate) fn rel_nblocks(rel: *const c_void) -> u32 {
    sift_pdl_blocks(rel)
}

#[inline]
pub(crate) fn rel_loc(rel: *const c_void) -> [u32; 3] {
    [
        sift_pdl_tablespace(rel),
        sift_pdl_database(rel),
        sift_pdl_rel_number(rel),
    ]
}

pub(crate) fn depend_scan_each(
    oid: u32,
    mut f: impl FnMut(&CPdlDependEdge) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let mut scan = [0u8; 24];
    let _ = sift_pdl_pg_depend_scan_begin(scan.as_mut_ptr().cast(), u64::from(oid), 1)?;
    let res = (|| -> Result<(), SiftError> {
        let mut edge = CPdlDependEdge::default();
        loop {
            let sn =
                sift_pdl_pg_depend_scan_next(scan.as_mut_ptr().cast(), (&raw mut edge).cast())?;
            if sn == 0 {
                break;
            }
            f(&edge)?;
        }
        Ok(())
    })();
    let _ = sift_pdl_pg_depend_scan_end(scan.as_mut_ptr().cast());
    res
}

#[inline]
pub(crate) fn raw_col_name_node(node: *const c_void) -> *const c_char {
    if node.is_null() || sift_pdl_node_tag(node) != 14 {
        return ptr::null();
    }
    let fields = sift_pdl_column_fields(node);
    if list_len(fields.cast()) != 1 {
        return ptr::null();
    }
    let f0 = list_nth_ptr(fields.cast(), 0);
    if sift_pdl_node_tag(f0) == 19 {
        sift_pdl_string(f0)
    } else {
        ptr::null()
    }
}

#[inline]
pub(crate) fn extract_fid_args(node: *mut c_void, tag: u64) -> Option<(u32, *mut c_void)> {
    let (pre_sub, q_sub, fid_i, arg_i) = match tag {
        11 => (-1i64, 8i64, 0usize, 1usize),
        12 => (0, 9, 1, 3),
        13 => (1, 10, 0, 1),
        _ => return None,
    };
    if pre_sub == 0 {
        let _ = sift_pdl_pg_set_opfuncid(node);
    } else if pre_sub == 1 {
        let _ = sift_pdl_pg_set_sa_opfuncid(node);
    }
    let mut o = [0u64; 4];
    match q_sub {
        8 => sift_pdl_function(node, o.as_mut_ptr().cast()),
        9 => sift_pdl_operator(node, o.as_mut_ptr().cast()),
        _ => sift_pdl_scalar_array_expr(node, o.as_mut_ptr().cast()),
    };
    Some((o[fid_i] as u32, o[arg_i] as *mut c_void))
}

#[inline]
pub(crate) fn opt_str_at(base: *const c_void, off: c_int) -> *const c_char {
    if base.is_null() || off <= 0 {
        ptr::null()
    } else {
        // SAFETY: PG `GET_STRING_RELOPTION` stores a positive byte offset from struct base.
        unsafe { base.byte_add(off as usize).cast::<c_char>() }
    }
}

#[inline]
pub(crate) fn list_len(list: *const PgList) -> i32 {
    sift_pdl_list_len(list.cast())
}

#[inline]
pub(crate) fn list_nth_oid(list: *const PgList, idx: i32) -> u32 {
    sift_pdl_list_oid(list.cast(), idx as usize)
}

#[inline]
pub(crate) fn list_nth_ptr(list: *const PgList, idx: i32) -> *mut c_void {
    sift_pdl_list_ptr(list.cast(), idx as usize)
}

#[inline]
pub(crate) fn bms_next(bms: *const PgBitmapset, prev: i32) -> i32 {
    sift_pdl_bms_next(bms, prev as isize as usize)
}

#[inline]
pub(crate) fn palloc_pg(bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let a = sift_pdl_pg_palloc0(bytes as u64, u64::from(zero))?;
    Ok(a as *mut c_void)
}

#[inline]
pub(crate) fn pfree_pg(p: *mut c_void) -> Result<(), SiftError> {
    if p.is_null() {
        return Ok(());
    }

    sift_pdl_pg_pfree(p)
}

#[inline]
pub(crate) fn pstrdup_str(s: &str) -> Result<*mut c_char, SiftError> {
    let cs = CString::new(s).unwrap_or_default();

    let a = sift_pdl_pg_pstrdup(cs.as_ptr().cast_mut().cast())?;
    Ok(a)
}

#[inline]
pub(crate) fn list_free_pg(l: *mut PgList) -> Result<(), SiftError> {
    if l.is_null() {
        return Ok(());
    }

    sift_pdl_pg_list_free(l.cast())
}

#[inline]
pub(crate) fn bms_free_pg(b: *mut PgBitmapset) -> Result<(), SiftError> {
    if b.is_null() {
        return Ok(());
    }

    sift_pdl_pg_bms_free(b)
}

#[inline]
pub(crate) fn bms_add_pg(b: *mut PgBitmapset, m: i32) -> Result<*mut PgBitmapset, SiftError> {
    let a = sift_pdl_pg_bms_add_member(i64::from(m), b)?;
    Ok(a)
}

#[inline]
pub(crate) fn mcxt_switch(cx: *mut HostMemCtx) -> Result<*mut HostMemCtx, SiftError> {
    let a = sift_pdl_pg_memory_context_switch_to(cx);
    Ok(a as *mut HostMemCtx)
}

#[inline]
pub(crate) fn mcxt_reset(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    sift_pdl_pg_memory_context_reset(cx.cast())
}

#[inline]
pub(crate) fn mcxt_delete(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    sift_pdl_pg_memory_context_delete(cx)
}

#[inline]
pub(crate) fn mcxt_create(
    parent: *mut HostMemCtx,
    name: &CStr,
    exact: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    let a = sift_pdl_pg_mem_allocset_exact_create(
        parent,
        name.as_ptr().cast_mut().cast(),
        u64::from(exact),
    )?;
    Ok(a)
}

/// Dispatcher for C `pdl_subxact_cb_tramp` callbacks.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_subxact_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to a stack-pinned `SubxactDispatch` tag.
    let kind = unsafe { *(arg.cast::<i32>()) };
    match kind {
        0 => crate::preagg::pdl::derived_am::subxact_vac_check(arg.cast()),
        1 => crate::preagg::pdl::derived_am::subxact_vac_step(arg.cast()),
        2 => crate::preagg::pdl::derived_am::subxact_meta_rows(arg.cast()),
        3 => crate::preagg::pdl::derived_am::subxact_is_building(arg.cast()),
        4 => crate::preagg::pdl::derived_run::subxact_status_read(arg.cast()),
        5 => crate::preagg::pdl::lookup_ddl::subxact_owner_predicate(arg.cast()),
        6 => crate::preagg::pdl::lookup_probe::subxact_eval_btree(arg.cast()),
        _ => {}
    }
}

/// Dispatcher for C `pdl_expr_walk_cb` callbacks.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_expr_walk_node(
    kind: i32,
    node: *mut c_void,
    arg: *mut c_void,
) -> bool {
    match kind {
        0 => crate::preagg::pdl::lookup_ddl::walk_unsafe_predicate(node, arg),
        1 => crate::preagg::pdl::lookup_ddl::walk_where_value_atts(node, arg),
        2 => crate::preagg::pdl::lookup_ddl::walk_unverified_const_call(node, arg),
        3 => crate::preagg::pdl::lookup_probe::walk_qual_needs_sec(node, arg),
        4 => crate::preagg::pdl::lookup::walk_native_table_ref(node, arg),
        5 => crate::preagg::pdl::preagg_spec::walk_filter_columns(node, arg),
        99 => crate::preagg::pdl::lookup::check_old_lookup_dep(node as usize as u32, arg),
        _ => false,
    }
}

/// Dispatcher for C `pdl_expr_mut_cb` callbacks.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_expr_mut_node(
    kind: i32,
    node: *mut c_void,
    arg: *mut c_void,
) -> *mut c_void {
    if kind == 0 {
        crate::preagg::pdl::lookup_ddl::mut_simplify_notnull_coalesce(node, arg)
    } else {
        node
    }
}

/// Dispatcher for C `run_in_owner_ctx` callbacks.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_owner_cb(arg: *mut c_void) {
    // SAFETY: `arg` starts with an `i32` tag.
    let kind = unsafe { *(arg.cast::<i32>()) };
    if kind == 0 {
        crate::preagg::pdl::lookup_probe::owner_scan_lookup_cb(arg);
    } else if kind == 1 {
        crate::preagg::pdl::lookup_probe::owner_probe_scan_cb(arg);
    }
}

fn run_subxact<T>(ctx: &mut T) -> Result<*mut sift_abi::PgErrorData, SiftError> {
    sift_pdl_pg_run_in_subxact(
        (ctx as *mut T).cast(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        0,
        0,
    )
}
