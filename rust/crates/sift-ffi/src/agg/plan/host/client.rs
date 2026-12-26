//! Unified `SIFT_HOST_TRY`-guarded PG leaf host client (`sift_ap_query` /
//! `sift_ap_op`) shared by all planner and plan-bridge
//! Rust modules (`agg::plan`, `agg::plan`, `agg::plan`,
//! `flip6_planner`, `agg::plan`, `r3_apc_ffi`, `agg::plan`, `agg::plan::unnest`).

#![allow(dead_code)]

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;

/// C-ABI argument carrier matching `SiftApArgs` in `src/host_pg/agg_plan_pg.h`
/// (and layout-identical to `SiftPbLeafArgs`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftApArgs {
    pub p: [*mut c_void; 8],
    pub u: [u64; 8],
    pub i: [i64; 4],
    pub d: [f64; 6],
}

impl SiftApArgs {
    #[inline]
    pub(crate) fn with_p(mut self, v: &[*mut c_void]) -> Self {
        self.p[..v.len()].copy_from_slice(v);
        self
    }
    #[inline]
    pub(crate) fn with_u(mut self, v: &[u64]) -> Self {
        self.u[..v.len()].copy_from_slice(v);
        self
    }
    #[inline]
    pub(crate) fn with_i(mut self, v: &[i64]) -> Self {
        self.i[..v.len()].copy_from_slice(v);
        self
    }
    #[inline]
    pub(crate) fn with_d(mut self, v: &[f64]) -> Self {
        self.d[..v.len()].copy_from_slice(v);
        self
    }
}

impl Default for SiftApArgs {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            u: [0; 8],
            i: [0; 4],
            d: [0.0; 6],
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_ap_query(op: u32, a: *mut SiftApArgs) -> u64;
    pub(crate) fn sift_ap_op(op: u32, a: *mut SiftApArgs, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_ap_try_fn(
        sig: u32,
        fn_ptr: *mut c_void,
        a: *const u64,
        na: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Calls a C function pointer safely inside `sift_ap_try_fn`'s `SIFT_HOST_TRY`.
#[inline]
pub(crate) fn try_fn(sig: u32, fn_ptr: *mut c_void, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    host_try(|eb| {
        // SAFETY: `sift_ap_try_fn` wraps the call in `SIFT_HOST_TRY`.
        unsafe {
            sift_ap_try_fn(
                sig,
                fn_ptr,
                args.as_ptr(),
                args.len() as c_int,
                out.as_mut_ptr(),
                eb,
            )
        }
    })?;
    Ok(out)
}

/// Convenience wrapper returning the primary `u64` result of `try_fn`.
#[inline]
pub(crate) fn tfn(sig: u32, fn_ptr: *mut c_void, args: &[u64]) -> Result<u64, SiftError> {
    Ok(try_fn(sig, fn_ptr, args)?[0])
}

/// Calls a pure non-throwing PG struct/list/bms/GUC query in `agg_plan_pg_a.c`.
#[inline]
pub(crate) fn ap_q(op: u32, a: &mut SiftApArgs) -> u64 {
    // SAFETY: `sift_ap_query` performs only non-throwing field/list/bms/GUC reads.
    unsafe { sift_ap_query(op, a as *mut SiftApArgs) }
}

/// Calls a throwing PG C-API leaf inside `sift_ap_op`'s single `SIFT_HOST_TRY`.
#[inline]
pub(crate) fn ap_op(op: u32, a: &mut SiftApArgs) -> Result<(), SiftError> {
    if (300..=306).contains(&op) && crate::agg::plan::host::scope::handle(op, a)? {
        return Ok(());
    }
    if (400..=409).contains(&op) && crate::agg::plan::host::exec::handle(op, a)? {
        return Ok(());
    }
    ap_op_raw(op, a)
}

/// Calls `sift_ap_op` directly in C (used by `ap_host_d`/`ap_host_e` fallbacks).
#[inline]
pub(crate) fn ap_op_raw(op: u32, a: &mut SiftApArgs) -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: `a` and `eb` are valid writable pointers; `sift_ap_op` wraps PG in `SIFT_HOST_TRY`.
        unsafe { sift_ap_op(op, a as *mut SiftApArgs, eb) }
    })
}

/// Reads field `id` from C struct `p` via `ap_fds[]`.
#[inline]
pub(crate) fn fd_get(p: *const c_void, id: u16) -> u64 {
    if p.is_null() {
        return 0;
    }
    let mut a = SiftApArgs::default();
    a.p[0] = p.cast_mut();
    a.u[0] = u64::from(id);
    ap_q(1, &mut a)
}

/// Writes `val` to field `id` of C struct `p` via `ap_fds[]`.
#[inline]
pub(crate) fn fd_set(p: *mut c_void, id: u16, val: u64) {
    if p.is_null() {
        return;
    }
    let mut a = SiftApArgs::default();
    a.p[0] = p;
    a.u[0] = u64::from(id);
    a.u[1] = val;
    ap_q(2, &mut a);
}

/// Returns the byte address of field `id` within C struct `p`.
#[inline]
pub(crate) fn fd_addr(p: *mut c_void, id: u16) -> *mut c_void {
    if p.is_null() {
        return ptr::null_mut();
    }
    let mut a = SiftApArgs::default();
    a.p[0] = p;
    a.u[0] = u64::from(id);
    ap_q(3, &mut a) as usize as *mut c_void
}

/// Reads up to 8 fields of C struct `p` in a single FFI call.
#[inline]
pub(crate) fn fd_batch<const N: usize>(p: *const c_void, ids: [u16; N]) -> [u64; N] {
    let mut out = [0u64; N];
    if p.is_null() || N == 0 {
        return out;
    }
    let mut a = SiftApArgs::default();
    a.p[0] = p.cast_mut();
    a.i[0] = N as i64;
    for k in 0..N.min(8) {
        a.u[k] = u64::from(ids[k]);
    }
    ap_q(4, &mut a);
    for k in 0..N.min(8) {
        out[k] = a.u[k];
    }
    out
}

/// Writes up to 4 `(field_id, value)` pairs of C struct `p` in a single FFI call.
#[inline]
pub(crate) fn fd_set_batch<const N: usize>(p: *mut c_void, pairs: [(u16, u64); N]) {
    if p.is_null() || N == 0 {
        return;
    }
    let mut a = SiftApArgs::default();
    a.p[0] = p;
    a.i[0] = N as i64;
    for k in 0..N.min(4) {
        a.u[2 * k] = u64::from(pairs[k].0);
        a.u[2 * k + 1] = pairs[k].1;
    }
    ap_q(5, &mut a);
}

/// Raw C array element read/write helper.
#[inline]
pub(crate) fn arr_rw(base: *mut c_void, elem_sz: u64, idx: u64, wr: bool, val_or_sgn: u64) -> u64 {
    if base.is_null() {
        return 0;
    }
    let mut a = SiftApArgs::default();
    a.p[0] = base;
    a.u[0] = elem_sz;
    a.u[1] = idx;
    a.u[2] = u64::from(wr);
    a.u[3] = val_or_sgn;
    ap_q(6, &mut a)
}

/// Returns `(raw_tag, ast_tag, plan_tag, path_tag)` for PG `Node *n`.
#[inline]
pub(crate) fn node_tags(n: *const c_void, strip_relabel: bool) -> (u32, u8, u8, u8, *mut c_void) {
    if n.is_null() {
        return (0, 0, 0, 0, ptr::null_mut());
    }
    let mut a = SiftApArgs::default();
    a.p[0] = n.cast_mut();
    a.i[0] = i64::from(strip_relabel);
    ap_q(7, &mut a);
    (
        a.u[0] as u32,
        a.u[1] as u8,
        a.u[2] as u8,
        a.u[3] as u8,
        a.p[1],
    )
}

/// Pure non-throwing `List` read (`sub`: 0=len, 1=nth, 2=nth_int, 3=nth_oid, 4=set_nth, 5=nth_addr, 6=mem_ptr, 7=mem_int, 8=mem_oid).
#[inline]
pub(crate) fn list_q(sub: u64, l: *const c_void, idx: i64, p1: *mut c_void, u1: u64) -> u64 {
    let mut a = SiftApArgs::default();
    a.p[0] = l.cast_mut();
    a.p[1] = p1;
    a.u[0] = sub;
    a.u[1] = u1;
    a.i[0] = idx;
    ap_q(8, &mut a)
}

/// Copies the cells of a pointer `List` (`NIL` is empty).
#[inline]
pub(crate) fn ptr_list_vec(l: *const c_void) -> Vec<u64> {
    let n = list_q(0, l, 0, ptr::null_mut(), 0) as usize;
    if n == 0 {
        return Vec::new();
    }
    let cells = list_q(5, l, 0, ptr::null_mut(), 0) as usize as *const u64;
    // SAFETY: a non-empty pointer `List` stores `n` contiguous 8-byte cells from cell 0.
    unsafe { core::slice::from_raw_parts(cells, n) }.to_vec()
}

/// Pure non-throwing `Bitmapset` read (`sub`: 0=empty, 1=num, 2=is_member, 3=next, 4=singleton, 5=get_singleton, 6=eq, 7=subset, 8=overlap, 9=membership).
#[inline]
pub(crate) fn bms_q(sub: u64, b0: *const c_void, b1: *const c_void, i0: i64) -> u64 {
    let mut a = SiftApArgs::default();
    a.p[0] = b0.cast_mut();
    a.p[1] = b1.cast_mut();
    a.u[0] = sub;
    a.i[0] = i0;
    ap_q(9, &mut a)
}

/// Throwing `List` mutation (`op 1`) returning resulting `p[0]` or `u[0]`.
#[inline]
pub(crate) fn list_op(
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
    i0: i64,
    u1: u64,
) -> Result<SiftApArgs, SiftError> {
    let mut a = SiftApArgs::default();
    a.p[0] = p0;
    a.p[1] = p1;
    a.u[0] = sub;
    a.u[1] = u1;
    a.i[0] = i0;
    ap_op(1, &mut a)?;
    Ok(a)
}

/// Throwing `Bitmapset` mutation (`op 2`) returning resulting `*mut c_void`.
#[inline]
pub(crate) fn bms_op(
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
    i0: i64,
    i1: i64,
) -> Result<*mut c_void, SiftError> {
    let mut a = SiftApArgs::default();
    a.p[0] = p0;
    a.p[1] = p1;
    a.u[0] = sub;
    a.i[0] = i0;
    a.i[1] = i1;
    ap_op(2, &mut a)?;
    Ok(a.p[0])
}

/// Throwing memory/context op (`op 3`).
#[inline]
pub(crate) fn mem_op(
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    u1: u64,
    u2: u64,
    i0: i64,
) -> Result<*mut c_void, SiftError> {
    let mut a = SiftApArgs::default();
    a.p[0] = p0;
    a.p[1] = p1;
    a.p[2] = p2;
    a.u[0] = sub;
    a.u[1] = u1;
    a.u[2] = u2;
    a.i[0] = i0;
    ap_op(3, &mut a)?;
    Ok(a.p[0])
}

/// Throwing AST predicate / transform (`op 4`).
#[inline]
pub(crate) fn ast_op(
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    u1: u64,
    u2: u64,
    i0: i64,
    i1: i64,
) -> Result<SiftApArgs, SiftError> {
    let mut a = SiftApArgs::default();
    a.p[0] = p0;
    a.p[1] = p1;
    a.p[2] = p2;
    a.u[0] = sub;
    a.u[1] = u1;
    a.u[2] = u2;
    a.i[0] = i0;
    a.i[1] = i1;
    ap_op(4, &mut a)?;
    Ok(a)
}

/// `pull_var_clause(node, flags)`; `flags` are the `PVC_*` constants.
#[inline]
pub(crate) fn pull_vars(node: *mut c_void, flags: c_int) -> Result<*mut c_void, SiftError> {
    let nil = core::ptr::null_mut();
    Ok(ast_op(45, node, nil, nil, 0, 0, i64::from(flags), 0)?.p[0])
}

/// Throwing PG node constructor / shallow copy (`op 6`).
#[inline]
pub(crate) fn make_node_op(a: &mut SiftApArgs) -> Result<*mut c_void, SiftError> {
    ap_op(6, a)?;
    Ok(a.p[0])
}

/// Compiler-computed `sizeof(T)` from `ap_sizes[]` (`ap_q(12)`).
#[inline]
pub(crate) fn struct_size(id: u64) -> u64 {
    let mut a = SiftApArgs::default();
    a.u[0] = id;
    ap_q(12, &mut a)
}
