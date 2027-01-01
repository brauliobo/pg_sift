use crate::abi::sift_types::CAdmitLedger;
use crate::crt::host::pg;
use crate::csys::dsmreg_entry::sift_dsm_try_warm;
use core::cell::Cell;
use core::ffi::c_void;
use core::{mem, ptr};

#[inline]
pub(crate) fn type_align(align: usize, ptr: *mut u8) -> *mut u8 {
    let a = align.max(1);
    (((ptr as usize) + (a - 1)) & !(a - 1)) as *mut u8
}

struct ShmSlot<T> {
    ptr: Cell<*mut T>,
    tried: Cell<bool>,
}

impl<T> ShmSlot<T> {
    const fn new() -> Self {
        Self { ptr: Cell::new(ptr::null_mut()), tried: Cell::new(false) }
    }
    #[inline]
    fn get(&self) -> *mut T {
        self.ptr.get()
    }
    #[inline]
    fn get_or_init(&self, init: impl FnOnce() -> *mut T) -> *mut T {
        if !self.tried.replace(true) {
            self.ptr.set(init());
        }
        self.ptr.get()
    }
}

pub(in crate::crt::host) unsafe extern "C" fn zero_init<T, const ALIGN: usize>(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: the new shared memory has room for a `T` after the first aligned address.
    unsafe { sift_pg_base::zero::zero_slice(type_align(ALIGN, ptr.cast()).cast::<T>(), 1) };
}

sift_pg_base::pg_backend_local! {
    static ADMIT_LEDGER: ShmSlot<CAdmitLedger> = const { ShmSlot::new() };
}

pub(crate) fn relid_relam(relid: u32) -> u32 {
    let mut o = [0u64; 5];
    unsafe {
        if pg::sift_crt_pg_rel_info(relid, o.as_mut_ptr()) == 0 {
            return 0;
        }
        let am = o[2] as u32;
        let rel = ptr::with_exposed_provenance_mut::<u8>(o[4] as usize);
        crate::crt::host::pg_syms::RelationClose(rel.cast());
        am
    }
}

/// The ledger of admitted memory. Without `attach` null when this backend has not attached it yet.
pub(crate) fn shm_ledger_get(attach: bool) -> *mut u8 {
    ADMIT_LEDGER
        .with(|s| {
            if !attach {
                return s.get();
            }
            s.get_or_init(|| unsafe {
                let raw = sift_dsm_try_warm(
                    c"sift_shm_admit_1".as_ptr(),
                    mem::size_of::<CAdmitLedger>() + 128,
                    zero_init::<CAdmitLedger, 128>,
                    false,
                );
                if raw.is_null() { ptr::null_mut() } else { type_align(128, raw.cast()).cast() }
            })
        })
        .cast()
}
