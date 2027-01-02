use core::ffi::c_void;
#[derive(Copy, Clone, Debug)]
pub struct SiftCoreBArgs {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub p4: *mut c_void,
    pub i0: i64,
    pub i1: i64,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub d0: f64,
    pub d1: f64,
    pub b0: bool,
    pub b1: bool,
}
sift_pg_base::from_zeros!(SiftCoreBArgs);
impl Default for SiftCoreBArgs {
    #[inline]
    fn default() -> Self {
        sift_pg_base::zero::FromZeros::new_zeroed()
    }
}
