use super::*;
fn host() -> &'static F2Host {
    &super::host().f2
}
sift_pg_base::host_table! {
F2Host;
c_unsafe fn sift_rs_gpu_f2_drop_priv(priv_ptr: *mut c_void);
c_unsafe fn sift_f2_kll_add_col(b: *mut CSiftF2KllBuild, slot: c_int, c: *const CSiftColInPrefix, nrows: u32);
c_unsafe fn sift_f2_kll_add_granule(
    b: *mut CSiftF2KllBuild,
    v: *const crate::f2::storage::abi::granule::CGranuleView,
    kinds: *const c_int,
    scales: *const u8,
);
c_unsafe fn sift_f2_kll_add_section(b: *mut CSiftF2KllBuild, secs: *mut c_void, nsec: *mut c_int);
c_unsafe fn sift_f2_kll_begin(
    cxt: *mut HostMemCtx,
    cols: *const CSiftF2KllCols,
    part_gen: u64,
) -> *mut CSiftF2KllBuild;
c_unsafe fn sift_f2_kll_free(b: *mut CSiftF2KllBuild);
c_unsafe fn sift_f2_kll_load(rel: *mut c_void, part: *const c_void, out: *mut CSiftF2KllSec) -> bool;
c_unsafe fn sift_f2_kll_merge_col(
    sec: *const CSiftF2KllSec,
    col: u16,
    dst: *mut sift_pg_core::kll::SiftKll,
) -> bool;
c_safe fn sift_f2_kll_type_ok(typid: u32) -> bool;
rs_unsafe fn sift_rs_f2_kll_add_section(
    b: *mut CSiftF2KllBuild,
    secs: *mut c_void,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_f2_kll_begin(
    cxt: *mut HostMemCtx,
    cols: *const CSiftF2KllCols,
    part_gen: u64,
    out: *mut *mut CSiftF2KllBuild,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_f2_kll_load(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut CSiftF2KllSec,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_f2_kll_merge_part(
    b: *mut CSiftF2KllBuild,
    rel: *mut c_void,
    part: *const c_void,
    desc: *const crate::f2::storage::abi::base::CPartDesc,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_approx_quantile(
    relid: u32,
    col: *const c_char,
    ps: *const f64,
    np: u32,
    where_sql: *const c_char,
    scalar: bool,
    ps_datum: usize,
    out_vals: *mut f64,
    exact_out: *mut usize,
    mode_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
c_unsafe fn sift_f2_prefetch_spans(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const crate::f2::storage::abi::base::CGranuleDesc,
    spans: *const [u32;2],
    nspans: c_int,
) -> u64;
}
