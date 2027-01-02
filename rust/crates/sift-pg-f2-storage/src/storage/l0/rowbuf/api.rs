use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::f2::storage::abi::base::CColIn;
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::l0::rowbuf::buf_granule::{sift_r3_rowbuf_add, sift_r3_rowbuf_add_granule_ex};
use crate::f2::storage::l0::rowbuf::cluster_run::sift_r3_rowbuf_cluster_ex;
use crate::f2::storage::l0::rowbuf::{CRowBuf, CRowVer, CRows};
use crate::manifest::pg_io::pg_call_res;
use core::ffi::c_int;
use core::mem::size_of;
use sift_f2_compact::dict::CodeMap;
use sift_pg_base::guard::copy_opt;
use sift_pg_base::zero::FromZeros;
use sift_pg_table::types::CSiftColRemap;
pub unsafe extern "C" fn sift_rowbuf_new(spec: *const CSiftPartSpec) -> *mut CRowBuf {
    pg_call_res(None, || Ok(CRowBuf::create(unsafe { &*spec }, c"sift row buffer")?.as_ptr()))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_add(
    rb: &mut CRowBuf,
    tid: u64,
    xmin: u32,
    cmin: u32,
    subxid: u32,
    key: Option<&[u8; sift_abi::format::SIFT_BOUND_BYTES]>,
    cells: *const CSiftCell,
    elem: *const *const CSiftCell,
) {
    let nc = rb.columns();
    pg_call_res(None, || unsafe {
        sift_r3_rowbuf_add(
            rb,
            tid,
            xmin,
            cmin,
            subxid,
            key,
            sift_pg_base::guard::opt_slice(cells, nc),
            sift_pg_base::guard::opt_slice(elem.cast(), nc),
        )
    })
}
pub fn sift_rowbuf_copy_row(dst: &mut CRowBuf, src: &CRowBuf, r: c_int, xmin: u32, cmin: u32, subxid: u32) {
    pg_call_res(None, || dst.copy_row(src, r as usize, [xmin, cmin, subxid]))
}
pub fn sift_row_key(spec: &CSiftPartSpec, cells: &[CSiftCell], tid: u64) -> [u8; super::SIFT_BOUND_BYTES] {
    pg_call_res(None, || super::pack_row_key(spec, cells, Some(tid)))
}
pub fn sift_rowbuf_add_granule_mapped(
    rb: &mut CRowBuf,
    v: &CGranuleView,
    vers: &[CRowVer],
    spec: &CSiftPartSpec,
    code_maps: &[Option<CodeMap>],
    remap: Option<&CSiftColRemap>,
    r0: c_int,
    r1: c_int,
) {
    pg_call_res(None, || sift_r3_rowbuf_add_granule_ex(rb, v, vers, spec, code_maps, remap, r0, r1, None))
}
pub fn sift_rowbuf_add_granule_cols(
    rb: &mut CRowBuf,
    v: &CGranuleView,
    spec: &CSiftPartSpec,
    remap: Option<&CSiftColRemap>,
    r0: c_int,
    r1: c_int,
    want: Option<&[bool]>,
) {
    pg_call_res(None, || sift_r3_rowbuf_add_granule_ex(rb, v, &[], spec, &[], remap, r0, r1, want))
}
pub fn sift_rowbuf_cluster_compact(
    rb: &mut CRowBuf,
    spec: &CSiftPartSpec,
    tier: c_int,
    orig_kinds: Option<&[c_int]>,
    cross_granule_out: Option<&mut bool>,
) -> bool {
    pg_call_res(None, || sift_r3_rowbuf_cluster_ex(rb, spec, tier, None, orig_kinds, true, cross_granule_out))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_rows(rb: *mut CRowBuf, cols: *mut CColIn, spec: *const CSiftPartSpec) -> CRows {
    unsafe {
        if rb.is_null() || spec.is_null() {
            return FromZeros::new_zeroed();
        }
        let spec = &*spec;
        let n = spec.ncols.max(0) as usize;
        let mut owned = vec![CColIn::default(); n];
        match crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_rows(&*rb, &mut owned, spec) {
            Ok(mut rows) => {
                if !cols.is_null() && n > 0 {
                    copy_opt(owned.as_ptr().cast::<u8>(), cols.cast::<u8>(), n * size_of::<CColIn>());
                }
                rows.cols = cols.cast_const();
                rows
            }
            Err(_) => FromZeros::new_zeroed(),
        }
    }
}
