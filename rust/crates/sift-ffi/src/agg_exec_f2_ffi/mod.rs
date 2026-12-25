//! Live C-ABI FFI cutover modules for analytical execution:
//! vectorized execution operators (`sift-vec`, `sift-ht`, `sift-agg-vexpr`,
//! `sift-agg-group`, `sift-agg-exec`, `sift-agg-two`), F2 analytical execution
//! (`sift-f2-agg`), and GPU (`sift-gpu`).

pub use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64,
    SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};
pub mod expr_str;
pub mod f2_proj;
pub mod f2_proj_pred;
pub mod filter_pivot;
pub mod gpu;
pub mod group_lock;
pub mod ht_fused;
pub mod sip;
pub mod tseries_win;
pub mod two_bridge;
pub mod vexpr_kern;

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_vec::{SEL_SLACK, STRVIEW_INLINE_MAX, VEC_LEN, VEC_WORDS};

use crate::c_host::sift_host_alloc;

pub use sift_abi::ffi::{CSiftI128, CSiftInterval16};

/// Tail union of `SiftStrView` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub union CSiftStrViewTail {
    pub tail: [u8; 8],
    pub ptr: *const c_char,
    pub offset: u64,
}

impl core::fmt::Debug for CSiftStrViewTail {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // SAFETY: reading raw 64-bit representation for debug formatting only.
        let bits = unsafe { self.offset };
        write!(f, "CSiftStrViewTail(0x{bits:016x})")
    }
}

/// C-ABI mirror of `SiftStrView` (`src/agg/vec.h`).
#[repr(C, align(16))]
#[derive(Copy, Clone)]
pub struct CSiftStrView {
    pub len: u32,
    pub prefix: [u8; 4],
    pub u: CSiftStrViewTail,
}

impl core::fmt::Debug for CSiftStrView {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CSiftStrView")
            .field("len", &self.len)
            .field("prefix", &self.prefix)
            .finish()
    }
}

impl CSiftStrView {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            len: 0,
            prefix: [0; 4],
            u: CSiftStrViewTail { offset: 0 },
        }
    }

    /// Returns the bytes referenced by this string view.
    ///
    /// # Safety
    /// When `self.len > 12`, `self.u.ptr` must point to at least `self.len` readable bytes.
    #[inline]
    pub unsafe fn as_bytes(&self) -> &[u8] {
        let len = self.len as usize;
        if len == 0 {
            return &[];
        }
        if len <= STRVIEW_INLINE_MAX {
            // SAFETY: `self` is a `#[repr(C)]` struct whose `prefix` (4 bytes) is immediately
            // followed by `u.tail` (8 bytes); deriving from `self as *const Self` preserves
            // Stacked Borrows provenance across all 12 inline bytes.
            unsafe {
                let base = (self as *const Self)
                    .cast::<u8>()
                    .add(core::mem::offset_of!(Self, prefix));
                slice::from_raw_parts(base, len)
            }
        } else {
            // SAFETY: caller guarantees `u.ptr` is valid for `len` bytes when `len > 12`.
            let p = unsafe { self.u.ptr };
            if p.is_null() {
                return &[];
            }
            // SAFETY: `p` is non-null and valid for `len` readable bytes.
            unsafe { slice::from_raw_parts(p.cast::<u8>(), len) }
        }
    }
}

/// C-ABI mirror of `SiftVec` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVec {
    pub data: *mut c_void,
    pub valid: *mut u64,
    pub sel: *mut u16,
    pub len: u16,
    pub all_valid: bool,
    pub dense: bool,
    pub r#type: u32,
    pub scale: i16,
    pub dict: *const c_void,
    pub nan: *const u64,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
}

impl CSiftVec {
    /// Checks whether row `r` is non-null (`sift_vec_valid_at`).
    ///
    /// # Safety
    /// When `!self.all_valid`, `self.valid` must point to at least `(r / 64) + 1` readable `u64` words.
    #[inline]
    pub unsafe fn valid_at(&self, r: usize) -> bool {
        if self.all_valid || self.valid.is_null() {
            return true;
        }
        // SAFETY: caller guarantees `self.valid` covers word `r >> 6`.
        let word = unsafe { *self.valid.add(r >> 6) };
        ((word >> (r & 63)) & 1) != 0
    }

    /// Reads integer value at row `r` as `i64` (`sift_vec_int`).
    ///
    /// # Safety
    /// `self.data` must point to a valid array of `self.type` with at least `r + 1` elements.
    #[inline]
    pub unsafe fn int_at(&self, r: usize) -> i64 {
        match self.r#type {
            // SAFETY: caller guarantees `self.data` holds `i32` lanes.
            SVEC_I32 => i64::from(unsafe { *self.data.cast::<i32>().add(r) }),
            // SAFETY: caller guarantees `self.data` holds `u8` lanes.
            SVEC_BOOL => i64::from(unsafe { *self.data.cast::<u8>().add(r) }),
            // SAFETY: caller guarantees `self.data` holds `i64` lanes.
            _ => unsafe { *self.data.cast::<i64>().add(r) },
        }
    }
}

/// C-ABI mirror of `SiftBatchSel` (`src/agg/batch.h`, `src/agg/vec.h`).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchSel {
    pub mask: [u64; VEC_WORDS],
    pub sel: [u16; VEC_LEN + SEL_SLACK],
    pub n_raw: u16,
    pub n_active: u16,
    pub all_active: bool,
    pub has_sel: bool,
}

/// Allocates `bytes` (aligned to `align`, optionally zeroed) in host `MemoryContext` without longjmp.
///
/// # Safety
/// `cx` must be null (uses `CurrentMemoryContext`) or a valid host `MemoryContext`.
#[inline]
pub(crate) unsafe fn host_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` wraps PG allocations in `SIFT_HOST_TRY`, never longjmping into Rust.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes, align, zero, &mut eb) }
}

const _: () = {
    assert!(core::mem::size_of::<CSiftI128>() == 16);
    assert!(core::mem::size_of::<CSiftInterval16>() == 16);
    assert!(core::mem::size_of::<CSiftStrView>() == 16);
    assert!(core::mem::offset_of!(CSiftBatchSel, mask) == 0);
    assert!(core::mem::offset_of!(CSiftBatchSel, sel) == 256);
    assert!(core::mem::offset_of!(CSiftBatchSel, n_raw) == 256 + (VEC_LEN + SEL_SLACK) * 2);
};
