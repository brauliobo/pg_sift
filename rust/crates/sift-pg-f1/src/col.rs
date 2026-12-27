pub(crate) use sift_pg_col::{am, common, compress, fold_driver, ks_host, scope, shred, track};
pub(crate) mod pg_prim {
    use core::ffi::c_void;
    use sift_abi::{SiftErrBuf, SiftStatus};
    pub use sift_pg_col::pg_prim::*;

    /// Generic op-code call frame shared between Rust drivers and thin C `SIFT_HOST_TRY` leaf dispatchers.
    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    pub struct CpgCall {
        pub p: [*mut c_void; 6],
        pub i: [i64; 6],
        pub u: [u64; 6],
        pub d: [f64; 2],
        pub b: [bool; 4],
    }

    impl Default for CpgCall {
        fn default() -> Self {
            Self {
                p: [core::ptr::null_mut(); 6],
                i: [0; 6],
                u: [0; 6],
                d: [0.0; 2],
                b: [false; 4],
            }
        }
    }

    impl CpgCall {
        #[inline]
        pub fn p(mut self, idx: usize, v: *mut c_void) -> Self {
            self.p[idx] = v;
            self
        }
        #[inline]
        pub fn i(mut self, idx: usize, v: i64) -> Self {
            self.i[idx] = v;
            self
        }
        #[inline]
        pub fn u(mut self, idx: usize, v: u64) -> Self {
            self.u[idx] = v;
            self
        }
        #[inline]
        pub fn b(mut self, idx: usize, v: bool) -> Self {
            self.b[idx] = v;
            self
        }
    }

    /// Invokes a C `SIFT_HOST_TRY` op-code dispatcher and propagates any PG error.
    #[inline]
    pub fn cpg_call(
        f: unsafe extern "C" fn(i32, *mut CpgCall, *mut SiftErrBuf) -> SiftStatus,
        op: i32,
        c: &mut CpgCall,
    ) -> Result<(), sift_host::SiftError> {
        crate::guard::host_try(|eb| unsafe { f(op, c, eb) })
    }
}
