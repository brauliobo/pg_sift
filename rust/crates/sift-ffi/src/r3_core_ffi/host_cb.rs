//! Shared `SIFT_HOST_TRY`-guarded PostgreSQL host callback plumbing for `r3_core_ffi`.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try_uninit;

/// Generic PostgreSQL host callback signature guarded by `SIFT_HOST_TRY` in C.
pub type PgOpCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: i64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// `SIFT_HOST_TRY`-guarded host callback taking two node slices.
pub type PgSliceCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: i64,
    s1: *const u64,
    n1: c_int,
    s2: *const u64,
    n2: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Reusable thin host handle forwarding opcodes to a C `SIFT_HOST_TRY` dispatcher.
#[derive(Copy, Clone, Debug)]
pub struct PgHost {
    pub ctx: *mut c_void,
    pub cb: PgOpCb,
}

impl PgHost {
    #[inline]
    pub const fn new(ctx: *mut c_void, cb: PgOpCb) -> Self {
        Self { ctx, cb }
    }

    #[inline]
    pub fn call(&self, op: u32, a: u64, b: u64, c: i64) -> Result<u64, SiftError> {
        let mut out = 0u64;
        host_try_uninit(|eb| {
            // SAFETY: caller ensures `self.ctx` and `self.cb` stay valid for this FFI call.
            unsafe { (self.cb)(self.ctx, op, a, b, c, &mut out, eb) }
        })?;
        Ok(out)
    }

    #[inline]
    pub fn call_slice(
        &self,
        cb: PgSliceCb,
        op: u32,
        a: u64,
        b: u64,
        c: i64,
        s: [&[u64]; 2],
    ) -> Result<u64, SiftError> {
        let [s1, s2] = s;
        let mut out = 0u64;
        host_try_uninit(|eb| {
            // SAFETY: the slices outlive the call and the caller keeps `self.ctx` and `cb` valid.
            unsafe {
                cb(
                    self.ctx,
                    op,
                    a,
                    b,
                    c,
                    s1.as_ptr(),
                    s1.len() as c_int,
                    s2.as_ptr(),
                    s2.len() as c_int,
                    &mut out,
                    eb,
                )
            }
        })?;
        Ok(out)
    }

    #[inline]
    pub fn call_bool(&self, op: u32, a: u64, b: u64, c: i64) -> Result<bool, SiftError> {
        Ok(self.call(op, a, b, c)? != 0)
    }

    #[inline]
    pub fn call_i64(&self, op: u32, a: u64, b: u64, c: i64) -> Result<i64, SiftError> {
        Ok(self.call(op, a, b, c)? as i64)
    }
}

unsafe extern "C" {
    pub fn sift_agg_pg_host_op(
        op: u32,
        a: u64,
        b: u64,
        c: i64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_agg_pg_host_slice(
        op: u32,
        a: u64,
        b: u64,
        c: i64,
        s1: *const u64,
        n1: c_int,
        s2: *const u64,
        n2: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_agg_pg_children(
        node: u64,
        kind: c_int,
        flags: c_int,
        skip_const_list: bool,
        out: *mut u64,
        cap: c_int,
        n_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Calls the shared `SIFT_HOST_TRY`-guarded PG AST/catalog primitive host (`src/agg/inset/host.c`).
#[inline]
pub fn pg_op(op: u32, a: u64, b: u64, c: i64) -> Result<u64, SiftError> {
    let mut out = 0u64;
    host_try_uninit(|eb| {
        // SAFETY: `sift_agg_pg_host_op` is `SIFT_HOST_TRY`-guarded and writes to `out`.
        unsafe { sift_agg_pg_host_op(op, a, b, c, &mut out, eb) }
    })?;
    Ok(out)
}

#[inline]
pub fn pg_bool(op: u32, a: u64, b: u64, c: i64) -> Result<bool, SiftError> {
    Ok(pg_op(op, a, b, c)? != 0)
}

#[inline]
pub fn pg_i64(op: u32, a: u64, b: u64, c: i64) -> Result<i64, SiftError> {
    Ok(pg_op(op, a, b, c)? as i64)
}

/// Calls the shared slice-taking PG AST primitive host (`src/agg/inset/host.c`).
#[inline]
pub fn pg_slice(op: u32, a: u64, b: u64, c: i64, s1: &[u64], s2: &[u64]) -> Result<u64, SiftError> {
    let mut out = 0u64;
    host_try_uninit(|eb| {
        // SAFETY: slices are valid for their lengths and `sift_agg_pg_host_slice` is `SIFT_HOST_TRY`-guarded.
        unsafe {
            sift_agg_pg_host_slice(
                op,
                a,
                b,
                c,
                s1.as_ptr(),
                s1.len() as c_int,
                s2.as_ptr(),
                s2.len() as c_int,
                &mut out,
                eb,
            )
        }
    })?;
    Ok(out)
}

/// Collects direct child pointers of a PG AST node (`kind`: 0=expr, 1=query, 2=rte, 3=rtable).
pub fn pg_children(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
) -> Result<Vec<u64>, SiftError> {
    if node == 0 {
        return Ok(Vec::new());
    }
    let mut stack = [0u64; 32];
    let mut n: c_int = 0;
    host_try_uninit(|eb| {
        // SAFETY: `stack` has capacity 32 and `sift_agg_pg_children` is `SIFT_HOST_TRY`-guarded.
        unsafe {
            sift_agg_pg_children(
                node,
                kind,
                flags,
                skip_const_list,
                stack.as_mut_ptr(),
                stack.len() as c_int,
                &mut n,
                eb,
            )
        }
    })?;
    let total = n.max(0) as usize;
    if total <= stack.len() {
        return Ok(stack[..total].to_vec());
    }
    let mut buf = vec![0u64; total];
    let mut n2: c_int = 0;
    host_try_uninit(|eb| {
        // SAFETY: `buf` has capacity `total` and `sift_agg_pg_children` is `SIFT_HOST_TRY`-guarded.
        unsafe {
            sift_agg_pg_children(
                node,
                kind,
                flags,
                skip_const_list,
                buf.as_mut_ptr(),
                buf.len() as c_int,
                &mut n2,
                eb,
            )
        }
    })?;
    buf.truncate((n2.max(0) as usize).min(buf.len()));
    Ok(buf)
}
