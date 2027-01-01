use crate::leaf::pg;
use sift_abi::HostRel;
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
