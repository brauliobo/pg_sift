use crate::views::ColumnViews;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mem::{alloc_typed_in, palloc_aligned_in_checked};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_col::shred::exports::{kept_jsonb_int, kept_jsonb_len};
mod abi;
pub(crate) mod array;
pub mod member;
mod member_map;
pub(crate) mod pg_scan;
mod prepare;
pub(crate) mod scan;
use crate::common::result_to_status;
use crate::consts::SAGG_JX_RAISES;
use crate::map::abi::make_str_view;
use crate::preagg::core::sift_agg_dict_gen;
use crate::preagg::scope::CSiftKeyDict;
use crate::scan::fill::pg_scan::{
    sf_json_exception_raise, sf_json_exception_read, sift_f2e_pg_varlena_bytes, sift_pg_sf_bind_gates,
    sift_pg_sf_quals_read, sift_pg_sf_stat_op,
};
pub use crate::scan::fill::scan::morsel::*;
use crate::source::datum_sink::fill_datum;
use crate::source::pred::CColView;
pub use abi::*;
use core::ffi::c_int;
use core::ptr;
use member::{fill_member_impl, member_raise_impl};
pub use prepare::*;
use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I64, SAGG_C_TEXT, SIFT_CELL_INT, SVEC_DICT32, SVEC_F64, SVEC_I64,
    SVEC_STRVIEW,
};
use sift_abi::col::{SIFT_COLTAG_ARRAY, SIFT_COLTAG_NONE, SIFT_COLTAG_STRING, SIFT_COLTAG_WIDE_BLOB};
use sift_abi::pg::NUMERICOID;
use sift_f2_agg::scan::fill_engine::{
    SAGG_STAGE_ARG, SAGG_STAGE_GROUP_FILTER, agg_class_vec_type, col_only_gated, collect_col_deferred_leaves,
    dict_batch_stat_flags, find_first_raising_col, intersect_valid_with_mask, json_type_name,
};
use sift_f2_agg::scan::fill_vec::{fill_key_presence_i64, pack_valid_and_nan_bits, widen_scores_f32_to_f64};
use sift_host::SiftError;
use sift_pg_agg_exec::expr_str::CSiftAggDerive;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::consts::SAGG_JX_VALUE;
use sift_vec::{VEC_LEN, VEC_WORDS};
const TRUE_BYTES: &[u8] = b"true";
const FALSE_BYTES: &[u8] = b"false";
#[inline]
unsafe fn fill_typed_vec<T: Copy>(
    cx: &sift_abi::HostMemCtx,
    cr: &mut CAggCol,
    src: *const T,
    n: usize,
    vtype: u32,
    can_borrow: bool,
) -> Result<(), SiftError> {
    unsafe {
        if can_borrow {
            cr.vec = CSiftVec::from_parts(CSiftVecParts {
                r#type: vtype,
                data: src.cast::<u8>().cast_mut(),
                ..cr.vec.parts()
            })?;
            return Ok(());
        }
        cr.vec = CSiftVec::from_parts(CSiftVecParts { r#type: vtype, len: 0, ..cr.vec.parts() })?;
        let buf = ensure_col_buf(cx, cr)?;
        cr.vec = CSiftVec::from_parts(CSiftVecParts { data: buf.cast(), ..cr.vec.parts() })?;
        sift_pg_base::guard::copy_opt(src, buf.cast::<T>(), n);
        Ok(())
    }
}
#[inline]
pub(crate) fn text_view_at(cv: &CColView, row: usize, table: bool) -> CSiftStrView {
    unsafe {
        if opt_slice(cv.isnull, row + 1).last().copied().unwrap_or(true) {
            return CSiftStrView::empty();
        }
        if let Some(&code) = opt_slice(cv.dcode, row + 1).last() {
            let dict = &*cv.dict;
            let cu = code as usize;
            let offs = opt_slice(dict.off, cu + 2);
            let off0 = offs.get(cu).copied().unwrap_or(0) as usize;
            let off1 = offs.get(cu + 1).copied().unwrap_or(0) as usize;
            return make_str_view(dict.bytes.add(off0).cast::<u8>(), (off1 - off0) as u32);
        }
        let sp = opt_slice(cv.s, row + 1).last().copied().unwrap_or(ptr::null());
        if table && opt_slice(cv.tag, row + 1).last().copied() == Some(SIFT_COLTAG_WIDE_BLOB) {
            let mut len = 0u32;
            let data = sift_f2e_pg_varlena_bytes(sp, &mut len);
            return make_str_view(data.cast::<u8>(), len);
        }
        let sl = opt_slice(cv.slen, row + 1).last().copied().unwrap_or(0);
        make_str_view(sp.cast::<u8>(), sl)
    }
}
pub unsafe extern "C" fn sift_f2_agg_text_view(cv: *const CColView, row: c_int, table: bool) -> CSiftStrView {
    if cv.is_null() || row < 0 {
        return CSiftStrView::empty();
    }
    unsafe { text_view_at(&*cv, row as usize, table) }
}
pub unsafe fn sift_f2_agg_dict_leaves(s: *const CAggScan<'_>) -> Result<*mut bool, SiftError> {
    if s.is_null() {
        return Ok(ptr::null_mut());
    }
    Ok(unsafe {
        let sr = &*s;
        let nc = sr.cols.len();
        let out = palloc_aligned_in_checked(ptr::null_mut(), nc.max(1), 1, false)?.cast::<bool>();

        for (dst, c) in opt_slice_mut(out, nc).iter_mut().zip(&*sr.cols) {
            *dst = col_dict_ok(c) || c.member_key;
        }
        out
    })
}
#[inline]
fn is_exception(cv: &CColView, r: usize) -> bool {
    unsafe {
        opt_slice(cv.isnull, r + 1).last().copied().unwrap_or(false)
            && opt_slice(cv.tag, r + 1)
                .last()
                .copied()
                .is_some_and(|t| (SIFT_COLTAG_STRING..=SIFT_COLTAG_ARRAY).contains(&t))
    }
}
unsafe fn fill_exceptions_impl(
    s: &mut CAggScan<'_>,
    col_idx: usize,
    cv: &CColView,
    off: usize,
    n: usize,
    mask: &[u64],
) -> Result<*mut u64, SiftError> {
    if cv.xpay.is_null() {
        return Ok(ptr::null_mut());
    }
    unsafe {
        let batch_cx = s.batch_cx_ptr();
        let read_again = &mut s.read_again;
        let cr = &mut s.cols[col_idx];
        let ms = mask;
        let xpays = opt_slice(cv.xpay.add(off), n);
        let xplens = opt_slice(cv.xplen.add(off), n);
        if cr.cls == SAGG_C_I64 && !cr.jint {
            for i in 0..n {
                if !is_exception(cv, off + i) || ((ms.get(i >> 6).copied().unwrap_or(0) >> (i & 63)) & 1) == 0 {
                    continue;
                }
                read_again[i >> 6] |= 1u64 << (i & 63);
                if !xpays[i].is_null()
                    && let Some(iv) = kept_jsonb_int(Some(opt_slice(xpays[i].cast(), kept_jsonb_len(xplens[i])?)))?
                {
                    ptr::write_unaligned(cr.vec.data_mut_ptr().cast::<i64>().add(i), iv);
                    cr.valid[i >> 6] |= 1u64 << (i & 63);
                }
            }
            return Ok(ptr::null_mut());
        }
        let mut raises = ptr::null_mut();
        let text_out = if cr.cls == SAGG_C_TEXT {
            let dst: *mut CSiftStrView = cr.vec.data_mut_ptr().cast();
            opt_slice_mut(dst, n)
        } else {
            &mut []
        };
        for i in 0..n {
            if !is_exception(cv, off + i) || ((ms.get(i >> 6).copied().unwrap_or(0) >> (i & 63)) & 1) == 0 {
                continue;
            }
            read_again[i >> 6] |= 1u64 << (i & 63);
            let (mut iv, mut fv) = (0i64, 0.0f64);
            let mut sv = CSiftStrView::empty();
            let res = sf_json_exception_read(
                cr.typid,
                cr.jsonb_cast,
                cr.cls,
                xpays[i],
                xplens[i],
                batch_cx,
                &mut iv,
                &mut fv,
                &mut sv,
            )?;
            if res == SAGG_JX_RAISES as i32 {
                mark_raise_bit(McxtRef::from_raw(batch_cx), &mut raises, i)?;
            }
            if res != SAGG_JX_VALUE {
                continue;
            }
            if cr.cls == SAGG_C_TEXT {
                if let Some(slot) = text_out.get_mut(i) {
                    *slot = sv;
                }
            } else if cr.cls == SAGG_C_F64 {
                ptr::write_unaligned(cr.vec.data_mut_ptr().cast::<f64>().add(i), fv);
            } else {
                ptr::write_unaligned(cr.vec.data_mut_ptr().cast::<i64>().add(i), iv);
            }
            cr.valid[i >> 6] |= 1u64 << (i & 63);
        }
        Ok(raises)
    }
}
pub(crate) unsafe fn raise_row_impl(
    s: &mut CAggScan<'_>,
    col_idx: usize,
    views: ColumnViews<'_>,
    tid: *const u64,
    r: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if s.cols[col_idx].jmember > 0 {
            return member_raise_impl(s, col_idx, views, tid, r);
        }
        let cr = &s.cols[col_idx];
        let Some(v) = views.get(cr.leaf as usize).map(|v| &*v.as_ptr()) else {
            return Ok(());
        };
        let ru = r as usize;
        let xpay = opt_slice(v.xpay, ru + 1).last().copied().unwrap_or(ptr::null());
        let xplen = opt_slice(v.xplen, ru + 1).last().copied().unwrap_or(0);
        sf_json_exception_raise(cr.typid, cr.jsonb_cast, xpay, xplen, s.batch_cx_ptr())
    }
}
unsafe fn fill_col_impl(
    cx: &sift_abi::HostMemCtx,
    cr: &mut CAggCol,
    cv: &CColView,
    off: usize,
    n: usize,
    part_gen: u64,
    mask: *const u64,
    can_borrow: bool,
) -> Result<(), SiftError> {
    unsafe {
        let numeric = cr.typid == NUMERICOID && !cv.tag.is_null();
        let isnull_s = opt_slice(cv.isnull.add(off), n);
        let tag_s = if cv.tag.is_null() { None } else { Some(opt_slice(cv.tag.add(off), n)) };
        let (mut valid_bits, nans, bad_num) =
            pack_valid_and_nan_bits(isnull_s, tag_s, numeric, &mut cr.valid, &mut cr.nan);
        if bad_num {
            return Err(SiftError::invariant("a numeric read as a scaled integer holds no number outside its typmod"));
        }
        cr.vec.clear_dict();
        match cr.cls {
            SAGG_C_F64 => {
                fill_typed_vec(cx, cr, cv.f.add(off), n, SVEC_F64, can_borrow)?;
            }
            SAGG_C_TEXT => {
                if !cv.dcode.is_null() {
                    let dict = &*cv.dict;
                    let dgen = if dict.part { part_gen } else { 0 };
                    cr.kdict = CSiftKeyDict { d: *dict, gen_id: dgen };
                    cr.vec = CSiftVec::from_parts(CSiftVecParts {
                        dict: ptr::addr_of!(cr.kdict).cast(),
                        len: 0,
                        ..cr.vec.parts()
                    })?;
                    let (dg, dd, ds) = dict_batch_stat_flags(cr.dict_caps);
                    let sm = c_int::from(dg) | (c_int::from(dd) << 1) | (c_int::from(ds) << 2);
                    if sm != 0 {
                        sift_pg_sf_stat_op(1, 0, 0, sm);
                    }
                    fill_typed_vec(cx, cr, cv.dcode.add(off), n, SVEC_DICT32, can_borrow)?;
                } else {
                    let buf = ensure_col_buf(cx, cr)?;
                    cr.vec = CSiftVec::from_parts(CSiftVecParts {
                        r#type: SVEC_STRVIEW,
                        data: buf.cast(),
                        len: 0,
                        ..cr.vec.parts()
                    })?;
                    let out_ptr: *mut CSiftStrView = buf.cast();
                    let out = opt_slice_mut(out_ptr, n);
                    if cv.kind == SIFT_CELL_INT {
                        let iv = opt_slice(cv.i.add(off), n);
                        for (dst, &val) in out.iter_mut().zip(iv.iter()) {
                            let bytes = if val != 0 { TRUE_BYTES } else { FALSE_BYTES };
                            *dst = make_str_view(bytes.as_ptr(), bytes.len() as u32);
                        }
                    } else if mask.is_null() {
                        for (i, dst) in out.iter_mut().enumerate() {
                            *dst = text_view_at(cv, off + i, cr.is_table);
                        }
                    } else {
                        let nw = n.div_ceil(64).min(VEC_WORDS);
                        let ms = opt_slice(mask, VEC_WORDS);
                        for (w, &word) in ms[..nw].iter().enumerate() {
                            let mut bits = word;
                            while bits != 0 {
                                let idx = w * 64 + bits.trailing_zeros() as usize;
                                bits &= bits - 1;
                                if idx < n {
                                    out[idx] = text_view_at(cv, off + idx, cr.is_table);
                                }
                            }
                        }
                        intersect_valid_with_mask(&mut cr.valid, ms, valid_bits);
                        valid_bits = true;
                    }
                }
            }
            _ => {
                fill_typed_vec(cx, cr, cv.i.add(off), n, SVEC_I64, can_borrow)?;
            }
        }
        cr.vec = CSiftVec::from_parts(CSiftVecParts {
            valid: if valid_bits { cr.valid.as_mut_ptr() } else { ptr::null_mut() },
            nan: if nans { cr.nan.as_mut_ptr() } else { ptr::null_mut() },
            all_valid: !valid_bits,
            len: n as u16,
            dense: true,
            sel: ptr::null_mut(),
            ..cr.vec.parts()
        })?;
        Ok(())
    }
}
fn fill_type_impl(c: &mut CAggCol, cv: &CColView, off: usize, n: usize) -> Result<(), SiftError> {
    unsafe {
        if c.cls == SAGG_C_BOOL {
            let keyp = if cv.keyp.is_null() { None } else { Some(opt_slice(cv.keyp.add(off), n)) };
            let isnull = opt_slice(cv.isnull.add(off), n);
            let tag = if cv.tag.is_null() { None } else { Some(opt_slice(cv.tag.add(off), n)) };
            let out = {
                let ptr: *mut i64 = c.vec.data_mut_ptr().cast();
                opt_slice_mut(ptr, n)
            };
            fill_key_presence_i64(keyp, isnull, tag, SIFT_COLTAG_NONE, out);
            c.vec = CSiftVec::from_parts(CSiftVecParts {
                r#type: SVEC_I64,
                valid: ptr::null_mut(),
                nan: ptr::null(),
                all_valid: true,
                len: n as u16,
                dense: true,
                sel: ptr::null_mut(),
                ..c.vec.parts()
            })?;
            return Ok(());
        }
        let nw = n.div_ceil(64).min(VEC_WORDS);
        c.valid[..nw].fill(0);
        let out = {
            let ptr: *mut CSiftStrView = c.vec.data_mut_ptr().cast();
            opt_slice_mut(ptr, n)
        };
        let isnull = opt_slice(cv.isnull.add(off), n);
        let tags = if cv.tag.is_null() { &[] } else { opt_slice(cv.tag.add(off), n) };
        let mut all = true;
        for i in 0..n {
            let tag = tags.get(i).copied().unwrap_or(0);
            if let Some(name) = json_type_name(isnull[i], tag, c.jbase) {
                out[i] = make_str_view(name.as_ptr(), name.len() as u32);
                c.valid[i >> 6] |= 1u64 << (i & 63);
            } else {
                out[i] = CSiftStrView::empty();
                all = false;
            }
        }
        c.vec = CSiftVec::from_parts(CSiftVecParts {
            r#type: SVEC_STRVIEW,
            valid: if all { ptr::null_mut() } else { c.valid.as_mut_ptr() },
            nan: ptr::null(),
            all_valid: all,
            len: n as u16,
            dense: true,
            sel: ptr::null_mut(),
            ..c.vec.parts()
        })?;
    }
    Ok(())
}
#[inline]
fn cast_rows_mask<'a>(s: &CAggScan<'_>, c: &CAggCol, r: &'a CAggRaises) -> &'a [u64; VEC_WORDS] {
    if s.bq.is_none() || unsafe { sift_pg_sf_quals_read(s, c) } { &r.uncast.mask } else { &r.kept.mask }
}
pub(crate) unsafe fn col_raises_impl(sr: &CAggScan<'_>, rr: &CAggRaises, k: c_int, i: c_int) -> bool {
    if k < 0 || i < 0 {
        return false;
    }
    unsafe {
        let ku = k as usize;
        let Some(&col_mask) = opt_slice(rr.cols, ku + 1).last() else {
            return false;
        };
        if col_mask.is_null() {
            return false;
        }
        let Some(c) = sr.cols.get(ku) else {
            return false;
        };
        let w = (i as usize) >> 6;
        let cm = cast_rows_mask(sr, c, rr).get(w).copied().unwrap_or(0);
        let cw = opt_slice(col_mask, w + 1).last().copied().unwrap_or(0);
        (((cw & cm) >> ((i as usize) & 63)) & 1) != 0
    }
}
pub(crate) unsafe fn raise_at_impl(
    sr: &mut CAggScan<'_>,
    views: ColumnViews<'_>,
    tid: *const u64,
    rr: &CAggRaises,
    off: c_int,
    i: c_int,
) -> Result<(), SiftError> {
    if i < 0 {
        return Ok(());
    }
    unsafe {
        let found = {
            let cols = &*sr.cols;
            find_first_raising_col(cols.len(), i as usize, |k, ri| {
                let is_w = sr.bq.is_some() && sift_pg_sf_quals_read(sr, &cols[k]);
                (is_w, col_raises_impl(sr, rr, k as c_int, ri as c_int))
            })
        };
        if let Some(k) = found {
            raise_row_impl(sr, k, views, tid, off + i)?;
        }
        Ok(())
    }
}
/// Calls `visit` for the column `v` belongs to, or for every column the derived value `v` is made of.
///
/// # Safety
/// The records of `derived` must point to values that are still readable.
pub(crate) unsafe fn visit_source_columns(
    cols: &mut [CAggCol],
    derived: &[CAggDerived],
    v: &CSiftVec,
    visit: &mut dyn FnMut(&mut CAggCol),
) {
    if let Some(col) = cols.iter_mut().find(|col| ptr::eq(&col.vec, v)) {
        return visit(col);
    }
    let Some(dv) = derived.iter().find(|dv| ptr::eq(&dv.out_vec, v)) else {
        return;
    };
    // SAFETY: the caller answers for what a derived value points to; its prefix is another item of `derived`.
    unsafe {
        visit_source_columns(cols, derived, &*dv.src, visit);
        if let Some(prefix) = dv.prefix.as_ref() {
            visit_source_columns(cols, derived, &prefix.out_vec, visit);
        }
        let conditions = (*dv.d.cast::<CSiftAggDerive>()).ncond.clamp(0, 4) as usize;
        let inputs = if dv.pg.is_null() { 0 } else { ptr::read_unaligned(dv.pg.add(64).cast::<c_int>()).clamp(0, 256) };
        for &input in dv.cond[..conditions].iter().chain(&dv.pgin[..inputs as usize]) {
            visit_source_columns(cols, derived, &*input, visit);
        }
    }
}
pub(crate) unsafe fn cols_setup_impl(sr: &mut CAggScan<'_>) -> Result<(), SiftError> {
    unsafe {
        let spec = &*sr.spec;
        let filters = sr.argvec.iter().skip(spec.filter_vec());
        for v in sr.keyvec.iter().chain(filters).map(|v| v.cast_const()).chain([sr.scope_member]) {
            visit_source_columns(&mut sr.cols, &sr.derived, &*v, &mut |c| {
                c.stage = c.stage.min(SAGG_STAGE_GROUP_FILTER)
            });
        }
        let (mut any_only, mut any_gated, mut prev_stage) = (false, false, 0u8);
        for (k, c) in sr.cols.iter_mut().enumerate() {
            if c.lane && k > 0 {
                c.stage = prev_stage;
            }
            prev_stage = c.stage;
            c.vec = CSiftVec::from_parts(CSiftVecParts {
                r#type: agg_class_vec_type(c.cls),
                typid: if c.cls == SAGG_C_DATUM { c.typid } else { 0 },
                typlen: c.typlen,
                typbyval: c.typbyval,
                ..c.vec.parts()
            })?;
            any_only |= col_only_gated(c.gates, c.fcol_used, c.ungated, c.jmember, c.json, c.jtype);
            any_gated |= !c.lane && c.stage == SAGG_STAGE_ARG && c.gates != 0 && !c.ungated;
        }
        if !any_only && (!any_gated || spec.nfilters == 0) {
            return Ok(());
        }
        if sift_pg_sf_bind_gates(sr, any_only)? {
            sr.has_gated_args = any_gated;
        }
        Ok(())
    }
}
pub(crate) unsafe fn ensure_col_leaves_impl(
    sr: &CAggScan<'_>,
    i: c_int,
    mask: *const u64,
    count_payload: bool,
) -> Result<(), SiftError> {
    if i < 0 {
        return Ok(());
    }
    unsafe {
        let Some(b) = sr.cur_batch.as_ref() else {
            return Ok(());
        };
        if b.load_leaves.is_none() {
            return Ok(());
        }
        let cols = &*sr.cols;
        let Some(c) = cols.get(i as usize) else {
            return Ok(());
        };
        if c.leaf < 0 {
            return Ok(());
        }
        let mut lane_leaves = [0i32; 16];
        let mut nlanes = 0usize;
        for col in cols.iter().skip((i as usize) + 1).take_while(|col| col.lane).take(lane_leaves.len()) {
            lane_leaves[nlanes] = col.leaf;
            nlanes += 1;
        }
        let (mgrp, mlen) = if c.jmember > 0
            && let Some(m) = c.member.as_ref()
        {
            (m.group, m.length)
        } else {
            (-1, false)
        };
        let mut leaves = [0i32; 18];
        let nl = collect_col_deferred_leaves(
            c.leaf,
            c.jmember,
            mgrp,
            mlen,
            c.json,
            c.jtype,
            &lane_leaves[..nlanes],
            |lf, need_xpay| {
                b.columns(sr.schema.ncols())
                    .get(lf as usize)
                    .map(|v| v.get())
                    .is_some_and(|v| (v.isnull.is_null() && v.keyp.is_null()) || (need_xpay && v.xpay.is_null()))
            },
            &mut leaves,
        );
        if nl == 0 {
            return Ok(());
        }
        let load_mask = if !sr.shared_batch && (b.n as usize) <= VEC_LEN && !mask.is_null() {
            sr.bs.mask.as_ptr()
        } else {
            ptr::null()
        };
        if let Some(f) = b.load_leaves {
            sift_pg_base::pg::pg_try_call(|| f(b.load_ctx, leaves.as_ptr(), nl as c_int, load_mask, b.n))?;
        }
        if count_payload {
            sift_pg_sf_stat_op(0, SIFT_EL_PAYLOAD_GRANULE_DECODES, nl as u64, 0);
        }
        Ok(())
    }
}
pub unsafe fn sift_f2_agg_ensure_col_leaves(
    s: Option<&mut CAggScan<'_>>,
    i: c_int,
    mask: *const u64,
    count_payload: bool,
) {
    unsafe {
        let Some(sr) = s else {
            return;
        };
        pg_global::call(|eb| result_to_status(eb, ensure_col_leaves_impl(sr, i, mask, count_payload)));
    }
}
pub(crate) unsafe fn fill_one_col_impl(
    sr: &mut CAggScan<'_>,
    i: c_int,
    views: ColumnViews<'_>,
    tid: *const u64,
    score: *const f32,
    part_gen: u64,
    off: c_int,
    n: c_int,
    mask: *const u64,
    active: c_int,
    raises: &mut *mut *mut u64,
) -> Result<(), SiftError> {
    if i < 0 || n < 0 {
        return Ok(());
    }
    unsafe {
        let iu = i as usize;
        let (cx, batch_cx, host) = (McxtRef::from_raw(sr.cx_ptr()), sr.batch_cx_ptr(), opt_ptr(sr.host));
        if sr.cols[iu].stage == SAGG_STAGE_ARG {
            sift_pg_sf_stat_op(0, SIFT_EL_PAYLOAD_COL_FILLS, 1, 0);
        }
        let (nu, offu) = (n as usize, off as usize);
        if sr.cols[iu].attno == SIFT_AGG_SCORE_ATTNO {
            let cr = &mut sr.cols[iu];
            let buf = ensure_col_buf(cx, cr)?;
            let dst_ptr: *mut f64 = buf.cast();
            widen_scores_f32_to_f64(opt_slice(score.add(offu), nu), opt_slice_mut(dst_ptr, nu));
            cr.vec = CSiftVec::from_parts(CSiftVecParts {
                data: buf.cast(),
                r#type: SVEC_F64,
                valid: ptr::null_mut(),
                nan: ptr::null(),
                all_valid: true,
                len: nu as u16,
                dense: true,
                sel: ptr::null_mut(),
                ..cr.vec.parts()
            })?;
        } else if sr.cols[iu].jtype {
            let cr = &mut sr.cols[iu];
            let buf = ensure_col_buf(cx, cr)?;
            cr.vec = CSiftVec::from_parts(CSiftVecParts { data: buf.cast(), len: 0, ..cr.vec.parts() })?;
            if let Some(cv) = views.get(cr.leaf as usize).map(|v| &*v.as_ptr()) {
                fill_type_impl(cr, cv, offu, nu)?;
            }
        } else if sr.cols[iu].cls == SAGG_C_DATUM && sr.cols[iu].jmember == 0 {
            let cr = &mut sr.cols[iu];
            let buf = ensure_col_buf(cx, cr)?;
            cr.vec = CSiftVec::from_parts(CSiftVecParts { data: buf.cast(), len: 0, ..cr.vec.parts() })?;
            if let Some(head) = views.get(cr.leaf as usize).map(|v| &*v.as_ptr()) {
                let words = opt_slice(mask, nu.div_ceil(64));
                fill_datum(cr, head, off, n, batch_cx.as_ref(), words)?;
            }
        } else {
            let rows = if sr.cols[iu].jmember > 0 {
                let cr = &mut sr.cols[iu];
                let buf = ensure_col_buf(cx, cr)?;
                cr.vec = CSiftVec::from_parts(CSiftVecParts { data: buf.cast(), len: 0, ..cr.vec.parts() })?;
                fill_member_impl(sr, iu, views, tid, off, n, mask)?
            } else if let Some(cv) = views.get(sr.cols[iu].leaf as usize).map(|v| &*v.as_ptr()) {
                let dgen = sift_agg_dict_gen(host.as_ref(), part_gen);
                let eff_mask = if active * 2 < n { mask } else { ptr::null() };
                let is_json = {
                    let cr = &mut sr.cols[iu];
                    fill_col_impl(cx, cr, cv, offu, nu, dgen, eff_mask, part_gen != 0 && cv.xpay.is_null())?;
                    cr.json
                };
                if is_json {
                    fill_exceptions_impl(sr, iu, cv, offu, nu, sift_pg_base::guard::opt_slice(mask, nu.div_ceil(64)))?
                } else {
                    ptr::null_mut()
                }
            } else {
                ptr::null_mut()
            };
            if !rows.is_null() {
                if raises.is_null() {
                    *raises = alloc_typed_in::<*mut u64>(batch_cx, sr.cols.len().max(1), true)?;
                }
                if let Some(dst) = opt_slice_mut(*raises, sr.cols.len()).get_mut(iu) {
                    *dst = rows;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_f2_agg_fill_one_col(
    s: Option<&mut CAggScan<'_>>,
    i: c_int,
    views: *const CColView,
    tid: *const u64,
    score: *const f32,
    part_gen: u64,
    off: c_int,
    n: c_int,
    mask: *const u64,
    active: c_int,
    raises: *mut *mut *mut u64,
) {
    unsafe {
        let Some(sr) = s else {
            return;
        };
        let mut dummy = ptr::null_mut();
        let rslot = raises.as_mut().unwrap_or(&mut dummy);
        let views = sr.columns(views);
        pg_global::call(|eb| {
            result_to_status(eb, fill_one_col_impl(sr, i, views, tid, score, part_gen, off, n, mask, active, rslot))
        });
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_scan_fill: sift_pg_base::FnTable<2> = sift_pg_base::FnTable([
    prepare::sift_f2_agg_fold_prepare as *const (),
    prepare::sift_f2_agg_refuse_nans as *const (),
]);
