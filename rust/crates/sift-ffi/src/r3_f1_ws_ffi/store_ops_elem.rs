//! Live C-ABI cutover for `src/col/f1/store_ops_elem.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::pg::NUMERICOID;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftArrImg;
use crate::ffi_guard;
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::r3_f1_ws_ffi::abi::{
    SCL_ARRAY, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64, SIFT_ARR_END,
    SIFT_ARR_NULL, SIFT_ARR_TEXT, SIFT_ELEM_KIND_VALUE, SIFT_F1_MAX_ELEM_COLS, SIFT_SRC_DICT_ENTRY,
    SIFT_SRC_JT_NONE, SIFT_VEC_ALIGN, SIFT_VEC_PAD, SVEC_F64, SVEC_I64, SVEC_STRVIEW,
    SiftAggBatchC, SiftArrayLayoutC, SiftF1ElemBatchC, SiftF1ElemSpecC, SiftSrcDictC, SiftSrcUnitC,
    SiftSrcVecC, SiftStrViewC, col_nwords, r3_a_arr_img_next, r3_a_arr_img_open,
    r3_a_rd_filter_types_try, r3_a_unnest_float_int,
};
use crate::r3_f1_ws_ffi::abi_src::SiftF1SrcC;
use crate::r3_f1_ws_ffi::pg_alloc;

/// Opaque Rust-owned C-ABI struct for `SiftF1Elems`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftF1ElemsC {
    spec: SiftF1ElemSpecC,
    group_id: c_int,
    absent: *const u64,
    vtype: [c_int; SIFT_F1_MAX_ELEM_COLS],
    out: SiftF1ElemBatchC,
    offsets: [u32; SIFT_VEC_LEN + 1],
    lengths: [u32; SIFT_VEC_LEN],
    blocks: [u32; SIFT_VEC_WORDS + 1],
    poison: [u64; SIFT_VEC_WORDS],
    doc_valid: [u64; SIFT_VEC_WORDS],
}

#[inline]
unsafe fn bit_at(bits: *const u64, i: u32) -> bool {
    // SAFETY: `bits` holds bit `i`.
    unsafe { (((*bits.add((i >> 6) as usize)) >> (i & 63)) & 1) != 0 }
}

#[inline]
unsafe fn bit_set(bits: *mut u64, i: u32) {
    // SAFETY: `bits` holds bit `i`.
    unsafe { *bits.add((i >> 6) as usize) |= 1u64 << (i & 63) };
}

#[inline]
unsafe fn src_int(data: *const c_void, vtype: c_int, idx: usize) -> i64 {
    if vtype == SCV_I32 {
        // SAFETY: `data` holds `i32` entries.
        i64::from(unsafe { *(data as *const i32).add(idx) })
    } else {
        // SAFETY: `data` holds `i64` entries.
        unsafe { *(data as *const i64).add(idx) }
    }
}

pub(crate) unsafe fn f1_strview_impl(
    cx: *mut HostMemCtx,
    sv: &mut SiftStrViewC,
    dict: &SiftSrcDictC,
    code: u32,
) -> Result<(), SiftError> {
    let mut buf: [c_char; SIFT_SRC_DICT_ENTRY] = [0; SIFT_SRC_DICT_ENTRY];
    // SAFETY: `dict` and `code` are valid.
    let (p_raw, len) = unsafe { super::store_ops_batch::srcdict_lookup(dict, code, &mut buf)? };
    let p = p_raw as *const u8;
    *sv = SiftStrViewC {
        len,
        prefix: [0; 4],
        u: [0; 8],
    };
    let l = len as usize;
    let pfx = l.min(4);
    // SAFETY: `p` is valid for `l` bytes.
    unsafe {
        if pfx > 0 {
            ptr::copy_nonoverlapping(p, sv.prefix.as_mut_ptr(), pfx);
        }
        if l > 12 {
            let dst = pg_alloc(cx, l, 1, false)? as *mut u8;
            ptr::copy_nonoverlapping(p, dst, l);
            sv.u = (dst as usize).to_ne_bytes();
        } else if l > 4 {
            ptr::copy_nonoverlapping(p.add(4), sv.u.as_mut_ptr(), l - 4);
        }
    }
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_strview(
    cx: *mut HostMemCtx,
    sv: *mut SiftStrViewC,
    dict: *const SiftSrcDictC,
    code: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { f1_strview_impl(cx, &mut *sv, &*dict, code) }
    })
}

fn child_holds(l: &SiftSrcLeafC, typ: c_int, kind: bool) -> bool {
    if l.kind != SCL_SCALAR
        || l.wide
        || l.scale != 0
        || l.typid == NUMERICOID
        || l.arrhead
        || l.arrlen != 0
    {
        return false;
    }
    if kind {
        return (typ as u32) == SVEC_I64;
    }
    match typ as u32 {
        SVEC_I64 => l.vtype == SCV_I32 || l.vtype == SCV_I64,
        SVEC_F64 => l.vtype == SCV_F64,
        SVEC_STRVIEW => l.vtype == SCV_CODE,
        _ => false,
    }
}

/// Direct infallible C-ABI export of `sift_f1_elem_spec`.
///
/// # Safety
/// `lay`, `child_leaf`, `child_type`, `out` must be valid pointers; `child_kind` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_elem_spec(
    lay: *const SiftSrcLayoutC,
    group_leaf: c_int,
    nchild: c_int,
    child_leaf: *const c_int,
    child_type: *const c_int,
    child_kind: *const bool,
    out: *mut SiftF1ElemSpecC,
) -> bool {
    // SAFETY: `lay` is valid.
    let lay_ref = unsafe { &*lay };
    if group_leaf < 0
        || group_leaf >= lay_ref.nleaves
        || nchild < 1
        || nchild as usize > SIFT_F1_MAX_ELEM_COLS
    {
        return false;
    }
    // SAFETY: `group_leaf` is in bounds.
    let g = unsafe { &*lay_ref.leaf.add(group_leaf as usize) };
    if (g.kind != SCL_ARRAY && g.kind != SCL_OBJECT) || g.parent >= 0 {
        return false;
    }
    // SAFETY: zero-init `out`.
    unsafe { ptr::write_bytes(out, 0, 1) };
    // SAFETY: `out` is valid.
    let o = unsafe { &mut *out };
    o.group_leaf = group_leaf;
    o.nchild = nchild;
    for c in 0..(nchild as usize) {
        // SAFETY: `child_leaf`, `child_type`, and optional `child_kind` hold `nchild` entries.
        unsafe {
            let cl = *child_leaf.add(c);
            let ct = *child_type.add(c);
            let ck = !child_kind.is_null() && *child_kind.add(c);
            if cl < 0
                || cl >= lay_ref.nleaves
                || (*lay_ref.leaf.add(cl as usize)).parent != group_leaf
                || !child_holds(&*lay_ref.leaf.add(cl as usize), ct, ck)
            {
                return false;
            }
            o.child_leaf[c] = cl;
            o.child_type[c] = ct;
            o.child_kind[c] = ck;
        }
    }
    true
}

/// Direct infallible C-ABI export of `sift_f1_image_spec`.
///
/// # Safety
/// `lay` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_image_spec(
    lay: *const SiftSrcLayoutC,
    leaf: c_int,
    kind: u32,
    typ: c_int,
    out: *mut SiftF1ElemSpecC,
) -> bool {
    // SAFETY: `lay` is valid.
    let lay_ref = unsafe { &*lay };
    if leaf < 0 || leaf >= lay_ref.nleaves {
        return false;
    }
    // SAFETY: `leaf` is in bounds.
    let l = unsafe { &*lay_ref.leaf.add(leaf as usize) };
    let want_type = if kind == SIFT_ARR_TEXT {
        SVEC_STRVIEW
    } else {
        SVEC_I64
    };
    if l.kind != SCL_SCALAR
        || l.parent >= 0
        || l.vtype != SCV_CODE
        || l.noimage
        || (typ as u32) != want_type
    {
        return false;
    }
    // SAFETY: zero-init `out`.
    unsafe { ptr::write_bytes(out, 0, 1) };
    // SAFETY: `out` is valid.
    let o = unsafe { &mut *out };
    o.image = kind;
    o.group_leaf = leaf;
    o.nchild = 1;
    o.child_leaf[0] = leaf;
    o.child_type[0] = typ;
    true
}

/// Direct infallible C-ABI export of `sift_f1_source_units`.
///
/// # Safety
/// `base` must be a valid `SiftF1Src*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_source_units(base: *const c_void) -> u64 {
    // SAFETY: `base` points to a valid `SiftF1Src`.
    unsafe { (*(base as *const SiftF1SrcC)).units_read }
}

/// Direct infallible C-ABI export of `sift_f1_source_elems`.
///
/// # Safety
/// `base` must be a valid `SiftF1Src*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_source_elems(base: *mut c_void) -> *const *const SiftF1ElemBatchC {
    // SAFETY: `base` points to a valid `SiftF1Src`.
    unsafe { core::ptr::addr_of!((*(base as *const SiftF1SrcC)).elem_batch).cast() }
}

pub(crate) unsafe fn f1_elems_new_impl(
    cx: *mut HostMemCtx,
    spec: &SiftF1ElemSpecC,
    lay: &SiftSrcLayoutC,
) -> Result<*mut SiftF1ElemsC, SiftError> {
    // SAFETY: allocates in `cx`.
    let e = unsafe { pg_alloc(cx, size_of::<SiftF1ElemsC>(), 8, true)? } as *mut SiftF1ElemsC;
    // SAFETY: `e` was just allocated; leaf indices in `spec` are valid.
    unsafe {
        (*e).spec = *spec;
        (*e).group_id = (*lay.leaf.add(spec.group_leaf as usize)).id;
        for c in 0..(spec.nchild as usize) {
            (*e).vtype[c] = (*lay.leaf.add(spec.child_leaf[c] as usize)).vtype;
        }
    }
    Ok(e)
}

pub(crate) unsafe fn f1_elems_unit_impl(
    e: &mut SiftF1ElemsC,
    rd: *const c_void,
    src: *mut c_void,
    unit: &SiftSrcUnitC,
    live: *const u64,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    if !e.spec.none_is_null {
        return Ok(());
    }
    let nw = col_nwords(unit.nrow as usize);
    let bytes = nw * size_of::<u64>();
    // SAFETY: allocates in `cx` and copies `live`.
    let absent = unsafe { pg_alloc(cx, bytes, 8, false)? } as *mut u64;
    // SAFETY: `live` and `absent` hold `nw` words.
    unsafe { ptr::copy_nonoverlapping(live, absent, nw) };
    let mut known = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `rd`, `src`, `unit`, `absent`, `known`, `eb` are valid.
        unsafe {
            r3_a_rd_filter_types_try(
                rd,
                src,
                unit,
                e.group_id,
                SIFT_SRC_JT_NONE,
                absent,
                &mut known,
                eb,
            )
        }
    })?;
    e.absent = if known { absent } else { ptr::null() };
    Ok(())
}

unsafe fn range_overflows(ovf: *const u64, from: u32, to: u32) -> bool {
    if ovf.is_null() {
        return false;
    }
    let mut i = from;
    while i < to {
        let w = (i >> 6) as usize;
        // SAFETY: `ovf` covers `[from, to)`.
        let bits = unsafe { *ovf.add(w) } >> (i & 63);
        let span = 64 - (i & 63);
        if bits != 0 && bits.trailing_zeros() < to - i {
            return true;
        }
        i += span.min(to - i);
    }
    false
}

unsafe fn range_has_null(isnull: *const u8, from: u32, to: u32) -> bool {
    if isnull.is_null() {
        return false;
    }
    for i in from..to {
        // SAFETY: `isnull` covers `[from, to)`.
        if unsafe { *isnull.add(i as usize) } != 0 {
            return true;
        }
    }
    false
}

unsafe fn range_int_inexact(v: &SiftSrcVecC, bits: u8, from: u32, to: u32) -> bool {
    if bits == 0 {
        return false;
    }
    let fdata = v.data as *const f64;
    let mut dummy: i64 = 0;
    for e in from..to {
        // SAFETY: `v.isnull` and `v.data` cover `[from, to)`.
        unsafe {
            if (v.isnull.is_null() || *v.isnull.add(e as usize) == 0)
                && !r3_a_unnest_float_int(c_int::from(bits), *fdata.add(e as usize), &mut dummy)
            {
                return true;
            }
        }
    }
    false
}

unsafe fn row_held(
    e: &SiftF1ElemsC,
    group: &SiftSrcVecC,
    child: &[*const SiftSrcVecC],
    o: u32,
) -> bool {
    // SAFETY: `group` and `child` arrays cover row `o` and its elements.
    unsafe {
        if !group.isnull.is_null() && *group.isnull.add(o as usize) != 0 {
            return e.spec.null_arrays;
        }
        if !group.ovf.is_null() && bit_at(group.ovf, o) {
            return false;
        }
        let e0 = *group.eoff.add(o as usize);
        let e1 = *group.eoff.add(o as usize + 1);
        for (c, &cptr) in child.iter().enumerate().take(e.spec.nchild as usize) {
            let cv = &*cptr;
            if range_overflows(cv.ovf, e0, e1)
                || ((e.spec.child_kind[c] || e.spec.child_null_raises[c])
                    && range_has_null(cv.isnull, e0, e1))
                || range_int_inexact(cv, e.spec.child_int_bits[c], e0, e1)
            {
                return false;
            }
        }
        if e.spec.objects {
            for el in e0..e1 {
                let mut empty = true;
                for &cptr in child.iter().take(e.spec.nchild as usize) {
                    let cv = &*cptr;
                    if cv.isnull.is_null() || *cv.isnull.add(el as usize) == 0 {
                        empty = false;
                        break;
                    }
                }
                if empty {
                    return false;
                }
            }
        }
        true
    }
}

#[inline]
const fn cell_size(typ: c_int) -> usize {
    if (typ as u32) == SVEC_STRVIEW {
        size_of::<SiftStrViewC>()
    } else {
        size_of::<i64>()
    }
}

unsafe fn put_value(
    e: &SiftF1ElemsC,
    c: usize,
    v: &SiftSrcVecC,
    src: u32,
    data: *mut c_void,
    dst: u32,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    if e.spec.child_kind[c] {
        // SAFETY: `data` holds `i64` entries.
        unsafe { *(data as *mut i64).add(dst as usize) = SIFT_ELEM_KIND_VALUE };
        return Ok(());
    }
    match e.spec.child_type[c] as u32 {
        SVEC_F64 => {
            // SAFETY: `v.data` holds `f64` entries.
            let fv = unsafe { *(v.data as *const f64).add(src as usize) };
            if e.spec.child_int_bits[c] == 0 {
                // SAFETY: `data` holds `f64` entries.
                unsafe { *(data as *mut f64).add(dst as usize) = fv };
            } else {
                // SAFETY: `data` holds `i64` entries.
                unsafe {
                    let _ = r3_a_unnest_float_int(
                        c_int::from(e.spec.child_int_bits[c]),
                        fv,
                        (data as *mut i64).add(dst as usize),
                    );
                }
            }
        }
        SVEC_STRVIEW => {
            // SAFETY: `v.data` holds `u32` codes and `data` holds `SiftStrViewC`.
            unsafe {
                let code = *(v.data as *const u32).add(src as usize);
                let sv = &mut *(data as *mut SiftStrViewC).add(dst as usize);
                f1_strview_impl(cx, sv, &*v.dict, code)?;
            }
        }
        _ => {
            // SAFETY: `v.data` holds integers of `e.vtype[c]` and `data` holds `i64`.
            unsafe {
                *(data as *mut i64).add(dst as usize) = src_int(v.data, e.vtype[c], src as usize);
            }
        }
    }
    Ok(())
}

unsafe fn image_open(
    e: &SiftF1ElemsC,
    head: &SiftSrcVecC,
    o: u32,
    a: &mut SiftArrImg,
    buf: &mut [c_char; SIFT_SRC_DICT_ENTRY],
) -> Result<bool, SiftError> {
    // SAFETY: `head.data` holds `u32` codes.
    let code = unsafe { *(head.data as *const u32).add(o as usize) };
    // SAFETY: `head.dict` is valid.
    let dict = unsafe { &*head.dict };
    // SAFETY: `dict` and `code` are valid.
    let (p_raw, len) = unsafe { super::store_ops_batch::srcdict_lookup(dict, code, buf)? };
    let p = p_raw as *const u8;
    // SAFETY: `head.ovf` is null or valid for `o`.
    let not_ovf = head.ovf.is_null() || !unsafe { bit_at(head.ovf, o) };
    // SAFETY: `a`, `p` are valid.
    Ok(not_ovf && unsafe { r3_a_arr_img_open(a, e.spec.image, p, len) })
}

unsafe fn put_image(
    e: &SiftF1ElemsC,
    a: &mut SiftArrImg,
    mut at: u32,
    data: *mut c_void,
    valid: *mut u64,
    cx: *mut HostMemCtx,
) -> Result<bool, SiftError> {
    loop {
        let mut ep: *const u8 = ptr::null();
        let mut elen: u32 = 0;
        let mut v: i64 = 0;
        // SAFETY: `a` is initialized.
        let step = unsafe { r3_a_arr_img_next(a, &mut ep, &mut elen, &mut v) };
        if step <= SIFT_ARR_END {
            return Ok(step == SIFT_ARR_END);
        }
        if step != SIFT_ARR_NULL {
            // SAFETY: `valid` covers `at`.
            unsafe { bit_set(valid, at) };
            if e.spec.image != SIFT_ARR_TEXT {
                // SAFETY: `data` holds `i64` entries.
                unsafe { *(data as *mut i64).add(at as usize) = v };
            } else {
                let l = elen as usize;
                let mut sv = SiftStrViewC {
                    len: elen,
                    prefix: [0; 4],
                    u: [0; 8],
                };
                // SAFETY: `ep` is valid for `l` bytes.
                unsafe {
                    let pfx = l.min(4);
                    if pfx > 0 {
                        ptr::copy_nonoverlapping(ep, sv.prefix.as_mut_ptr(), pfx);
                    }
                    if l > 12 {
                        let dst = pg_alloc(cx, l, 1, false)? as *mut u8;
                        ptr::copy_nonoverlapping(ep, dst, l);
                        sv.u = (dst as usize).to_ne_bytes();
                    } else if l > 4 {
                        ptr::copy_nonoverlapping(ep.add(4), sv.u.as_mut_ptr(), l - 4);
                    }
                    *(data as *mut SiftStrViewC).add(at as usize) = sv;
                }
            }
        }
        at += 1;
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn elems_batch(
    e: &mut SiftF1ElemsC,
    group: &SiftSrcVecC,
    child: &[*const SiftSrcVecC],
    ords: *const u32,
    n: usize,
    mask: *const u64,
    cx: *mut HostMemCtx,
) -> Result<*const SiftF1ElemBatchC, SiftError> {
    e.poison = [0; SIFT_VEC_WORDS];
    e.doc_valid = [0; SIFT_VEC_WORDS];
    let mut total: u32 = 0;

    if e.spec.image != 0 {
        let mut buf: [c_char; SIFT_SRC_DICT_ENTRY] = [0; SIFT_SRC_DICT_ENTRY];
        // SAFETY: zero-init `SiftArrImg`.
        let mut a: SiftArrImg = unsafe { core::mem::zeroed() };
        for j in 0..n {
            e.offsets[j] = total;
            e.lengths[j] = 0;
            // SAFETY: `ords[j]` and optional `mask` are valid.
            let skip = unsafe {
                (!mask.is_null() && !bit_at(mask, j as u32))
                    || (!group.isnull.is_null()
                        && *group.isnull.add(*ords.add(j) as usize) != 0
                        && (group.ovf.is_null() || !bit_at(group.ovf, *ords.add(j))))
            };
            if skip {
                continue;
            }
            // SAFETY: `ords[j]` is valid.
            let ord = unsafe { *ords.add(j) };
            // SAFETY: opens array image.
            if !unsafe { image_open(e, group, ord, &mut a, &mut buf)? } {
                // SAFETY: `j < SIFT_VEC_LEN`.
                unsafe { bit_set(e.poison.as_mut_ptr(), j as u32) };
                continue;
            }
            // SAFETY: `j < SIFT_VEC_LEN`.
            unsafe { bit_set(e.doc_valid.as_mut_ptr(), j as u32) };
            e.lengths[j] = a.nitems;
            total += a.nitems;
        }
        e.offsets[n] = total;
        let data_bytes = (total.max(1) as usize) * cell_size(e.spec.child_type[0]) + SIFT_VEC_PAD;
        let valid_bytes = ((total as usize).div_ceil(64) + 1) * size_of::<u64>();
        // SAFETY: allocates aligned buffers in `cx`.
        let data = unsafe { pg_alloc(cx, data_bytes, SIFT_VEC_ALIGN, true)? };
        // SAFETY: allocates valid bitmap in `cx`.
        let valid = unsafe { pg_alloc(cx, valid_bytes, 8, true)? } as *mut u64;
        for j in 0..n {
            // SAFETY: `j < SIFT_VEC_LEN`.
            if unsafe { bit_at(e.doc_valid.as_ptr(), j as u32) } {
                // SAFETY: `ords[j]` is valid.
                let ord = unsafe { *ords.add(j) };
                // SAFETY: decodes elements into `data`/`valid`.
                let ok = unsafe {
                    image_open(e, group, ord, &mut a, &mut buf)?
                        && put_image(e, &mut a, e.offsets[j], data, valid, cx)?
                };
                if !ok {
                    // SAFETY: `j < SIFT_VEC_LEN`.
                    unsafe { bit_set(e.poison.as_mut_ptr(), j as u32) };
                }
            }
        }
        e.out.child_data[0] = data;
        e.out.child_valid[0] = valid;
    } else {
        for j in 0..n {
            e.offsets[j] = total;
            e.lengths[j] = 0;
            // SAFETY: optional `mask` covers `j`.
            if !mask.is_null() && !unsafe { bit_at(mask, j as u32) } {
                continue;
            }
            // SAFETY: `ords[j]` is valid.
            let ord = unsafe { *ords.add(j) };
            // SAFETY: `group` and `child` are valid.
            if group.eoff.is_null() || !unsafe { row_held(e, group, child, ord) } {
                // SAFETY: `e.absent` is null or covers `ord`.
                if e.absent.is_null() || !unsafe { bit_at(e.absent, ord) } {
                    // SAFETY: `j < SIFT_VEC_LEN`.
                    unsafe { bit_set(e.poison.as_mut_ptr(), j as u32) };
                }
                continue;
            }
            // SAFETY: `group.isnull` is null or covers `ord`.
            if !group.isnull.is_null() && unsafe { *group.isnull.add(ord as usize) } != 0 {
                continue;
            }
            // SAFETY: `j < SIFT_VEC_LEN` and `group.eoff` covers `ord + 1`.
            unsafe {
                bit_set(e.doc_valid.as_mut_ptr(), j as u32);
                let len = *group.eoff.add(ord as usize + 1) - *group.eoff.add(ord as usize);
                e.lengths[j] = len;
                total += len;
            }
        }
        e.offsets[n] = total;
        let mut data = [ptr::null_mut::<c_void>(); SIFT_F1_MAX_ELEM_COLS];
        let mut valid = [ptr::null_mut::<u64>(); SIFT_F1_MAX_ELEM_COLS];
        let nchild = e.spec.nchild as usize;
        for c in 0..nchild {
            let w = cell_size(e.spec.child_type[c]);
            let data_bytes = (total.max(1) as usize) * w + SIFT_VEC_PAD;
            let valid_bytes = ((total as usize).div_ceil(64) + 1) * size_of::<u64>();
            // SAFETY: allocates in `cx`.
            data[c] = unsafe { pg_alloc(cx, data_bytes, SIFT_VEC_ALIGN, true)? };
            // SAFETY: allocates in `cx`.
            valid[c] = unsafe { pg_alloc(cx, valid_bytes, 8, true)? } as *mut u64;
            e.out.child_data[c] = data[c];
            e.out.child_valid[c] = valid[c];
        }
        for j in 0..n {
            // SAFETY: `j < SIFT_VEC_LEN`.
            if unsafe { bit_at(e.doc_valid.as_ptr(), j as u32) } {
                // SAFETY: `ords[j]` and `group.eoff` are valid.
                let (e0, cnt) = unsafe {
                    let ord = *ords.add(j) as usize;
                    let start = *group.eoff.add(ord);
                    (start, *group.eoff.add(ord + 1) - start)
                };
                let at = e.offsets[j];
                for c in 0..nchild {
                    // SAFETY: `child[c]` is valid.
                    let cv = unsafe { &*child[c] };
                    for k in 0..cnt {
                        let src = e0 + k;
                        // SAFETY: `cv.isnull` is null or covers `src`.
                        if !cv.isnull.is_null() && unsafe { *cv.isnull.add(src as usize) } != 0 {
                            continue;
                        }
                        // SAFETY: `valid[c]` covers `at + k`.
                        unsafe {
                            bit_set(valid[c], at + k);
                            put_value(e, c, cv, src, data[c], at + k, cx)?;
                        }
                    }
                }
            }
        }
    }

    for b in 0..=(n / 64) {
        e.blocks[b] = e.offsets[(b * 64).min(n)];
    }
    e.out.layout = SiftArrayLayoutC {
        n_parents: n as c_int,
        n_elems: total,
        block_elem_off: e.blocks.as_ptr(),
        lengths: e.lengths.as_ptr(),
        offsets: e.offsets.as_ptr(),
    };
    e.out.poison = e.poison.as_ptr();
    e.out.doc_valid = e.doc_valid.as_ptr();
    Ok(&e.out as *const SiftF1ElemBatchC)
}

pub(crate) unsafe fn f1_src_fill_elems_impl(
    s: *mut c_void,
    b: &SiftAggBatchC,
) -> Result<(), SiftError> {
    let sp = s as *mut SiftF1SrcC;
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    let (nelem, batch_cx, read_vec, ords) = unsafe {
        (
            (*sp).nelem as usize,
            (*sp).batch_cx,
            core::ptr::addr_of!((*sp).read_vec).cast::<SiftSrcVecC>(),
            core::ptr::addr_of!((*sp).ords).cast::<u32>(),
        )
    };
    let mut child = [ptr::null::<SiftSrcVecC>(); SIFT_F1_MAX_ELEM_COLS];
    for a in 0..nelem {
        // SAFETY: `a < nelem <= SIFT_F1_MAX_ELEM_ARRAYS`.
        let se = unsafe { (*sp).elem[a] };
        let nchild = se.nchild as usize;
        for (c, slot) in child.iter_mut().enumerate().take(nchild) {
            // SAFETY: `se.child[c]` indexes `read_vec`.
            *slot = unsafe { read_vec.add(se.child[c] as usize) };
        }
        // SAFETY: `se.elems` and `read_vec[se.group]` are valid.
        let batch_ptr = unsafe {
            elems_batch(
                &mut *(se.elems as *mut SiftF1ElemsC),
                &*read_vec.add(se.group as usize),
                &child[..nchild],
                ords,
                usize::from(b.n),
                b.mask,
                batch_cx,
            )?
        };
        // SAFETY: `sp` is valid and `a < SIFT_F1_MAX_ELEM_ARRAYS`.
        unsafe { (*sp).elem_batch[a] = batch_ptr };
    }
    Ok(())
}
