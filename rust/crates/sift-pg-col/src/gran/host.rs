use crate::leaves::granules;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::host::types::CLoadDictFn;
use crate::pg_prim::sift_cpg_pfree;
use crate::{
    host::types::CArena, host::types::CArenaErr, host::types::CArenaScope, host::types::CCTest,
    host::types::CR3ColDef, host::types::CStrMemo,
};
use crate::{
    host::types::CChunk, host::types::CChunkOpts, host::types::CGranulePartDict,
    host::types::CGranuleView, host::types::CPartDicts, host::types::CPromoPrefix,
};
use crate::{host::types::CColIn, host::types::CColPred, host::types::CPartBuf};
use sift_pg_core::shred::SiftLikeNeedle;
use sift_pg_core::{abi::CStringInfoData, abi::SiftChunkRef as CChunkRef};

unsafe extern "C" {
    pub fn sift_f2d_scope_alloc(bytes: usize, zero: bool, err: *mut SiftErrBuf) -> *mut c_void;
    pub fn sift_f2d_scope_alloc_huge(bytes: usize, err: *mut SiftErrBuf) -> *mut c_void;
    pub fn sift_f2d_scope_free(ptr: *mut c_void);
}

#[inline]
pub unsafe fn sift_f2d_gran_part_buf_reset(b: *mut CPartBuf) {
    if !b.is_null() {
        unsafe { (*b).len = 0 };
    }
}
#[inline]
pub unsafe fn sift_f2d_gran_part_buf_zero(
    b: *mut CPartBuf,
    n: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granules::sift_cm_gran_part_buf_zero(b.cast(), n, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_part_buf_pad8(b: *mut CPartBuf, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { granules::sift_cm_gran_part_buf_pad8(b.cast(), err) }
}

#[inline]
pub unsafe fn sift_f2d_gran_cc_decode_strs_dict_try(
    blob: *const u8,
    len: u32,
    cnt: c_int,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let c_ddict: *mut c_void = ptr::null_mut();
    unsafe {
        granules::sift_cm_gran_cc_decode_strs_dict(
            blob.cast_mut().cast(),
            u64::from(len),
            i64::from(cnt),
            off.cast(),
            bytes.cast(),
            c_ddict,
            err,
        )
    }
}

#[inline]
pub unsafe fn sift_f2d_gran_part_dict_load_fn() -> CLoadDictFn {
    let c_res = unsafe { granules::sift_cm_gran_part_dict_load_fn() };
    if c_res.is_null() {
        None
    } else {
        unsafe { Some(*(&raw const c_res).cast()) }
    }
}

#[inline]
pub unsafe fn sift_f2d_gran_xid_to_fxid(xid: u32) -> u64 {
    let c_b0: bool = false;
    let c_res = unsafe { granules::sift_cm_gran_xid_to_fxid(c_b0, u64::from(xid)) };
    c_res
}
#[inline]
pub unsafe fn sift_f2d_gran_range_zone_types(
    rel: *mut sift_abi::HostRel,
    rows: *const c_void,
) -> *mut u32 {
    if unsafe { granules::sift_cm_range_attribute(rel.cast(), 0) }.is_index {
        return ptr::null_mut();
    }
    let col_ids = crate::host::f2_part::rows_col_ids(rows);
    let ncol_ids = crate::host::f2_part::rows_ncol_ids(rows);
    if col_ids.is_null() || ncol_ids <= 0 {
        return ptr::null_mut();
    }
    let mut eb = SiftErrBuf::zeroed();
    let types = unsafe {
        sift_f2d_scope_alloc(
            (ncol_ids as usize) * core::mem::size_of::<u32>(),
            true,
            &mut eb,
        )
        .cast::<u32>()
    };
    if types.is_null() {
        return ptr::null_mut();
    }
    let mut any = false;
    for (col, &id) in unsafe { sift_pg_base::guard::opt_slice(col_ids, ncol_ids as usize) }
        .iter()
        .enumerate()
    {
        if id.attnum == 0 || id.path_hash16 != 0 {
            continue;
        }
        let ty = unsafe { granules::sift_cm_range_attribute(rel.cast(), i64::from(id.attnum)) }
            .type_oid as u32;
        // DATERANGEOID (3912), TSRANGEOID (3908), TSTZRANGEOID (3910)
        if matches!(ty, 3912 | 3908 | 3910) {
            unsafe { *types.add(col) = ty };
            any = true;
        }
    }
    if any {
        types
    } else {
        unsafe { sift_cpg_pfree(types.cast()) };
        ptr::null_mut()
    }
}
#[inline]
pub unsafe fn sift_f2d_gran_col_range_span(image: *const u64, lo: &mut i64, hi: &mut i64) -> bool {
    unsafe { crate::host::sys::sift_col_range_span(image as usize, lo, hi) }
}

#[inline]
pub unsafe fn part_buf_append(
    buf: *mut CPartBuf,
    data: *const c_void,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::host_try(|err| unsafe { sift_r3_part_buf_append(buf, data, len, err) })
}

pub unsafe fn sift_r3_part_buf_append(
    b: *mut CPartBuf,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granules::sift_cm_part_buf_append(b.cast(), data.cast_mut(), len, err) }
}
#[inline]
pub unsafe fn sift_r3_alloc_aligned(
    bytes: usize,
    align: usize,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let mut c_res: *mut c_void = ptr::null_mut();
    if unsafe { granules::sift_cm_alloc_aligned(bytes as u64, align as u64, &mut c_res, err) }
        == SiftStatus::Ok
    {
        c_res
    } else {
        ptr::null_mut()
    }
}

#[inline]
pub unsafe fn sift_r3_cc_decode_strs_dict_try(
    blob: *const u8,
    len: usize,
    n: u32,
    ddict: *const c_void,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        granules::sift_cm_gran_cc_decode_strs_dict(
            blob.cast_mut().cast(),
            len as u64,
            i64::from(n),
            off.cast(),
            bytes.cast(),
            ddict.cast_mut(),
            err,
        )
    }
}

#[inline]
pub unsafe fn sift_r3_f2_icontains_utf8_try(
    collid: u32,
    nd: *const SiftLikeNeedle,
    s: *const c_char,
    len: u32,
    out: &mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::host::f2::sift_f2_icontains_utf8(collid, nd.cast(), s, len);
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_f2_str_verdict_try(
    p: *const CColPred,
    s: *const c_char,
    len: u32,
    out: &mut c_int,
) {
    unsafe {
        *out = crate::host::f2::sift_f2_str_verdict(p.cast(), s, len) as c_int;
    }
}
#[inline]
pub unsafe fn sift_r3_f2_str_pred_try(
    p: *const CColPred,
    s: *const c_char,
    len: u32,
    out: &mut bool,
) {
    unsafe {
        *out = crate::host::f2::sift_f2_str_pred(p.cast(), s, len);
    }
}

// Keep `CColIn` imported cleanly if needed by future wrappers.
const _: fn(*const CColIn) = |_| {};

unsafe extern "C" {
    pub fn sift_f2d_gran_sb_init(s: *mut CStringInfoData, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_f2d_gran_sb_append(
        s: *mut CStringInfoData,
        data: *const u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_sb_spaces(
        s: *mut CStringInfoData,
        n: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_sb_pad8(s: *mut CStringInfoData, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_f2d_gran_chunk_tids_head_try(
        ck: *const CChunk,
        nrows: c_int,
        w: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_chunk_put_tids_try(
        body: *mut CStringInfoData,
        tids: *const u64,
        n: c_int,
        ref_: *mut CChunkRef,
        opt: *const CChunkOpts,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_min_max(cc: *const c_void, min_out: *mut i64, max_out: *mut i64);
    pub fn sift_f2d_gran_cc_decode_try(
        cc: *const c_void,
        out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_decode_u32_try(
        cc: *const c_void,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_decode_range_try(
        cc: *const c_void,
        from: u32,
        cnt: u32,
        out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_decode_sel_try(
        cc: *const c_void,
        idx: *const u32,
        m: u32,
        out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_strs_bytes_try(
        blob: *const u8,
        len: u32,
        cnt: c_int,
        out_bytes: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_cc_decode_strs_into_try(
        blob: *const u8,
        len: u32,
        cnt: c_int,
        off: *mut u32,
        dst: *mut c_char,
        cap: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_bss_encode_f8(vals: *const f64, cnt: u32, planes: *mut u8);
    pub fn sift_f2d_gran_bss_decode_f8(planes: *const u8, cnt: u32, lo: u32, n: u32, out: *mut f64);
    pub fn sift_f2d_gran_prefix_put_head_try(
        s: *mut CStringInfoData,
        px: *const CPromoPrefix,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_dict_stat_code_u32();
    pub fn sift_f2d_gran_cfilt_framed_begin();
    pub fn sift_f2d_gran_cfilt_framed_end();
    pub fn sift_f2d_gran_cfilt_blocks_skipped();
    pub fn sift_r3_arena_enter(sc: *mut CArenaScope, a: *mut CArena, err: *mut CArenaErr);
    pub fn sift_r3_arena_leave(sc: *mut CArenaScope);
    pub fn sift_r3_sb_char(s: *mut CStringInfoData, ch: c_char, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub fn sift_r3_bytes_to_bits(flags: *const u8, n: u32, invert: bool, out: *mut u8);
    pub fn sift_r3_cc_open_rows_try(
        blob: *const u8,
        len: usize,
        nrows: u32,
        out_cc: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_granule_part_dict_try(
        v: *const CGranuleView,
        col: c_int,
        kind: c_int,
        out_pd: *mut *const CGranulePartDict,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_ctype_is_c(collid: u32, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_f2_iin_dict_try(
        p: *const CColPred,
        n: u32,
        off: *const u32,
        bytes: *const u8,
        bits: *mut u64,
        maybe_bits: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_ctest_make_try(
        def: *const CR3ColDef,
        p: *const CColPred,
        out: *mut CCTest,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_cfilt_stat_add(id: c_int, delta: u64);
    pub fn sift_r3_cfilt_shm_ensure();
    pub fn sift_r3_alp_put_try(
        s: *mut CStringInfoData,
        blob: *const CStringInfoData,
        vals: *const f64,
        keys: *const i64,
        nn: c_int,
        npatch: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_fsst_put_table_try(
        s: *mut CStringInfoData,
        t: *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe extern "C" {
    pub fn sift_f2d_gran_part_desc_crc(rec: *const u8, hdrlen: usize) -> u32;
    pub fn sift_r3_mask_to_sel16(out: *mut u16, words: *const u64, n: u16) -> u16;
    pub fn sift_r3_count_nonzero_u8(flags: *const u8, n: u32) -> u32;
    pub fn sift_f2d_gran_double_shortest(v: f64, out: *mut c_char) -> c_int;
    pub fn sift_f2d_gran_prefix_get_head_try(
        b: *const c_char,
        end: *const c_char,
        px: *mut CPromoPrefix,
        consumed: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2d_gran_part_dicts_of(part: *const c_void) -> *const CPartDicts;
    pub fn sift_r3_arena_scoped() -> bool;
    pub fn sift_r3_arena_fill_err(err: *mut CArenaErr, st: SiftStatus, eb: *const SiftErrBuf);
    pub fn sift_r3_memo_owns(m: *const CStrMemo, p: *const c_void) -> bool;
}
