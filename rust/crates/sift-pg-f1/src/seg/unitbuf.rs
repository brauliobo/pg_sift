use crate::seg::{SIFT_COL_PAD, SegPrivC, SiftColSegmentC};
use crate::table::host_helpers::host_free;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_base::host_result;
use std::sync::Mutex;
const UNIT_KEEP: usize = 4;
const UNIT_KEEP_BYTES: usize = 4usize << 20;
#[derive(Copy, Clone)]
struct SpareBuf {
    buf: *mut u8,
    cap: usize,
}
unsafe impl Send for SpareBuf {}
struct UnitPool {
    cx: *mut HostMemCtx,
    spares: Vec<SpareBuf>,
    tick: u64,
}
unsafe impl Send for UnitPool {}
static UNIT_POOL: Mutex<UnitPool> = Mutex::new(UnitPool {
    cx: ptr::null_mut(),
    spares: Vec::new(),
    tick: 0,
});
use crate::leaf::segment_callbacks::sift_r3_unit_cache_init;
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_unit_spare_oldest() -> u64 {
    let pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
    if pool.spares.is_empty() {
        u64::MAX
    } else {
        pool.tick
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_unit_spare_evict_one() -> bool {
    let popped = {
        let mut pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
        pool.spares.pop()
    };
    if let Some(sp) = popped {
        unsafe { crate::host::sift_cache_free(sp.buf.cast()) };
        true
    } else {
        false
    }
}
pub(crate) unsafe fn unit_give_back(pv: *mut SegPrivC) {
    unsafe {
        let pvr = &mut *pv;
        if pvr.unitbuf.is_null() {
            return;
        }
        let (buf, cap) = (pvr.unitbuf, pvr.unitcap);
        pvr.unitbuf = ptr::null_mut();
        pvr.unitcap = 0;
        let limit = UNIT_KEEP_BYTES.min(crate::host::sift_cache_scan_bytes());
        let mut keep = false;
        {
            let mut pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
            if pool.spares.len() < UNIT_KEEP && cap <= limit {
                pool.spares.push(SpareBuf { buf, cap });
                pool.tick = crate::host::sift_cache_tick();
                keep = true;
            }
        }
        if !keep {
            host_free(buf);
        }
    }
}
pub unsafe extern "C" fn sift_rs_unit_release_cb(arg: *mut c_void) {
    unsafe { unit_give_back(arg.cast()) };
}
pub unsafe fn sift_cseg_unit_release(seg: *mut SiftColSegmentC) {
    unsafe { unit_give_back((*seg).priv_ptr) };
}
pub unsafe fn sift_cseg_unit_bytes(seg: *const SiftColSegmentC) -> usize {
    unsafe { (*(*seg).priv_ptr).unitcap }
}
pub(crate) unsafe fn cseg_unit_room_impl(
    seg: *mut SiftColSegmentC,
    pv: *mut SegPrivC,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pvr = &mut *pv;
        let need = (len as usize) + SIFT_COL_PAD;
        let grow = pvr.unitcap.saturating_mul(2);
        if need <= pvr.unitcap {
            return Ok(());
        }
        if !pvr.unit_kept {
            let need_init = {
                let pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
                pool.cx.is_null()
            };
            if need_init {
                let cx = sift_r3_unit_cache_init()?;
                let mut pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
                pool.cx = cx;
            }
            host_result!(crate::execution_kernels::sift_host_mcxt_register_cb(
                (*seg).mcxt,
                sift_rs_unit_release_cb,
                pv.cast()
            ))?;
            pvr.unit_kept = true;
        }
        if pvr.unitbuf.is_null() {
            let mut pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
            if !pool.spares.is_empty() {
                let last = pool.spares.len() - 1;
                let mut best = last;
                for i in 0..last {
                    let cap = pool.spares[i].cap;
                    let pick = pool.spares[best].cap;
                    if if pick < need {
                        cap > pick
                    } else {
                        cap >= need && cap < pick
                    } {
                        best = i;
                    }
                }
                let sp = pool.spares.swap_remove(best);
                pvr.unitbuf = sp.buf;
                pvr.unitcap = sp.cap;
            }
        }
        if need > pvr.unitcap {
            let cap = need.max(grow);
            let cx = {
                let pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
                pool.cx
            };
            pvr.unitbuf = crate::common::regrow_huge_in(cx, pvr.unitbuf.cast(), cap)?.cast();
            pvr.unitcap = cap;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_unit_room(
    seg: *mut SiftColSegmentC,
    pv: *mut SegPrivC,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { cseg_unit_room_impl(seg, pv, len) }
}
