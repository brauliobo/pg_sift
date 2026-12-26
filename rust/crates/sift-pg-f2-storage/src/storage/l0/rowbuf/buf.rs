//! Live C-ABI cutover replacing `src/col/f2/rowbuf/rowbuf.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::abi::granule_gp::{SIFT_CELL_F8, SIFT_CELL_INT};
use crate::f2::storage::common::{err_from_buf, invalid_err, limit_err, status_from_eb};
use crate::f2::storage::l0::rowbuf::{
    CCell, CPartSpec, CRowBuf, SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, rowbuf_is_child,
    rowbuf_is_group, sift_r3_rb_alloc, sift_r3_rb_ctx_create_exact, sift_r3_rb_ctx_delete,
    sift_r3_rb_elem_cap, sift_r3_rb_repalloc_huge, sift_r3_rb_row_cap, sift_r3_rb_str_arena_copy,
    sift_r3_rb_str_arena_init, spec_int_keys,
};
use sift_pg_core::sys::root::range::{
    SiftBound, sift_bound_clear, sift_bound_pack, sift_bound_push_key_i64,
    sift_bound_push_key_null, sift_bound_push_tid,
};

#[inline]
fn value_slot_bytes(kind: c_int) -> u32 {
    if kind == SIFT_CELL_INT as c_int || kind == SIFT_CELL_F8 as c_int {
        10
    } else {
        14
    }
}

#[inline]
fn rb_alloc(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    huge: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_rb_alloc` wraps PG memory allocation in `SIFT_HOST_TRY`.
    let p = unsafe { sift_r3_rb_alloc(cx, bytes, zero, huge, &mut eb) };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

#[inline]
fn rb_repalloc_huge(p: *mut c_void, bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_rb_repalloc_huge` wraps `repalloc_huge` in `SIFT_HOST_TRY`.
    let q = unsafe { sift_r3_rb_repalloc_huge(p, bytes, &mut eb) };
    if q.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(q)
}

fn grow_zero(
    cx: *mut c_void,
    arr: &mut *mut c_void,
    esz: usize,
    oldn: usize,
    newn: usize,
) -> Result<(), SiftError> {
    let bytes = newn * esz;
    let grown = if arr.is_null() {
        rb_alloc(cx, bytes, false, true)?
    } else {
        rb_repalloc_huge(*arr, bytes)?
    };
    if newn > oldn {
        // SAFETY: `grown` has `newn * esz` bytes.
        unsafe { ptr::write_bytes(grown.cast::<u8>().add(oldn * esz), 0, (newn - oldn) * esz) };
    }
    *arr = grown;
    Ok(())
}

fn grow_huge_ptr<T>(
    cx: *mut c_void,
    arr: &mut *mut T,
    oldn: usize,
    newn: usize,
) -> Result<(), SiftError> {
    let bytes = newn * core::mem::size_of::<T>();
    let zero = arr.is_null() || oldn == 0;
    let grown = if arr.is_null() {
        rb_alloc(cx, bytes, false, true)?
    } else {
        rb_repalloc_huge((*arr).cast(), bytes)?
    };
    if zero && bytes > 0 {
        // SAFETY: `grown` has `bytes` writable bytes.
        unsafe { ptr::write_bytes(grown.cast::<u8>(), 0, bytes) };
    }
    *arr = grown.cast::<T>();
    Ok(())
}

fn build_groups(rb: &mut CRowBuf) -> Result<(), SiftError> {
    let nc = rb.ncols as usize;
    let mut group_of = vec![-1i16; nc];
    rb.groups = rb_alloc(rb.cx, nc * 2, false, false)?.cast::<i16>();
    rb.child_off = rb_alloc(rb.cx, (nc + 1) * 2, true, false)?.cast::<i16>();
    rb.children = rb_alloc(rb.cx, nc * 2, false, false)?.cast::<i16>();
    for (g, slot) in group_of.iter_mut().enumerate().take(nc) {
        if rowbuf_is_group(rb, g) {
            *slot = rb.ngroups;
            // SAFETY: `rb.ngroups < nc`.
            unsafe { *rb.groups.add(rb.ngroups as usize) = g as i16 };
            rb.ngroups += 1;
        }
    }
    for c in 0..nc {
        // SAFETY: `rb.parent` has `nc` entries.
        let p = unsafe { *rb.parent.add(c) };
        if p >= 0 && group_of[p as usize] >= 0 {
            let gi = group_of[p as usize] as usize;
            // SAFETY: `gi + 1 <= nc`.
            unsafe { *rb.child_off.add(gi + 1) += 1 };
        }
    }
    for gi in 0..rb.ngroups as usize {
        // SAFETY: `gi + 1 <= nc`.
        unsafe { *rb.child_off.add(gi + 1) += *rb.child_off.add(gi) };
    }
    let mut next = vec![0i16; rb.ngroups as usize + 1];
    for (i, slot) in next.iter_mut().enumerate() {
        // SAFETY: `i <= rb.ngroups`.
        *slot = unsafe { *rb.child_off.add(i) };
    }
    for c in 0..nc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { *rb.parent.add(c) };
        if p >= 0 && group_of[p as usize] >= 0 {
            let gi = group_of[p as usize] as usize;
            let pos = next[gi] as usize;
            next[gi] += 1;
            // SAFETY: `pos < nc`.
            unsafe { *rb.children.add(pos) = c as i16 };
        }
    }
    Ok(())
}

pub(super) fn rowbuf_new_named_impl(
    spec: &CPartSpec,
    name: *const c_char,
) -> Result<*mut CRowBuf, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_rb_ctx_create_exact` wraps context creation in `SIFT_HOST_TRY`.
    let cx = unsafe { sift_r3_rb_ctx_create_exact(name, &mut eb) };
    if cx.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    let res: Result<*mut CRowBuf, SiftError> = (|| {
        let rb_ptr = rb_alloc(cx, core::mem::size_of::<CRowBuf>(), true, false)?.cast::<CRowBuf>();
        // SAFETY: `rb_ptr` is newly zero-allocated.
        let rb = unsafe { &mut *rb_ptr };
        let ncols = spec.ncols;
        rb.cx = cx;
        // SAFETY: initializes `rb.strs` in `cx`.
        unsafe { sift_r3_rb_str_arena_init(rb.strs.as_mut_ptr().cast(), cx) };
        rb.ncols = ncols;
        rb.row_slot_bytes = (8 + 3 * 4 + SIFT_BOUND_BYTES) as u32;
        if ncols == 0 {
            return Ok(rb_ptr);
        }
        let nc = ncols as usize;
        let alloc_arr = |n: usize, elem_sz: usize, zero: bool| -> Result<*mut c_void, SiftError> {
            rb_alloc(cx, n * elem_sz, zero, false)
        };
        let ptr_sz = core::mem::size_of::<*mut c_void>();
        rb.kinds = alloc_arr(nc, 4, false)?.cast::<c_int>();
        // SAFETY: `spec.kinds` has `nc` entries.
        unsafe { ptr::copy_nonoverlapping(spec.kinds, rb.kinds, nc) };
        rb.i = alloc_arr(nc, ptr_sz, true)?.cast();
        rb.f = alloc_arr(nc, ptr_sz, true)?.cast();
        rb.s = alloc_arr(nc, ptr_sz, true)?.cast();
        rb.slen = alloc_arr(nc, ptr_sz, true)?.cast();
        rb.isnull = alloc_arr(nc, ptr_sz, true)?.cast();
        rb.tag = alloc_arr(nc, ptr_sz, true)?.cast();
        rb.xpay = alloc_arr(nc, ptr_sz, true)?.cast();
        rb.xplen = alloc_arr(nc, ptr_sz, true)?.cast();
        rb.tid = alloc_arr(0, 1, false)?.cast();
        rb.xmin = alloc_arr(0, 1, false)?.cast();
        rb.cmin = alloc_arr(0, 1, false)?.cast();
        rb.subxid = alloc_arr(0, 1, false)?.cast();
        rb.keys = alloc_arr(0, 1, false)?.cast();
        if !spec.parent.is_null() {
            rb.parent = rb_alloc(cx, nc * 2, false, false)?.cast::<i16>();
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(spec.parent, rb.parent, nc) };
            rb.estart = rb_alloc(cx, nc * core::mem::size_of::<*mut u32>(), true, false)?.cast();
            rb.nelem = rb_alloc(cx, nc * 4, true, false)?.cast();
            rb.ecap = rb_alloc(cx, nc * 4, true, false)?.cast();
            for c in 0..nc {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let p = unsafe { *rb.parent.add(c) };
                if p >= 0 {
                    let es = rb_alloc(cx, 2 * 4, true, false)?.cast::<u32>();
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *rb.estart.add(p as usize) = es };
                }
            }
            build_groups(rb)?;
        }
        for c in 0..nc {
            if !rowbuf_is_child(rb, c) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let kind = unsafe { *rb.kinds.add(c) };
                rb.row_slot_bytes +=
                    value_slot_bytes(kind) + if rowbuf_is_group(rb, c) { 4 } else { 0 };
            }
        }
        Ok(rb_ptr)
    })();
    if res.is_err() {
        // SAFETY: clean up memory context on allocation failure.
        unsafe { sift_r3_rb_ctx_delete(cx) };
    }
    res
}

fn grow_column(rb: &mut CRowBuf, c: usize, oldn: usize, newn: usize) -> Result<(), SiftError> {
    let cx = rb.cx;
    // SAFETY: `c < rb.ncols`.
    unsafe {
        grow_huge_ptr(cx, &mut *rb.isnull.add(c), oldn, newn)?;
        grow_huge_ptr(cx, &mut *rb.tag.add(c), oldn, newn)?;
        let k = *rb.kinds.add(c);
        if k == SIFT_CELL_INT as c_int {
            grow_huge_ptr(cx, &mut *rb.i.add(c), oldn, newn)?;
        } else if k == SIFT_CELL_F8 as c_int {
            grow_huge_ptr(cx, &mut *rb.f.add(c), oldn, newn)?;
        }
        let is_str = k != SIFT_CELL_INT as c_int && k != SIFT_CELL_F8 as c_int;
        if is_str || !(*rb.s.add(c)).is_null() {
            grow_huge_ptr(cx, &mut *rb.s.add(c), oldn, newn)?;
        }
        if is_str || !(*rb.slen.add(c)).is_null() {
            grow_huge_ptr(cx, &mut *rb.slen.add(c), oldn, newn)?;
        }
        if !(*rb.xpay.add(c)).is_null() {
            let mut xp: *mut c_void = (*rb.xpay.add(c)).cast();
            grow_zero(
                cx,
                &mut xp,
                core::mem::size_of::<*const c_char>(),
                oldn,
                newn,
            )?;
            *rb.xpay.add(c) = xp.cast();
            let mut xl: *mut c_void = (*rb.xplen.add(c)).cast();
            grow_zero(cx, &mut xl, 4, oldn, newn)?;
            *rb.xplen.add(c) = xl.cast();
        }
    }
    Ok(())
}

fn over_capacity(what: &str, max: u64) -> SiftError {
    limit_err(
        format!("sift: a row buffer holds at most {max} {what}"),
        "Lower maintenance_work_mem or work_mem, so that the rows are written in smaller parts.",
    )
}

pub(super) fn reserve(rb: &mut CRowBuf, extra: c_int) -> Result<(), SiftError> {
    // SAFETY: `sift_r3_rb_row_cap` never longjmps.
    let max_rows = unsafe { sift_r3_rb_row_cap() };
    let need = (rb.n as i64) + (extra as i64);
    if need <= rb.max as i64 {
        return Ok(());
    }
    if need > max_rows {
        return Err(over_capacity("rows", max_rows as u64));
    }
    let oldmax = rb.max as usize;
    let grown = (64i64.max((rb.max as i64) + (rb.max as i64) / 4))
        .max(need)
        .min(max_rows) as usize;
    let cx = rb.cx;
    grow_huge_ptr(cx, &mut rb.tid, oldmax, grown)?;
    grow_huge_ptr(cx, &mut rb.xmin, oldmax, grown)?;
    grow_huge_ptr(cx, &mut rb.cmin, oldmax, grown)?;
    grow_huge_ptr(cx, &mut rb.subxid, oldmax, grown)?;
    grow_huge_ptr(cx, &mut rb.keys, oldmax, grown)?;
    for c in 0..rb.ncols as usize {
        if rowbuf_is_child(rb, c) {
            continue;
        }
        grow_column(rb, c, oldmax, grown)?;
        if rowbuf_is_group(rb, c) {
            // SAFETY: `rb.estart[c]` was allocated in `rb.cx`.
            let es = rb_repalloc_huge(unsafe { (*rb.estart.add(c)).cast() }, (grown + 1) * 4)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *rb.estart.add(c) = es.cast::<u32>() };
        }
    }
    rb.mem_bytes += ((grown - oldmax) as u64) * (rb.row_slot_bytes as u64);
    rb.max = grown as c_int;
    Ok(())
}

pub(super) fn reserve_elems(rb: &mut CRowBuf, c: usize, need: u64) -> Result<(), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let max_elems = unsafe { sift_r3_rb_elem_cap() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let oldcap = unsafe { *rb.ecap.add(c) } as u64;
    if need <= oldcap {
        return Ok(());
    }
    if need > max_elems {
        return Err(over_capacity("elements of a group", max_elems));
    }
    let newcap = (64u64.max(oldcap + oldcap / 4)).max(need).min(max_elems) as usize;
    grow_column(rb, c, oldcap as usize, newcap)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let kind = unsafe { *rb.kinds.add(c) };
    rb.mem_bytes += ((newcap as u64) - oldcap) * (value_slot_bytes(kind) as u64);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *rb.ecap.add(c) = newcap as u32 };
    Ok(())
}

fn column_cap(rb: &CRowBuf, c: usize) -> usize {
    if rowbuf_is_child(rb, c) {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *rb.ecap.add(c) as usize }
    } else {
        rb.max as usize
    }
}

fn set_payload(rb: &mut CRowBuf, idx: usize, c: usize, cell: &CCell) -> Result<(), SiftError> {
    if cell.xplen > 0 {
        let copy = rb_alloc(rb.cx, cell.xplen as usize, false, false)?.cast::<u8>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { (*rb.xpay.add(c)).is_null() } {
            let cap = column_cap(rb, c);
            let mut xp = ptr::null_mut();
            grow_zero(
                rb.cx,
                &mut xp,
                core::mem::size_of::<*const c_char>(),
                0,
                cap,
            )?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *rb.xpay.add(c) = xp.cast() };
            let mut xl = ptr::null_mut();
            grow_zero(rb.cx, &mut xl, 4, 0, cap)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *rb.xplen.add(c) = xl.cast() };
        }
        // SAFETY: `cell.xp` has `cell.xplen` bytes.
        unsafe {
            ptr::copy_nonoverlapping(cell.xp.cast::<u8>(), copy, cell.xplen as usize);
            *(*rb.xpay.add(c)).add(idx) = copy.cast::<c_char>().cast_const();
            *(*rb.xplen.add(c)).add(idx) = cell.xplen;
        }
        rb.mem_bytes += cell.xplen as u64;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    } else if !unsafe { (*rb.xpay.add(c)).is_null() } {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *(*rb.xpay.add(c)).add(idx) = ptr::null();
            *(*rb.xplen.add(c)).add(idx) = 0;
        }
    }
    Ok(())
}

pub(super) fn set_cell(
    rb: &mut CRowBuf,
    idx: usize,
    c: usize,
    cell: &CCell,
) -> Result<(), SiftError> {
    // SAFETY: `c < rb.ncols` and `idx < column_cap(rb, c)`.
    unsafe {
        *(*rb.isnull.add(c)).add(idx) = cell.isnull;
        *(*rb.tag.add(c)).add(idx) = cell.tag;
        let kind = *rb.kinds.add(c);
        if kind == SIFT_CELL_INT as c_int {
            *(*rb.i.add(c)).add(idx) = if cell.isnull { 0 } else { cell.i };
        } else if kind == SIFT_CELL_F8 as c_int {
            *(*rb.f.add(c)).add(idx) = if cell.isnull { 0.0 } else { cell.f };
        } else if cell.isnull {
            *(*rb.s.add(c)).add(idx) = ptr::null();
            *(*rb.slen.add(c)).add(idx) = 0;
        } else {
            let mut dst: *const c_char = ptr::null();
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_r3_rb_str_arena_copy(
                rb.strs.as_mut_ptr().cast(),
                cell.s,
                cell.slen,
                &mut dst,
                &mut eb,
            );
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            *(*rb.s.add(c)).add(idx) = dst;
            *(*rb.slen.add(c)).add(idx) = cell.slen;
            rb.mem_bytes += cell.slen as u64 + 1;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if cell.xplen > 0 || !unsafe { (*rb.xpay.add(c)).is_null() } {
        set_payload(rb, idx, c, cell)?;
    }
    Ok(())
}

pub(crate) fn rowbuf_cell_impl(rb: &CRowBuf, c: usize, idx: usize) -> CCell {
    // SAFETY: `c < rb.ncols` and `idx < column_cap(rb, c)`.
    unsafe {
        let mut cell = CCell {
            isnull: *(*rb.isnull.add(c)).add(idx),
            tag: *(*rb.tag.add(c)).add(idx),
            ..CCell::default()
        };
        let kind = *rb.kinds.add(c);
        if kind == SIFT_CELL_INT as c_int {
            cell.i = *(*rb.i.add(c)).add(idx);
        } else if kind == SIFT_CELL_F8 as c_int {
            cell.f = *(*rb.f.add(c)).add(idx);
        } else {
            cell.s = *(*rb.s.add(c)).add(idx);
            cell.slen = *(*rb.slen.add(c)).add(idx);
        }
        if !(*rb.xpay.add(c)).is_null() {
            cell.xp = *(*rb.xpay.add(c)).add(idx);
            cell.xplen = *(*rb.xplen.add(c)).add(idx);
        }
        cell
    }
}

pub(super) fn row_begin(
    rb: &mut CRowBuf,
    tid: u64,
    xmin: u32,
    cmin: u32,
    subxid: u32,
    key: *const u8,
) -> Result<(), SiftError> {
    reserve(rb, 1)?;
    let n = rb.n as usize;
    // SAFETY: `n < rb.max`.
    unsafe {
        *rb.tid.add(n) = tid;
        *rb.xmin.add(n) = xmin;
        *rb.cmin.add(n) = cmin;
        *rb.subxid.add(n) = subxid;
        if !key.is_null() {
            ptr::copy_nonoverlapping(key, (*rb.keys.add(n)).as_mut_ptr(), SIFT_BOUND_BYTES);
        } else {
            ptr::write_bytes((*rb.keys.add(n)).as_mut_ptr(), 0, SIFT_BOUND_BYTES);
        }
    }
    Ok(())
}

pub(super) fn group_begin(rb: &mut CRowBuf, gi: usize, cnt: u32) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let g = unsafe { *rb.groups.add(gi) } as usize;
    let n = rb.n as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cur = unsafe { *rb.nelem.add(g) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *(*rb.estart.add(g)).add(n) = cur };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let k0 = unsafe { *rb.child_off.add(gi) } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let k1 = unsafe { *rb.child_off.add(gi + 1) } as usize;
    for k in k0..k1 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ch = unsafe { *rb.children.add(k) } as usize;
        reserve_elems(rb, ch, cur as u64 + cnt as u64)?;
    }
    Ok(())
}

pub(super) fn group_end(rb: &mut CRowBuf, gi: usize, cnt: u32) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let g = unsafe { *rb.groups.add(gi) } as usize;
    let n = rb.n as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *rb.nelem.add(g) += cnt;
        *(*rb.estart.add(g)).add(n + 1) = *rb.nelem.add(g);
    }
}

pub(crate) fn pack_row_key(
    spec: &CPartSpec,
    cells: *const CCell,
    tid: Option<u64>,
    key: *mut u8,
) -> Result<(), SiftError> {
    if spec.nsort == 0 {
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::write_bytes(key, 0, SIFT_BOUND_BYTES) };
        return Ok(());
    }
    // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
    let mut b: SiftBound = unsafe { core::mem::zeroed() };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_bound_clear(&mut b) };
    let ncomp = (spec_int_keys(spec) as usize).min(SIFT_BOUND_COMPS);
    let mut pushed = true;
    for k in 0..ncomp {
        if !pushed {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let col = unsafe { *spec.sort_cols.add(k) } as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let c = unsafe { &*cells.add(col) };
        let fl = spec.sort_flags[k] as u32;
        pushed = if c.isnull {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_bound_push_key_null(&mut b, fl) }
        } else {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_bound_push_key_i64(&mut b, c.i, fl) }
        };
    }
    if pushed
        && let Some(t) = tid
        && ncomp >= spec.nsort as usize
    {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        pushed = unsafe { sift_bound_push_tid(&mut b, t) };
    }
    if !pushed {
        return Err(invalid_err(
            "the bound of a row holds its leading integer key columns, at most SIFT_BOUND_COMPS, and, with no more, its address",
        ));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_bound_pack(&b, key) };
    Ok(())
}
