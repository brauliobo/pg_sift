//! Typed Rust wrappers over the `SIFT_HOST_TRY`-guarded PG leaf callbacks in
//! `src/host_pg/agg_plan_pg_scope.c` (`sift_scope_pg_cb`, `sift_pg_scope_cat`,
//! `sift_pg_scope_exec`) plus `PgScopeHost` implementing `PgAstHost` directly
//! in Rust without C extension callbacks.

#![allow(dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_vec::cte_plan_ops::pg_host::PgAstHost;

use crate::guard::{host_try_uninit, run_ffi};
use crate::r3_f2_pc_ffi::pg_rs_call;

pub const PG_LOCK_NO_LOCK: u64 = 0;
pub const PG_LOCK_ACCESS_SHARE: u64 = 1;

unsafe extern "C" {
    pub(crate) fn sift_scope_pg_cb(
        ctx: *mut c_void,
        op: u32,
        a: u64,
        b: u64,
        c: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub(crate) fn sift_pg_scope_cat(
        op: u32,
        a: u64,
        b: u64,
        c: c_int,
        in_u64: *const u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub(crate) fn sift_pg_scope_exec(
        op: u32,
        a: u64,
        b: u64,
        c: c_int,
        in_u64: *const u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub(crate) static sift_agg_scope_path_methods: c_void;
    pub(crate) static sift_agg_scope_scan_methods: c_void;
    pub(crate) static sift_agg_scope_union_path_methods: c_void;
    pub(crate) static sift_agg_scope_union_semi_probe_methods: c_void;
}

/// Runs a fallible Rust scope operation from an `extern "C"` entrypoint whose
/// C signature does not return `SiftStatus`, raising PG errors via `pg_rs_call`
/// only after all Rust `Drop` locals have been dropped.
#[inline]
pub(crate) unsafe fn scope_pg_call<R: Copy>(
    default: R,
    f: impl FnOnce() -> Result<R, SiftError>,
) -> R {
    let mut ret = default;
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and only diverges after
    // `run_ffi` finishes and drops all Rust locals inside `f`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            run_ffi(eb, || {
                ret = f()?;
                Ok(())
            })
        });
    }
    ret
}

#[inline]
pub(crate) fn pg_raw(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: i32,
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    host_try_uninit(|eb| {
        // SAFETY: `sift_scope_pg_cb` wraps all PG calls in `SIFT_HOST_TRY`.
        unsafe { sift_scope_pg_cb(ctx, op, a, b, c, out.as_mut_ptr(), eb) }
    })?;
    Ok(out)
}

#[inline]
pub(crate) fn pg(op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    pg_raw(ptr::null_mut(), op, a, b, c)
}

#[inline]
pub(crate) fn cat(op: u32, a: u64, b: u64, c: i32, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let mut buf = [0u64; 9];
    let n = args.len().min(buf.len());
    buf[..n].copy_from_slice(&args[..n]);
    let mut out = [0u64; 4];
    host_try_uninit(|eb| {
        // SAFETY: `sift_pg_scope_cat` wraps all PG calls in `SIFT_HOST_TRY`.
        unsafe { sift_pg_scope_cat(op, a, b, c, buf.as_ptr(), out.as_mut_ptr(), eb) }
    })?;
    Ok(out)
}

#[inline]
pub(crate) fn exec(op: u32, a: u64, b: u64, c: i32, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let mut buf = [0u64; 16];
    let n = args.len().min(buf.len());
    buf[..n].copy_from_slice(&args[..n]);
    let mut out = [0u64; 4];
    host_try_uninit(|eb| {
        // SAFETY: `sift_pg_scope_exec` wraps all PG calls in `SIFT_HOST_TRY`.
        unsafe { sift_pg_scope_exec(op, a, b, c, buf.as_ptr(), out.as_mut_ptr(), eb) }
    })?;
    Ok(out)
}

/// Rust-native [`PgAstHost`] bridging directly to `sift_scope_pg_cb` and an
/// in-Rust `ext` closure (no C `ext_cb` trampoline).
pub(crate) struct PgScopeHost<F> {
    ext_fn: F,
}

impl<F> PgScopeHost<F>
where
    F: for<'a, 'b, 'c> Fn(
        u32,
        u64,
        u64,
        i32,
        &'a [u64],
        &'b [i32],
        &'c mut [u8],
    ) -> Result<[u64; 4], SiftError>,
{
    #[inline]
    pub(crate) fn new(ext_fn: F) -> Self {
        Self { ext_fn }
    }
}

impl<F> PgAstHost for PgScopeHost<F>
where
    F: for<'a, 'b, 'c> Fn(
        u32,
        u64,
        u64,
        i32,
        &'a [u64],
        &'b [i32],
        &'c mut [u8],
    ) -> Result<[u64; 4], SiftError>,
{
    type Error = SiftError;

    #[inline]
    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
        pg(op, a, b, c)
    }

    #[inline]
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        (self.ext_fn)(op, a, b, c, in_u64, in_i32, io_u8)
    }
}

/// No-op `ext` host for `sift_vec::scope_plan_ops` engines that only use `pg`.
pub(crate) struct PgOnlyHost;

impl PgAstHost for PgOnlyHost {
    type Error = SiftError;

    #[inline]
    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
        pg(op, a, b, c)
    }

    #[inline]
    fn ext(
        &self,
        _: u32,
        _: u64,
        _: u64,
        _: i32,
        _: &[u64],
        _: &[i32],
        _: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        Ok([0; 4])
    }
}

#[inline]
pub(crate) const fn pg_only_host() -> PgOnlyHost {
    PgOnlyHost
}

#[inline]
pub(crate) fn p2u<T>(p: *const T) -> u64 {
    p as usize as u64
}

#[inline]
pub(crate) fn u2p<T>(u: u64) -> *mut T {
    u as usize as *mut T
}

/* ---- Frequently used PG AST / List / BMS / Expr / Catalog leaf helpers ---- */

#[inline]
pub(crate) fn tag(n: u64) -> Result<u64, SiftError> {
    Ok(if n == 0 { 0 } else { pg(1, n, 0, 0)?[0] })
}

#[inline]
pub(crate) fn strip_relabel(n: u64) -> Result<(u64, u64), SiftError> {
    if n == 0 {
        return Ok((0, 0));
    }
    let r = pg(1, n, 1, 0)?;
    Ok((r[0], r[1]))
}

#[inline]
pub(crate) fn list_len(l: u64) -> Result<i32, SiftError> {
    Ok(if l == 0 {
        0
    } else {
        pg(2, l, 0, -1)?[0] as i32
    })
}

#[inline]
pub(crate) fn list_nth(l: u64, i: i32) -> Result<u64, SiftError> {
    Ok(pg(2, l, 0, i)?[0])
}

#[inline]
pub(crate) fn list_nth_int(l: u64, i: i32) -> Result<i32, SiftError> {
    Ok(pg(2, l, 1, i)?[0] as i32)
}

#[inline]
pub(crate) fn list_nth_oid(l: u64, i: i32) -> Result<u32, SiftError> {
    Ok(pg(2, l, 2, i)?[0] as u32)
}

#[inline]
pub(crate) fn lappend(l: u64, v: u64) -> Result<u64, SiftError> {
    Ok(pg(2, l, v, -2)?[0])
}

#[inline]
pub(crate) fn list_free(l: u64) -> Result<(), SiftError> {
    if l != 0 {
        let _ = pg(2, l, 0, -3)?;
    }
    Ok(())
}

#[inline]
pub(crate) fn list_concat(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg(2, a, b, -4)?[0])
}

#[inline]
pub(crate) fn list_make1(a: u64) -> Result<u64, SiftError> {
    Ok(pg(2, a, 0, -6)?[0])
}

#[inline]
pub(crate) fn list_member(l: u64, v: u64) -> Result<bool, SiftError> {
    Ok(l != 0 && pg(2, l, v, -7)?[0] != 0)
}

#[inline]
pub(crate) fn list_copy(l: u64) -> Result<u64, SiftError> {
    Ok(pg(2, l, 0, -9)?[0])
}

#[inline]
pub(crate) fn list_delete_ptr(l: u64, v: u64) -> Result<u64, SiftError> {
    Ok(pg(2, l, v, -10)?[0])
}

#[inline]
pub(crate) fn lcons(v: u64, l: u64) -> Result<u64, SiftError> {
    Ok(pg(2, l, v, -12)?[0])
}

#[inline]
pub(crate) fn lappend_int(l: u64, v: i32) -> Result<u64, SiftError> {
    Ok(pg(2, l, v as i64 as u64, -13)?[0])
}

#[inline]
pub(crate) fn lappend_oid(l: u64, v: u32) -> Result<u64, SiftError> {
    Ok(pg(2, l, u64::from(v), -14)?[0])
}

#[inline]
pub(crate) fn list_member_oid(l: u64, v: u32) -> Result<bool, SiftError> {
    Ok(l != 0 && pg(2, l, u64::from(v), -15)?[0] != 0)
}

#[inline]
pub(crate) fn list_append_unique_oid(l: u64, v: u32) -> Result<u64, SiftError> {
    Ok(pg(2, l, u64::from(v), -16)?[0])
}

#[inline]
pub(crate) fn list_copy_tail(l: u64, nskip: i32) -> Result<u64, SiftError> {
    Ok(pg(2, l, nskip as u64, -17)?[0])
}

#[inline]
pub(crate) fn list_member_ptr(l: u64, v: u64) -> Result<bool, SiftError> {
    Ok(l != 0 && pg(2, l, v, -18)?[0] != 0)
}

#[inline]
pub(crate) fn linitial_set(l: u64, v: u64) -> Result<(), SiftError> {
    let _ = pg(2, l, v, -19)?;
    Ok(())
}

#[inline]
pub(crate) fn bms_next(b: u64, prev: i32) -> Result<i32, SiftError> {
    Ok(if b == 0 {
        -1
    } else {
        pg(3, b, prev as i64 as u64, 0)?[0] as i32
    })
}

#[inline]
pub(crate) fn bms_is_member(x: i32, b: u64) -> Result<bool, SiftError> {
    Ok(b != 0 && pg(3, b, x as i64 as u64, 1)?[0] != 0)
}

#[inline]
pub(crate) fn bms_add(b: u64, x: i32) -> Result<u64, SiftError> {
    Ok(pg(3, b, x as i64 as u64, 2)?[0])
}

#[inline]
pub(crate) fn bms_overlap(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(a != 0 && b != 0 && pg(3, a, b, 3)?[0] != 0)
}

#[inline]
pub(crate) fn bms_is_subset(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(pg(3, a, b, 4)?[0] != 0)
}

#[inline]
pub(crate) fn bms_free(b: u64) -> Result<(), SiftError> {
    if b != 0 {
        let _ = pg(3, b, 0, 5)?;
    }
    Ok(())
}

#[inline]
pub(crate) fn bms_count(b: u64) -> Result<i32, SiftError> {
    Ok(if b == 0 { 0 } else { pg(3, b, 0, 6)?[0] as i32 })
}

#[inline]
pub(crate) fn bms_del(b: u64, x: i32) -> Result<u64, SiftError> {
    Ok(pg(3, b, x as i64 as u64, 7)?[0])
}

#[inline]
pub(crate) fn bms_copy(b: u64) -> Result<u64, SiftError> {
    Ok(pg(3, b, 0, 8)?[0])
}

#[inline]
pub(crate) fn bms_union(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg(3, a, b, 9)?[0])
}

#[inline]
pub(crate) fn bms_intersect(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg(3, a, b, 10)?[0])
}

#[inline]
pub(crate) fn bms_singleton(x: i32) -> Result<u64, SiftError> {
    Ok(pg(3, x as i64 as u64, 0, 11)?[0])
}

#[inline]
pub(crate) fn bms_is_empty(b: u64) -> Result<bool, SiftError> {
    Ok(b == 0 || pg(3, b, 0, 12)?[0] != 0)
}

#[inline]
pub(crate) fn bms_singleton_member(b: u64) -> Result<i32, SiftError> {
    Ok(pg(3, b, 0, 14)?[0] as i32)
}

#[inline]
pub(crate) fn bms_add_range(lo: i32, hi: i32) -> Result<u64, SiftError> {
    Ok(pg(3, lo as i64 as u64, hi as i64 as u64, 15)?[0])
}

#[inline]
pub(crate) fn bms_equal(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(pg(3, a, b, 16)?[0] != 0)
}

#[inline]
pub(crate) fn expr_eq(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(pg(6, a, b, 1)?[0] != 0)
}

#[inline]
pub(crate) fn copy_obj(a: u64) -> Result<u64, SiftError> {
    Ok(pg(6, a, 0, 2)?[0])
}

#[inline]
pub(crate) fn expr_type_mod_coll(n: u64) -> Result<(u32, i32, u32), SiftError> {
    let r = pg(6, n, 0, 0)?;
    Ok((r[0] as u32, r[1] as i64 as i32, r[2] as u32))
}

#[inline]
pub(crate) fn rte_fetch(root: u64, rti: u32) -> Result<u64, SiftError> {
    Ok(pg(10, root, u64::from(rti), 9)?[0])
}

#[inline]
pub(crate) fn rel_at(root: u64, rti: i32) -> Result<u64, SiftError> {
    Ok(pg(10, root, 0, 100 + rti)?[0])
}

#[inline]
pub(crate) fn guc_snapshot() -> Result<(u64, i32, i32, usize), SiftError> {
    let r = exec(1, 0, 0, 0, &[])?;
    Ok((r[0], r[1] as i64 as i32, r[2] as i64 as i32, r[3] as usize))
}

#[inline]
pub(crate) fn cost_snapshot() -> Result<(f64, f64, f64, f64, f64, f64), SiftError> {
    let a = exec(1, 0, 1, 0, &[])?;
    let b = exec(1, 0, 2, 0, &[])?;
    Ok((
        f64::from_bits(a[0]),
        f64::from_bits(a[1]),
        f64::from_bits(a[2]),
        f64::from_bits(a[3]),
        f64::from_bits(b[0]),
        f64::from_bits(b[1]),
    ))
}

#[inline]
pub(crate) fn cstr_to_pg(s: &str) -> Result<*mut c_char, SiftError> {
    let mut bytes = Vec::with_capacity(s.len() + 1);
    bytes.extend_from_slice(s.as_bytes());
    bytes.push(0);
    Ok(u2p(cat(1, p2u(bytes.as_ptr()), 9, 0, &[])?[0]))
}

#[inline]
pub(crate) fn collect_rtis(bms: u64) -> Result<Vec<i32>, SiftError> {
    let mut out = Vec::with_capacity(bms_count(bms)?.max(0) as usize);
    let mut r = bms_next(bms, -1)?;
    while r >= 0 {
        out.push(r);
        r = bms_next(bms, r)?;
    }
    Ok(out)
}

#[inline]
pub(crate) fn pg_alloc_typed<T>(n: usize, zero: bool) -> Result<*mut T, SiftError> {
    let bytes = n.max(1) * core::mem::size_of::<T>();
    let cur = exec(1, 0, 0, 1, &[])?[0];
    let p = exec(1, cur, if zero { 5 } else { 4 }, 1, &[bytes as u64])?[0];
    Ok(u2p(p))
}

#[inline]
pub(crate) fn pg_free(ptr: u64) -> Result<(), SiftError> {
    if ptr != 0 {
        let _ = cat(1, ptr, 12, 0, &[])?;
    }
    Ok(())
}

/// Allocates a PG `Const` matching `DATEOID` or 8-byte `TIMESTAMP`/`TIMESTAMPTZ`.
pub(crate) fn make_time_const(ty: u32, v: i64) -> Result<u64, SiftError> {
    let is_date = ty == 1082;
    let len = if is_date { 4u64 } else { 8u64 };
    let datum = if is_date {
        (v as i32) as i64 as u64
    } else {
        v as u64
    };
    Ok(cat(1, u64::from(ty), 1, 0, &[0, len, datum, 0, 1, u64::MAX])?[0])
}

/// Copies a PG `text` datum into a Rust `String` and frees the temporary C string.
pub(crate) fn text_datum_to_string(d: u64) -> Result<String, SiftError> {
    let ptr = cat(4, d, 0, 0, &[])?[0];
    // SAFETY: `TextDatumGetCString` returns a palloc'd NUL-terminated string.
    let s = unsafe { crate::guard::cstr_or_empty(u2p::<c_char>(ptr)) }.to_owned();
    pg_free(ptr)?;
    Ok(s)
}

#[inline]
pub(crate) fn table_open(oid: u32, lock: u64) -> Result<*mut c_void, SiftError> {
    Ok(u2p(cat(3, u64::from(oid), 0, 0, &[lock])?[0]))
}

#[inline]
pub(crate) fn table_close(rel: *mut c_void, lock: u64) -> Result<(), SiftError> {
    if !rel.is_null() {
        let _ = cat(3, p2u(rel), 6, 0, &[lock])?;
    }
    Ok(())
}

#[inline]
pub(crate) fn index_open(oid: u32, lock: u64) -> Result<*mut c_void, SiftError> {
    Ok(u2p(cat(3, u64::from(oid), 1, 0, &[lock])?[0]))
}

#[inline]
pub(crate) fn index_close(rel: *mut c_void, lock: u64) -> Result<(), SiftError> {
    if !rel.is_null() {
        let _ = cat(3, p2u(rel), 7, 0, &[lock])?;
    }
    Ok(())
}

#[inline]
pub(crate) fn get_atttype(relid: u32, attno: i16) -> Result<u32, SiftError> {
    Ok(cat(3, u64::from(relid), 2, 1, &[attno as i64 as u64])?[0] as u32)
}

/// Extracts `(op_info, lhs_var, rhs_var, lhs_v0, rhs_v0)` from a 2-arg `OpExpr`
/// whose operands strip cleanly to plain level-0, non-nulling `Var`s.
pub(crate) fn extract_plain_var_op2(
    op_node: u64,
) -> Result<Option<([u64; 4], u64, u64, [u64; 4], [u64; 4])>, SiftError> {
    let op = pg(7, op_node, 0, 1)?;
    if list_len(op[0])? != 2 {
        return Ok(None);
    }
    let (at, a) = strip_relabel(list_nth(op[0], 0)?)?;
    let (bt, b) = strip_relabel(list_nth(op[0], 1)?)?;
    if at != 1 || bt != 1 {
        return Ok(None);
    }
    let a0 = pg(4, a, 0, 0)?;
    let b0 = pg(4, b, 0, 0)?;
    if a0[2] != 0 || b0[2] != 0 || !bms_is_empty(a0[3])? || !bms_is_empty(b0[3])? {
        return Ok(None);
    }
    Ok(Some((op, a, b, a0, b0)))
}

/// Shared context for auxiliary-relation scope search (`try_periods`, `try_list_cube`).
pub(crate) struct TryAuxCtx {
    pub(crate) scope: *const c_void,
    pub(crate) root: *mut c_void,
    pub(crate) input_rel: *mut c_void,
    pub(crate) out: *mut c_void,
    pub(crate) extra: *mut c_void,
    pub(crate) semi: *const crate::agg_plan_ffi::scope_abi::CSiftScopeSemi,
}

/// Shared zero-initialized `CScopePlan` builder for auxiliary relation drivers.
pub(crate) fn init_aux_scope_plan(
    tc: &TryAuxCtx,
    fact_rti: i32,
    pairs_rti: i32,
    is_outer: bool,
) -> Result<crate::agg_plan_ffi::scope_abi::CScopePlan, SiftError> {
    // SAFETY: `tc.semi` is valid for the duration of the search; `CScopePlan` is valid zeroed.
    let semi = unsafe { &*tc.semi };
    let mut p: crate::agg_plan_ffi::scope_abi::CScopePlan =
        unsafe { core::mem::MaybeUninit::zeroed().assume_init() };
    p.scope = tc.scope;
    p.root = tc.root;
    p.fact = u2p(rel_at(p2u(tc.root), fact_rti)?);
    p.pairs = u2p(rel_at(p2u(tc.root), pairs_rti)?);
    p.outer = is_outer;
    p.folded = semi.folded;
    p.folded_member_att = semi.folded_att;
    Ok(p)
}

/// Constructs a PG `text` `Const` node from a NUL-terminated C string.
pub(crate) fn make_text_const_cstr(key_ptr: *const c_char, coll: u64) -> Result<u64, SiftError> {
    let kd = cat(4, p2u(key_ptr), 1, 0, &[])?[0];
    Ok(cat(1, 25, 1, 0, &[coll, u64::MAX, kd, 0, 0, u64::MAX])?[0])
}

/// Shared guarded helper for `walk_out_exprs` wrappers in `scope_lookup_graph` / `scope_plan_ext_ffi`.
pub(crate) unsafe fn walk_plan_outs(
    p: *mut crate::agg_plan_ffi::scope_abi::CScopePlan,
    out: *mut c_void,
    extra: *mut c_void,
    count: impl FnOnce(&crate::agg_plan_ffi::scope_abi::CScopePlan) -> c_int,
    walk: impl FnOnce(
        *mut crate::agg_plan_ffi::scope_abi::CScopePlan,
        *mut c_void,
        *mut c_void,
    ) -> Result<bool, SiftError>,
) -> bool {
    let mut ok = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: caller passes valid `CScopePlan`.
        let Some(plan) = (unsafe { p.as_ref() }) else {
            return Ok(());
        };
        ok = if count(plan) == 0 {
            true
        } else {
            walk(p, out, extra)?
        };
        Ok(())
    });
    ok
}
