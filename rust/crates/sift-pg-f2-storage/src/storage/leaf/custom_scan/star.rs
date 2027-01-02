use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    fn sift_agg_vet_begin(
        v: *mut c_void,
        heap: *mut sift_abi::HostRel,
        snap: *mut sift_abi::HostSnap,
        stats: *mut c_void,
    );
}
sift_pg_base::pg_try_status_fns! {
    pub sift_pg_f2exec_agg_vet_begin(p_0: *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap, p_3: *mut c_void) => sift_agg_vet_begin(p_0, p_1, p_2, p_3);
}
leaf_try!(CreateExecutorState, |r| r.arg0 = sift_pg_base::pg::server::CreateExecutorState());
leaf_try!(FreeExecutorState, |r| sift_pg_base::pg::externs::FreeExecutorState(r.state));
