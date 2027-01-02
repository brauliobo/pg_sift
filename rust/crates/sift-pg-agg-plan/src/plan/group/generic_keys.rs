use crate::pg::NodeOpt;
use crate::plan::fields::{pg_safe_fns, pg_safe_methods};
use crate::plan::spill::ht::RsGenKey;
use sift_ht::distinct::genkey::GenKeyTable;

impl RsGenKey<'_> {
    // The first field of the C layout is the table owned by this key.
    pg_safe_methods! {
        pub(super) fn table(&self) -> &GenKeyTable => &**core::ptr::from_ref(self).cast::<*const GenKeyTable>();
    }
    pub(super) fn presize(&mut self, n: u32) {
        unsafe { &mut **core::ptr::from_mut(self).cast::<*mut GenKeyTable>() }.presize(n);
    }
}
pg_safe_fns! {
    pub fn sift_genkey_bytes(k: NodeOpt<'_>) -> u64 => {
        let Some(k) = k else { return 0 };
        (&*k.as_ptr().cast_const().cast::<RsGenKey<'_>>()).table().bytes()
    };
}
