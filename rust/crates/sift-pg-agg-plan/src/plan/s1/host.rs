use crate::guard::run_ffi;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[inline]
pub unsafe fn s1_pg_call<T>(default: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut out = default;
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}
#[inline]
pub unsafe fn s1_pg_ptr(f: impl FnOnce() -> Result<u64, SiftError>) -> *mut c_void {
    unsafe { s1_pg_call(0u64, f) as usize as *mut c_void }
}
#[inline]
pub fn s1_tree_mut(node: u64, entry: u32, arg: u64, mode: i64) -> Result<u64, SiftError> {
    Ok(s1_ast_6(105, [node, u64::from(entry), arg, 0, 0, 0], mode, 0)?[0])
}
#[inline]
pub fn s1_bms(sub: i64, a0: u64, a1: u64, i1: i64) -> Result<u64, SiftError> {
    Ok(s1_ast_6(106, [a0, a1, 0, 0, 0, 0], sub, i1)?[0])
}
#[inline]
pub fn s1_special_vars() -> Result<(u32, u32, u32), SiftError> {
    static VARS: std::sync::OnceLock<(u32, u32, u32)> = std::sync::OnceLock::new();
    if let Some(&v) = VARS.get() {
        return Ok(v);
    }
    let out = s1_ast_6(11, [0; 6], 0, 0)?;
    let v = (
        (out[1] & 0xffff_ffff) as u32,
        (out[1] >> 32) as u32,
        out[2] as u32,
    );
    let _ = VARS.set(v);
    Ok(v)
}
pub use sift_pg_agg_exec::shared::plan::s1::S1Io;
#[inline]
pub fn s1_ast(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    #[cfg(feature = "host-pg")]
    {
        crate::plan::s1::s1_ast_ap(op, io)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (op, io);
        Ok(0)
    }
}
#[inline]
pub fn s1_ast_6(op: u32, a: [u64; 6], i0: i64, i1: i64) -> Result<[u64; 4], SiftError> {
    let mut io = S1Io {
        a,
        i: [i0, i1, 0, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_ast(op, &mut io)?;
    Ok(io.out)
}
#[inline]
pub fn s1_ast_q(
    op: u32,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    i0: i64,
) -> Result<[u64; 4], SiftError> {
    s1_ast_6(op, [a0, a1, a2, a3, 0, 0], i0, 0)
}
#[inline]
pub fn s1_exec(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    #[cfg(feature = "host-pg")]
    {
        crate::plan::s1::s1_exec_ap(op, io)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (op, io);
        Ok(0)
    }
}
#[inline]
pub fn s1_exec_6(op: u32, a: [u64; 6], i0: i64, i1: i64) -> Result<[u64; 4], SiftError> {
    let mut io = S1Io {
        a,
        i: [i0, i1, 0, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    let _ = s1_exec(op, &mut io)?;
    Ok(io.out)
}
#[inline]
pub fn s1_exec_q(
    op: u32,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    i0: i64,
) -> Result<[u64; 4], SiftError> {
    s1_exec_6(op, [a0, a1, a2, a3, 0, 0], i0, 0)
}
pub fn pg_make_const(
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
pub fn pg_make_null_const(ty: u32, typmod: i32, collid: u32) -> Result<u64, SiftError> {
    pg_make_const(ty, 0, typmod, -1, true, false, collid, false)
}
pub fn pg_make_i64_const(v: i64) -> Result<u64, SiftError> {
    pg_make_const(20, v as u64, -1, 8, false, true, 0, false)
}
pub fn pg_make_i32_const(v: i32) -> Result<u64, SiftError> {
    pg_make_const(23, v as u32 as u64, -1, 4, false, true, 0, false)
}
pub fn pg_make_zero_const(ty: u32) -> Result<u64, SiftError> {
    if ty == 20 {
        pg_make_i64_const(0)
    } else {
        pg_make_const(1700, 0, -1, -1, false, false, 0, true)
    }
}
pub fn pg_make_op(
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
        [
            u64::from(opno),
            u64::from(restype),
            l,
            r,
            u64::from(collid),
            nptr,
        ],
        i64::from(lt),
        i64::from(rt),
    )?[0])
}
pub fn pg_make_node(kind: i64, a: [u64; 6], i1: i64) -> Result<u64, SiftError> {
    Ok(s1_ast_6(103, a, kind, i1)?[0])
}
pub fn pg_list_op(kind: i64, a: [u64; 6]) -> Result<u64, SiftError> {
    Ok(s1_ast_6(104, a, kind, 0)?[0])
}
fn run_s1(
    entry: u32,
    io: *mut S1Io,
    err: *mut SiftErrBuf,
    f: impl FnOnce(u32, &mut S1Io) -> Result<(), SiftError>,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let r = io.as_mut().ok_or_else(|| SiftError::InvalidParam {
                msg: "s1_dispatch: null io".into(),
            })?;
            f(entry, r)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_s1_call(
    entry: u32,
    io: *mut S1Io,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    run_s1(entry, io, err, |e, r| match e {
        0..=59 => crate::plan::expr::compile::dispatch(e, r),
        60..=89 => crate::hooks::s1_gen_dispatch(e, r),
        90..=119 => crate::plan::qual::batch::dispatch(e, r),
        120..=149 => crate::plan::qual::jsonb::eval::dispatch(e, r),
        150..=154 => crate::plan::star::leaves::dispatch(e, r),
        155..=179 => crate::plan::star::plan_core::dispatch(e, r),
        180..=229 => crate::plan::hybrid::plan::dispatch(e, r),
        230..=249 => crate::plan::hybrid::store::dispatch(e, r),
        _ => crate::plan::hybrid::scan::rows::dispatch(e, r),
    })
}
