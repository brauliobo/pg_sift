use sift_abi::{SiftErrBuf, SiftStatus};
pub unsafe fn sift_rs_acc_wide_overflow_err(err: *mut SiftErrBuf) -> SiftStatus {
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
