use super::*;
fn host() -> &'static PgPrimHost {
    &super::host().pg_prim
}
sift_pg_base::host_table! {
PgPrimHost;
c_unsafe fn sift_cpg_mcxt_current() -> *mut HostMemCtx;
c_unsafe fn sift_cpg_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx;
}
