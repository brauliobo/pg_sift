use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::pg_leaves::c_try;
use crate::abi::pg_sys::float_overflow_error;
use crate::abi::win_topn::CSiftTournOps;
use core::ffi::{c_char, c_void};
use sift_host::SiftError;
unsafe extern "C" {
    fn get_collation_name(oid: u32) -> *mut c_char;
    fn float_underflow_error() -> !;
    fn float_zero_divide_error() -> !;
    pub fn sift_cb_raise_ed(ed: *mut c_void, rethrow: bool) -> !;
}
pub(crate) fn invoke_u64(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, u64) =
            crate::abi::pg_leaves::fn_ptr(a.p0.cast_const().cast());
        let (p1, u0) = (a.p1, a.u0);
        c_try(|| f(p1, u0))
    }
}
pub(crate) fn invoke_u32_u64(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, u32, u64) =
            crate::abi::pg_leaves::fn_ptr(a.p0.cast_const().cast());
        let (p1, u0, u1) = (a.p1, a.u0 as u32, a.u1);
        c_try(|| f(p1, u0, u1))
    }
}
pub(crate) fn invoke_dictseen_emit(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, u32) =
            crate::abi::pg_leaves::fn_ptr(a.p0.cast_const().cast());
        let (p1, p2, u0) = (a.p1, a.p2, a.u0 as u32);
        c_try(|| f(p1, p2, u0))
    }
}
pub(crate) fn tourn_ops_call(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let ops = &*a.p0.cast::<CSiftTournOps>();
        let f_opt = match a.u0 {
            1 => ops.expand,
            2 => ops.frontier_next,
            _ => ops.scan,
        };
        let (p1, p2, p3) = (a.p1, a.p2, a.p3);
        c_try(|| {
            if let Some(f) = f_opt {
                f(p1, p2, p3);
            }
        })
    }
}
pub(crate) fn coll_info(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        if a.u1 == 1 {
            a.b0 = crate::abi::inline::sift_collate_is_c(a.u0 as u32);
            Ok(())
        } else {
            a.p0 = c_try(|| get_collation_name(a.u0 as u32))?.cast();
            Ok(())
        }
    }
}
pub(crate) fn vexpr_raise_special(fail: &crate::vexpr::kern::CVexprFail) -> Result<(), SiftError> {
    unsafe {
        use crate::vexpr::kern::{E_FDIV0, E_FOVF, E_FUNF};
        c_try(|| match fail.kind {
            E_FOVF => float_overflow_error(),
            E_FUNF => float_underflow_error(),
            E_FDIV0 => float_zero_divide_error(),
            _ => sift_cb_raise_ed(fail.host.cast(), true),
        })
    }
}
