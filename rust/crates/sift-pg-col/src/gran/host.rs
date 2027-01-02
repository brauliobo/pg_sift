pub use super::pg_port::{sift_f2d_scope_alloc, sift_f2d_scope_alloc_huge, sift_f2d_scope_free};
use crate::host::types::CLoadDictFn;
use crate::leaves::granules;
use crate::{host::types::CColIn, host::types::CColPred, host::types::CPartBuf};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_core::shred::SiftLikeNeedle;
use sift_pg_sys::pg::pfree;
#[inline]
pub fn sift_f2d_gran_part_buf_reset(b: Option<&mut CPartBuf>) {
    if let Some(b) = b {
        b.len = 0;
    }
}
#[inline]
pub fn sift_f2d_gran_part_buf_zero(b: &mut CPartBuf, n: u64, err: &mut SiftErrBuf) -> SiftStatus {
    crate::leaves::safe::gran_part_buf_zero(b, n, err)
}
#[inline]
pub fn sift_f2d_gran_part_buf_pad8(b: &mut CPartBuf, err: &mut SiftErrBuf) -> SiftStatus {
    crate::leaves::safe::gran_part_buf_pad8(b, err)
}
pub use sift_r3_cc_decode_strs_dict_try as sift_f2d_gran_cc_decode_strs_dict_try;
#[inline]
pub fn sift_f2d_gran_part_dict_load_fn() -> CLoadDictFn {
    super::pg_port::part_dict_load_fn()
}
#[inline]
pub fn sift_f2d_gran_xid_to_fxid(xid: u32) -> u64 {
    crate::leaves::safe::gran_xid_to_fxid(xid)
}
pub fn sift_f2d_gran_range_zone_types(
    rel: &sift_abi::HostRel,
    ids: &[crate::host::types::CPartColIdentity],
) -> *mut u32 {
    unsafe {
        if granules::sift_cm_range_attribute(rel.as_ptr().cast(), 0).is_index {
            return ptr::null_mut();
        }
        if ids.is_empty() {
            return ptr::null_mut();
        }
        let mut eb = SiftErrBuf::default();
        let types = sift_f2d_scope_alloc(ids.len() * core::mem::size_of::<u32>(), true, &mut eb).cast::<u32>();
        if types.is_null() {
            return ptr::null_mut();
        }
        let type_slice = sift_pg_base::view::counted_mut(types, ids.len());
        let mut any = false;
        for (col, &id) in ids.iter().enumerate() {
            if id.attnum == 0 || id.path_hash16 != 0 {
                continue;
            }
            let ty = granules::sift_cm_range_attribute(rel.as_ptr().cast(), i64::from(id.attnum)).type_oid as u32;
            if matches!(ty, 3912 | 3908 | 3910) {
                type_slice[col] = ty;
                any = true;
            }
        }
        if any {
            types
        } else {
            pfree(types.cast());
            ptr::null_mut()
        }
    }
}
#[inline]
pub fn sift_f2d_gran_col_range_span(image: &[u64; 4]) -> Option<(i64, i64)> {
    crate::host::sys::sift_col_range_span(image.as_ptr() as usize)
}
#[inline]
pub fn part_buf_append<T>(buf: &mut CPartBuf, data: &[T]) -> Result<(), sift_host::SiftError> {
    sift_pg_base::host_result!(sift_r3_part_buf_append(buf, data))
}
/// The buffer owns its storage. The input is a disjoint sequence of wire records.
pub fn sift_r3_part_buf_append<T>(b: &mut CPartBuf, data: &[T], err: &mut SiftErrBuf) -> SiftStatus {
    super::pg_port::part_buf_append_bytes(b, data.as_ptr().cast(), size_of_val(data) as u64, err)
}
#[inline]
pub fn sift_r3_alloc_aligned(bytes: usize, align: usize, err: &mut SiftErrBuf) -> *mut c_void {
    super::pg_port::alloc_aligned_or_null(bytes, align, err)
}
#[inline]
pub fn sift_r3_cc_decode_strs_dict_try(
    blob: &[u8],
    count: i64,
    dict: Option<&sift_abi::handles::ZstdDDict>,
) -> Result<(*mut u32, *mut c_char), sift_host::SiftError> {
    crate::guard::host_out((ptr::null_mut(), ptr::null_mut()), |(off, bytes), err| {
        super::pg_port::cc_decode_strs_dict(blob, count, off, bytes, dict, err)
    })
}
#[inline]
pub fn sift_r3_f2_icontains_utf8_try(
    collid: u32,
    nd: &SiftLikeNeedle<'_>,
    row: &[u8],
    out: &mut bool,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    *out = crate::leaves::safe::f2_icontains_utf8(collid, nd, row);
    SiftStatus::Ok
}
#[inline]
pub fn sift_r3_f2_str_verdict_try(p: &CColPred, row: &[u8]) -> c_int {
    crate::leaves::safe::f2_str_verdict(p, row)
}
#[inline]
pub fn sift_r3_f2_str_pred_try(p: &CColPred, row: &[u8]) -> bool {
    crate::leaves::safe::f2_str_pred(p, row)
}
const _: fn(*const CColIn) = |_| {};
pub use super::pg_port::{
    sift_f2d_gran_cc_decode_range_try, sift_f2d_gran_cc_decode_sel_try, sift_f2d_gran_cc_decode_strs_into_try,
    sift_f2d_gran_cc_decode_try, sift_f2d_gran_cc_decode_u32_try, sift_f2d_gran_cc_min_max,
    sift_f2d_gran_cc_strs_bytes_try, sift_f2d_gran_cfilt_blocks_skipped, sift_f2d_gran_cfilt_framed_begin,
    sift_f2d_gran_cfilt_framed_end, sift_f2d_gran_chunk_put_tids_try, sift_f2d_gran_chunk_tids_head_try,
    sift_f2d_gran_dict_stat_code_u32, sift_f2d_gran_double_shortest, sift_f2d_gran_part_desc_crc,
    sift_f2d_gran_part_dicts_of, sift_f2d_gran_prefix_get_head_try, sift_f2d_gran_prefix_put_head_try,
    sift_f2d_gran_sb_append, sift_f2d_gran_sb_init, sift_f2d_gran_sb_pad8, sift_f2d_gran_sb_spaces,
    sift_r3_arena_enter, sift_r3_arena_fill_err, sift_r3_arena_leave, sift_r3_arena_scoped, sift_r3_cc_open_rows_try,
    sift_r3_cfilt_shm_ensure, sift_r3_cfilt_stat_add, sift_r3_ctest_make_try, sift_r3_ctype_is_c,
    sift_r3_f2_iin_dict_try, sift_r3_fsst_put_table_try, sift_r3_granule_part_dict_try, sift_r3_memo_owns,
    sift_r3_sb_char,
};
