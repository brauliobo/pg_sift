use core::ptr;
/// C-ABI mirror of `SiftAggInCol` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInCol {
    pub attno: i16,
    pub typid: u32,
    pub r#type: u32,
    pub scale: i16,
    pub prec: u8,
    pub path: *const sift_abi::PgList,
    pub numeric_match: *const sift_pg_base::sys::pg::Const,
    pub jsonb_cast: bool,
    pub jint: bool,
}
sift_pg_base::from_zeros!(CSiftAggInCol);
pub type SiftAggBqCol =
    unsafe extern "C" fn(*mut core::ffi::c_void, *const CSiftAggInCol) -> *const crate::shared::exec_abi_vec::CSiftVec;
impl Default for CSiftAggInCol {
    fn default() -> Self {
        Self {
            attno: 0,
            typid: 0,
            r#type: 0,
            scale: 0,
            prec: 0,
            path: ptr::null(),
            numeric_match: ptr::null(),
            jsonb_cast: false,
            jint: false,
        }
    }
}
