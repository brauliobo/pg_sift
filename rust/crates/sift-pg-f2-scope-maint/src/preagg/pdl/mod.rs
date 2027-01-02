use sift_pg_base::pg::frame::global as pg_global;
macro_rules! leaf {
    (@result $one:ty) => { $one };
    (@result $($ty:ty),*) => { ($($ty,)*) };
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) -> ($($out:ident: $ret:ty),* $(,)?)) => {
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
macro_rules! pg_try_fn {
    ($(#[$m:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr) => {
        $(#[$m])*
        #[inline]
        pub(crate) fn $name($($arg: $ty),*) -> Result<$ret, SiftError> {
            #[allow(unused_unsafe)]
            sift_pg_base::pg::pg_try_call(|| unsafe { $body })
        }
    };
}
macro_rules! pg_read_fn {
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr) => {
        #[inline]
        pub(super) fn $name($($arg: $ty),*) -> $ret {
            #[allow(unused_unsafe)]
            unsafe { $body }
        }
    };
}
pub(crate) mod deps_pg;
#[cfg(feature = "testing")]
pub(crate) mod deps_pg_test;
pub(crate) mod pg_access;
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
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::{SiftError, SqlState};
use sift_pg_core::sys::runtime::quarantine::sift_rs_quar_consume_damage;
use std::ffi::CString;
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) pg_call(f: impl FnOnce() -> Result<(), SiftError>) => { { pg_global::call(|eb| crate::guard::run_ffi(eb, || f())); } };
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
    let cm = sift_pg_base::cstr::cstring_lossy(msg);
    let opt_ptr = |opt: Option<&str>| -> (Option<CString>, *const c_char) {
        let cs = opt.and_then(|s| CString::new(s).ok());
        let p = cs.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        (cs, p)
    };
    let (_cd, p1) = opt_ptr(detail);
    let (_ch, p2) = opt_ptr(hint);
    sift_pdl_pg_ereport(elevel, cm.as_ptr(), p1, p2, code)
}
#[inline]
pub(crate) fn ereport_err(code: u64, msg: &str, detail: Option<&str>, hint: Option<&str>) -> Result<(), SiftError> {
    ereport_pg(PDL_ELEVEL_ERROR, code, msg, detail, hint)
}
/// Warns that the work named by `what` failed, and goes on without it.
pub(crate) fn warn_failed(error: &SiftError, what: &str) -> Result<(), SiftError> {
    sift_rs_quar_consume_damage(error.sqlstate().0);
    let detail = format!("{}: {}", error.sqlstate(), error.summary());
    ereport_pg(PDL_ELEVEL_WARNING, SqlState::new(b"01000").0 as u64, what, Some(&detail), None)
}
pub(crate) use sift_pg_base::guard::cstr_or_empty as cstr_to_str;
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) rel_name(rel: *const sift_abi::HostRel) -> String => { { cstr_to_str(rel_name_ptr(rel)).to_owned() } };
}
#[inline]
pub(crate) fn rel_indflags(rel: Option<&sift_abi::HostRel>) -> u64 {
    sift_pdl_index_flags(rel.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()).cast())
}
#[inline]
pub(crate) fn rel_loc(rel: &sift_abi::HostRel) -> [u32; 3] {
    [
        sift_pdl_tablespace(rel.as_ptr().cast()),
        sift_pdl_database(rel.as_ptr().cast()),
        sift_pdl_rel_number(rel.as_ptr().cast()),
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
            let sn = sift_pdl_pg_depend_scan_next(scan.as_mut_ptr().cast(), (&raw mut edge).cast())?;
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
pub(crate) fn raw_col_name_node(node: Option<&sift_abi::PgNode>) -> *const c_char {
    let Some(node) = node else { return ptr::null() };
    if sift_pdl_node_tag(node.as_ptr().cast()) != 14 {
        return ptr::null();
    }
    let fields = sift_pdl_column_fields(node.as_ptr().cast());
    if list_len(fields.cast()) != 1 {
        return ptr::null();
    }
    let f0 = list_nth_ptr(fields.cast(), 0);
    if sift_pdl_node_tag(f0.cast()) == 19 { sift_pdl_string(f0.cast()) } else { ptr::null() }
}
#[inline]
pub(crate) fn extract_fid_args(node: &sift_abi::PgNode, tag: u64) -> Option<(u32, *mut c_void)> {
    let (pre_sub, q_sub, fid_i, arg_i) = match tag {
        11 => (-1i64, 8i64, 0usize, 1usize),
        12 => (0, 9, 1, 3),
        13 => (1, 10, 0, 1),
        _ => return None,
    };
    if pre_sub == 0 {
        let _ = sift_pdl_pg_set_opfuncid(node.as_ptr().cast());
    } else if pre_sub == 1 {
        let _ = sift_pdl_pg_set_sa_opfuncid(node.as_ptr().cast());
    }
    let mut o = [0u64; 4];
    match q_sub {
        8 => sift_pdl_function(node.as_ptr().cast(), o.as_mut_ptr().cast()),
        9 => sift_pdl_operator(node.as_ptr().cast(), o.as_mut_ptr().cast()),
        _ => sift_pdl_scalar_array_expr(node.as_ptr().cast(), o.as_mut_ptr().cast()),
    };
    Some((o[fid_i] as u32, (o[arg_i] as *mut u8).cast()))
}
crate::scope::store::pg::pg_safe_fns! {
    #[inline]
    pub(crate) opt_str_at(base: *const u8, off: c_int) -> *const c_char => { if base.is_null() || off <= 0 { ptr::null() } else { { base.byte_add(off as usize).cast::<c_char>() } } };
}
#[inline]
pub(crate) fn palloc_pg(bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let a = sift_pdl_pg_palloc0(bytes as u64, u64::from(zero))?;
    Ok((a as *mut u8).cast())
}
#[inline]
pub(crate) fn pstrdup_str(s: &str) -> Result<*mut c_char, SiftError> {
    let cs = CString::new(s).unwrap_or_default();
    sift_pdl_pg_pstrdup(cs.as_ptr().cast())
}
pub unsafe extern "C" fn sift_rs_pdl_expr_walk_node(kind: i32, node: *mut sift_abi::PgNode, arg: *mut c_void) -> bool {
    if kind == 99 {
        return lookup::check_old_lookup_dep(node as usize as u32, unsafe { &*arg.cast() });
    }
    let node = unsafe { node.as_ref() };
    match kind {
        0 => lookup_ddl::walk_unsafe_predicate(node),
        1 => lookup_ddl::walk_where_value_atts(node, unsafe { &mut *arg.cast() }),
        2 => lookup_ddl::walk_unverified_const_call(node),
        3 => lookup_probe::walk_qual_needs_sec(node),
        4 => lookup::walk_native_table_ref(node, unsafe { &*arg.cast() }),
        5 => preagg_spec::walk_filter_columns(node, unsafe { &mut *arg.cast() }),
        _ => false,
    }
}
pub unsafe extern "C" fn sift_rs_pdl_expr_mut_node(
    kind: i32,
    node: *mut sift_abi::PgNode,
    arg: *mut c_void,
) -> *mut sift_abi::PgNode {
    if kind == 0 {
        crate::preagg::pdl::lookup_ddl::mut_simplify_notnull_coalesce(unsafe { node.as_ref() }, arg).cast()
    } else {
        node
    }
}
pub unsafe extern "C" fn sift_rs_pdl_owner_cb(arg: *mut c_void) {
    let kind = unsafe { ptr::read_unaligned(arg.cast::<i32>()) };
    if kind == 0 {
        crate::preagg::pdl::lookup_probe::owner_scan_lookup_cb(unsafe { &mut *arg.cast() });
    } else if kind == 1 {
        crate::preagg::pdl::lookup_probe::owner_probe_scan_cb(unsafe { &mut *arg.cast() });
    }
}
