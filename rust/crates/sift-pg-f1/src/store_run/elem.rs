use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{
    ARRAY_ELEMENT_VALUE, ARRAY_ITER_END, ARRAY_ITER_NULL, SCL_ARRAY, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SCV_F64,
    SCV_I32, SCV_I64, SIFT_ARR_TEXT, SIFT_F1_MAX_ELEM_COLS, SIFT_SRC_DICT_ENTRY, SIFT_SRC_JT_NONE, SIFT_VEC_ALIGN,
    SIFT_VEC_PAD, SVEC_F64, SVEC_I64, SVEC_STRVIEW, SiftAggBatchC, SiftArrayLayoutC, SiftF1ElemBatchC, SiftF1ElemSpecC,
    SiftSrcDictC, SiftSrcUnitC, SiftSrcVecC, SiftStrViewC, col_nwords, rd_filter_types_try,
};
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::table::col::api::SiftArrImg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::pg::NUMERICOID;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_base::pg::{McxtOps, McxtRef};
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
use crate::common::{bit_set, bit_test as bit_at};
#[inline]
unsafe fn src_int(data: *const u8, vtype: c_int, idx: usize) -> i64 {
    if vtype == SCV_I32 {
        i64::from(unsafe { ptr::read_unaligned(data.cast::<i32>().add(idx)) })
    } else {
        unsafe { ptr::read_unaligned(data.cast::<i64>().add(idx)) }
    }
}
pub unsafe fn f1_strview_impl(
    cx: McxtRef<'_>,
    sv: &mut SiftStrViewC,
    dict: &SiftSrcDictC,
    code: u32,
) -> Result<(), SiftError> {
    let mut buf = None;
    let (p_raw, len) = crate::store_run::batch::srcdict_lookup(dict, code, &mut buf)?;
    let p = p_raw as *const u8;
    *sv = SiftStrViewC { len, prefix: [0; 4], u: [0; 8] };
    let l = len as usize;
    let pfx = l.min(4);
    unsafe {
        if pfx > 0 {
            sift_pg_base::guard::copy_opt(p, sv.prefix.as_mut_ptr(), pfx);
        }
        if l > 12 {
            let dst = pg_alloc(cx.as_ptr(), l, 1, false)? as *mut u8;
            sift_pg_base::guard::copy_opt(p, dst, l);
            sv.u = (dst as usize).to_ne_bytes();
        } else if l > 4 {
            sift_pg_base::guard::copy_opt(p.add(4), sv.u.as_mut_ptr(), l - 4);
        }
    }
    Ok(())
}
fn child_holds(l: &SiftSrcLeafC, typ: c_int, kind: bool) -> bool {
    if l.kind != SCL_SCALAR || l.wide || l.scale != 0 || l.typid == NUMERICOID || l.arrhead || l.arrlen != 0 {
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
pub(crate) fn elements_in_layout(lay: &SiftSrcLayoutC, spec: &SiftF1ElemSpecC) -> bool {
    // SAFETY: a layout holds `nleaves` leaves.
    let leaves = unsafe { opt_slice(lay.leaf, lay.nleaves.max(0) as usize) };
    let leaf_at = |leaf: c_int| usize::try_from(leaf).ok().and_then(|at| leaves.get(at));
    let Some(group) = leaf_at(spec.group_leaf).filter(|g| g.parent < 0) else {
        return false;
    };
    if spec.image != 0 {
        let vector = if spec.image == SIFT_ARR_TEXT { SVEC_STRVIEW } else { SVEC_I64 };
        return group.kind == SCL_SCALAR
            && group.vtype == SCV_CODE
            && !group.noimage
            && spec.child_type[0] as u32 == vector;
    }
    let children = 0..spec.nchild.max(0) as usize;
    (group.kind == SCL_ARRAY || group.kind == SCL_OBJECT)
        && !children.is_empty()
        && children.into_iter().all(|c| {
            leaf_at(spec.child_leaf[c])
                .is_some_and(|l| l.parent == spec.group_leaf && child_holds(l, spec.child_type[c], spec.child_kind[c]))
        })
}
pub unsafe fn sift_f1_source_units(base: *const SiftF1SrcC) -> u64 {
    if base.is_null() {
        return 0;
    }
    unsafe { (*base).units_read }
}
pub unsafe extern "C" fn sift_f1_source_elems(base: *mut c_void) -> *const *const SiftF1ElemBatchC {
    if base.is_null() {
        return ptr::null();
    }
    unsafe { core::ptr::addr_of!((*base.cast::<SiftF1SrcC>()).elem_batch).cast() }
}
pub(crate) unsafe fn f1_elems_new_impl(
    cx: McxtRef<'_>,
    spec: &SiftF1ElemSpecC,
    lay: &SiftSrcLayoutC,
) -> Result<*mut SiftF1ElemsC, SiftError> {
    unsafe {
        let e_ptr = alloc_typed_in::<SiftF1ElemsC>(cx.as_ptr(), 1, true)?;
        let e = &mut *e_ptr;
        let leaves = opt_slice(lay.leaf, lay.nleaves.max(0) as usize);
        e.spec = *spec;
        e.group_id = leaves[spec.group_leaf as usize].id;
        for c in 0..(spec.nchild as usize) {
            e.vtype[c] = leaves[spec.child_leaf[c] as usize].vtype;
        }
        Ok(e_ptr)
    }
}
pub(crate) unsafe fn f1_elems_unit_impl(
    e: &mut SiftF1ElemsC,
    rd: &crate::leaf::reader_vtables::SiftF1ReaderOpsC,
    src: *mut u8,
    unit: &SiftSrcUnitC,
    live: *const u64,
    cx: McxtRef<'_>,
) -> Result<(), SiftError> {
    unsafe {
        if !e.spec.none_is_null {
            return Ok(());
        }
        let nw = col_nwords(unit.nrow as usize);
        let bytes = nw * size_of::<u64>();
        let absent = pg_alloc(cx.as_ptr(), bytes, 8, false)? as *mut u64;
        sift_pg_base::guard::copy_opt(live, absent, nw);
        let mut known = false;
        rd_filter_types_try(rd, src, unit, e.group_id, SIFT_SRC_JT_NONE, absent, &mut known)?;
        e.absent = if known { absent } else { ptr::null() };
        Ok(())
    }
}
unsafe fn range_overflows(ovf: *const u64, from: u32, to: u32) -> bool {
    if ovf.is_null() {
        return false;
    }
    let nw = to.div_ceil(64) as usize;
    let words = unsafe { opt_slice(ovf, nw) };
    for w in (from >> 6)..(nw as u32) {
        let lo = from.max(w << 6);
        let bits = words[w as usize] >> (lo & 63);
        if bits != 0 && bits.trailing_zeros() < to - lo {
            return true;
        }
    }
    false
}
unsafe fn range_has_null(isnull: *const u8, from: u32, to: u32) -> bool {
    !isnull.is_null() && unsafe { opt_slice(isnull, to as usize) }[from as usize..to as usize].iter().any(|&b| b != 0)
}
fn range_int_inexact(v: &SiftSrcVecC, bits: u8, from: u32, to: u32) -> bool {
    if bits == 0 {
        return false;
    }
    let isnull = unsafe { opt_slice(v.isnull, to as usize) };
    let mut dummy = 0i64;
    for e in (from as usize)..(to as usize) {
        let fv = unsafe { ptr::read_unaligned(v.data.cast::<f64>().add(e)) };
        if (isnull.is_empty() || isnull[e] == 0)
            && !unsafe { crate::host::sift_unnest_float_int(c_int::from(bits), fv, &mut dummy) }
        {
            return true;
        }
    }
    false
}
unsafe fn row_held(e: &SiftF1ElemsC, group: &SiftSrcVecC, child: &[*const SiftSrcVecC], o: u32) -> bool {
    unsafe {
        let oi = o as usize;
        if !group.isnull.is_null() && opt_slice(group.isnull, oi + 1)[oi] != 0 {
            return e.spec.null_arrays;
        }
        if !group.ovf.is_null() && bit_at(group.ovf, o) {
            return false;
        }
        let eoff = opt_slice(group.eoff, oi + 2);
        let (e0, e1) = (eoff[oi], eoff[oi + 1]);
        for (c, &cptr) in child.iter().enumerate().take(e.spec.nchild as usize) {
            let cv = &*cptr;
            if range_overflows(cv.ovf, e0, e1)
                || ((e.spec.child_kind[c] || e.spec.child_null_raises[c]) && range_has_null(cv.isnull, e0, e1))
                || range_int_inexact(cv, e.spec.child_int_bits[c], e0, e1)
            {
                return false;
            }
        }
        if e.spec.objects {
            for el in (e0 as usize)..(e1 as usize) {
                let empty = child.iter().take(e.spec.nchild as usize).all(|&cptr| {
                    let cv = &*cptr;
                    !cv.isnull.is_null() && opt_slice(cv.isnull, e1 as usize)[el] != 0
                });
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
    if (typ as u32) == SVEC_STRVIEW { size_of::<SiftStrViewC>() } else { size_of::<i64>() }
}
unsafe fn put_value(
    e: &SiftF1ElemsC,
    c: usize,
    v: &SiftSrcVecC,
    src: u32,
    data: *mut SiftStrViewC,
    dst: u32,
    cx: McxtRef<'_>,
) -> Result<(), SiftError> {
    unsafe {
        if e.spec.child_kind[c] {
            ptr::write_unaligned(data.cast::<i64>().add(dst as usize), ARRAY_ELEMENT_VALUE);
            return Ok(());
        }
        match e.spec.child_type[c] as u32 {
            SVEC_F64 => {
                let fv = ptr::read_unaligned(v.data.cast::<f64>().add(src as usize));
                if e.spec.child_int_bits[c] == 0 {
                    ptr::write_unaligned(data.cast::<f64>().add(dst as usize), fv);
                } else {
                    let _ = crate::host::sift_unnest_float_int(
                        c_int::from(e.spec.child_int_bits[c]),
                        fv,
                        (data as *mut i64).add(dst as usize),
                    );
                }
            }
            SVEC_STRVIEW => {
                let code = ptr::read_unaligned(v.data.cast::<u32>().add(src as usize));
                let sv = &mut *data.add(dst as usize);
                f1_strview_impl(cx, sv, &*v.dict, code)?;
            }
            _ => {
                ptr::write_unaligned(data.cast::<i64>().add(dst as usize), src_int(v.data, e.vtype[c], src as usize));
            }
        }
        Ok(())
    }
}
fn image_open(
    e: &SiftF1ElemsC,
    head: &SiftSrcVecC,
    o: u32,
    a: &mut SiftArrImg,
    buf: &mut Option<[c_char; SIFT_SRC_DICT_ENTRY]>,
) -> Result<bool, SiftError> {
    unsafe {
        let (code, dict) = (ptr::read_unaligned(head.data.cast::<u32>().add(o as usize)), &*head.dict);
        let (p_raw, len) = crate::store_run::batch::srcdict_lookup(dict, code, buf)?;
        let p = p_raw as *const u8;
        let not_ovf = head.ovf.is_null() || !bit_at(head.ovf, o);
        Ok(not_ovf && crate::table::col::api::sift_arr_img_open(a, e.spec.image, p, len))
    }
}
unsafe fn put_image(
    e: &SiftF1ElemsC,
    a: &mut SiftArrImg,
    mut at: u32,
    data: *mut SiftStrViewC,
    valid: *mut u64,
    cx: McxtRef<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        loop {
            let mut ep = ptr::null();
            let mut elen: u32 = 0;
            let mut v: i64 = 0;
            let step = crate::table::col::api::sift_arr_img_next(a, &mut ep, &mut elen, &mut v) as i32;
            if step <= ARRAY_ITER_END {
                return Ok(step == ARRAY_ITER_END);
            }
            if step != ARRAY_ITER_NULL {
                bit_set(valid, at);
                if e.spec.image != SIFT_ARR_TEXT {
                    ptr::write_unaligned(data.cast::<i64>().add(at as usize), v);
                } else {
                    let l = elen as usize;
                    let mut sv = SiftStrViewC { len: elen, prefix: [0; 4], u: [0; 8] };
                    let pfx = l.min(4);
                    if pfx > 0 {
                        sift_pg_base::guard::copy_opt(ep, sv.prefix.as_mut_ptr(), pfx);
                    }
                    if l > 12 {
                        let dst = pg_alloc(cx.as_ptr(), l, 1, false)? as *mut u8;
                        sift_pg_base::guard::copy_opt(ep, dst, l);
                        sv.u = (dst as usize).to_ne_bytes();
                    } else if l > 4 {
                        sift_pg_base::guard::copy_opt(ep.add(4), sv.u.as_mut_ptr(), l - 4);
                    }
                    *(data as *mut SiftStrViewC).add(at as usize) = sv;
                }
            }
            at += 1;
        }
    }
}
unsafe fn elems_batch(
    e: &mut SiftF1ElemsC,
    group: &SiftSrcVecC,
    child: &[*const SiftSrcVecC],
    ords: &[u32],
    mask: *const u64,
    cx: McxtRef<'_>,
) -> Result<*const SiftF1ElemBatchC, SiftError> {
    unsafe {
        let n = ords.len();
        e.poison = [0; SIFT_VEC_WORDS];
        e.doc_valid = [0; SIFT_VEC_WORDS];
        let mut total: u32 = 0;
        if e.spec.image != 0 {
            let mut buf = None;
            let mut a = SiftArrImg::default();
            for (j, &ord) in ords.iter().enumerate() {
                e.offsets[j] = total;
                e.lengths[j] = 0;
                let oi = ord as usize;
                let skip = (!mask.is_null() && !bit_at(mask, j as u32))
                    || (!group.isnull.is_null()
                        && opt_slice(group.isnull, oi + 1)[oi] != 0
                        && (group.ovf.is_null() || !bit_at(group.ovf, ord)));
                if skip {
                    continue;
                }
                if !image_open(e, group, ord, &mut a, &mut buf)? {
                    bit_set(e.poison.as_mut_ptr(), j as u32);
                    continue;
                }
                bit_set(e.doc_valid.as_mut_ptr(), j as u32);
                e.lengths[j] = a.nitems;
                total += a.nitems;
            }
            e.offsets[n] = total;
            let data_bytes = (total.max(1) as usize) * cell_size(e.spec.child_type[0]) + SIFT_VEC_PAD;
            let valid_bytes = ((total as usize).div_ceil(64) + 1) * size_of::<u64>();
            let data = pg_alloc(cx.as_ptr(), data_bytes, SIFT_VEC_ALIGN, true)?;
            let valid = pg_alloc(cx.as_ptr(), valid_bytes, 8, true)? as *mut u64;
            for (j, &ord) in ords.iter().enumerate() {
                if bit_at(e.doc_valid.as_ptr(), j as u32) {
                    let ok = image_open(e, group, ord, &mut a, &mut buf)?
                        && put_image(e, &mut a, e.offsets[j], data.cast(), valid, cx)?;
                    if !ok {
                        bit_set(e.poison.as_mut_ptr(), j as u32);
                    }
                }
            }
            e.out.child_data[0] = data.cast();
            e.out.child_valid[0] = valid;
        } else {
            for (j, &ord) in ords.iter().enumerate() {
                e.offsets[j] = total;
                e.lengths[j] = 0;
                if !mask.is_null() && !bit_at(mask, j as u32) {
                    continue;
                }
                if group.eoff.is_null() || !row_held(e, group, child, ord) {
                    if e.absent.is_null() || !bit_at(e.absent, ord) {
                        bit_set(e.poison.as_mut_ptr(), j as u32);
                    }
                    continue;
                }
                let oi = ord as usize;
                if !group.isnull.is_null() && opt_slice(group.isnull, oi + 1)[oi] != 0 {
                    continue;
                }
                bit_set(e.doc_valid.as_mut_ptr(), j as u32);
                let eoff = opt_slice(group.eoff, oi + 2);
                let len = eoff[oi + 1] - eoff[oi];
                e.lengths[j] = len;
                total += len;
            }
            e.offsets[n] = total;
            let mut data = [ptr::null_mut(); SIFT_F1_MAX_ELEM_COLS];
            let mut valid = [ptr::null_mut::<u64>(); SIFT_F1_MAX_ELEM_COLS];
            let nchild = e.spec.nchild as usize;
            for c in 0..nchild {
                let w = cell_size(e.spec.child_type[c]);
                let data_bytes = (total.max(1) as usize) * w + SIFT_VEC_PAD;
                let valid_bytes = ((total as usize).div_ceil(64) + 1) * size_of::<u64>();
                data[c] = pg_alloc(cx.as_ptr(), data_bytes, SIFT_VEC_ALIGN, true)?.cast();
                valid[c] = pg_alloc(cx.as_ptr(), valid_bytes, 8, true)? as *mut u64;
                e.out.child_data[c] = data[c];
                e.out.child_valid[c] = valid[c];
            }
            for (j, &ord) in ords.iter().enumerate() {
                if bit_at(e.doc_valid.as_ptr(), j as u32) {
                    let oi = ord as usize;
                    let eoff = opt_slice(group.eoff, oi + 2);
                    let (e0, cnt) = (eoff[oi], eoff[oi + 1] - eoff[oi]);
                    let at = e.offsets[j];
                    for c in 0..nchild {
                        let cv = &*child[c];
                        let cv_nulls = opt_slice(cv.isnull, (e0 + cnt) as usize);
                        for k in 0..cnt {
                            let src = e0 + k;
                            if !cv_nulls.is_empty() && cv_nulls[src as usize] != 0 {
                                continue;
                            }
                            bit_set(valid[c], at + k);
                            put_value(e, c, cv, src, data[c].cast(), at + k, cx)?;
                        }
                    }
                }
            }
        }
        for b in 0..=(n / 64) {
            e.blocks[b] = e.offsets[(b * 64).min(n)];
        }
        e.out.layout = SiftArrayLayoutC {
            n_parents: n as i32,
            n_elems: total,
            block_elem_off: e.blocks.as_ptr(),
            lengths: e.lengths.as_ptr(),
            offsets: e.offsets.as_ptr(),
        };
        e.out.poison = e.poison.as_ptr();
        e.out.doc_valid = e.doc_valid.as_ptr();
        Ok(&e.out as *const SiftF1ElemBatchC)
    }
}
pub(crate) unsafe fn f1_src_fill_elems_impl(s: *mut SiftF1SrcC, b: &SiftAggBatchC) -> Result<(), SiftError> {
    unsafe {
        let sp = &mut *s;
        let (nelem, batch_cx) = (sp.nelem as usize, McxtRef::from_raw(sp.batch_cx));
        let mut child = [ptr::null::<SiftSrcVecC>(); SIFT_F1_MAX_ELEM_COLS];
        for a in 0..nelem {
            let se = sp.elem[a];
            let nchild = se.nchild as usize;
            for (c, slot) in child.iter_mut().enumerate().take(nchild) {
                *slot = &sp.read_vec[se.child[c] as usize];
            }
            let batch_ptr = elems_batch(
                &mut *(se.elems as *mut SiftF1ElemsC),
                &sp.read_vec[se.group as usize],
                &child[..nchild],
                &sp.ords[..usize::from(b.n)],
                b.mask,
                batch_cx,
            )?;
            sp.elem_batch[a] = batch_ptr;
        }
        Ok(())
    }
}
