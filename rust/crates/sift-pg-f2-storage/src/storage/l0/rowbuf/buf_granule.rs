use super::buf::*;
use super::*;
use crate::f2::storage::abi::base::CColIn;
use crate::f2::storage::abi::granule::{CGranuleView, CStrCell};
use crate::f2::storage::abi::granule_gp::{SIFT_CHINT_AUTO, SIFT_CHINT_LIST, sift_r3_mcxt_current};
use crate::f2::storage::abi::views::GranuleViewRef;
use crate::f2::storage::codec::p1::wire::rb_ctx_create_pair;
use crate::f2::storage::common::{invalid_err, pg_mcxt_delete};
use crate::f2::storage::granule::core::{
    exc_payload_one, sift_rs_granule_chunk_len, sift_rs_granule_dict_codes, sift_rs_granule_f8, sift_rs_granule_ints,
    sift_rs_granule_strs_range, sift_rs_granule_tags, sift_rs_granule_tids_head,
};
use core::ffi::{CStr, c_int};
use core::mem::MaybeUninit;
use core::ops::{Deref, DerefMut, Range};
use core::ptr::{self, NonNull};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::dict::CodeMap;
use sift_f2_l0::rows::RowHead;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_slice};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::zero::FromZeros;

/// The columns to read of a granule, and where its part has them.
#[derive(Copy, Clone, Debug)]
struct RowBufColumns<'a> {
    remap: Option<Remap<'a>>,
    want: Option<&'a [bool]>,
}

/// Where a part has the columns of its table, when these changed after it was written.
#[derive(Copy, Clone, Debug)]
struct Remap<'a> {
    places: &'a [i16],
    missing: &'a [CSiftCell],
    scales: &'a [i16],
}

impl<'a> RowBufColumns<'a> {
    /// # Safety
    /// `remap` and `want` must be null or readable for `'a`, `want` for `ncols` columns.
    unsafe fn new(remap: *const CSiftColRemap, want: *const bool, ncols: usize) -> Result<Self, SiftError> {
        // SAFETY: the caller promises it, and the arrays of a remap have an entry per column.
        unsafe {
            let remap = remap.as_ref();
            if remap.is_some_and(|remap| remap.ncols.max(0) as usize != ncols) {
                return Err(invalid_err("a part is remapped only for a table, whose columns are those of the rows"));
            }
            let remap = remap.map(|remap| Remap {
                places: opt_slice(remap.phys, ncols),
                missing: opt_slice(remap.missing.cast(), ncols),
                scales: opt_slice(remap.num64_scale, ncols),
            });
            Ok(Self { remap, want: (!want.is_null()).then(|| opt_slice(want, ncols)) })
        }
    }
    fn wants(&self, c: usize) -> bool {
        self.want.is_none_or(|want| want[c])
    }
    /// The place of column `c` in the part, or the value that all its rows have.
    fn place(&self, c: usize) -> Result<c_int, &'a CSiftCell> {
        match self.remap {
            Some(remap) if remap.places[c] < 0 => Err(&remap.missing[c]),
            Some(remap) => Ok(remap.places[c].into()),
            None => Ok(c as c_int),
        }
    }
    /// The scale of column `c` when the part has it as integers and the table as numerics.
    fn scale(&self, c: usize) -> Option<u8> {
        self.remap.and_then(|remap| remap.scales.get(c)).filter(|&&scale| scale >= 0).map(|&scale| scale as u8)
    }
}

/// Values of a column of a granule: the texts are of the values that were asked for, everything else of all values.
struct DecodedCol {
    nulls: Vec<bool>,
    tags: Vec<u8>,
    ints: Vec<i64>,
    floats: Vec<f64>,
    texts: Vec<CStrCell>,
}

/// A granule that is read into a row buffer, and the memory for one of its columns at a time.
struct GranuleReader<'a> {
    view: GranuleViewRef<'a>,
    columns: RowBufColumns<'a>,
    code_maps: &'a [Option<CodeMap>],
    column_cx: *mut sift_abi::HostMemCtx,
}

impl GranuleReader<'_> {
    /// Values `at` of column `c` of `rb`, at place `pc` in the part. The texts live in the current context.
    fn decode(&self, rb: &CRowBuf, c: usize, pc: c_int, at: &Range<usize>) -> Result<DecodedCol, SiftError> {
        let (v, mut len, mut ntags) = (self.view.as_raw(), 0, 0);
        // SAFETY: each array has room for all values of the column, and that of the texts for those of `at`.
        unsafe {
            sift_rs_granule_chunk_len(v, pc, &mut len)?;
            let room = len.max(1) as usize;
            let mut d = DecodedCol {
                nulls: vec![false; room],
                tags: vec![0; room],
                ints: Vec::new(),
                floats: Vec::new(),
                texts: Vec::new(),
            };
            let no_text = CStrCell { p: ptr::null(), len: 0, isnull: true };
            sift_rs_granule_tags(v, pc, d.tags.as_mut_ptr(), &mut ntags)?;
            if let Some(scale) = self.columns.scale(c) {
                let mut ints = vec![0; room];
                sift_rs_granule_ints(v, pc, ints.as_mut_ptr(), d.nulls.as_mut_ptr())?;
                for r in at.clone() {
                    let (mut p, mut len) =
                        if d.tags[r] != 0 { exc_payload_one(v, pc, r as c_int)? } else { (ptr::null(), 0) };
                    if p.is_null() && !d.nulls[r] {
                        sift_r3_rb_num64_datum_try(ints[r], scale, &mut p, &mut len)?;
                    }
                    d.texts.push(CStrCell { p, len, isnull: p.is_null() });
                    d.tags[r] = 0;
                }
            } else if rb.is_int(c) {
                d.ints = vec![0; room];
                if let Some(Some(map)) = self.code_maps.get(c) {
                    sift_rs_granule_dict_codes(v, pc, &map.codes, &mut d.ints, &mut d.nulls)?;
                } else {
                    sift_rs_granule_ints(v, pc, d.ints.as_mut_ptr(), d.nulls.as_mut_ptr())?;
                }
            } else if rb.is_float(c) {
                d.floats = vec![0.0; room];
                sift_rs_granule_f8(v, pc, d.floats.as_mut_ptr(), d.nulls.as_mut_ptr())?;
            } else {
                d.texts = vec![no_text; at.len().max(1)];
                let (from, to) = (at.start as c_int, at.end as c_int);
                sift_rs_granule_strs_range(v, pc, from, to, false, d.texts.as_mut_ptr())?;
            }
            Ok(d)
        }
    }

    /// Sets the values from `first` on of column `c` to values `at` of the granule, and returns the values read.
    fn copy_column(
        &self,
        rb: &mut CRowBuf,
        c: usize,
        first: usize,
        at: &Range<usize>,
    ) -> Result<Option<DecodedCol>, SiftError> {
        let null_cell = CSiftCell { isnull: true, ..CSiftCell::default() };
        let place = self.columns.place(c);
        let pc = match place {
            Ok(pc) if self.columns.wants(c) => pc,
            _ => {
                let value = place.err().unwrap_or(&null_cell);
                for i in 0..at.len() {
                    // SAFETY: the value of a missing column is readable.
                    unsafe { rb.set_host_cell(c, first + i, value)? };
                }
                return Ok(None);
            }
        };
        // SAFETY: the context is that of one column at a time.
        let cx = unsafe { PgMcxtGuard::switch(self.column_cx.cast()) };
        let d = self.decode(rb, c, pc, at)?;
        let as_text = !rb.is_int(c) && !rb.is_float(c);
        for (i, r) in at.clone().enumerate() {
            let mut cell = CSiftCell { tag: d.tags[r], isnull: d.nulls[r], ..CSiftCell::default() };
            if as_text {
                (cell.isnull, cell.s, cell.slen) = (d.texts[i].isnull, d.texts[i].p, d.texts[i].len);
            } else {
                cell.i = d.ints.get(r).copied().unwrap_or(0);
                cell.f = d.floats.get(r).copied().unwrap_or(0.0);
            }
            if cell.tag != 0 {
                (cell.xp, cell.xplen) = exc_payload_one(self.view.as_raw(), pc, r as c_int)?;
            }
            // SAFETY: the text and the payload are in the context of the column or in the granule.
            unsafe { rb.set_host_cell(c, first + i, &cell)? };
        }
        drop(cx);
        // SAFETY: what the column had in its context was copied.
        unsafe { (crate::host::bindings().crt.sift_mem_reset_release)(self.column_cx.cast()) };
        Ok(Some(d))
    }
}

/// The first element of each of `n` rows and the number of all elements, from a column of counts.
fn starts_of(counts: &DecodedCol, n: usize) -> Vec<u32> {
    let mut next = 0;
    let counts =
        counts.nulls.iter().zip(&counts.ints).take(n).map(|(&null, &count)| if null { 0 } else { count as u32 });
    core::iter::once(0)
        .chain(counts.map(|count| {
            next += count;
            next
        }))
        .collect()
}

impl CRowBuf {
    /// Adds rows `at` of the granule after the last row, with their versions, or frozen without.
    fn add_granule(
        &mut self,
        from: &GranuleReader<'_>,
        versions: Option<&[CRowVer]>,
        spec: &CSiftPartSpec,
        at: Range<usize>,
    ) -> Result<(), SiftError> {
        let (n, base) = (usize::from(from.view.nrows()), self.rows());
        self.reserve(at.len())?;
        let mut tids = vec![0u64; n.max(1)];
        // SAFETY: the array has room for the rows of the granule.
        unsafe { sift_rs_granule_tids_head(from.view.as_raw(), n as c_int, tids.as_mut_ptr())? };
        self.set_heads(&tids[at.clone()], versions);
        let mut starts = vec![None; self.columns()];
        for (c, starts) in starts.iter_mut().enumerate() {
            if self.group_of(c).is_none()
                && let Some(d) = from.copy_column(self, c, base, &at)?
                && self.is_group(c)
            {
                *starts = Some(starts_of(&d, n));
            }
        }
        for group in 0..self.groups().len() {
            let g = self.groups()[group] as usize;
            self.add_granule_elems(from, group, starts[g].as_deref(), &at)?;
        }
        self.set_keys(spec, &tids[at.clone()])?;
        self.0.n += at.len() as c_int;
        Ok(())
    }

    /// Sets the addresses and versions of the rows after the last one.
    fn set_heads(&mut self, tids: &[u64], versions: Option<&[CRowVer]>) {
        let base = self.rows();
        assert!(base + tids.len() <= self.0.max.max(0) as usize);
        // SAFETY: the arrays have room for these rows.
        let [xmins, cmins, subxids] = unsafe {
            write_slice(self.0.tid.wrapping_add(base), tids);
            [self.0.xmin, self.0.cmin, self.0.subxid]
                .map(|array| opt_slice_mut(array.wrapping_add(base).cast::<MaybeUninit<u32>>(), tids.len()))
        };
        subxids.fill(MaybeUninit::new(0));
        let Some(versions) = versions else {
            xmins.fill(MaybeUninit::new(FROZEN_TRANSACTION_ID));
            cmins.fill(MaybeUninit::new(0));
            return;
        };
        for ((xmin, cmin), version) in xmins.iter_mut().zip(cmins).zip(versions) {
            xmin.write(version.xmin);
            cmin.write(version.cmin);
        }
    }

    /// Adds the elements that rows `at` have in the group at place `group`, whose first ones `starts` has per row of
    /// the granule; without it the rows have none.
    fn add_granule_elems(
        &mut self,
        from: &GranuleReader<'_>,
        group: usize,
        starts: Option<&[u32]>,
        at: &Range<usize>,
    ) -> Result<(), SiftError> {
        let g = self.groups()[group] as usize;
        let (base, first) = (self.rows(), self.elems(g));
        let begin = starts.map_or(0, |starts| starts[at.start]);
        let elems = begin as usize..starts.map_or(0, |starts| starts[at.end]) as usize;
        // SAFETY: the starts of a group have room for each row and for the end.
        let to = unsafe {
            let array = self.col_ptr(|a| a.estart, g).wrapping_add(base);
            opt_slice_mut(array.cast::<MaybeUninit<u32>>(), at.len() + 1)
        };
        for (i, to) in to.iter_mut().enumerate() {
            to.write(first as u32 + starts.map_or(0, |starts| starts[at.start + i] - begin));
        }
        for place in 0..self.members(group).len() {
            let c = self.members(group)[place] as usize;
            if starts.is_some() && from.columns.wants(c) {
                self.reserve_elems(c, first as u64 + elems.len() as u64)?;
                if !elems.is_empty() {
                    from.copy_column(self, c, first, &elems)?;
                }
            }
        }
        // SAFETY: a group has a number of elements.
        unsafe { opt_slice_mut(self.0.nelem, self.columns())[g] += elems.len() as u32 };
        Ok(())
    }

    /// Sets the keys of the rows after the last one, whose values and addresses are set.
    fn set_keys(&mut self, spec: &CSiftPartSpec, tids: &[u64]) -> Result<(), SiftError> {
        let base = self.rows();
        let mut cells = vec![CSiftCell::default(); self.columns()];
        // SAFETY: a spec has a column for each of its sort columns, the keys have room for these rows, and their values are set.
        unsafe {
            let keys = self.0.keys.wrapping_add(base).cast::<MaybeUninit<[u8; SIFT_BOUND_BYTES]>>();
            let (sort_cols, keys) =
                (opt_slice(spec.sort_cols, spec.nsort.max(0) as usize), opt_slice_mut(keys, tids.len()));
            for (i, (&tid, key)) in tids.iter().zip(keys).enumerate() {
                for col in sort_cols.iter().map(|&col| usize::from(col)) {
                    cells[col] = self.written_cell(col, base + i);
                }
                key.write(pack_row_key(spec, &cells, Some(tid))?);
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rowbuf_cell(rb: *const CRowBuf, c: c_int, idx: c_int) -> CSiftCell {
    // SAFETY: the caller hands over a row buffer.
    unsafe { &*rb }.cell(c as usize, idx as usize)
}
pub fn sift_rowbuf_rows(rb: &CRowBuf, cols: &mut [CColIn], spec: &CSiftPartSpec) -> Result<CRows, SiftError> {
    let ncols = rb.ncols.max(0) as usize;
    if cols.len() < spec.ncols.max(0) as usize || cols.len() < ncols {
        return Err(invalid_err("row buffer column records"));
    }
    unsafe {
        for (c, col) in cols.iter_mut().enumerate().take(ncols) {
            let raw_h = if spec.hints.is_null() { SIFT_CHINT_AUTO } else { *spec.hints.add(c) };
            let hint = if rb.is_group(c) { SIFT_CHINT_LIST } else { raw_h & !SIFT_CHINT_ASTEXT };
            let key_leaf = !spec.key_leaf.is_null() && *spec.key_leaf.add(c);
            let scale = if spec.scales.is_null() { 0 } else { *spec.scales.add(c) as i8 };
            *col = CColIn {
                kind: rb.kind(c),
                _pad0: 0,
                i: rb.col_ptr(|a| a.i, c).cast_const(),
                f: rb.col_ptr(|a| a.f, c).cast_const(),
                s: rb.col_ptr(|a| a.s, c).cast_const(),
                slen: rb.col_ptr(|a| a.slen, c).cast_const(),
                isnull: rb.col_ptr(|a| a.isnull, c).cast_const(),
                tag: rb.col_ptr(|a| a.tag, c).cast_const(),
                hint,
                _pad1: u8::from(key_leaf),
                scale,
                _pad2: 0,
                group1: rb.group_of(c).map_or(0, |group| group as u16 + 1),
                _pad3: 0,
                eoff: rb.col_ptr(|a| a.estart, c).cast_const(),
                _res0: rb.col_ptr(|a| a.xpay, c).cast(),
                _res1: rb.col_ptr(|a| a.xplen, c).cast(),
                dcode: ptr::null(),
                pdict: ptr::null(),
                astext: !spec.hints.is_null() && (raw_h & SIFT_CHINT_ASTEXT) != 0,
                _tail: [0; 15],
            };
        }
        let mut rows: CRows = FromZeros::new_zeroed();
        rows.nrows = rb.n;
        rows.ncols = rb.ncols;
        rows.tid = rb.tid.cast_const();
        rows.xmin = rb.xmin.cast_const();
        rows.cmin = rb.cmin.cast_const();
        rows.cols = cols.as_ptr();
        rows.keys = rb.keys.cast_const();
        rows.sort_cols = spec.sort_cols;
        rows.sort_flags = spec.sort_flags.as_ptr();
        rows.nsort = spec.nsort;
        rows.preagg = spec.preagg;
        rows.preagg_decl = spec.preagg_decl;
        rows.map_key = spec.map_key;
        rows.time_col = spec.time_col;
        rows.time_cols = spec.time_cols;
        rows.compress_alg = spec.compress_alg;
        rows.kll = spec.kll;
        rows.skip_decl = spec.skip_decl;
        rows.col_ids = spec.col_ids;
        rows.ncol_ids = spec.ncol_ids;
        rows.defaults = spec.defaults;
        rows.defaults_len = spec.defaults_len;
        rows.defaults_stamp = spec.defaults_stamp;
        Ok(rows)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_free(rb: *mut CRowBuf) {
    if !rb.is_null() {
        unsafe { pg_mcxt_delete((&*rb).cx) };
    }
}
/// The owner of a row buffer; drop deletes it with the memory context it lives in.
#[derive(Debug)]
pub struct RowBufGuard(NonNull<CRowBuf>);
impl RowBufGuard {
    /// An empty buffer in a child of the current memory context.
    ///
    /// # Safety
    /// The arrays of `spec` have an entry for each of its columns, and the current context outlives the buffer.
    pub unsafe fn new(spec: &CSiftPartSpec, name: &CStr) -> Result<Self, SiftError> {
        // SAFETY: the caller promises it.
        unsafe { CRowBuf::create(spec, name).map(Self) }
    }
    pub(crate) fn into_raw(self) -> *mut CRowBuf {
        core::mem::ManuallyDrop::new(self).as_ptr()
    }

    pub const fn as_ptr(&self) -> *mut CRowBuf {
        self.0.as_ptr()
    }
}
impl Deref for RowBufGuard {
    type Target = CRowBuf;
    fn deref(&self) -> &CRowBuf {
        // SAFETY: the guard owns a live buffer.
        unsafe { self.0.as_ref() }
    }
}
impl DerefMut for RowBufGuard {
    fn deref_mut(&mut self) -> &mut CRowBuf {
        // SAFETY: the guard owns the buffer alone.
        unsafe { self.0.as_mut() }
    }
}
impl Drop for RowBufGuard {
    fn drop(&mut self) {
        // SAFETY: the guard owns a live buffer.
        unsafe { sift_rowbuf_free(self.0.as_ptr()) };
    }
}
pub unsafe fn sift_r3_rowbuf_add(
    rb: &mut CRowBuf,
    tid: u64,
    xmin: u32,
    cmin: u32,
    subxid: u32,
    key: *const u8,
    cells: *const CSiftCell,
    elem: *const *const CSiftCell,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let key = key.cast::<[u8; SIFT_BOUND_BYTES]>().as_ref();
        let (cells, elem) = (opt_slice(cells, rb.columns()), opt_slice(elem, rb.columns()));
        rb.add_row(RowHead { tid, xmin, cmin, subxid }, key.unwrap_or(&[0; SIFT_BOUND_BYTES]), cells, elem)
    }
}
pub unsafe fn sift_r3_row_key(
    spec: *const CSiftPartSpec,
    cells: *const CSiftCell,
    tid: u64,
    has_tid: bool,
    key: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the caller hands over a cell per column and room for a key.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let spec = &*spec;
            let cells = opt_slice(cells, spec.ncols.max(0) as usize);
            write_slice(key, &pack_row_key(spec, cells, has_tid.then_some(tid))?);
            Ok(())
        })
    }
}

pub unsafe fn sift_r3_rowbuf_add_granule_ex(
    rb: &mut CRowBuf,
    v: &CGranuleView,
    vers: *const CRowVer,
    spec: *const CSiftPartSpec,
    code_maps: &[Option<CodeMap>],
    remap: *const CSiftColRemap,
    r0: c_int,
    r1: c_int,
    want: *const bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: the caller hands over a row buffer, a granule of the same columns and a version per row of it.
    unsafe {
        let at = r0.max(0) as usize..r1.max(r0).max(0) as usize;
        let columns = RowBufColumns::new(remap, want, rb.columns())?;
        let versions = (!vers.is_null()).then(|| opt_slice(vers.add(at.start), at.len()));
        let (names, parent) = ((c"sift granule rows", c"sift granule column"), sift_r3_mcxt_current());
        let (rows_cx, column_cx) =
            rb_ctx_create_pair(&*parent, names.0, names.1, true, |cx| pg_mcxt_delete(cx.cast()))?;
        let cx = PgMcxtGuard::switch(rows_cx.cast());
        let view = GranuleViewRef::from_ref(v);
        let from = GranuleReader { view, columns, code_maps, column_cx: column_cx.cast() };
        let added = rb.add_granule(&from, versions, &*spec, at);
        drop(cx);
        (crate::host::bindings().crt.sift_mem_delete_release)(rows_cx.cast());
        added
    }
}
