use crate::c::sift_host_realloc;
use crate::f2::consts::{SIFT_F2S_SRC_CACHED_SLAB, SIFT_F2S_SRC_PART};
use crate::f2::cube::abi::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP, SiftScopeRowsFullC};
use crate::guard::{err_from_buf, opt_slice, opt_slice_mut};
use crate::scope::store::caches::CSiftScopeSpan;

use crate::scope::store::structs::CScopeRowSet;
use crate::scope::store::{host_palloc, host_pfree};
use crate::shared::{SiftMeasMaskC, SiftScopeNeedMaskC};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::delta_plan::SpanBounds;
use sift_f2_scope_store::over_exec::{compute_run_first, permute_column_in_place, rowset_next_cap, rowset_sort_perm};
use sift_host::SiftError;
const SIFT_SCOPE_TOPK_EXTRA: usize = 3;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSlabExact {
    pub path: SiftMeasMaskC,
    pub dim: u32,
    pub pad0: u32,
    pub map: SiftMeasMaskC,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDvDeltaEntry {
    pub nrows: u32,
    pub nselected: u32,
    pub selected: *mut u64,
    pub nmeas: u16,
    pub ndims: u16,
    pub has_time: bool,
    pub pad0: [u8; 3],
    pub member: *mut i64,
    pub time: *mut i64,
    pub time_null: *mut u8,
    pub dim: [*mut i64; SIFT_SCOPE_DIMS_CAP],
    pub meas: [*mut i64; SIFT_SCOPE_MEAS_CAP as usize],
    pub meas_null: [*mut u8; SIFT_SCOPE_MEAS_CAP as usize],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSlabCacheEntry {
    pub columns: CSiftDvDeltaEntry,
    pub nrings: u8,
    pub is_href: bool,
    pub pad0: [u8; 6],
    pub exact: CSiftSlabExact,
    pub time_min: i64,
    pub time_max: i64,
    pub tid: *mut u64,
    pub raw_row: *mut u32,
    pub granule: *mut u32,
    pub ring: [*mut i64; SIFT_SCOPE_TOPK_EXTRA],
    pub ring_null: [*mut u8; SIFT_SCOPE_TOPK_EXTRA],
}
crate::scope::store::pg::pg_safe_fns! {
    host_repalloc<T>(slot: &mut *mut T, bytes: usize) -> Result<(), SiftError> => { let mut eb = SiftErrBuf::uninit_header(); let next = sift_host_realloc((*slot).cast(), ptr::null_mut(), bytes.max(1), eb.as_mut_ptr()); if next.is_null() { return Err(err_from_buf(SiftStatus::ErrOom, &eb)); } *slot = next.cast::<T>(); Ok(()) };
}
fn regrow_col<T>(slot: &mut *mut T, cap: usize) -> Result<(), SiftError> {
    let bytes = cap
        .checked_mul(size_of::<T>())
        .ok_or_else(|| SiftError::limit("rowset column size overflow", "Select fewer rows of the scope."))?;
    if slot.is_null() {
        *slot = host_palloc(bytes, false)?.cast::<T>();
    } else {
        host_repalloc(slot, bytes)?;
    }
    Ok(())
}
fn grow_rowset_inner(
    a: &mut CScopeRowSet,
    extra: u32,
    has_time: bool,
    nrings: usize,
    ndims: usize,
    nmeas: usize,
) -> Result<(), SiftError> {
    let Some(new_cap_u32) = rowset_next_cap(a.n, a.cap, extra) else {
        return Ok(());
    };
    let cap = new_cap_u32 as usize;
    regrow_col(&mut a.member, cap)?;
    regrow_col(&mut a.src, cap)?;
    regrow_col(&mut a.g, cap)?;
    regrow_col(&mut a.row, cap)?;
    if a.want_rings {
        regrow_col(&mut a.tid, cap)?;
    }
    if has_time {
        regrow_col(&mut a.time, cap)?;
        regrow_col(&mut a.time_null, cap)?;
    }
    if a.want_rings {
        for q in 1..nrings.min(SIFT_SCOPE_TOPK_EXTRA + 1) {
            regrow_col(&mut a.ring[q - 1], cap)?;
            regrow_col(&mut a.ring_null[q - 1], cap)?;
        }
    }
    for d in 0..ndims.min(SIFT_SCOPE_DIMS_CAP) {
        if ((a.need.dim_mask >> d) & 1) != 0 {
            regrow_col(&mut a.dim[d], cap)?;
        }
    }
    let mm = a.need.meas_mask.to_wire().or(a.need.map_mask.to_wire());
    for m in 0..nmeas.min(SIFT_SCOPE_MEAS_CAP as usize) {
        if mm.test(m as u32) {
            regrow_col(&mut a.meas[m], cap)?;
            regrow_col(&mut a.meas_null[m], cap)?;
        }
    }
    a.cap = new_cap_u32;
    Ok(())
}
pub(crate) fn sift_rs_f2b_rowset_room(
    a: &mut CScopeRowSet,
    extra: u32,
    has_time: bool,
    nrings: u32,
    ndims: u16,
    nmeas: u16,
) -> Result<(), sift_host::SiftError> {
    let rs = &mut *a;
    grow_rowset_inner(rs, extra, has_time, nrings as usize, usize::from(ndims), usize::from(nmeas))
}
#[inline]
pub(crate) unsafe fn col_put<T: Copy>(dst: *mut T, k: usize, val: T) {
    if !dst.is_null() {
        unsafe { opt_slice_mut(dst, k + 1)[k] = val };
    }
}
#[inline]
pub(crate) unsafe fn col_copy_elem<T: Copy>(dst: *mut T, k: usize, src: *const T, i: usize) {
    if !dst.is_null() && !src.is_null() {
        unsafe { opt_slice_mut(dst, k + 1)[k] = opt_slice(src, i + 1)[i] };
    }
}
pub(crate) trait RowBufExt {
    fn col_i(&self, col: usize) -> &[i64];
    fn col_f(&self, col: usize) -> &[f64];
    fn col_null(&self, col: usize) -> &[bool];
    fn col_tag(&self, col: usize) -> Option<&[u8]>;
    fn col_estart(&self, col: usize) -> &[u32];
    fn col_i_at(&self, col: usize, idx: usize) -> i64;
    fn col_f_at(&self, col: usize, idx: usize) -> f64;
    fn col_null_at(&self, col: usize, idx: usize) -> bool;
    fn col_tag_at(&self, col: usize, idx: usize) -> Option<u8>;
    fn col_str_at(&self, col: usize, idx: usize) -> &[u8];
}
impl RowBufExt for crate::scope::store::cfg::structs::CRowBuf {
    crate::scope::store::pg::pg_safe_methods! {
        col_i(&self, col: usize) -> &[i64] => opt_slice(opt_slice(self.i, col + 1)[col], self.n.max(0) as usize);
        col_f(&self, col: usize) -> &[f64] => opt_slice(opt_slice(self.f, col + 1)[col], self.n.max(0) as usize);
        col_null(&self, col: usize) -> &[bool] => opt_slice(opt_slice(self.isnull, col + 1)[col], self.n.max(0) as usize);
        col_tag(&self, col: usize) -> Option<&[u8]> => (!self.tag.is_null()).then(|| opt_slice(self.tag, col + 1)[col]).filter(|p| !p.is_null()).map(|p| opt_slice(p, self.n.max(0) as usize));
        col_estart(&self, col: usize) -> &[u32] => opt_slice(opt_slice(self.estart, col + 1)[col], self.n.max(0) as usize + 1);
        col_i_at(&self, col: usize, idx: usize) -> i64 => opt_slice(opt_slice(self.i, col + 1)[col], idx + 1)[idx];
        col_f_at(&self, col: usize, idx: usize) -> f64 => opt_slice(opt_slice(self.f, col + 1)[col], idx + 1)[idx];
        col_null_at(&self, col: usize, idx: usize) -> bool => opt_slice(opt_slice(self.isnull, col + 1)[col], idx + 1)[idx];
        col_tag_at(&self, col: usize, idx: usize) -> Option<u8> => (!self.tag.is_null()).then(|| opt_slice(self.tag, col + 1)[col]).filter(|p| !p.is_null()).map(|p| opt_slice(p, idx + 1)[idx]);
        col_str_at(&self, col: usize, idx: usize) -> &[u8] => opt_slice(opt_slice(opt_slice(self.s, col + 1)[col], idx + 1)[idx].cast(), opt_slice(opt_slice(self.slen, col + 1)[col], idx + 1)[idx] as usize);
    }
}
pub(crate) fn sift_rs_f2b_rowset_put_rows(
    a: &mut CScopeRowSet,
    src_r: &SiftScopeRowsFullC,
    rows: impl Iterator<Item = (usize, u32)>,
    nrings: u32,
    ndims: u16,
    nmeas: u16,
) {
    unsafe {
        let rs = &mut *a;
        let src_tag = SIFT_F2S_SRC_PART | (rs.cur_slot as u32);
        let cur_g = rs.cur_g;
        let nr = (nrings as usize).min(SIFT_SCOPE_TOPK_EXTRA + 1);
        let nd = usize::from(ndims).min(SIFT_SCOPE_DIMS_CAP);
        let nm = usize::from(nmeas).min(SIFT_SCOPE_MEAS_CAP as usize);
        for (i, raw_row) in rows {
            let k = rs.n as usize;
            col_copy_elem(rs.member, k, src_r.member, i);
            col_put(rs.src, k, src_tag);
            col_put(rs.g, k, cur_g);
            col_put(rs.row, k, raw_row);
            col_copy_elem(rs.time, k, src_r.time, i);
            col_copy_elem(rs.time_null, k, src_r.time_null, i);
            if rs.want_rings {
                col_put(rs.tid, k, 0);
                for q in 1..nr {
                    col_copy_elem(rs.ring[q - 1], k, src_r.extra[q - 1], i);
                    col_copy_elem(rs.ring_null[q - 1], k, src_r.extra_null[q - 1], i);
                }
            }
            crate::scope::store::dv_rt::copy_dims_meas_row(
                &rs.dim,
                &rs.meas,
                &rs.meas_null,
                k,
                &src_r.dim,
                &src_r.meas,
                &src_r.meas_null,
                i,
                nd,
                nm,
            );
            rs.n += 1;
        }
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_rs_f2b_rowset_finish_cols(
    a: &mut CScopeRowSet,
    nrings: u32,
    ndims: u16,
    nmeas: u16,
    dset_filter_meas_p1: u8,
) -> Result<(), sift_host::SiftError> => {
        let rs = &mut *a;
        let n = rs.n as usize;
        let nr = (nrings as usize).min(SIFT_SCOPE_TOPK_EXTRA + 1);
        let nd = usize::from(ndims).min(SIFT_SCOPE_DIMS_CAP);
        let nm = usize::from(nmeas).min(SIFT_SCOPE_MEAS_CAP as usize);
        let members = opt_slice(rs.member, n);
        let perm = rowset_sort_perm(members);
        let mut cols: Vec<(*mut *mut u8, usize)> = Vec::with_capacity(64);
        cols.push(((&mut rs.member as *mut *mut i64).cast(), size_of::<i64>()));
        cols.push(((&mut rs.src as *mut *mut u32).cast(), size_of::<u32>()));
        cols.push(((&mut rs.g as *mut *mut u32).cast(), size_of::<u32>()));
        cols.push(((&mut rs.row as *mut *mut u32).cast(), size_of::<u32>()));
        if !rs.tid.is_null() {
            cols.push(((&mut rs.tid as *mut *mut u64).cast(), size_of::<u64>()));
        }
        if !rs.time.is_null() {
            cols.push(((&mut rs.time as *mut *mut i64).cast(), size_of::<i64>()));
            cols.push(((&mut rs.time_null as *mut *mut u8), 1));
        }
        for q in 1..nr {
            if !rs.ring[q - 1].is_null() {
                cols.push(((&mut rs.ring[q - 1] as *mut *mut i64).cast(), size_of::<i64>()));
                cols.push(((&mut rs.ring_null[q - 1] as *mut *mut u8), 1));
            }
        }
        for d in 0..nd {
            if !rs.dim[d].is_null() {
                cols.push(((&mut rs.dim[d] as *mut *mut i64).cast(), size_of::<i64>()));
            }
        }
        for m in 0..nm {
            if !rs.meas[m].is_null() {
                cols.push(((&mut rs.meas[m] as *mut *mut i64).cast(), size_of::<i64>()));
                cols.push(((&mut rs.meas_null[m] as *mut *mut u8), 1));
            }
        }
        if n > 0 {
            for &(ptr_slot, width) in &cols {
                let base = *ptr_slot;
                if !base.is_null() {
                    let buf = opt_slice_mut(base, n * width);
                    permute_column_in_place(buf, width, &perm);
                }
            }
        }
        let sorted_members = opt_slice(rs.member, n);
        let rf = compute_run_first(sorted_members);
        let rf_ptr = host_palloc((n + 1) * size_of::<u32>(), false)?.cast::<u32>();
        opt_slice_mut(rf_ptr, rf.len()).copy_from_slice(&rf);
        rs.run_first = rf_ptr;
        rs.nruns = rf.len().saturating_sub(1) as u32;
        let shrink_n = n.max(1);
        for &(ptr_slot, width) in &cols {
            host_repalloc(&mut *ptr_slot, shrink_n * width)?;
        }
        rs.cap = rs.n;
        rs.rows = sift_pg_base::zero::FromZeros::new_zeroed();
        rs.rows.n = rs.n;
        rs.rows.member = rs.member;
        rs.rows.time = rs.time;
        rs.rows.time_null = rs.time_null;
        rs.rows.dset_filter_meas_p1 = dset_filter_meas_p1;
        for d in 0..nd {
            rs.rows.dim[d] = rs.dim[d];
        }
        for m in 0..nm {
            rs.rows.meas[m] = rs.meas[m];
            rs.rows.meas_null[m] = rs.meas_null[m];
        }
        Ok(())
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_rs_f2b_rowset_copy_cached_part(
    a: &mut CScopeRowSet,
    c: &CSiftSlabCacheEntry,
    slot: i32,
    has_time: bool,
    nrings: u32,
    ndims: u16,
    nmeas: u16,
) -> Result<(), sift_host::SiftError> => {
        let rs = &mut *a;
        let ce = c;
        let n = ce.columns.nrows as usize;
        if n == 0 {
            return Ok(());
        }
        let at = rs.n as usize;
        grow_rowset_inner(rs, ce.columns.nrows, has_time, nrings as usize, usize::from(ndims), usize::from(nmeas))?;
        let copy_typed = |dst: *mut u8, src: *const u8, w: usize| {
            if !dst.is_null() && !src.is_null() {
                opt_slice_mut(dst, (at + n) * w)[at * w..].copy_from_slice(opt_slice(src, n * w));
            }
        };
        copy_typed(rs.member.cast(), ce.columns.member.cast(), size_of::<i64>());
        copy_typed(rs.g.cast(), ce.granule.cast(), size_of::<u32>());
        copy_typed(rs.row.cast(), ce.raw_row.cast(), size_of::<u32>());
        copy_typed(rs.tid.cast(), ce.tid.cast(), size_of::<u64>());
        copy_typed(rs.time.cast(), ce.columns.time.cast(), size_of::<i64>());
        copy_typed(rs.time_null, ce.columns.time_null, 1);
        for q in 1..usize::from(ce.nrings).min(SIFT_SCOPE_TOPK_EXTRA + 1) {
            copy_typed(rs.ring[q - 1].cast(), ce.ring[q - 1].cast(), size_of::<i64>());
            copy_typed(rs.ring_null[q - 1], ce.ring_null[q - 1], 1);
        }
        for d in 0..usize::from(ce.columns.ndims).min(SIFT_SCOPE_DIMS_CAP) {
            copy_typed(rs.dim[d].cast(), ce.columns.dim[d].cast(), size_of::<i64>());
        }
        for m in 0..usize::from(ce.columns.nmeas).min(SIFT_SCOPE_MEAS_CAP as usize) {
            copy_typed(rs.meas[m].cast(), ce.columns.meas[m].cast(), size_of::<i64>());
            copy_typed(rs.meas_null[m], ce.columns.meas_null[m], 1);
        }
        opt_slice_mut(rs.src, at + n)[at..].fill(SIFT_F2S_SRC_PART | (slot as u32));
        rs.n += ce.columns.nrows;
        Ok(())
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_rs_f2b_rowset_to_cache_entry(a: &CScopeRowSet, at: u32, nrings: u8, out: &mut CSiftSlabCacheEntry) => {
        let (rs, off, len) = (a, at as usize, a.n as usize);
        let tail = |p: *mut u8, w: usize| if p.is_null() { p } else { opt_slice_mut(p, len * w)[off * w..].as_mut_ptr() };
        *out = sift_pg_base::zero::FromZeros::new_zeroed();
        let v = &mut *out;
        v.columns.nrows = rs.n - at;
        v.columns.nmeas = rs.shape.nmeas;
        v.columns.ndims = rs.shape.ndims;
        v.nrings = nrings;
        v.columns.has_time = !rs.time.is_null();
        v.columns.member = tail(rs.member.cast(), size_of::<i64>()).cast();
        v.raw_row = tail(rs.row.cast(), size_of::<u32>()).cast();
        v.granule = tail(rs.g.cast(), size_of::<u32>()).cast();
        v.tid = tail(rs.tid.cast(), size_of::<u64>()).cast();
        v.columns.time = tail(rs.time.cast(), size_of::<i64>()).cast();
        v.columns.time_null = tail(rs.time_null, 1);
        for q in 1..usize::from(nrings).min(SIFT_SCOPE_TOPK_EXTRA + 1) {
            v.ring[q - 1] = tail(rs.ring[q - 1].cast(), size_of::<i64>()).cast();
            v.ring_null[q - 1] = tail(rs.ring_null[q - 1], 1);
        }
        for d in 0..usize::from(rs.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
            v.columns.dim[d] = tail(rs.dim[d].cast(), size_of::<i64>()).cast();
        }
        for m in 0..usize::from(rs.shape.nmeas).min(SIFT_SCOPE_MEAS_CAP as usize) {
            v.columns.meas[m] = tail(rs.meas[m].cast(), size_of::<i64>()).cast();
            v.columns.meas_null[m] = tail(rs.meas_null[m], 1);
        }
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_rs_f2b_rowset_append_cached_slab(
    a: &mut CScopeRowSet,
    ce: &CSiftSlabCacheEntry,
    cidx: u32,
    matched: u32,
    span: CSiftScopeSpan,
    p: &crate::scope::store::structs::CScopeParts,
    has_time: bool,
    nrings: u32,
    ndims: u16,
    nmeas: u16,
) -> Result<(), sift_host::SiftError> => {
        let rs = &mut *a;
        grow_rowset_inner(rs, matched, has_time, nrings as usize, usize::from(ndims), usize::from(nmeas))?;
        let sb = SpanBounds { all: span.all, hi_open: span.hi_open, lo: span.lo, hi: span.hi };
        let nr_sc = (nrings as usize).min(SIFT_SCOPE_TOPK_EXTRA + 1);
        let nr_c = usize::from(ce.nrings);
        let nd_sc = usize::from(ndims).min(SIFT_SCOPE_DIMS_CAP);
        let nd_c = usize::from(ce.columns.ndims);
        let nm_sc = usize::from(nmeas).min(SIFT_SCOPE_MEAS_CAP as usize);
        let nm_c = usize::from(ce.columns.nmeas);
        let check_keys = !rs.only_keys.is_null();
        let nrows = ce.columns.nrows as usize;
        let raw_row_s = opt_slice(ce.raw_row, nrows);
        let tid_s = opt_slice(ce.tid, nrows);
        let mem_s = opt_slice(ce.columns.member, nrows);
        let time_s = opt_slice(ce.columns.time, nrows);
        let time_null_s = opt_slice(ce.columns.time_null, nrows);
        for i in 0..nrows {
            if !sb.all && ce.columns.has_time && (time_null_s[i] != 0 || !sb.has(time_s[i], false)) {
                continue;
            }
            let mem = mem_s[i];
            if check_keys && !crate::scope::store::ent_rt::sift_f2s_owns_any(p, mem) {
                continue;
            }
            let k = rs.n as usize;
            col_put(rs.member, k, mem);
            col_put(rs.src, k, SIFT_F2S_SRC_CACHED_SLAB | cidx);
            col_put(rs.g, k, 0);
            col_put(rs.row, k, raw_row_s[i]);
            if !rs.tid.is_null() {
                col_put(rs.tid, k, tid_s[i]);
            }
            col_copy_elem(rs.time, k, ce.columns.time, i);
            col_copy_elem(rs.time_null, k, ce.columns.time_null, i);
            for q in 1..nr_sc.min(nr_c) {
                col_copy_elem(rs.ring[q - 1], k, ce.ring[q - 1], i);
                col_copy_elem(rs.ring_null[q - 1], k, ce.ring_null[q - 1], i);
            }
            for d in 0..nd_sc.min(nd_c) {
                col_copy_elem(rs.dim[d], k, ce.columns.dim[d], i);
            }
            for m in 0..nm_sc.min(nm_c) {
                col_copy_elem(rs.meas[m], k, ce.columns.meas[m], i);
                col_copy_elem(rs.meas_null[m], k, ce.columns.meas_null[m], i);
            }
            rs.n += 1;
        }
        Ok(())
    };
}
pub(crate) fn sift_rs_f2b_slab_entry_alloc(
    val: &mut CSiftSlabCacheEntry,
    cap: u32,
    has_time: bool,
    nrings: u32,
    ndims: u16,
    nbase: u16,
) -> Result<(), sift_host::SiftError> {
    if cap == 0 {
        return Ok(());
    }
    let n = cap as usize;
    let v = &mut *val;
    v.columns.member = host_palloc(n * size_of::<i64>(), false)?.cast();
    v.tid = host_palloc(n * size_of::<u64>(), false)?.cast();
    v.raw_row = host_palloc(n * size_of::<u32>(), false)?.cast();
    if has_time {
        v.columns.time = host_palloc(n * size_of::<i64>(), false)?.cast();
        v.columns.time_null = host_palloc(n, false)?.cast();
    }
    for q in 1..(nrings as usize).min(SIFT_SCOPE_TOPK_EXTRA + 1) {
        v.ring[q - 1] = host_palloc(n * size_of::<i64>(), false)?.cast();
        v.ring_null[q - 1] = host_palloc(n, false)?.cast();
    }
    for d in 0..usize::from(ndims).min(SIFT_SCOPE_DIMS_CAP) {
        v.columns.dim[d] = host_palloc(n * size_of::<i64>(), false)?.cast();
    }
    for m in 0..usize::from(nbase).min(SIFT_SCOPE_MEAS_CAP as usize) {
        v.columns.meas[m] = host_palloc(n * size_of::<i64>(), false)?.cast();
        v.columns.meas_null[m] = host_palloc(n, false)?.cast();
    }
    Ok(())
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_rs_f2b_slab_entry_free(val: &CSiftSlabCacheEntry, nrings: u32, ndims: u16, nbase: u16) => {
        let v = val;
        let maybe_free = |p: *mut c_void| {
            if !p.is_null() {
                host_pfree(p);
            }
        };
        maybe_free(v.columns.member.cast());
        maybe_free(v.tid.cast());
        maybe_free(v.raw_row.cast());
        if !v.columns.time.is_null() {
            host_pfree(v.columns.time);
            host_pfree(v.columns.time_null);
        }
        for q in 1..(nrings as usize).min(SIFT_SCOPE_TOPK_EXTRA + 1) {
            if !v.ring[q - 1].is_null() {
                host_pfree(v.ring[q - 1]);
                host_pfree(v.ring_null[q - 1]);
            }
        }
        for d in 0..usize::from(ndims).min(SIFT_SCOPE_DIMS_CAP) {
            maybe_free(v.columns.dim[d].cast());
        }
        for m in 0..usize::from(nbase).min(SIFT_SCOPE_MEAS_CAP as usize) {
            if !v.columns.meas[m].is_null() {
                host_pfree(v.columns.meas[m]);
                host_pfree(v.columns.meas_null[m]);
            }
        }
    };
}
pub(crate) fn sift_rs_f2b_dv_entry_alloc(
    out: &mut CSiftDvDeltaEntry,
    total: u32,
    retain_selection: bool,
    need: SiftScopeNeedMaskC,
) -> Result<(), sift_host::SiftError> {
    if total == 0 {
        return Ok(());
    }
    let n = total as usize;
    let e = &mut *out;
    if retain_selection {
        e.selected = host_palloc(n * size_of::<u64>(), false)?.cast();
    }
    e.member = host_palloc(n * size_of::<i64>(), false)?.cast();
    if e.has_time {
        e.time = host_palloc(n * size_of::<i64>(), false)?.cast();
        e.time_null = host_palloc(n, false)?.cast();
    }
    for d in 0..usize::from(e.ndims).min(SIFT_SCOPE_DIMS_CAP) {
        if ((need.dim_mask >> d) & 1) != 0 {
            e.dim[d] = host_palloc(n * size_of::<i64>(), false)?.cast();
        }
    }
    let mm = need.meas_mask.to_wire().or(need.map_mask.to_wire());
    for m in 0..usize::from(e.nmeas).min(SIFT_SCOPE_MEAS_CAP as usize) {
        if mm.test(m as u32) {
            e.meas[m] = host_palloc(n * size_of::<i64>(), false)?.cast();
            e.meas_null[m] = host_palloc(n, false)?.cast();
        }
    }
    Ok(())
}
sift_pg_base::from_zeros!(CSiftSlabCacheEntry);
