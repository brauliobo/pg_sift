//! C-ABI FFI bridge for 192-bit wide numeric accumulator (`src/agg/acc_wide.h`),
//! replacing `src/agg/acc_wide.c` and backed by `sift_vec::acc_wide::AccWide`.

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_vec::acc_wide::AccWide;
use sift_vec::fsum::RawAcc32;

use crate::ffi_guard;

/// C-ABI mirror of `AggAcc` (`src/agg/acc_type.h`, 32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftAggAcc {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub aux: i64,
}

const _: () = assert!(core::mem::size_of::<SiftAggAcc>() == 32);

impl SiftAggAcc {
    #[inline]
    pub const fn to_wide(self) -> AccWide {
        AccWide::from_raw32(RawAcc32 {
            n: self.n,
            v0: self.v0,
            v1: self.v1,
            aux: self.aux,
        })
    }

    #[inline]
    pub const fn from_wide(w: AccWide) -> Self {
        let r = w.to_raw32();
        Self {
            n: r.n,
            v0: r.v0,
            v1: r.v1,
            aux: r.aux,
        }
    }
}

/// Populates `err` with the exact PostgreSQL wide-accumulator overflow error
/// message and hint (`ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE`), returning
/// `SiftStatus::ErrRange` without unwinding through Rust frames.
///
/// # Safety
/// `err` must be null or point to a valid writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_acc_wide_overflow_err(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller upholds `err` is null or a valid writable `SiftErrBuf`.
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

/// Adds a signed 192-bit integer `(l0, l1, l2)` to `acc` via `sift_vec::acc_wide::AccWide`.
///
/// # Safety
/// `acc` must point to a valid writable `SiftAggAcc`; `err` must be null or
/// point to a valid writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_acc_wide_add(
    acc: *mut SiftAggAcc,
    l0: u64,
    l1: u64,
    l2: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a valid writable `SiftAggAcc` pointer (or null, checked).
        let slot = unsafe { acc.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_acc_wide_add: null accumulator".to_owned(),
        })?;
        let mut wide = slot.to_wide();
        wide.add_raw(l0, l1, l2).map_err(|_| SiftError::Range {
            msg: "a sum of a numeric expression is out of the range the aggregate scan computes"
                .to_owned(),
        })?;
        *slot = SiftAggAcc::from_wide(wide);
        Ok(())
    })
}

/// Combines `src` into `dst` via `sift_vec::acc_wide::AccWide::combine`.
///
/// # Safety
/// `dst` and `src` must point to valid `SiftAggAcc` structs; `err` must be null
/// or point to a valid writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_acc_wide_combine(
    dst: *mut SiftAggAcc,
    src: *const SiftAggAcc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `SiftAggAcc` pointers (or null, checked).
        let d = unsafe { dst.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_acc_wide_combine: null dst".to_owned(),
        })?;
        // SAFETY: caller passes a valid readable `SiftAggAcc` pointer (or null, checked).
        let s = unsafe { src.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_acc_wide_combine: null src".to_owned(),
        })?;
        let mut wide = d.to_wide();
        wide.combine(&s.to_wide()).map_err(|_| SiftError::Range {
            msg: "a sum of a numeric expression is out of the range the aggregate scan computes"
                .to_owned(),
        })?;
        *d = SiftAggAcc::from_wide(wide);
        Ok(())
    })
}
