//! Thin C-ABI FFI adapter for overlay rowset SoA management, slab/DV cache
//! column transfers, and member-route probing (`over.c`, `over_delta.c`, `route.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::delta_plan::SpanBounds;
use sift_f2_scope_store::over_exec::{
    collect_unique_sorted_nonnull_i64, compute_run_first, match_cached_slab_tids,
    permute_column_in_place, probe_members_against_keys, rowset_next_cap, rowset_sort_perm,
    span_meets_entry_bounds,
};
use sift_host::SiftError;

use super::scope_caches::CSiftScopeSpan;
use super::scope_state_ffi::alloc_copy_host;
use super::{host_out, host_palloc, host_pfree};
use crate::c_host::sift_host_realloc;
use crate::f2_storage::cube::{SiftMeasMaskC, SiftScopeNeedMaskC, SiftScopeShapeC};
use crate::f2a_cube_ffi::abi::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP, SiftScopeRowsFullC};
use crate::ffi_guard;
use crate::guard::{err_from_uninit, opt_slice, opt_slice_mut};

const SIFT_F2S_SRC_PART: u32 = 1u32 << 31;
const SIFT_F2S_SRC_CACHED_SLAB: u32 = 1u32 << 30;
const SIFT_SCOPE_TOPK_EXTRA: usize = 3;

/// Exact C ABI layout of `SiftSlabExact` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSlabExact {
    pub path: SiftMeasMaskC,
    pub dim: u32,
    pub pad0: u32,
    pub map: SiftMeasMaskC,
}

/// Exact C ABI layout of `SiftDvDeltaEntry`.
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

/// Exact C ABI layout of `SiftSlabCacheEntry`.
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

/// Exact C ABI layout of `struct SiftF2ScopeRowSet`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2ScopeRowSet {
    pub n: u32,
    pub cap: u32,
    pub member: *mut i64,
    pub time: *mut i64,
    pub time_null: *mut u8,
    pub want_rings: bool,
    pub pad0: [u8; 7],
    pub ring: [*mut i64; SIFT_SCOPE_TOPK_EXTRA],
    pub ring_null: [*mut u8; SIFT_SCOPE_TOPK_EXTRA],
    pub tid: *mut u64,
    pub dim: [*mut i64; SIFT_SCOPE_DIMS_CAP],
    pub meas: [*mut i64; SIFT_SCOPE_MEAS_CAP as usize],
    pub meas_null: [*mut u8; SIFT_SCOPE_MEAS_CAP as usize],
    pub rows: SiftScopeRowsFullC,
    pub nruns: u32,
    pub pad1: u32,
    pub run_first: *mut u32,
    pub nkeys: u32,
    pub pad2: u32,
    pub key_val: *mut i64,
    pub key_off: *mut u32,
    pub key_run: *mut u32,
    pub shape: SiftScopeShapeC,
    pub sc: *const c_void,
    pub need: SiftScopeNeedMaskC,
    pub src: *mut u32,
    pub g: *mut u32,
    pub row: *mut u32,
    pub bufs: *mut *mut c_void,
    pub nbufs: u32,
    pub pad3: u32,
    pub cslabs: *mut c_void,
    pub ncslabs: u32,
    pub cur_slot: i32,
    pub cur_g: u32,
    pub pad4: u32,
    pub only_keys: *mut c_void,
}

unsafe fn host_repalloc(p: *mut c_void, bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: guarded PG `repalloc` inside `SIFT_HOST_TRY`.
    let next = unsafe { sift_host_realloc(p, ptr::null_mut(), bytes.max(1), eb.as_mut_ptr()) };
    if next.is_null() {
        // SAFETY: `sift_host_realloc` initialized the written prefixes of `eb` (or left lengths 0).
        return Err(unsafe { err_from_uninit(SiftStatus::ErrOom, &eb) });
    }
    Ok(next)
}

fn regrow_col<T>(slot: &mut *mut T, cap: usize) -> Result<(), SiftError> {
    let bytes = cap
        .checked_mul(size_of::<T>())
        .ok_or_else(|| SiftError::limit("rowset column size overflow", ""))?;
    let next = if slot.is_null() {
        host_palloc(bytes, false)?
    } else {
        // SAFETY: `*slot` was allocated in the current PG memory context.
        unsafe { host_repalloc((*slot).cast(), bytes)? }
    };
    *slot = next.cast::<T>();
    Ok(())
}

fn grow_rowset_inner(
    a: &mut CSiftF2ScopeRowSet,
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

/// Grows all active columns of `SiftF2ScopeRowSet` to hold at least `a->n + extra` rows.
///
/// # Safety
/// `a` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_rowset_room(
    a: *mut CSiftF2ScopeRowSet,
    extra: u32,
    has_time: bool,
    nrings: u32,
    ndims: u16,
    nmeas: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `a` is a valid mutable pointer to `SiftF2ScopeRowSet`.
        let rs = unsafe { &mut *a };
        grow_rowset_inner(
            rs,
            extra,
            has_time,
            nrings as usize,
            usize::from(ndims),
            usize::from(nmeas),
        )
    })
}

/// Appends one or a batch of decoded granule rows from `r` into `a`.
/// When `rows_arr` is non-null, appends `n` rows (`i = 0..n`, raw row = `rows_arr[i]`);
/// when `rows_arr` is null, appends a single row at source index `single_i` with raw row `single_row`.
///
/// # Safety
/// `a` must have room for all appended rows; `r` and `rows_arr` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_rowset_put_rows(
    a: *mut CSiftF2ScopeRowSet,
    r: *const SiftScopeRowsFullC,
    rows_arr: *const u16,
    n: u32,
    single_i: u32,
    single_row: u32,
    nrings: u32,
    ndims: u16,
    nmeas: u16,
) {
    // SAFETY: caller guarantees `a` has room and `r`/`rows_arr` are valid.
    unsafe {
        let rs = &mut *a;
        let src_r = &*r;
        let count = if rows_arr.is_null() { 1 } else { n as usize };
        let src_tag = SIFT_F2S_SRC_PART | (rs.cur_slot as u32);
        let cur_g = rs.cur_g;
        let nr = (nrings as usize).min(SIFT_SCOPE_TOPK_EXTRA + 1);
        let nd = usize::from(ndims).min(SIFT_SCOPE_DIMS_CAP);
        let nm = usize::from(nmeas).min(SIFT_SCOPE_MEAS_CAP as usize);
        for idx in 0..count {
            let (i, raw_row) = if rows_arr.is_null() {
                (single_i as usize, single_row)
            } else {
                (idx, u32::from(*rows_arr.add(idx)))
            };
            let k = rs.n as usize;
            *rs.member.add(k) = *src_r.member.add(i);
            *rs.src.add(k) = src_tag;
            *rs.g.add(k) = cur_g;
            *rs.row.add(k) = raw_row;
            if !rs.time.is_null() {
                *rs.time.add(k) = *src_r.time.add(i);
                *rs.time_null.add(k) = *src_r.time_null.add(i);
            }
            if rs.want_rings {
                *rs.tid.add(k) = 0;
                for q in 1..nr {
                    if !rs.ring[q - 1].is_null() && !src_r.extra[q - 1].is_null() {
                        *rs.ring[q - 1].add(k) = *src_r.extra[q - 1].add(i);
                        *rs.ring_null[q - 1].add(k) = *src_r.extra_null[q - 1].add(i);
                    }
                }
            }
            super::dv_rt::copy_dims_meas_row(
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

/// Permutes all active columns of `a` by member order, computes `run_first`/`nruns`,
/// shrinks allocations to exact size `n`, and fills `a->rows`.
///
/// # Safety
/// `a` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_rowset_finish_cols(
    a: *mut CSiftF2ScopeRowSet,
    nrings: u32,
    ndims: u16,
    nmeas: u16,
    dset_filter_meas_p1: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `a` is a valid mutable `SiftF2ScopeRowSet` allocated in PG context.
        unsafe {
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
                cols.push(((&mut rs.time_null as *mut *mut u8).cast(), 1));
            }
            for q in 1..nr {
                if !rs.ring[q - 1].is_null() {
                    cols.push((
                        (&mut rs.ring[q - 1] as *mut *mut i64).cast(),
                        size_of::<i64>(),
                    ));
                    cols.push(((&mut rs.ring_null[q - 1] as *mut *mut u8).cast(), 1));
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
                    cols.push(((&mut rs.meas_null[m] as *mut *mut u8).cast(), 1));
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
                let p = host_repalloc((*ptr_slot).cast(), shrink_n * width)?;
                *ptr_slot = p.cast::<u8>();
            }
            rs.cap = rs.n;
            ptr::write_bytes(&mut rs.rows as *mut SiftScopeRowsFullC, 0, 1);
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
        }
    })
}

/// Copies a cached added-part entry `c` into rowset `a` (`sift_f2s_added_part_cached`).
///
/// # Safety
/// `a`, `c`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_rowset_copy_cached_part(
    a: *mut CSiftF2ScopeRowSet,
    c: *const CSiftSlabCacheEntry,
    slot: i32,
    has_time: bool,
    nrings: u32,
    ndims: u16,
    nmeas: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `a` and `c` are valid pointers.
        unsafe {
            let rs = &mut *a;
            let ce = &*c;
            let n = ce.columns.nrows as usize;
            if n == 0 {
                return Ok(());
            }
            let at = rs.n as usize;
            grow_rowset_inner(
                rs,
                ce.columns.nrows,
                has_time,
                nrings as usize,
                usize::from(ndims),
                usize::from(nmeas),
            )?;
            let copy_typed = |dst: *mut u8, src: *const u8, bytes: usize| {
                if !dst.is_null() && !src.is_null() {
                    ptr::copy_nonoverlapping(src, dst, bytes);
                }
            };
            copy_typed(
                rs.member.add(at).cast(),
                ce.columns.member.cast(),
                n * size_of::<i64>(),
            );
            copy_typed(rs.g.add(at).cast(), ce.granule.cast(), n * size_of::<u32>());
            copy_typed(
                rs.row.add(at).cast(),
                ce.raw_row.cast(),
                n * size_of::<u32>(),
            );
            if !rs.tid.is_null() {
                copy_typed(rs.tid.add(at).cast(), ce.tid.cast(), n * size_of::<u64>());
            }
            if !rs.time.is_null() {
                copy_typed(
                    rs.time.add(at).cast(),
                    ce.columns.time.cast(),
                    n * size_of::<i64>(),
                );
                copy_typed(rs.time_null.add(at), ce.columns.time_null, n);
            }
            for q in 1..usize::from(ce.nrings).min(SIFT_SCOPE_TOPK_EXTRA + 1) {
                if !rs.ring[q - 1].is_null() {
                    copy_typed(
                        rs.ring[q - 1].add(at).cast(),
                        ce.ring[q - 1].cast(),
                        n * size_of::<i64>(),
                    );
                    copy_typed(rs.ring_null[q - 1].add(at), ce.ring_null[q - 1], n);
                }
            }
            for d in 0..usize::from(ce.columns.ndims).min(SIFT_SCOPE_DIMS_CAP) {
                if !rs.dim[d].is_null() {
                    copy_typed(
                        rs.dim[d].add(at).cast(),
                        ce.columns.dim[d].cast(),
                        n * size_of::<i64>(),
                    );
                }
            }
            for m in 0..usize::from(ce.columns.nmeas).min(SIFT_SCOPE_MEAS_CAP as usize) {
                if !rs.meas[m].is_null() {
                    copy_typed(
                        rs.meas[m].add(at).cast(),
                        ce.columns.meas[m].cast(),
                        n * size_of::<i64>(),
                    );
                    copy_typed(rs.meas_null[m].add(at), ce.columns.meas_null[m], n);
                }
            }
            let src_val = SIFT_F2S_SRC_PART | (slot as u32);
            for s in opt_slice_mut(rs.src.add(at), n) {
                *s = src_val;
            }
            rs.n += ce.columns.nrows;
            Ok(())
        }
    })
}

/// Builds a `SiftSlabCacheEntry` slice view over `a[at..a->n]` (`sift_f2s_cache_added_part`).
///
/// # Safety
/// `a` and `out` must be valid pointers; `at <= a->n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_rowset_to_cache_entry(
    a: *const CSiftF2ScopeRowSet,
    at: u32,
    nrings: u8,
    out: *mut CSiftSlabCacheEntry,
) {
    // SAFETY: `a` and `out` are valid pointers; all non-null columns cover `a->n`.
    unsafe {
        let rs = &*a;
        let off = at as usize;
        ptr::write_bytes(out, 0, 1);
        let v = &mut *out;
        v.columns.nrows = rs.n - at;
        v.columns.nmeas = rs.shape.nmeas;
        v.columns.ndims = rs.shape.ndims;
        v.nrings = nrings;
        v.columns.has_time = !rs.time.is_null();
        v.columns.member = rs.member.add(off);
        v.raw_row = rs.row.add(off);
        v.granule = rs.g.add(off);
        if !rs.tid.is_null() {
            v.tid = rs.tid.add(off);
        }
        if !rs.time.is_null() {
            v.columns.time = rs.time.add(off);
            v.columns.time_null = rs.time_null.add(off);
        }
        for q in 1..usize::from(nrings).min(SIFT_SCOPE_TOPK_EXTRA + 1) {
            if !rs.ring[q - 1].is_null() {
                v.ring[q - 1] = rs.ring[q - 1].add(off);
            }
            if !rs.ring_null[q - 1].is_null() {
                v.ring_null[q - 1] = rs.ring_null[q - 1].add(off);
            }
        }
        for d in 0..usize::from(rs.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
            if !rs.dim[d].is_null() {
                v.columns.dim[d] = rs.dim[d].add(off);
            }
        }
        for m in 0..usize::from(rs.shape.nmeas).min(SIFT_SCOPE_MEAS_CAP as usize) {
            if !rs.meas[m].is_null() {
                v.columns.meas[m] = rs.meas[m].add(off);
            }
            if !rs.meas_null[m].is_null() {
                v.columns.meas_null[m] = rs.meas_null[m].add(off);
            }
        }
    }
}

pub type SlabOwnsAnyFn = unsafe extern "C" fn(
    arg: *mut c_void,
    member: i64,
    owns_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Appends span- and key-filtered rows from cached slab `c` into rowset `a` (`append_cached_slab`).
///
/// # Safety
/// `a`, `c`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_rowset_append_cached_slab(
    a: *mut CSiftF2ScopeRowSet,
    c: *const CSiftSlabCacheEntry,
    cidx: u32,
    matched: u32,
    span: CSiftScopeSpan,
    owns_cb: Option<SlabOwnsAnyFn>,
    owns_arg: *mut c_void,
    has_time: bool,
    nrings: u32,
    ndims: u16,
    nmeas: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `a` and `c` are valid pointers; `owns_cb` is SIFT_HOST_TRY-guarded.
        unsafe {
            let rs = &mut *a;
            let ce = &*c;
            grow_rowset_inner(
                rs,
                matched,
                has_time,
                nrings as usize,
                usize::from(ndims),
                usize::from(nmeas),
            )?;
            let sb = SpanBounds {
                all: span.all,
                hi_open: span.hi_open,
                lo: span.lo,
                hi: span.hi,
            };
            let nr_sc = (nrings as usize).min(SIFT_SCOPE_TOPK_EXTRA + 1);
            let nr_c = usize::from(ce.nrings);
            let nd_sc = usize::from(ndims).min(SIFT_SCOPE_DIMS_CAP);
            let nd_c = usize::from(ce.columns.ndims);
            let nm_sc = usize::from(nmeas).min(SIFT_SCOPE_MEAS_CAP as usize);
            let nm_c = usize::from(ce.columns.nmeas);
            let check_keys = !rs.only_keys.is_null();
            let mut eb = SiftErrBuf::uninit_header();

            for i in 0..(ce.columns.nrows as usize) {
                if !sb.all && ce.columns.has_time {
                    let tn = *ce.columns.time_null.add(i);
                    let tv = *ce.columns.time.add(i);
                    if tn != 0 || !sb.has(tv, false) {
                        continue;
                    }
                }
                let mem = *ce.columns.member.add(i);
                if check_keys && let Some(cb) = owns_cb {
                    let mut owned = false;
                    let st = cb(owns_arg, mem, &mut owned, eb.as_mut_ptr());
                    if st != SiftStatus::Ok {
                        // SAFETY: `cb` returned a non-Ok status and populated initialized prefixes in `eb`.
                        return Err(err_from_uninit(st, &eb));
                    }
                    if !owned {
                        continue;
                    }
                }
                let k = rs.n as usize;
                *rs.member.add(k) = mem;
                *rs.src.add(k) = SIFT_F2S_SRC_CACHED_SLAB | cidx;
                *rs.g.add(k) = 0;
                *rs.row.add(k) = *ce.raw_row.add(i);
                if !rs.tid.is_null() {
                    *rs.tid.add(k) = *ce.tid.add(i);
                }
                if !rs.time.is_null() && !ce.columns.time.is_null() {
                    *rs.time.add(k) = *ce.columns.time.add(i);
                    *rs.time_null.add(k) = *ce.columns.time_null.add(i);
                }
                for q in 1..nr_sc {
                    if !rs.ring[q - 1].is_null() && q < nr_c && !ce.ring[q - 1].is_null() {
                        *rs.ring[q - 1].add(k) = *ce.ring[q - 1].add(i);
                        *rs.ring_null[q - 1].add(k) = *ce.ring_null[q - 1].add(i);
                    }
                }
                for d in 0..nd_sc {
                    if !rs.dim[d].is_null() && d < nd_c && !ce.columns.dim[d].is_null() {
                        *rs.dim[d].add(k) = *ce.columns.dim[d].add(i);
                    }
                }
                for m in 0..nm_sc {
                    if !rs.meas[m].is_null() && m < nm_c && !ce.columns.meas[m].is_null() {
                        *rs.meas[m].add(k) = *ce.columns.meas[m].add(i);
                        *rs.meas_null[m].add(k) = *ce.columns.meas_null[m].add(i);
                    }
                }
                rs.n += 1;
            }
            Ok(())
        }
    })
}

/// Allocates all columnar buffers for `SiftSlabCacheEntry` (`cache_slab_entry`).
///
/// # Safety
/// `val` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_slab_entry_alloc(
    val: *mut CSiftSlabCacheEntry,
    cap: u32,
    has_time: bool,
    nrings: u32,
    ndims: u16,
    nbase: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if cap == 0 {
            return Ok(());
        }
        let n = cap as usize;
        // SAFETY: `val` is a valid mutable `SiftSlabCacheEntry`.
        let v = unsafe { &mut *val };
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
    })
}

/// Frees all columnar buffers allocated by `sift_rs_f2b_slab_entry_alloc`.
///
/// # Safety
/// `val` must point to a valid `SiftSlabCacheEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_slab_entry_free(
    val: *mut CSiftSlabCacheEntry,
    nrings: u32,
    ndims: u16,
    nbase: u16,
) {
    // SAFETY: frees PG-allocated buffers owned by `val`.
    unsafe {
        let v = &*val;
        let maybe_free = |p: *mut c_void| {
            if !p.is_null() {
                host_pfree(p);
            }
        };
        maybe_free(v.columns.member.cast());
        maybe_free(v.tid.cast());
        maybe_free(v.raw_row.cast());
        if !v.columns.time.is_null() {
            host_pfree(v.columns.time.cast());
            host_pfree(v.columns.time_null.cast());
        }
        for q in 1..(nrings as usize).min(SIFT_SCOPE_TOPK_EXTRA + 1) {
            if !v.ring[q - 1].is_null() {
                host_pfree(v.ring[q - 1].cast());
                host_pfree(v.ring_null[q - 1].cast());
            }
        }
        for d in 0..usize::from(ndims).min(SIFT_SCOPE_DIMS_CAP) {
            maybe_free(v.columns.dim[d].cast());
        }
        for m in 0..usize::from(nbase).min(SIFT_SCOPE_MEAS_CAP as usize) {
            if !v.columns.meas[m].is_null() {
                host_pfree(v.columns.meas[m].cast());
                host_pfree(v.columns.meas_null[m].cast());
            }
        }
    }
}

/// Allocates columnar buffers for `SiftDvDeltaEntry` (`build_part_dv_entry`).
///
/// # Safety
/// `out` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_dv_entry_alloc(
    out: *mut CSiftDvDeltaEntry,
    total: u32,
    retain_selection: bool,
    need: SiftScopeNeedMaskC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if total == 0 {
            return Ok(());
        }
        let n = total as usize;
        // SAFETY: `out` is a valid mutable `SiftDvDeltaEntry`.
        let e = unsafe { &mut *out };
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
    })
}

/// Matches wanted TIDs against `rb_tids`, writing matched row indices into `at_out`.
/// Returns `true` if all TIDs matched, or `false` with `*missing_tid_out` set.
///
/// # Safety
/// All non-null pointers must be valid for their declared lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_match_slab_tids(
    want_tids: *const u64,
    nwant: u32,
    rb_tids: *const u64,
    nrb: u32,
    at_out: *mut u32,
    missing_tid_out: *mut u64,
) -> bool {
    // SAFETY: caller provides valid slices.
    let (want, rb, out) = unsafe {
        (
            opt_slice(want_tids, nwant as usize),
            opt_slice(rb_tids, nrb as usize),
            opt_slice_mut(at_out, nwant as usize),
        )
    };
    match match_cached_slab_tids(want, rb) {
        Ok(indices) => {
            out.copy_from_slice(&indices);
            true
        }
        Err(missing) => {
            if !missing_tid_out.is_null() {
                // SAFETY: `missing_tid_out` is non-null and writable.
                unsafe { *missing_tid_out = missing };
            }
            false
        }
    }
}

/// Checks whether a manifest partition entry's time bounds overlap `span` (`entry_meets_span`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_f2b_entry_meets_span(
    span: CSiftScopeSpan,
    time_leaf: i32,
    time_unit: i64,
    time_col0: i16,
    time_col1: i16,
    entry_flags: u32,
    has_time0_flag: u32,
    has_time1_flag: u32,
    dirty_time0_flag: u32,
    dirty_time1_flag: u32,
    time_min0: i64,
    time_max0: i64,
    time_min1: i64,
    time_max1: i64,
    has_col_delta: bool,
    cd_flags: u32,
) -> bool {
    let sb = SpanBounds {
        all: span.all,
        hi_open: span.hi_open,
        lo: span.lo,
        hi: span.hi,
    };
    span_meets_entry_bounds(
        sb,
        time_leaf,
        time_unit,
        [time_col0, time_col1],
        entry_flags,
        [has_time0_flag, has_time1_flag],
        [dirty_time0_flag, dirty_time1_flag],
        [time_min0, time_min1],
        [time_max0, time_max1],
        has_col_delta,
        cd_flags,
    )
}

pub type RouteEditedOwnsFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    member: i64,
    skeys: *const i64,
    nkeys: u32,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type RouteCkptLookupFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    member: i64,
    buf: *mut i64,
    cap: u32,
    got_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Executes the inner member-probing loop of `probe_members_with_meta` (`route.c`) in safe Rust.
///
/// # Safety
/// All non-null pointers must be valid for their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_route_probe_members(
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    members: *const i64,
    nmembers: u32,
    cb_ctx: *mut c_void,
    edited_cb: RouteEditedOwnsFn,
    ckpt_cb: RouteCkptLookupFn,
    keep_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid input and output slices.
        let (ks, ch, ms, keep) = unsafe {
            (
                opt_slice(keys, nkeys as usize),
                opt_slice(changed, nchanged as usize),
                opt_slice(members, nmembers as usize),
                opt_slice_mut(keep_out, nmembers as usize),
            )
        };
        let mut cbuf: Vec<i64> = vec![0i64; 64];
        let res = probe_members_against_keys::<SiftError, _, _>(
            ks,
            ch,
            ms,
            |mem, skeys| {
                let n = skeys.len() as u32;
                host_out(|hit, eb| {
                    // SAFETY: invokes SIFT_HOST_TRY-guarded C callback.
                    unsafe { edited_cb(cb_ctx, mem, skeys.as_ptr(), n, hit, eb) }
                })
            },
            |mem, skeys| {
                let lookup = |buf: &mut [i64]| {
                    let (ptr, cap) = (buf.as_mut_ptr(), buf.len() as u32);
                    host_out(|got: &mut u32, eb| {
                        // SAFETY: invokes SIFT_HOST_TRY-guarded C callback.
                        unsafe { ckpt_cb(cb_ctx, mem, ptr, cap, got, eb) }
                    })
                };
                let mut got = lookup(&mut cbuf)? as usize;
                if got > cbuf.len() {
                    cbuf.resize(got, 0);
                    got = lookup(&mut cbuf)? as usize;
                }
                Ok(cbuf[..got]
                    .iter()
                    .any(|&ck| skeys.binary_search(&ck).is_ok()))
            },
        )?;
        keep.copy_from_slice(&res);
        Ok(())
    })
}

/// Filters non-null IN-list values, sorts and deduplicates them, and allocates
/// the result in the current PG memory context (`member_list_router` in `route.c`).
///
/// # Safety
/// `vals` and `nulls` cover `n` entries; `out_ptr`, `out_n`, and `err` are valid.
pub(crate) unsafe fn sift_rs_f2b_route_collect_members(
    vals: *const i64,
    nulls: *const bool,
    n: u32,
    out_ptr: *mut *mut i64,
    out_n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid input slices.
        let (vs, nls) = unsafe { (opt_slice(vals, n as usize), opt_slice(nulls, n as usize)) };
        let uniq = collect_unique_sorted_nonnull_i64(vs, nls);
        let ptr = alloc_copy_host(&uniq)?;
        // SAFETY: `out_ptr` and `out_n` are writable.
        unsafe {
            *out_ptr = ptr;
            *out_n = uniq.len() as u32;
        }
        Ok(())
    })
}
