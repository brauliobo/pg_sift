use super::*;
use crate::core::enc::stored_bits;
use crate::scan::ColUnit;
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
        let arena = r.arena;
        r.read_idx(col, Some(rows), rows.len() as u32, arena, false, vec)
    }
}
pub unsafe fn sift_rs_col_read(
    unit: &SiftColUnitC,
    col: c_int,
    sel: Option<&SiftColSelC>,
    vec: &mut SiftColVecC,
) -> Result<(), SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let arena = r.arena;
        let sel = sel.map(|s| (opt_slice(s.bits, s.nwords as usize), s.n, s.count));
        r.read_sel(col, sel, arena, false, vec)
    }
}
pub unsafe fn sift_col_unit_lazy_dict(unit: &SiftColUnitC, on: bool) {
    unsafe { ScanUnit::from_unit(unit).cu_mut().dict_lazy = on };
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
        let Some(seg) = r.cu().seg else { return Ok(false) };
        if r.is_inline(col)? {
            return Ok(false);
        }
        let Some(dict) = cseg_dict_search_try(seg, col, op)? else {
            return Ok(false);
        };
        let d = dict.as_ptr();
        let lut = lookup(((*d).n as usize).div_ceil(64));
        if (op as u32) != SIFT_COL_CMP_EQ {
            host_result!(cdict_match_try(dict, op, c, lut))?;
        } else {
            let code = if !(*d).look.is_null() {
                crate::seg::dict_search_exports::look_find(&*(*d).look.cast(), c.str_bytes())?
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
        if r.cu().seg.is_none() || !r.is_inline(col)? {
            return Ok(false);
        }
        let nrows = r.cu().v.nrows();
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
        let seg = r.cu().seg;
        let lazy = !r.is_inline(col)? && seg.is_some_and(|seg| cseg_dict_lazy(seg, col, m));
        let arena = r.arena;
        let vo = arena.alloc_zeroed_slice::<u64>(m as usize + 1)?;
        let mut c = <SiftColVecC as FromZeros>::new_zeroed();
        let sel_arg = Some((opt_slice(sel.bits, sel.nwords as usize), sel.n, sel.count));
        r.read_sel(col, sel_arg, arena, lazy, &mut c)?;
        let mut bytes = PgVec::new_in(arena);
        let mut buf = [0u8; SIFT_COL_DICT_MAX_ENTRY as usize];
        let dict = if lazy { None } else { c.dict.as_ref().map(|d| crate::seg::dict::column_dictionary(d)) };
        for (k, offset) in vo[1..].iter_mut().enumerate() {
            if !(!c.nulls.is_null() && bit_test(crate::guard::opt_slice(c.nulls, (k as usize >> 6) + 1), k as u32)) {
                let code = opt_slice(c.codes, m as usize)[k];
                if let Some(d) = &dict {
                    bytes.extend_from_slice(d.entry(code)?)?;
                } else if lazy {
                    let seg = seg.ok_or_else(|| SiftError::invariant("stored codes without a segment"))?;
                    append_dict_entry(&mut bytes, seg, col, code, &mut buf)?;
                } else {
                    return Err(SiftError::invariant("text codes without a dictionary"));
                }
            }
            *offset = bytes.len() as u64;
        }
        bytes.push(0)?;
        *vec = c;
        vec.store = i32::from(SIFT_COLS_VAR);
        vec.codes = ptr::null();
        vec.dict = ptr::null();
        vec.voff = vo.as_ptr();
        vec.vbytes = bytes.into_slice()?.leak().as_ptr().cast();
        Ok(())
    }
}
pub unsafe fn sift_rs_col_leaf_windowed(unit: &SiftColUnitC, col: c_int) -> Result<bool, SiftError> {
    unsafe {
        let r = ScanUnit::from_unit(unit);
        let def = &r.src().schema().cols()[col as usize];
        if r.cu().seg.is_none() || def.parent >= 0 {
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
        let store = r.src().schema().cols()[col as usize].store;
        if store == SIFT_COLS_STR && r.cu().seg.is_some_and(|seg| cseg_dict_inplace(seg, col)) {
            r.read_strs_inplace(col, rows, m, cx, vec)
        } else {
            r.read_idx(col, rows, m, cx, false, vec)
        }
    }
}
pub unsafe fn sift_rs_col_lane_n(unit: &SiftColUnitC, col: c_int) -> Result<u32, SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let parent = r.src().schema().cols()[col as usize].parent;
        Ok(if parent < 0 { r.cu().v.nrows() } else { r.ensure_group(i32::from(parent))?.1.nelems })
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
        let def = &r.src().schema().cols()[col as usize];
        let (parent, kind, store) = (def.parent, def.kind, def.store);
        let (dst, isnull) = (buf.data, buf.isnull);
        let n = if parent < 0 { r.cu().v.nrows() } else { r.ensure_group(i32::from(parent))?.1.nelems };
        sift_pg_base::zero::zero_slice(info, 1);
        (*info).n = n;
        let fits = if kind == SIFT_COLK_GROUP {
            lane == SIFT_COLL_I32
        } else {
            match store {
                SIFT_COLS_INT => lane == SIFT_COLL_I32 || lane == SIFT_COLL_I64,
                SIFT_COLS_F4 | SIFT_COLS_F8 => lane == SIFT_COLL_F64,
                SIFT_COLS_STR => lane == SIFT_COLL_CODE,
                _ => false,
            }
        };
        if !fits {
            return Err(host_fail(|eb| invariant_fail_try(c"sift_col: leaf cannot be read as lane", eb)));
        }
        let stored = if lane == SIFT_COLL_CODE {
            let (chunk, dict) = r.codes_and_dict(col, None, true)?;
            (*info).dict = dict;
            chunk
        } else if kind == SIFT_COLK_GROUP {
            None
        } else {
            r.chunk(col)?
        };
        let mut nulls = None;
        if kind == SIFT_COLK_GROUP {
            let (_, elements) = r.ensure_group(col)?;
            sift_pg_base::guard::copy_opt(elements.counts.as_ptr(), dst as *mut u32, n as usize);
            nulls = elements.nulls.map(|words| std::borrow::Cow::Borrowed(&words[..n.div_ceil(64) as usize]));
            (*info).ovf = elements.ovf.is_some();
        } else if let Some(c) = stored {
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
        if r.src().schema().cols()[col as usize].kind != SIFT_COLK_GROUP {
            return Ok(None);
        }
        Ok(Some(r.ensure_group(col)?.1.starts))
    }
}
pub(crate) unsafe fn sift_col_unit_ref(unit: &SiftColUnitC) -> Option<(Segment<'_>, u32)> {
    unsafe {
        let cu = ColUnit::borrow(unit);
        Some((cu.seg?, cu.u))
    }
}
pub(crate) unsafe fn sift_rs_col_row_tids(
    unit: &SiftColUnitC,
    ords: &[u32],
) -> Result<impl Iterator<Item = CItemPointerData> + use<>, SiftError> {
    row_tids(unsafe { ScanUnit::from_unit(unit) }.cu_mut(), ords)
}
fn row_tids(cu: &mut ColUnit<'_>, ords: &[u32]) -> Result<impl Iterator<Item = CItemPointerData> + use<>, SiftError> {
    let mut keys = vec![0; ords.len()];
    cu.v.row_keys(cu.sb, ords, &mut keys)?;
    Ok(keys.into_iter().map(key_to_tid))
}
pub unsafe fn sift_rs_col_tids(
    unit: &SiftColUnitC,
    sel: &SiftColSelC,
    tids: &mut [CItemPointerData],
) -> Result<(), SiftError> {
    let mut r = unsafe { ScanUnit::from_unit(unit) };
    let (n, count) = (sel.n, sel.count);
    let dst = tids.get_mut(..count as usize).ok_or_else(|| SiftError::invariant("short TID buffer"))?;
    let bits = unsafe { opt_slice(sel.bits, n.div_ceil(64) as usize) };
    let rows = || {
        bits.iter().enumerate().flat_map(|(w, &word)| {
            core::iter::successors((word != 0).then_some(word), |&x| {
                let next = x & (x - 1);
                (next != 0).then_some(next)
            })
            .map(move |x| w as u32 * 64 + x.trailing_zeros())
        })
    };
    if r.cu().keys.is_none() && count <= n / 4 {
        let ords: Vec<_> = rows().collect();
        for (slot, tid) in dst.iter_mut().zip(row_tids(r.cu_mut(), &ords)?) {
            *slot = tid;
        }
    } else {
        let keys = r.unit_keys()?;
        for (slot, row) in dst.iter_mut().zip(rows()) {
            *slot = key_to_tid(keys[row as usize]);
        }
    }
    Ok(())
}
pub use crate::core::unit_view::PlainIndex as SiftColUnitIndexC;
pub(crate) unsafe fn sift_rs_col_unit_index<'a>(
    unit: &SiftColUnitC,
    cx: McxtRef<'a>,
) -> Result<Option<&'a SiftColUnitIndexC>, SiftError> {
    let cu = unsafe { ColUnit::borrow(unit) };
    let Some(v) = cu.v.clone_plain_in(cx)? else {
        return Ok(None);
    };
    Ok(Some(cx.alloc(v)?))
}
/// The row of `key` in the indexed unit, `u32::MAX` when it holds none.
pub fn sift_rs_col_unit_index_find(ix: &SiftColUnitIndexC, sb: u32, key: u64) -> u32 {
    ix.find(sb, key)
}
