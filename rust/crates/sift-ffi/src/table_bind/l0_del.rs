use sift_pg_table::host::L0BHost;

pub(super) static TABLE: L0BHost = L0BHost {
    #[cfg(feature = "host-pg")]
    st_ndels_mut: crate::f2::storage::l0::ops::st_ndels_mut,
};
