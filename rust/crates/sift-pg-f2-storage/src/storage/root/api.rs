use crate::c::sift_host_check_interrupts;
use crate::f2::storage::abi::base::CDictEnc;
use crate::f2::storage::abi::granule_gp::sift_cc_rs_handle;
use crate::f2::storage::abi::sift_pg_raise_status;
use crate::f2::storage::codec::cfilt::cc::sift_rs_cf_cc_filter_live;
use crate::f2::storage::codec::cfilt::types::SiftCfTest;
use crate::f2::storage::codec::core::sift_rs_cc_buf_free;
use crate::f2::storage::codec::granule_float::sift_rs_alp_put_bytes;
use crate::f2::storage::codec::shred_dyn::{
    CSiftDynConfig, CSiftDynStats, CSiftDynValue, CSiftDynZone,
    sift_rs_dyn_builder_add_jsonb_bytes, sift_rs_dyn_builder_begin_row, sift_rs_dyn_builder_create,
    sift_rs_dyn_builder_drop, sift_rs_dyn_builder_end_row, sift_rs_dyn_builder_finish,
    sift_rs_dyn_builder_put_bool, sift_rs_dyn_builder_put_f64, sift_rs_dyn_builder_put_i64,
    sift_rs_dyn_builder_put_null, sift_rs_dyn_builder_put_raw_json, sift_rs_dyn_builder_put_str,
    sift_rs_dyn_deserialize, sift_rs_dyn_find_subcol, sift_rs_dyn_get_value,
    sift_rs_dyn_part_attno, sift_rs_dyn_part_drop, sift_rs_dyn_part_stats, sift_rs_dyn_serialize,
    sift_rs_dyn_subcol_type_mask, sift_rs_dyn_subcol_zone,
};
use crate::f2::storage::common::pg_alloc_cur;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
#[repr(C)]
pub(crate) struct RsHandle {
    pub(crate) rs: *mut c_void,
}
#[repr(C)]
pub(crate) struct PgStringInfoData {
    pub(crate) data: *mut c_char,
    pub(crate) len: c_int,
    pub(crate) maxlen: c_int,
    pub(crate) cursor: c_int,
}
#[repr(C)]
#[derive(Debug)]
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
pub(crate) fn check_granule_st(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        unsafe { f2e_granule_raise(st, eb) };
    }
}
#[inline]
pub(crate) fn check_pg_st(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        unsafe { sift_pg_raise_status(ptr::null_mut(), st, eb) };
    }
}
#[inline]
pub(crate) unsafe fn handle_rs(h: *const c_void) -> *mut c_void {
    if h.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*h.cast::<RsHandle>()).rs }
    }
}
pub(crate) unsafe fn wrap_mcxt_handle(
    rs: *mut c_void,
    drop_cb: unsafe extern "C" fn(*mut c_void),
) -> *mut sift_abi::HostMemCtx {
    if rs.is_null() {
        return ptr::null_mut();
    }
    let mut handle = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { f2e_wrap(rs, drop_cb, &mut handle, &mut eb) };
    check_pg_st(st, &eb);
    handle.cast()
}
pub(crate) unsafe fn append_and_free(
    append: AppendFn,
    dst: *mut c_void,
    ptr: *mut u8,
    len: usize,
    cap: usize,
    write: bool,
) {
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let st = if write && len > 0 {
            append(dst, ptr, len, &mut eb)
        } else {
            SiftStatus::Ok
        };
        sift_rs_cc_buf_free(ptr, len, cap);
        check_pg_st(st, &eb);
    }
}
pub(crate) unsafe fn append_bytes(dst: *mut c_void, ptr: *const u8, len: usize, pad8: bool) {
    if len == 0 && !pad8 {
        return;
    }
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { f2e_append_chunk(dst, ptr, len, pad8, &mut eb) };
    check_pg_st(st, &eb);
}
pub(crate) unsafe fn read_scope_sec_bytes(sec: *const c_void) -> (*mut u8, u64) {
    if sec.is_null() {
        return (ptr::null_mut(), 0);
    }
    let (mut data_out, mut length_out) = (ptr::null_mut(), 0);
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { f2e_scope_copy(sec, &mut data_out, &mut length_out, &mut eb) };
    check_pg_st(st, &eb);
    (data_out.cast(), length_out)
}
pub unsafe fn sift_cf_cc_filter_live(
    cc: *const c_void,
    t: *const SiftCfTest,
    live: *const u64,
    dense: *mut u64,
) -> bool {
    unsafe {
        let (mut tag, mut handled) = (0u8, false);
        let mut eb = SiftErrBuf::zeroed();
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_cf_cc_filter_live(
                sift_cc_rs_handle(cc),
                t,
                live,
                dense,
                &mut tag,
                &mut handled,
            )
        });
        if st != SiftStatus::Ok {
            f2e_granule_raise(st, &eb);
        }
        f2e_filter_note(tag, handled);
        handled
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cf_cc_filter(
    cc: *const c_void,
    t: *const SiftCfTest,
    dense: *mut u64,
) -> bool {
    unsafe { sift_cf_cc_filter_live(cc, t, ptr::null(), dense) }
}
unsafe extern "C" fn dyn_builder_mcxt_cb(arg: *mut c_void) {
    unsafe {
        let h = arg.cast::<RsHandle>();
        if !((*h).rs).is_null() {
            sift_rs_dyn_builder_drop((*h).rs);
            (*h).rs = ptr::null_mut();
        }
    }
}
unsafe extern "C" fn dyn_part_mcxt_cb(arg: *mut c_void) {
    unsafe {
        let h = arg.cast::<RsHandle>();
        if !((*h).rs).is_null() {
            sift_rs_dyn_part_drop((*h).rs);
            (*h).rs = ptr::null_mut();
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_create(cfg: *const CSiftDynConfig) -> *mut c_void {
    unsafe {
        let rs = sift_rs_dyn_builder_create(cfg);
        wrap_mcxt_handle(rs, dyn_builder_mcxt_cb).cast()
    }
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
pub unsafe fn sift_dyn_builder_put_null(b: *mut c_void, key: *const c_char, klen: u32) {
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
    unsafe {
        let (mut kind_out, mut integer, mut boolean, mut data_out) = (0, 0, false, ptr::null_mut());
        let (mut length_out, mut number_out) = (0, 0.0);
        let mut eb = SiftErrBuf::zeroed();
        let st = f2e_json_value(
            v,
            &mut kind_out,
            &mut integer,
            &mut boolean,
            &mut data_out,
            &mut length_out,
            &mut number_out,
            &mut eb,
        );
        check_pg_st(st, &eb);
        match kind_out {
            1 => sift_dyn_builder_put_null(b, ks, kl),
            2 => sift_dyn_builder_put_bool(b, ks, kl, boolean),
            3 => sift_dyn_builder_put_str(b, ks, kl, data_out.cast(), length_out),
            4 => sift_dyn_builder_put_i64(b, ks, kl, integer),
            5 => sift_dyn_builder_put_f64(b, ks, kl, number_out),
            6 => {
                sift_dyn_builder_put_raw_json(
                    b,
                    ks,
                    kl,
                    integer as c_int,
                    data_out.cast(),
                    length_out,
                );
            }
            _ => {}
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_add_jsonb(b: *mut c_void, jb: *mut c_void) {
    unsafe {
        let (mut data_out, mut length_out) = (ptr::null_mut(), 0);
        f2e_json_bytes(jb, &mut data_out, &mut length_out);
        let mut eb = SiftErrBuf::zeroed();
        let st_i = sift_host_check_interrupts(&mut eb);
        check_pg_st(st_i, &eb);
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_dyn_builder_add_jsonb_bytes(handle_rs(b), data_out.cast(), length_out)
        });
        check_pg_st(st, &eb);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_builder_finish(b: *mut c_void) -> *mut c_void {
    unsafe {
        if b.is_null() {
            return ptr::null_mut();
        }
        let rs = sift_rs_dyn_builder_finish(handle_rs(b));
        wrap_mcxt_handle(rs, dyn_part_mcxt_cb).cast()
    }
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
pub unsafe fn sift_dyn_part_attno(p: *const c_void) -> i16 {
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
unsafe fn dyn_serialize_common(
    p: *const c_void,
    zones_only: bool,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe {
        let (mut ptr, mut len, mut cap) = (ptr::null_mut(), 0usize, 0usize);
        sift_rs_dyn_serialize(handle_rs(p), zones_only, &mut ptr, &mut len, &mut cap);
        let out = match pg_alloc_cur(len.max(1), false) {
            Ok(o) => o,
            Err(e) => {
                sift_rs_cc_buf_free(ptr, len, cap);
                let mut eb = SiftErrBuf::zeroed();
                let st = crate::guard::run_ffi(&mut eb, || Err(e));
                check_pg_st(st, &eb);
                unreachable!()
            }
        };
        if len > 0 {
            ptr::copy_nonoverlapping(ptr, out, len);
        }
        sift_rs_cc_buf_free(ptr, len, cap);
        sift_pg_base::guard::write_opt(len_out, len as u64);
        out.cast()
    }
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
    unsafe {
        let rs = sift_rs_dyn_deserialize(buf.cast(), len);
        wrap_mcxt_handle(rs, dyn_part_mcxt_cb).cast()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alp_put(
    s: *mut c_void,
    blob: *const c_void,
    vals: *const f64,
    keys: *const i64,
    nn: c_int,
    npatch: u32,
) {
    unsafe {
        let si = &*blob.cast::<PgStringInfoData>();
        let (mut ptr, mut len, mut cap) = (ptr::null_mut(), 0usize, 0usize);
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
        append_and_free(append_chunk, s, ptr, len, cap, true);
    }
}
pub(crate) type AppendFn =
    unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus;
pub(crate) unsafe extern "C" fn append_chunk(
    dst: *mut c_void,
    data: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { f2e_append_chunk(dst, data, len, false, err) }
}
unsafe extern "C" {
    fn f2e_json_bytes(value: *mut c_void, data: *mut *mut c_void, length: *mut usize);
    fn f2e_json_value(
        value: *const c_void,
        kind: *mut i32,
        integer: *mut i64,
        boolean: *mut bool,
        data: *mut *mut c_void,
        length: *mut u32,
        number: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_filter_note(tag: u8, handled: bool);
    fn f2e_scope_copy(
        section: *const c_void,
        data: *mut *mut c_void,
        length: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_wrap(
        rs: *mut c_void,
        drop_cb: unsafe extern "C" fn(*mut c_void),
        handle: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_append_chunk(
        dst: *mut c_void,
        data: *const u8,
        len: usize,
        pad: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
