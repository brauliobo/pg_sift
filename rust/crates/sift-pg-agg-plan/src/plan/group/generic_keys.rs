use core::ffi::c_void;
use sift_ht::distinct::genkey::GenKeyTable;
#[inline]
pub unsafe fn genkey_ref_inner<'a>(k: *const c_void) -> &'a GenKeyTable {
    unsafe { &**k.cast::<*const GenKeyTable>() }
}
#[inline]
unsafe fn genkey_mut<'a>(k: *mut c_void) -> &'a mut GenKeyTable {
    unsafe { &mut **k.cast::<*mut GenKeyTable>() }
}
pub unsafe fn sift_genkey_presize(k: *mut c_void, n: u32) {
    unsafe { genkey_mut(k) }.presize(n);
}
pub unsafe fn sift_genkey_datum(k: *const c_void, code: u32) -> usize {
    unsafe { genkey_ref_inner(k) }.datum(code)
}
pub unsafe fn sift_genkey_code_hash(k: *const c_void, code: u32) -> u32 {
    unsafe { genkey_ref_inner(k) }.code_hash(code)
}
pub unsafe fn sift_genkey_bytes(k: *const c_void) -> u64 {
    unsafe { genkey_ref_inner(k) }.bytes()
}
