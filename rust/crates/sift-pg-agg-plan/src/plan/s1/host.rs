use crate::guard::run_ffi;
use crate::hooks;
use crate::plan::hybrid::scan::rows;
use crate::plan::hybrid::store;
use crate::plan::qual::batch;
use crate::plan::qual::jsonb::eval;
use crate::plan::s1::ast;
use crate::plan::star::plan_core;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
pub unsafe fn s1_pg_call<T>(default: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut out = default;
    unsafe {
        pg_global::call(|eb| {
            run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}
#[inline]
pub unsafe fn s1_pg_ptr(
    f: impl FnOnce() -> Result<*mut sift_abi::PgNode, SiftError>,
) -> *mut sift_abi::PgNode {
    unsafe { s1_pg_call(ptr::null_mut::<sift_abi::PgNode>().cast(), f) }
}
#[inline]
pub fn s1_special_vars() -> Result<(u32, u32, u32), SiftError> {
    static VARS: std::sync::OnceLock<(u32, u32, u32)> = std::sync::OnceLock::new();
    if let Some(&v) = VARS.get() {
        return Ok(v);
    }
    let out = ast::special_varnos()?;
    let v = (
        (out.0 & 0xffff_ffff) as u32,
        (out.0 >> 32) as u32,
        out.1 as u32,
    );
    let _ = VARS.set(v);
    Ok(v)
}
pub use sift_pg_agg_exec::shared::plan::s1::{S1Io, handle, s1_enter};
#[derive(Debug)]
pub struct PgMakeConstArgs {
    pub ty: u32,
    pub val: u64,
    pub typmod: i32,
    pub len: i32,
    pub isnull: bool,
    pub byval: bool,
    pub collid: u32,
    pub num_from_i64: bool,
}
pub fn pg_make_const(
    PgMakeConstArgs {
        ty,
        val,
        typmod,
        len,
        isnull,
        byval,
        collid,
        num_from_i64,
    }: PgMakeConstArgs,
) -> Result<u64, SiftError> {
    Ok(ast::make_constant(
        u64::from(ty),
        val,
        u64::from(isnull),
        u64::from(byval) as usize as *mut sift_abi::PgNode,
        u64::from(collid),
        u64::from(num_from_i64),
        i64::from(typmod),
        i64::from(len),
    )?)
}
pub fn pg_make_null_const(ty: u32, typmod: i32, collid: u32) -> Result<u64, SiftError> {
    pg_make_const(PgMakeConstArgs {
        ty,
        val: 0,
        typmod,
        len: -1,
        isnull: true,
        byval: false,
        collid,
        num_from_i64: false,
    })
}
pub fn pg_make_i64_const(v: i64) -> Result<u64, SiftError> {
    pg_make_const(PgMakeConstArgs {
        ty: 20,
        val: v as u64,
        typmod: -1,
        len: 8,
        isnull: false,
        byval: true,
        collid: 0,
        num_from_i64: false,
    })
}
pub fn pg_make_i32_const(v: i32) -> Result<u64, SiftError> {
    pg_make_const(PgMakeConstArgs {
        ty: 23,
        val: v as u32 as u64,
        typmod: -1,
        len: 4,
        isnull: false,
        byval: true,
        collid: 0,
        num_from_i64: false,
    })
}
pub fn pg_make_zero_const(ty: u32) -> Result<u64, SiftError> {
    if ty == 20 {
        pg_make_i64_const(0)
    } else {
        pg_make_const(PgMakeConstArgs {
            ty: 1700,
            val: 0,
            typmod: -1,
            len: -1,
            isnull: false,
            byval: false,
            collid: 0,
            num_from_i64: true,
        })
    }
}
#[derive(Debug)]
pub struct PgMakeOpArgs {
    pub opno: u32,
    pub restype: u32,
    pub l: *mut sift_abi::PgNode,
    pub r: u64,
    pub collid: u32,
    pub name: Option<&'static core::ffi::CStr>,
    pub lt: u32,
    pub rt: u32,
}
pub fn pg_make_op(
    PgMakeOpArgs {
        opno,
        restype,
        l,
        r,
        collid,
        name,
        lt,
        rt,
    }: PgMakeOpArgs,
) -> Result<u64, SiftError> {
    let nptr = name.map_or(ptr::null_mut::<sift_abi::PgNode>(), |s| {
        s.as_ptr().cast_mut().cast()
    });
    Ok(ast::make_operator(
        u64::from(opno),
        u64::from(restype),
        l,
        r as usize as *mut sift_abi::PgNode,
        u64::from(collid),
        nptr.cast(),
        i64::from(lt),
        i64::from(rt),
    )?)
}
fn run_s1(
    entry: u32,
    io: *mut S1Io,
    err: *mut SiftErrBuf,
    f: impl FnOnce(u32, &mut S1Io) -> Result<(), SiftError>,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let r = io
                .as_mut()
                .ok_or_else(|| SiftError::invalid("s1_dispatch: null io"))?;
            f(entry, r)
        })
    }
}
pub unsafe extern "C" fn sift_rs_s1_call(
    entry: u32,
    io: *mut S1Io,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    run_s1(entry, io, err, |e, r| match e {
        86 => hooks::renumber_vars_entry(r),
        117 => batch::residual_next_entry(r),
        118 => batch::residual_held_column_entry(r),
        139 => eval::json_vars_mutate_entry(r),
        178 => plan_core::star_clause_callback_entry(r),
        210..=229 => crate::plan::hybrid::plan::dispatch(e, r),
        230..=249 => store::dispatch(e, r),
        _ => rows::dispatch(e, r),
    })
}
