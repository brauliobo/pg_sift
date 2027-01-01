use crate::abi::sift_types::CAdmitLedger;
use crate::crt::host::pg;
use crate::csys::dsmreg_entry::sift_dsm_try_warm;
use core::cell::Cell;
use core::ffi::c_void;
use core::{mem, ptr};

pub(in crate::crt::host) unsafe extern "C" fn zero_init<T, const ALIGN: usize>(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: the new shared memory has room for a `T` after the first aligned address.
    let first = ptr.cast::<u8>();
    unsafe { sift_pg_base::zero::zero_slice(first.wrapping_add(first.align_offset(ALIGN.max(1))).cast::<T>(), 1) };
}

sift_pg_base::pg_backend_local! {
    static ADMIT_LEDGER: Cell<Option<&'static CAdmitLedger>> = const { Cell::new(None) };
    static ADMIT_TRIED: Cell<bool> = const { Cell::new(false) };
}
/// The ledger of admitted memory. Without `attach` none when this backend has not attached it yet.
pub(crate) fn shm_ledger_get(attach: bool) -> Option<&'static CAdmitLedger> {
    if attach && !ADMIT_TRIED.replace(true) {
        let init = zero_init::<CAdmitLedger, 128>;
        let bytes = mem::size_of::<CAdmitLedger>() + 128;
        // SAFETY: the segment holds a ledger behind its alignment, and stays mapped while the backend lives.
        let ledger = unsafe {
            let raw = sift_dsm_try_warm(c"sift_shm_admit_1".as_ptr(), bytes, init, false).cast::<u8>();
            (!raw.is_null()).then(|| &*raw.wrapping_add(raw.align_offset(128)).cast::<CAdmitLedger>())
        };
        ADMIT_LEDGER.set(ledger);
    }
    ADMIT_LEDGER.get()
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
