use crate::abi::ws::{SiftColLaneInfoC, SiftColSelC, SiftColUnitC, SiftColVecC};
use crate::c::CAbiHost;
use crate::common::key_to_tid;
use crate::common::pg_alloc_aligned;
use crate::consts::{
    SIFT_COL_DICT_MAX_ENTRY, SIFT_COL_IDXPAD, SIFT_COL_PAD, SIFT_COLL_CODE, SIFT_COLL_F64, SIFT_COLL_I32, SIFT_COLL_I64,
};
use crate::core::SiftCUnitViewC;
use crate::leaf::scan_visibility::{damage_corrupt_try, invariant_fail_try};
use crate::reader::unit::col_f8_from_key;
use crate::scan::unit::ScanUnit;
use crate::scan::{
    ColGroupC, ColUnitC, SIFT_COLENC_ISTR, bit_test, cdict_match_try, cseg_dict_inplace, cseg_dict_lazy,
    cseg_dict_search_try, cseg_dict_view_lazy_try, filter_inline_text, host_fail, result_to_status, set_ones,
};
use crate::seg::segment::Segment;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::{SiftColDictC, SiftColValueC};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::bits::mask_words;
use sift_abi::col::{SIFT_COL_CMP_EQ, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::chunk::{Bitmap, Chunk, codes_below};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_base::pg::{McxtOps, McxtRef, PgVec};
static EMPTY_CSTR: [u8; 1] = [0];
fn gather_bits<'a>(cx: McxtRef<'a>, bits: Bitmap<'_>, rows: &[u32]) -> Result<Option<&'a [u64]>, SiftError> {
    if bits.is_empty() || !rows.iter().any(|&row| bits.get(row)) {
        return Ok(None);
    }
    let gathered = cx.alloc_zeroed_slice::<u64>(mask_words((rows.len() as u32) as usize))?;
    for (word, rows) in gathered.iter_mut().zip(rows.chunks(64)) {
        *word = rows.iter().rev().fold(0, |word, &row| word << 1 | u64::from(bits.get(row)));
    }
    Ok(Some(gathered))
}
fn read_strs(
    arena: McxtRef<'_>,
    chunk: Option<Chunk<'_>>,
    rows: Option<&[u32]>,
    m: u32,
    vec: &mut SiftColVecC,
) -> Result<(), SiftError> {
    let arena = arena.as_ptr();
    // SAFETY: the arena is alive, and each new array is as long as the slice made of it.
    unsafe {
        let ends_ptr = alloc_typed_in::<u64>(arena, m as usize + 1, true)?;
        vec.voff = ends_ptr;
        vec.vbytes = EMPTY_CSTR.as_ptr() as *const c_char;
        let Some(chunk) = chunk else {
            return Ok(());
        };
        let (from, texts) = chunk.texts(&CAbiHost)?;
        let text = |row: usize| from[row] as usize..from[row + 1] as usize;
        let row_at = |at: usize| rows.map_or(at, |rows| rows[at] as usize);
        let ends = opt_slice_mut(ends_ptr, m as usize + 1);
        let mut total = 0;
        for (at, end) in ends[1..].iter_mut().enumerate() {
            total += text(row_at(at)).len();
            *end = total as u64;
        }
        let out_ptr = pg_alloc_aligned(arena.as_ref(), total + 1, 8, false)?;
        let mut out = opt_slice_mut(out_ptr, total);
        if rows.is_none() {
            out.copy_from_slice(&texts[..total]);
        } else {
            for row in rows.into_iter().flatten() {
                let text = &texts[text(*row as usize)];
                let (dst, rest) = out.split_at_mut(text.len());
                dst.copy_from_slice(text);
                out = rest;
            }
        }
        vec.vbytes = out_ptr as *const c_char;
        Ok(())
    }
}
fn append_dict_entry(
    bytes: &mut PgVec<'_, u8>,
    seg: Segment<'_>,
    col: c_int,
    code: u32,
    buf: &mut [u8; SIFT_COL_DICT_MAX_ENTRY as usize],
) -> Result<(), SiftError> {
    let data = crate::seg::seg_checked(seg, |seg| crate::seg::dict_exports::dict_get(seg, col, code, buf))?;
    bytes.extend_from_slice(data)
}
impl<'unit> ScanUnit<'unit> {
    #[allow(clippy::too_many_arguments)]
    fn read_positions(
        &mut self,
        col: c_int,
        rows: Option<&[u32]>,
        m: u32,
        total: u32,
        arena: McxtRef<'_>,
        codes_only: bool,
        vec: &mut SiftColVecC,
    ) -> Result<(), SiftError> {
        let arena_ptr = arena.as_ptr();
        unsafe {
            let schema: *const SiftColSchema = self.src().schema;
            let def = &*(*schema).cols_ptr().add(col as usize);
            let keys = alloc_typed_in::<i64>(arena_ptr, m as usize + SIFT_COL_PAD / 8, true)?;
            let chunk = self.chunk_sel(col, rows)?;
            vec.store = i32::from(def.store);
            vec.n = m;
            crate::leaf::pg::test_read_fail(i64::from(col))?;
            if let Some(c) = chunk {
                if c.n != total {
                    return Err(host_fail(|eb| damage_corrupt_try(c"chunk value count mismatch", eb)));
                }
                let keys = opt_slice_mut(keys, m as usize);
                match rows {
                    Some(rows) => c.keys_at(&CAbiHost, rows, keys)?,
                    None => c.keys_into(&CAbiHost, keys)?,
                }
                self.src_mut().cnt.bytes_decoded += c.payload.len() as u64;
                let mask = |bits| match rows {
                    Some(rows) => gather_bits(arena, bits, rows),
                    None => crate::core::enc::stored_in(arena, bits),
                };
                vec.nulls = mask(c.nulls)?.map_or(ptr::null(), <[u64]>::as_ptr);
                vec.ovf = mask(c.ovf)?.map_or(ptr::null(), <[u64]>::as_ptr);
            } else {
                let nulls = arena.alloc_zeroed_slice::<u64>(mask_words(m as usize))?;
                set_ones(nulls, m);
                vec.nulls = nulls.as_ptr();
            }
            match def.store {
                SIFT_COLS_INT => vec.i = keys,
                SIFT_COLS_F4 | SIFT_COLS_F8 => {
                    let f = alloc_typed_in::<f64>(arena_ptr, m as usize + 1, false)?;
                    for k in 0..m as usize {
                        *f.add(k) = col_f8_from_key(*keys.add(k));
                    }
                    vec.f = f;
                }
                SIFT_COLS_STR => {
                    let codes = alloc_typed_in::<u32>(arena_ptr, m as usize + 1, false)?;
                    for k in 0..m as usize {
                        *codes.add(k) = *keys.add(k) as u32;
                    }
                    vec.codes = codes;
                    if !codes_only {
                        let d = alloc_typed_in::<SiftColDictC>(arena_ptr, 1, false)?;
                        let mut lazy_ok = false;
                        if self.cu().dict_lazy && !self.cu().seg.is_null() && !self.is_inline(col)? {
                            cseg_dict_view_lazy_try(Segment::from_ref(&*self.cu().seg), col, d, &mut lazy_ok)?;
                        }
                        if lazy_ok {
                            (*d).id = self.dict_id(col);
                        } else {
                            let raw_d =
                                if !self.cu().istr.is_null() && !(*self.cu().istr.add(col as usize)).dict.is_null() {
                                    (*self.cu().istr.add(col as usize)).dict
                                } else {
                                    self.dict(col)?.map_or(ptr::null_mut(), |d| d.as_ptr())
                                };
                            crate::table::col::dict::sift_cdict_view(raw_d, self.dict_id(col), d);
                        }
                        codes_below(opt_slice(codes, m as usize), (*d).n + 1)?;
                        vec.dict = d;
                    }
                }
                SIFT_COLS_VAR => read_strs(arena, chunk, rows, m, vec)?,
                _ => {
                    return Err(host_fail(|eb| invariant_fail_try(c"sift_col: storage class cannot be read yet", eb)));
                }
            }
            Ok(())
        }
    }
    fn sel_positions(&mut self, bits: &[u64], n: u32, count: u32) -> Result<&'unit [u32], SiftError> {
        let bits = &bits[..(n as usize).div_ceil(64)];
        let (src, cu) = self.parts_mut();
        let sc = &mut cu.selc;
        // SAFETY: the cached slices live in the unit arena and are replaced, never overwritten.
        unsafe {
            if !sc.idx.is_null() && sc.n == n && sc.count == count && opt_slice(sc.bits, bits.len()) == bits {
                return Ok(opt_slice(sc.idx, sc.count as usize));
            }
            let arena = McxtRef::from_raw(src.arena);
            let copy = arena.alloc_slice(bits)?;
            let out = arena.alloc_zeroed_slice::<u32>(count as usize + SIFT_COL_IDXPAD)?;
            let rows = crate::core::enc::selected_indices(bits, &mut out[..count as usize]);
            sc.gen_id += 1;
            sc.n = n;
            sc.bits = copy.as_ptr();
            sc.idx = rows.as_ptr();
            sc.count = rows.len() as u32;
            Ok(rows)
        }
    }
    fn group_expand(
        arena: McxtRef<'unit>,
        offsets: &[u32],
        rows: &[u32],
    ) -> Result<(&'unit mut [u32], &'unit mut [u32]), SiftError> {
        let mut total = 0u32;
        let off = arena.alloc_zeroed_slice::<u32>(rows.len() + 1)?;
        for (&row, next) in rows.iter().zip(&mut off[1..]) {
            let i = row as usize;
            let len = offsets[i + 1]
                .checked_sub(offsets[i])
                .ok_or_else(|| SiftError::corrupt_index("Decreasing group offsets"))?;
            total =
                total.checked_add(len).ok_or_else(|| SiftError::corrupt_index("Too many selected group elements"))?;
            *next = total;
        }
        let pos = arena.alloc_zeroed_slice::<u32>(total as usize + 1)?;
        for (&row, range) in rows.iter().zip(off.windows(2)) {
            let first = offsets[row as usize];
            for (j, dst) in pos[range[0] as usize..range[1] as usize].iter_mut().enumerate() {
                *dst = first + j as u32;
            }
        }
        Ok((off, &mut pos[..total as usize]))
    }
    fn ensure_group(&mut self, group: c_int) -> Result<&mut ColGroupC, SiftError> {
        unsafe {
            if !(*self.cu().grp.add(group as usize)).ready {
                self.ensure_group_loaded(group)?;
            }
            Ok(&mut *self.cu().grp.add(group as usize))
        }
    }
    fn read_idx(
        &mut self,
        col: c_int,
        rows: Option<&[u32]>,
        m: u32,
        arena: McxtRef<'_>,
        codes_only: bool,
        vec: &mut SiftColVecC,
    ) -> Result<(), SiftError> {
        unsafe {
            let parent = i32::from((*(*self.src().schema).cols_ptr().add(col as usize)).parent);
            sift_pg_base::zero::zero_slice(vec, 1);
            if parent < 0 {
                let total = self.cu().v.nrows;
                return self.read_positions(col, rows, m, total, arena, codes_only, vec);
            }
            let n = self.cu().v.nrows as usize;
            let cx = McxtRef::from_raw(self.src().arena);
            let g = self.ensure_group(parent)?;
            let total = g.nelems;
            let (pos_slice, ne, offsets) = match rows {
                None => (None, total, g.eoff.cast_const()),
                Some(rows) => {
                    let (off, pos) = Self::group_expand(cx, opt_slice(g.eoff, n + 1), rows)?;
                    (Some(&*pos), pos.len() as u32, off.as_ptr())
                }
            };
            self.read_positions(col, pos_slice, ne, total, arena, codes_only, vec)?;
            vec.offsets = offsets;
            vec.nrows = m;
            Ok(())
        }
    }
    fn read_sel(
        &mut self,
        col: c_int,
        sel: Option<(&[u64], u32, u32)>,
        arena: McxtRef<'_>,
        codes_only: bool,
        vec: &mut SiftColVecC,
    ) -> Result<(), SiftError> {
        unsafe {
            let parent = i32::from((*(*self.src().schema).cols_ptr().add(col as usize)).parent);
            let rows = sel.map(|(bits, n, count)| self.sel_positions(bits, n, count)).transpose()?;
            let m = rows.map_or(self.cu().v.nrows, |r| r.len() as u32);
            if let Some(rows) = rows
                && parent >= 0
            {
                let n = self.cu().v.nrows as usize;
                let generation = self.cu().selc.gen_id;
                let cx = McxtRef::from_raw(self.src().arena);
                let g = self.ensure_group(parent)?;
                sift_pg_base::zero::zero_slice(vec, 1);
                if g.selgen != generation {
                    let (off, pos) = Self::group_expand(cx, opt_slice(g.eoff, n + 1), rows)?;
                    g.seloff = off.as_mut_ptr();
                    g.selpos = pos.as_mut_ptr();
                    g.selne = pos.len() as u32;
                    g.selgen = generation;
                }
                let (selpos, selne, nelems, seloff) = (g.selpos, g.selne, g.nelems, g.seloff);
                let pos_slice = (!selpos.is_null()).then(|| opt_slice(selpos, selne as usize));
                self.read_positions(col, pos_slice, selne, nelems, arena, codes_only, vec)?;
                vec.offsets = seloff;
                vec.nrows = m;
                return Ok(());
            }
            self.read_idx(col, rows, m, arena, codes_only, vec)
        }
    }
    fn unit_keys(&mut self) -> Result<&[u64], SiftError> {
        unsafe {
            let (src, cu) = self.parts_mut();
            if cu.keys.is_null() {
                let n = cu.v.nrows as usize;
                let keys = alloc_typed_in::<u64>(src.arena, n + 1, true)?;
                crate::core::unit_read::unit_keys(&mut cu.v, cu.sb, opt_slice_mut(keys, n))?;
                cu.keys = keys;
            }
            Ok(opt_slice(cu.keys, cu.v.nrows as usize))
        }
    }
    fn read_strs_inplace(
        &mut self,
        col: c_int,
        rows: Option<&[u32]>,
        m: u32,
        cx: McxtRef<'_>,
        vec: &mut SiftColVecC,
    ) -> Result<(), SiftError> {
        unsafe {
            self.read_idx(col, rows, m, cx, true, vec)?;
            let codes = opt_slice_mut(vec.codes.cast_mut(), vec.n as usize);
            let mut order = PgVec::with_capacity_in(cx, codes.len())?;
            for (k, &code) in codes.iter().enumerate() {
                if vec.nulls.is_null() || !bit_test(vec.nulls, k as u32) {
                    order.push((u64::from(code) << 32) | k as u64)?;
                }
            }
            order.sort_unstable();
            let mut bytes = PgVec::new_in(cx);
            let mut offsets = PgVec::with_capacity_in(cx, order.len() + 1)?;
            let mut buf = [0u8; SIFT_COL_DICT_MAX_ENTRY as usize];
            let mut previous = None;
            for &cur in order.iter() {
                let code = (cur >> 32) as u32;
                if previous != Some(code) {
                    offsets.push(bytes.len() as u32)?;
                    append_dict_entry(&mut bytes, Segment::from_ref(&*self.cu().seg), col, code, &mut buf)?;
                    previous = Some(code);
                }
                codes[cur as u32 as usize] = offsets.len() as u32 - 1;
            }
            let dict = alloc_typed_in::<SiftColDictC>(cx.as_ptr(), 1, true)?;
            (*dict).n = offsets.len() as u32;
            offsets.push(bytes.len() as u32)?;
            bytes.push(0)?;
            (*dict).off = offsets.into_slice()?.leak().as_ptr();
            (*dict).bytes = bytes.into_slice()?.leak().as_ptr().cast();
            vec.dict = dict;
            Ok(())
        }
    }
}
pub mod ops;
pub use ops::*;
