use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::common::part_buf_append;
use crate::f2::storage::preagg::types::SiftPreaggCubeDesc;
use core::ffi::c_int;
use sift_f2_preagg::soa::codec::{decode_u64, encode_u64, put_bitmap};
pub use sift_f2_preagg::spec::cube_dims_subset as sift_preagg_cube_dims_subset;
pub fn sift_preagg_cube_find_dim(cd_ref: &SiftPreaggCubeDesc, leaf: u16, kind: u8) -> c_int {
    let nd = usize::from(cd_ref.ndims).min(cd_ref.dim_leaf.len());
    for i in 0..nd {
        if cd_ref.dim_leaf[i] == leaf && cd_ref.dim_kind[i] == kind {
            return i as i32;
        }
    }
    -1
}
pub unsafe extern "C" fn sift_soa_put_bitmap(flags: *const u8, n: u32, out: *mut SiftPartBuf) {
    unsafe {
        let n = n as usize;
        if n == 0 || flags.is_null() || out.is_null() {
            return;
        }
        let flag_slice = sift_pg_base::guard::opt_slice(flags, n);
        let mut tmp = Vec::with_capacity(n.div_ceil(8));
        put_bitmap(flag_slice, &mut tmp);
        let _ = part_buf_append(&mut *out, &tmp);
    }
}
pub unsafe extern "C" fn sift_soa_encode_u64(
    vals: *const u64,
    n: u32,
    is_signed: bool,
    allow_exc: bool,
    out: *mut SiftPartBuf,
) -> u8 {
    unsafe {
        let n = n as usize;
        if n == 0 || vals.is_null() || out.is_null() {
            return 0;
        }
        let src = sift_pg_base::guard::opt_slice(vals, n);
        let mut tmp = Vec::new();
        let codec = encode_u64(src, is_signed, allow_exc, &mut tmp);
        {
            let _ = part_buf_append(&mut *out, &tmp);
        }
        codec
    }
}
pub unsafe extern "C" fn sift_soa_decode_u64(
    codec: u8,
    data: *const u8,
    len: u32,
    n: u32,
    is_signed: bool,
    out: *mut u64,
) -> bool {
    unsafe {
        let (n, len) = (n as usize, len as usize);
        if n > 0 && out.is_null() {
            return false;
        }
        if len > 0 && data.is_null() {
            return false;
        }
        let src = sift_pg_base::guard::opt_slice(data, len);
        if n == 0 {
            return decode_u64(codec, src, 0, is_signed, &mut []);
        }
        let dst = sift_pg_base::guard::opt_slice_mut(out, n);
        decode_u64(codec, src, n, is_signed, dst)
    }
}
