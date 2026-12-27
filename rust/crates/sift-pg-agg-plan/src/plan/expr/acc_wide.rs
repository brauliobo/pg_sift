use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub use sift_pg_agg_exec::shared::plan::expr_acc_wide::SiftAggAcc;
const _: () = assert!(core::mem::size_of::<SiftAggAcc>() == 32);
pub unsafe extern "C" fn sift_rs_acc_wide_overflow_err(err: *mut SiftErrBuf) -> SiftStatus {
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.set(
            SiftStatus::ErrRange,
            "a sum of a numeric expression is out of the range the aggregate scan computes",
            "",
            "Run the statement with sift.enable_agg = off.",
        );
    }
    SiftStatus::ErrRange
}
pub unsafe extern "C" fn sift_rs_acc_wide_add(
    acc: *mut SiftAggAcc,
    l0: u64,
    l1: u64,
    l2: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let slot = acc.as_mut().ok_or_else(|| SiftError::InvalidParam {
                msg: "sift_rs_acc_wide_add: null accumulator".to_owned(),
            })?;
            let mut wide = slot.to_wide();
            wide.add_raw(l0, l1, l2).map_err(|_| SiftError::Range {
                msg:
                    "a sum of a numeric expression is out of the range the aggregate scan computes"
                        .to_owned(),
            })?;
            *slot = SiftAggAcc::from_wide(wide);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_acc_wide_combine(
    dst: *mut SiftAggAcc,
    src: *const SiftAggAcc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let d = dst.as_mut().ok_or_else(|| SiftError::InvalidParam {
                msg: "sift_rs_acc_wide_combine: null dst".to_owned(),
            })?;
            let s = src.as_ref().ok_or_else(|| SiftError::InvalidParam {
                msg: "sift_rs_acc_wide_combine: null src".to_owned(),
            })?;
            let mut wide = d.to_wide();
            wide.combine(&s.to_wide()).map_err(|_| SiftError::Range {
                msg:
                    "a sum of a numeric expression is out of the range the aggregate scan computes"
                        .to_owned(),
            })?;
            *d = SiftAggAcc::from_wide(wide);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
