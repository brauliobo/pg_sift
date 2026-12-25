//! Direct Rust C-ABI exports replacing `src/host_pg/f2_storage_pg.c`
//! (compressed-chunk filter pushdown, dynamic JSONB shredder, ALP/ALP-RD float
//! codecs, TID block codec, skip-index join, scope list-cube, scope measures,
//! prefix-int promotion, and OptStream v2 verification).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2_part_l0_ffi::cfilt_types::SiftCfTest;
use crate::f2d_storage_ffi::abi::{CColPromo, CDictEnc, pg_free};
use crate::f2d_storage_ffi::abi_structs::CSiftColIn;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::granule_abi::{CChunk, CChunkRef};
use crate::flip3_f2_storage::cfilt_cc_ffi::sift_rs_cf_cc_filter_live;
use crate::flip3_f2_storage::codec_ffi::sift_rs_cc_buf_free;
use crate::flip3_f2_storage::cube_list_ffi::{
    CListCubeCell, CListCubeGroup, CListCubeHdr, sift_rs_slc_builder_add, sift_rs_slc_builder_drop,
    sift_rs_slc_builder_finish, sift_rs_slc_builder_invalidate, sift_rs_slc_builder_new,
    sift_rs_slc_merge, sift_rs_slc_read_dict, sift_rs_slc_read_header, sift_rs_slc_read_key,
};
use crate::flip3_f2_storage::cube_meas_ffi::{
    CBaseBins, CListMeasures, CMapMeasures, sift_rs_scope_base_bins_read,
    sift_rs_scope_base_bins_write, sift_rs_scope_list_meas_read, sift_rs_scope_list_meas_write,
    sift_rs_scope_map_meas_read, sift_rs_scope_map_meas_write,
};
use crate::flip3_f2_storage::cube_opt_v2_ffi::{
    COptDirHdr, COptStreamFooter, sift_rs_opt_dir_read_footer, sift_rs_opt_verify_block,
};
use crate::flip3_f2_storage::granule_float_ffi::{
    CSiftAlpRd, sift_rs_alp_f8, sift_rs_alp_f8_sel, sift_rs_alp_put_bytes, sift_rs_alp_rd_f8,
    sift_rs_alp_rd_f8_sel, sift_rs_alp_rd_open,
};
use crate::flip3_f2_storage::granule_promo_ffi::{
    CSiftPromoPrefix, sift_rs_prefix_derive, sift_rs_prefix_get_head, sift_rs_promo_prefix_infer,
};
use crate::flip3_f2_storage::granule_tid_ffi::{sift_rs_chunk_put_tids, sift_rs_chunk_tids_head};
use crate::flip3_f2_storage::shred_dyn_ffi::{
    CSiftDynConfig, CSiftDynStats, CSiftDynValue, CSiftDynZone,
    sift_rs_dyn_builder_add_jsonb_bytes, sift_rs_dyn_builder_begin_row, sift_rs_dyn_builder_create,
    sift_rs_dyn_builder_drop, sift_rs_dyn_builder_end_row, sift_rs_dyn_builder_finish,
    sift_rs_dyn_builder_put_bool, sift_rs_dyn_builder_put_f64, sift_rs_dyn_builder_put_i64,
    sift_rs_dyn_builder_put_null, sift_rs_dyn_builder_put_raw_json, sift_rs_dyn_builder_put_str,
    sift_rs_dyn_deserialize, sift_rs_dyn_find_subcol, sift_rs_dyn_get_value,
    sift_rs_dyn_part_attno, sift_rs_dyn_part_drop, sift_rs_dyn_part_stats,
    sift_rs_dyn_reconstruct_jsonb, sift_rs_dyn_serialize, sift_rs_dyn_subcol_type_mask,
    sift_rs_dyn_subcol_zone,
};
use crate::flip3_f2_storage::skip_ffi::sift_rs_skip_join;
use crate::r3_f2_gp_ffi::granule_abi::sift_cc_rs_handle;
use crate::r3_f2_pc_ffi::{pg_alloc_cur, sift_pg_raise_status};

use sift_abi::col::SIFT_COLTAG_UNKNOWN;

const SIFT_OPT_STREAM_RESTART: usize = 256;
const SIFT_CHINT_AUTO: u8 = 0;
const SIFT_PROMO_PREFIX_INT: u8 = 8;

#[repr(C)]
pub(super) struct RsHandle {
    pub(super) rs: *mut c_void,
}

#[repr(C)]
pub(super) struct PgStringInfoData {
    pub(super) data: *mut c_char,
    pub(super) len: c_int,
    pub(super) maxlen: c_int,
    pub(super) cursor: c_int,
}

#[repr(C)]
pub struct CSiftChunkOpts {
    pub tier: c_int,
    pub alg: c_int,
    pub dict: *const CDictEnc,
    pub fsst: *const c_void,
    pub cdict: *const c_void,
    pub framed: bool,
    pub framed_large: bool,
}

unsafe extern "C" {
    fn f2e_granule_raise(st: SiftStatus, eb: *const SiftErrBuf) -> !;
}

#[inline]
pub(super) unsafe fn check_granule_st(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: no live Rust `Drop` locals; `f2e_granule_raise` diverges.
        unsafe { f2e_granule_raise(st, eb) };
    }
}

#[inline]
pub(super) unsafe fn check_pg_st(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: no live Rust `Drop` locals; `sift_pg_raise_status` diverges.
        unsafe { sift_pg_raise_status(ptr::null_mut(), st, eb) };
    }
}

#[inline]
pub(super) unsafe fn handle_rs(h: *const c_void) -> *mut c_void {
    if h.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*h.cast::<RsHandle>()).rs }
    }
}

pub(super) unsafe fn wrap_mcxt_handle(
    rs: *mut c_void,
    drop_cb: unsafe extern "C" fn(*mut c_void),
) -> *mut c_void {
    if rs.is_null() {
        return ptr::null_mut();
    }
    let mut c = F2rCall::new();
    c.p[0] = rs;
    c.p[1] = drop_cb as *mut c_void;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { c.e(201, &mut eb) };
    unsafe { check_pg_st(st, &eb) };
    c.p[2]
}

pub(super) unsafe fn append_and_free(
    mode: i64,
    dst: *mut c_void,
    ptr: *mut u8,
    len: usize,
    cap: usize,
    write: bool,
) {
    let mut eb = SiftErrBuf::zeroed();
    let st = if write && len > 0 {
        let mut c = F2rCall::new();
        c.i[0] = mode;
        c.p[0] = dst;
        c.p[1] = ptr.cast();
        c.u[0] = len as u64;
        unsafe { c.e(204, &mut eb) }
    } else {
        SiftStatus::Ok
    };
    unsafe { sift_rs_cc_buf_free(ptr, len, cap) };
    unsafe { check_pg_st(st, &eb) };
}

pub(super) unsafe fn append_bytes(
    mode: i64,
    dst: *mut c_void,
    ptr: *const u8,
    len: usize,
    pad8: bool,
) {
    if len == 0 && !pad8 {
        return;
    }
    let mut c = F2rCall::new();
    c.i[0] = mode;
    c.p[0] = dst;
    c.p[1] = ptr.cast_mut().cast();
    c.u[0] = len as u64;
    c.b[0] = pad8;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { c.e(204, &mut eb) };
    unsafe { check_pg_st(st, &eb) };
}

pub(super) unsafe fn read_scope_sec_bytes(sec: *const c_void) -> (*mut u8, u64) {
    if sec.is_null() {
        return (ptr::null_mut(), 0);
    }
    let mut c = F2rCall::new();
    c.i[0] = 0;
    c.p[0] = sec.cast_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { c.e(206, &mut eb) };
    unsafe { check_pg_st(st, &eb) };
    (c.p[1].cast(), c.u[0])
}

// ---- 1. Compressed-Chunk Filter Pushdown ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cf_cc_filter_live(
    cc: *const c_void,
    t: *const SiftCfTest,
    live: *const u64,
    dense: *mut u64,
) -> bool {
    let mut tag = 0u8;
    let mut handled = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_cf_cc_filter_live(
            sift_cc_rs_handle(cc),
            t,
            live,
            dense,
            &mut tag,
            &mut handled,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { f2e_granule_raise(st, &eb) };
    }
    let mut c = F2rCall::new();
    c.b[0] = handled;
    c.u[0] = u64::from(tag);
    unsafe { c.e_void(200) };
    handled
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cf_cc_filter(
    cc: *const c_void,
    t: *const SiftCfTest,
    dense: *mut u64,
) -> bool {
    unsafe { sift_cf_cc_filter_live(cc, t, ptr::null(), dense) }
}

// ---- 2. Dynamic JSONB Shredder Bridge ----

unsafe extern "C" fn dyn_builder_mcxt_cb(arg: *mut c_void) {
    let h = arg.cast::<RsHandle>();
    if !unsafe { (*h).rs }.is_null() {
        unsafe {
            sift_rs_dyn_builder_drop((*h).rs);
            (*h).rs = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn dyn_part_mcxt_cb(arg: *mut c_void) {
    let h = arg.cast::<RsHandle>();
    if !unsafe { (*h).rs }.is_null() {
        unsafe {
            sift_rs_dyn_part_drop((*h).rs);
            (*h).rs = ptr::null_mut();
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_create(cfg: *const CSiftDynConfig) -> *mut c_void {
    let rs = unsafe { sift_rs_dyn_builder_create(cfg) };
    unsafe { wrap_mcxt_handle(rs, dyn_builder_mcxt_cb) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_free(b: *mut c_void) {
    if !b.is_null() {
        unsafe { dyn_builder_mcxt_cb(b) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_begin_row(b: *mut c_void) {
    if !b.is_null() {
        unsafe { sift_rs_dyn_builder_begin_row(handle_rs(b)) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_end_row(b: *mut c_void) {
    if !b.is_null() {
        unsafe { sift_rs_dyn_builder_end_row(handle_rs(b)) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_put_null(b: *mut c_void, key: *const c_char, klen: u32) {
    if !b.is_null() {
        unsafe { sift_rs_dyn_builder_put_null(handle_rs(b), key, klen) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_put_bool(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
    v: bool,
) {
    if !b.is_null() {
        unsafe { sift_rs_dyn_builder_put_bool(handle_rs(b), key, klen, v) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_put_i64(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
    v: i64,
) {
    if !b.is_null() {
        unsafe { sift_rs_dyn_builder_put_i64(handle_rs(b), key, klen, v) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_put_f64(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
    v: f64,
) {
    if !b.is_null() {
        unsafe { sift_rs_dyn_builder_put_f64(handle_rs(b), key, klen, v) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_put_str(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
    s: *const c_char,
    slen: u32,
) {
    if !b.is_null() {
        unsafe { sift_rs_dyn_builder_put_str(handle_rs(b), key, klen, s, slen) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_put_raw_json(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
    tag: c_int,
    raw: *const c_char,
    rlen: u32,
) {
    if !b.is_null() {
        unsafe { sift_rs_dyn_builder_put_raw_json(handle_rs(b), key, klen, tag, raw, rlen) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_put_jbv(
    b: *mut c_void,
    ks: *const c_char,
    kl: u32,
    v: *const c_void,
) {
    let mut c = F2rCall::new();
    c.p[0] = v.cast_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { c.e(202, &mut eb) };
    unsafe { check_pg_st(st, &eb) };
    match c.i[0] {
        1 => unsafe { sift_dyn_builder_put_null(b, ks, kl) },
        2 => unsafe { sift_dyn_builder_put_bool(b, ks, kl, c.b[0]) },
        3 => unsafe { sift_dyn_builder_put_str(b, ks, kl, c.p[1].cast(), c.u[0] as u32) },
        4 => unsafe { sift_dyn_builder_put_i64(b, ks, kl, c.i[1]) },
        5 => unsafe { sift_dyn_builder_put_f64(b, ks, kl, f64::from_bits(c.u[0])) },
        6 => unsafe {
            sift_dyn_builder_put_raw_json(b, ks, kl, c.i[1] as c_int, c.p[1].cast(), c.u[0] as u32);
        },
        _ => {}
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_add_jsonb(b: *mut c_void, jb: *mut c_void) {
    let mut c = F2rCall::new();
    c.i[0] = 0;
    c.p[0] = jb;
    unsafe { c.e_void(203) };
    let mut eb = SiftErrBuf::zeroed();
    let st_i = unsafe { sift_host_check_interrupts(&mut eb) };
    unsafe { check_pg_st(st_i, &eb) };
    let st = unsafe {
        sift_rs_dyn_builder_add_jsonb_bytes(handle_rs(b), c.p[1].cast(), c.u[0] as usize, &mut eb)
    };
    unsafe { check_pg_st(st, &eb) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_finish(b: *mut c_void) -> *mut c_void {
    if b.is_null() {
        return ptr::null_mut();
    }
    let rs = unsafe { sift_rs_dyn_builder_finish(handle_rs(b)) };
    unsafe { wrap_mcxt_handle(rs, dyn_part_mcxt_cb) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_part_free(p: *mut c_void) {
    if !p.is_null() {
        unsafe { dyn_part_mcxt_cb(p) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_part_stats(p: *const c_void) -> CSiftDynStats {
    unsafe { sift_rs_dyn_part_stats(handle_rs(p)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_part_attno(p: *const c_void) -> i16 {
    unsafe { sift_rs_dyn_part_attno(handle_rs(p)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_find_subcol(
    p: *const c_void,
    key: *const c_char,
    klen: u32,
) -> c_int {
    unsafe { sift_rs_dyn_find_subcol(handle_rs(p), key, klen) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_subcol_type_mask(p: *const c_void, subcol: c_int) -> u16 {
    unsafe { sift_rs_dyn_subcol_type_mask(handle_rs(p), subcol) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_subcol_zone(
    p: *const c_void,
    subcol: c_int,
    g: u32,
) -> *const CSiftDynZone {
    unsafe { sift_rs_dyn_subcol_zone(handle_rs(p), subcol, g) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_get_value(
    p: *const c_void,
    row: u32,
    key: *const c_char,
    klen: u32,
    out: *mut CSiftDynValue,
) -> bool {
    unsafe { sift_rs_dyn_get_value(handle_rs(p), row, key, klen, out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_reconstruct_jsonb(p: *const c_void, row: u32) -> *mut c_void {
    let mut found = false;
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_dyn_reconstruct_jsonb(
            handle_rs(p),
            row,
            &mut found,
            &mut ptr,
            &mut len,
            &mut cap,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { sift_rs_cc_buf_free(ptr, len, cap) };
        unsafe { check_pg_st(st, &eb) };
    }
    if !found {
        unsafe { sift_rs_cc_buf_free(ptr, len, cap) };
        return ptr::null_mut();
    }
    let mut c = F2rCall::new();
    c.i[0] = 1;
    c.p[0] = ptr.cast();
    c.u[0] = len as u64;
    let st2 = unsafe { c.e(203, &mut eb) };
    unsafe { sift_rs_cc_buf_free(ptr, len, cap) };
    unsafe { check_pg_st(st2, &eb) };
    c.p[1]
}

unsafe fn dyn_serialize_common(
    p: *const c_void,
    zones_only: bool,
    len_out: *mut u64,
) -> *mut c_void {
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    unsafe { sift_rs_dyn_serialize(handle_rs(p), zones_only, &mut ptr, &mut len, &mut cap) };
    let out = match unsafe { pg_alloc_cur(len.max(1), false) } {
        Ok(o) => o,
        Err(e) => {
            unsafe { sift_rs_cc_buf_free(ptr, len, cap) };
            let mut eb = SiftErrBuf::zeroed();
            let st = unsafe { crate::guard::run_ffi(&mut eb, || Err(e)) };
            unsafe { check_pg_st(st, &eb) };
            unreachable!()
        }
    };
    if len > 0 {
        unsafe { ptr::copy_nonoverlapping(ptr, out, len) };
    }
    unsafe { sift_rs_cc_buf_free(ptr, len, cap) };
    if !len_out.is_null() {
        unsafe { *len_out = len as u64 };
    }
    out.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_serialize(p: *const c_void, len_out: *mut u64) -> *mut c_void {
    unsafe { dyn_serialize_common(p, false, len_out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_serialize_zones(
    p: *const c_void,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe { dyn_serialize_common(p, true, len_out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_deserialize(buf: *const c_void, len: u64) -> *mut c_void {
    let rs = unsafe { sift_rs_dyn_deserialize(buf.cast(), len) };
    unsafe { wrap_mcxt_handle(rs, dyn_part_mcxt_cb) }
}

// ---- 3. Granule ALP / ALP-RD Float Bridge ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alp_put(
    s: *mut c_void,
    blob: *const c_void,
    vals: *const f64,
    keys: *const i64,
    nn: c_int,
    npatch: u32,
) {
    let si = unsafe { &*blob.cast::<PgStringInfoData>() };
    let mut ptr = ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    unsafe {
        sift_rs_alp_put_bytes(
            si.data.cast(),
            si.len.max(0) as usize,
            vals,
            keys,
            nn,
            npatch,
            &mut ptr,
            &mut len,
            &mut cap,
        );
        append_and_free(0, s, ptr, len, cap, true);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alp_f8(c: *const CChunk, k0: c_int, n: c_int, out: *mut f64) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_alp_f8(
            (*c).body.cast(),
            (*c).body_len,
            (*c).nnonnull as u32,
            k0 as u32,
            n as u32,
            out,
            &mut eb,
        )
    };
    unsafe { check_granule_st(st, &eb) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alp_f8_sel(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut f64,
) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_alp_f8_sel(
            (*c).body.cast(),
            (*c).body_len,
            (*c).nnonnull as u32,
            idx,
            m as u32,
            out,
            &mut eb,
        )
    };
    unsafe { check_granule_st(st, &eb) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alp_rd_open(c: *const CChunk, rd: *mut CSiftAlpRd) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_alp_rd_open(
            (*c).body.cast(),
            (*c).body_len,
            (*c).nnonnull as u32,
            rd,
            &mut eb,
        )
    };
    unsafe { check_granule_st(st, &eb) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alp_rd_f8(
    rd: *const CSiftAlpRd,
    k0: c_int,
    k1: c_int,
    out: *mut f64,
) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_rs_alp_rd_f8(rd, k0, k1, out, &mut eb) };
    unsafe { check_granule_st(st, &eb) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alp_rd_f8_sel(
    rd: *const CSiftAlpRd,
    idx: *const u32,
    m: c_int,
    out: *mut f64,
) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_rs_alp_rd_f8_sel(rd, idx, m, out, &mut eb) };
    unsafe { check_granule_st(st, &eb) };
}
