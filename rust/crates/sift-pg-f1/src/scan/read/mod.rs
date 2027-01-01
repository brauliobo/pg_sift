use crate::abi::ws::{SiftColLaneInfoC, SiftColSelC, SiftColUnitC, SiftColVecC};
use crate::c::CAbiHost;
use crate::common::key_to_tid;
use crate::common::{alloc_in_typed, alloc_zero_in_typed, palloc_typed, pg_alloc_aligned, pg_free};
use crate::consts::{
    SIFT_COL_DICT_MAX_ENTRY, SIFT_COL_IDXPAD, SIFT_COL_PAD, SIFT_COLL_CODE, SIFT_COLL_F64, SIFT_COLL_I32, SIFT_COLL_I64,
};
use crate::core::SiftCUnitViewC;
use crate::leaf::scan_visibility::{damage_corrupt_try, invariant_fail_try};
use crate::reader::unit::col_f8_from_key;
use crate::scan::unit::{ScanUnit, col_nwords};
use crate::scan::{
    ColGroupC, ColUnitC, SIFT_COLENC_ISTR, bit_test, cdict_match_try, cseg_dict_inplace, cseg_dict_lazy,
    cseg_dict_search_try, cseg_dict_view_lazy_try, filter_inline_text, host_fail, result_to_status, set_ones,
    status_out,
};
use crate::seg::segment::Segment;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::{SiftColDictC, SiftColValueC};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::col::{SIFT_COL_CMP_EQ, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f1_store::chunk::{Bitmap, Chunk, codes_below};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtOps, McxtRef, PgVec};
static EMPTY_CSTR: [u8; 1] = [0];
/// The bits of `rows`, all of them for `None`, or null when none is set.
fn gather_bits(cx: McxtRef<'_>, bits: Bitmap<'_>, rows: Option<&[u32]>) -> Result<*const u64, SiftError> {
    let Some(rows) = rows else {
        return Ok(crate::core::enc::stored_bits(bits));
    };
    if bits.is_empty() || !rows.iter().any(|&row| bits.get(row)) {
        return Ok(ptr::null());
    }
    let words = col_nwords(rows.len() as u32);
    // SAFETY: the context is alive, and the new array has `words` words.
    let (out, gathered) = unsafe {
        let out = alloc_zero_in_typed::<u64>(cx.as_ptr(), words)?;
        (out, opt_slice_mut(out, words))
    };
    for (word, rows) in gathered.iter_mut().zip(rows.chunks(64)) {
        *word = rows.iter().rev().fold(0, |word, &row| word << 1 | u64::from(bits.get(row)));
    }
    Ok(out)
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
        let ends_ptr = alloc_zero_in_typed::<u64>(arena, m as usize + 1)?;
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
        let out_ptr = pg_alloc_aligned(arena, total + 1, 8, false)?;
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
    let mut len = 0;
    // SAFETY: the entry is either in the open dictionary or copied into the caller's scratch space.
    unsafe {
        let entry = crate::seg::dict_exports::dict_get(seg, col, code, &mut len, buf.as_mut_ptr().cast());
        let data = crate::seg::hooks::seg_direct_result(seg.as_ptr(), entry)?;
        bytes.extend_from_slice(opt_slice(data.cast(), len as usize))
    }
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
            let keys = alloc_zero_in_typed::<i64>(arena_ptr, m as usize + SIFT_COL_PAD / 8)?;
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
                vec.nulls = gather_bits(arena, c.nulls, rows)?;
                vec.ovf = gather_bits(arena, c.ovf, rows)?;
            } else {
                let nulls_p = alloc_zero_in_typed::<u64>(arena_ptr, col_nwords(m))?;
                set_ones(nulls_p, m);
                vec.nulls = nulls_p;
            }
            match def.store {
                SIFT_COLS_INT => vec.i = keys,
                SIFT_COLS_F4 | SIFT_COLS_F8 => {
                    let f = alloc_in_typed::<f64>(arena_ptr, m as usize + 1)?;
                    for k in 0..m as usize {
                        *f.add(k) = col_f8_from_key(*keys.add(k));
                    }
                    vec.f = f;
                }
                SIFT_COLS_STR => {
                    let codes = alloc_in_typed::<u32>(arena_ptr, m as usize + 1)?;
                    for k in 0..m as usize {
                        *codes.add(k) = *keys.add(k) as u32;
                    }
                    vec.codes = codes;
                    if !codes_only {
                        let d = alloc_in_typed::<SiftColDictC>(arena_ptr, 1)?;
                        let mut lazy_ok = false;
                        if self.cu().dict_lazy && !self.cu().seg.is_null() && !self.is_inline(col)? {
                            cseg_dict_view_lazy_try(Segment::from_raw(self.cu().seg), col, d, &mut lazy_ok)?;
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
    fn group_expand(&self, group: c_int, rows: &[u32]) -> Result<(*mut u32, *mut u32, u32), SiftError> {
        unsafe {
            let arena = self.src().arena;
            let g = &*self.cu().grp.add(group as usize);
            let mut ne = 0u32;
            for &r in rows {
                ne += *g.counts.add(r as usize);
            }
            let off_arr = alloc_in_typed::<u32>(arena, rows.len() + 1)?;
            let pos_arr = alloc_in_typed::<u32>(arena, ne as usize + 1)?;
            ne = 0;
            for (k, &r) in rows.iter().enumerate() {
                *off_arr.add(k) = ne;
                let r = r as usize;
                for e in *g.eoff.add(r)..*g.eoff.add(r + 1) {
                    *pos_arr.add(ne as usize) = e;
                    ne += 1;
                }
            }
            *off_arr.add(rows.len()) = ne;
            Ok((off_arr, pos_arr, ne))
        }
    }
    fn ensure_group(&mut self, group: c_int) -> Result<*mut ColGroupC, SiftError> {
        unsafe {
            if !(*self.cu().grp.add(group as usize)).ready {
                self.ensure_group_loaded(group)?;
            }
            Ok(self.cu().grp.add(group as usize))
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
            let g = self.ensure_group(parent)?;
            let total = (*g).nelems;
            let (pos, ne, offsets) = match rows {
                None => (ptr::null(), total, (*g).eoff as *const u32),
                Some(rows) => {
                    let (offsets, pos, ne) = self.group_expand(parent, rows)?;
                    (pos as *const u32, ne, offsets as *const u32)
                }
            };
            let pos_slice = (!pos.is_null()).then(|| opt_slice(pos, ne as usize));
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
                let g = self.ensure_group(parent)?;
                sift_pg_base::zero::zero_slice(vec, 1);
                if (*g).selgen != self.cu().selc.gen_id {
                    let (seloff, selpos, selne) = self.group_expand(parent, rows)?;
                    (*g).seloff = seloff;
                    (*g).selpos = selpos;
                    (*g).selne = selne;
                    (*g).selgen = self.cu().selc.gen_id;
                }
                let (selpos, selne, nelems, seloff) = ((*g).selpos, (*g).selne, (*g).nelems, (*g).seloff);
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
                let keys = alloc_zero_in_typed::<u64>(src.arena, n + 1)?;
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
                    append_dict_entry(&mut bytes, Segment::from_raw(self.cu().seg), col, code, &mut buf)?;
                    previous = Some(code);
                }
                codes[cur as u32 as usize] = offsets.len() as u32 - 1;
            }
            let dict = alloc_zero_in_typed::<SiftColDictC>(cx.as_ptr(), 1)?;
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
