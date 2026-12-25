//! Live C-ABI replacement for `src/agg/stream_exec.c` (328 LOC).
//!
//! Sorted streaming `GROUP BY` and Top-N merge executor over pre-ordered part
//! cursors. All C callbacks (`next`, `emit_group`, `emit_row`) invoke through
//! `SIFT_HOST_TRY`-protected trampolines in `r3_aex_shells.c` so zero
//! `siglongjmp` unwinds ever cross a Rust stack frame.

use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_F64, SVEC_I32};
use crate::agg1_exec_ffi::{alloc_pg_bytes, f8_takes, realloc_pg_bytes};
use crate::c_host::sift_host_free;

const SIFT_STREAM_NO_LIMIT: u64 = u64::MAX;

pub use sift_abi::ffi::CSiftI128;

/// C-ABI mirror of `SiftStreamBatch` (size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStreamBatch {
    pub n: u16,
    pub keys: *const *const CSiftVec,
    pub nvals: i32,
    pub val: *const *const CSiftVec,
    pub filter: *const *const u64,
    pub mask: *const u64,
}

/// C-ABI mirror of `SiftStreamVal` (size 80, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStreamVal {
    pub n: u64,
    pub n_nan: u64,
    pub sum: CSiftI128,
    pub min: i64,
    pub max: i64,
    pub fsum: f64,
    pub fsum_overflow: bool,
    pub fmin: f64,
    pub fmax: f64,
}

/// C-ABI mirror of `SiftStreamGroup` (size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStreamGroup {
    pub key: *mut i64,
    pub key_nulls: *mut bool,
    pub rows: u64,
    pub v: *mut CSiftStreamVal,
}

/// C-ABI mirror of `SiftStreamRow` (size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStreamRow {
    pub key: *mut i64,
    pub key_nulls: *mut bool,
    pub val: i64,
    pub val_null: bool,
}

/// C-ABI mirror of `SiftPartCursor` (size 72).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartCursor {
    pub next: Option<unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool>,
    pub src: *mut c_void,
    pub batch: CSiftStreamBatch,
    pub pos: u16,
    pub live: bool,
}

/// C-ABI mirror of `SiftStreamExec` (size 216).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftStreamExec {
    pub cursors: *mut CSiftPartCursor,
    pub n_parts: u32,
    pub nkeys: i32,
    pub nvals: i32,
    pub scratch: [CSiftStreamRow; 3],
    pub descending: bool,
    pub rows_mode: bool,
    pub done: bool,
    pub cur_group: CSiftStreamGroup,
    pub has_cur_group: bool,
    pub offset_count: u64,
    pub limit_count: u64,
    pub emitted: u64,
    pub emit_group: Option<unsafe extern "C" fn(*mut c_void, *const CSiftStreamGroup)>,
    pub emit_row: Option<unsafe extern "C" fn(*mut c_void, *const CSiftStreamRow)>,
    pub arg: *mut c_void,
}

use super::leaf::{
    sift_r3_stream_call_emit_group, sift_r3_stream_call_emit_row, sift_r3_stream_call_next,
};

#[inline]
unsafe fn vec_i64(v: &CSiftVec, r: usize) -> i64 {
    if v.r#type == SVEC_I32 {
        // SAFETY: `v.data` holds `i32` elements covering `r`.
        i64::from(unsafe { *v.data.cast::<i32>().add(r) })
    } else {
        // SAFETY: `v.data` holds `i64` elements covering `r`.
        unsafe { *v.data.cast::<i64>().add(r) }
    }
}

#[inline]
unsafe fn vec_null(v: &CSiftVec, r: usize) -> bool {
    if v.all_valid {
        false
    } else {
        // SAFETY: `v.valid` covers word `r >> 6`.
        ((unsafe { *v.valid.add(r >> 6) } >> (r & 63)) & 1) == 0
    }
}

#[inline]
unsafe fn vec_nan(v: &CSiftVec, r: usize) -> bool {
    if v.nan.is_null() {
        false
    } else {
        // SAFETY: `v.nan` covers word `r >> 6`.
        ((unsafe { *v.nan.add(r >> 6) } >> (r & 63)) & 1) != 0
    }
}

#[inline]
unsafe fn row_active(b: &CSiftStreamBatch, r: usize) -> bool {
    if b.mask.is_null() {
        true
    } else {
        // SAFETY: `b.mask` covers word `r >> 6`.
        ((unsafe { *b.mask.add(r >> 6) } >> (r & 63)) & 1) != 0
    }
}

unsafe fn batch_row(b: &CSiftStreamBatch, nkeys: usize, r: usize, out: &mut CSiftStreamRow) {
    for i in 0..nkeys {
        // SAFETY: `b.keys` has at least `nkeys` non-null vector pointers.
        let kv = unsafe { &**b.keys.add(i) };
        // SAFETY: `r < b.n` is within `kv`.
        let isnull = unsafe { vec_null(kv, r) };
        // SAFETY: `out.key_nulls` and `out.key` hold `nkeys` entries.
        unsafe {
            *out.key_nulls.add(i) = isnull;
            *out.key.add(i) = if isnull { 0 } else { vec_i64(kv, r) };
        }
    }
    if b.nvals == 0 {
        out.val_null = true;
        out.val = 0;
        return;
    }
    // SAFETY: `b.val` has at least 1 entry when `b.nvals > 0`.
    let v0_ptr = unsafe { *b.val };
    if v0_ptr.is_null() {
        out.val_null = true;
        out.val = 0;
        return;
    }
    // SAFETY: `v0_ptr` is valid.
    let v0 = unsafe { &*v0_ptr };
    // SAFETY: `r < b.n`.
    let vn = v0.r#type == SVEC_F64 || unsafe { vec_null(v0, r) };
    out.val_null = vn;
    // SAFETY: `r < b.n` and `v0` is integer when `!vn`.
    out.val = if vn { 0 } else { unsafe { vec_i64(v0, r) } };
}

unsafe fn row_cmp(se: &CSiftStreamExec, a: &CSiftStreamRow, b: &CSiftStreamRow) -> Ordering {
    let nkeys = se.nkeys as usize;
    let mut ord = Ordering::Equal;
    for i in 0..nkeys {
        // SAFETY: `a` and `b` key arrays hold `nkeys` elements.
        let (an, bn, ak, bk) = unsafe {
            (
                *a.key_nulls.add(i),
                *b.key_nulls.add(i),
                *a.key.add(i),
                *b.key.add(i),
            )
        };
        if an != bn {
            ord = if an {
                Ordering::Greater
            } else {
                Ordering::Less
            };
            break;
        }
        if !an && ak != bk {
            ord = ak.cmp(&bk);
            break;
        }
    }
    if se.descending { ord.reverse() } else { ord }
}

#[inline]
fn finish_one(se: &mut CSiftStreamExec) {
    se.emitted = se.emitted.wrapping_add(1);
    if se.limit_count != SIFT_STREAM_NO_LIMIT
        && se.emitted >= se.offset_count.saturating_add(se.limit_count)
    {
        se.done = true;
    }
}

unsafe fn group_close(se: &mut CSiftStreamExec, err: *mut SiftErrBuf) -> SiftStatus {
    if !se.has_cur_group {
        return SiftStatus::Ok;
    }
    se.has_cur_group = false;
    if se.emitted >= se.offset_count
        && let Some(emit_fn) = se.emit_group
    {
        // SAFETY: `sift_r3_stream_call_emit_group` wraps callback in `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_stream_call_emit_group(emit_fn, se.arg, &se.cur_group, err) };
        if !st.is_ok() {
            return st;
        }
    }
    finish_one(se);
    SiftStatus::Ok
}

unsafe fn group_is(se: &CSiftStreamExec, r: &CSiftStreamRow) -> bool {
    let nkeys = se.nkeys as usize;
    for i in 0..nkeys {
        // SAFETY: `cur_group` and `r` key arrays hold `nkeys` elements.
        unsafe {
            if *se.cur_group.key.add(i) != *r.key.add(i)
                || *se.cur_group.key_nulls.add(i) != *r.key_nulls.add(i)
            {
                return false;
            }
        }
    }
    true
}

unsafe fn group_open(se: &mut CSiftStreamExec, r: &CSiftStreamRow) {
    let nkeys = se.nkeys as usize;
    let nvals = se.nvals as usize;
    se.cur_group.rows = 0;
    // SAFETY: `cur_group` buffers were allocated for `nvals` / `nkeys`.
    unsafe {
        ptr::write_bytes(se.cur_group.v, 0, nvals);
        ptr::copy_nonoverlapping(r.key, se.cur_group.key, nkeys);
        ptr::copy_nonoverlapping(r.key_nulls, se.cur_group.key_nulls, nkeys);
    }
    se.has_cur_group = true;
}

#[inline]
fn fold_f64(v: &mut CSiftStreamVal, x: f64) {
    if v.n == 0 {
        v.fsum = x;
        v.fmin = x;
        v.fmax = x;
    } else {
        let sum = v.fsum + x;
        v.fsum_overflow |= sum.is_infinite() && !v.fsum.is_infinite() && !x.is_infinite();
        v.fsum = sum;
        if f8_takes(x, v.fmin, true) {
            v.fmin = x;
        }
        if f8_takes(x, v.fmax, false) {
            v.fmax = x;
        }
    }
    v.n += 1;
}

#[inline]
fn fold_i64(v: &mut CSiftStreamVal, x: i64) {
    if v.n == v.n_nan {
        v.min = x;
        v.max = x;
    } else {
        if x < v.min {
            v.min = x;
        }
        if x > v.max {
            v.max = x;
        }
    }
    v.n += 1;
    let cur = ((v.sum.hi as i128) << 64) | i128::from(v.sum.lo);
    let next = cur.wrapping_add(i128::from(x));
    v.sum.lo = next as u64;
    v.sum.hi = (next >> 64) as i64;
}

unsafe fn fold_slots(g: &mut CSiftStreamGroup, b: &CSiftStreamBatch, r: usize) {
    let nvals = b.nvals as usize;
    for s in 0..nvals {
        // SAFETY: `b.filter`, `b.val`, and `g.v` each hold `nvals` slots.
        unsafe {
            let fmask = *b.filter.add(s);
            if !fmask.is_null() && ((*fmask.add(r >> 6) >> (r & 63)) & 1) == 0 {
                continue;
            }
            let vp = *b.val.add(s);
            let sv = &mut *g.v.add(s);
            if vp.is_null() {
                sv.n += 1;
            } else {
                let v = &*vp;
                if vec_nan(v, r) {
                    sv.n += 1;
                    sv.n_nan += 1;
                } else if vec_null(v, r) {
                    continue;
                } else if v.r#type == SVEC_F64 {
                    fold_f64(sv, *v.data.cast::<f64>().add(r));
                } else {
                    fold_i64(sv, vec_i64(v, r));
                }
            }
        }
    }
}

unsafe fn feed(
    se: &mut CSiftStreamExec,
    b: &CSiftStreamBatch,
    br: usize,
    r: &CSiftStreamRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if se.rows_mode {
        if se.emitted >= se.offset_count
            && let Some(emit_fn) = se.emit_row
        {
            // SAFETY: trampoline wraps `emit_row` in `SIFT_HOST_TRY`.
            let st = unsafe { sift_r3_stream_call_emit_row(emit_fn, se.arg, r, err) };
            if !st.is_ok() {
                return st;
            }
        }
        finish_one(se);
        return SiftStatus::Ok;
    }
    // SAFETY: `se` and `r` have valid key arrays.
    if se.has_cur_group && !unsafe { group_is(se, r) } {
        // SAFETY: `se` and `err` are valid.
        let st = unsafe { group_close(se, err) };
        if !st.is_ok() {
            return st;
        }
    }
    if se.done {
        return SiftStatus::Ok;
    }
    if !se.has_cur_group {
        // SAFETY: `se` and `r` are valid.
        unsafe { group_open(se, r) };
    }
    se.cur_group.rows += 1;
    // SAFETY: `br < b.n`.
    unsafe { fold_slots(&mut se.cur_group, b, br) };
    SiftStatus::Ok
}

unsafe fn cursor_head(
    se_nkeys: usize,
    c: &mut CSiftPartCursor,
    head: &mut CSiftStreamRow,
    found_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    while c.live {
        // SAFETY: `c.batch` is valid for `c.pos < c.batch.n`.
        while c.pos < c.batch.n && !unsafe { row_active(&c.batch, usize::from(c.pos)) } {
            c.pos += 1;
        }
        if c.pos < c.batch.n {
            // SAFETY: `c.pos < c.batch.n`.
            unsafe { batch_row(&c.batch, se_nkeys, usize::from(c.pos), head) };
            *found_out = true;
            return SiftStatus::Ok;
        }
        c.pos = 0;
        c.batch.n = 0;
        if let Some(next_fn) = c.next {
            let mut got = false;
            // SAFETY: trampoline wraps `next_fn` in `SIFT_HOST_TRY`.
            let st =
                unsafe { sift_r3_stream_call_next(next_fn, c.src, &mut c.batch, &mut got, err) };
            if !st.is_ok() {
                return st;
            }
            c.live = got;
        } else {
            c.live = false;
        }
    }
    *found_out = false;
    SiftStatus::Ok
}

unsafe fn cursor_consume(
    se: &mut CSiftStreamExec,
    c_idx: usize,
    bound: Option<&CSiftStreamRow>,
    row: &mut CSiftStreamRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nkeys = se.nkeys as usize;
    loop {
        if se.done {
            return SiftStatus::Ok;
        }
        // SAFETY: `c_idx < se.n_parts`.
        let (pos, batch) = unsafe {
            let c = &*se.cursors.add(c_idx);
            if c.pos >= c.batch.n {
                return SiftStatus::Ok;
            }
            (c.pos, c.batch)
        };
        // SAFETY: `pos < batch.n`.
        if !unsafe { row_active(&batch, usize::from(pos)) } {
            // SAFETY: `c_idx < se.n_parts`.
            unsafe { (*se.cursors.add(c_idx)).pos += 1 };
            continue;
        }
        // SAFETY: `pos < batch.n`.
        unsafe { batch_row(&batch, nkeys, usize::from(pos), row) };
        if let Some(b) = bound {
            // SAFETY: `row` and `b` have valid keys.
            if unsafe { row_cmp(se, row, b) } == Ordering::Greater {
                return SiftStatus::Ok;
            }
        }
        // SAFETY: `batch` and `row` are valid.
        let st = unsafe { feed(se, &batch, usize::from(pos), row, err) };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: `c_idx < se.n_parts`.
        unsafe { (*se.cursors.add(c_idx)).pos += 1 };
    }
}

/// Rust entrypoint for `sift_stream_init`.
///
/// # Safety
/// `se` must be writable and `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_stream_init(
    se: *mut CSiftStreamExec,
    nkeys: i32,
    nvals: i32,
    descending: bool,
    rows_mode: bool,
    offset: u64,
    limit: u64,
    emit_group: Option<unsafe extern "C" fn(*mut c_void, *const CSiftStreamGroup)>,
    emit_row: Option<unsafe extern "C" fn(*mut c_void, *const CSiftStreamRow)>,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-initialize `se` and allocate scratch arrays in current PG context.
    unsafe {
        ptr::write_bytes(se, 0, 1);
        let s = &mut *se;
        s.nkeys = nkeys;
        s.nvals = nvals;
        let nk = nkeys.max(0) as usize;
        let nv = nvals.max(0) as usize;

        let alloc_arr =
            |count: usize, elem_size: usize, align: usize| -> Result<*mut c_void, SiftStatus> {
                let p = alloc_pg_bytes(ptr::null_mut(), count * elem_size, align, false, err);
                if p.is_null() {
                    Err(SiftStatus::ErrOom)
                } else {
                    Ok(p)
                }
            };
        let Ok(p) = alloc_arr(nk, size_of::<i64>(), align_of::<i64>()) else {
            return SiftStatus::ErrOom;
        };
        s.cur_group.key = p.cast();
        let Ok(p) = alloc_arr(nk, size_of::<bool>(), 1) else {
            return SiftStatus::ErrOom;
        };
        s.cur_group.key_nulls = p.cast();
        let Ok(p) = alloc_arr(
            nv,
            size_of::<CSiftStreamVal>(),
            align_of::<CSiftStreamVal>(),
        ) else {
            return SiftStatus::ErrOom;
        };
        s.cur_group.v = p.cast();

        for i in 0..3 {
            let Ok(pk) = alloc_arr(nk, size_of::<i64>(), align_of::<i64>()) else {
                return SiftStatus::ErrOom;
            };
            s.scratch[i].key = pk.cast();

            let pn = alloc_pg_bytes(ptr::null_mut(), nk * size_of::<bool>(), 1, false, err);
            if pn.is_null() {
                return SiftStatus::ErrOom;
            }
            s.scratch[i].key_nulls = pn.cast();
        }
        s.descending = descending;
        s.rows_mode = rows_mode;
        s.offset_count = offset;
        s.limit_count = limit;
        s.done = limit == 0;
        s.emit_group = emit_group;
        s.emit_row = emit_row;
        s.arg = arg;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_stream_add_source`.
///
/// # Safety
/// `se` must be valid and `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_stream_add_source(
    se: *mut CSiftStreamExec,
    next: Option<unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool>,
    src: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `se` is a valid initialized `CSiftStreamExec`.
    unsafe {
        let s = &mut *se;
        let new_len = (s.n_parts as usize) + 1;
        let bytes = new_len * size_of::<CSiftPartCursor>();
        let ptr = if s.cursors.is_null() {
            alloc_pg_bytes(
                ptr::null_mut(),
                bytes,
                align_of::<CSiftPartCursor>(),
                false,
                err,
            )
        } else {
            realloc_pg_bytes(s.cursors.cast(), bytes, err)
        };
        if ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        s.cursors = ptr.cast();
        let slot = s.cursors.add(s.n_parts as usize);
        ptr::write_bytes(slot, 0, 1);
        (*slot).next = next;
        (*slot).src = src;
        (*slot).live = true;
        s.n_parts += 1;
    }
    SiftStatus::Ok
}

/// Frees all allocations owned by `SiftStreamExec`.
///
/// # Safety
/// `se` must point to a valid initialized `CSiftStreamExec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_free(se: *mut CSiftStreamExec) {
    // SAFETY: frees PG allocations owned by `se`.
    unsafe {
        let s = &mut *se;
        if !s.cursors.is_null() {
            sift_host_free(s.cursors.cast());
        }
        sift_host_free(s.cur_group.key.cast());
        sift_host_free(s.cur_group.key_nulls.cast());
        sift_host_free(s.cur_group.v.cast());
        for i in 0..3 {
            sift_host_free(s.scratch[i].key.cast());
            sift_host_free(s.scratch[i].key_nulls.cast());
        }
        s.cursors = ptr::null_mut();
        s.n_parts = 0;
    }
}

/// Rust entrypoint for `sift_stream_step`.
///
/// # Safety
/// `se`, `more_out` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_stream_step(
    se: *mut CSiftStreamExec,
    more_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `se` is initialized and `more_out` is writable.
    let s = unsafe { &mut *se };
    if s.done {
        // SAFETY: `more_out` is valid.
        unsafe { *more_out = false };
        return SiftStatus::Ok;
    }
    let mut head = s.scratch[0];
    let mut best = s.scratch[1];
    let mut second = s.scratch[2];
    let mut first_idx: Option<usize> = None;
    let mut have_second = false;
    let nkeys = s.nkeys as usize;
    let nparts = s.n_parts as usize;

    for i in 0..nparts {
        let mut found = false;
        // SAFETY: `i < nparts`, cursor pointer is valid.
        let st = unsafe { cursor_head(nkeys, &mut *s.cursors.add(i), &mut head, &mut found, err) };
        if !st.is_ok() {
            return st;
        }
        if !found {
            continue;
        }
        // SAFETY: `head`, `best`, `second` hold valid key pointers.
        let lt_best = first_idx.is_none() || unsafe { row_cmp(s, &head, &best) } == Ordering::Less;
        if lt_best {
            let spare = second;
            have_second = first_idx.is_some();
            first_idx = Some(i);
            second = best;
            best = head;
            head = spare;
        } else {
            // SAFETY: `head` and `second` hold valid key pointers.
            let lt_second = !have_second || unsafe { row_cmp(s, &head, &second) } == Ordering::Less;
            if lt_second {
                core::mem::swap(&mut second, &mut head);
                have_second = true;
            }
        }
    }
    let Some(fidx) = first_idx else {
        // SAFETY: `s` and `err` are valid.
        let st = unsafe { group_close(s, err) };
        if !st.is_ok() {
            return st;
        }
        s.done = true;
        // SAFETY: `more_out` is valid.
        unsafe { *more_out = false };
        return SiftStatus::Ok;
    };
    let bound = if have_second { Some(&second) } else { None };
    // SAFETY: `fidx < nparts`, `head` is valid.
    let st = unsafe { cursor_consume(s, fidx, bound, &mut head, err) };
    if !st.is_ok() {
        return st;
    }
    // SAFETY: `more_out` is valid.
    unsafe { *more_out = true };
    SiftStatus::Ok
}
