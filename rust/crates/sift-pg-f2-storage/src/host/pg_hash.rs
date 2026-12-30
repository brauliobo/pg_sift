use core::ffi::{CStr, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
unsafe extern "C" {
    fn sift_pdl_pg_hash_get_num_entries(table: *mut sift_abi::HostRel) -> u64;
}
sift_pg_base::pg_status! {
    fn sift_pdl_pg_hash_create(n: i64, name: *mut core::ffi::c_char, cx: *mut sift_abi::HostMemCtx, key: u64, entry: u64, out: *mut *mut c_void);
    fn sift_pdl_pg_hash_search(action: i64, table: *mut sift_abi::HostRel, key: *mut u8, out: *mut *mut c_void, found: *mut u64);
}
#[derive(Clone, Copy, Default)]
pub(crate) struct PgHash(*mut c_void);
impl PgHash {
    pub(crate) const fn null() -> Self {
        Self(ptr::null_mut())
    }
    pub(crate) fn initialized(self) -> bool {
        !self.0.is_null()
    }
    pub(crate) unsafe fn create<K, V>(cx: *mut HostMemCtx, name: &'static CStr) -> Self {
        let mut table = ptr::null_mut();
        unsafe {
            pg_global::call(|err| {
                sift_pdl_pg_hash_create(
                    64,
                    crate::host::input_ptr(name.as_ptr()),
                    cx.cast(),
                    size_of::<K>() as u64,
                    size_of::<V>() as u64,
                    &mut table,
                    err,
                )
            });
        }
        Self(table)
    }
    pub(crate) unsafe fn len(self) -> usize {
        unsafe { sift_pdl_pg_hash_get_num_entries(self.0.cast()) as usize }
    }
    pub(crate) unsafe fn find<K>(self, key: &K) -> *mut c_void {
        unsafe { self.search(key, 0) }
    }
    pub(crate) unsafe fn enter<K>(self, key: &K) -> *mut c_void {
        unsafe { self.search(key, 1) }
    }
    pub(crate) unsafe fn remove<K>(self, key: &K) {
        unsafe { self.search(key, 2) };
    }
    unsafe fn search<K>(self, key: &K, action: i64) -> *mut c_void {
        let mut out = ptr::null_mut();
        unsafe {
            pg_global::call(|err| {
                sift_pdl_pg_hash_search(
                    action,
                    self.0.cast(),
                    crate::host::input_ptr(ptr::from_ref(key)),
                    &mut out,
                    &mut 0,
                    err,
                )
            });
        }
        out
    }
    pub(crate) unsafe fn visit(self, mut f: impl FnMut(*mut c_void)) {
        use sift_pg_base::pg::externs::{hash_seq_init, hash_seq_search};
        let mut seq = [0u64; 8];
        let scan = seq.as_mut_ptr().cast();
        unsafe { hash_seq_init(scan, self.0.cast()) };
        loop {
            let entry = unsafe { hash_seq_search(scan) };
            if entry.is_null() {
                break;
            }
            f(entry);
        }
    }
}
