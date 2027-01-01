use super::*;
use crate::core::enc::stored_bits;
use crate::seg::segment::Segment;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::ffi::CItemPointerData;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_rs_col_read_idx(
    unit: &SiftColUnitC,
    col: c_int,
    rows: &[u32],
    vec: &mut SiftColVecC,
) -> Result<(), SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let arena = McxtRef::from_raw(r.src().arena);
        r.read_idx(col, Some(rows), rows.len() as u32, arena, false, vec)
    }
}
pub unsafe extern "C" fn sift_rs_col_read(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = ScanUnit::from_unit(&*unit);
        let arena = McxtRef::from_raw(r.src().arena);
        let sel = (!sel.is_null()).then(|| (opt_slice((*sel).bits, (*sel).nwords as usize), (*sel).n, (*sel).count));
        result_to_status(err, r.read_sel(col, sel, arena, false, &mut *vec))
    }
}
pub unsafe fn sift_col_unit_lazy_dict(unit: &SiftColUnitC, on: bool) {
    unsafe { (*((*unit).priv_ptr as *mut ColUnitC)).dict_lazy = on };
}
pub unsafe fn sift_rs_col_unit_dict_match<'a>(
    unit: &SiftColUnitC,
    col: c_int,
    op: c_int,
    c: &SiftColValueC,
    lookup: impl FnOnce(usize) -> &'a mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        let r = ScanUnit::from_unit(unit);
        if r.cu().seg.is_null() || r.is_inline(col)? {
            return Ok(false);
        }
        let Some(dict) = cseg_dict_search_try(Segment::from_ref(&*r.cu().seg), col, op)? else {
            return Ok(false);
        };
        let d = dict.as_ptr();
        let lut = lookup(((*d).n as usize).div_ceil(64));
        if (op as u32) != SIFT_COL_CMP_EQ {
            host_result!(cdict_match_try(dict, op, c, lut))?;
        } else {
            let code = if !(*d).look.is_null() {
                crate::seg::dict_search_exports::look_find(
                    &*(*d).look.cast(),
                    opt_slice(c.as_str_ptr(), c.len as usize),
                )?
            } else {
                crate::table::col::dict::sift_cdict_find(d, c.v as *const c_char, c.len)
            };
            if code >= 0 {
                lut[(code >> 6) as usize] |= 1u64 << (code & 63);
            }
        }
        Ok(true)
    }
}
pub unsafe fn sift_rs_col_unit_filter_inline_text(
    unit: &SiftColUnitC,
    col: c_int,
    op: c_int,
    c: &SiftColValueC,
    negate: bool,
    bits: &mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        if r.cu().seg.is_null() || !r.is_inline(col)? {
            return Ok(false);
        }
        let nrows = r.cu().v.nrows;
        let is_inline = |chunk: &Chunk<'_>| chunk.enc == SIFT_COLENC_ISTR && chunk.n == nrows;
        let Some(chunk) = r.chunk_raw(col)?.filter(is_inline) else {
            return Ok(false);
        };
        let constant = opt_slice(c.v as *const u8, c.len as usize);
        filter_inline_text(&chunk, op, constant, negate, &mut bits[..chunk.n.div_ceil(64) as usize])?;
        Ok(true)
    }
}
pub unsafe fn sift_rs_col_read_text(
    unit: &SiftColUnitC,
    col: c_int,
    sel: &SiftColSelC,
    vec: &mut SiftColVecC,
) -> Result<(), SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let m = sel.count;
        let lazy =
            !r.cu().seg.is_null() && !r.is_inline(col)? && cseg_dict_lazy(Segment::from_ref(&*r.cu().seg), col, m);
        let arena_ptr = r.src().arena;
        let arena = McxtRef::from_raw(arena_ptr);
        let vo = alloc_zero_in_typed::<u64>(arena_ptr, m as usize + 1)?;
        let mut c = <SiftColVecC as FromZeros>::new_zeroed();
        let sel_arg = Some((opt_slice(sel.bits, sel.nwords as usize), sel.n, sel.count));
        r.read_sel(col, sel_arg, arena, lazy, &mut c)?;
        let mut bytes = PgVec::new_in(arena);
        let mut buf = [0u8; SIFT_COL_DICT_MAX_ENTRY as usize];
        let seg = r.cu().seg;
        for k in 0..m {
            if !(!c.nulls.is_null() && bit_test(c.nulls, k)) {
                let code = *c.codes.add(k as usize);
                if lazy {
                    append_dict_entry(&mut bytes, Segment::from_ref(&*seg), col, code, &mut buf)?;
                } else {
                    let d = &*c.dict;
                    let o0 = *d.off.add(code as usize);
                    let o1 = *d.off.add(code as usize + 1);
                    let data = d.bytes.cast::<u8>().add(o0 as usize);
                    bytes.extend_from_slice(opt_slice(data, (o1 - o0) as usize))?;
                }
            }
            *vo.add(k as usize + 1) = bytes.len() as u64;
        }
        bytes.push(0)?;
        *vec = c;
        vec.store = i32::from(SIFT_COLS_VAR);
        vec.codes = ptr::null();
        vec.dict = ptr::null();
        vec.voff = vo;
        vec.vbytes = bytes.into_slice()?.leak().as_ptr().cast();
        Ok(())
    }
}
pub unsafe fn sift_rs_col_leaf_windowed(unit: &SiftColUnitC, col: c_int) -> Result<bool, SiftError> {
    unsafe {
        let r = ScanUnit::from_unit(unit);
        let schema: *const SiftColSchema = r.src().schema;
        let def = &*(*schema).cols_ptr().add(col as usize);
        if r.cu().seg.is_null() || def.parent >= 0 {
            return Ok(false);
        }
        match def.store {
            SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8 => Ok(true),
            SIFT_COLS_STR => Ok(!r.is_inline(col)?),
            _ => Ok(false),
        }
    }
}
pub unsafe fn sift_rs_col_read_rows(
    unit: &SiftColUnitC,
    col: c_int,
    lo: u32,
    m: u32,
    vec: &mut SiftColVecC,
    cx: McxtRef<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let idx: Vec<_> = (0..m).map(|k| lo + k).collect();
        let rows = Some(idx.as_slice());
        let schema: *const SiftColSchema = r.src().schema;
        let store = (*(*schema).cols_ptr().add(col as usize)).store;
        if store == SIFT_COLS_STR && cseg_dict_inplace(Segment::from_ref(&*r.cu().seg), col) {
            r.read_strs_inplace(col, rows, m, cx, vec)
        } else {
            r.read_idx(col, rows, m, cx, false, vec)
        }
    }
}
pub unsafe fn sift_rs_col_lane_n(unit: &SiftColUnitC, col: c_int) -> Result<u32, SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let parent = (*(*r.src().schema).cols_ptr().add(col as usize)).parent;
        Ok(if parent < 0 { r.cu().v.nrows } else { r.ensure_group(i32::from(parent))?.nelems })
    }
}
pub(crate) unsafe fn sift_rs_col_read_lane(
    unit: &SiftColUnitC,
    col: c_int,
    lane: c_int,
    buf: &crate::abi::ws::SiftSrcBufC,
    info: &mut SiftColLaneInfoC,
) -> Result<(), SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let schema: *const SiftColSchema = r.src().schema;
        let def = &*(*schema).cols_ptr().add(col as usize);
        let (dst, isnull) = (buf.data, buf.isnull);
        let n = if def.parent < 0 { r.cu().v.nrows } else { r.ensure_group(i32::from(def.parent))?.nelems };
        sift_pg_base::zero::zero_slice(info, 1);
        (*info).n = n;
        let fits = if def.kind == SIFT_COLK_GROUP {
            lane == SIFT_COLL_I32
        } else {
            match def.store {
                SIFT_COLS_INT => lane == SIFT_COLL_I32 || lane == SIFT_COLL_I64,
                SIFT_COLS_F4 | SIFT_COLS_F8 => lane == SIFT_COLL_F64,
                SIFT_COLS_STR => lane == SIFT_COLL_CODE,
                _ => false,
            }
        };
        if !fits {
            return Err(host_fail(|eb| invariant_fail_try(c"sift_col: leaf cannot be read as lane", eb)));
        }
        if lane == SIFT_COLL_CODE {
            let mut lazy_ok = false;
            if !r.cu().seg.is_null() && !r.is_inline(col)? {
                cseg_dict_view_lazy_try(Segment::from_ref(&*r.cu().seg), col, &mut (*info).dict, &mut lazy_ok)?;
            }
            if lazy_ok {
                (*info).dict.id = r.dict_id(col);
            } else {
                let dict = r.dict(col)?.map_or(ptr::null_mut(), |d| d.as_ptr());
                crate::table::col::dict::sift_cdict_view(dict, r.dict_id(col), &raw mut (*info).dict);
            }
        }
        let mut nulls = None;
        if def.kind == SIFT_COLK_GROUP {
            let g = r.ensure_group(col)?;
            sift_pg_base::guard::copy_opt(g.counts, dst as *mut u32, n as usize);
            if !g.nulls.is_null() {
                nulls = Some(std::borrow::Cow::Borrowed(opt_slice(g.nulls, n.div_ceil(64) as usize)));
            }
            (*info).ovf = !g.ovf.is_null();
        } else if let Some(c) = r.chunk(col)? {
            if c.n != n {
                return Err(host_fail(|eb| damage_corrupt_try(c"chunk value count mismatch", eb)));
            }
            let n = n as usize;
            match lane {
                SIFT_COLL_CODE => {
                    c.dict_codes_into(&CAbiHost, (*info).dict.n, opt_slice_mut(dst.cast(), n))?;
                }
                SIFT_COLL_I64 => c.keys_into(&CAbiHost, opt_slice_mut(dst.cast(), n))?,
                SIFT_COLL_F64 => c.floats_into(&CAbiHost, opt_slice_mut(dst.cast(), n))?,
                _ => c.codes_into(&CAbiHost, opt_slice_mut(dst.cast(), n))?,
            }
            r.src_mut().cnt.bytes_decoded += c.payload.len() as u64;
            nulls = stored_bits(c.nulls);
            (*info).ovf = !c.ovf.is_empty();
        } else {
            let elem_sz = match lane {
                SIFT_COLL_I32 | SIFT_COLL_CODE => 4usize,
                _ => 8usize,
            };
            sift_pg_base::zero::zero_slice(dst, n as usize * elem_sz);
            if !isnull.is_null() {
                sift_pg_base::zero::fill_bytes(isnull, 1, n as usize);
            }
            (*info).nulls = !isnull.is_null();
        }
        if let Some(bits) = nulls
            && !isnull.is_null()
        {
            sift_simd::bits::bits_to_flags(&bits, n as usize, opt_slice_mut(isnull, n as usize));
            (*info).nulls = true;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_group_offsets(unit: &SiftColUnitC, col: c_int) -> Result<Option<&[u32]>, SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        if (*(*r.src().schema).cols_ptr().add(col as usize)).kind != SIFT_COLK_GROUP {
            return Ok(None);
        }
        let n = r.cu().v.nrows as usize;
        Ok(Some(opt_slice(r.ensure_group(col)?.eoff, n + 1)))
    }
}
pub(crate) unsafe fn sift_col_unit_ref(unit: &SiftColUnitC) -> Option<(Segment<'_>, u32)> {
    unsafe {
        let cu = &*unit.priv_ptr.cast::<ColUnitC>();
        Some((Segment::from_ref(cu.seg.as_ref()?), cu.u))
    }
}
pub(crate) unsafe fn sift_rs_col_row_tids(
    unit: &SiftColUnitC,
    ords: &[u32],
) -> Result<impl Iterator<Item = CItemPointerData> + use<>, SiftError> {
    let cu = unsafe { &mut *unit.priv_ptr.cast::<ColUnitC>() };
    let mut keys = vec![0; ords.len()];
    unsafe { crate::core::unit_read::sift_rs_cunit_row_keys(&mut cu.v, cu.sb, ords, &mut keys)? };
    Ok(keys.into_iter().map(key_to_tid))
}
pub unsafe extern "C" fn sift_rs_col_tids(
    unit: *const SiftColUnitC,
    sel: *const SiftColSelC,
    tids: *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = ScanUnit::from_unit(&*unit);
        let (bits, n, count) = ((*sel).bits, (*sel).n, (*sel).count);
        let rows = || {
            crate::guard::opt_slice(bits, n.div_ceil(64) as usize).iter().enumerate().flat_map(|(w, &word)| {
                core::iter::successors((word != 0).then_some(word), |&x| {
                    let next = x & (x - 1);
                    (next != 0).then_some(next)
                })
                .map(move |x| w as u32 * 64 + x.trailing_zeros())
            })
        };
        if r.cu().keys.is_null() && count <= n / 4 {
            let ords: Vec<_> = rows().collect();
            let result = sift_rs_col_row_tids(&*unit, &ords).map(|ids| {
                for (i, tid) in ids.enumerate() {
                    tids.add(i).write(tid);
                }
            });
            return result_to_status(err, result);
        }
        let keys = match r.unit_keys() {
            Ok(v) => v,
            Err(e) => return crate::guard::write_error(err, &e),
        };
        for (i, row) in rows().enumerate() {
            tids.add(i).write(key_to_tid(keys[row as usize]));
        }
        SiftStatus::Ok
    }
}
/// C-ABI mirror of `SiftColUnitIndex`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftColUnitIndexC {
    v: SiftCUnitViewC,
}
pub(crate) unsafe fn sift_rs_col_unit_index<'a>(
    unit: &SiftColUnitC,
    cx: McxtRef<'a>,
) -> Result<Option<&'a SiftColUnitIndexC>, SiftError> {
    unsafe {
        let mut v = (*unit.priv_ptr.cast::<ColUnitC>()).v;
        if v.keyed {
            return Ok(None);
        }
        let sparse =
            (0..v.npages).map(|p| crate::core::unit_read::sift_cunit_page_sparse_len(&v, p) as usize).sum::<usize>();
        let pages = v.npages as usize;
        v.rowstart = cx.alloc_slice(opt_slice(v.rowstart, pages + 1))?.as_mut_ptr();
        v.maxoff = cx.alloc_slice(opt_slice(v.maxoff, pages))?.as_mut_ptr();
        v.sparse = cx.alloc_slice(opt_slice(v.sparse, sparse))?.as_mut_ptr();
        Ok(Some(cx.alloc(SiftColUnitIndexC { v })?))
    }
}
/// The row of `key` in the indexed unit, `u32::MAX` when it holds none.
pub fn sift_rs_col_unit_index_find(ix: &SiftColUnitIndexC, sb: u32, key: u64) -> u32 {
    let mut row = [0u32; 1];
    let found = crate::core::unit_read::sift_cunit_find_rows(&ix.v, sb, &[key], 1, &mut row);
    if found != 0 { row[0] } else { u32::MAX }
}
