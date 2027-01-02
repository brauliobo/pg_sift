//! All-zero initialization for C-ABI records.

use core::mem::MaybeUninit;

/// Types whose all-zero byte pattern is a valid value.
///
/// Moves may leave padding uninitialized. Only fields are guaranteed to be zero.
///
/// # Safety
/// Every field must accept all-zero bytes: no references, function pointers outside `Option`, or
/// enums without a zero discriminant.
pub unsafe trait FromZeros: Sized {
    #[inline(always)]
    fn new_zeroed() -> Self {
        let slot = MaybeUninit::<Self>::zeroed();
        // SAFETY: implementors guarantee that all-zero bytes are a valid value.
        unsafe { core::ptr::read(slot.as_ptr()) }
    }
}

/// Zero-initializes `count` elements of `T` starting at `dst` (no-op if null, zero, or overflow).
///
/// # Safety
/// For a non-null destination and a byte count within `isize::MAX`, the range must be exclusively writable.
#[inline]
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn zero_slice<T>(dst: *mut T, count: usize) {
    // SAFETY: caller upholds `fill_bytes` contract.
    unsafe { fill_bytes(dst, 0, count) };
}

/// Fills `count` elements of `T` starting at `dst` with `byte` (no-op if null, zero, or overflow).
///
/// # Safety
/// For a non-null destination and a byte count within `isize::MAX`, the range must be exclusively writable.
#[inline]
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn fill_bytes<T>(dst: *mut T, byte: u8, count: usize) {
    let bytes = count.saturating_mul(core::mem::size_of::<T>());
    // SAFETY: caller guarantees `dst` is writable for `bytes` bytes; using
    // `MaybeUninit<u8>` avoids creating an `&mut [u8]` over uninitialized storage.
    unsafe {
        crate::guard::opt_slice_mut(dst.cast::<MaybeUninit<u8>>(), bytes).fill(MaybeUninit::new(byte));
    }
}

/// Declares C-ABI records whose all-zero byte pattern is a valid value.
#[macro_export]
macro_rules! from_zeros {
    ($($ty:ty),* $(,)?) => {
        $(
            // SAFETY: the record holds only integers, floats, bools, raw pointers, `Option` function
            // pointers and other `FromZeros` records.
            unsafe impl $crate::zero::FromZeros for $ty {}
        )*
    };
}

from_zeros!(u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize, f32, f64, bool);

// SAFETY: null is a valid raw pointer.
unsafe impl<T> FromZeros for *const T {}
// SAFETY: null is a valid raw pointer.
unsafe impl<T> FromZeros for *mut T {}
// SAFETY: every element accepts all-zero bytes.
unsafe impl<T: FromZeros, const N: usize> FromZeros for [T; N] {}
// SAFETY: every bit pattern is a valid MaybeUninit.
unsafe impl<T> FromZeros for MaybeUninit<T> {}
from_zeros!(sift_abi::ffi::CSiftColDef);
from_zeros!(sift_abi::ffi::CSiftArrayLayout);
from_zeros!(sift_abi::ffi::CSiftExtent);
from_zeros!(sift_abi::ffi::CSiftManifestScopeRef);
from_zeros!(sift_abi::ffi::CRelFileLocator);
from_zeros!(sift_abi::ffi::CStringInfoData);
from_zeros!(
    sift_col_am::range::SiftBound,
    sift_col_am::range::SiftRange,
    sift_f2_derived::PartDesc,
    sift_f2_manifest::SiftColDeltaAnchor,
    sift_f2_manifest::SiftPartDesc,
    sift_f2_manifest::SiftPartitionEntry,
    sift_f2_manifest::wire::SiftColMetaPageData,
    sift_f2_preagg::PreaggCubeDesc,
    sift_f2_wire::cost_est::NativeOrderCol,
    sift_f2_wire::synopses::spsy::SiftScopePlanSynopsisKey,
    sift_f2_wire::epoch_wire::SiftDerivedEpoch,
);
from_zeros!(sift_abi::ffi::CItemPointerData);
from_zeros!(sift_abi::ffi::CSiftGranuleDesc);
#[cfg(feature = "host-pg")]
from_zeros!(
    sift_pg_sys::pg::ScanKeyData,
    sift_pg_sys::pg::VariableStatData,
    sift_pg_sys::pg::FmgrInfo,
    sift_pg_sys::pg::DateTimeErrorExtra,
    sift_pg_sys::pg::JsonbValue,
);
