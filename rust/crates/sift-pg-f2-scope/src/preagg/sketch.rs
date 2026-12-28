use super::soa_pack::SiftPreaggSketchSpec;
use crate::c::sift_host_alloc;
use crate::f2::consts::SIFT_PSK_KLL;
use crate::kll::{SiftKll, sift_kll_free, sift_kll_merge};
use crate::kll_wire::sift_kll_decode;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::hll::{SiftHll, sift_hll_check, sift_hll_init, sift_hll_merge_blob};
/// C-ABI mirror of `SiftPreaggSketch` union in `src/col/f2/preagg/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggSketch {
    pub state: *mut c_void,
}
pub use sift_pg_f2_storage::host::SiftPreaggSketchRef;
const _: () = assert!(size_of::<SiftPreaggSketchRef>() == 8);
#[inline]
unsafe fn alloc_in_cx(cx: *mut HostMemCtx, bytes: usize) -> *mut c_void {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes, 0, false, &mut eb) }
}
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
        let mut incoming: SiftKll = FromZeros::new_zeroed();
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
