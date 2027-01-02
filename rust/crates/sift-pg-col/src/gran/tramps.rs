use crate::host::f2_part::sift_rs_granule_encode;
use crate::host::f2_part::{sift_r3_dict_enc_build, sift_rs_promo_strs};
use crate::host::types::CGranuleDesc as PartGranuleDesc;
use crate::host::types::CGranuleDesc;
use crate::host::types::CSiftFfiFrame;
use crate::{host::f2_part::sift_exc_reader_close, host::f2_part::sift_rs_granule_tids_head};
use crate::{
    host::f2_part::sift_r3_cfilt_compile, host::f2_part::sift_r3_dict_pred_prepare,
    host::f2_part::sift_r3_granule_filter_compressed_live,
};
use crate::{host::f2_part::sift_r3_cfstr_bits_live, host::f2_part::sift_r3_cfstr_bits_live_in};
use crate::{
    host::f2_part::sift_r3_chunk_dict, host::f2_part::sift_r3_chunk_exc_mask, host::f2_part::sift_r3_chunk_f8,
    host::f2_part::sift_r3_chunk_f8_sel, host::f2_part::sift_r3_chunk_nonnull_rows,
    host::f2_part::sift_r3_chunk_strs_own,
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
use crate::{host::f2_part::sift_rs_fsst_chunk_open, host::f2_part::sift_rs_fsst_chunk_range};
use crate::{host::f2_part::sift_rs_granule_exc_payload_in, host::f2_part::sift_rs_granule_visit_wide};
use crate::{
    host::f2_part::sift_rs_granule_point_str, host::f2_part::sift_rs_granule_point_tag,
    host::f2_part::sift_rs_granule_str_codes_runs,
};
use crate::{host::types::CExcReader, host::types::CGranuleView};
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::handles::{
    SiftCfiltPred, SiftChunk, SiftChunkOpts, SiftColIn, SiftColPred, SiftDictEnc, SiftDictPredCache, SiftFfiFrame,
    SiftFsstChunk, SiftGranVecCursor, SiftGranuleView, SiftLazyGranule, SiftPart, SiftStrMemo, SiftVariantExcStream,
    SiftVec,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
sift_pg_base::pg_extern! {
    fn sift_gran_is_scoped() -> bool;
    fn sift_gran_raise(rel: *mut HostRel, frame: *mut SiftFfiFrame, st: SiftStatus, eb: *const SiftErrBuf) -> !;
}
#[inline]
pub fn gran_call<F: FnOnce(&mut SiftErrBuf) -> SiftStatus>(rel: Option<&HostRel>, f: F) {
    unsafe {
        let rel = rel.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut());
        let scoped = sift_gran_is_scoped();
        let mut frame = MaybeUninit::<CSiftFfiFrame>::uninit();
        let mut eb = SiftErrBuf::default();
        let st = if scoped {
            f(&mut eb)
        } else {
            sift_pg_base::guard::framed(frame.as_mut_ptr().cast(), rel, || f(&mut eb))
        };
        if st != SiftStatus::Ok {
            sift_gran_raise(rel, if scoped { ptr::null_mut() } else { frame.as_mut_ptr().cast() }, st, &eb);
        }
    }
}
#[inline]
pub fn gran_ret<T, F: FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus>(rel: Option<&HostRel>, init: T, f: F) -> T {
    let mut out = init;
    gran_call(rel, |eb| f(&mut out, eb));
    out
}
#[inline]
pub fn gran_result_out<T>(
    rel: Option<&HostRel>,
    mut out: T,
    f: impl FnOnce(&mut T) -> Result<(), sift_host::SiftError>,
) -> T {
    gran_result(rel, || f(&mut out));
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
        let mut er = CExcReader::default();
        let p = gran_result_out(None, ptr::null(), |go| {
            let pay = sift_rs_granule_exc_payload_in(&*v, c, i, &mut er)?.unwrap_or_default();
            *l = pay.len() as u32;
            if !pay.is_empty() {
                *go = pay.as_ptr().cast();
            }
            Ok(())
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
    gran_result_out(None, false, |go| sift_rs_granule_visit_wide(v, c0, c1, co, r0, r1, vi, a, go))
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
            sift_r3_lazy_granule_open_desc(
                crate::host::types::PartReader::borrow(&*r, p.cast())?,
                g,
                &*gd.cast(),
                &mut *lg.cast(),
            )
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
            let chunks = sift_pg_base::view::slice_i32(ch, n);
            let rel = sift_pg_base::view::require_ref(r, "relation")?;
            *go = sift_r3_lazy_granule_load(rel, &mut *lg.cast(), chunks)?;
            Ok(())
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
            let input = crate::host::types::GranuleReader::borrow(&*r, p.cast(), d.cast())?;
            let granules = sift_pg_base::view::slice_i32(g, n);
            let batch = sift_pg_base::view::counted_mut(b.cast(), n);
            sift_r3_lazy_granule_open_batch(input.reader, input.dir, granules, batch)
        })
    };
}
pub extern "C" fn sift_lazy_granule_open(
    r: Option<&sift_abi::HostRel>,
    p: Option<&SiftPart>,
    g: u32,
    lg: Option<&mut SiftLazyGranule>,
) {
    let (Some(r), Some(p), Some(lg)) = (r, p, lg) else { return };
    unsafe {
        sift_pg_base::pg::frame::pg_result(r.as_ptr(), || {
            let reader = crate::host::types::PartReader::borrow(r, ptr::from_ref(p).cast())?;
            let d = sift_r3_part_read_gdesc(reader.rel, reader.part, g)?;
            sift_r3_lazy_granule_open_desc(reader, g, &d, &mut *ptr::from_mut(lg).cast())
        });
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
    (@body safe_result($rel:expr, $b:expr)) => { gran_result($rel, || $b) };
    (@body safe_result_out($rel:expr, $init:expr, |$o:ident| $b:expr)) => { gran_result_out($rel, $init, |$o| $b) };
    (@body safe_ret($rel:expr, $init:expr, |$o:ident, $eb:ident| $b:expr)) => { gran_ret($rel, $init, |$o, $eb| $b) };
    (@body result($rel:expr, $b:expr)) => { unsafe { gran_result($rel, || $b) } };
    (@body result_out($rel:expr, $init:expr, |$o:ident| $b:expr)) => { unsafe { gran_result_out($rel, $init, |$o| $b) } };
    (@body ret($rel:expr, $init:expr, |$o:ident, $eb:ident| $b:expr)) => { unsafe { gran_ret($rel, $init, |$o, $eb| $b) } };
    ($($(#[$m:meta])* $v:vis extern "C" fn $n:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? => $k:ident $body:tt;)*) => {
        $($(#[$m])* $v extern "C" fn $n($($a: $t),*) $(-> $r)? { gran_tramps!(@body $k $body) })*
    };
    ($($(#[$m:meta])* $v:vis unsafe extern "C" fn $n:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? => $k:ident $body:tt;)*) => {
        $($(#[$m])* $v unsafe extern "C" fn $n($($a: $t),*) $(-> $r)? { gran_tramps!(@body $k $body) })*
    };
}
pub(super) use gran_tramps;
#[inline]
pub fn gran_result(rel: Option<&HostRel>, f: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    gran_call(rel, |eb| unsafe { crate::guard::run_ffi(eb, f) })
}
gran_tramps! {
    pub unsafe extern "C" fn sift_chunk_f8_sel(c: *const SiftChunk, idx: *const u32, m: c_int, o: *mut f64) => result(None, sift_r3_chunk_f8_sel(&*c.cast(), sift_pg_base::view::slice_i32(idx, m), sift_pg_base::view::counted_mut(o, m)));
    pub unsafe extern "C" fn sift_vec_cursor_open(v: *const SiftGranuleView, c: c_int, vt: c_int, cur: *mut SiftGranVecCursor) => result(None, sift_r3_vec_cursor_open(&*v.cast(), c, vt, &mut *cur.cast()));
    pub unsafe extern "C" fn sift_chunk_f8(c: *const SiftChunk, k0: c_int, k1: c_int, o: *mut f64) => result(None, sift_r3_chunk_f8(&*c.cast(), k0, k1, sift_pg_base::view::counted_mut(o, k1 - k0)));
    pub unsafe extern "C" fn sift_chunk_strs(c: *const SiftChunk, k0: c_int, k1: c_int, p: *mut *const c_char, l: *mut u32) => result(None, { let n = k1 - k0; sift_r3_chunk_strs_own(&*c.cast(), k0, k1, sift_pg_base::view::counted_mut(p.cast(), n), sift_pg_base::view::counted_mut(l.cast(), n), None) });
    pub unsafe extern "C" fn sift_fsst_chunk_range(c: *const SiftChunk, k0: c_int, k1: c_int, o: *mut *const c_char, l: *mut u32, own: *mut *mut c_void) => result(None, { let n = k1 - k0; let bytes = sift_rs_fsst_chunk_range(&*c.cast(), k0, k1, sift_pg_base::view::counted_mut(o.cast(), n), sift_pg_base::view::counted_mut(l.cast(), n))?; if !own.is_null() && !bytes.is_null() { *own = bytes.cast(); } Ok(()) });
    pub unsafe extern "C" fn sift_granule_tids_head(v: *const CGranuleView, w: c_int, o: *mut u64) => result(None, sift_rs_granule_tids_head(&*v, sift_pg_base::view::counted_mut(o, w)));
    pub unsafe extern "C" fn sift_promo_strs(c: *const SiftChunk, k0: c_int, k1: c_int, p: *mut *const c_char, l: *mut u32) => result(None, { let n = k1 - k0; sift_rs_promo_strs(&*c.cast(), k0, k1, sift_pg_base::view::counted_mut(p.cast(), n), sift_pg_base::view::counted_mut(l.cast(), n)) });
}
gran_tramps! {
    pub extern "C" fn sift_chunk_put(
        b: &mut sift_pg_core::abi::CStringInfoData,
        c: &crate::host::types::CColIn,
        n: c_int,
        r: &mut sift_pg_core::abi::SiftChunkRef,
        o: &crate::host::types::CChunkOpts,
    ) => result(None, sift_r3_chunk_put(b, c, n, r, o));
    pub extern "C" fn sift_vec_cursor_decode(cur: Option<&mut SiftGranVecCursor>, ro: u32, nr: u16, dst: Option<&mut SiftVec>, exc: Option<&mut *const SiftVariantExcStream>) => result(None, { if let (Some(cur), Some(dst)) = (cur, dst) { let stream = sift_r3_vec_cursor_decode(&mut *ptr::from_mut(cur).cast(), ro, nr, &mut *ptr::from_mut(dst).cast(), exc.is_some())?; if let Some(exc) = exc { *exc = stream.cast(); } } Ok(()) });
    pub extern "C" fn sift_chunk_dict(c: Option<&SiftChunk>, d: Option<&mut sift_pg_base::abi::SiftGranuleDict>, co: Option<&mut *const c_char>, cl: Option<&mut u32>) => result(None, { if let (Some(c), Some(d), Some(co), Some(cl)) = (c, d, co, cl) { let found = sift_r3_chunk_dict(&*ptr::from_ref(c).cast(), &mut *ptr::from_mut(d).cast())?; (*co, *cl) = (found.as_ptr().cast(), found.len() as u32); } Ok(()) });
    pub extern "C" fn sift_granule_decode_vec(v: Option<&SiftGranuleView>, c: c_int, ro: u16, nr: u16, dst: Option<&mut SiftVec>, exc: Option<&mut *const SiftVariantExcStream>) => result(None, { if let (Some(v), Some(dst)) = (v, dst) { let stream = sift_r3_granule_decode_vec(&*ptr::from_ref(v).cast(), c, ro, nr, &mut *ptr::from_mut(dst).cast(), exc.is_some())?; if let Some(exc) = exc { *exc = stream.cast(); } } Ok(()) });
}
gran_tramps! {
    pub extern "C" fn sift_granule_point_tag(v: Option<&CGranuleView>, c: c_int, r: u16) -> u8 => safe_result_out(None, 0, |go| { if let Some(v) = v { sift_rs_granule_point_tag(v, c, r, go)?; } Ok(()) });
}
gran_tramps! {
    pub extern "C" fn sift_fsst_chunk_open(c: Option<&SiftChunk>, f: Option<&mut SiftFsstChunk>) -> bool => result_out(None, false, |go| { if let (Some(c), Some(f)) = (c, f) { *go = sift_rs_fsst_chunk_open(&*ptr::from_ref(c).cast(), &mut *ptr::from_mut(f).cast())?; } Ok(()) });
    pub extern "C" fn sift_granule_point_str(v: Option<&SiftGranuleView>, c: c_int, r: u16, p: Option<&mut *const c_char>, l: Option<&mut u32>) -> bool => result_out(None, false, |go| { if let (Some(v), Some(p), Some(l)) = (v, p, l) { if let Some(cell) = sift_rs_granule_point_str(&*ptr::from_ref(v).cast(), c, r)? { (*p, *l) = (cell.p, cell.len); *go = true; } } Ok(()) });
    pub extern "C" fn sift_chunk_exc_mask(c: Option<&SiftChunk>) -> *const u64 => result_out(None, ptr::null(), |go| { if let Some(c) = c { *go = sift_r3_chunk_exc_mask(&*ptr::from_ref(c).cast())?; } Ok(()) });
    pub extern "C" fn sift_dict_enc_build(c: Option<&SiftColIn>, n: c_int) -> *mut SiftDictEnc => result_out(None, ptr::null_mut(), |go| { if let Some(c) = c { *go = sift_r3_dict_enc_build(&*ptr::from_ref(c).cast(), n)?.cast(); } Ok(()) });
}
gran_tramps! {
    pub unsafe extern "C" fn sift_chunk_nonnull_rows(r: *const sift_pg_base::abi::SiftChunkRef, p: *const c_char, l: u32, nr: c_int, o: *mut u16, cap: u16) -> u16 => result_out(None, 0, |go| { *go = sift_r3_chunk_nonnull_rows(&*r.cast(), sift_pg_base::guard::opt_slice(p.cast(), l as usize), nr, sift_pg_base::guard::opt_slice_mut(o, cap as usize))?; Ok(()) });
    pub unsafe extern "C" fn sift_granule_array_layout_valid(v: *const SiftGranuleView, c: c_int, o: *mut sift_abi::ffi::CSiftArrayLayout, dv: *mut u64) -> bool => result_out(None, false, |go| { let view=&*v.cast::<crate::host::types::CGranuleView>();let mask=(!dv.is_null()).then(||sift_pg_base::view::counted_mut(dv,usize::from((*view.hdr).nrows).div_ceil(64)));*go=sift_r3_granule_array_layout_valid(view,c,&mut *o.cast(),mask)?;Ok(()) });
    pub unsafe extern "C" fn sift_dict_pred_prepare(p: *const SiftColPred, n: u32, off: *const u32, b: *const c_char) -> *mut SiftDictPredCache => result_out(None, ptr::null_mut(), |go| { *go = sift_r3_dict_pred_prepare(&*p.cast(), crate::host::types::part::StrDict::borrow(n, off, b)).map(|cache| cache.cast())?; Ok(()) });
    pub unsafe extern "C" fn sift_cfilt_compile(cp: *mut SiftCfiltPred, def: *const sift_abi::ffi::CSiftColDef, p: *const SiftColPred) -> bool => result_out(None, false, |go| { *go = sift_r3_cfilt_compile(&mut *cp.cast(), &*def.cast(), &*p.cast())?; Ok(()) });
    pub unsafe extern "C" fn sift_put_cc_ints(s: *mut sift_abi::ffi::CStringInfoData, v: *const i64, n: c_int, opt: *const SiftChunkOpts) -> c_int => result_out(None, 0, |go| { *go = sift_r3_put_cc_ints(&mut *s.cast(), sift_pg_base::view::slice_i32(v, n), &*opt.cast())?; Ok(()) });
}
gran_tramps! {
    pub extern "C" fn sift_granule_encode(o: Option<&mut sift_abi::ffi::CStringInfoData>, in_: Option<&crate::host::types::CGranuleIn>) -> CGranuleDesc => safe_result_out(None, CGranuleDesc::default(), |go| { if let (Some(o), Some(in_)) = (o, in_) { *go = sift_rs_granule_encode(o, in_)?; } Ok(()) });
}
gran_tramps! {
    pub unsafe extern "C" fn sift_cfstr_bits_live_in(m: *mut SiftStrMemo, cp: *const SiftCfiltPred, c: *const SiftChunk, dl: *const u64, ln: u32, d: *mut u64) -> bool => safe_ret(None, false, |go, eb| { sift_r3_cfstr_bits_live_in(m.cast(), cp.cast(), c.cast(), dl, ln, d, go, eb) });
    pub unsafe extern "C" fn sift_granule_filter_compressed_live(v: *const SiftGranuleView, cp: *const SiftCfiltPred, l: *const u64, om: *mut u64) -> c_int => safe_ret(None, 0, |go, eb| { sift_r3_granule_filter_compressed_live(v.cast(), cp.cast(), l, om, go, eb) });
}
gran_tramps! {
    pub unsafe extern "C" fn sift_cfstr_bits_live(cp: *const SiftCfiltPred, c: *const SiftChunk, dl: *const u64, ln: u32, d: *mut u64) -> bool => ret(None, false, |go, eb| { sift_r3_cfstr_bits_live(cp.cast(), c.cast(), dl, ln, d, go, eb) });
}
pub fn sift_granule_str_codes_runs(
    v: &CGranuleView,
    col: c_int,
    runs: &[[u32; 2]],
    codes: &mut [u32],
    valid: &mut [u64],
    dict: &mut sift_pg_core::abi::SiftGranuleDict,
) -> bool {
    gran_ret(None, false, |out, eb| {
        sift_rs_granule_str_codes_runs(
            v,
            col,
            runs.as_ptr(),
            runs.len() as c_int,
            codes.as_mut_ptr(),
            valid.as_mut_ptr(),
            dict,
            out,
            eb,
        )
    })
}
