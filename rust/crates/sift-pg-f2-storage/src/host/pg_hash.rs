use core::ffi::{CStr, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::pg_rs_call;

unsafe extern "C" {
    fn sift_pdl_pg_hash_create(
        n: i64,
        name: *mut c_void,
        cx: *mut c_void,
        key: u64,
        entry: u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pdl_pg_hash_search(
        action: i64,
        table: *mut c_void,
        key: *mut c_void,
        out: *mut *mut c_void,
        found: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pdl_pg_hash_get_num_entries(table: *mut c_void) -> u64;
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
            pg_rs_call(ptr::null_mut(), |err| {
                sift_pdl_pg_hash_create(
                    64,
                    name.as_ptr().cast_mut().cast(),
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
        unsafe { sift_pdl_pg_hash_get_num_entries(self.0) as usize }
    }
    pub(crate) unsafe fn find<K>(self, key: &K) -> *mut c_void {
        unsafe { self.search(key, 0) }
    }
    pub(crate) unsafe fn enter<K>(self, key: &K) -> *mut c_void {
        unsafe { self.search(key, 1) }
    }
    pub(crate) unsafe fn remove<K>(self, key: &K) {
        unsafe {
            self.search(key, 2);
        }
    }
    unsafe fn search<K>(self, key: &K, action: i64) -> *mut c_void {
        let mut out = ptr::null_mut();
        unsafe {
            pg_rs_call(ptr::null_mut(), |err| {
                sift_pdl_pg_hash_search(
                    action,
                    self.0,
                    ptr::from_ref(key).cast_mut().cast(),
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
        unsafe { hash_seq_init(scan, self.0) };
        loop {
            let entry = unsafe { hash_seq_search(scan) };
            if entry.is_null() {
                break;
            }
            f(entry);
        }
    }
}
