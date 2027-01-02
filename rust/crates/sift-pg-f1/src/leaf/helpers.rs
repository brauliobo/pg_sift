use crate::leaf::pg;
use sift_abi::HostRel;
pub(crate) fn index_attribute(index: &HostRel, position: i64) -> (u32, pg::AttributeInfo) {
    let natts =
        unsafe { sift_pg_base::sys::pg_tupdesc_natts(sift_pg_base::sys::pg_relation_desc(index.as_ptr().cast())) };
    assert!(
        position >= 0 && position < i64::from(natts),
        "index attribute position {position} out of range (natts={natts})"
    );
    let (typid, call) = {
        let value = unsafe { pg::index_attribute(index.as_ptr().cast(), position) };
        (value.0, value)
    };
    (typid as u32, call)
}
pub(crate) fn maintenance_index_info(index: &HostRel) -> pg::MaintenanceSettings {
    unsafe { pg::maintenance_settings(index.as_ptr().cast(), 0, 0) }
}
