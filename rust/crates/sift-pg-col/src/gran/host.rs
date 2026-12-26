//! Flat Rust host-op wrappers for `src/host_pg/col_misc_gran_pg.c` (granule/codec/filter/arena ops).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::host::types::CLoadDictFn;
use crate::{
    host::types::CArena, host::types::CArenaErr, host::types::CArenaScope, host::types::CCTest,
    host::types::CR3ColDef, host::types::CStrMemo,
};
use crate::{
    host::types::CChunk, host::types::CChunkOpts, host::types::CGranulePartDict,
    host::types::CGranuleView, host::types::CPartDicts, host::types::CPromoPrefix,
};
use crate::{host::types::CColIn, host::types::CColPred, host::types::CPartBuf};
use crate::{pg_prim::CpgCall, pg_prim::sift_cpg_pfree};
use sift_pg_core::shred::SiftLikeNeedle;
use sift_pg_core::{abi::CStringInfoData, abi::SiftChunkRef as CChunkRef};

unsafe extern "C" {
    pub fn sift_cm_gran_op(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cm_gran_q(op: i32, c: *mut CpgCall);
    pub fn sift_f2d_scope_alloc(bytes: usize, zero: bool, err: *mut SiftErrBuf) -> *mut c_void;
    pub fn sift_f2d_scope_alloc_huge(bytes: usize, err: *mut SiftErrBuf) -> *mut c_void;
    pub fn sift_f2d_scope_free(ptr: *mut c_void);
}

#[inline]
pub unsafe fn gran_op(op: i32, c: &mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_cm_gran_op(op, c, eb) }
}

#[inline]
pub unsafe fn gran_q(op: i32, c: &mut CpgCall) {
    unsafe { sift_cm_gran_q(op, c) }
}

#[inline]
pub unsafe fn sift_f2d_gran_sb_init(s: *mut CStringInfoData, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = s.cast();
    unsafe { gran_op(1, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_sb_append(
    s: *mut CStringInfoData,
    data: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = s.cast();
    c.p[1] = data.cast_mut().cast();
    c.u[0] = len as u64;
    unsafe { gran_op(2, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_sb_spaces(
    s: *mut CStringInfoData,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = s.cast();
    c.i[0] = i64::from(n);
    unsafe { gran_op(3, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_sb_pad8(s: *mut CStringInfoData, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = s.cast();
    unsafe { gran_op(4, &mut c, err) }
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
    let mut c = CpgCall::default();
    c.p[0] = b.cast();
    c.u[0] = n;
    unsafe { gran_op(6, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_part_buf_pad8(b: *mut CPartBuf, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = b.cast();
    unsafe { gran_op(7, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_chunk_tids_head_try(
    ck: *const CChunk,
    nrows: c_int,
    w: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = ck.cast_mut().cast();
    c.p[1] = out.cast();
    c.i[0] = i64::from(nrows);
    c.i[1] = i64::from(w);
    unsafe { gran_op(20, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_chunk_put_tids_try(
    body: *mut CStringInfoData,
    tids: *const u64,
    n: c_int,
    ref_: *mut CChunkRef,
    opt: *const CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = body.cast();
    c.p[1] = tids.cast_mut().cast();
    c.p[2] = ref_.cast();
    c.p[3] = opt.cast_mut().cast();
    c.i[0] = i64::from(n);
    unsafe { gran_op(21, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_cc_min_max(cc: *const c_void, min_out: *mut i64, max_out: *mut i64) {
    let mut c = CpgCall::default();
    c.p[0] = cc.cast_mut();
    unsafe { gran_q(2, &mut c) };
    unsafe {
        *min_out = c.i[0];
        *max_out = c.i[1];
    }
}
#[inline]
pub unsafe fn sift_f2d_gran_cc_decode_try(
    cc: *const c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = cc.cast_mut();
    c.p[1] = out.cast();
    unsafe { gran_op(22, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_cc_decode_u32_try(
    cc: *const c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = cc.cast_mut();
    c.p[1] = out.cast();
    unsafe { gran_op(23, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_cc_decode_range_try(
    cc: *const c_void,
    from: u32,
    cnt: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = cc.cast_mut();
    c.p[1] = out.cast();
    c.u[0] = u64::from(from);
    c.u[1] = u64::from(cnt);
    unsafe { gran_op(24, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_cc_decode_sel_try(
    cc: *const c_void,
    idx: *const u32,
    m: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = cc.cast_mut();
    c.p[1] = idx.cast_mut().cast();
    c.p[2] = out.cast();
    c.u[0] = u64::from(m);
    unsafe { gran_op(25, &mut c, err) }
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
    let mut c = CpgCall::default();
    c.p[0] = blob.cast_mut().cast();
    c.p[1] = off.cast();
    c.p[2] = bytes.cast();
    c.u[0] = u64::from(len);
    c.i[0] = i64::from(cnt);
    unsafe { gran_op(26, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_cc_strs_bytes_try(
    blob: *const u8,
    len: u32,
    cnt: c_int,
    out_bytes: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = blob.cast_mut().cast();
    c.u[0] = u64::from(len);
    c.i[0] = i64::from(cnt);
    let st = unsafe { gran_op(27, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_bytes = c.u[1] };
    }
    st
}
#[inline]
pub unsafe fn sift_f2d_gran_cc_decode_strs_into_try(
    blob: *const u8,
    len: u32,
    cnt: c_int,
    off: *mut u32,
    dst: *mut c_char,
    cap: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = blob.cast_mut().cast();
    c.p[1] = off.cast();
    c.p[2] = dst.cast();
    c.u[0] = u64::from(len);
    c.u[1] = cap;
    c.i[0] = i64::from(cnt);
    unsafe { gran_op(28, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_bss_encode_f8(vals: *const f64, cnt: u32, planes: *mut u8) {
    let mut c = CpgCall::default();
    c.p[0] = vals.cast_mut().cast();
    c.p[1] = planes.cast();
    c.u[0] = u64::from(cnt);
    unsafe { gran_q(3, &mut c) };
}
#[inline]
pub unsafe fn sift_f2d_gran_bss_decode_f8(
    planes: *const u8,
    cnt: u32,
    lo: u32,
    n: u32,
    out: *mut f64,
) {
    let mut c = CpgCall::default();
    c.p[0] = planes.cast_mut().cast();
    c.p[1] = out.cast();
    c.u[0] = u64::from(cnt);
    c.u[1] = u64::from(lo);
    c.u[2] = u64::from(n);
    unsafe { gran_q(4, &mut c) };
}
#[inline]
pub unsafe fn sift_f2d_gran_double_shortest(v: f64, out: *mut c_char) -> c_int {
    let mut c = CpgCall::default();
    c.d[0] = v;
    c.p[0] = out.cast();
    unsafe { gran_q(5, &mut c) };
    c.i[0] as c_int
}
#[inline]
pub unsafe fn sift_f2d_gran_prefix_put_head_try(
    s: *mut CStringInfoData,
    px: *const CPromoPrefix,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = s.cast();
    c.p[1] = px.cast_mut().cast();
    unsafe { gran_op(30, &mut c, err) }
}
#[inline]
pub unsafe fn sift_f2d_gran_prefix_get_head_try(
    b: *const c_char,
    end: *const c_char,
    px: *mut CPromoPrefix,
    consumed: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = b.cast_mut().cast();
    c.p[1] = end.cast_mut().cast();
    c.p[2] = px.cast();
    let st = unsafe { gran_op(31, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *consumed = c.u[0] as usize };
    }
    st
}
#[inline]
pub unsafe fn sift_f2d_gran_part_dict_load_fn() -> CLoadDictFn {
    let mut c = CpgCall::default();
    unsafe { gran_q(6, &mut c) };
    if c.p[0].is_null() {
        None
    } else {
        unsafe { Some(*(&raw const c.p[0]).cast()) }
    }
}
#[inline]
pub unsafe fn sift_f2d_gran_part_dicts_of(part: *const c_void) -> *const CPartDicts {
    let mut c = CpgCall::default();
    c.p[0] = part.cast_mut();
    unsafe { gran_q(7, &mut c) };
    c.p[1].cast()
}
#[inline]
pub unsafe fn sift_f2d_gran_xid_to_fxid(xid: u32) -> u64 {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(xid);
    unsafe { gran_q(8, &mut c) };
    c.u[1]
}
#[inline]
pub unsafe fn sift_f2d_gran_range_zone_types(rel: *mut c_void, rows: *const c_void) -> *mut u32 {
    let mut q = CpgCall::default();
    q.p[0] = rel;
    q.i[0] = 8;
    unsafe { gran_q(18, &mut q) };
    if q.b[0] {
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
    for col in 0..ncol_ids as usize {
        let id = unsafe { *col_ids.add(col) };
        if id.attnum == 0 || id.path_hash16 != 0 {
            continue;
        }
        q.p[0] = rel;
        q.i[0] = 8;
        q.i[1] = i64::from(id.attnum);
        q.u[0] = 0;
        unsafe { gran_q(18, &mut q) };
        let ty = q.u[0] as u32;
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
pub unsafe fn sift_f2d_gran_col_range_span(image: *const u64, lo: *mut i64, hi: *mut i64) -> bool {
    unsafe { crate::host::sys::sift_col_range_span(image as usize, lo, hi) }
}
#[inline]
pub unsafe fn sift_f2d_gran_dict_stat_code_u32() {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    unsafe { gran_q(10, &mut c) };
}
#[inline]
pub unsafe fn sift_f2d_gran_cfilt_framed_begin() {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    unsafe { gran_q(10, &mut c) };
}
#[inline]
pub unsafe fn sift_f2d_gran_cfilt_framed_end() {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    unsafe { gran_q(10, &mut c) };
}
#[inline]
pub unsafe fn sift_f2d_gran_cfilt_blocks_skipped() {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    unsafe { gran_q(10, &mut c) };
}
#[inline]
pub unsafe fn sift_f2d_gran_part_desc_crc(rec: *const u8, hdrlen: usize) -> u32 {
    let mut c = CpgCall::default();
    c.p[0] = rec.cast_mut().cast();
    c.u[0] = hdrlen as u64;
    unsafe { gran_q(11, &mut c) };
    c.u[0] as u32
}

/* ---- r3_f2_gp_ffi::granule_abi host wrappers ---- */
#[inline]
pub unsafe fn sift_r3_arena_scoped() -> bool {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    unsafe { gran_q(12, &mut c) };
    c.b[0]
}
#[inline]
pub unsafe fn sift_r3_arena_enter(sc: *mut CArenaScope, a: *mut CArena, err: *mut CArenaErr) {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = sc.cast();
    c.p[1] = a.cast();
    c.p[2] = err.cast();
    unsafe { gran_q(12, &mut c) };
}
#[inline]
pub unsafe fn sift_r3_arena_leave(sc: *mut CArenaScope) {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = sc.cast();
    unsafe { gran_q(12, &mut c) };
}
#[inline]
pub unsafe fn sift_r3_arena_fill_err(err: *mut CArenaErr, st: SiftStatus, eb: *const SiftErrBuf) {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.i[1] = i64::from(st as i32);
    c.p[0] = err.cast();
    c.p[1] = eb.cast_mut().cast();
    unsafe { gran_q(12, &mut c) };
}
#[inline]
pub unsafe fn sift_r3_sb_char(
    s: *mut CStringInfoData,
    ch: c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = s.cast();
    c.i[0] = i64::from(ch);
    unsafe { gran_op(5, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_part_buf_append(
    b: *mut CPartBuf,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = b.cast();
    c.p[1] = data.cast_mut();
    c.u[0] = len;
    unsafe { gran_op(8, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_alloc_aligned(
    bytes: usize,
    align: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut c = CpgCall::default();
    c.u[0] = bytes as u64;
    c.u[1] = align as u64;
    if unsafe { gran_op(10, &mut c, err) } == SiftStatus::Ok {
        c.p[0]
    } else {
        ptr::null_mut()
    }
}
#[inline]
pub unsafe fn sift_r3_memo_owns(m: *const CStrMemo, p: *const c_void) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = m.cast_mut().cast();
    c.p[1] = p.cast_mut();
    unsafe { gran_q(13, &mut c) };
    c.b[0]
}
#[inline]
pub unsafe fn sift_r3_mask_to_sel16(out: *mut u16, words: *const u64, n: u16) -> u16 {
    let mut c = CpgCall::default();
    c.p[0] = out.cast();
    c.p[1] = words.cast_mut().cast();
    c.u[0] = u64::from(n);
    unsafe { gran_q(14, &mut c) };
    c.u[0] as u16
}
#[inline]
pub unsafe fn sift_r3_bytes_to_bits(flags: *const u8, n: u32, invert: bool, out: *mut u8) {
    let mut c = CpgCall::default();
    c.p[0] = flags.cast_mut().cast();
    c.p[1] = out.cast();
    c.u[0] = u64::from(n);
    c.b[0] = invert;
    unsafe { gran_q(15, &mut c) };
}
#[inline]
pub unsafe fn sift_r3_count_nonzero_u8(flags: *const u8, n: u32) -> u32 {
    let mut c = CpgCall::default();
    c.p[0] = flags.cast_mut().cast();
    c.u[0] = u64::from(n);
    unsafe { gran_q(16, &mut c) };
    c.u[0] as u32
}
#[inline]
pub unsafe fn sift_r3_cc_open_rows_try(
    blob: *const u8,
    len: usize,
    nrows: u32,
    out_cc: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = blob.cast_mut().cast();
    c.u[0] = len as u64;
    c.u[1] = u64::from(nrows);
    let st = unsafe { gran_op(29, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_cc = c.p[1] };
    }
    st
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
    let mut c = CpgCall::default();
    c.p[0] = blob.cast_mut().cast();
    c.p[1] = off.cast();
    c.p[2] = bytes.cast();
    c.p[3] = ddict.cast_mut();
    c.u[0] = len as u64;
    c.i[0] = i64::from(n);
    unsafe { gran_op(26, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_granule_part_dict_try(
    v: *const CGranuleView,
    col: c_int,
    kind: c_int,
    out_pd: *mut *const CGranulePartDict,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = v.cast_mut().cast();
    c.i[0] = i64::from(col);
    c.i[1] = i64::from(kind);
    let st = unsafe { gran_op(32, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_pd = c.p[1].cast() };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_ctype_is_c(collid: u32, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(collid);
    let st = unsafe { gran_op(33, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.b[0] };
    }
    st
}
#[inline]
pub unsafe fn sift_r3_f2_icontains_utf8_try(
    collid: u32,
    nd: *const SiftLikeNeedle,
    s: *const c_char,
    len: u32,
    out: *mut bool,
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
    out: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::host::f2::sift_f2_str_verdict(p.cast(), s, len) as c_int;
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_f2_str_pred_try(
    p: *const CColPred,
    s: *const c_char,
    len: u32,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::host::f2::sift_f2_str_pred(p.cast(), s, len);
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_f2_iin_dict_try(
    p: *const CColPred,
    n: u32,
    off: *const u32,
    bytes: *const u8,
    bits: *mut u64,
    maybe_bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = p.cast_mut().cast();
    c.p[1] = off.cast_mut().cast();
    c.p[2] = bytes.cast_mut().cast();
    c.p[3] = bits.cast();
    c.p[4] = maybe_bits.cast();
    c.u[0] = u64::from(n);
    unsafe { gran_op(37, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_ctest_make_try(
    def: *const CR3ColDef,
    p: *const CColPred,
    out: *mut CCTest,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = def.cast_mut().cast();
    c.p[1] = p.cast_mut().cast();
    c.p[2] = out.cast();
    unsafe { gran_op(38, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_cfilt_stat_add(id: c_int, delta: u64) {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.i[1] = i64::from(id);
    c.u[0] = delta;
    unsafe { gran_q(10, &mut c) };
}
#[inline]
pub unsafe fn sift_r3_cfilt_shm_ensure() {
    let mut c = CpgCall::default();
    c.i[0] = 10;
    unsafe { gran_q(10, &mut c) };
}
#[inline]
pub unsafe fn sift_r3_alp_put_try(
    s: *mut CStringInfoData,
    blob: *const CStringInfoData,
    vals: *const f64,
    keys: *const i64,
    nn: c_int,
    npatch: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = s.cast();
    c.p[1] = blob.cast_mut().cast();
    c.p[2] = vals.cast_mut().cast();
    c.p[3] = keys.cast_mut().cast();
    c.i[0] = i64::from(nn);
    c.u[0] = u64::from(npatch);
    unsafe { gran_op(39, &mut c, err) }
}
#[inline]
pub unsafe fn sift_r3_fsst_put_table_try(
    s: *mut CStringInfoData,
    t: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = s.cast();
    c.p[1] = t.cast_mut();
    unsafe { gran_op(40, &mut c, err) }
}

// Keep `CColIn` imported cleanly if needed by future wrappers.
const _: fn(*const CColIn) = |_| {};
