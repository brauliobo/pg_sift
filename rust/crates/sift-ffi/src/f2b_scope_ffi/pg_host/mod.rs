//! Unified PostgreSQL host boundary for `f2b_scope_ffi`, backed by the thin
//! flat `SIFT_HOST_TRY` C dispatchers (`src/host_pg/f2_scope_pg_{a,b,test}.c`)
//! plus direct Rust module calls inside `sift_f2s_host_try`.

pub mod abs_ops;
pub mod abs_ops_2;
pub mod abs_ops_3;
pub mod bridge_ops;
pub mod bridge_ops_2;
pub mod bridge_ops_3;
pub mod flip_ops;
pub mod leaves_a;
pub mod leaves_a_2;
pub mod leaves_a_3;
pub mod leaves_a_4;
pub mod leaves_b;
pub mod leaves_b_2;
pub mod leaves_b_3;
pub mod leaves_b_4;
pub mod lin_ops;
pub mod lin_ops_2;
pub mod lin_ops_3;
pub mod pred_ops;
pub mod probe_ops;
pub mod probe_ops_2;
pub mod probe_ops_3;
#[cfg(feature = "testing")]
pub mod test_sql;
#[cfg(feature = "testing")]
pub mod test_sql_2;

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

pub(crate) use abs_ops::*;
pub(crate) use abs_ops_2::*;
pub(crate) use abs_ops_3::*;
pub(crate) use bridge_ops::*;
pub(crate) use bridge_ops_2::*;
pub(crate) use bridge_ops_3::*;
pub(crate) use flip_ops::*;
pub(crate) use leaves_a::*;
pub(crate) use leaves_a_2::*;
pub(crate) use leaves_a_3::*;
pub(crate) use leaves_a_4::*;
pub(crate) use leaves_b::*;
pub(crate) use leaves_b_2::*;
pub(crate) use leaves_b_3::*;
pub(crate) use leaves_b_4::*;
pub(crate) use lin_ops::*;
pub(crate) use lin_ops_2::*;
pub(crate) use lin_ops_3::*;
pub(crate) use pred_ops::*;
pub(crate) use probe_ops::*;
pub(crate) use probe_ops_2::*;
pub(crate) use probe_ops_3::*;
#[cfg(feature = "testing")]
pub(crate) use test_sql::sift_pg_w6a_md5_hex;

/// Unified argument carrier matching `typedef struct F2ScopeArgs` in
/// `src/host_pg/f2_scope_pg_{a,b,test}.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct F2ScopeArgs {
    pub p: [*mut c_void; 10],
    pub u: [u64; 8],
    pub i: [i64; 4],
}

impl Default for F2ScopeArgs {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 10],
            u: [0; 8],
            i: [0; 4],
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_f2s_host_try(
        f: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2s_phase_visit(id: u32);
    pub(crate) fn sift_f2s_pg_query(op: u32, a: *mut F2ScopeArgs) -> u64;
    pub(crate) fn sift_f2s_pg_op_a(
        op: u32,
        a: *mut F2ScopeArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2s_pg_op_b(
        op: u32,
        a: *mut F2ScopeArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_col_meta_read(
        rel: *mut c_void,
    ) -> sift_f2_manifest::wire::SiftColMetaPageData;
    pub(crate) fn sift_scope_am_pairs(index: *mut c_void) -> *const core::ffi::c_char;
    #[cfg(feature = "testing")]
    pub(crate) fn sift_f2s_pg_test_op(
        op: u32,
        a: *mut F2ScopeArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Executes a closure statically verified to have zero `Drop` glue inside
/// `SIFT_HOST_TRY`/`SIFT_HOST_CATCH` so any nested PG `ereport(ERROR)` is
/// converted into `SiftStatus` + `SiftErrBuf` without crossing Rust `Drop` frames.
#[inline]
pub(crate) unsafe fn host_try_copy<F: FnOnce()>(f: F, err: *mut SiftErrBuf) -> SiftStatus {
    const { assert!(!core::mem::needs_drop::<F>()) };
    unsafe extern "C" fn tramp<F: FnOnce()>(arg: *mut c_void) {
        let f = unsafe { ptr::read(arg.cast::<F>()) };
        f();
    }
    let f = core::mem::ManuallyDrop::new(f);
    unsafe { sift_f2s_host_try(tramp::<F>, (&raw const f).cast_mut().cast(), err) }
}

#[inline]
pub(crate) unsafe fn pg_q(op: u32, a: &mut F2ScopeArgs) -> u64 {
    unsafe { sift_f2s_pg_query(op, a) }
}

#[inline]
pub(crate) unsafe fn pg_q0(op: u32, sub: u64) -> u64 {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    unsafe { sift_f2s_pg_query(op, &mut a) }
}

#[inline]
pub(crate) unsafe fn pg_q_p(op: u32, sub: u64, p0: *mut c_void) -> u64 {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    a.p[0] = p0;
    unsafe { sift_f2s_pg_query(op, &mut a) }
}

#[inline]
pub(crate) unsafe fn pg_a(op: u32, a: &mut F2ScopeArgs, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_f2s_pg_op_a(op, a, err) }
}

#[inline]
pub(crate) unsafe fn pg_b(op: u32, a: &mut F2ScopeArgs, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_f2s_pg_op_b(op, a, err) }
}

#[cfg(feature = "testing")]
#[inline]
pub(crate) unsafe fn pg_t(op: u32, a: &mut F2ScopeArgs, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_f2s_pg_test_op(op, a, err) }
}

#[inline]
pub(crate) unsafe fn pg_err_a(
    sub: u64,
    p0: *const c_void,
    p1: *const c_void,
    u1: u64,
    u2: u64,
    i0: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    a.p[0] = p0.cast_mut();
    a.p[1] = p1.cast_mut();
    a.u[1] = u1;
    a.u[2] = u2;
    a.i[0] = i0;
    unsafe { pg_a(0, &mut a, err) }
}

#[inline]
pub(crate) unsafe fn pg_cur_mcxt() -> *mut c_void {
    let mut cur = F2ScopeArgs::default();
    cur.u[0] = 18;
    unsafe {
        pg_q(1, &mut cur);
        cur.p[0]
    }
}

#[inline]
pub(crate) unsafe fn pg_mcxt_delete(cx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut da = F2ScopeArgs::default();
    da.u[0] = 5;
    da.p[0] = cx;
    unsafe { pg_a(10, &mut da, err) }
}

#[inline]
pub(crate) unsafe fn pg_close_share(kind: u64, rel: *mut c_void) {
    let mut cl = F2ScopeArgs::default();
    cl.u[0] = kind;
    cl.u[1] = 1;
    cl.p[0] = rel;
    let _ = unsafe { pg_q(25, &mut cl) };
}

#[inline]
pub(crate) unsafe fn pg_alloc_raw<T>(
    n: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let bytes = n.max(1) * core::mem::size_of::<T>();
    let out = unsafe {
        crate::c_host::sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, zero, err)
    }
    .cast::<T>();
    if out.is_null() {
        Err(SiftStatus::ErrOom)
    } else {
        Ok(out)
    }
}

#[inline]
pub(crate) unsafe fn pg_alloc_copy<T: Copy>(
    src: &[T],
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let out = unsafe { pg_alloc_raw::<T>(src.len(), false, err) }?;
    if !src.is_empty() {
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), out, src.len()) };
    }
    Ok(out)
}

#[inline]
pub(crate) unsafe fn pg_alloc_pair_copy<A: Copy, B: Copy>(
    a: &[A],
    b: &[B],
    a_out: *mut *mut A,
    b_out: *mut *mut B,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pa = match unsafe { pg_alloc_copy(a, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let pb = match unsafe { pg_alloc_copy(b, err) } {
        Ok(p) => p,
        Err(st) => {
            unsafe { crate::c_host::sift_host_free(pa.cast()) };
            return st;
        }
    };
    unsafe {
        *a_out = pa;
        *b_out = pb;
        *n_out = a.len() as u32;
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn pg_cd_iter_init(
    it: &mut [u64; 9],
    gm: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::r3_f2_fm_ffi::col_delta_overlay::iter::sift_col_delta_patches_all(
                    it.as_mut_ptr().cast(),
                    gm.cast(),
                );
            },
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn pg_cd_iter_next(
    it: &mut [u64; 9],
    a: &mut F2ScopeArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = it.as_mut_ptr().cast();
    unsafe { pg_b(20, a, err) }
}

#[inline]
pub(crate) unsafe fn pg_open_keymap_rel(
    sub: u64,
    heap: *mut c_void,
    ix: *mut c_void,
    spec: *const c_void,
    second_att: bool,
    write: bool,
    out: *mut *mut c_void,
    oid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null_mut() };
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    a.p[0] = heap;
    a.p[1] = ix;
    a.p[2] = spec.cast_mut();
    let st = unsafe { pg_b(2, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let rel = a.p[3];
    let att = if second_att { a.i[2] } else { a.i[1] } as i16;
    let mut st2 = unsafe {
        host_try_copy(
            || {
                *out =
                    crate::plan_pg_ffi::agg2_scope_keymap::sift_keymap_open(rel, att, write).cast();
            },
            err,
        )
    };
    if st2 == SiftStatus::Ok && !oid_out.is_null() {
        let mut ks = F2ScopeArgs::default();
        ks.u[0] = 14;
        ks.p[0] = rel;
        ks.i[0] = i64::from(att);
        st2 = unsafe { pg_b(20, &mut ks, err) };
        if st2 == SiftStatus::Ok {
            unsafe { *oid_out = ks.u[1] as u32 };
        }
    }
    unsafe { leaves_a::sift_pg_w4_table_close_nolock(rel) };
    st2
}

#[inline]
pub(crate) unsafe fn pg_copy_val<T>(val: &T, dst: *mut c_void) {
    unsafe {
        ptr::copy_nonoverlapping(
            (val as *const T).cast::<u8>(),
            dst.cast::<u8>(),
            core::mem::size_of::<T>(),
        );
    }
}

#[inline]
pub(crate) unsafe fn pg_copy_slice_out<T: Copy>(
    src: &[T],
    ptr_out: *mut *mut T,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if src.is_empty() {
        return SiftStatus::Ok;
    }
    let out = match unsafe { pg_alloc_copy(src, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    unsafe {
        *ptr_out = out;
        *n_out = src.len() as u32;
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn pg_b_call(
    op: u32,
    sub: u64,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    err: *mut SiftErrBuf,
) -> Result<F2ScopeArgs, SiftStatus> {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    for (idx, &v) in p.iter().enumerate() {
        a.p[idx] = v;
    }
    for (idx, &v) in u.iter().enumerate() {
        a.u[idx + 1] = v;
    }
    for (idx, &v) in i.iter().enumerate() {
        a.i[idx] = v;
    }
    let st = unsafe { pg_b(op, &mut a, err) };
    if st != SiftStatus::Ok { Err(st) } else { Ok(a) }
}

#[inline]
pub(crate) unsafe fn pg_mcxt_enter(
    parent: *mut c_void,
    name: *const core::ffi::c_char,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void), SiftStatus> {
    let mut scx: *mut c_void = ptr::null_mut();
    let st = unsafe { leaves_a::sift_pg_mcxt_create(parent, name, false, &mut scx, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let prev = unsafe { leaves_a::sift_pg_mcxt_switch(scx) };
    Ok((scx, prev))
}

#[inline]
pub(crate) unsafe fn pg_u64set_op(
    sub: u64,
    set: *mut c_void,
    val: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    a.p[0] = set;
    a.u[1] = val;
    unsafe { pg_b(31, &mut a, err) }
}

#[inline]
pub(crate) unsafe fn pg_ixscan_op(
    sub: u64,
    scan: *mut c_void,
    p1: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    a.p[0] = scan;
    a.p[1] = p1;
    unsafe { pg_b(38, &mut a, err) }
}
