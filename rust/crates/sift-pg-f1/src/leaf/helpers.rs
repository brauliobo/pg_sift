use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_dir_read;
use crate::common::host_out;
use crate::leaf::pg;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_host::SiftError;
#[derive(Default)]
pub(crate) struct CpgDirRead {
    pub snap: *mut sift_abi::handles::SiftDirSnapshot,
    pub segs: *mut SiftSegEntry,
    pub nsegs: c_int,
    pub ver: u64,
    pub meta: *mut sift_abi::handles::SiftMetaPageData,
}
#[inline]
pub(crate) unsafe fn cpg_dir_read(index: &HostRel) -> Result<CpgDirRead, SiftError> {
    host_out(CpgDirRead::default(), |out, err| unsafe {
        sift_cpg_dir_read(
            index.as_ptr(),
            &mut out.snap,
            &mut out.segs,
            &mut out.nsegs,
            &mut out.ver,
            &mut out.meta,
            err,
        )
    })
}
pub(crate) unsafe fn index_attribute(index: &HostRel, position: i64) -> (u32, pg::AttributeInfo) {
    let (typid, call) = {
        let value = unsafe { pg::index_attribute(index.as_ptr().cast(), position) };
        (value.0, value)
    };
    (typid as u32, call)
}
pub(crate) unsafe fn maintenance_index_info(index: &HostRel) -> pg::MaintenanceSettings {
    unsafe { pg::maintenance_settings(index.as_ptr().cast(), 0, 0) }
}
