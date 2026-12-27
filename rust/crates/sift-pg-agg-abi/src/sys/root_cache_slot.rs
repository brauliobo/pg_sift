use core::ffi::c_void;
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PgMemCtxCallback {
    pub func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
    pub next: *mut PgMemCtxCallback,
}
