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
#[repr(C)]
struct HashScan {
    table: *mut sift_pg_sys::pg::HTAB,
    bucket: u32,
    entry: *mut c_void,
    has_hash: bool,
    hash: u32,
}
pub(crate) struct PgHash<K, V>(*mut c_void, core::marker::PhantomData<(K, V)>);
impl<K, V> Copy for PgHash<K, V> {}
impl<K, V> Clone for PgHash<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<K, V> PgHash<K, V> {
    pub(crate) const fn null() -> Self {
        Self(ptr::null_mut(), core::marker::PhantomData)
    }
    pub(crate) fn initialized(self) -> bool {
        !self.0.is_null()
    }
    pub(crate) unsafe fn create(cx: &HostMemCtx, name: &'static CStr) -> Self {
        let mut table = ptr::null_mut();
        unsafe {
            pg_global::call(|err| {
                sift_pdl_pg_hash_create(
                    64,
                    name.as_ptr().cast_mut().cast(),
                    cx.as_ptr(),
                    size_of::<K>() as u64,
                    size_of::<V>() as u64,
                    &mut table,
                    err,
                )
            });
        }
        Self(table, core::marker::PhantomData)
    }
    pub(crate) unsafe fn len(self) -> usize {
        unsafe { sift_pdl_pg_hash_get_num_entries(self.0.cast()) as usize }
    }
    pub(crate) unsafe fn find(&self, key: &K) -> Option<&V> {
        unsafe { self.search(key, 0).map(|entry| &*entry.get().cast::<V>()) }
    }
    pub(crate) unsafe fn insert(&self, key: &K, value: V) {
        unsafe {
            self.search(key, 1).map(|entry| (*entry.get()).write(value));
        }
    }
    pub(crate) unsafe fn remove(&self, key: &K) {
        unsafe { self.search(key, 2) };
    }
    unsafe fn search(&self, key: &K, action: i64) -> Option<&core::cell::UnsafeCell<core::mem::MaybeUninit<V>>> {
        let mut out = ptr::null_mut();
        unsafe {
            pg_global::call(|err| {
                sift_pdl_pg_hash_search(
                    action,
                    self.0.cast(),
                    ptr::from_ref(key).cast_mut().cast(),
                    &mut out,
                    &mut 0,
                    err,
                )
            });
        }
        if action == 2 {
            None
        } else {
            unsafe { out.cast::<core::cell::UnsafeCell<core::mem::MaybeUninit<V>>>().as_ref() }
        }
    }
    pub(crate) unsafe fn visit(self, mut f: impl FnMut(&V)) {
        use sift_pg_base::pg::externs::{hash_seq_init, hash_seq_search};
        let mut seq = core::mem::MaybeUninit::<HashScan>::uninit();
        let scan = seq.as_mut_ptr().cast();
        unsafe { hash_seq_init(scan, self.0.cast()) };
        loop {
            let entry = unsafe { hash_seq_search(scan) };
            if entry.is_null() {
                break;
            }
            f(unsafe { &*entry.cast::<V>() });
        }
    }
}
