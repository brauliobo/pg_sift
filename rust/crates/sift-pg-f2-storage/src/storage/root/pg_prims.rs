pub use crate::buf_page_pg::write::{
    sift_f2_pg_maint_step_budget_spent, sift_f2_pg_meta_manifest_version_try, sift_f2_pg_mf_commit_update_try,
    sift_f2_pg_mf_read_parts_try, sift_f2_pg_mf_read_range_try,
};
pub use crate::f2::storage::abi::consts::{PG_EXCLUSIVE_LOCK, SIFT_PART_CHANGE};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::abi::structs::{CSiftManifestRead, CSiftPartitionEntry};
pub use crate::f2::storage::compact::runner::vac::pg_leaves::sift_f2_pg_check_interrupts_try;
pub use crate::f2::storage::l0::del::pg_hooks::del_manifest_find_entry;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_manifest::bounds::BoundBytes;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::types::{sift_f2_pg_horizon_vac_begin_try, sift_f2_pg_vac_delay_point_try};
#[derive(Debug)]
pub struct VacReadGuard<'a> {
    rel: &'a HostRel,
}
impl<'a> VacReadGuard<'a> {
    pub fn begin(rel: &'a HostRel) -> Result<Self, SiftError> {
        unsafe { sift_pg_base::host_result!(sift_f2_pg_horizon_vac_begin_try(rel.as_ptr())) }?;
        Ok(Self { rel })
    }
}
impl Drop for VacReadGuard<'_> {
    fn drop(&mut self) {
        unsafe { (crate::host::bindings().crt.sift_horizon_vacuum_read_end)(self.rel.as_ptr()) };
    }
}
pub fn mf_read_parts(rel: &HostRel, e: &CSiftPartitionEntry) -> Result<Vec<CSiftPartDesc>, SiftError> {
    let (mut out, mut np) = (ptr::null_mut::<CSiftPartDesc>(), 0);
    unsafe {
        sift_pg_base::host_result!(sift_f2_pg_mf_read_parts_try(rel.as_ptr(), e, (&raw mut out).cast(), &mut np))?;
        let parts = sift_pg_base::guard::opt_slice(out, np.max(0) as usize).to_vec();
        sift_pg_base::guard::free_opt(out);
        Ok(parts)
    }
}
/// The partition entries of a key range, freed with this value.
#[derive(Debug)]
pub struct ManifestRange(CSiftManifestRead);
impl ManifestRange {
    pub const fn version(&self) -> u64 {
        self.0.version
    }

    /// The manifest pages that the read went through.
    pub const fn pages(&self) -> c_int {
        self.0.pages
    }
}
impl core::ops::Deref for ManifestRange {
    type Target = [CSiftPartitionEntry];

    fn deref(&self) -> &[CSiftPartitionEntry] {
        // SAFETY: the read gave `n` entries, which only `drop` frees.
        unsafe { sift_pg_base::guard::opt_slice(self.0.entries, self.0.n.max(0) as usize) }
    }
}
impl Drop for ManifestRange {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the entries.
        unsafe { sift_pg_base::guard::free_opt(self.0.entries) };
    }
}
pub fn mf_read_range(
    rel: &HostRel,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
) -> Result<ManifestRange, SiftError> {
    sift_pg_base::guard::host_out(FromZeros::new_zeroed(), |out, eb| unsafe {
        sift_f2_pg_mf_read_range_try(
            rel.as_ptr(),
            lo.map_or(ptr::null(), |b| b.as_ptr()),
            hi.map_or(ptr::null(), |b| b.as_ptr()),
            out,
            eb,
        )
    })
    .map(ManifestRange)
}
pub fn mf_find_entry(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
) -> Result<Option<CSiftPartitionEntry>, SiftError> {
    let (found, entry) = del_manifest_find_entry(rel, part_id, Some(key_lo))?;
    Ok(found.then_some(entry))
}
pub fn vac_delay_point() -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_f2_pg_vac_delay_point_try()) }
}
pub(crate) use crate::storage::l0::ops::pg::l0::pace_pay;
pub fn meta_manifest_version(rel: &HostRel) -> Result<u64, SiftError> {
    sift_pg_base::guard::host_out(0, |ver, eb| unsafe { sift_f2_pg_meta_manifest_version_try(rel.as_ptr(), ver, eb) })
}
