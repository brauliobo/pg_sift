//! Shared-memory keyed dimension cache control block and scope lock.

use crate::crt::host::pg_syms::{dsa_get_total_size, sift_pg_tranche_new, sift_pg_tranche_register};
use crate::csys::dsmreg_entry::sift_dsm_try_warm;
use crate::shm::dhash::{CDHashLocal, DHashCtrl, sift_shm_dhash_attach};
use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_host::SiftError;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::zero::zero_slice;
use sift_pg_sys::pg::{LWLock, LWLockAcquire, LWLockInitialize, LWLockMode, LWLockRelease};

const SCOPE_BYTES: usize = 64 * 8 * 144;

#[repr(C, align(64))]
struct KeyedDimShm {
    tranche: c_int,
    next_gen: AtomicU64,
    expr_epoch: AtomicU64,
    type_epoch: AtomicU64,
    scope_tick: AtomicU64,
    scope_lock: UnsafeCell<LWLock>,
    scopes_raw: UnsafeCell<[u8; SCOPE_BYTES]>,
    probes: DHashCtrl,
}

sift_pg_base::pg_backend_local! {
    static CTRL: Cell<*mut KeyedDimShm> = const { Cell::new(ptr::null_mut()) };
    static PROBES: UnsafeCell<CDHashLocal> = const {
        UnsafeCell::new(CDHashLocal {
            ctrl: ptr::null_mut(),
            area: ptr::null_mut(),
            area_cx: ptr::null_mut(),
            exit_registered: false,
        })
    };
}

unsafe extern "C" fn keyed_init(raw: *mut c_void, _arg: *mut c_void) {
    let addr = raw.addr();
    let aligned = raw.with_addr((addr + 63) & !63).cast::<KeyedDimShm>();
    // SAFETY: `sift_dsm_try_warm` allocated `size_of::<KeyedDimShm>() + 64` bytes for exclusive init.
    unsafe {
        zero_slice(aligned.cast::<u8>(), size_of::<KeyedDimShm>());
        let tranche = sift_pg_tranche_new(c"SiftKeyedDim".as_ptr());
        (*aligned).tranche = tranche;
        (*aligned).expr_epoch.store(1, Ordering::Relaxed);
        (*aligned).type_epoch.store(1, Ordering::Relaxed);
        LWLockInitialize((*aligned).scope_lock.get(), tranche);
        DHashCtrl::init(&raw mut (*aligned).probes, tranche, 32, 520);
    }
}

pub fn attach(create: bool) -> Result<bool, SiftError> {
    // SAFETY: backend-local DSM attach + shared `DHashCtrl` attach under `pg_try_call`.
    unsafe {
        pg_try_call(|| {
            let mut ctrl = CTRL.with(Cell::get);
            if ctrl.is_null() {
                let raw =
                    sift_dsm_try_warm(c"sift_keyed_dim_1".as_ptr(), size_of::<KeyedDimShm>() + 64, keyed_init, true);
                if raw.is_null() {
                    return false;
                }
                let addr = raw.addr();
                ctrl = raw.with_addr((addr + 63) & !63).cast::<KeyedDimShm>();
                CTRL.with(|c| c.set(ctrl));
                sift_pg_tranche_register((*ctrl).tranche, c"SiftKeyedDim".as_ptr());
            }
            sift_shm_dhash_attach(
                PROBES.with(UnsafeCell::get).cast(),
                (&raw mut (*ctrl).probes).cast(),
                create,
                c"sift cache keyed dim probes".as_ptr(),
            )
        })
    }
}

pub fn probes() -> *mut c_void {
    PROBES.with(UnsafeCell::get).cast()
}

pub fn size() -> Result<u64, SiftError> {
    // SAFETY: `PROBES` is backend-local; `dsa_get_total_size` is called only when `area` is attached.
    unsafe {
        let area = (*PROBES.with(UnsafeCell::get)).area;
        if area.is_null() {
            return Ok(0);
        }
        pg_try_call(|| dsa_get_total_size(area.cast()) as u64)
    }
}

pub fn epochs() -> Option<(u64, u64)> {
    let ctrl = CTRL.with(Cell::get);
    // SAFETY: `CTRL` and `PROBES` are backend-local pointers to attached SHM.
    unsafe {
        if ctrl.is_null() || (*PROBES.with(UnsafeCell::get)).area.is_null() {
            return None;
        }
        Some(((*ctrl).expr_epoch.load(Ordering::Relaxed), (*ctrl).type_epoch.load(Ordering::Relaxed)))
    }
}

pub fn bump_expr() {
    let ctrl = CTRL.with(Cell::get);
    if !ctrl.is_null() {
        // SAFETY: `ctrl` points to attached `KeyedDimShm`.
        unsafe { (*ctrl).expr_epoch.fetch_add(1, Ordering::Relaxed) };
    }
}

pub fn bump_type() {
    let ctrl = CTRL.with(Cell::get);
    if !ctrl.is_null() {
        // SAFETY: `ctrl` points to attached `KeyedDimShm`.
        unsafe { (*ctrl).type_epoch.fetch_add(1, Ordering::Relaxed) };
    }
}

pub fn scope_lock(set: u32, exclusive: bool) -> Result<*mut c_void, SiftError> {
    let ctrl = CTRL.with(Cell::get);
    let mode = if exclusive { LWLockMode::LW_EXCLUSIVE } else { LWLockMode::LW_SHARED };
    // SAFETY: `ctrl` is attached and `set < 64`.
    unsafe {
        pg_try_call(|| {
            LWLockAcquire((*ctrl).scope_lock.get(), mode);
            (*ctrl).scopes_raw.get().cast::<u8>().add(set as usize * 8 * 144).cast()
        })
    }
}

pub fn scope_unlock() {
    let ctrl = CTRL.with(Cell::get);
    if !ctrl.is_null() {
        // SAFETY: caller holds `scope_lock`.
        unsafe { LWLockRelease((*ctrl).scope_lock.get()) };
    }
}

pub fn generation() -> (u64, u64) {
    let ctrl = CTRL.with(Cell::get);
    // SAFETY: `ctrl` is attached.
    unsafe {
        let g = (*ctrl).next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let t = (*ctrl).scope_tick.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        (g, t)
    }
}
