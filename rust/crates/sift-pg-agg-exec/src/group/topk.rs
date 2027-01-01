use crate::abi::pg_leaves::{c_try, check_interrupts};
use crate::abi::spec::SIFT_AGG_MAX_TOPK_ITEMS;
use crate::abi::vec::{PG_MAX_ALLOC_SIZE, allocate, resize};
use crate::c::sift_host_free;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::heap::{try_sift_down, try_sift_up};
use sift_host::SiftError;
pub use sift_pg_base::abi::agg_types::CSiftAggTopKItem;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct TopRow {
    pub(crate) values: *mut u64,
    pub(crate) isnull: *mut bool,
    pub(crate) vbuf: *mut u8,
    vcap: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftGTopK {
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) k: u32,
    n: u32,
    at: u32,
    pub(crate) nitems: i32,
    pub(crate) natts: i32,
    pub(crate) items: [CSiftAggTopKItem; SIFT_AGG_MAX_TOPK_ITEMS],
    pub(crate) ssup: *mut sift_pg_sys::pg::SortSupportData,
    pub(crate) desc: *mut sift_abi::PgTupleDesc,
    rows: *mut TopRow,
    vbytes: usize,
    pub(crate) sort: *mut sift_pg_base::sys::pg::Tuplesortstate,
    pub(crate) ties: bool,
    tie: *mut TopRow,
    ntie: u32,
    tiecap: u32,
    bar: TopRow,
    pub(crate) in_slot: *mut sift_abi::HostSlot,
    pub(crate) out_slot: *mut sift_abi::HostSlot,
    sorted: u64,
}
type TopKValueFn = unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64;
type TopKCompareFn = unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;
use crate::leaf::{
    gtopk_row, sift_r3_gtopk_cmp_item, sift_r3_gtopk_init_pg, sift_r3_gtopk_sort_begin, sift_r3_gtopk_sort_end,
    sift_r3_gtopk_sort_next, sift_r3_gtopk_sort_put, sift_r3_gtopk_work_budget,
};
#[inline]
const fn slot_cap(total: u64) -> u32 {
    let p2 = if total <= 64 { 64u64 } else { total.next_power_of_two() };
    let max_a = PG_MAX_ALLOC_SIZE as u64;
    if p2 > max_a { max_a as u32 } else { p2 as u32 }
}
pub fn sift_gtopk_row_bytes(ncols: i32, copied: usize) -> usize {
    size_of::<TopRow>()
        + (ncols as usize) * (size_of::<u64>() + size_of::<bool>())
        + if copied > 0 { slot_cap(copied as u64) as usize } else { 0 }
}
#[inline]
fn tie_bytes(t: &CSiftGTopK) -> usize {
    sift_gtopk_row_bytes(t.natts, 0)
}
#[inline]
fn worst_row(t: &CSiftGTopK) -> Option<&TopRow> {
    if !t.sort.is_null() {
        if !t.bar.values.is_null() { Some(&t.bar) } else { None }
    } else if t.n == t.k {
        Some(unsafe { &*t.rows })
    } else {
        None
    }
}
fn rows_cmp(t: &CSiftGTopK, a: &TopRow, b: &TopRow) -> Result<i32, SiftError> {
    for i in 0..t.nitems {
        let c = t.items[i as usize].pos as usize;
        let r = unsafe {
            sift_r3_gtopk_cmp_item(t, i, *a.values.add(c), *a.isnull.add(c), *b.values.add(c), *b.isnull.add(c))?
        };
        if r != 0 {
            return Ok(r);
        }
    }
    Ok(0)
}
fn row_after(t: &CSiftGTopK, a: &TopRow, b: &TopRow) -> Result<bool, SiftError> {
    rows_cmp(t, a, b).map(|c| c > 0)
}
unsafe fn restore_top(t: &CSiftGTopK, n: usize) -> Result<(), SiftError> {
    try_sift_down(unsafe { opt_slice_mut(t.rows, n) }, 0, |a, b| row_after(t, a, b))
}
pub unsafe fn grow_pg_array<T>(
    cx: *mut HostMemCtx,
    ptr: &mut *mut T,
    cap: &mut u32,
    new_cap: u32,
) -> Result<(), SiftError> {
    let bytes = (new_cap as usize) * size_of::<T>();
    let p = unsafe { if ptr.is_null() { allocate(cx, bytes, 8, false)? } else { resize((*ptr).cast(), bytes)? } };
    *ptr = p.cast();
    *cap = new_cap;
    Ok(())
}
unsafe fn fill_row(
    t: &mut CSiftGTopK,
    r: &mut TopRow,
    values: *const u64,
    isnull: *const bool,
    total: u64,
) -> Result<(), SiftError> {
    let ncols = t.natts as usize;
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
        gtopk_row(t, opt_slice(values, ncols), opt_slice(isnull, ncols), Some(r)).map(|_| ())
    }
}
fn row_free(t: &mut CSiftGTopK, r: &TopRow) {
    t.vbytes = t.vbytes.saturating_sub(r.vcap as usize);
    unsafe {
        if !r.vbuf.is_null() {
            sift_host_free(r.vbuf);
        }
        sift_host_free(r.values);
        sift_host_free(r.isnull);
    }
}
fn ties_clear(t: &mut CSiftGTopK) {
    let ntie = t.ntie as usize;
    unsafe {
        for &r in sift_pg_base::guard::opt_slice(t.tie, ntie) {
            row_free(t, &r);
        }
    }
    t.vbytes = t.vbytes.saturating_sub(ntie * tie_bytes(t));
    t.ntie = 0;
}
fn tie_add(t: &mut CSiftGTopK, r: TopRow) -> Result<(), SiftError> {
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
unsafe fn ties_put(t: &mut CSiftGTopK, values: *const u64, isnull: *const bool, total: u64) -> Result<(), SiftError> {
    unsafe {
        let (mut fresh, old) = (TopRow::default(), *t.rows);
        fill_row(t, &mut fresh, values, isnull, total)?;
        match rows_cmp(t, &fresh, &old) {
            Ok(0) => {
                return tie_add(t, fresh);
            }
            Ok(_) => {}
            Err(st) => {
                row_free(t, &fresh);
                return Err(st);
            }
        }
        *t.rows = fresh;
        restore_top(t, t.n as usize)?;
        let new_worst = *t.rows;
        match rows_cmp(t, &old, &new_worst) {
            Ok(0) => tie_add(t, old),
            Ok(_) => {
                ties_clear(t);
                row_free(t, &old);
                Ok(())
            }
            Err(st) => Err(st),
        }
    }
}
fn spill(t: &mut CSiftGTopK) -> Result<(), SiftError> {
    unsafe {
        sift_r3_gtopk_sort_begin(t)?;
        let put_to_sort = |t: &mut CSiftGTopK, r: TopRow| -> Result<(), SiftError> {
            check_interrupts()?;
            sift_r3_gtopk_sort_put(t, opt_slice(r.values, t.natts as usize), opt_slice(r.isnull, t.natts as usize))?;
            t.sorted += 1;
            Ok(())
        };
        for i in 0..(t.ntie as usize) {
            put_to_sort(t, *t.tie.add(i))?;
        }
        ties_clear(t);
        for (i, &r) in sift_pg_base::guard::opt_slice(t.rows, t.n as usize).iter().enumerate() {
            put_to_sort(t, r)?;
            if i == 0 && t.n == t.k {
                t.bar = r;
            } else {
                row_free(t, &r);
            }
        }
        sift_host_free(t.rows);
        t.rows = ptr::null_mut();
        t.n = 0;
        t.vbytes = 0;
    }
    Ok(())
}
pub unsafe fn sift_rs_gtopk_new(
    cx: *mut HostMemCtx,
    k: u32,
    desc: *mut sift_abi::PgTupleDesc,
    nitems: i32,
    items: *const CSiftAggTopKItem,
    ties: bool,
) -> Result<*mut CSiftGTopK, SiftError> {
    if k == 0 {
        return Err(SiftError::invariant("a heap of the best groups keeps no group"));
    }
    unsafe {
        let t_ptr = allocate(cx, size_of::<CSiftGTopK>(), 8, true)?.cast::<CSiftGTopK>();
        let t = &mut *t_ptr;
        t.cx = cx;
        t.k = k;
        t.ties = ties;
        t.desc = desc.cast();
        t.nitems = nitems;
        sift_pg_base::guard::copy_opt(items, t.items.as_mut_ptr(), nitems.max(0) as usize);
        sift_r3_gtopk_init_pg(t)?;
        let init_cap = (k.min(1024) as usize) * size_of::<TopRow>();
        let rows = allocate(cx, init_cap, 8, false)?;
        t.rows = rows.cast();
        Ok(t_ptr)
    }
}
pub(crate) fn wants_candidate(
    t: &CSiftGTopK,
    mut value: impl FnMut(usize) -> Result<(u64, bool), SiftError>,
) -> Result<bool, SiftError> {
    let Some(worst) = worst_row(t) else {
        return Ok(true);
    };
    for i in 0..t.nitems {
        let pos = t.items[i as usize].pos as usize;
        let (v, null) = value(pos)?;
        let cmp = unsafe { sift_r3_gtopk_cmp_item(t, i, v, null, *worst.values.add(pos), *worst.isnull.add(pos))? };
        if cmp != 0 {
            return Ok(cmp < 0);
        }
    }
    Ok(t.ties)
}
unsafe fn gtopk_wants_with(
    t_ptr: *mut CSiftGTopK,
    mut cmp_col: impl FnMut(i32, u64, bool, *mut c_void) -> Result<i32, SiftError>,
) -> Result<bool, SiftError> {
    unsafe {
        let t = &*t_ptr;
        let Some(worst) = worst_row(t) else {
            return Ok(true);
        };
        for i in 0..t.nitems {
            let c = t.items[i as usize].pos as usize;
            let ord = t.ssup.add(i as usize);
            let cmp = cmp_col(i, *worst.values.add(c), *worst.isnull.add(c), ord.cast())?;
            if cmp != 0 {
                return Ok(cmp < 0);
            }
        }
        Ok(t.ties)
    }
}
pub unsafe fn sift_rs_gtopk_wants_compare(
    t_ptr: *mut CSiftGTopK,
    compare: TopKCompareFn,
    ctx: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        gtopk_wants_with(t_ptr, |i, worst, worst_null, ord| {
            crate::leaf::direct::try_pg(|| compare(ctx, i, worst, worst_null, ord))
        })
    }
}
pub unsafe fn sift_rs_gtopk_wants(
    t_ptr: *mut CSiftGTopK,
    value: TopKValueFn,
    ctx: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        gtopk_wants_with(t_ptr, |i, worst, worst_null, ord| {
            let mut cmp = 0;
            crate::guard::call_host(|err| {
                crate::leaf::leaves::sift_pg_gtopk_cmp(
                    i64::from(i),
                    &mut cmp,
                    (value as *const ()).cast(),
                    ctx.cast(),
                    ord.cast(),
                    2,
                    worst,
                    u64::from(worst_null),
                    0,
                    0,
                    err,
                )
            })?;
            Ok(cmp as i32)
        })
    }
}
pub unsafe fn sift_rs_gtopk_put(t: &mut CSiftGTopK, values: *const u64, isnull: *const bool) -> Result<(), SiftError> {
    unsafe {
        let vals = opt_slice(values, t.natts as usize);
        let nulls = opt_slice(isnull, t.natts as usize);
        let total = gtopk_row(t, vals, nulls, None)?;
        let vcap = if t.sort.is_null() && t.n == t.k && !t.ties { (*t.rows).vcap } else { 0 };
        let new_row = t.n < t.k || t.ties;
        let extra = if total > u64::from(vcap) { u64::from(slot_cap(total) - vcap) } else { 0 }
            + if new_row { tie_bytes(t) as u64 } else { 0 };
        let max_rows = (PG_MAX_ALLOC_SIZE / size_of::<TopRow>()) as u32;
        if t.sort.is_null()
            && ((t.vbytes as u64) + u64::from(t.n) * (tie_bytes(t) as u64) + extra > sift_r3_gtopk_work_budget()
                || t.n >= max_rows
                || t.ntie >= max_rows)
        {
            spill(t)?;
        }
        if !t.sort.is_null() {
            let st = sift_r3_gtopk_sort_put(t, vals, nulls);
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
            let mut row = TopRow::default();
            fill_row(t, &mut row, values, isnull, total)?;
            *t.rows.add(t.n as usize) = row;
            t.n += 1;
            return try_sift_up(opt_slice_mut(t.rows, t.n as usize), |a, b| row_after(t, a, b));
        }
        if t.ties {
            return ties_put(t, values, isnull, total);
        }
        let mut root = *t.rows;
        fill_row(t, &mut root, values, isnull, total)?;
        *t.rows = root;
        restore_top(t, t.n as usize)
    }
}
pub unsafe fn sift_rs_gtopk_finish(t: &mut CSiftGTopK) -> Result<(), SiftError> {
    unsafe {
        if !t.sort.is_null() {
            return c_try(|| crate::shared::externs::tuplesort_performsort(t.sort.cast()));
        }
        let mut n = t.n as usize;
        while n > 1 {
            check_interrupts()?;
            ptr::swap(t.rows, t.rows.add(n - 1));
            restore_top(t, n - 1)?;
            n -= 1;
        }
    }
    Ok(())
}
pub unsafe fn sift_gtopk_worst(t: &CSiftGTopK, item: i32, value: &mut u64, isnull: &mut bool) -> bool {
    unsafe {
        let Some(worst) = worst_row(t) else {
            return false;
        };
        let pos = t.items[item as usize].pos as usize;
        *value = *worst.values.add(pos);
        *isnull = *worst.isnull.add(pos);
        true
    }
}
pub unsafe extern "C" fn sift_gtopk_count(t_ptr: *const CSiftGTopK) -> u32 {
    let t = unsafe { &*t_ptr };
    if !t.sort.is_null() {
        let cap = if t.ties { u64::from(u32::MAX) } else { u64::from(t.k) };
        t.sorted.min(cap) as u32
    } else {
        t.n + t.ntie
    }
}
pub unsafe fn sift_rs_gtopk_next(t_ptr: *mut CSiftGTopK) -> Result<Option<(*const u64, *const bool)>, SiftError> {
    unsafe {
        let t = &mut *t_ptr;
        if t.at >= sift_gtopk_count(t_ptr) {
            return Ok(None);
        }
        t.at += 1;
        if t.sort.is_null() {
            let r =
                if t.at <= t.n { &*t.rows.add((t.at - 1) as usize) } else { &*t.tie.add((t.at - 1 - t.n) as usize) };
            return Ok(Some((r.values, r.isnull)));
        }
        let (values, flags) = sift_r3_gtopk_sort_next(t)?;
        let (vals, nulls) = (values.as_ptr(), flags.as_ptr());
        if t.ties && t.at == t.k {
            let total = gtopk_row(t, opt_slice(vals, t.natts as usize), opt_slice(nulls, t.natts as usize), None)?;
            let mut bar = t.bar;
            fill_row(t, &mut bar, vals, nulls, total)?;
            t.bar = bar;
        } else if t.ties && t.at > t.k {
            let probe = TopRow { values: vals.cast_mut(), isnull: nulls.cast_mut(), vbuf: ptr::null_mut(), vcap: 0 };
            let bar = t.bar;
            if rows_cmp(t, &probe, &bar)? > 0 {
                t.sorted = u64::from(t.at - 1);
                return Ok(None);
            }
        }
        Ok(Some((vals, nulls)))
    }
}
pub unsafe fn sift_gtopk_end(t: &mut CSiftGTopK) {
    unsafe {
        if t.sort.is_null() {
            return;
        }
        sift_r3_gtopk_sort_end(t);
    }
}
