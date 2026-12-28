use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::common::part_buf_append;
use crate::f2::storage::preagg::types::{
    SiftPreaggCubeDesc, SiftPreaggReadSpec, read_spec_to_rust,
};
use core::ffi::c_int;
use core::slice;
use sift_f2_preagg::soa::codec::{decode_u64, encode_u64, put_bitmap};
use sift_f2_preagg::soa::prune::soa_try_skip;
use sift_f2_preagg::spec::cube_dims_subset;
unsafe fn req_bytes<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        Some(&[])
    } else if ptr.is_null() {
        None
    } else {
        Some(unsafe { slice::from_raw_parts(ptr, len) })
    }
}
pub unsafe fn sift_preagg_cube_find_dim(
    cd: *const SiftPreaggCubeDesc,
    leaf: u16,
    kind: u8,
) -> c_int {
    let Some(cd_ref) = (unsafe { cd.as_ref() }) else {
        return -1;
    };
    let nd = usize::from(cd_ref.ndims).min(cd_ref.dim_leaf.len());
    for i in 0..nd {
        if cd_ref.dim_leaf[i] == leaf && cd_ref.dim_kind[i] == kind {
            return i as i32;
        }
    }
    -1
}
pub unsafe fn sift_preagg_cube_dims_subset(
    sub: *const SiftPreaggCubeDesc,
    sup: *const SiftPreaggCubeDesc,
) -> bool {
    unsafe {
        let (Some(sub_r), Some(sup_r)) = (sub.as_ref(), sup.as_ref()) else {
            return false;
        };
        cube_dims_subset(sub_r, sup_r)
    }
}
pub(crate) struct SiftPreaggSoaTrySkipArgs<'a0, 'a1, 'a2> {
    pub(crate) cd: *const SiftPreaggCubeDesc,
    pub(crate) hdr_buf: *const u8,
    pub(crate) hdr_len: usize,
    pub(crate) wlen: u64,
    pub(crate) spec: *const SiftPreaggReadSpec,
    pub(crate) need_bytes_out: &'a0 mut u32,
    pub(crate) pruned_all_out: &'a1 mut bool,
    pub(crate) budget_exceeded_out: &'a2 mut bool,
}
pub(crate) unsafe fn sift_preagg_soa_try_skip(
    SiftPreaggSoaTrySkipArgs {
        cd,
        hdr_buf,
        hdr_len,
        wlen,
        spec,
        need_bytes_out,
        pruned_all_out,
        budget_exceeded_out,
    }: SiftPreaggSoaTrySkipArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        *need_bytes_out = 0;
        *pruned_all_out = false;
        *budget_exceeded_out = false;
        let Some(spec_ref) = spec.as_ref() else {
            return true;
        };
        if wlen == 0 || (spec_ref.max_stored_work <= 0.0 && spec_ref.bound_mask == 0) {
            return true;
        }
        let Some(cd_ref) = cd.as_ref() else {
            return false;
        };
        let Some(hdr_slice) = req_bytes(hdr_buf, hdr_len) else {
            return false;
        };
        let r_spec = read_spec_to_rust(spec_ref);
        let Ok(verdict) = soa_try_skip(cd_ref, hdr_slice, wlen, &r_spec) else {
            return false;
        };
        *need_bytes_out = verdict.need_bytes;
        *pruned_all_out = verdict.pruned_all;
        *budget_exceeded_out = verdict.budget_exceeded;
        if verdict.budget_exceeded {
            if !spec_ref.budget_work.is_null() {
                *spec_ref.budget_work = verdict.budget_work;
            }
            if !spec_ref.budget_all_blocks.is_null() {
                *spec_ref.budget_all_blocks = verdict.budget_all_blocks;
            }
        }
        true
    }
}
pub unsafe extern "C" fn sift_soa_put_bitmap(flags: *const u8, n: u32, out: *mut SiftPartBuf) {
    unsafe {
        let n = n as usize;
        if n == 0 || flags.is_null() || out.is_null() {
            return;
        }
        let flag_slice = slice::from_raw_parts(flags, n);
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
        let src = slice::from_raw_parts(vals, n);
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
        let Some(src) = req_bytes(data, len) else {
            return false;
        };
        if n == 0 {
            return decode_u64(codec, src, 0, is_signed, &mut []);
        }
        let dst = slice::from_raw_parts_mut(out, n);
        decode_u64(codec, src, n, is_signed, dst)
    }
}
