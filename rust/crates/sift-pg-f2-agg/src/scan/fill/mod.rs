use sift_pg_base::pg::frame::global as pg_global;
mod abi;
pub mod member;
mod member_map;
pub(crate) mod pg_scan;
mod prepare;
pub(crate) mod scan;
use crate::common::{err_failed, err_status, host_alloc_in};
use crate::consts::SAGG_JX_RAISES;
use crate::map::abi::make_str_view;
use crate::preagg::core::sift_agg_dict_gen;
use crate::preagg::scope::CSiftKeyDict;
use crate::scan::fill::pg_scan::{
    SiftPgSfJsonOpArgs, set_inv_err, sift_f2e_pg_varlena_bytes, sift_pg_sf_batch_op,
    sift_pg_sf_bind_gates, sift_pg_sf_json_op, sift_pg_sf_quals_read, sift_pg_sf_stat_op,
};
pub use crate::scan::fill::scan::morsel::*;
use crate::source::datum_sink::sift_r3_rs_f2_agg_fill_datum;
use crate::source::pred::CColView;
pub use abi::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use member::{FillMemberImplArgs, fill_member_impl, member_raise_impl};
pub use prepare::*;
use sift_abi::SiftErrBuf;
use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I64, SAGG_C_TEXT, SIFT_CELL_INT, SVEC_DICT32,
    SVEC_F64, SVEC_I64, SVEC_STRVIEW,
};
use sift_abi::col::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_NONE, SIFT_COLTAG_STRING, SIFT_COLTAG_WIDE_BLOB,
};
use sift_abi::pg::NUMERICOID;
use sift_f2_agg::scan::fill_engine::{
    SAGG_STAGE_ARG, SAGG_STAGE_GROUP_FILTER, agg_class_vec_type, col_only_gated,
    collect_col_deferred_leaves, dict_batch_stat_flags, find_first_raising_col,
    intersect_valid_with_mask, json_type_name,
};
use sift_f2_agg::scan::fill_vec::{
    fill_key_presence_i64, pack_valid_and_nan_bits, widen_scores_f32_to_f64,
};
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::consts::SAGG_JX_VALUE;
use sift_vec::{VEC_LEN, VEC_WORDS};
const TRUE_BYTES: &[u8] = b"true";
const FALSE_BYTES: &[u8] = b"false";
#[inline]
unsafe fn fill_typed_vec<T: Copy>(
    s: *mut CAggScan,
    c: *mut CAggCol,
    src: *const T,
    n: usize,
    vtype: u32,
    can_borrow: bool,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        (*c).vec.r#type = vtype;
        if can_borrow {
            (*c).vec.data = src.cast::<c_void>().cast_mut();
            return true;
        }
        let buf = ensure_col_buf(s, c, &mut *err);
        return_on_error!(err, false);
        (*c).vec.data = buf;
        ptr::copy_nonoverlapping(src, buf.cast::<T>(), n);
        true
    }
}
#[inline]
pub(crate) fn text_view_at(cv: &CColView, row: usize, table: bool) -> CSiftStrView {
    unsafe {
        if *cv.isnull.add(row) {
            return CSiftStrView::empty();
        }
        if !cv.dcode.is_null() {
            let code = *cv.dcode.add(row) as usize;
            let dict = &*cv.dict;
            let off0 = *dict.off.add(code) as usize;
            let off1 = *dict.off.add(code + 1) as usize;
            return make_str_view(dict.bytes.add(off0).cast::<u8>(), (off1 - off0) as u32);
        }
        if table && !cv.tag.is_null() && *cv.tag.add(row) == SIFT_COLTAG_WIDE_BLOB {
            let mut len = 0u32;
            let data = sift_f2e_pg_varlena_bytes(*cv.s.add(row), &mut len);
            return make_str_view(data.cast::<u8>(), len);
        }
        make_str_view((*cv.s.add(row)).cast::<u8>(), *cv.slen.add(row))
    }
}
pub unsafe extern "C" fn sift_f2_agg_text_view(
    cv: *const CColView,
    row: c_int,
    table: bool,
) -> CSiftStrView {
    if cv.is_null() || row < 0 {
        return CSiftStrView::empty();
    }
    unsafe { text_view_at(&*cv, row as usize, table) }
}
pub unsafe extern "C" fn sift_f2_agg_dict_leaves(s: *const CAggScan) -> *mut bool {
    if s.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let nc = (*s).ncols.max(0) as usize;
        let out = host_alloc_in(ptr::null_mut(), nc.max(1), 1, false).cast::<bool>();
        if out.is_null() {
            return ptr::null_mut();
        }
        for i in 0..nc {
            let c = &*(*s).cols.add(i);
            *out.add(i) = col_dict_ok(c) || c.member_key;
        }
        out
    }
}
#[inline]
fn is_exception(cv: &CColView, r: usize) -> bool {
    unsafe {
        *cv.isnull.add(r)
            && !cv.tag.is_null()
            && (*cv.tag.add(r) >= SIFT_COLTAG_STRING && *cv.tag.add(r) <= SIFT_COLTAG_ARRAY)
    }
}
unsafe fn fill_exceptions_impl(
    s: *mut CAggScan,
    c: *mut CAggCol,
    cv: &CColView,
    off: usize,
    n: usize,
    mask: *const u64,
    err: *mut SiftErrBuf,
) -> *mut u64 {
    if cv.xpay.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let cr = &mut *c;
        if cr.cls == SAGG_C_I64 && !cr.jint {
            for i in 0..n {
                let r = off + i;
                if !is_exception(cv, r) || ((*mask.add(i >> 6) >> (i & 63)) & 1) == 0 {
                    continue;
                }
                (*s).read_again[i >> 6] |= 1u64 << (i & 63);
                let mut iv = 0i64;
                let ok = sift_pg_sf_json_op(
                    0,
                    0,
                    false,
                    0,
                    *cv.xpay.add(r),
                    *cv.xplen.add(r),
                    SiftPgSfJsonOpArgs {
                        fval: 0.0,
                        cx: (*s).batch_cx,
                        i_out: &mut iv,
                        f_out: ptr::null_mut(),
                        s_out: ptr::null_mut(),
                        err: &mut *err,
                    },
                ) != 0;
                return_on_error!(err, ptr::null_mut());
                if ok {
                    *cr.vec.data.cast::<i64>().add(i) = iv;
                    cr.valid[i >> 6] |= 1u64 << (i & 63);
                }
            }
            return ptr::null_mut();
        }
        let mut raises = ptr::null_mut();
        for i in 0..n {
            let r = off + i;
            if !is_exception(cv, r) || ((*mask.add(i >> 6) >> (i & 63)) & 1) == 0 {
                continue;
            }
            (*s).read_again[i >> 6] |= 1u64 << (i & 63);
            let (mut iv, mut fv) = (0i64, 0.0f64);
            let mut sv = CSiftStrView::empty();
            let res = sift_pg_sf_json_op(
                1,
                cr.typid,
                cr.jsonb_cast,
                cr.cls,
                *cv.xpay.add(r),
                *cv.xplen.add(r),
                SiftPgSfJsonOpArgs {
                    fval: 0.0,
                    cx: (*s).batch_cx,
                    i_out: &mut iv,
                    f_out: &mut fv,
                    s_out: &mut sv,
                    err: &mut *err,
                },
            );
            return_on_error!(err, ptr::null_mut());
            if res == SAGG_JX_RAISES as i32 {
                mark_raise_bit(s, &mut raises, i);
            }
            if res != SAGG_JX_VALUE {
                continue;
            }
            if cr.cls == SAGG_C_TEXT {
                *cr.vec.data.cast::<CSiftStrView>().add(i) = sv;
            } else if cr.cls == SAGG_C_F64 {
                *cr.vec.data.cast::<f64>().add(i) = fv;
            } else {
                *cr.vec.data.cast::<i64>().add(i) = iv;
            }
            cr.valid[i >> 6] |= 1u64 << (i & 63);
        }
        raises
    }
}
pub(crate) unsafe fn raise_row_impl(
    s: *mut CAggScan,
    c: *const CAggCol,
    views: *const CColView,
    tid: *const u64,
    r: c_int,
    err: &mut SiftErrBuf,
) {
    unsafe {
        if (*c).jmember > 0 {
            member_raise_impl(s, c, views, tid, r, err);
            return;
        }
        let v = &*views.add((*c).leaf as usize);
        let ru = r as usize;
        let _ = sift_pg_sf_json_op(
            4,
            (*c).typid,
            (*c).jsonb_cast,
            (*c).cls,
            *v.xpay.add(ru),
            *v.xplen.add(ru),
            SiftPgSfJsonOpArgs {
                fval: 0.0,
                cx: (*s).batch_cx,
                i_out: ptr::null_mut(),
                f_out: ptr::null_mut(),
                s_out: ptr::null_mut(),
                err,
            },
        );
    }
}
struct FillColImplArgs<'a0> {
    s: *mut CAggScan,
    c: *mut CAggCol,
    cv: &'a0 CColView,
    off: usize,
    n: usize,
    part_gen: u64,
    mask: *const u64,
    can_borrow: bool,
    err: *mut SiftErrBuf,
}
unsafe fn fill_col_impl(
    FillColImplArgs {
        s,
        c,
        cv,
        off,
        n,
        part_gen,
        mask,
        can_borrow,
        err,
    }: FillColImplArgs<'_>,
) {
    unsafe {
        let cr = &mut *c;
        let numeric = cr.typid == NUMERICOID && !cv.tag.is_null();
        let isnull_s = opt_slice(cv.isnull.add(off), n);
        let tag_s = if cv.tag.is_null() {
            None
        } else {
            Some(opt_slice(cv.tag.add(off), n))
        };
        let (mut valid_bits, nans, bad_num) =
            pack_valid_and_nan_bits(isnull_s, tag_s, numeric, &mut cr.valid, &mut cr.nan);
        if bad_num {
            set_inv_err(
                err,
                "a numeric read as a scaled integer holds no number outside its typmod",
            );
            return;
        }
        cr.vec.dict = ptr::null();
        match cr.cls {
            SAGG_C_F64 => {
                if !fill_typed_vec(s, c, cv.f.add(off), n, SVEC_F64, can_borrow, err) {
                    return;
                }
            }
            SAGG_C_TEXT => {
                if !cv.dcode.is_null() {
                    let dict = &*cv.dict;
                    let dgen = if dict.part { part_gen } else { 0 };
                    cr.kdict = CSiftKeyDict {
                        d: *dict,
                        gen_id: dgen,
                    };
                    cr.vec.dict = ptr::addr_of!(cr.kdict).cast::<c_void>();
                    let (dg, dd, ds) = dict_batch_stat_flags(cr.dict_caps);
                    let sm = c_int::from(dg) | (c_int::from(dd) << 1) | (c_int::from(ds) << 2);
                    if sm != 0 {
                        sift_pg_sf_stat_op(1, 0, 0, sm);
                    }
                    if !fill_typed_vec(s, c, cv.dcode.add(off), n, SVEC_DICT32, can_borrow, err) {
                        return;
                    }
                } else {
                    cr.vec.r#type = SVEC_STRVIEW;
                    let buf = ensure_col_buf(s, c, &mut *err);
                    return_on_error!(err);
                    cr.vec.data = buf;
                    let out = opt_slice_mut(buf.cast::<CSiftStrView>(), n);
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
                if !fill_typed_vec(s, c, cv.i.add(off), n, SVEC_I64, can_borrow, err) {
                    return;
                }
            }
        }
        cr.vec.valid = if valid_bits {
            cr.valid.as_mut_ptr()
        } else {
            ptr::null_mut()
        };
        cr.vec.nan = if nans {
            cr.nan.as_mut_ptr()
        } else {
            ptr::null_mut()
        };
        cr.vec.all_valid = !valid_bits;
        cr.vec.len = n as u16;
        cr.vec.dense = true;
        cr.vec.sel = ptr::null_mut();
    }
}
fn fill_type_impl(c: &mut CAggCol, cv: &CColView, off: usize, n: usize) {
    unsafe {
        if c.cls == SAGG_C_BOOL {
            let keyp = if cv.keyp.is_null() {
                None
            } else {
                Some(opt_slice(cv.keyp.add(off), n))
            };
            let isnull = opt_slice(cv.isnull.add(off), n);
            let tag = if cv.tag.is_null() {
                None
            } else {
                Some(opt_slice(cv.tag.add(off), n))
            };
            let out = opt_slice_mut(c.vec.data.cast::<i64>(), n);
            fill_key_presence_i64(keyp, isnull, tag, SIFT_COLTAG_NONE, out);
            c.vec.r#type = SVEC_I64;
            c.vec.valid = ptr::null_mut();
            c.vec.nan = ptr::null_mut();
            c.vec.all_valid = true;
            c.vec.len = n as u16;
            c.vec.dense = true;
            c.vec.sel = ptr::null_mut();
            return;
        }
        let nw = n.div_ceil(64).min(VEC_WORDS);
        c.valid[..nw].fill(0);
        let out = opt_slice_mut(c.vec.data.cast::<CSiftStrView>(), n);
        let isnull = opt_slice(cv.isnull.add(off), n);
        let mut all = true;
        for i in 0..n {
            let tag = if cv.tag.is_null() {
                0
            } else {
                *cv.tag.add(off + i)
            };
            if let Some(name) = json_type_name(isnull[i], tag, c.jbase) {
                out[i] = make_str_view(name.as_ptr(), name.len() as u32);
                c.valid[i >> 6] |= 1u64 << (i & 63);
            } else {
                out[i] = CSiftStrView::empty();
                all = false;
            }
        }
        c.vec.r#type = SVEC_STRVIEW;
        c.vec.valid = if all {
            ptr::null_mut()
        } else {
            c.valid.as_mut_ptr()
        };
        c.vec.nan = ptr::null_mut();
        c.vec.all_valid = all;
        c.vec.len = n as u16;
        c.vec.dense = true;
        c.vec.sel = ptr::null_mut();
    }
}
#[inline]
fn cast_rows_ptr(s: &CAggScan, c: &CAggCol, r: &CAggRaises) -> *const u64 {
    if s.bq.is_null() || unsafe { sift_pg_sf_quals_read(s, c) } {
        r.uncast.mask.as_ptr()
    } else {
        r.kept.mask.as_ptr()
    }
}
pub(crate) unsafe fn col_raises_impl(
    s: *const CAggScan,
    r: *const CAggRaises,
    k: c_int,
    i: c_int,
) -> bool {
    if s.is_null() || r.is_null() || k < 0 || i < 0 {
        return false;
    }
    unsafe {
        let (sr, rr) = (&*s, &*r);
        let col_mask = *rr.cols.add(k as usize);
        if col_mask.is_null() {
            return false;
        }
        let w = (i as usize) >> 6;
        let c = &*sr.cols.add(k as usize);
        let cm = *cast_rows_ptr(sr, c, rr).add(w);
        (((*col_mask.add(w) & cm) >> ((i as usize) & 63)) & 1) != 0
    }
}
pub(crate) unsafe fn raise_at_impl(
    s: *mut CAggScan,
    views: *const CColView,
    tid: *const u64,
    r: *const CAggRaises,
    off: c_int,
    i: c_int,
    err: &mut SiftErrBuf,
) {
    unsafe {
        if s.is_null() || r.is_null() || i < 0 {
            return;
        }
        let (sr, ncols) = (&*s, (*s).ncols.max(0) as usize);
        if let Some(k) = find_first_raising_col(ncols, i as usize, |k, ri| {
            let c = &*sr.cols.add(k);
            let is_w = !sr.bq.is_null() && sift_pg_sf_quals_read(sr, c);
            let raises = col_raises_impl(sr, r, k as i32, ri as i32);
            (is_w, raises)
        }) {
            raise_row_impl(s, sr.cols.add(k), views, tid, off + i, err);
        }
    }
}
unsafe fn promote_vec_stage(s: &mut CAggScan, v: *const CSiftVec, stage: u8) {
    if v.is_null() {
        return;
    }
    unsafe {
        for k in 0..(s.ncols.max(0) as usize) {
            let col = &mut *s.cols.add(k);
            if ptr::addr_of!(col.vec) == v {
                if stage < col.stage {
                    col.stage = stage;
                }
                return;
            }
        }
        for k in 0..(s.nderived.max(0) as usize) {
            let dv = &*s.derived.add(k);
            if ptr::addr_of!(dv.out_vec) == v {
                promote_vec_stage(s, dv.src, stage);
                if !dv.prefix.is_null() {
                    promote_vec_stage(s, ptr::addr_of!((*dv.prefix).out_vec), stage);
                }
                let ncond = *dv.d.add(56).cast::<c_int>();
                for c in 0..(ncond.clamp(0, 4) as usize) {
                    promote_vec_stage(s, dv.cond[c], stage);
                }
                if !dv.pg.is_null() {
                    let nin = *dv.pg.add(64).cast::<c_int>();
                    for c in 0..(nin.clamp(0, 256) as usize) {
                        promote_vec_stage(s, dv.pgin[c], stage);
                    }
                }
                return;
            }
        }
    }
}
pub(crate) unsafe fn cols_setup_impl(s: *mut CAggScan, err: &mut SiftErrBuf) {
    if s.is_null() {
        return;
    }
    unsafe {
        let sr = &mut *s;
        let spec = &*sr.spec;
        let fvec = spec_fvec(spec);
        for i in 0..(spec.nkeys.max(0) as usize) {
            promote_vec_stage(sr, *sr.keyvec.add(i), SAGG_STAGE_GROUP_FILTER);
        }
        for i in 0..(spec.nfcols.max(0) as usize) {
            promote_vec_stage(sr, *sr.argvec.add(fvec + i), SAGG_STAGE_GROUP_FILTER);
        }
        promote_vec_stage(sr, sr.scope_member, SAGG_STAGE_GROUP_FILTER);
        let (mut any_only, mut any_gated) = (false, false);
        for k in 0..(sr.ncols.max(0) as usize) {
            let prev_stage = if k > 0 {
                (*sr.cols.add(k - 1)).stage
            } else {
                0
            };
            let c = &mut *sr.cols.add(k);
            if c.lane && k > 0 {
                c.stage = prev_stage;
            }
            c.vec.r#type = agg_class_vec_type(c.cls);
            c.vec.typid = if c.cls == SAGG_C_DATUM { c.typid } else { 0 };
            c.vec.typlen = c.typlen;
            c.vec.typbyval = c.typbyval;
            any_only |= col_only_gated(c.gates, c.fcol_used, c.ungated, c.jmember, c.json, c.jtype);
            any_gated |= !c.lane && c.stage == SAGG_STAGE_ARG && c.gates != 0 && !c.ungated;
        }
        if !any_only && (!any_gated || spec.nfilters == 0) {
            return;
        }
        if sift_pg_sf_bind_gates(&mut *s, any_only, err) && !err_failed(err) {
            (*s).has_gated_args = any_gated;
        }
    }
}
pub(crate) unsafe fn ensure_col_leaves_impl(
    s: *mut CAggScan,
    i: c_int,
    mask: *const u64,
    count_payload: bool,
    err: &mut SiftErrBuf,
) {
    if s.is_null() || i < 0 {
        return;
    }
    unsafe {
        let sr = &*s;
        if sr.cur_batch.is_null() || (*sr.cur_batch).load_leaves.is_none() {
            return;
        }
        let b = &*sr.cur_batch;
        let c = &*sr.cols.add(i as usize);
        if c.leaf < 0 {
            return;
        }
        let mut lane_leaves = [0i32; 16];
        let (mut nlanes, mut j) = (0usize, (i as usize) + 1);
        while j < (sr.ncols.max(0) as usize) && (*sr.cols.add(j)).lane && nlanes < lane_leaves.len()
        {
            lane_leaves[nlanes] = (*sr.cols.add(j)).leaf;
            nlanes += 1;
            j += 1;
        }
        let (mgrp, mlen) = if c.jmember > 0 && !c.member.is_null() {
            ((*c.member).group, (*c.member).length)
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
                let v = &*b.views.add(lf as usize);
                (v.isnull.is_null() && v.keyp.is_null()) || (need_xpay && v.xpay.is_null())
            },
            &mut leaves,
        );
        if nl == 0 {
            return;
        }
        let load_mask = if !sr.shared_batch && (b.n as usize) <= VEC_LEN && !mask.is_null() {
            sr.bs.mask.as_ptr()
        } else {
            ptr::null()
        };
        let _ = sift_pg_sf_batch_op(
            3,
            sr.cur_batch.cast_mut().cast(),
            leaves.as_mut_ptr().cast(),
            load_mask.cast(),
            nl as i32,
            err,
        );
        if count_payload && !err_failed(err) {
            sift_pg_sf_stat_op(0, SIFT_EL_PAYLOAD_GRANULE_DECODES, nl as u64, 0);
        }
    }
}
pub unsafe extern "C" fn sift_f2_agg_ensure_col_leaves(
    s: *mut CAggScan,
    i: c_int,
    mask: *const u64,
    count_payload: bool,
) {
    unsafe {
        pg_global::call(|eb| {
            ensure_col_leaves_impl(s, i, mask, count_payload, eb);
            err_status(eb)
        });
    }
}
pub(crate) struct FillOneColImplArgs {
    pub(crate) s: *mut CAggScan,
    pub(crate) i: c_int,
    pub(crate) views: *const CColView,
    pub(crate) tid: *const u64,
    pub(crate) score: *const f32,
    pub(crate) part_gen: u64,
    pub(crate) off: c_int,
    pub(crate) n: c_int,
    pub(crate) mask: *const u64,
    pub(crate) active: c_int,
    pub(crate) raises: *mut *mut *mut u64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn fill_one_col_impl(
    FillOneColImplArgs {
        s,
        i,
        views,
        tid,
        score,
        part_gen,
        off,
        n,
        mask,
        active,
        raises,
        err,
    }: FillOneColImplArgs,
) {
    if s.is_null() || i < 0 || n < 0 {
        return;
    }
    unsafe {
        let sr = &mut *s;
        let c = sr.cols.add(i as usize);
        let cr = &mut *c;
        if cr.stage == SAGG_STAGE_ARG {
            sift_pg_sf_stat_op(0, SIFT_EL_PAYLOAD_COL_FILLS, 1, 0);
        }
        let (nu, offu) = (n as usize, off as usize);
        if cr.attno == SIFT_AGG_SCORE_ATTNO {
            let buf = ensure_col_buf(s, c, &mut *err);
            return_on_error!(err);
            cr.vec.data = buf;
            widen_scores_f32_to_f64(
                opt_slice(score.add(offu), nu),
                opt_slice_mut(buf.cast::<f64>(), nu),
            );
            cr.vec.r#type = SVEC_F64;
            cr.vec.valid = ptr::null_mut();
            cr.vec.nan = ptr::null_mut();
            cr.vec.all_valid = true;
            cr.vec.len = nu as u16;
            cr.vec.dense = true;
            cr.vec.sel = ptr::null_mut();
        } else if cr.jtype {
            let buf = ensure_col_buf(s, c, &mut *err);
            return_on_error!(err);
            cr.vec.data = buf;
            fill_type_impl(cr, &*views.add(cr.leaf as usize), offu, nu);
        } else if cr.cls == SAGG_C_DATUM && cr.jmember == 0 {
            let buf = ensure_col_buf(s, c, &mut *err);
            return_on_error!(err);
            cr.vec.data = buf;
            let head = &*views.add(cr.leaf as usize);
            let words = opt_slice(mask, nu.div_ceil(64));
            let _ = sift_r3_rs_f2_agg_fill_datum(cr, head, off, n, sr.batch_cx, words, err);
        } else {
            let rows = if cr.jmember > 0 {
                let buf = ensure_col_buf(s, c, &mut *err);
                return_on_error!(err);
                cr.vec.data = buf;
                fill_member_impl(FillMemberImplArgs {
                    s,
                    c,
                    views,
                    tid,
                    off,
                    n,
                    mask,
                    err,
                })
            } else {
                let cv = &*views.add(cr.leaf as usize);
                let dgen = sift_agg_dict_gen(sr.host, part_gen);
                let eff_mask = if active * 2 < n { mask } else { ptr::null() };
                fill_col_impl(FillColImplArgs {
                    s,
                    c,
                    cv,
                    off: offu,
                    n: nu,
                    part_gen: dgen,
                    mask: eff_mask,
                    can_borrow: part_gen != 0 && cv.xpay.is_null(),
                    err,
                });
                if !err_failed(err) && cr.json {
                    fill_exceptions_impl(s, c, cv, offu, nu, mask, err)
                } else {
                    ptr::null_mut()
                }
            };
            if !err_failed(err) && !rows.is_null() && !raises.is_null() {
                if (*raises).is_null() {
                    *raises = host_alloc_in(
                        sr.batch_cx,
                        (sr.ncols.max(1) as usize) * size_of::<*mut u64>(),
                        8,
                        true,
                    )
                    .cast::<*mut u64>();
                }
                if !(*raises).is_null() {
                    *(*raises).add(i as usize) = rows;
                }
            }
        }
    }
}
pub unsafe extern "C" fn sift_f2_agg_fill_one_col(
    s: *mut CAggScan,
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
        pg_global::call(|eb| {
            fill_one_col_impl(FillOneColImplArgs {
                s,
                i,
                views,
                tid,
                score,
                part_gen,
                off,
                n,
                mask,
                active,
                raises,
                err: eb,
            });
            err_status(eb)
        });
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_scan_fill: sift_pg_base::FnTable<4> = sift_pg_base::FnTable([
    prepare::sift_f2_agg_fold_prepare as *const ::core::ffi::c_void,
    prepare::sift_f2_agg_refuse_nans as *const ::core::ffi::c_void,
    scan::setup::sift_f2_agg_scan_end as *const ::core::ffi::c_void,
    scan::setup::sift_f2_agg_scan_setup as *const ::core::ffi::c_void,
]);
