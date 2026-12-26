//! Live C-ABI FFI exports replacing `src/col/f2/preagg/sketch.c`,
//! backed directly by `sift-ffi::{hll_ffi, kll, kll_wire}` (zero `longjmp`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf};

use crate::c_host::sift_host_alloc;
use crate::kll::{SiftKll, sift_kll_free, sift_kll_merge};
use crate::kll_wire::sift_kll_decode;
use crate::sys::hll::{SiftHll, sift_hll_check, sift_hll_init, sift_hll_merge_blob};

use super::soa_pack::SiftPreaggSketchSpec;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_PSK_KLL;

/// C-ABI mirror of `SiftPreaggSketch` union in `src/col/f2/preagg/sketch.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggSketch {
    pub state: *mut c_void,
}

/// C-ABI mirror of `SiftPreaggSketchRef` in `src/col/f2/preagg/v2.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggSketchRef {
    pub off: u32,
    pub len: u32,
}

const _: () = assert!(size_of::<SiftPreaggSketchRef>() == 8);

#[inline]
unsafe fn alloc_in_cx(cx: *mut HostMemCtx, bytes: usize) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` wraps PG `MemoryContextAlloc` in `SIFT_HOST_TRY` (never longjmps).
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes, 0, false, &mut eb) }
}

/// Merges a serialized HLL or KLL sketch blob into `sk`.
///
/// # Safety
/// `sk`, `spec`, `cx` must be valid; `blob` must hold `len` readable bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_sketch_merge(
    sk: *mut SiftPreaggSketch,
    spec: *const SiftPreaggSketchSpec,
    blob: *const u8,
    len: u32,
    cx: *mut HostMemCtx,
) -> bool {
    if len == 0 {
        return true;
    }
    // SAFETY: `sk`, `spec`, `blob[..len]`, and `cx` are valid per caller contract.
    unsafe {
        let acc = &mut *sk;
        let sp = &*spec;
        if sp.kind < SIFT_PSK_KLL {
            if !sift_hll_check(blob, len) {
                return false;
            }
            if acc.state.is_null() {
                let p = alloc_in_cx(cx, size_of::<SiftHll>()).cast::<SiftHll>();
                if p.is_null() {
                    return false;
                }
                sift_hll_init(p, cx);
                acc.state = p.cast::<c_void>();
            }
            sift_hll_merge_blob(acc.state.cast::<SiftHll>(), blob);
            return true;
        }
        let mut incoming: SiftKll = core::mem::zeroed();
        if !sift_kll_decode(&mut incoming, blob, len, cx) {
            return false;
        }
        if incoming.k != sp.k {
            sift_kll_free(&mut incoming);
            return false;
        }
        if !acc.state.is_null() {
            let dst = &mut *acc.state.cast::<SiftKll>();
            if u64::MAX - dst.n < incoming.n {
                sift_kll_free(&mut incoming);
                return false;
            }
            sift_kll_merge(dst, &incoming);
            sift_kll_free(&mut incoming);
        } else {
            let p = alloc_in_cx(cx, size_of::<SiftKll>()).cast::<SiftKll>();
            if p.is_null() {
                sift_kll_free(&mut incoming);
                return false;
            }
            *p = incoming;
            acc.state = p.cast::<c_void>();
        }
        true
    }
}
