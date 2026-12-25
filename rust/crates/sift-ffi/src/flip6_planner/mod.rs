//! Flip 6 whole-subsystem PG-version-independent analytical planner FFI bridge.
//!
//! Exports `sift_rs_f6_*` and direct C-ABI replacements backed by `sift-plan-ir`,
//! `sift-cost`, `sift-scope-plan`, and `sift-planner`.

pub mod cost_ffi;
pub mod cte_scope_ffi;
pub mod hybrid_sel_ffi;
pub mod join_plan_ffi;
pub mod join_push_ffi;
#[cfg(feature = "host-pg")]
pub(crate) mod pb;
pub mod plan_tail_ffi;
pub mod rules_ffi;
pub mod s1_star_plan;
pub mod star_lazy_ffi;
pub mod star_leaves_ffi;
pub mod star_plan_ffi;

use core::ffi::c_void;

/// Shared C-ABI request/response envelope for consolidated `sift_rs_f6_*_op` dispatchers.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRsF6OpReq {
    pub u64: [u64; 4],
    pub i64: [i64; 2],
    pub f64: [f64; 8],
    pub p: [*const c_void; 12],
    pub pm: [*mut c_void; 6],
    pub out_u64: [u64; 2],
    pub out_f64: [f64; 4],
    pub u32: [u32; 8],
    pub i32: [i32; 8],
    pub out_i32: [i32; 4],
    pub out_u32: [u32; 2],
}

impl SiftRsF6OpReq {
    /// Returns a read-only slice view over `self.p[idx]` of length `len`.
    ///
    /// # Safety
    /// `self.p[idx]` must be null (only if `len == 0`) or readable for `len` `T` items.
    #[inline]
    pub(crate) unsafe fn slice<'a, T>(&self, idx: usize, len: usize) -> &'a [T] {
        // SAFETY: caller upholds `self.p[idx]` validity for `len` items.
        unsafe { crate::guard::opt_slice(self.p[idx].cast::<T>(), len) }
    }

    /// Returns a writable slice view over `self.pm[idx]` of length `len`.
    ///
    /// # Safety
    /// `self.pm[idx]` must be null (only if `len == 0`) or writable for `len` `T` items.
    #[inline]
    pub(crate) unsafe fn slice_mut<'a, T>(&mut self, idx: usize, len: usize) -> &'a mut [T] {
        // SAFETY: caller upholds `self.pm[idx]` validity for `len` items.
        unsafe { crate::guard::opt_slice_mut(self.pm[idx].cast::<T>(), len) }
    }

    /// Returns 4 read-only slice views over `self.p[0..4]` of length `len`.
    ///
    /// # Safety
    /// Each of `self.p[0..4]` must be readable for `len` items (or null when `len == 0`).
    #[inline]
    pub(crate) unsafe fn slices4<'a, A, B, C, D>(
        &self,
        len: usize,
    ) -> (&'a [A], &'a [B], &'a [C], &'a [D]) {
        // SAFETY: caller upholds validity for `self.p[0..4]` of length `len`.
        unsafe {
            (
                self.slice(0, len),
                self.slice(1, len),
                self.slice(2, len),
                self.slice(3, len),
            )
        }
    }
}
