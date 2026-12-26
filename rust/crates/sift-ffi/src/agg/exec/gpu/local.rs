//! Per-backend local Vulkan device lifecycle replacing `src/agg/gpu/local.c`.
//!
//! Keeps one `SiftVkSeat` per backend session, releases job buffers at
//! transaction end, and evicts the decoded-chunk cache under backend cache
//! pressure (`sift.backend_cache_kb`).

use crate::agg::exec::abi::pg_sys::sift_gpu_cache_mb;
use crate::agg::exec::abi::pg_sys::sift_gpu_device;
use crate::agg::exec::abi::pg_sys::sift_gpu_mode;
use crate::pg::externs::work_mem;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI64, AtomicU8, Ordering};

use crate::agg::exec::gpu::vk::abi::{SiftVk, SiftVkSeat};
use crate::agg::exec::gpu::vk::cache::sift_vk_release;
use crate::agg::exec::gpu::vk::mem::{
    sift_vk_caps, sift_vk_seat_close, sift_vk_seat_follow, sift_vk_set_account,
    sift_vk_set_host_budget,
};
use crate::r3_core_ffi::cachebudget::CCacheKind;
use crate::r3_core_ffi::cachebudget_evict::{sift_cache_register, sift_cache_tick};
use crate::r3_core_ffi::dispatch::sift_xact_callback;
use sift_gpu::worker_proto::local_host_budget;

use crate::abi::consts::XACT_EVENT_ABORT;
use crate::abi::consts::XACT_EVENT_COMMIT;
use crate::abi::consts::XACT_EVENT_PARALLEL_ABORT;
use crate::abi::consts::XACT_EVENT_PARALLEL_COMMIT;
use crate::abi::consts::XACT_EVENT_PREPARE;
use crate::agg::exec::consts::SIFT_GPU_ON;

unsafe extern "C" {
    fn on_proc_exit(function: unsafe extern "C" fn(c_int, u64), arg: u64);
}

struct LocalDevice {
    seat: SiftVkSeat,
    tick: u64,
    hooks: bool,
}

impl LocalDevice {
    const fn new() -> Self {
        Self {
            seat: SiftVkSeat {
                vk: ptr::null_mut(),
                device: [0; 64],
                software: false,
                cache_bytes: 0,
                opens: 0,
                failed_ms: 0.0,
                err: [0; 200],
            },
            tick: 0,
            hooks: false,
        }
    }
}

thread_local! {
    static LOCAL: RefCell<LocalDevice> = const { RefCell::new(LocalDevice::new()) };
}

static LOCAL_HOST_BYTES: AtomicI64 = AtomicI64::new(0);
static LOCAL_ERR: [AtomicU8; 200] = [const { AtomicU8::new(0) }; 200];

struct SyncCacheKind(CCacheKind);

// SAFETY: `LOCAL_CACHE_KIND` holds immutable function pointers and a static C string
// registered on the single-threaded PostgreSQL backend.
unsafe impl Sync for SyncCacheKind {}

static LOCAL_CACHE_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"gpu local".as_ptr(),
    oldest: Some(local_oldest),
    evict_one: Some(local_evict_one),
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: Some(local_bytes),
    ctx: ptr::null_mut(),
});

unsafe extern "C" fn local_account(_arg: *mut c_void, delta: i64) {
    let cur = LOCAL_HOST_BYTES.load(Ordering::Relaxed);
    LOCAL_HOST_BYTES.store(cur.saturating_add(delta).max(0), Ordering::Relaxed);
}

unsafe extern "C" fn local_bytes(_ctx: *mut c_void) -> usize {
    LOCAL_HOST_BYTES.load(Ordering::Relaxed).max(0) as usize
}

unsafe extern "C" fn local_exit(_code: c_int, _arg: u64) {
    LOCAL.with(|cell| {
        let mut dev = cell.borrow_mut();
        // SAFETY: `dev.seat` is exclusively owned by this backend thread.
        unsafe { sift_vk_seat_close(&mut dev.seat) };
    });
    LOCAL_HOST_BYTES.store(0, Ordering::Relaxed);
}

unsafe extern "C" fn local_xact(event: c_int, _arg: *mut c_void) {
    let is_end = matches!(
        event,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PREPARE
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    );
    if !is_end {
        return;
    }
    LOCAL.with(|cell| {
        let vk = cell.borrow().seat.vk;
        if !vk.is_null() {
            // SAFETY: `vk` is a live local device handle owned by `LOCAL`.
            unsafe { sift_vk_release(vk, false) };
        }
    });
}

unsafe extern "C" fn local_oldest(_ctx: *mut c_void) -> u64 {
    LOCAL.with(|cell| {
        let dev = cell.borrow();
        if dev.seat.vk.is_null() {
            return u64::MAX;
        }
        // SAFETY: `dev.seat.vk` is valid when non-null.
        let caps = unsafe { sift_vk_caps(dev.seat.vk) };
        // SAFETY: `sift_vk_caps` returns a valid pointer for a live device.
        if !caps.is_null() && unsafe { (*caps).cache_bytes } > 0 {
            dev.tick
        } else {
            u64::MAX
        }
    })
}

unsafe extern "C" fn local_evict_one(_ctx: *mut c_void) -> bool {
    LOCAL.with(|cell| {
        let vk = cell.borrow().seat.vk;
        // SAFETY: `vk` is valid when non-null.
        !vk.is_null() && unsafe { sift_vk_release(vk, true) }
    })
}

fn copy_err_to_static(err: &[c_char; 200]) -> *const c_char {
    for (slot, &ch) in LOCAL_ERR.iter().zip(err.iter()) {
        slot.store(ch as u8, Ordering::Relaxed);
    }
    LOCAL_ERR[199].store(0, Ordering::Relaxed);
    LOCAL_ERR.as_ptr().cast::<c_char>()
}

/// Opens or reuses the per-backend local Vulkan device (`sift_gpu_local_open`).
///
/// # Safety
/// `why` must be a valid writable pointer when `NULL` is returned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_local_open(why: *mut *const c_char) -> *mut SiftVk {
    // SAFETY: PostgreSQL GUC globals are readable on the backend thread.
    let (wm, mode, dev_name, cache_mb) =
        unsafe { (work_mem, sift_gpu_mode, sift_gpu_device, sift_gpu_cache_mb) };
    let host_budget = local_host_budget(wm);
    let cache_bytes = (cache_mb.max(0) as u64) << 20;

    LOCAL.with(|cell| {
        let mut dev = cell.borrow_mut();
        let opens = dev.seat.opens;
        // SAFETY: `dev.seat` is exclusively borrowed and `dev_name` is a PG GUC C string.
        let vk = unsafe {
            sift_vk_seat_follow(&mut dev.seat, dev_name, mode == SIFT_GPU_ON, cache_bytes)
        };
        if vk.is_null() {
            let err_ptr = copy_err_to_static(&dev.seat.err);
            if !why.is_null() {
                // SAFETY: caller provides writable `*why`.
                unsafe { *why = err_ptr };
            }
            return ptr::null_mut();
        }
        if dev.seat.opens != opens {
            if !dev.hooks {
                // SAFETY: `LOCAL_CACHE_KIND` has static lifetime; callbacks are C-ABI fns.
                unsafe {
                    sift_cache_register(&LOCAL_CACHE_KIND.0);
                    sift_xact_callback(Some(local_xact), ptr::null_mut());
                    on_proc_exit(local_exit, 0);
                }
                dev.hooks = true;
            }
            // SAFETY: `vk` is live; `local_account` updates `LOCAL_HOST_BYTES`.
            unsafe { sift_vk_set_account(vk, Some(local_account), ptr::null_mut()) };
        }
        // SAFETY: `vk` is live.
        unsafe { sift_vk_set_host_budget(vk, host_budget) };
        dev.tick = sift_cache_tick();
        vk
    })
}
