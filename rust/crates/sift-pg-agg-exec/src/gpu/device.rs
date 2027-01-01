//! The device that this process keeps open: a session for itself, or the worker for all of them.
use crate::gpu::shared::Want;
use crate::host::{sift_cache_register, sift_cache_tick, sift_xact_callback};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::abi::consts::{
    XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PREPARE,
};
use sift_pg_base::abi::shared_types::{CCacheKind, SyncCacheKind};
use sift_pg_base::pg::externs::on_proc_exit;
use sift_vulkan::{Caps, Gpu, Seat};

#[derive(Debug)]
struct DeviceKept {
    seat: Seat,
    /// When a scan of this session used it, on the clock of the caches.
    used: u64,
    has_hooks: bool,
}
sift_pg_base::pg_backend_local! {
    static KEPT: RefCell<DeviceKept> = const { RefCell::new(DeviceKept { seat: Seat::new(), used: 0, has_hooks: false }) };
}
static CACHE: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"gpu local".as_ptr(),
    oldest: Some(oldest),
    evict_one: Some(evict_one),
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: Some(bytes),
    ctx: ptr::null_mut(),
});

/// Calls `body` with the open device; `None` when there is none, or when it is in use.
pub fn with<R>(body: impl FnOnce(&mut Gpu) -> R) -> Option<R> {
    KEPT.with(|kept| kept.try_borrow_mut().ok()?.seat.gpu.as_mut().map(body))
}
/// Opens the device that `want` names, or keeps the one that is open.
pub fn follow(want: &Want) -> Result<Caps, String> {
    KEPT.with(|kept| {
        let kept = &mut *kept.borrow_mut();
        kept.seat.follow(&want.device.to_string(), want.software, want.cache_bytes()).map(|gpu| *gpu.caps())
    })
}
/// Opens a device of this session alone. It gives back its memory at the end of a transaction, or when the caches grow.
pub fn open_own(want: &Want, host_budget: u64) -> Result<Caps, String> {
    let caps = follow(want)?;
    with(|gpu| gpu.host_budget = host_budget);
    let has_hooks = KEPT.with(|kept| {
        let kept = &mut *kept.borrow_mut();
        kept.used = sift_cache_tick();
        core::mem::replace(&mut kept.has_hooks, true)
    });
    if !has_hooks {
        // SAFETY: the cache and the callbacks stay as long as the process.
        unsafe {
            sift_cache_register(&CACHE.0);
            on_proc_exit(at_exit, 0);
        }
        sift_xact_callback(Some(at_transaction_end), ptr::null_mut());
    }
    Ok(caps)
}
pub fn close() {
    KEPT.with(|kept| {
        if let Ok(mut kept) = kept.try_borrow_mut() {
            kept.seat.gpu = None;
        }
    });
}

unsafe extern "C" fn at_exit(_code: c_int, _arg: usize) {
    close();
}
unsafe extern "C" fn at_transaction_end(event: c_int, _arg: *mut c_void) {
    const ENDS: [c_int; 5] = [
        XACT_EVENT_COMMIT,
        XACT_EVENT_ABORT,
        XACT_EVENT_PREPARE,
        XACT_EVENT_PARALLEL_COMMIT,
        XACT_EVENT_PARALLEL_ABORT,
    ];
    if ENDS.contains(&event) {
        with(|gpu| gpu.release(false));
    }
}
unsafe extern "C" fn oldest(_ctx: *mut c_void) -> u64 {
    KEPT.with(|kept| match kept.try_borrow() {
        Ok(kept) if kept.seat.gpu.as_ref().is_some_and(|gpu| gpu.caps().cache_bytes > 0) => kept.used,
        _ => u64::MAX,
    })
}
unsafe extern "C" fn evict_one(_ctx: *mut c_void) -> bool {
    with(|gpu| gpu.release(true)).unwrap_or(false)
}
unsafe extern "C" fn bytes(_ctx: *mut c_void) -> usize {
    with(|gpu| gpu.host_ledger().bytes() as usize).unwrap_or(0)
}
