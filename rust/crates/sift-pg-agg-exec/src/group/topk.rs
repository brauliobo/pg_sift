//! Live C-ABI replacement for `src/agg/group/topk.c` (449 LOC).
//!
//! Bounded binary max-heap of top-K groups with exact tie retention and
//! `work_mem`-bounded fallback to PostgreSQL `Tuplesortstate`.

use crate::abi::spec::SIFT_AGG_MAX_TOPK_ITEMS;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::abi::pg_leaves::{c_try, check_interrupts};
use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::abi::vec::{allocate, resize};
use crate::c_host::sift_host_free;
use sift_host::SiftError;

/// C-ABI mirror of `SiftAggTopKItem` (size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggTopKItem {
    pub pos: i32,
    pub sortop: u32,
    pub collid: u32,
    pub nulls_first: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct TopRow {
    values: *mut u64,
    isnull: *mut bool,
    vbuf: *mut u8,
    vcap: u32,
}

/// Opaque PG-context-allocated `SiftGTopK`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftGTopK {
    cx: *mut HostMemCtx,
    k: u32,
    n: u32,
    at: u32,
    nitems: i32,
    natts: i32,
    items: [CSiftAggTopKItem; SIFT_AGG_MAX_TOPK_ITEMS],
    ssup: *mut c_void,
    desc: *mut c_void,
    rows: *mut TopRow,
    vbytes: usize,
    sort: *mut c_void,
    ties: bool,
    tie: *mut TopRow,
    ntie: u32,
    tiecap: u32,
    bar: TopRow,
    in_slot: *mut c_void,
    out_slot: *mut c_void,
    sorted: u64,
}

type TopKValueFn = unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64;
type TopKCompareFn = unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;

use crate::leaf::{
    sift_r3_gtopk_call_compare, sift_r3_gtopk_call_value_cmp, sift_r3_gtopk_cmp_item,
    sift_r3_gtopk_init_pg, sift_r3_gtopk_pack_row, sift_r3_gtopk_row_bytes,
    sift_r3_gtopk_sort_begin, sift_r3_gtopk_sort_end, sift_r3_gtopk_sort_next,
    sift_r3_gtopk_sort_put, sift_r3_gtopk_ssup_at, sift_r3_gtopk_work_budget,
};

#[inline]
const fn slot_cap(total: u64) -> u32 {
    let p2 = if total <= 64 {
        64u64
    } else {
        total.next_power_of_two()
    };
    let max_a = PG_MAX_ALLOC_SIZE as u64;
    if p2 > max_a { max_a as u32 } else { p2 as u32 }
}

/// Estimated per-row bytes held in `SiftGTopK`.
pub fn sift_gtopk_row_bytes(ncols: i32, copied: usize) -> usize {
    size_of::<TopRow>()
        + (ncols as usize) * (size_of::<u64>() + size_of::<bool>())
        + if copied > 0 {
            slot_cap(copied as u64) as usize
        } else {
            0
        }
}

#[inline]
fn tie_bytes(t: &CSiftGTopK) -> usize {
    sift_gtopk_row_bytes(t.natts, 0)
}

#[inline]
fn worst_row(t: &CSiftGTopK) -> Option<&TopRow> {
    if !t.sort.is_null() {
        if !t.bar.values.is_null() {
            Some(&t.bar)
        } else {
            None
        }
    } else if t.n == t.k {
        // SAFETY: `t.n == t.k > 0`, so `t.rows[0]` is valid.
        Some(unsafe { &*t.rows })
    } else {
        None
    }
}

unsafe fn rows_cmp(t: &CSiftGTopK, a: &TopRow, b: &TopRow) -> Result<i32, SiftError> {
    for i in 0..t.nitems {
        let c = t.items[i as usize].pos as usize;
        let r = unsafe {
            sift_r3_gtopk_cmp_item(
                t.ssup,
                i,
                *a.values.add(c),
                *a.isnull.add(c),
                *b.values.add(c),
                *b.isnull.add(c),
            )?
        };
        if r != 0 {
            return Ok(r);
        }
    }
    Ok(0)
}

pub unsafe fn grow_pg_array<T>(
    cx: *mut HostMemCtx,
    ptr: &mut *mut T,
    cap: &mut u32,
    new_cap: u32,
) -> Result<(), SiftError> {
    let bytes = (new_cap as usize) * size_of::<T>();
    // SAFETY: allocates or reallocates typed array in `cx`.
    let p = unsafe {
        if ptr.is_null() {
            allocate(cx, bytes, 8, false)?
        } else {
            resize((*ptr).cast(), bytes)?
        }
    };
    *ptr = p.cast();
    *cap = new_cap;
    Ok(())
}

unsafe fn heap_cmp_gt(t: &mut CSiftGTopK, a: &TopRow, b: &TopRow) -> Result<bool, SiftError> {
    // SAFETY: caller guarantees `t`, `a`, `b` are valid.
    unsafe { rows_cmp(t, a, b) }.map(|c| c > 0)
}

unsafe fn sift_with_hole(
    t: &mut CSiftGTopK,
    mut idx: usize,
    mut step: impl FnMut(&mut CSiftGTopK, usize, &TopRow) -> Result<Option<usize>, SiftError>,
) -> Result<(), SiftError> {
    // SAFETY: `idx < t.n`; always writes `item` back into the current hole before returning.
    unsafe {
        let item = *t.rows.add(idx);
        let result = loop {
            match step(t, idx, &item) {
                Ok(Some(next)) => {
                    *t.rows.add(idx) = *t.rows.add(next);
                    idx = next;
                }
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        *t.rows.add(idx) = item;
        result
    }
}

unsafe fn sift_up(t: &mut CSiftGTopK, idx: usize) -> Result<(), SiftError> {
    // SAFETY: maintains max-heap where worst row is at index 0.
    unsafe {
        sift_with_hole(t, idx, |t, cur, item| {
            if cur == 0 {
                return Ok(None);
            }
            let parent = (cur - 1) >> 1;
            let p = *t.rows.add(parent);
            Ok(heap_cmp_gt(t, item, &p)?.then_some(parent))
        })
    }
}

unsafe fn sift_down(t: &mut CSiftGTopK, idx: usize, n: usize) -> Result<(), SiftError> {
    // SAFETY: restores max-heap property over `t.rows[0..n]`.
    unsafe {
        sift_with_hole(t, idx, |t, cur, item| {
            let left = (cur << 1) + 1;
            if left >= n {
                return Ok(None);
            }
            let right = left + 1;
            let mut best = left;
            if right < n {
                let (lv, rv) = (*t.rows.add(left), *t.rows.add(right));
                if heap_cmp_gt(t, &rv, &lv)? {
                    best = right;
                }
            }
            let bv = *t.rows.add(best);
            Ok(heap_cmp_gt(t, &bv, item)?.then_some(best))
        })
    }
}

unsafe fn fill_row(
    t: &mut CSiftGTopK,
    r: &mut TopRow,
    values: *const u64,
    isnull: *const bool,
    total: u64,
) -> Result<(), SiftError> {
    let ncols = t.natts as usize;
    // SAFETY: allocates/grows `r` buffers in `t.cx` and packs by-ref datums.
    unsafe {
        if r.values.is_null() {
            let v = allocate(t.cx, ncols * size_of::<u64>(), 8, false)?;
            let n = allocate(t.cx, ncols * size_of::<bool>(), 1, false)?;
            r.values = v.cast();
            r.isnull = n.cast();
        }
        if total > u64::from(r.vcap) {
            let cap = slot_cap(total);
            t.vbytes += (cap - r.vcap) as usize;
            let nb = if r.vbuf.is_null() {
                allocate(t.cx, cap as usize, 8, false)?
            } else {
                resize(r.vbuf.cast(), cap as usize)?
            };
            r.vbuf = nb.cast();
            r.vcap = cap;
        }
        sift_r3_gtopk_pack_row(t.desc, values, isnull, r.values, r.isnull, r.vbuf)
    }
}

unsafe fn row_free(t: &mut CSiftGTopK, r: &TopRow) {
    t.vbytes = t.vbytes.saturating_sub(r.vcap as usize);
    // SAFETY: frees PG allocations owned by `r`.
    unsafe {
        if !r.vbuf.is_null() {
            sift_host_free(r.vbuf.cast());
        }
        sift_host_free(r.values.cast());
        sift_host_free(r.isnull.cast());
    }
}

unsafe fn ties_clear(t: &mut CSiftGTopK) {
    let ntie = t.ntie as usize;
    // SAFETY: frees every held tie row.
    unsafe {
        for &r in sift_pg_base::guard::opt_slice(t.tie, ntie) {
            row_free(t, &r);
        }
    }
    t.vbytes = t.vbytes.saturating_sub(ntie * tie_bytes(t));
    t.ntie = 0;
}

unsafe fn tie_add(t: &mut CSiftGTopK, r: TopRow) -> Result<(), SiftError> {
    // SAFETY: grows `t.tie` array and appends `r`.
    unsafe {
        if t.ntie == t.tiecap {
            let max_cap = (PG_MAX_ALLOC_SIZE / size_of::<TopRow>()) as u32;
            let ncap = (t.tiecap * 2).max(64).min(max_cap);
            grow_pg_array(t.cx, &mut t.tie, &mut t.tiecap, ncap)?;
        }
        *t.tie.add(t.ntie as usize) = r;
        t.ntie += 1;
        t.vbytes += tie_bytes(t);
    }
    Ok(())
}

unsafe fn ties_put(
    t: &mut CSiftGTopK,
    values: *const u64,
    isnull: *const bool,
    total: u64,
) -> Result<(), SiftError> {
    let mut fresh = TopRow::default();
    // SAFETY: `t.n == t.k > 0`.
    let old = unsafe { *t.rows };
    // SAFETY: packs incoming row into `fresh`.
    unsafe { fill_row(t, &mut fresh, values, isnull, total) }?;
    // SAFETY: compares `fresh` with current worst `old`.
    match unsafe { rows_cmp(t, &fresh, &old) } {
        Ok(0) => {
            // SAFETY: appends tie row.
            return unsafe { tie_add(t, fresh) };
        }
        Ok(_) => {}
        Err(st) => {
            // SAFETY: frees temporary row on error.
            unsafe { row_free(t, &fresh) };
            return Err(st);
        }
    }
    // SAFETY: replaces worst and sifts down.
    unsafe { *t.rows = fresh };
    let n = t.n as usize;
    // SAFETY: sifts down root.
    unsafe { sift_down(t, 0, n) }?;
    // SAFETY: `t.n == t.k > 0`, so `t.rows[0]` is valid.
    let new_worst = unsafe { *t.rows };
    // SAFETY: compares displaced `old` with `new_worst`.
    match unsafe { rows_cmp(t, &old, &new_worst) } {
        Ok(0) => {
            // SAFETY: retains `old` as tie.
            unsafe { tie_add(t, old) }
        }
        Ok(_) => {
            // SAFETY: clears obsolete ties and frees `old`.
            unsafe {
                ties_clear(t);
                row_free(t, &old);
            }
            Ok(())
        }
        Err(st) => Err(st),
    }
}

unsafe fn spill(t: &mut CSiftGTopK) -> Result<(), SiftError> {
    // SAFETY: spills heap + ties into bounded PG `Tuplesortstate`.
    unsafe {
        (t.sort, t.in_slot, t.out_slot) =
            sift_r3_gtopk_sort_begin(t.cx, t.desc, t.nitems, t.items.as_ptr(), t.k, t.ties)?;
        let put_to_sort = |t: &mut CSiftGTopK, r: TopRow| -> Result<(), SiftError> {
            check_interrupts()?;
            sift_r3_gtopk_sort_put(t.sort, t.in_slot, t.natts, r.values, r.isnull)?;
            t.sorted += 1;
            Ok(())
        };
        for i in 0..(t.ntie as usize) {
            put_to_sort(t, *t.tie.add(i))?;
        }
        ties_clear(t);
        for (i, &r) in sift_pg_base::guard::opt_slice(t.rows, t.n as usize)
            .iter()
            .enumerate()
        {
            put_to_sort(t, r)?;
            if i == 0 && t.n == t.k {
                t.bar = r;
            } else {
                row_free(t, &r);
            }
        }
        sift_host_free(t.rows.cast());
        t.rows = ptr::null_mut();
        t.n = 0;
        t.vbytes = 0;
    }
    Ok(())
}

/// Rust entrypoint for `sift_gtopk_new`.
///
/// # Safety
/// `desc`, `items` must be valid pointers.
pub unsafe fn sift_rs_gtopk_new(
    cx: *mut HostMemCtx,
    k: u32,
    desc: *mut c_void,
    nitems: i32,
    items: *const CSiftAggTopKItem,
    ties: bool,
) -> Result<*mut CSiftGTopK, SiftError> {
    if k == 0 {
        return Err(SiftError::invariant(
            "a heap of the best groups keeps no group",
        ));
    }
    // SAFETY: allocates and initializes `CSiftGTopK` in `cx`.
    unsafe {
        let t_ptr = allocate(cx, size_of::<CSiftGTopK>(), 8, true)?.cast::<CSiftGTopK>();
        let t = &mut *t_ptr;
        t.cx = cx;
        t.k = k;
        t.ties = ties;
        t.desc = desc;
        t.nitems = nitems;
        ptr::copy_nonoverlapping(items, t.items.as_mut_ptr(), nitems as usize);
        (t.natts, t.ssup) = sift_r3_gtopk_init_pg(cx, desc, nitems, items)?;
        let init_cap = (k.min(1024) as usize) * size_of::<TopRow>();
        let rows = allocate(cx, init_cap, 8, false)?;
        t.rows = rows.cast();
        Ok(t_ptr)
    }
}

pub(crate) unsafe fn wants_candidate(
    t: &CSiftGTopK,
    mut value: impl FnMut(usize) -> Result<(u64, bool), SiftError>,
) -> Result<bool, SiftError> {
    let Some(worst) = worst_row(t) else {
        return Ok(true);
    };
    for i in 0..t.nitems {
        let pos = t.items[i as usize].pos as usize;
        let (v, null) = value(pos)?;
        // SAFETY: The heap stores a full tuple for its worst row.
        let cmp = unsafe {
            sift_r3_gtopk_cmp_item(
                t.ssup,
                i,
                v,
                null,
                *worst.values.add(pos),
                *worst.isnull.add(pos),
            )?
        };
        if cmp != 0 {
            return Ok(cmp < 0);
        }
    }
    Ok(t.ties)
}

unsafe fn gtopk_wants_with(
    t_ptr: *mut CSiftGTopK,
    wants_out: *mut bool,
    mut cmp_col: impl FnMut(i32, u64, bool, *mut c_void, *mut i32) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: `t_ptr` and `wants_out` are valid.
    let t = unsafe { &*t_ptr };
    let Some(worst) = worst_row(t) else {
        // SAFETY: `wants_out` is valid.
        unsafe { *wants_out = true };
        return SiftStatus::Ok;
    };
    for i in 0..t.nitems {
        let c = t.items[i as usize].pos as usize;
        let mut cmp = 0i32;
        // SAFETY: `worst` arrays cover `c`, and `t.ssup` covers `i`.
        crate::try_status!(unsafe {
            let ord = sift_r3_gtopk_ssup_at(t.ssup, i);
            cmp_col(i, *worst.values.add(c), *worst.isnull.add(c), ord, &mut cmp)
        });
        if cmp != 0 {
            // SAFETY: `wants_out` is valid.
            unsafe { *wants_out = cmp < 0 };
            return SiftStatus::Ok;
        }
    }
    // SAFETY: `wants_out` is valid.
    unsafe { *wants_out = t.ties };
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_gtopk_wants_compare`.
///
/// # Safety
/// `t_ptr`, `wants_out`, `err` must be valid pointers.
pub unsafe fn sift_rs_gtopk_wants_compare(
    t_ptr: *mut CSiftGTopK,
    compare: TopKCompareFn,
    ctx: *mut c_void,
    wants_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls `compare` through `SIFT_HOST_TRY`.
    unsafe {
        gtopk_wants_with(t_ptr, wants_out, |i, val, isnull, ord, cmp| {
            sift_r3_gtopk_call_compare(compare, ctx, i, val, isnull, ord, cmp, err)
        })
    }
}

/// Rust entrypoint for `sift_gtopk_wants`.
///
/// # Safety
/// `t_ptr`, `wants_out`, `err` must be valid pointers.
pub unsafe fn sift_rs_gtopk_wants(
    t_ptr: *mut CSiftGTopK,
    value: TopKValueFn,
    ctx: *mut c_void,
    wants_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: evaluates `value` + `ApplySortComparator` through `SIFT_HOST_TRY`.
    unsafe {
        gtopk_wants_with(t_ptr, wants_out, |i, val, isnull, ord, cmp| {
            sift_r3_gtopk_call_value_cmp(value, ctx, i, val, isnull, ord, cmp, err)
        })
    }
}

/// Rust entrypoint for `sift_gtopk_put`.
///
/// # Safety
/// `t_ptr`, `values`, `isnull`, `err` must be valid pointers.
pub unsafe fn sift_rs_gtopk_put(
    t_ptr: *mut CSiftGTopK,
    values: *const u64,
    isnull: *const bool,
) -> Result<(), SiftError> {
    // SAFETY: computes packed size, spills if over budget, else inserts/replaces in heap.
    unsafe {
        let t = &mut *t_ptr;
        let total = sift_r3_gtopk_row_bytes(t.desc, values, isnull)?;
        let vcap = if t.sort.is_null() && t.n == t.k && !t.ties {
            (*t.rows).vcap
        } else {
            0
        };
        let new_row = t.n < t.k || t.ties;
        let extra = if total > u64::from(vcap) {
            u64::from(slot_cap(total) - vcap)
        } else {
            0
        } + if new_row { tie_bytes(t) as u64 } else { 0 };
        let max_rows = (PG_MAX_ALLOC_SIZE / size_of::<TopRow>()) as u32;
        if t.sort.is_null()
            && ((t.vbytes as u64) + u64::from(t.n) * (tie_bytes(t) as u64) + extra
                > sift_r3_gtopk_work_budget()
                || t.n >= max_rows
                || t.ntie >= max_rows)
        {
            spill(t)?;
        }
        if !t.sort.is_null() {
            let st = sift_r3_gtopk_sort_put(t.sort, t.in_slot, t.natts, values, isnull);
            if st.is_ok() {
                t.sorted += 1;
            }
            return st;
        }
        if t.n < t.k {
            if t.n >= t.k.min(1024) && (t.n & (t.n - 1)) == 0 {
                let ncap = t.k.min(t.n * 2).min(max_rows) as usize;
                let nr = resize(t.rows.cast(), ncap * size_of::<TopRow>())?;
                t.rows = nr.cast();
            }
            let idx = t.n as usize;
            let mut row = TopRow::default();
            fill_row(t, &mut row, values, isnull, total)?;
            *t.rows.add(idx) = row;
            t.n += 1;
            return sift_up(t, idx);
        }
        if t.ties {
            return ties_put(t, values, isnull, total);
        }
        let mut root = *t.rows;
        fill_row(t, &mut root, values, isnull, total)?;
        *t.rows = root;
        let n = t.n as usize;
        sift_down(t, 0, n)
    }
}

/// Rust entrypoint for `sift_gtopk_finish`.
///
/// # Safety
/// `t_ptr` must be valid pointers.
pub unsafe fn sift_rs_gtopk_finish(t_ptr: *mut CSiftGTopK) -> Result<(), SiftError> {
    // SAFETY: performs sort or in-place heapsort over `t.rows[0..t.n]`.
    unsafe {
        let t = &mut *t_ptr;
        if !t.sort.is_null() {
            return c_try(|| crate::shared::externs::tuplesort_performsort(t.sort));
        }
        let mut n = t.n as usize;
        while n > 1 {
            check_interrupts()?;
            ptr::swap(t.rows, t.rows.add(n - 1));
            sift_down(t, 0, n - 1)?;
            n -= 1;
        }
    }
    Ok(())
}

/// Returns the sort column `item` of the worst held row, or `false` if not full.
///
/// # Safety
/// `t_ptr`, `value`, `isnull` must be valid pointers.
pub unsafe extern "C" fn sift_gtopk_worst(
    t_ptr: *const CSiftGTopK,
    item: i32,
    value: *mut u64,
    isnull: *mut bool,
) -> bool {
    // SAFETY: `t_ptr`, `value`, `isnull` are valid.
    unsafe {
        let t = &*t_ptr;
        let Some(worst) = worst_row(t) else {
            return false;
        };
        let pos = t.items[item as usize].pos as usize;
        *value = *worst.values.add(pos);
        *isnull = *worst.isnull.add(pos);
        true
    }
}

/// Returns the number of groups held by `SiftGTopK`.
///
/// # Safety
/// `t_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gtopk_count(t_ptr: *const CSiftGTopK) -> u32 {
    // SAFETY: `t_ptr` is valid.
    let t = unsafe { &*t_ptr };
    if !t.sort.is_null() {
        let cap = if t.ties {
            u64::from(u32::MAX)
        } else {
            u64::from(t.k)
        };
        t.sorted.min(cap) as u32
    } else {
        t.n + t.ntie
    }
}

/// Rust entrypoint for `sift_gtopk_next`.
///
/// # Safety
/// `t_ptr`, `values_out`, `isnull_out`, `got_out`, `err` must be valid pointers.
pub unsafe fn sift_rs_gtopk_next(
    t_ptr: *mut CSiftGTopK,
) -> Result<Option<(*const u64, *const bool)>, SiftError> {
    // SAFETY: yields next best group from heap+ties or tuplesort.
    unsafe {
        let t = &mut *t_ptr;
        if t.at >= sift_gtopk_count(t_ptr) {
            return Ok(None);
        }
        t.at += 1;
        if t.sort.is_null() {
            let r = if t.at <= t.n {
                &*t.rows.add((t.at - 1) as usize)
            } else {
                &*t.tie.add((t.at - 1 - t.n) as usize)
            };
            return Ok(Some((r.values, r.isnull)));
        }
        let (vals, nulls) = sift_r3_gtopk_sort_next(t.sort, t.out_slot)?;
        if t.ties && t.at == t.k {
            let total = sift_r3_gtopk_row_bytes(t.desc, vals, nulls)?;
            let mut bar = t.bar;
            fill_row(t, &mut bar, vals, nulls, total)?;
            t.bar = bar;
        } else if t.ties && t.at > t.k {
            let probe = TopRow {
                values: vals.cast_mut(),
                isnull: nulls.cast_mut(),
                vbuf: ptr::null_mut(),
                vcap: 0,
            };
            let bar = t.bar;
            if rows_cmp(t, &probe, &bar)? > 0 {
                t.sorted = u64::from(t.at - 1);
                return Ok(None);
            }
        }
        Ok(Some((vals, nulls)))
    }
}

/// Closes any spilled tuplesort owned by `SiftGTopK`.
///
/// # Safety
/// `t_ptr` must be valid.
pub unsafe extern "C" fn sift_gtopk_end(t_ptr: *mut CSiftGTopK) {
    // SAFETY: releases PG tuplesort and tuple slots if present.
    unsafe {
        let t = &mut *t_ptr;
        if t.sort.is_null() {
            return;
        }
        sift_r3_gtopk_sort_end(t.sort, t.in_slot, t.out_slot);
        t.sort = ptr::null_mut();
    }
}
