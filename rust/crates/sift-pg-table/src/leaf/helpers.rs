use crate::common::INVALID_BLOCK_NUMBER;
use crate::host::sift_r3_del_manifest_find_entry_try;
use crate::leaf::{CSiftF2PgIo, slot_set_tid, vm_op};
use crate::leaf::{file_locator, rel_flags};
use crate::types::CSiftPartitionEntry;
use core::ffi::CStr;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields;
use sift_pg_base::zero::FromZeros;
use sift_shm::RelFileLocator;
#[repr(C)]
#[derive(Default, Debug)]
pub struct CItemPtr {
    pub bi_hi: u16,
    pub bi_lo: u16,
    pub ip_posid: u16,
}
pub fn rel_locator(rel: &HostRel) -> RelFileLocator {
    let loc = file_locator(rel);
    RelFileLocator { spc_oid: loc.spc_oid, db_oid: loc.db_oid, rel_number: loc.rel_number }
}
pub fn rel_id(rel: &HostRel) -> u32 {
    rel.oid()
}
pub fn rel_is_index(rel: &HostRel) -> bool {
    (rel_flags(rel) & (1 << 4)) != 0
}
pub fn vm_oldest_xid(rel: Option<&HostRel>) -> Result<u64, SiftError> {
    let mut io = CSiftF2PgIo { p0: rel.map_or(ptr::null_mut(), |r| r.as_ptr()).cast(), a: 14, ..Default::default() };
    vm_op(&mut io)?;
    Ok(io.u2)
}
pub fn ser_insert_check(rel: &HostRel) -> Result<(), SiftError> {
    crate::leaf::ser_op(rel, crate::leaf::Serializable::ConflictIn(u64::from(INVALID_BLOCK_NUMBER) << 16)).map(|_| ())
}
pub fn set_slot_tid_for_rel(slot: &sift_abi::HostSlot, rel: &HostRel, tid: u64) -> Result<(), SiftError> {
    slot_set_tid(slot, tid, rel_id(rel));
    Ok(())
}
pub fn cd_visit_n(id: u32, n: u64) {
    for _ in 0..n {
        crate::leaf::cd_visit_id(id);
    }
}
pub fn cd_check_dsm_fail(pat: &CStr) -> Result<(), SiftError> {
    if crate::leaf::cd_test_flag(pat) {
        let msg = match pat.to_bytes() {
            b"col_delta_dir_commit" => c"col_delta dir commit failed (col_delta_dir_commit)",
            _ => pat,
        };
        crate::leaf::cd_report_err(crate::leaf::CdError::DiskFull, msg)?;
    }
    Ok(())
}
pub fn find_manifest_entry_res(
    rel: &HostRel,
    pid: u64,
    key_lo: &[u8],
) -> Result<Option<CSiftPartitionEntry>, SiftError> {
    unsafe {
        let mut e: CSiftPartitionEntry = FromZeros::new_zeroed();
        let mut found = false;
        (sift_r3_del_manifest_find_entry_try(rel.as_ptr(), pid, key_lo.as_ptr(), (&raw mut e).cast(), &mut found))?;
        Ok(if found { Some(e) } else { None })
    }
}
