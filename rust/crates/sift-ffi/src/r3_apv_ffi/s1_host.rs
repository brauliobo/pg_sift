//! Shared PG C-API leaf bridge and central entrypoint dispatcher (`sift_rs_s1_dispatch`)
//! for Slice 1 Rust-driven subsystems (`filter`, `expr`, `gen`, `qual`, `star`, `hybrid`).

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::{host_try, run_ffi};

/// Rust equivalent of `SIFT_RS_CALL` for directly-exported Slice 1 C symbols.
///
/// # Safety
/// Must be called from a PostgreSQL backend/test thread with valid `SiftFfiFrame` support.
#[inline]
pub(crate) unsafe fn s1_pg_call<T>(default: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut out = default;
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and only diverges via
    // `sift_pg_raise_status` after `run_ffi` has returned and dropped all Rust locals.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}

/// Calls `s1_pg_call` returning `*mut c_void` (null default on unreachable error path).
///
/// # Safety
/// Same as [`s1_pg_call`].
#[inline]
pub(crate) unsafe fn s1_pg_ptr(f: impl FnOnce() -> Result<u64, SiftError>) -> *mut c_void {
    // SAFETY: caller upholds `s1_pg_call` contract.
    unsafe { s1_pg_call(0u64, f) as usize as *mut c_void }
}

/// Generic PG `expression_tree_mutator` callback trampoline (`op 105`).
#[inline]
pub(crate) fn s1_tree_mut(node: u64, entry: u32, arg: u64, mode: i64) -> Result<u64, SiftError> {
    Ok(s1_ast_6(105, [node, u64::from(entry), arg, 0, 0, 0], mode, 0)?[0])
}

/// Generic PG `Bitmapset` / `List` / var-extraction leaf (`op 106`).
#[inline]
pub(crate) fn s1_bms(sub: i64, a0: u64, a1: u64, i1: i64) -> Result<u64, SiftError> {
    Ok(s1_ast_6(106, [a0, a1, 0, 0, 0, 0], sub, i1)?[0])
}

/// Returns PG-version-portable `(INNER_VAR, OUTER_VAR, INDEX_VAR)` as `u32`s
/// (65000/65001/65002 on PG 17; -2/-1/-3 as `u32` on PG 18+).
#[inline]
pub(crate) fn s1_special_vars() -> Result<(u32, u32, u32), SiftError> {
    static VARS: std::sync::OnceLock<(u32, u32, u32)> = std::sync::OnceLock::new();
    if let Some(&v) = VARS.get() {
        return Ok(v);
    }
    let out = s1_ast_6(11, [0; 6], 0, 0)?;
    let v = ((out[1] & 0xffff_ffff) as u32, (out[1] >> 32) as u32, out[2] as u32);
    let _ = VARS.set(v);
    Ok(v)
}

/// C-ABI envelope matching `S1Io` (`src/host_pg/agg_plan_leaf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct S1Io {
    pub a: [u64; 6],
    pub i: [i64; 4],
    pub f: [f64; 4],
    pub out: [u64; 4],
}

unsafe extern "C" {
    fn sift_s1_ast_leaf(op: u32, io: *mut S1Io, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_s1_exec_leaf(op: u32, io: *mut S1Io, err: *mut SiftErrBuf) -> SiftStatus;
}

/// Calls a flat PG AST/Catalog/Planner leaf primitive in `agg_plan_leaf_ast.c`.
#[inline]
pub(crate) fn s1_ast(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    host_try(|eb| {
        // SAFETY: `io` and `eb` are valid writable pointers; leaf wraps PG in `SIFT_HOST_TRY`.
        unsafe { sift_s1_ast_leaf(op, io as *mut S1Io, eb) }
    })?;
    Ok(io.out[0])
}

/// Convenience helper invoking `s1_ast` with 6 `u64` args and 2 `i64` args.
#[inline]
pub(crate) fn s1_ast_6(op: u32, a: [u64; 6], i0: i64, i1: i64) -> Result<[u64; 4], SiftError> {
    let mut io = S1Io {
        a,
        i: [i0, i1, 0, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_ast(op, &mut io)?;
    Ok(io.out)
}

/// Convenience helper invoking `s1_ast` with up to 4 `u64` args and 1 `i64` arg.
#[inline]
pub(crate) fn s1_ast_q(
    op: u32,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    i0: i64,
) -> Result<[u64; 4], SiftError> {
    s1_ast_6(op, [a0, a1, a2, a3, 0, 0], i0, 0)
}

/// Calls a flat PG Executor/Slot/Relation/DSM leaf primitive in `agg_plan_leaf_exec.c`.
#[inline]
pub(crate) fn s1_exec(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    host_try(|eb| {
        // SAFETY: `io` and `eb` are valid writable pointers; leaf wraps PG in `SIFT_HOST_TRY`.
        unsafe { sift_s1_exec_leaf(op, io as *mut S1Io, eb) }
    })?;
    Ok(io.out[0])
}

/// Convenience helper invoking `s1_exec` with 6 `u64` args and 2 `i64` args.
#[inline]
pub(crate) fn s1_exec_6(op: u32, a: [u64; 6], i0: i64, i1: i64) -> Result<[u64; 4], SiftError> {
    let mut io = S1Io {
        a,
        i: [i0, i1, 0, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_exec(op, &mut io)?;
    Ok(io.out)
}

/// Convenience helper invoking `s1_exec` with up to 4 `u64` args and 1 `i64` arg.
#[inline]
pub(crate) fn s1_exec_q(
    op: u32,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    i0: i64,
) -> Result<[u64; 4], SiftError> {
    s1_exec_6(op, [a0, a1, a2, a3, 0, 0], i0, 0)
}

/// Composable PG AST constructors backed by `sift_s1_ast_leaf(100..=104)`.
pub(crate) fn pg_make_const(
    ty: u32,
    val: u64,
    typmod: i32,
    len: i32,
    isnull: bool,
    byval: bool,
    collid: u32,
    num_from_i64: bool,
) -> Result<u64, SiftError> {
    Ok(s1_ast_6(
        100,
        [
            u64::from(ty),
            val,
            u64::from(isnull),
            u64::from(byval),
            u64::from(collid),
            u64::from(num_from_i64),
        ],
        i64::from(typmod),
        i64::from(len),
    )?[0])
}

pub(crate) fn pg_make_null_const(ty: u32, typmod: i32, collid: u32) -> Result<u64, SiftError> {
    pg_make_const(ty, 0, typmod, -1, true, false, collid, false)
}

pub(crate) fn pg_make_i64_const(v: i64) -> Result<u64, SiftError> {
    pg_make_const(20, v as u64, -1, 8, false, true, 0, false)
}

pub(crate) fn pg_make_i32_const(v: i32) -> Result<u64, SiftError> {
    pg_make_const(23, v as u32 as u64, -1, 4, false, true, 0, false)
}

pub(crate) fn pg_make_zero_const(ty: u32) -> Result<u64, SiftError> {
    if ty == 20 {
        pg_make_i64_const(0)
    } else {
        pg_make_const(1700, 0, -1, -1, false, false, 0, true)
    }
}

pub(crate) fn pg_make_op(
    opno: u32,
    restype: u32,
    l: u64,
    r: u64,
    collid: u32,
    name: Option<&'static core::ffi::CStr>,
    lt: u32,
    rt: u32,
) -> Result<u64, SiftError> {
    let nptr = name.map_or(0, |s| s.as_ptr() as usize as u64);
    Ok(s1_ast_6(
        102,
        [u64::from(opno), u64::from(restype), l, r, u64::from(collid), nptr],
        i64::from(lt),
        i64::from(rt),
    )?[0])
}

pub(crate) fn pg_make_node(kind: i64, a: [u64; 6], i1: i64) -> Result<u64, SiftError> {
    Ok(s1_ast_6(103, a, kind, i1)?[0])
}

pub(crate) fn pg_list_op(kind: i64, a: [u64; 6]) -> Result<u64, SiftError> {
    Ok(s1_ast_6(104, a, kind, 0)?[0])
}

fn run_s1(
    entry: u32,
    io: *mut S1Io,
    err: *mut SiftErrBuf,
    f: impl FnOnce(u32, &mut S1Io) -> Result<(), SiftError>,
) -> SiftStatus {
    // SAFETY: caller upholds `err` contract for `run_ffi` and `io` is valid.
    unsafe {
        run_ffi(err, || {
            let r = io.as_mut().ok_or_else(|| SiftError::InvalidParam {
                msg: "s1_dispatch: null io".into(),
            })?;
            f(entry, r)
        })
    }
}

macro_rules! s1_ep {
    ($name:ident, $target:expr) => {
        /// Per-subsystem Slice 1 C->Rust dispatcher (`SIFT_RS_CALL`-guarded on the C side).
        ///
        /// # Safety
        /// `io` must be a valid writable `S1Io` pointer; `err` null or valid writable `SiftErrBuf`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(
            entry: u32,
            io: *mut S1Io,
            err: *mut SiftErrBuf,
        ) -> SiftStatus {
            run_s1(entry, io, err, $target)
        }
    };
}

s1_ep!(sift_rs_s1_expr, super::s1_expr::dispatch);
s1_ep!(sift_rs_s1_gen, crate::r3_agv_ffi::s1_gen::dispatch);
s1_ep!(sift_rs_s1_qual, crate::r3_apc_ffi::s1_qual::dispatch);
s1_ep!(sift_rs_s1_qual_jsonb, crate::r3_apc_ffi::s1_qual_jsonb::dispatch);
s1_ep!(sift_rs_s1_star_leaves, crate::flip6_planner::star_leaves_ffi::dispatch);
s1_ep!(sift_rs_s1_star_plan, crate::flip6_planner::s1_star_plan::dispatch);
s1_ep!(sift_rs_s1_hybrid_plan, crate::r3_apc_ffi::s1_hybrid_plan::dispatch);
s1_ep!(sift_rs_s1_hybrid_store, crate::r3_apc_ffi::s1_hybrid_store::dispatch);
s1_ep!(sift_rs_s1_hybrid_exec, crate::r3_apc_ffi::s1_hybrid_exec::dispatch);
