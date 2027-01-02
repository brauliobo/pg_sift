use sift_abi::{SiftErrBuf, SiftStatus};
pub fn sift_rs_acc_wide_overflow_err(eb: &mut SiftErrBuf) -> SiftStatus {
    eb.set(
        SiftStatus::ErrRange,
        "a sum of a numeric expression is out of the range the aggregate scan computes",
        "",
        "Run the statement with sift.enable_agg = off.",
    );
    SiftStatus::ErrRange
}
