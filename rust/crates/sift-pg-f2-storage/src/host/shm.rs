use super::*;
use sift_host::SiftError;
#[derive(Debug)]
pub struct ShmHost {
    pub sift_comb_pool_init: sift_pg_base::host_type!(rs_unsafe, (*mut CCombPool), ()),
    pub sift_shm_dhash_delete: sift_pg_base::host_type!(rs_unsafe, (&CDHashLocal, &[u8], u64), bool),
    pub sift_shm_dhash_delete_if:
        sift_pg_base::host_type!(rs_unsafe, (&CDHashLocal, &mut dyn FnMut(&[u8]) -> bool), u64),
    pub sift_shm_dhash_pin_or_insert: sift_pg_base::host_type!(
        rs_unsafe,
        (&CDHashLocal, &[u8], u64, &mut dyn FnMut(&[core::cell::Cell<u8>])),
        Option<CDHashPin>
    ),
    pub sift_shm_dhash_unpin: sift_pg_base::host_type!(rs_unsafe, (&CDHashLocal, &CDHashPin), ()),
    pub sift_lease_gen_cursor: sift_pg_base::host_type!(rs_safe, (&sift_shm::RelFileLocator), Result<u64, SiftError>),
    pub sift_lease_page_drain: sift_pg_base::host_type!(rs_safe, (&sift_shm::RelFileLocator, &mut [u32; 32]), Result<usize, SiftError>),
    pub sift_lease_page_fill: sift_pg_base::host_type!(rs_safe, (&[u32]), usize),
    pub sift_lease_page_recovered: sift_pg_base::host_type!(rs_safe, (), ()),
    pub sift_lease_page_room:
        sift_pg_base::host_type!(rs_safe, (&sift_shm::RelFileLocator), Result<Option<bool>, SiftError>),
    pub lease_generations_take:
        sift_pg_base::host_type!(rs_safe, (&sift_shm::RelFileLocator, u64), Result<Option<u64>, SiftError>),
    pub lease_pages_take: sift_pg_base::host_type!(rs_safe, (&sift_shm::RelFileLocator, &mut [u32]), Result<bool, SiftError>),
    pub sift_lease_retired_drain: sift_pg_base::host_type!(
        rs_safe,
        (&sift_shm::RelFileLocator, &mut [u32; 32]),
        Result<Option<usize>, SiftError>
    ),
    #[cfg(feature = "testing")]
    pub sift_lease_test_evict: sift_pg_base::host_type!(rs_safe, (&sift_shm::RelFileLocator), Result<i32, SiftError>),
    pub sift_lease_vblock_cursor: sift_pg_base::host_type!(rs_safe, (&sift_shm::RelFileLocator), Result<u64, SiftError>),
    pub manifest_invalidate: sift_pg_base::host_type!(rs_safe, (&sift_shm::RelFileLocator), Result<(), SiftError>),
    pub sift_shm_manifest_register_invalidator: sift_pg_base::host_type!(
        rs_safe,
        (
            core::option::Option<unsafe extern "C" fn(*const sift_shm::RelFileLocator)>,
            core::option::Option<unsafe extern "C" fn(u32)>
        ),
        ()
    ),
}
