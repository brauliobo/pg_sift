use sift_ht::distinct::genkey::GenKeyTable;
#[inline]
pub unsafe fn genkey_ref_inner<'a>(k: *const sift_abi::PgNode) -> &'a GenKeyTable {
    unsafe { &**k.cast::<*const GenKeyTable>() }
}
#[inline]
unsafe fn genkey_mut<'a>(k: *mut sift_abi::PgNode) -> &'a mut GenKeyTable {
    unsafe { &mut **k.cast::<*mut GenKeyTable>() }
}
pub unsafe fn sift_genkey_presize(k: *mut sift_abi::PgNode, n: u32) {
    unsafe { genkey_mut(k) }.presize(n);
}
pub unsafe fn sift_genkey_datum(k: *const sift_abi::PgNode, code: u32) -> usize {
    unsafe { genkey_ref_inner(k) }.datum(code)
}
pub unsafe fn sift_genkey_code_hash(k: *const sift_abi::PgNode, code: u32) -> u32 {
    unsafe { genkey_ref_inner(k) }.code_hash(code)
}
pub unsafe fn sift_genkey_bytes(k: *const sift_abi::PgNode) -> u64 {
    unsafe { genkey_ref_inner(k) }.bytes()
}
