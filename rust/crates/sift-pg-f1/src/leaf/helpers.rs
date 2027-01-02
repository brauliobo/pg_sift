use crate::leaf::pg;
use sift_abi::HostRel;
pub(crate) fn index_attribute(index: &HostRel, position: i64) -> (u32, pg::AttributeInfo) {
    unsafe {
        let natts = sift_pg_base::sys::pg_tupdesc_natts(sift_pg_base::sys::pg_relation_desc(index.as_ptr().cast()));
        assert!(
            (0..i64::from(natts)).contains(&position),
            "index attribute position {position} out of range ({natts})"
        );
        let value = pg::index_attribute(index.as_ptr().cast(), position);
        (value.0 as u32, value)
    }
}
pub(crate) fn maintenance_index_info(index: &HostRel) -> pg::MaintenanceSettings {
    unsafe { pg::maintenance_settings(index.as_ptr().cast(), 0, 0) }
}
