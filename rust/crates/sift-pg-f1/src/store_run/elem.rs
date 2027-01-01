use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{
    ARRAY_ELEMENT_VALUE, ARRAY_ITER_END, ARRAY_ITER_NULL, SCL_ARRAY, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SCV_F64,
    SCV_I32, SCV_I64, SIFT_ARR_TEXT, SIFT_F1_MAX_ELEM_COLS, SIFT_SRC_JT_NONE, SIFT_VEC_ALIGN, SIFT_VEC_PAD, SVEC_F64,
    SVEC_I64, SVEC_STRVIEW, SiftAggBatchC, SiftArrayLayoutC, SiftF1ElemBatchC, SiftF1ElemSpecC, SiftSrcDictC,
    SiftSrcVecC, SiftStrViewC, rd_filter_types_try,
};
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::table::col::api::SiftArrImg;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::pg::NUMERICOID;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
use super::batch::{src_int, srcdict_lookup};
use crate::common::{bit_set, bit_test as bit_at};
fn batch_text(cx: McxtRef<'_>, bytes: &[u8]) -> Result<SiftStrViewC, SiftError> {
    let bytes = if bytes.len() > 12 { cx.alloc_slice(bytes)? } else { bytes };
    Ok(unsafe { SiftStrViewC::make(bytes.as_ptr(), bytes.len() as u32) })
}
pub(crate) fn f1_strview_impl(cx: McxtRef<'_>, dict: &SiftSrcDictC, code: u32) -> Result<SiftStrViewC, SiftError> {
    batch_text(cx, srcdict_lookup(dict, code, &mut None)?)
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
pub unsafe extern "C" fn sift_f1_source_elems(base: *mut c_void) -> *const *const SiftF1ElemBatchC {
    if base.is_null() {
        return ptr::null();
    }
    unsafe { core::ptr::addr_of!((*base.cast::<SiftF1SrcC>()).elem_batch).cast() }
}
pub(crate) unsafe fn f1_elems_new_impl<'a>(
    cx: McxtRef<'a>,
    spec: &SiftF1ElemSpecC,
    lay: &SiftSrcLayoutC,
) -> Result<&'a mut SiftF1ElemsC, SiftError> {
    unsafe {
        let e_ptr = alloc_typed_in::<SiftF1ElemsC>(cx.as_ptr(), 1, true)?;
        let e = &mut *e_ptr;
        let leaves = opt_slice(lay.leaf, lay.nleaves.max(0) as usize);
        e.spec = *spec;
        e.group_id = leaves[spec.group_leaf as usize].id;
        for c in 0..(spec.nchild as usize) {
            e.vtype[c] = leaves[spec.child_leaf[c] as usize].vtype;
        }
        Ok(e)
    }
}
pub(crate) unsafe fn f1_elems_unit_impl(e: &mut SiftF1ElemsC, sp: &SiftF1SrcC, live: &[u64]) -> Result<(), SiftError> {
    if e.spec.none_is_null {
        let mut known = false;
        unsafe {
            let absent = McxtRef::from_raw(sp.unit_cx).alloc_slice(live)?;
            rd_filter_types_try(
                sp.reader(),
                sp.src,
                &sp.unit,
                e.group_id,
                SIFT_SRC_JT_NONE,
                absent.as_mut_ptr(),
                &mut known,
            )?;
            e.absent = if known { absent.as_ptr() } else { ptr::null() };
        }
    }
    Ok(())
}
fn range_overflows(words: &[u64], from: u32, to: u32) -> bool {
    for w in (from >> 6)..words.len() as u32 {
        let lo = from.max(w << 6);
        let bits = words[w as usize] >> (lo & 63);
        if bits != 0 && bits.trailing_zeros() < to - lo {
            return true;
        }
    }
    false
}
fn range_has_null(flags: &[u8], from: u32) -> bool {
    !flags.is_empty() && flags[from as usize..].iter().any(|&b| b != 0)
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
unsafe fn row_held(e: &SiftF1ElemsC, group: &SiftSrcVecC, child: &[&SiftSrcVecC], o: u32) -> bool {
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
        for (c, &cv) in child.iter().enumerate() {
            if range_overflows(opt_slice(cv.ovf, e1.div_ceil(64) as usize), e0, e1)
                || ((e.spec.child_kind[c] || e.spec.child_null_raises[c])
                    && range_has_null(opt_slice(cv.isnull, e1 as usize), e0))
                || range_int_inexact(cv, e.spec.child_int_bits[c], e0, e1)
            {
                return false;
            }
        }
        if e.spec.objects {
            for el in (e0 as usize)..(e1 as usize) {
                let empty = child.iter().all(|&cv| !cv.isnull.is_null() && opt_slice(cv.isnull, e1 as usize)[el] != 0);
                if empty {
                    return false;
                }
            }
        }
        true
    }
}
enum Cells<'a> {
    Text(&'a mut [SiftStrViewC]),
    Int(&'a mut [i64]),
    Float(&'a mut [f64]),
}
struct ChildOutput<'a> {
    cells: Cells<'a>,
    valid: &'a mut [u64],
}
impl<'a> ChildOutput<'a> {
    fn new(cx: McxtRef<'a>, spec: &SiftF1ElemSpecC, c: usize, count: u32) -> Result<Self, SiftError> {
        let n = count as usize;
        let typ = spec.child_type[c] as u32;
        let width = if typ == SVEC_STRVIEW { size_of::<SiftStrViewC>() } else { size_of::<i64>() };
        let cells = unsafe {
            let data = pg_alloc(cx.as_ptr(), n.max(1) * width + SIFT_VEC_PAD, SIFT_VEC_ALIGN, true)?;
            match typ {
                SVEC_STRVIEW => Cells::Text(opt_slice_mut(data.cast(), n.max(1))),
                SVEC_F64 if spec.child_int_bits[c] == 0 => Cells::Float(opt_slice_mut(data.cast(), n.max(1))),
                _ => Cells::Int(opt_slice_mut(data.cast(), n.max(1))),
            }
        };
        Ok(Self { cells, valid: cx.alloc_zeroed_slice(n.div_ceil(64) + 1)? })
    }
    fn publish(self, out: &mut SiftF1ElemBatchC, c: usize) {
        out.child_valid[c] = self.valid.as_ptr();
        out.child_data[c] = match self.cells {
            Cells::Text(v) => v.as_ptr().cast(),
            Cells::Float(v) => v.as_ptr().cast(),
            Cells::Int(v) => v.as_ptr().cast(),
        };
    }
    fn put_value(
        &mut self,
        e: &SiftF1ElemsC,
        c: usize,
        v: &SiftSrcVecC,
        src: u32,
        dst: usize,
        cx: McxtRef<'_>,
    ) -> Result<(), SiftError> {
        self.valid[dst >> 6] |= 1 << (dst & 63);
        unsafe {
            match &mut self.cells {
                Cells::Text(out) => {
                    let code = ptr::read_unaligned(v.data.cast::<u32>().add(src as usize));
                    out[dst] = f1_strview_impl(cx, &*v.dict, code)?;
                }
                Cells::Float(out) => out[dst] = ptr::read_unaligned(v.data.cast::<f64>().add(src as usize)),
                Cells::Int(out) if e.spec.child_kind[c] => out[dst] = ARRAY_ELEMENT_VALUE,
                Cells::Int(out) if e.spec.child_type[c] as u32 == SVEC_F64 => {
                    let fv = ptr::read_unaligned(v.data.cast::<f64>().add(src as usize));
                    let _ =
                        crate::host::sift_unnest_float_int(c_int::from(e.spec.child_int_bits[c]), fv, &mut out[dst]);
                }
                Cells::Int(out) => out[dst] = src_int(v, e.vtype[c], src),
            }
        }
        Ok(())
    }
    fn put_image(&mut self, a: &mut SiftArrImg, mut at: usize, cx: McxtRef<'_>) -> Result<bool, SiftError> {
        unsafe {
            loop {
                let mut ep = ptr::null();
                let mut elen = 0;
                let mut v = 0;
                let step = crate::table::col::api::sift_arr_img_next(a, &mut ep, &mut elen, &mut v) as i32;
                if step <= ARRAY_ITER_END {
                    return Ok(step == ARRAY_ITER_END);
                }
                if step != ARRAY_ITER_NULL {
                    self.valid[at >> 6] |= 1 << (at & 63);
                    match &mut self.cells {
                        Cells::Text(out) => out[at] = batch_text(cx, opt_slice(ep, elen as usize))?,
                        Cells::Int(out) => out[at] = v,
                        Cells::Float(_) => {
                            return Err(SiftError::invariant("an array image contains integers or text"));
                        }
                    }
                }
                at += 1;
            }
        }
    }
}
fn with_image<T>(
    image: u32,
    head: &SiftSrcVecC,
    o: u32,
    read: impl FnOnce(&mut SiftArrImg) -> Result<T, SiftError>,
) -> Result<Option<T>, SiftError> {
    unsafe {
        let code = ptr::read_unaligned(head.data.cast::<u32>().add(o as usize));
        let mut buf = None;
        let bytes = srcdict_lookup(&*head.dict, code, &mut buf)?;
        let mut a = SiftArrImg::default();
        if bit_at(head.ovf, o)
            || !crate::table::col::api::sift_arr_img_open(&mut a, image, bytes.as_ptr(), bytes.len() as u32)
        {
            return Ok(None);
        }
        read(&mut a).map(Some)
    }
}
unsafe fn elems_batch<'a>(
    e: &'a mut SiftF1ElemsC,
    group: &SiftSrcVecC,
    child: &[&SiftSrcVecC],
    ords: &[u32],
    mask: &[u64],
    cx: McxtRef<'_>,
) -> Result<&'a SiftF1ElemBatchC, SiftError> {
    unsafe {
        let n = ords.len();
        e.poison = [0; SIFT_VEC_WORDS];
        e.doc_valid = [0; SIFT_VEC_WORDS];
        let mut total: u32 = 0;
        if e.spec.image != 0 {
            for (j, &ord) in ords.iter().enumerate() {
                e.offsets[j] = total;
                e.lengths[j] = 0;
                let oi = ord as usize;
                let skip = (!mask.is_empty() && mask[j >> 6] & (1 << (j & 63)) == 0)
                    || (!group.isnull.is_null()
                        && opt_slice(group.isnull, oi + 1)[oi] != 0
                        && (group.ovf.is_null() || !bit_at(group.ovf, ord)));
                if skip {
                    continue;
                }
                let Some(len) = with_image(e.spec.image, group, ord, |a| Ok(a.nitems))? else {
                    bit_set(e.poison.as_mut_ptr(), j as u32);
                    continue;
                };
                bit_set(e.doc_valid.as_mut_ptr(), j as u32);
                e.lengths[j] = len;
                total += len;
            }
            e.offsets[n] = total;
            let mut output = ChildOutput::new(cx, &e.spec, 0, total)?;
            for (j, &ord) in ords.iter().enumerate() {
                if bit_at(e.doc_valid.as_ptr(), j as u32)
                    && with_image(e.spec.image, group, ord, |a| output.put_image(a, e.offsets[j] as usize, cx))?
                        != Some(true)
                {
                    bit_set(e.poison.as_mut_ptr(), j as u32);
                }
            }
            output.publish(&mut e.out, 0);
        } else {
            for (j, &ord) in ords.iter().enumerate() {
                e.offsets[j] = total;
                e.lengths[j] = 0;
                if !mask.is_empty() && mask[j >> 6] & (1 << (j & 63)) == 0 {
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
            for (c, &cv) in child.iter().enumerate() {
                let mut output = ChildOutput::new(cx, &e.spec, c, total)?;
                for (j, &ord) in ords.iter().enumerate() {
                    if e.lengths[j] == 0 {
                        continue;
                    }
                    let start = opt_slice(group.eoff, ord as usize + 1)[ord as usize];
                    let end = start + e.lengths[j];
                    let nulls = opt_slice(cv.isnull, end as usize);
                    for (k, src) in (start..end).enumerate() {
                        if nulls.is_empty() || nulls[src as usize] == 0 {
                            output.put_value(e, c, cv, src, e.offsets[j] as usize + k, cx)?;
                        }
                    }
                }
                output.publish(&mut e.out, c);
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
        Ok(&e.out)
    }
}
pub(crate) unsafe fn f1_src_fill_elems_impl(sp: &mut SiftF1SrcC, b: &SiftAggBatchC) -> Result<(), SiftError> {
    unsafe {
        let (nelem, batch_cx) = (sp.nelem as usize, McxtRef::from_raw(sp.batch_cx));
        for a in 0..nelem {
            let se = sp.elem[a];
            let nchild = se.nchild as usize;
            let child = se.child.map(|slot| &sp.read_vec[slot as usize]);
            let batch_ptr = elems_batch(
                &mut *(se.elems as *mut SiftF1ElemsC),
                &sp.read_vec[se.group as usize],
                &child[..nchild],
                &sp.ords[..usize::from(b.n)],
                opt_slice(b.mask, usize::from(b.n).div_ceil(64)),
                batch_cx,
            )?;
            sp.elem_batch[a] = batch_ptr;
        }
        Ok(())
    }
}
