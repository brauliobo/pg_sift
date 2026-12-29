use crate::host::f2_part::sift_rs_granule_encode;
use crate::host::f2_part::{sift_r3_dict_enc_build, sift_r3_part_write_rows, sift_rs_promo_strs};
use crate::host::types::CGranuleDesc as PartGranuleDesc;
use crate::{host::f2_part::sift_exc_reader_close, host::f2_part::sift_rs_granule_tids_head};
use crate::{
    host::f2_part::sift_r3_cfilt_compile, host::f2_part::sift_r3_dict_pred_prepare,
    host::f2_part::sift_r3_fsst_pred_prepare,
    host::f2_part::sift_r3_granule_filter_compressed_live,
    host::f2_part::sift_r3_granule_filter_compressed_live_ex,
};
use crate::{host::f2_part::sift_r3_cfstr_bits_live, host::f2_part::sift_r3_cfstr_bits_live_in};
use crate::{
    host::f2_part::sift_r3_chunk_dict, host::f2_part::sift_r3_chunk_exc_mask,
    host::f2_part::sift_r3_chunk_f8, host::f2_part::sift_r3_chunk_f8_sel,
    host::f2_part::sift_r3_chunk_nonnull_rows, host::f2_part::sift_r3_chunk_strs_own,
};
use crate::{host::f2_part::sift_r3_chunk_put, host::f2_part::sift_r3_put_cc_ints};
use crate::{
    host::f2_part::sift_r3_granule_array_layout_valid, host::f2_part::sift_r3_granule_decode_vec,
    host::f2_part::sift_r3_vec_cursor_decode, host::f2_part::sift_r3_vec_cursor_open,
};
use crate::{
    host::f2_part::sift_r3_lazy_granule_load, host::f2_part::sift_r3_lazy_granule_load_framed,
    host::f2_part::sift_r3_lazy_granule_open_batch, host::f2_part::sift_r3_lazy_granule_open_desc,
    host::f2_part::sift_r3_part_read_gdesc,
};
use crate::{
    host::f2_part::sift_rs_exc_reader_open, host::f2_part::sift_rs_granule_exc_payload_in,
    host::f2_part::sift_rs_granule_visit_wide,
};
use crate::{host::f2_part::sift_rs_fsst_chunk_open, host::f2_part::sift_rs_fsst_chunk_range};
use crate::{
    host::f2_part::sift_rs_granule_point_str, host::f2_part::sift_rs_granule_point_tag,
    host::f2_part::sift_rs_granule_str_codes_runs,
};
use crate::{host::types::CExcReader, host::types::CGranuleView};
use crate::{host::types::CGranuleDesc, host::types::CPartDesc};
use crate::{host::types::CSiftFfiFrame, sift_ffi_frame_pop, sift_ffi_frame_push};
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::handles::{
    SiftCfiltPred, SiftChunk, SiftChunkOpts, SiftColIn, SiftColPred, SiftDictEnc,
    SiftDictPredCache, SiftFfiFrame, SiftFsstChunk, SiftGranVecCursor, SiftGranuleView,
    SiftLazyGranule, SiftPart, SiftRows, SiftStrMemo, SiftVariantExcStream, SiftVec,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
sift_pg_base::pg_extern! {
    fn sift_gran_is_scoped() -> bool;
    fn sift_gran_raise(rel: *mut HostRel, frame: *mut SiftFfiFrame, st: SiftStatus, eb: *const SiftErrBuf) -> !;
}
#[inline]
pub unsafe fn gran_call<F: FnOnce(&mut SiftErrBuf) -> SiftStatus>(rel: *mut HostRel, f: F) {
    unsafe {
        let scoped = sift_gran_is_scoped();
        let mut frame = MaybeUninit::<CSiftFfiFrame>::uninit();
        let mut eb = SiftErrBuf::default();
        if !scoped {
            sift_ffi_frame_push(frame.as_mut_ptr(), rel);
        }
        let st = f(&mut eb);
        if !scoped {
            sift_ffi_frame_pop(frame.as_mut_ptr());
        }
        if st != SiftStatus::Ok {
            sift_gran_raise(
                rel,
                if scoped {
                    ptr::null_mut()
                } else {
                    frame.as_mut_ptr().cast()
                },
                st,
                &eb,
            );
        }
    }
}
#[inline]
pub unsafe fn gran_ret<T, F: FnOnce(*mut T, &mut SiftErrBuf) -> SiftStatus>(
    rel: *mut HostRel,
    init: T,
    f: F,
) -> T {
    let mut out = init;
    unsafe { gran_call(rel, |eb| f(&mut out, eb)) };
    out
}
#[inline]
pub(super) unsafe fn gran_result_out<T>(
    rel: *mut HostRel,
    mut out: T,
    f: impl FnOnce(&mut T) -> Result<(), sift_host::SiftError>,
) -> T {
    unsafe { gran_result(rel, || f(&mut out)) };
    out
}
pub unsafe extern "C" fn sift_granule_filter_compressed(
    v: *const SiftGranuleView,
    cp: *const SiftCfiltPred,
    om: *mut u64,
) -> c_int {
    unsafe { sift_granule_filter_compressed_live(v, cp, ptr::null(), om) }
}
pub unsafe extern "C" fn sift_granule_tids(v: *const CGranuleView, o: *mut u64) {
    unsafe {
        let nrows = i32::from((*(*v).hdr).nrows);
        sift_granule_tids_head(v, nrows, o);
    }
}
pub unsafe extern "C" fn sift_granule_exc_payload(
    v: *const CGranuleView,
    c: c_int,
    i: c_int,
    l: *mut u32,
) -> *const c_char {
    unsafe {
        let mut er = core::mem::zeroed::<CExcReader>();
        let p = gran_result_out(ptr::null_mut(), ptr::null(), |go| {
            sift_rs_granule_exc_payload_in(v, c, i, &mut er, l, go)
        });
        sift_exc_reader_close(&mut er);
        p
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_granule_visit_wide(
    v: *const CGranuleView,
    c0: c_int,
    c1: c_int,
    co: *const bool,
    r0: c_int,
    r1: c_int,
    vi: crate::host::types::CGranuleWideVisitFn,
    a: *mut c_void,
) -> bool {
    unsafe {
        gran_result_out(ptr::null_mut(), false, |go| {
            sift_rs_granule_visit_wide(v, c0, c1, co, r0, r1, vi, a, go)
        })
    }
}
pub unsafe fn sift_part_read_gdesc(
    r: *mut sift_abi::HostRel,
    p: *const c_void,
    g: u32,
) -> PartGranuleDesc {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), PartGranuleDesc::default(), |go| {
            sift_r3_part_read_gdesc(r.cast(), p.cast(), g, go)
        })
    }
}
pub unsafe extern "C" fn sift_lazy_granule_open_desc(
    r: *mut sift_abi::HostRel,
    p: *const SiftPart,
    g: u32,
    gd: *const PartGranuleDesc,
    lg: *mut SiftLazyGranule,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(r.cast(), || {
            sift_r3_lazy_granule_open_desc(r, p.cast(), g, gd, lg.cast())
        })
    };
}
pub unsafe extern "C" fn sift_lazy_granule_load(
    r: *mut sift_abi::HostRel,
    lg: *mut SiftLazyGranule,
    ch: *const c_int,
    n: c_int,
) -> u64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), 0, |go| {
            sift_r3_lazy_granule_load(r, lg.cast(), ch, n, go)
        })
    }
}
pub unsafe extern "C" fn sift_lazy_granule_load_framed(
    r: *mut sift_abi::HostRel,
    lg: *mut SiftLazyGranule,
    ch: *const c_int,
    n: c_int,
    rows: *const u16,
    nr: c_int,
    sd: *mut u64,
) -> u64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), 0, |go| {
            sift_r3_lazy_granule_load_framed(r, lg.cast(), ch, n, rows, nr, sd, go)
        })
    }
}
pub unsafe extern "C" fn sift_lazy_granule_open_batch(
    r: *mut sift_abi::HostRel,
    p: *const SiftPart,
    d: *const PartGranuleDesc,
    g: *const u32,
    n: c_int,
    b: *mut SiftLazyGranule,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(r.cast(), || {
            sift_r3_lazy_granule_open_batch(r, p.cast(), d, g, n, b.cast())
        })
    };
}
pub unsafe extern "C" fn sift_lazy_granule_open(
    r: *mut sift_abi::HostRel,
    p: *const SiftPart,
    g: u32,
    lg: *mut SiftLazyGranule,
) {
    let d = unsafe { sift_part_read_gdesc(r.cast(), p.cast(), g) };
    unsafe { sift_lazy_granule_open_desc(r, p, g, &d, lg) };
}
pub unsafe extern "C" fn sift_part_rows_in_memory(
    rel: *mut HostRel,
    part_id: u32,
    tier: c_int,
    rows: *const SiftRows,
    d: *mut CPartDesc,
) -> *mut SiftPart {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, ptr::null_mut(), |go| {
            sift_r3_part_write_rows(
                rel,
                part_id,
                0,
                0,
                tier,
                rows.cast(),
                core::ptr::from_mut(go).cast(),
                d,
            )
        })
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_24_tramps: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    sift_vec_cursor_open as *const (),
    sift_vec_cursor_decode as *const (),
    sift_granule_array_layout_valid as *const (),
    sift_granule_tids_head as *const (),
    sift_lazy_granule_open as *const (),
]);
macro_rules! gran_tramps {
    ($($(#[$m:meta])* $v:vis unsafe extern "C" fn $n:ident($($a:ident: $t:ty),* $(,)?) => result($rel:expr, $b:expr);)*) => {
        $($(#[$m])* $v unsafe extern "C" fn $n($($a: $t),*) { unsafe { gran_result($rel, || $b) } })*
    };
    ($($(#[$m:meta])* $v:vis unsafe extern "C" fn $n:ident($($a:ident: $t:ty),* $(,)?) -> $r:ty => result_out($rel:expr, $init:expr, |$o:ident| $b:expr);)*) => {
        $($(#[$m])* $v unsafe extern "C" fn $n($($a: $t),*) -> $r { unsafe { gran_result_out($rel, $init, |$o| $b) } })*
    };
    ($($(#[$m:meta])* $v:vis unsafe fn $n:ident($($a:ident: $t:ty),* $(,)?) => result($rel:expr, $b:expr);)*) => {
        $($(#[$m])* $v unsafe fn $n($($a: $t),*) { unsafe { gran_result($rel, || $b) } })*
    };
    ($($(#[$m:meta])* $v:vis unsafe fn $n:ident($($a:ident: $t:ty),* $(,)?) -> $r:ty => result_out($rel:expr, $init:expr, |$o:ident| $b:expr);)*) => {
        $($(#[$m])* $v unsafe fn $n($($a: $t),*) -> $r { unsafe { gran_result_out($rel, $init, |$o| $b) } })*
    };
    ($($(#[$m:meta])* $v:vis unsafe extern "C" fn $n:ident($($a:ident: $t:ty),* $(,)?) => call($rel:expr, |$eb:ident| $b:expr);)*) => {
        $($(#[$m])* $v unsafe extern "C" fn $n($($a: $t),*) { unsafe { gran_call($rel, |$eb| $b) } })*
    };
    ($($(#[$m:meta])* $v:vis unsafe extern "C" fn $n:ident($($a:ident: $t:ty),* $(,)?) -> $r:ty => ret($rel:expr, $init:expr, |$o:ident, $eb:ident| $b:expr);)*) => {
        $($(#[$m])* $v unsafe extern "C" fn $n($($a: $t),*) -> $r { unsafe { gran_ret($rel, $init, |$o, $eb| $b) } })*
    };
    ($($(#[$m:meta])* $v:vis unsafe fn $n:ident($($a:ident: $t:ty),* $(,)?) => call($rel:expr, |$eb:ident| $b:expr);)*) => {
        $($(#[$m])* $v unsafe fn $n($($a: $t),*) { unsafe { gran_call($rel, |$eb| $b) } })*
    };
    ($($(#[$m:meta])* $v:vis unsafe fn $n:ident($($a:ident: $t:ty),* $(,)?) -> $r:ty => ret($rel:expr, $init:expr, |$o:ident, $eb:ident| $b:expr);)*) => {
        $($(#[$m])* $v unsafe fn $n($($a: $t),*) -> $r { unsafe { gran_ret($rel, $init, |$o, $eb| $b) } })*
    };
}
pub(super) use gran_tramps;
gran_tramps! {
    #[inline] pub(super) unsafe fn gran_result(rel: *mut HostRel, f: impl FnOnce() -> Result<(), sift_host::SiftError>) => call(rel, |eb| crate::guard::run_ffi(eb, f));
}
gran_tramps! {
    pub unsafe fn sift_exc_reader_open(v: *const CGranuleView, c: c_int, er: *mut CExcReader) => result(ptr::null_mut(), sift_rs_exc_reader_open(v, c, er));
}
gran_tramps! {
    pub unsafe fn sift_fsst_pred_prepare(fsst: *const c_void, p: *const c_void) -> *mut c_void => ret(ptr::null_mut(), ptr::null_mut(), |go, eb| { let mut out = ptr::null_mut(); let st = sift_r3_fsst_pred_prepare(fsst, p.cast(), &mut out, eb); *go = out.cast(); st });
}
gran_tramps! {
    pub unsafe extern "C" fn sift_chunk_f8_sel(c: *const SiftChunk, idx: *const u32, m: c_int, o: *mut f64) => call(ptr::null_mut(), |eb| { sift_r3_chunk_f8_sel(c.cast(), idx, m, o, eb) });
    pub unsafe extern "C" fn sift_vec_cursor_open(v: *const SiftGranuleView, c: c_int, vt: c_int, cur: *mut SiftGranVecCursor) => call(ptr::null_mut(), |eb| { sift_r3_vec_cursor_open(v.cast(), c, vt, cur.cast(), eb) });
    pub unsafe extern "C" fn sift_vec_cursor_decode(cur: *mut SiftGranVecCursor, ro: u32, nr: u16, dst: *mut SiftVec, exc: *mut *const SiftVariantExcStream) => call(ptr::null_mut(), |eb| { sift_r3_vec_cursor_decode(cur.cast(), ro, nr, dst.cast(), exc.cast(), eb) });
    pub unsafe extern "C" fn sift_promo_strs(c: *const SiftChunk, k0: c_int, k1: c_int, p: *mut *const c_char, l: *mut u32) => call(ptr::null_mut(), |eb| { sift_rs_promo_strs(c.cast(), k0, k1, p, l, eb) });
}
gran_tramps! {
    pub unsafe extern "C" fn sift_chunk_f8(c: *const SiftChunk, k0: c_int, k1: c_int, o: *mut f64) => result(ptr::null_mut(), sift_r3_chunk_f8(c.cast(), k0, k1, o));
    pub unsafe extern "C" fn sift_chunk_dict(c: *const SiftChunk, d: *mut sift_pg_base::abi::SiftGranuleDict, co: *mut *const c_char, cl: *mut u32) => result(ptr::null_mut(), { sift_r3_chunk_dict(c.cast(), d.cast(), co, cl) });
    pub unsafe extern "C" fn sift_chunk_strs(c: *const SiftChunk, k0: c_int, k1: c_int, p: *mut *const c_char, l: *mut u32) => result(ptr::null_mut(), { sift_r3_chunk_strs_own(c.cast(), k0, k1, p, l, ptr::null_mut()) });
    pub unsafe extern "C" fn sift_chunk_put(b: *mut sift_abi::ffi::CStringInfoData, c: *const SiftColIn, n: c_int, r: *mut sift_pg_base::abi::SiftChunkRef, o: *const SiftChunkOpts) => result(ptr::null_mut(), { sift_r3_chunk_put(b.cast(), c.cast(), n, r.cast(), o.cast()) });
    pub unsafe extern "C" fn sift_granule_decode_vec(v: *const SiftGranuleView, c: c_int, ro: u16, nr: u16, dst: *mut SiftVec, exc: *mut *const SiftVariantExcStream) => result(ptr::null_mut(), { sift_r3_granule_decode_vec(v.cast(), c, ro, nr, dst.cast(), exc.cast()) });
    pub unsafe extern "C" fn sift_fsst_chunk_range(c: *const SiftChunk, k0: c_int, k1: c_int, o: *mut *const c_char, l: *mut u32, own: *mut *mut c_void) => result(ptr::null_mut(), { sift_rs_fsst_chunk_range(c.cast(), k0, k1, o, l, own) });
    pub unsafe extern "C" fn sift_granule_tids_head(v: *const CGranuleView, w: c_int, o: *mut u64) => result(ptr::null_mut(), sift_rs_granule_tids_head(v, w, o));
}
gran_tramps! {
    pub unsafe extern "C" fn sift_chunk_nonnull_rows(r: *const sift_pg_base::abi::SiftChunkRef, p: *const c_char, l: u32, nr: c_int, o: *mut u16, cap: u16) -> u16 => result_out(ptr::null_mut(), 0, |go| { sift_r3_chunk_nonnull_rows(r.cast(), p, l, nr, o, cap, go) });
    pub unsafe extern "C" fn sift_granule_array_layout_valid(v: *const SiftGranuleView, c: c_int, o: *mut sift_abi::ffi::CSiftArrayLayout, dv: *mut u64) -> bool => result_out(ptr::null_mut(), false, |go| { sift_r3_granule_array_layout_valid(v.cast(), c, o.cast(), dv, go) });
    pub unsafe extern "C" fn sift_granule_point_str(v: *const SiftGranuleView, c: c_int, r: u16, p: *mut *const c_char, l: *mut u32) -> bool => result_out(ptr::null_mut(), false, |go| { sift_rs_granule_point_str(v.cast(), c, r, p, l, go) });
    pub unsafe extern "C" fn sift_granule_point_tag(v: *const SiftGranuleView, c: c_int, r: u16) -> u8 => result_out(ptr::null_mut(), 0, |go| { sift_rs_granule_point_tag(v.cast(), c, r, go) });
}
gran_tramps! {
    pub unsafe extern "C" fn sift_chunk_exc_mask(c: *const SiftChunk) -> *const u64 => ret(ptr::null_mut(), ptr::null(), |go, eb| { sift_r3_chunk_exc_mask(c.cast(), go, eb) });
    pub unsafe extern "C" fn sift_put_cc_ints(s: *mut sift_abi::ffi::CStringInfoData, v: *const i64, n: c_int, opt: *const SiftChunkOpts) -> c_int => ret(ptr::null_mut(), 0, |go, eb| { sift_r3_put_cc_ints(s.cast(), v, n, opt.cast(), go, eb) });
    pub unsafe extern "C" fn sift_dict_enc_build(c: *const SiftColIn, n: c_int) -> *mut SiftDictEnc => ret(ptr::null_mut(), ptr::null_mut(), |go, eb| { let mut p = ptr::null_mut(); let st = crate::guard::run_ffi(eb, || sift_r3_dict_enc_build(c.cast(), n, &mut p)); *go = p.cast(); st });
    pub unsafe extern "C" fn sift_cfstr_bits_live_in(m: *mut SiftStrMemo, cp: *const SiftCfiltPred, c: *const SiftChunk, dl: *const u64, ln: u32, d: *mut u64) -> bool => ret(ptr::null_mut(), false, |go, eb| { sift_r3_cfstr_bits_live_in(m.cast(), cp.cast(), c.cast(), dl, ln, d, go, eb) });
    pub unsafe extern "C" fn sift_cfstr_bits_live(cp: *const SiftCfiltPred, c: *const SiftChunk, dl: *const u64, ln: u32, d: *mut u64) -> bool => ret(ptr::null_mut(), false, |go, eb| { sift_r3_cfstr_bits_live(cp.cast(), c.cast(), dl, ln, d, go, eb) });
    pub unsafe extern "C" fn sift_dict_pred_prepare(p: *const SiftColPred, n: u32, off: *const u32, b: *const c_char) -> *mut SiftDictPredCache => ret(ptr::null_mut(), ptr::null_mut(), |go, eb| { let mut out = ptr::null_mut(); let st = sift_r3_dict_pred_prepare(p.cast(), n, off, b, &mut out, eb); *go = out.cast(); st });
    pub unsafe extern "C" fn sift_cfilt_compile(cp: *mut SiftCfiltPred, def: *const sift_abi::ffi::CSiftColDef, p: *const SiftColPred) -> bool => ret(ptr::null_mut(), false, |go, eb| { sift_r3_cfilt_compile(cp.cast(), def.cast(), p.cast(), go, eb) });
    pub unsafe extern "C" fn sift_granule_filter_compressed_live(v: *const SiftGranuleView, cp: *const SiftCfiltPred, l: *const u64, om: *mut u64) -> c_int => ret(ptr::null_mut(), 0, |go, eb| { sift_r3_granule_filter_compressed_live(v.cast(), cp.cast(), l, om, go, eb) });
    pub unsafe extern "C" fn sift_granule_str_codes_runs(v: *const SiftGranuleView, c: c_int, runs: *const [u32; 2], nr: c_int, co: *mut u32, va: *mut u64, d: *mut sift_pg_base::abi::SiftGranuleDict) -> bool => ret(ptr::null_mut(), false, |go, eb| { sift_rs_granule_str_codes_runs(v.cast(), c, runs, nr, co, va, d.cast(), go, eb) });
    pub unsafe extern "C" fn sift_granule_encode(o: *mut c_void, in_: *const c_void) -> CGranuleDesc => ret(ptr::null_mut(), CGranuleDesc::default(), |go, eb| { sift_rs_granule_encode(o.cast(), in_.cast(), go, eb) });
    pub unsafe extern "C" fn sift_fsst_chunk_open(c: *const SiftChunk, f: *mut SiftFsstChunk) -> bool => ret(ptr::null_mut(), false, |go, eb| { sift_rs_fsst_chunk_open(c.cast(), f.cast(), go, eb) });
    pub unsafe extern "C" fn sift_granule_filter_compressed_live_ex(v: *const SiftGranuleView, cp: *const SiftCfiltPred, l: *const u64, om: *mut u64, rm: *mut u64, hr: *mut bool) -> c_int => ret(ptr::null_mut(), 0, |go, eb| { sift_r3_granule_filter_compressed_live_ex(v.cast(), cp.cast(), l, om, rm, hr, go, eb) });
}
