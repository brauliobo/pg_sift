use crate::host::f2_part::sift_r3_part_write_rows;
use crate::host::f2_part::{sift_r3_cfstr_memo_strs_in, sift_r3_part_read_tids, sift_rs_promo_literal};
use crate::host::types::CGranuleView;
use crate::host::types::{CSiftPart, part::CPartDicts};
use crate::{
    gran::tramps::sift_granule_array_layout_valid,
    gran::tramps::{gran_result, gran_result_out, gran_ret},
};
use crate::{
    host::f2_part::sift_r3_array_layout_from_lengths, host::f2_part::sift_r3_vec_cursor_key_present,
    host::f2_part::sift_r3_vec_cursor_open_key_present,
};
use crate::{
    host::f2_part::sift_r3_chunk_open, host::f2_part::sift_r3_chunk_validity_len,
    host::f2_part::sift_r3_granule_nonnull_rows,
};
use crate::{
    host::f2_part::sift_r3_part_codec_dicts, host::f2_part::sift_r3_part_dict_load, host::f2_part::sift_r3_part_dicts,
    host::f2_part::sift_r3_part_dicts_verify, host::f2_part::sift_r3_part_granule_dir,
    host::f2_part::sift_r3_part_read_granule_cols, host::f2_part::sift_r3_part_read_granule_into,
    host::f2_part::sift_r3_part_read_nonnull_rows, host::f2_part::sift_r3_part_read_tstride,
    host::f2_part::sift_r3_part_read_vers,
};
use crate::{
    host::f2_part::sift_rs_granule_chunk_len, host::f2_part::sift_rs_granule_exc_payload_in,
    host::f2_part::sift_rs_granule_strs_range, host::f2_part::sift_rs_granule_tags,
};
use crate::{
    host::f2_part::sift_rs_granule_dict_code, host::f2_part::sift_rs_granule_point_str_codes,
    host::f2_part::sift_rs_granule_point_strs, host::f2_part::sift_rs_granule_str_codes_cap,
};
use crate::{host::f2_part::sift_rs_granule_encode_buf, host::f2_part::sift_rs_range_zone_read};
use crate::{
    host::f2_part::sift_rs_granule_f8, host::f2_part::sift_rs_granule_ints, host::f2_part::sift_rs_granule_open,
    host::f2_part::sift_rs_granule_open_part, host::f2_part::sift_rs_granule_point_f8,
    host::f2_part::sift_rs_granule_point_ints,
};
use crate::{host::types::CGranuleDesc, host::types::CPartDesc};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::handles::{
    SiftChunk, SiftGranVecCursor, SiftGranuleIn, SiftGranuleView, SiftPart, SiftPartBuf, SiftPartDict, SiftRangeZone,
    SiftRows, SiftStrMemo,
};
pub unsafe extern "C" fn sift_granule_array_layout(
    v: *const SiftGranuleView,
    c: c_int,
    o: *mut sift_abi::ffi::CSiftArrayLayout,
) -> bool {
    unsafe { sift_granule_array_layout_valid(v, c, o, ptr::null_mut()) }
}
pub unsafe extern "C" fn sift_granule_str_codes(
    v: *const crate::host::types::CGranuleView,
    c: c_int,
    co: *mut u32,
    nl: *mut bool,
    d: *mut sift_pg_base::abi::SiftGranuleDict,
) -> bool {
    unsafe { gran_result_out(None, false, |out| sift_rs_granule_str_codes_cap(v, c, co, 0, nl, d.cast(), out)) }
}
pub unsafe extern "C" fn sift_granule_encode_buf(o: *mut SiftPartBuf, inp: *const SiftGranuleIn) -> CGranuleDesc {
    unsafe {
        let init = CGranuleDesc::default();
        gran_result_out(None, init, |go| {
            *go = sift_rs_granule_encode_buf(&mut *o.cast(), &*inp.cast())?;
            Ok(())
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
        let init = <CGranuleView as sift_pg_base::zero::FromZeros>::new_zeroed();
        gran_result_out(rel.as_ref(), init, |go| {
            *go = sift_rs_granule_open(
                sift_pg_base::guard::opt_slice(rec.cast(), l as usize),
                d.cast::<CGranuleDesc>().as_ref(),
            )?;
            Ok(())
        })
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
        let init = <CGranuleView as sift_pg_base::zero::FromZeros>::new_zeroed();
        gran_result_out(rel.as_ref(), init, |go| {
            *go = sift_rs_granule_open_part(
                crate::host::types::PartReader::borrow(&*rel, p.cast())?,
                sift_pg_base::guard::opt_slice(rec.cast(), l as usize),
                d.cast::<CGranuleDesc>().as_ref(),
            )?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_promo_literal(zf: u32, s: *const c_char, l: u32, v: *mut i64) -> bool {
    unsafe { sift_rs_promo_literal(zf, s, l, v) }
}
pub unsafe fn sift_part_dicts<'a>(r: &sift_abi::HostRel, p: &'a CSiftPart) -> Option<&'a CPartDicts> {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.as_ptr(), ptr::null(), |o| {
            *o = sift_r3_part_dicts(r, crate::host::types::OpenPart::borrow(p)?)?;
            Ok(())
        })
        .as_ref()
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
        sift_pg_base::pg::frame::pg_result_out(r.cast(), ptr::null(), |o| {
            let dict = sift_r3_part_dict_load(crate::host::types::PartReader::borrow(&*r, p.cast())?, c, k as u16)?;
            *o = dict.map_or(ptr::null(), ptr::from_ref).cast();
            Ok(())
        })
    }
}
pub unsafe fn sift_part_codec_dicts<'a>(r: &sift_abi::HostRel, p: &'a CSiftPart) -> Option<&'a CPartDicts> {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.as_ptr(), ptr::null(), |o| {
            *o = sift_r3_part_codec_dicts(r, crate::host::types::OpenPart::borrow(p)?)?;
            Ok(())
        })
        .as_ref()
    }
}
pub unsafe extern "C" fn sift_part_granule_dir(
    r: *mut sift_abi::HostRel,
    p: *const crate::host::types::CSiftPart,
) -> *mut sift_abi::ffi::CSiftGranuleDesc {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(r.cast(), ptr::null_mut(), |o| {
            *o = sift_r3_part_granule_dir(crate::host::types::PartReader::borrow(&*r, p.cast())?)?.into_raw().cast();
            Ok(())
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
            let reader = crate::host::types::PartReader::borrow(&*r, p.cast())?;
            let want = (!w.is_null()).then(|| {
                sift_pg_base::guard::opt_slice(w, usize::from((*p.cast::<crate::host::types::CSiftPart>()).hdr().ncols))
            });
            let d: &crate::host::types::CGranuleDesc = &*d.cast();
            let rec = sift_pg_base::guard::opt_slice_mut(rec.cast(), d.data_len as usize);
            sift_r3_part_read_granule_into(reader, g, want, d, rec)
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
            let reader = crate::host::types::PartReader::borrow(&*r, p.cast())?;
            let want = (!w.is_null()).then(|| {
                sift_pg_base::guard::opt_slice(w, usize::from((*p.cast::<crate::host::types::CSiftPart>()).hdr().ncols))
            });
            let (desc, rec) = sift_r3_part_read_granule_cols(reader, g, want)?;
            *d.cast() = desc;
            *o = rec.into_raw().cast();
            Ok(())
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
            let ng = (*p.cast::<crate::host::types::CSiftPart>()).hdr().ngranules as usize;
            let dir = sift_pg_base::guard::opt_slice(d.cast(), ng);
            let rows = sift_r3_part_read_vers(crate::host::types::PartReader::borrow(&*r, p.cast())?, dir, g)?;
            *o = rows.map_or(ptr::null_mut(), |rows| rows.into_raw().cast());
            Ok(())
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
            if let Some(strides) = sift_r3_part_read_tstride(crate::host::types::PartReader::borrow(&*r, p.cast())?, g)?
            {
                *n = strides.len() as c_int;
                *o = strides.into_raw().cast();
            }
            Ok(())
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
        sift_pg_base::pg::frame::pg_result_out(r, ptr::null_mut(), |out| {
            let input = crate::host::types::GranuleReader::borrow(&*r, p.cast(), d.cast())?;
            *out = sift_r3_part_read_tids(input, g)?.into_raw().cast();
            Ok(())
        })
    }
}
pub unsafe fn sift_part_dicts_verify(r: &sift_abi::HostRel, p: &CSiftPart) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(r.as_ptr(), || {
            sift_r3_part_dicts_verify(r, crate::host::types::OpenPart::borrow(p)?)
        })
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
            let rows = sift_pg_base::guard::opt_slice_mut(o, usize::from(cap));
            *out = sift_r3_part_read_nonnull_rows(
                crate::host::types::PartReader::borrow(&*r, p.cast())?,
                &*gd.cast(),
                c,
                rows,
            )?;
            Ok(())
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
        let init = <CPartDesc as sift_pg_base::zero::FromZeros>::new_zeroed();
        sift_pg_base::pg::frame::pg_result_out(rel, init, |o| {
            *o = sift_r3_part_write_rows(&*rel, part_id, part_gen, level, tier, &*rows)?;
            Ok(())
        })
    }
}
use crate::gran::tramps::gran_tramps;
pub unsafe fn sift_granule_strs_range(
    v: &CGranuleView,
    col: c_int,
    out: &mut [core::mem::MaybeUninit<sift_pg_core::abi::CSiftStrCell>],
) {
    unsafe {
        gran_result(None, || {
            sift_rs_granule_strs_range(
                v,
                col,
                0,
                out.len() as c_int,
                false,
                sift_pg_base::guard::opt_slice_mut(out.as_mut_ptr().cast(), out.len()),
            )
        })
    }
}
pub unsafe fn sift_granule_exc_payload_in<'a>(
    v: &'a CGranuleView,
    col: c_int,
    row: c_int,
    reader: &mut crate::host::types::CExcReader,
) -> Option<&'a [u8]> {
    unsafe {
        let mut len = 0;
        let data = gran_result_out(None, ptr::null(), |out| {
            sift_rs_granule_exc_payload_in(v, col, row, reader, &mut len, out)
        });
        (!data.is_null()).then(|| sift_pg_base::guard::opt_slice(data.cast(), len as usize))
    }
}
gran_tramps! {
    pub unsafe extern "C" fn sift_array_layout_from_lengths(l: *const i64, nl: *const bool, n: u32, o: *mut sift_abi::ffi::CSiftArrayLayout) => result(None, sift_r3_array_layout_from_lengths(sift_pg_base::guard::opt_slice(l, n as usize), sift_pg_base::guard::opt_slice(nl, n as usize), &mut *o.cast()));
    pub unsafe extern "C" fn sift_vec_cursor_open_key_present(v: *const SiftGranuleView, c: c_int, cur: *mut SiftGranVecCursor) => result(None, sift_r3_vec_cursor_open_key_present(&*v.cast(), c, &mut *cur.cast()));
}
gran_tramps! {
    pub unsafe extern "C" fn sift_chunk_open(v: *const SiftGranuleView, idx: c_int, c: *mut SiftChunk) => result(None, { sift_r3_chunk_open(v.cast(), idx, c.cast()) });
    pub unsafe extern "C" fn sift_granule_point_strs(v: *const crate::host::types::CGranuleView, c: c_int, r: *const u16, nr: u16, o: *mut sift_pg_base::abi::CSiftStrCell) => result(None, { sift_rs_granule_point_strs(&*v, c, sift_pg_base::guard::opt_slice(r, usize::from(nr)), sift_pg_base::guard::opt_slice_mut(o.cast(), usize::from(nr))) });
    pub unsafe extern "C" fn sift_granule_ints(v: *const crate::host::types::CGranuleView, c: c_int, o: *mut i64, nl: *mut bool) => result(None, { let mut n = 0; sift_rs_granule_chunk_len(&*v, c, &mut n)?; let n = n.max(0) as usize; sift_rs_granule_ints(&*v, c, sift_pg_base::guard::opt_slice_mut(o, n), sift_pg_base::guard::opt_slice_mut(nl, n)) });
    pub unsafe extern "C" fn sift_granule_point_ints(v: *const crate::host::types::CGranuleView, c: c_int, r: *const u16, nr: u16, o: *mut i64, nl: *mut bool) => result(None, { sift_rs_granule_point_ints(&*v, c, sift_pg_base::guard::opt_slice(r, usize::from(nr)), sift_pg_base::guard::opt_slice_mut(o, usize::from(nr)), sift_pg_base::guard::opt_slice_mut(nl, usize::from(nr))) });
    pub unsafe extern "C" fn sift_granule_point_f8(v: *const crate::host::types::CGranuleView, c: c_int, r: *const u16, nr: u16, o: *mut f64, nl: *mut bool) => result(None, { sift_rs_granule_point_f8(&*v, c, sift_pg_base::guard::opt_slice(r, usize::from(nr)), sift_pg_base::guard::opt_slice_mut(o, usize::from(nr)), sift_pg_base::guard::opt_slice_mut(nl, usize::from(nr))) });
    pub unsafe extern "C" fn sift_granule_f8(v: *const crate::host::types::CGranuleView, c: c_int, o: *mut f64, nl: *mut bool) => result(None, { let mut n = 0; sift_rs_granule_chunk_len(&*v, c, &mut n)?; let n = n.max(0) as usize; sift_rs_granule_f8(&*v, c, sift_pg_base::guard::opt_slice_mut(o, n), sift_pg_base::guard::opt_slice_mut(nl, n)) });
    pub unsafe extern "C" fn sift_granule_strs(v: *const crate::host::types::CGranuleView, c: c_int, o: *mut sift_pg_base::abi::CSiftStrCell) => result(None, { let mut n = 0; sift_rs_granule_chunk_len(&*v, c, &mut n)?; sift_rs_granule_strs_range(&*v, c, 0, 0, true, sift_pg_base::guard::opt_slice_mut(o.cast(), n.max(0) as usize)) });
}
gran_tramps! {
    #[unsafe(no_mangle)] pub unsafe extern "C" fn sift_chunk_validity_len(r: *const sift_pg_base::abi::SiftChunkRef, nr: c_int) -> u32 => result_out(None, 0, |go| { *go = sift_r3_chunk_validity_len(&*r.cast(), nr)?; Ok(()) });
    pub unsafe extern "C" fn sift_granule_nonnull_rows(v: *const SiftGranuleView, col: c_int, o: *mut u16, cap: u16) -> u16 => result_out(None, 0, |go| { *go = sift_r3_granule_nonnull_rows(&*v.cast(), col, sift_pg_base::guard::opt_slice_mut(o, cap as usize))?; Ok(()) });
    pub unsafe extern "C" fn sift_granule_point_str_codes(v: *const crate::host::types::CGranuleView, c: c_int, r: *const u16, nr: u16, co: *mut u32, nl: *mut bool, d: *mut sift_pg_base::abi::SiftGranuleDict) -> bool => result_out(None, false, |go| { sift_rs_granule_point_str_codes(v, c, r, nr, co, nl, d.cast(), go) });
    pub unsafe extern "C" fn sift_range_zone_read(rel: *mut sift_abi::HostRel, p: *const SiftPart, n: *mut c_int) -> *const SiftRangeZone => result_out(rel.as_ref(), ptr::null(), |go| { let reader = crate::host::types::PartReader::borrow(&*rel, p.cast())?;
let zones = sift_rs_range_zone_read(reader)?;
*n = zones.as_ref().map_or(0, |z| z.len() as c_int);
if let Some(zones) = zones { *go = zones.into_raw().cast(); }
Ok(()) });
    pub unsafe extern "C" fn sift_granule_chunk_len(v: *const crate::host::types::CGranuleView, c: c_int) -> c_int => result_out(None, 0, |go| sift_rs_granule_chunk_len(&*v, c, go));
    pub unsafe extern "C" fn sift_granule_tags(v: *const crate::host::types::CGranuleView, c: c_int, t: *mut u8) -> c_int => result_out(None, 0, |go| { let mut n = 0; sift_rs_granule_chunk_len(&*v, c, &mut n)?; *go = sift_rs_granule_tags(&*v, c, sift_pg_base::guard::opt_slice_mut(t, n.max(0) as usize))?; Ok(()) });
    pub unsafe extern "C" fn sift_vec_cursor_key_present(cur: *mut SiftGranVecCursor, ro: u16, nr: u16, om: *mut u64) -> c_int => result_out(None, 0, |go| { *go = sift_r3_vec_cursor_key_present(&mut *cur.cast(), ro, nr, sift_pg_base::guard::opt_slice_mut(om, sift_abi::agg::SIFT_VEC_WORDS))?; Ok(()) });
    pub unsafe extern "C" fn sift_granule_dict_code(v: i64, d: *const sift_pg_base::abi::SiftGranuleDict) -> u32 => result_out(None, 0, |go| { *go = sift_rs_granule_dict_code(v, &*d.cast())?; Ok(()) });
}
gran_tramps! {
    pub unsafe extern "C" fn sift_cfstr_memo_strs_in(m: *const SiftStrMemo, v: *const crate::host::types::CGranuleView, c: c_int, r: *const u16, nr: u16, o: *mut sift_pg_base::abi::CSiftStrCell) -> bool => ret(None, false, |go, eb| { sift_r3_cfstr_memo_strs_in(m.cast(), v, c, r, nr, o.cast(), go, eb) });
}
