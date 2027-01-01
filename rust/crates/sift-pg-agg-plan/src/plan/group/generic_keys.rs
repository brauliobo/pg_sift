use crate::plan::spill::ht::RsGenKey;
use sift_ht::distinct::genkey::GenKeyTable;

impl RsGenKey {
    // The first field of the C layout is the table owned by this key.
    pub(super) fn table(&self) -> &GenKeyTable {
        unsafe { &**core::ptr::from_ref(self).cast::<*const GenKeyTable>() }
    }
    pub(super) fn presize(&mut self, n: u32) {
        unsafe { &mut **core::ptr::from_mut(self).cast::<*mut GenKeyTable>() }.presize(n);
    }
}
pub unsafe fn sift_genkey_bytes(k: *const sift_abi::PgNode) -> u64 {
    unsafe { &*k.cast::<RsGenKey>() }.table().bytes()
}
