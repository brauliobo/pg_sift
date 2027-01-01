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
pub(crate) unsafe fn tourn_ops_call(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    // SAFETY: caller passes a live `CSiftTournOps` in `a.p0` and valid arguments in `a.p1..=a.p3`.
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
pub(crate) fn coll_is_c(collid: u32) -> bool {
    // SAFETY: `sift_collate_is_c` takes a plain collation OID.
    unsafe { crate::abi::inline::sift_collate_is_c(collid) }
}
pub(crate) fn coll_name(collid: u32) -> Result<*mut c_char, SiftError> {
    // SAFETY: PostgreSQL `get_collation_name` takes a plain collation OID.
    unsafe { c_try(|| get_collation_name(collid)) }
}
pub(crate) unsafe fn vexpr_raise_special(fail: &crate::vexpr::kern::CVexprFail) -> Result<(), SiftError> {
    use crate::vexpr::kern::{E_FDIV0, E_FOVF, E_FUNF};
    // SAFETY: `fail.host` is a live `ErrorData` when `fail.kind` is not a float error.
    unsafe {
        c_try(|| match fail.kind {
            E_FOVF => float_overflow_error(),
            E_FUNF => float_underflow_error(),
            E_FDIV0 => float_zero_divide_error(),
            _ => sift_cb_raise_ed(fail.host.cast(), true),
        })
    }
}
