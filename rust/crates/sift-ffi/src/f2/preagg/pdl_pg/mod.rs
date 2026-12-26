//! Host-PG cutover (`pdl_pg`) replacing all 17 `src/host_pg/f2_{derived,lookup,preagg}_pg*.c`
//! files with pure-Rust orchestration over thin `SIFT_HOST_TRY`-guarded PG leaf dispatchers
//! (`src/host_pg/f2_pdl_pg_{a,b,c}.c`).

pub mod abi;
pub mod derived_am;
pub(crate) use abi::*;
pub mod derived_bind;
pub mod derived_ops;
pub mod derived_par;
pub mod lookup_core;
pub mod lookup_ddl;
pub mod lookup_probe;
pub mod preagg_core;
pub mod preagg_spec;
#[cfg(feature = "testing")]
pub mod test_sql;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;

/// Unified argument carrier shared with `src/host_pg/f2_pdl_pg_{a,b,c}.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPdlArgs {
    pub p: [*mut c_void; 10],
    pub u: [u64; 8],
    pub i: [i64; 4],
}

impl Default for SiftPdlArgs {
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 10],
            u: [0; 8],
            i: [0; 4],
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_pdl_leaf_a_op(
        op: u32,
        a: *mut SiftPdlArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_pdl_leaf_a_query(
        op: u32,
        p0: *const c_void,
        p1: *const c_void,
        i0: i64,
    ) -> u64;
    pub(crate) fn sift_pdl_leaf_b_op(
        op: u32,
        a: *mut SiftPdlArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_pdl_leaf_b_query(
        op: u32,
        p0: *const c_void,
        p1: *const c_void,
        i0: i64,
    ) -> u64;
    pub(crate) fn sift_pdl_leaf_c_op(
        op: u32,
        a: *mut SiftPdlArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub(crate) fn sift_pdl_leaf_c_query(
        op: u32,
        p0: *const c_void,
        p1: *const c_void,
        i0: i64,
    ) -> u64;
}

/* ---- Shared leaf call & PG boundary helpers ---- */

#[inline]
pub(crate) fn pg_call(f: impl FnOnce() -> Result<(), SiftError>) {
    // SAFETY: `pg_rs_call` runs `f` inside `ffi_guard!`, dropping all locals before any raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { f() })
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
pub(crate) fn leaf_a(op: u32, a: &mut SiftPdlArgs) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_pdl_leaf_a_op(op, a, eb) })
}

#[inline]
pub(crate) fn leaf_b(op: u32, a: &mut SiftPdlArgs) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_pdl_leaf_b_op(op, a, eb) })
}

#[inline]
pub(crate) fn leaf_c(op: u32, a: &mut SiftPdlArgs) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_pdl_leaf_c_op(op, a, eb) })
}

#[inline]
fn fill_args(p: &[*mut c_void], u: &[u64], i: &[i64]) -> SiftPdlArgs {
    let mut a = SiftPdlArgs::default();
    for (dst, &src) in a.p.iter_mut().zip(p.iter()) {
        *dst = src;
    }
    for (dst, &src) in a.u.iter_mut().zip(u.iter()) {
        *dst = src;
    }
    for (dst, &src) in a.i.iter_mut().zip(i.iter()) {
        *dst = src;
    }
    a
}

#[inline]
pub(crate) fn call_a(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
) -> Result<SiftPdlArgs, SiftError> {
    let mut a = fill_args(p, u, i);
    leaf_a(op, &mut a)?;
    Ok(a)
}

#[inline]
pub(crate) fn call_b(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
) -> Result<SiftPdlArgs, SiftError> {
    let mut a = fill_args(p, u, i);
    leaf_b(op, &mut a)?;
    Ok(a)
}

#[inline]
pub(crate) fn call_c(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
) -> Result<SiftPdlArgs, SiftError> {
    let mut a = fill_args(p, u, i);
    leaf_c(op, &mut a)?;
    Ok(a)
}

#[inline]
pub(crate) fn qa(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    // SAFETY: non-throwing C field/global accessor.
    unsafe { sift_pdl_leaf_a_query(op, p0, p1, i0) }
}

#[inline]
pub(crate) fn qb(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    // SAFETY: non-throwing C AST/struct accessor.
    unsafe { sift_pdl_leaf_b_query(op, p0, p1, i0) }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
#[inline]
pub(crate) fn qc(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    // SAFETY: non-throwing C test-counter accessor.
    unsafe { sift_pdl_leaf_c_query(op, p0, p1, i0) }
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
    let mut a = SiftPdlArgs::default();
    a.i[1] = elevel;
    a.u[0] = code;
    a.p[..3].copy_from_slice(&[cm.as_ptr().cast_mut().cast(), p1, p2]);
    leaf_a(2, &mut a)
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
    qa(0, rel, ptr::null(), 0) as u32
}

#[inline]
pub(crate) fn rel_am(rel: *const c_void) -> u32 {
    qa(0, rel, ptr::null(), 1) as u32
}

#[inline]
pub(crate) fn rel_kind(rel: *const c_void) -> u64 {
    qa(0, rel, ptr::null(), 2)
}

#[inline]
pub(crate) fn rel_name_ptr(rel: *const c_void) -> *const c_char {
    qa(0, rel, ptr::null(), 6) as *const c_char
}

#[inline]
pub(crate) fn rel_name(rel: *const c_void) -> String {
    // SAFETY: `RelationGetRelationName` returns a valid NUL-terminated string.
    unsafe { cstr_to_str(rel_name_ptr(rel)).to_owned() }
}

#[inline]
pub(crate) fn rel_options(rel: *const c_void) -> *const c_void {
    qa(0, rel, ptr::null(), 7) as *const c_void
}

#[inline]
pub(crate) fn rel_indrelid(rel: *const c_void) -> u32 {
    qa(0, rel, ptr::null(), 11) as u32
}

#[inline]
pub(crate) fn rel_indflags(rel: *const c_void) -> u64 {
    qa(0, rel, ptr::null(), 12)
}

#[inline]
pub(crate) fn rel_natts(rel: *const c_void) -> i32 {
    qa(0, rel, ptr::null(), 13) as i32
}

#[inline]
pub(crate) fn rel_nblocks(rel: *const c_void) -> u32 {
    qa(0, rel, ptr::null(), 21) as u32
}

#[inline]
pub(crate) fn rel_loc(rel: *const c_void) -> [u32; 3] {
    [
        qa(0, rel, ptr::null(), 9) as u32,
        qa(0, rel, ptr::null(), 10) as u32,
        qa(0, rel, ptr::null(), 8) as u32,
    ]
}

pub(crate) fn depend_scan_each(
    oid: u32,
    mut f: impl FnMut(&CPdlDependEdge) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let mut scan = [0u8; 24];
    let _ = call_b(
        2,
        &[scan.as_mut_ptr().cast()],
        &[u64::from(oid), 1],
        &[1, 0],
    )?;
    let res = (|| -> Result<(), SiftError> {
        let mut edge = CPdlDependEdge::default();
        loop {
            let sn = call_b(
                2,
                &[scan.as_mut_ptr().cast(), (&raw mut edge).cast()],
                &[],
                &[1, 1],
            )?;
            if sn.u[0] == 0 {
                break;
            }
            f(&edge)?;
        }
        Ok(())
    })();
    let _ = call_b(2, &[scan.as_mut_ptr().cast()], &[], &[1, 2]);
    res
}

#[inline]
pub(crate) fn raw_col_name_node(node: *const c_void) -> *const c_char {
    if node.is_null() || qb(0, node, ptr::null(), 0) != 14 {
        return ptr::null();
    }
    let fields = qb(0, node, ptr::null(), 11) as *const c_void;
    if list_len(fields) != 1 {
        return ptr::null();
    }
    let f0 = list_nth_ptr(fields, 0);
    if qb(0, f0, ptr::null(), 0) == 19 {
        qb(0, f0, ptr::null(), 16) as *const c_char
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
    if pre_sub >= 0 {
        let _ = call_b(1, &[node], &[], &[3, pre_sub]);
    }
    let mut o = [0u64; 4];
    qb(0, node, o.as_mut_ptr().cast(), q_sub);
    Some((o[fid_i] as u32, o[arg_i] as *mut c_void))
}

#[inline]
pub(crate) fn opfamily_call(
    sub: i64,
    opfamily: u32,
    lt: u32,
    rt: u32,
    extra: i64,
) -> Result<u64, SiftError> {
    Ok(call_b(
        1,
        &[],
        &[u64::from(opfamily), u64::from(lt), u64::from(rt)],
        &[5, sub, extra],
    )?
    .u[0])
}

#[inline]
pub(crate) fn opt_str_at(base: *const c_void, off: c_int) -> *const c_char {
    if base.is_null() || off <= 0 {
        ptr::null()
    } else {
        // SAFETY: PG `GET_STRING_RELOPTION` stores a positive byte offset from struct base.
        unsafe { base.cast::<u8>().add(off as usize).cast::<c_char>() }
    }
}

#[inline]
pub(crate) fn list_len(list: *const c_void) -> i32 {
    qa(2, list, ptr::null(), 0) as i32
}

#[inline]
pub(crate) fn list_nth_oid(list: *const c_void, idx: i32) -> u32 {
    qa(2, list, idx as usize as *const c_void, 1) as u32
}

#[inline]
pub(crate) fn list_nth_ptr(list: *const c_void, idx: i32) -> *mut c_void {
    qa(2, list, idx as usize as *const c_void, 2) as *mut c_void
}

#[inline]
pub(crate) fn bms_next(bms: *const c_void, prev: i32) -> i32 {
    qa(2, bms, prev as isize as usize as *const c_void, 3) as i32
}

#[inline]
pub(crate) fn palloc_pg(bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 9;
    a.u[0] = bytes as u64;
    a.u[1] = u64::from(zero);
    leaf_c(7, &mut a)?;
    Ok(a.u[0] as *mut c_void)
}

#[inline]
pub(crate) fn pfree_pg(p: *mut c_void) -> Result<(), SiftError> {
    if p.is_null() {
        return Ok(());
    }
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 11;
    a.p[0] = p;
    leaf_c(7, &mut a)
}

#[inline]
pub(crate) fn pstrdup_str(s: &str) -> Result<*mut c_char, SiftError> {
    let cs = CString::new(s).unwrap_or_default();
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 12;
    a.p[0] = cs.as_ptr().cast_mut().cast();
    leaf_c(7, &mut a)?;
    Ok(a.u[0] as *mut c_char)
}

#[inline]
pub(crate) fn list_free_pg(l: *mut c_void) -> Result<(), SiftError> {
    if l.is_null() {
        return Ok(());
    }
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 5;
    a.p[0] = l;
    leaf_c(7, &mut a)
}

#[inline]
pub(crate) fn bms_free_pg(b: *mut c_void) -> Result<(), SiftError> {
    if b.is_null() {
        return Ok(());
    }
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 8;
    a.p[0] = b;
    leaf_c(7, &mut a)
}

#[inline]
pub(crate) fn bms_add_pg(b: *mut c_void, m: i32) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 7;
    a.p[0] = b;
    a.i[2] = i64::from(m);
    leaf_c(7, &mut a)?;
    Ok(a.u[0] as *mut c_void)
}

#[inline]
pub(crate) fn rel_open_op(
    sub: i64,
    oid: u32,
    lock: u64,
    must_exist: bool,
) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPdlArgs::default();
    a.i[0] = sub;
    a.u[0] = u64::from(oid);
    a.u[1] = lock;
    a.u[2] = u64::from(must_exist);
    leaf_a(3, &mut a)?;
    Ok(a.p[0])
}

#[inline]
pub(crate) fn rel_close_op(sub: i64, rel: *mut c_void, lock: u64) -> Result<(), SiftError> {
    let mut a = SiftPdlArgs::default();
    a.i[0] = sub;
    a.p[0] = rel;
    a.u[0] = lock;
    leaf_a(3, &mut a)
}

#[inline]
pub(crate) fn mcxt_switch(cx: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 15;
    a.p[0] = cx;
    leaf_c(7, &mut a)?;
    Ok(a.u[0] as *mut c_void)
}

#[inline]
pub(crate) fn mcxt_reset(cx: *mut c_void) -> Result<(), SiftError> {
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 16;
    a.p[0] = cx;
    leaf_c(7, &mut a)
}

#[inline]
pub(crate) fn mcxt_delete(cx: *mut c_void) -> Result<(), SiftError> {
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 17;
    a.p[0] = cx;
    leaf_c(7, &mut a)
}

#[inline]
pub(crate) fn mcxt_create(
    parent: *mut c_void,
    name: &CStr,
    exact: bool,
) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.i[1] = 14;
    a.p[0] = parent;
    a.p[1] = name.as_ptr().cast_mut().cast();
    a.u[0] = u64::from(exact);
    leaf_c(7, &mut a)?;
    Ok(a.u[0] as *mut c_void)
}

/// Dispatcher for C `pdl_subxact_cb_tramp` callbacks.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_subxact_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to a stack-pinned `SubxactDispatch` tag.
    let kind = unsafe { *(arg.cast::<i32>()) };
    match kind {
        0 => derived_am::subxact_vac_check(arg),
        1 => derived_am::subxact_vac_step(arg),
        2 => derived_am::subxact_meta_rows(arg),
        3 => derived_am::subxact_is_building(arg),
        4 => derived_ops::subxact_status_read(arg),
        5 => lookup_ddl::subxact_owner_predicate(arg),
        6 => lookup_probe::subxact_eval_btree(arg),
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
        0 => lookup_ddl::walk_unsafe_predicate(node, arg),
        1 => lookup_ddl::walk_where_value_atts(node, arg),
        2 => lookup_ddl::walk_unverified_const_call(node, arg),
        3 => lookup_probe::walk_qual_needs_sec(node, arg),
        4 => lookup_core::walk_native_table_ref(node, arg),
        5 => preagg_spec::walk_filter_columns(node, arg),
        99 => lookup_core::check_old_lookup_dep(node as usize as u32, arg),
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
        lookup_ddl::mut_simplify_notnull_coalesce(node, arg)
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
        lookup_probe::owner_scan_lookup_cb(arg);
    } else if kind == 1 {
        lookup_probe::owner_probe_scan_cb(arg);
    }
}
