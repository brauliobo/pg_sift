use crate::host::f2_part::{
    sift_r3_cfstr_memo_strs_in, sift_r3_dict_code, sift_r3_part_read_tids, sift_rs_promo_literal,
};
use crate::host::types::CGranuleView;
use crate::pg_rs_call_out;
use crate::{
    gran::tramps::sift_granule_array_layout_valid,
    gran::tramps::{gran_call, gran_result, gran_result_out, gran_ret},
};
use crate::{
    host::f2_part::sift_r3_array_layout_from_lengths,
    host::f2_part::sift_r3_vec_cursor_key_present,
    host::f2_part::sift_r3_vec_cursor_open_key_present,
};
use crate::{
    host::f2_part::sift_r3_cc_blob_ints, host::f2_part::sift_r3_chunk_open,
    host::f2_part::sift_r3_chunk_strs_own, host::f2_part::sift_r3_chunk_validity_len,
    host::f2_part::sift_r3_granule_nonnull_rows,
};
use crate::{
    host::f2_part::sift_r3_part_add_tstride_section, host::f2_part::sift_r3_part_write_rows,
    host::f2_part::sift_r3_rows_granule_len,
};
use crate::{
    host::f2_part::sift_r3_part_codec_dicts, host::f2_part::sift_r3_part_dict_load,
    host::f2_part::sift_r3_part_dicts, host::f2_part::sift_r3_part_dicts_verify,
    host::f2_part::sift_r3_part_granule_dir, host::f2_part::sift_r3_part_read_granule_cols,
    host::f2_part::sift_r3_part_read_granule_into, host::f2_part::sift_r3_part_read_nonnull_rows,
    host::f2_part::sift_r3_part_read_tstride, host::f2_part::sift_r3_part_read_vers,
};
use crate::{
    host::f2_part::sift_rs_granule_chunk_len, host::f2_part::sift_rs_granule_exc_payload_in,
    host::f2_part::sift_rs_granule_strs_range, host::f2_part::sift_rs_granule_tags,
};
use crate::{
    host::f2_part::sift_rs_granule_dict_code, host::f2_part::sift_rs_granule_point_str_codes,
    host::f2_part::sift_rs_granule_point_strs, host::f2_part::sift_rs_granule_str_codes_cap,
};
use crate::{
    host::f2_part::sift_rs_granule_encode_buf, host::f2_part::sift_rs_range_zone_build,
    host::f2_part::sift_rs_range_zone_read,
};
use crate::{
    host::f2_part::sift_rs_granule_f8, host::f2_part::sift_rs_granule_ints,
    host::f2_part::sift_rs_granule_open, host::f2_part::sift_rs_granule_open_part,
    host::f2_part::sift_rs_granule_point_f8, host::f2_part::sift_rs_granule_point_ints,
};
use crate::{host::types::CGranuleDesc, host::types::CPartDesc};
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::handles::{
    SiftChunk, SiftGranVecCursor, SiftGranuleIn, SiftGranuleView, SiftPart, SiftPartBuf,
    SiftPartDict, SiftRangeZone, SiftRows, SiftStrMemo,
};
pub unsafe extern "C" fn sift_chunk_open(v: *const SiftGranuleView, idx: c_int, c: *mut SiftChunk) {
    unsafe {
        gran_result(ptr::null_mut(), || {
            sift_r3_chunk_open(v.cast(), idx, c.cast())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_validity_len(
    r: *const sift_pg_base::abi::SiftChunkRef,
    nr: c_int,
) -> u32 {
    unsafe {
        gran_result_out(ptr::null_mut(), 0, |go| {
            sift_r3_chunk_validity_len(r.cast(), nr, go)
        })
    }
}
pub unsafe extern "C" fn sift_granule_nonnull_rows(
    v: *const SiftGranuleView,
    col: c_int,
    o: *mut u16,
    cap: u16,
) -> u16 {
    unsafe {
        gran_result_out(ptr::null_mut(), 0, |go| {
            sift_r3_granule_nonnull_rows(v.cast(), col, o, cap, go)
        })
    }
}
pub unsafe fn sift_cc_blob_ints(
    p: *const c_char,
    av: u32,
    nv: u32,
    k0: c_int,
    k1: c_int,
    o: *mut i64,
) {
    unsafe {
        gran_call(ptr::null_mut(), |eb| {
            crate::guard::run_ffi(eb, || sift_r3_cc_blob_ints(p, av, nv, k0, k1, o))
        })
    }
}
pub unsafe fn sift_chunk_strs_own(
    c: *const c_void,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    l: *mut u32,
    own: *mut c_void,
) {
    unsafe {
        gran_result(ptr::null_mut(), || {
            sift_r3_chunk_strs_own(c.cast(), k0, k1, p, l, own.cast())
        })
    }
}
pub unsafe fn sift_dict_code(d: *const c_void, s: *const c_char, l: u32) -> u32 {
    unsafe {
        gran_ret(ptr::null_mut(), 0, |go, eb| {
            sift_r3_dict_code(d.cast(), s, l, go, eb)
        })
    }
}
pub unsafe extern "C" fn sift_cfstr_memo_strs_in(
    m: *const SiftStrMemo,
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    r: *const u16,
    nr: u16,
    o: *mut sift_pg_base::abi::CSiftStrCell,
) -> bool {
    unsafe {
        gran_ret(ptr::null_mut(), false, |go, eb| {
            sift_r3_cfstr_memo_strs_in(m.cast(), v, c, r, nr, o.cast(), go, eb)
        })
    }
}
pub unsafe extern "C" fn sift_granule_array_layout(
    v: *const SiftGranuleView,
    c: c_int,
    o: *mut sift_abi::ffi::CSiftArrayLayout,
) -> bool {
    unsafe { sift_granule_array_layout_valid(v, c, o, ptr::null_mut()) }
}
pub unsafe extern "C" fn sift_array_layout_from_lengths(
    l: *const i64,
    nl: *const bool,
    n: u32,
    o: *mut sift_abi::ffi::CSiftArrayLayout,
) {
    unsafe {
        gran_call(ptr::null_mut(), |eb| {
            sift_r3_array_layout_from_lengths(l, nl, n, o.cast(), eb)
        })
    }
}
pub unsafe extern "C" fn sift_vec_cursor_open_key_present(
    v: *const SiftGranuleView,
    c: c_int,
    cur: *mut SiftGranVecCursor,
) {
    unsafe {
        gran_call(ptr::null_mut(), |eb| {
            sift_r3_vec_cursor_open_key_present(v.cast(), c, cur.cast(), eb)
        })
    }
}
pub unsafe extern "C" fn sift_vec_cursor_key_present(
    cur: *mut SiftGranVecCursor,
    ro: u16,
    nr: u16,
    om: *mut u64,
) -> c_int {
    unsafe {
        gran_ret(ptr::null_mut(), 0, |go, eb| {
            sift_r3_vec_cursor_key_present(cur.cast(), ro, nr, om, go, eb)
        })
    }
}
pub unsafe extern "C" fn sift_granule_dict_code(
    v: i64,
    d: *const sift_pg_base::abi::SiftGranuleDict,
) -> u32 {
    unsafe {
        gran_ret(ptr::null_mut(), 0, |go, eb| {
            sift_rs_granule_dict_code(v, d.cast(), go, eb)
        })
    }
}
pub unsafe fn sift_granule_str_codes_cap(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    co: *mut u32,
    cap: u32,
    nl: *mut bool,
    d: *mut c_void,
) -> bool {
    unsafe {
        gran_result_out(ptr::null_mut(), false, |go| {
            sift_rs_granule_str_codes_cap(v, c, co, cap, nl, d.cast(), go)
        })
    }
}
pub unsafe extern "C" fn sift_granule_str_codes(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    co: *mut u32,
    nl: *mut bool,
    d: *mut sift_pg_base::abi::SiftGranuleDict,
) -> bool {
    unsafe { sift_granule_str_codes_cap(v, c, co, 0, nl, d.cast()) }
}
pub unsafe extern "C" fn sift_granule_point_strs(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    r: *const u16,
    nr: u16,
    o: *mut sift_pg_base::abi::CSiftStrCell,
) {
    unsafe {
        gran_result(ptr::null_mut(), || {
            sift_rs_granule_point_strs(v, c, r, nr, o.cast())
        })
    }
}
pub unsafe extern "C" fn sift_granule_point_str_codes(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    r: *const u16,
    nr: u16,
    co: *mut u32,
    nl: *mut bool,
    d: *mut sift_pg_base::abi::SiftGranuleDict,
) -> bool {
    unsafe {
        gran_result_out(ptr::null_mut(), false, |go| {
            sift_rs_granule_point_str_codes(v, c, r, nr, co, nl, d.cast(), go)
        })
    }
}
pub unsafe extern "C" fn sift_granule_encode_buf(
    o: *mut SiftPartBuf,
    inp: *const SiftGranuleIn,
) -> CGranuleDesc {
    unsafe {
        let init = CGranuleDesc::default();
        gran_ret(ptr::null_mut(), init, |go, eb| {
            sift_rs_granule_encode_buf(o.cast(), inp.cast(), go, eb)
        })
    }
}
pub unsafe fn sift_range_zone_build(
    o: *mut c_void,
    g: u32,
    nr: c_int,
    c: *const c_void,
    nc: c_int,
    t: *const u32,
) {
    unsafe {
        gran_call(ptr::null_mut(), |eb| {
            sift_rs_range_zone_build(o.cast(), g, nr, c.cast(), nc, t, eb)
        })
    }
}
pub unsafe extern "C" fn sift_range_zone_read(
    rel: *mut sift_abi::HostRel,
    p: *const SiftPart,
    n: *mut c_int,
) -> *const SiftRangeZone {
    unsafe {
        gran_result_out(rel, ptr::null(), |go| {
            sift_rs_range_zone_read(rel, p.cast(), n, core::ptr::from_mut(go).cast())
        })
    }
}
pub unsafe extern "C" fn sift_granule_open(
    rel: *mut sift_abi::HostRel,
    rec: *const c_char,
    l: u32,
    d: *const sift_abi::ffi::CSiftGranuleDesc,
) -> CGranuleView {
    unsafe {
        let init = MaybeUninit::<CGranuleView>::zeroed().assume_init();
        gran_result_out(rel, init, |go| sift_rs_granule_open(rec, l, d.cast(), go))
    }
}
pub unsafe extern "C" fn sift_granule_open_part(
    rel: *mut sift_abi::HostRel,
    p: *const SiftPart,
    rec: *const c_char,
    l: u32,
    d: *const sift_abi::ffi::CSiftGranuleDesc,
) -> CGranuleView {
    unsafe {
        let init = MaybeUninit::<CGranuleView>::zeroed().assume_init();
        gran_result_out(rel, init, |go| {
            sift_rs_granule_open_part(rel, p.cast(), rec, l, d.cast(), go)
        })
    }
}
pub unsafe extern "C" fn sift_granule_ints(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    o: *mut i64,
    nl: *mut bool,
) {
    unsafe { gran_result(ptr::null_mut(), || sift_rs_granule_ints(v, c, o, nl)) }
}
pub unsafe extern "C" fn sift_granule_point_ints(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    r: *const u16,
    nr: u16,
    o: *mut i64,
    nl: *mut bool,
) {
    unsafe {
        gran_result(ptr::null_mut(), || {
            sift_rs_granule_point_ints(v, c, r, nr, o, nl)
        })
    }
}
pub unsafe extern "C" fn sift_granule_point_f8(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    r: *const u16,
    nr: u16,
    o: *mut f64,
    nl: *mut bool,
) {
    unsafe {
        gran_result(ptr::null_mut(), || {
            sift_rs_granule_point_f8(v, c, r, nr, o, nl)
        })
    }
}
pub unsafe extern "C" fn sift_granule_f8(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    o: *mut f64,
    nl: *mut bool,
) {
    unsafe { gran_result(ptr::null_mut(), || sift_rs_granule_f8(v, c, o, nl)) }
}
pub unsafe extern "C" fn sift_granule_strs(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    o: *mut sift_pg_base::abi::CSiftStrCell,
) {
    unsafe {
        gran_result(ptr::null_mut(), || {
            sift_rs_granule_strs_range(v, c, 0, 0, true, o.cast())
        })
    }
}
pub unsafe fn sift_granule_strs_range(
    v: *const c_void,
    c: c_int,
    f: c_int,
    t: c_int,
    o: *mut c_void,
) {
    unsafe {
        gran_result(ptr::null_mut(), || {
            sift_rs_granule_strs_range(v.cast(), c, f, t, false, o.cast())
        })
    }
}
pub unsafe extern "C" fn sift_granule_chunk_len(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
) -> c_int {
    unsafe { gran_result_out(ptr::null_mut(), 0, |go| sift_rs_granule_chunk_len(v, c, go)) }
}
pub unsafe extern "C" fn sift_granule_tags(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    t: *mut u8,
) -> c_int {
    unsafe { gran_result_out(ptr::null_mut(), 0, |go| sift_rs_granule_tags(v, c, t, go)) }
}
pub unsafe fn sift_granule_exc_payload_in(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    i: c_int,
    er: *mut c_void,
    l: *mut u32,
) -> *const c_char {
    unsafe {
        gran_result_out(ptr::null_mut(), ptr::null(), |go| {
            sift_rs_granule_exc_payload_in(v, c, i, er.cast(), l, go)
        })
    }
}
pub unsafe extern "C" fn sift_promo_literal(
    zf: u32,
    s: *const c_char,
    l: u32,
    v: *mut i64,
) -> bool {
    unsafe { sift_rs_promo_literal(zf, s, l, v) }
}
pub unsafe fn sift_part_dicts(r: *mut sift_abi::HostRel, p: *const c_void) -> *const c_void {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), ptr::null(), |o| {
            sift_r3_part_dicts(r.cast(), p.cast(), ptr::from_mut(o).cast())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_dict_load(
    r: *mut sift_abi::HostRel,
    p: *const crate::host::types::CSiftPart,
    c: c_int,
    k: c_int,
) -> *const SiftPartDict {
    unsafe {
        pg_rs_call_out(r.cast(), ptr::null(), |o, eb| {
            sift_r3_part_dict_load(r, p, c, k as u16, ptr::from_mut(o).cast(), eb)
        })
    }
}
pub unsafe fn sift_part_codec_dicts(r: *mut sift_abi::HostRel, p: *const c_void) -> *const c_void {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), ptr::null(), |o| {
            sift_r3_part_codec_dicts(r.cast(), p.cast(), ptr::from_mut(o).cast())
        })
    }
}
pub unsafe extern "C" fn sift_part_granule_dir(
    r: *mut sift_abi::HostRel,
    p: *const crate::host::types::CSiftPart,
) -> *mut sift_abi::ffi::CSiftGranuleDesc {
    unsafe {
        pg_rs_call_out(r.cast(), ptr::null_mut(), |o, eb| {
            sift_r3_part_granule_dir(r, p, core::ptr::from_mut(o).cast(), eb)
        })
    }
}
pub unsafe extern "C" fn sift_part_read_granule_into(
    r: *mut sift_abi::HostRel,
    p: *const SiftPart,
    g: u32,
    w: *const bool,
    d: *const sift_abi::ffi::CSiftGranuleDesc,
    rec: *mut c_char,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(r.cast(), || {
            sift_r3_part_read_granule_into(r, p.cast(), g, w, d.cast(), rec)
        })
    }
}
pub unsafe extern "C" fn sift_part_read_granule_cols(
    r: *mut sift_abi::HostRel,
    p: *const SiftPart,
    g: u32,
    w: *const bool,
    d: *mut sift_abi::ffi::CSiftGranuleDesc,
) -> *mut c_char {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), ptr::null_mut(), |o| {
            sift_r3_part_read_granule_cols(r, p.cast(), g, w, d.cast(), o)
        })
    }
}
pub unsafe extern "C" fn sift_part_read_granule(
    r: *mut sift_abi::HostRel,
    p: *const SiftPart,
    g: u32,
    d: *mut sift_abi::ffi::CSiftGranuleDesc,
) -> *mut c_char {
    unsafe { sift_part_read_granule_cols(r, p, g, ptr::null(), d) }
}
pub unsafe extern "C" fn sift_part_read_vers(
    r: *mut sift_abi::HostRel,
    p: *const SiftPart,
    d: *const sift_abi::ffi::CSiftGranuleDesc,
    g: u32,
) -> *mut sift_abi::ffi::CSiftRowVer {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), ptr::null_mut(), |o| {
            sift_r3_part_read_vers(r, p.cast(), d.cast(), g, core::ptr::from_mut(o).cast())
        })
    }
}
pub unsafe extern "C" fn sift_part_read_tstride(
    r: *mut sift_abi::HostRel,
    p: *const SiftPart,
    g: u32,
    n: *mut c_int,
) -> *mut sift_abi::ffi::CSiftTimeStride {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), ptr::null_mut(), |o| {
            sift_r3_part_read_tstride(r, p.cast(), g, n, core::ptr::from_mut(o).cast())
        })
    }
}
pub unsafe extern "C" fn sift_part_read_tids(
    r: *mut sift_abi::HostRel,
    p: *const SiftPart,
    d: *const sift_abi::ffi::CSiftGranuleDesc,
    g: u32,
) -> *mut u64 {
    unsafe {
        pg_rs_call_out(r.cast(), ptr::null_mut(), |o, eb| {
            sift_r3_part_read_tids(r, p.cast(), d.cast(), g, o, eb)
        })
    }
}
pub unsafe fn sift_part_dicts_verify(
    r: *mut sift_abi::HostRel,
    p: *const crate::host::types::CSiftPart,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(r.cast(), || sift_r3_part_dicts_verify(r.cast(), p))
    }
}
pub unsafe extern "C" fn sift_part_read_nonnull_rows(
    r: *mut sift_abi::HostRel,
    p: *const SiftPart,
    gd: *const sift_abi::ffi::CSiftGranuleDesc,
    c: c_int,
    o: *mut u16,
    cap: u16,
) -> u16 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), 0, |out| {
            sift_r3_part_read_nonnull_rows(r, p.cast(), gd.cast(), c, o, cap, out)
        })
    }
}
pub unsafe fn sift_rows_granule_len(rows: *const c_void, from: c_int) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(0, |o| sift_r3_rows_granule_len(rows, from, o))
    }
}
pub unsafe fn sift_part_add_tstride_section(
    secs: *mut c_void,
    nsec: *mut c_int,
    ng: u32,
    tstride_off: *mut u32,
    tstride: *const c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::global::result(|| {
            sift_r3_part_add_tstride_section(secs.cast(), nsec, ng, tstride_off, tstride.cast())
        })
    }
}
pub unsafe extern "C" fn sift_part_write_rows(
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: c_int,
    rows: *const SiftRows,
) -> CPartDesc {
    unsafe {
        let init = MaybeUninit::<CPartDesc>::zeroed().assume_init();
        sift_pg_base::pg::frame::pg_result_out(rel, init, |o| {
            sift_r3_part_write_rows(
                rel,
                part_id,
                part_gen,
                level,
                tier,
                rows.cast(),
                ptr::null_mut(),
                o,
            )
        })
    }
}
