use crate::abi::ws::{SiftColLaneInfoC, SiftColSelC, SiftColUnitC, SiftColVecC};
use crate::c::CAbiHost;
use crate::common::key_to_tid;
use crate::consts::{
    SIFT_COL_DICT_MAX_ENTRY, SIFT_COL_IDXPAD, SIFT_COL_PAD, SIFT_COLL_CODE, SIFT_COLL_F64, SIFT_COLL_I32, SIFT_COLL_I64,
};

use crate::leaf::scan_visibility::{damage_corrupt_try, invariant_fail_try};
use crate::reader::unit::col_f8_from_key;
use crate::scan::unit::{ColGroup, GroupElements, GroupRows, ScanUnit};
use crate::scan::{
    SIFT_COLENC_ISTR, bit_test, cdict_match_try, cseg_dict_inplace, cseg_dict_lazy, cseg_dict_search_try,
    filter_inline_text, host_fail, set_ones,
};
use crate::seg::segment::Segment;
use crate::table::col::dict::{SiftCDictC, SiftColDictC, SiftColValueC};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::bits::mask_words;
use sift_abi::col::{SIFT_COL_CMP_EQ, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR};
use sift_f1_store::chunk::{Bitmap, Chunk, codes_below};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_base::pg::{McxtOps, McxtRef, PgVec};
static EMPTY_CSTR: [u8; 1] = [0];
fn gather_bits<'a>(cx: McxtRef<'a>, bits: Bitmap<'_>, rows: &[u32]) -> Result<Option<&'a [u64]>, SiftError> {
    if bits.is_empty() || !rows.iter().any(|&row| bits.get(row)) {
        return Ok(None);
    }
    let gathered = cx.alloc_zeroed_slice::<u64>(mask_words(rows.len()))?;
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
    let ends = arena.alloc_zeroed_slice::<u64>(m as usize + 1)?;
    vec.voff = ends.as_ptr();
    vec.vbytes = EMPTY_CSTR.as_ptr() as *const c_char;
    let Some(chunk) = chunk else {
        return Ok(());
    };
    let (from, texts) = chunk.texts(&CAbiHost)?;
    let text = |row: usize| from[row] as usize..from[row + 1] as usize;
    let row_at = |at: usize| rows.map_or(at, |rows| rows[at] as usize);
    let mut total = 0;
    for (at, end) in ends[1..].iter_mut().enumerate() {
        total += text(row_at(at)).len();
        *end = total as u64;
    }
    let bytes = arena.alloc_zeroed_slice::<u8>(total + 1)?;
    let mut out = &mut bytes[..total];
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
    vec.vbytes = bytes.as_ptr().cast();
    Ok(())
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
impl<'unit> ScanUnit<'_, 'unit> {
    fn dictionary_view(&mut self, col: c_int, lazy: bool) -> Result<SiftColDictC, SiftError> {
        use sift_pg_base::zero::FromZeros;
        let mut view = SiftColDictC::new_zeroed();
        if lazy
            && !self.is_inline(col)?
            && let Some(seg) = self.cu().seg
            && crate::seg::seg_checked(seg, |seg| unsafe {
                crate::seg::dict_exports::dict_view_lazy(seg, col, &mut view)
            })?
        {
            view.id = self.dict_id(col);
        } else {
            let dict = self.dict(col)?.map_or(ptr::null_mut(), |d| d.as_ptr());
            unsafe { crate::table::col::dict::sift_cdict_view(dict, self.dict_id(col), &mut view) };
        }
        Ok(view)
    }
    /// Codes of `col` for `rows` (every row when `None`) and the dictionary those codes belong to.
    pub(in crate::scan) fn codes_and_dict(
        &mut self,
        col: c_int,
        rows: Option<&[u32]>,
        lazy: bool,
    ) -> Result<(Option<Chunk<'unit>>, SiftColDictC), SiftError> {
        Ok((self.chunk_sel(col, rows)?, self.dictionary_view(col, lazy)?))
    }
    pub(in crate::scan) fn interned_dict(&mut self, col: c_int) -> Result<Option<PgRef<'unit, SiftCDictC>>, SiftError> {
        self.codes_and_dict(col, None, false)?;
        self.dict(col)
    }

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
        let store = self.src().schema().cols()[col as usize].store;
        let keys = arena.alloc_zeroed_slice::<i64>(m as usize + SIFT_COL_PAD / 8)?;
        let (chunk, view) = if store == SIFT_COLS_STR && !codes_only {
            self.codes_and_dict(col, rows, self.cu().dict_lazy)?
        } else {
            (self.chunk_sel(col, rows)?, <SiftColDictC as sift_pg_base::zero::FromZeros>::new_zeroed())
        };
        vec.store = i32::from(store);
        vec.n = m;
        crate::leaf::pg::test_read_fail(i64::from(col))?;
        if let Some(c) = chunk {
            if c.n != total {
                return Err(host_fail(|eb| damage_corrupt_try(c"chunk value count mismatch", eb)));
            }
            let keys = &mut keys[..m as usize];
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
        match store {
            SIFT_COLS_INT => vec.i = keys.as_ptr(),
            SIFT_COLS_F4 | SIFT_COLS_F8 => {
                let f = arena.alloc_zeroed_slice::<f64>(m as usize + 1)?;
                for (value, &key) in f.iter_mut().zip(keys.iter()) {
                    *value = col_f8_from_key(key);
                }
                vec.f = f.as_ptr();
            }
            SIFT_COLS_STR => {
                let codes = arena.alloc_zeroed_slice::<u32>(m as usize + 1)?;
                for (code, &key) in codes.iter_mut().zip(keys.iter()) {
                    *code = key as u32;
                }
                vec.codes = codes.as_ptr();
                if !codes_only {
                    codes_below(&codes[..m as usize], view.n + 1)?;
                    vec.dict = arena.alloc(view)?;
                }
            }
            SIFT_COLS_VAR => read_strs(arena, chunk, rows, m, vec)?,
            _ => {
                return Err(host_fail(|eb| invariant_fail_try(c"sift_col: storage class cannot be read yet", eb)));
            }
        }
        Ok(())
    }
    fn sel_positions(&mut self, bits: &[u64], n: u32, count: u32) -> Result<&'unit [u32], SiftError> {
        let bits = &bits[..(n as usize).div_ceil(64)];
        let arena = self.arena;
        let cu = self.cu_mut();
        let sc = &mut cu.selc;
        if let Some(rows) = sc.rows
            && sc.n == n
            && rows.len() == count as usize
            && sc.bits == bits
        {
            return Ok(rows);
        }
        let copy = arena.alloc_slice(bits)?;
        let out = arena.alloc_zeroed_slice::<u32>(count as usize + SIFT_COL_IDXPAD)?;
        let rows = crate::core::enc::selected_indices(bits, &mut out[..count as usize]);
        sc.generation += 1;
        (sc.n, sc.bits, sc.rows) = (n, copy, Some(rows));
        Ok(rows)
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
    fn ensure_group(&mut self, group: c_int) -> Result<(&mut ColGroup<'unit>, GroupElements<'unit>), SiftError> {
        if self.cu().groups[group as usize].elements.is_none() {
            self.ensure_group_loaded(group)?;
        }
        let group = &mut self.cu_mut().groups[group as usize];
        let elements = group.elements.ok_or_else(|| SiftError::invariant("a group without its elements"))?;
        Ok((group, elements))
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
            let parent = i32::from(self.src().schema().cols()[col as usize].parent);
            sift_pg_base::zero::zero_slice(vec, 1);
            if parent < 0 {
                let total = self.cu().v.nrows();
                return self.read_positions(col, rows, m, total, arena, codes_only, vec);
            }
            let cx = self.arena;
            let (_, elements) = self.ensure_group(parent)?;
            let total = elements.nelems;
            let (pos_slice, ne, offsets) = match rows {
                None => (None, total, elements.starts.as_ptr()),
                Some(rows) => {
                    let (off, pos) = Self::group_expand(cx, elements.starts, rows)?;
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
            let parent = i32::from(self.src().schema().cols()[col as usize].parent);
            let rows = sel.map(|(bits, n, count)| self.sel_positions(bits, n, count)).transpose()?;
            let m = rows.map_or(self.cu().v.nrows(), |r| r.len() as u32);
            if let Some(rows) = rows
                && parent >= 0
            {
                let generation = self.cu().selc.generation;
                let cx = self.arena;
                let (group, elements) = self.ensure_group(parent)?;
                sift_pg_base::zero::zero_slice(vec, 1);
                let selected = match group.selected.filter(|selected| selected.generation == generation) {
                    Some(selected) => selected,
                    None => {
                        let (starts, positions) = Self::group_expand(cx, elements.starts, rows)?;
                        *group.selected.insert(GroupRows { generation, starts, positions })
                    }
                };
                let (positions, n) = (selected.positions, selected.positions.len() as u32);
                self.read_positions(col, Some(positions), n, elements.nelems, arena, codes_only, vec)?;
                vec.offsets = selected.starts.as_ptr();
                vec.nrows = m;
                return Ok(());
            }
            self.read_idx(col, rows, m, arena, codes_only, vec)
        }
    }
    fn unit_keys(&mut self) -> Result<&[u64], SiftError> {
        let arena = self.arena;
        let cu = self.cu_mut();
        let n = cu.v.nrows() as usize;
        if let Some(keys) = cu.keys {
            return Ok(&keys[..n]);
        }
        let keys = arena.alloc_zeroed_slice::<u64>(n + 1)?;
        cu.v.keys(cu.sb, &mut keys[..n])?;
        cu.keys = Some(keys);
        Ok(&keys[..n])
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
                if vec.nulls.is_null() || !bit_test(crate::guard::opt_slice(vec.nulls, (k as usize >> 6) + 1), k as u32)
                {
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
                    let seg = self.cu().seg.ok_or_else(|| SiftError::invariant("stored codes without a segment"))?;
                    append_dict_entry(&mut bytes, seg, col, code, &mut buf)?;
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
