use crate::pg::NodeOpt;
use crate::plan::spill::ht::RsGenKey;
use sift_ht::distinct::genkey::GenKeyTable;
use sift_pg_base::pg::borrow::PgRefOpt;

impl RsGenKey<'_> {
    // The first field of the C layout is the table owned by this key.
    pub(super) fn table(&self) -> &GenKeyTable {
        unsafe { &**core::ptr::from_ref(self).cast::<*const GenKeyTable>() }
    }
    pub(super) fn presize(&mut self, n: u32) {
        unsafe { &mut **core::ptr::from_mut(self).cast::<*mut GenKeyTable>() }.presize(n);
    }
}
pub unsafe fn sift_genkey_bytes(k: NodeOpt<'_>) -> u64 {
    unsafe { &*k.as_ptr().cast_const().cast::<RsGenKey<'_>>() }.table().bytes()
}
