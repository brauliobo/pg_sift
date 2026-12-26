//! C-ABI FFI cutover for `src/col/f2/agg/proj/merge.c` (`col/f2/agg/proj/merge.h`):
//! - K-way sorted projection merge (`SiftProjMerge`), control-flow-inverted so
//!   `SiftProjStream.next` callbacks run strictly in C (`f2e_pg_hooks.c`), never
//!   allowing a PG `siglongjmp` across Rust frames.
//! - Bounded Top-K heap for unsorted fallback rows (`SiftProjTopK`), using
//!   PG_TRY-guarded `SiftMemTracker` hooks for work_mem budget enforcement.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_topk_mem_alloc, sift_f2e_pg_topk_mem_end, sift_f2e_pg_topk_mem_new,
    sift_f2e_pg_topk_mem_pressure, sift_f2e_pg_topk_mem_would_exceed,
};
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use crate::agg_exec_f2_ffi::f2_proj::{
    CSiftCell, CSiftProjColumns, CSiftProjSpec, SIFT_CELL_F8, SIFT_CELL_STR, SIFT_PROJ_MAX_COLS,
};
use crate::f2e_f2agg_ffi::{PG_MAX_ALLOC_SIZE, host_alloc_in, host_free_ptr, pg_f8_cmp};
use sift_abi::SiftErrBuf;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_MEM_EXACT_BLOCK;
const SIFT_MEM_HARD: u32 = 2;

/// C-ABI mirror of `SiftProjNextFn`.
pub type SiftProjNextFn =
    Option<unsafe extern "C" fn(*mut c_void, *mut u64, *mut *const CSiftCell) -> bool>;

/// C-ABI mirror of `SiftProjStream` (`src/col/f2/agg/proj/merge.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjStream {
    pub next: SiftProjNextFn,
    pub arg: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct Head {
    src: CSiftProjStream,
    tid: u64,
    row: *const CSiftCell,
}

/// Opaque C struct `SiftProjMerge` (`src/col/f2/agg/proj/merge.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftProjMerge {
    spec: *const CSiftProjSpec,
    cols: *const CSiftProjColumns,
    limit: i64,
    given: i64,
    head: *mut Head,
    n: c_int,
    cap: c_int,
    advance: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct Kept {
    tid: u64,
    cell: *mut CSiftCell,
    stale: bool,
}

/// Opaque C struct `SiftProjTopK` (`src/col/f2/agg/proj/merge.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftProjTopK {
    mem_handle: *mut c_void,
    over: bool,
    spec: *const CSiftProjSpec,
    cols: *const CSiftProjColumns,
    ncols: c_int,
    limit: i64,
    kept: *mut Kept,
    n: c_int,
    cap: c_int,
    sorted: bool,
    next: c_int,
}

#[cfg(feature = "testing")]
#[allow(unused_imports)]
use crate::pg::externs::sift_f2e_pg_totals_phase_visit;

#[cfg(feature = "testing")]
#[inline]
fn proj_phase_visit(which: c_int) {
    // SAFETY: pure counter increment under `SIFT_TESTING`, never throws.
    unsafe { sift_f2e_pg_totals_phase_visit(which) };
}

#[cfg(not(feature = "testing"))]
#[inline]
fn proj_phase_visit(_which: c_int) {}

#[inline]
unsafe fn value_cmp(kind: u32, a: &CSiftCell, b: &CSiftCell) -> i32 {
    if kind == SIFT_CELL_F8 {
        return pg_f8_cmp(a.f, b.f);
    }
    if kind == SIFT_CELL_STR {
        let sa = if a.slen == 0 {
            &[][..]
        } else {
            // SAFETY: `a.s` is valid for `a.slen` bytes.
            unsafe { slice::from_raw_parts(a.s.cast::<u8>(), a.slen as usize) }
        };
        let sb = if b.slen == 0 {
            &[][..]
        } else {
            // SAFETY: `b.s` is valid for `b.slen` bytes.
            unsafe { slice::from_raw_parts(b.s.cast::<u8>(), b.slen as usize) }
        };
        return match sa.cmp(sb) {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        };
    }
    match a.i.cmp(&b.i) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

unsafe fn proj_order_cmp(
    spec: *const CSiftProjSpec,
    cols: *const CSiftProjColumns,
    a: *const CSiftCell,
    b: *const CSiftCell,
) -> i32 {
    // SAFETY: `spec` and `cols` are valid for the lifetime of merge/topk.
    let sp = unsafe { &*spec };
    // SAFETY: `cols` is valid.
    let cl = unsafe { &*cols };
    let nkeys = sp.nkeys.clamp(0, SIFT_PROJ_MAX_COLS as c_int) as usize;
    for k in 0..nkeys {
        let key = &sp.key[k];
        let leaf = key.leaf as usize;
        // SAFETY: `a` and `b` hold cells for every leaf of the relation.
        let x = unsafe { &*a.add(leaf) };
        // SAFETY: `b` holds cells for every leaf of the relation.
        let y = unsafe { &*b.add(leaf) };
        if x.isnull || y.isnull {
            if x.isnull == y.isnull {
                continue;
            }
            return if x.isnull == key.nulls_first { -1 } else { 1 };
        }
        // SAFETY: `leaf < cl.n` within `cl.col`.
        let kind = unsafe { (*cl.col.add(leaf)).kind };
        // SAFETY: `x` and `y` are valid non-null cells of `kind`.
        let r = unsafe { value_cmp(kind, x, y) };
        if r != 0 {
            return if key.desc { -r } else { r };
        }
    }
    0
}

#[inline]
unsafe fn head_before(m: &SiftProjMerge, a: &Head, b: &Head) -> bool {
    // SAFETY: `m.spec`, `m.cols`, `a.row`, `b.row` are valid.
    let c = unsafe { proj_order_cmp(m.spec, m.cols, a.row, b.row) };
    c < 0 || (c == 0 && a.tid < b.tid)
}

/// Allocates a new `SiftProjMerge` in `CurrentMemoryContext` (`sift_proj_merge_new`).
///
/// # Safety
/// `spec` and `cols` must outlive the returned `SiftProjMerge`.
pub(crate) unsafe fn sift_proj_merge_new(
    spec: *const CSiftProjSpec,
    cols: *const CSiftProjColumns,
    limit: i64,
    capacity: c_int,
) -> *mut SiftProjMerge {
    proj_phase_visit(22);
    // SAFETY: allocates `SiftProjMerge` in `CurrentMemoryContext`.
    let m = unsafe { host_alloc_in(ptr::null_mut(), size_of::<SiftProjMerge>(), 8, true) }
        .cast::<SiftProjMerge>();
    if m.is_null() {
        return ptr::null_mut();
    }
    let cap = capacity.max(0);
    // SAFETY: allocates heap array for `cap.max(1)` heads.
    let head = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            (cap.max(1) as usize) * size_of::<Head>(),
            8,
            false,
        )
    }
    .cast::<Head>();
    // SAFETY: `m` is valid writable memory.
    unsafe {
        *m = SiftProjMerge {
            spec,
            cols,
            limit,
            given: 0,
            head,
            n: 0,
            cap,
            advance: false,
        };
    }
    m
}

/// Pushes an already-primed stream head into `SiftProjMerge` (called by C trampoline `sift_proj_merge_add`).
///
/// # Safety
/// `m` must be valid with `m.n < m.cap`; `row` must remain valid until the head advances.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_merge_push(
    m: *mut SiftProjMerge,
    src: CSiftProjStream,
    tid: u64,
    row: *const CSiftCell,
) {
    proj_phase_visit(23);
    if m.is_null() {
        return;
    }
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    if mr.n >= mr.cap || mr.head.is_null() {
        return;
    }
    let h = Head { src, tid, row };
    let mut i = mr.n as usize;
    mr.n += 1;
    while i > 0 {
        let p = (i - 1) / 2;
        // SAFETY: `p < i < mr.cap` within `mr.head`.
        let parent = unsafe { *mr.head.add(p) };
        // SAFETY: `mr`, `h`, and `parent` are valid.
        if !unsafe { head_before(mr, &h, &parent) } {
            break;
        }
        // SAFETY: `i < mr.cap`.
        unsafe { *mr.head.add(i) = parent };
        i = p;
    }
    // SAFETY: `i < mr.cap`.
    unsafe { *mr.head.add(i) = h };
}

/// Step 1 of control-flow-inverted `sift_proj_merge_next`:
/// returns `0` (done/empty), `1` (yield current head immediately — no advance needed),
/// or `2` (caller must invoke `src_out.next(...)` in C and then call `sift_rs_proj_merge_advance`).
///
/// # Safety
/// `m` and `src_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_merge_step(
    m: *mut SiftProjMerge,
    src_out: *mut CSiftProjStream,
) -> c_int {
    if m.is_null() {
        return 0;
    }
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    if mr.n == 0 || (mr.limit >= 0 && mr.given >= mr.limit) {
        return 0;
    }
    if mr.advance {
        // SAFETY: `mr.n > 0` so `mr.head[0]` is valid.
        if !src_out.is_null() {
            // SAFETY: `src_out` is valid writable memory.
            unsafe { *src_out = (*mr.head).src };
        }
        return 2;
    }
    1
}

/// Step 2 of control-flow-inverted `sift_proj_merge_next`: restores heap after C called `src.next`.
///
/// # Safety
/// `m` must be valid with `m.n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_merge_advance(
    m: *mut SiftProjMerge,
    has_row: bool,
    tid: u64,
    row: *const CSiftCell,
) {
    if m.is_null() {
        return;
    }
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    mr.advance = false;
    if mr.n <= 0 || mr.head.is_null() {
        return;
    }
    // SAFETY: `mr.head[0]` is valid.
    let mut h = unsafe { *mr.head };
    if has_row {
        h.tid = tid;
        h.row = row;
    } else {
        mr.n -= 1;
        // SAFETY: `mr.n` is the previous last element index.
        h = unsafe { *mr.head.add(mr.n as usize) };
    }
    let n = mr.n as usize;
    let mut i = 0usize;
    while i < n / 2 {
        let mut child = i * 2 + 1;
        if child + 1 < n {
            // SAFETY: `child` and `child + 1` are both `< n` within `mr.head`.
            if unsafe { head_before(mr, &*mr.head.add(child + 1), &*mr.head.add(child)) } {
                child += 1;
            }
        }
        // SAFETY: `child < n`.
        let ch = unsafe { *mr.head.add(child) };
        // SAFETY: `ch` and `h` are valid.
        if !unsafe { head_before(mr, &ch, &h) } {
            break;
        }
        // SAFETY: `i < n`.
        unsafe { *mr.head.add(i) = ch };
        i = child;
    }
    if n > 0 {
        // SAFETY: `i < n`.
        unsafe { *mr.head.add(i) = h };
    }
}

/// Step 3 of control-flow-inverted `sift_proj_merge_next`: yields current head and increments `given`.
///
/// # Safety
/// `m`, `tid`, and `row` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_merge_take(
    m: *mut SiftProjMerge,
    tid: *mut u64,
    row: *mut *const CSiftCell,
) -> bool {
    if m.is_null() {
        return false;
    }
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    mr.advance = true;
    if mr.n == 0 || mr.head.is_null() {
        return false;
    }
    // SAFETY: `mr.head[0]` is valid.
    let top = unsafe { *mr.head };
    // SAFETY: `tid` and `row` are valid writable pointers.
    unsafe {
        *tid = top.tid;
        *row = top.row;
    }
    mr.given += 1;
    true
}

/// Returns the `arg` of the current head source (`sift_proj_merge_source`).
///
/// # Safety
/// `m` must be valid with `m.n > 0`.
pub unsafe fn sift_proj_merge_source(m: *const SiftProjMerge) -> *mut c_void {
    if m.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `m` is valid and `m.n > 0`.
    let mr = unsafe { &*m };
    if mr.n <= 0 || mr.head.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `mr.head[0]` is valid.
    unsafe { (*mr.head).src.arg }
}

/// Frees a `SiftProjMerge` (`sift_proj_merge_free`).
///
/// # Safety
/// `m` must be null or returned by `sift_proj_merge_new`.
pub unsafe fn sift_proj_merge_free(m: *mut SiftProjMerge) {
    if m.is_null() {
        return;
    }
    // SAFETY: `m` is non-null.
    let head = unsafe { (*m).head };
    // SAFETY: both `head` and `m` were host-allocated.
    unsafe {
        host_free_ptr(head.cast::<c_void>());
        host_free_ptr(m.cast::<c_void>());
    }
}

// ============================================================================
// Bounded Top-K heap (`SiftProjTopK`)
// ============================================================================

#[inline]
const fn maxalign(bytes: usize) -> usize {
    (bytes + 7) & !7
}

#[inline]
const fn allocation_growth(bytes: usize) -> usize {
    let g = maxalign(bytes).saturating_add(128);
    if g > SIFT_MEM_EXACT_BLOCK {
        g
    } else {
        SIFT_MEM_EXACT_BLOCK
    }
}

#[inline]
unsafe fn kept_cmp(t: &SiftProjTopK, a: &Kept, b: &Kept) -> i32 {
    // SAFETY: `t.spec`, `t.cols`, `a.cell`, `b.cell` are valid.
    let c = unsafe { proj_order_cmp(t.spec, t.cols, a.cell, b.cell) };
    if c != 0 {
        return c;
    }
    match a.tid.cmp(&b.tid) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

#[inline]
unsafe fn kept_worse(t: &SiftProjTopK, a: &Kept, b: &Kept) -> bool {
    // SAFETY: delegates to `kept_cmp`.
    unsafe { kept_cmp(t, a, b) > 0 }
}

unsafe fn kept_heap_sift_down(heap: *mut Kept, mut i: usize, n: usize, t: &SiftProjTopK) {
    // SAFETY: `i < n`.
    let item = unsafe { *heap.add(i) };
    loop {
        let mut child = i * 2 + 1;
        if child >= n {
            break;
        }
        // SAFETY: `child < n`; when `child + 1 < n`, both are valid.
        if child + 1 < n && unsafe { kept_worse(t, &*heap.add(child + 1), &*heap.add(child)) } {
            child += 1;
        }
        // SAFETY: `child < n`.
        let ch = unsafe { *heap.add(child) };
        // SAFETY: `ch` and `item` are valid.
        if !unsafe { kept_worse(t, &ch, &item) } {
            break;
        }
        // SAFETY: `i < n`.
        unsafe { *heap.add(i) = ch };
        i = child;
    }
    // SAFETY: `i < n`.
    unsafe { *heap.add(i) = item };
}

unsafe fn kept_heap_push(heap: *mut Kept, mut i: usize, item: Kept, t: &SiftProjTopK) {
    while i > 0 {
        let p = (i - 1) / 2;
        // SAFETY: `p < i` within `heap`.
        let parent = unsafe { *heap.add(p) };
        // SAFETY: `item` and `parent` are valid.
        if !unsafe { kept_worse(t, &item, &parent) } {
            break;
        }
        // SAFETY: `i` is within capacity.
        unsafe { *heap.add(i) = parent };
        i = p;
    }
    // SAFETY: `i` is within capacity.
    unsafe { *heap.add(i) = item };
}

unsafe fn kept_copy(
    t: &SiftProjTopK,
    tid: u64,
    row: *const CSiftCell,
    bytes: usize,
    stale: bool,
) -> Option<Kept> {
    proj_phase_visit(25);
    // SAFETY: PG_TRY-guarded tracked allocation in `t.mem_handle`.
    let cell = unsafe {
        sift_f2e_pg_topk_mem_alloc(
            t.mem_handle,
            bytes,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
    .cast::<CSiftCell>();
    if cell.is_null() {
        return None;
    }
    let ncols = t.ncols.max(0) as usize;
    // SAFETY: `cell` has `bytes >= ncols * size_of::<CSiftCell>()`; `row` has `ncols` cells.
    unsafe {
        ptr::copy_nonoverlapping(row, cell, ncols);
    }
    // SAFETY: `next` starts right after the `ncols` cells.
    let mut next = unsafe { cell.add(ncols) }.cast::<u8>();
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let dst = unsafe { &mut *cell.add(c) };
        // SAFETY: `c < ncols`.
        let src = unsafe { &*row.add(c) };
        dst.xp = ptr::null();
        dst.xplen = 0;
        if !src.isnull && !src.s.is_null() {
            let slen = src.slen as usize;
            if slen > 0 {
                // SAFETY: `bytes` accounted for all `slen` bytes; `src.s` is valid for `slen`.
                unsafe {
                    ptr::copy_nonoverlapping(src.s.cast::<u8>(), next, slen);
                }
            }
            dst.s = next.cast::<core::ffi::c_char>();
            // SAFETY: advancing within the allocated block.
            next = unsafe { next.add(slen) };
        }
    }
    Some(Kept { tid, cell, stale })
}

/// Allocates a new `SiftProjTopK` (`sift_proj_topk_new`).
///
/// # Safety
/// `spec` and `cols` must outlive the returned `SiftProjTopK`.
pub unsafe fn sift_proj_topk_new(
    spec: *const CSiftProjSpec,
    cols: *const CSiftProjColumns,
    ncols: c_int,
    limit: i64,
) -> *mut SiftProjTopK {
    // SAFETY: allocates `SiftProjTopK` in `CurrentMemoryContext`.
    let t = unsafe { host_alloc_in(ptr::null_mut(), size_of::<SiftProjTopK>(), 8, true) }
        .cast::<SiftProjTopK>();
    if t.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: PG_TRY-guarded C helper allocates and initializes `SiftMemTracker`.
    let mem_handle = unsafe { sift_f2e_pg_topk_mem_new(SiftErrBuf::uninit_header().as_mut_ptr()) };
    // SAFETY: `t` is valid writable memory.
    unsafe {
        *t = SiftProjTopK {
            mem_handle,
            over: mem_handle.is_null(),
            spec,
            cols,
            ncols,
            limit,
            kept: ptr::null_mut(),
            n: 0,
            cap: 0,
            sorted: false,
            next: 0,
        };
    }
    t
}

/// Adds an unordered fallback row to `SiftProjTopK` (`sift_proj_topk_add`).
///
/// # Safety
/// `t` and `row` (`t.ncols` cells) must be valid pointers.
pub(crate) unsafe fn sift_proj_topk_add(
    t: *mut SiftProjTopK,
    tid: u64,
    row: *const CSiftCell,
    stale: bool,
) -> bool {
    proj_phase_visit(24);
    if t.is_null() || row.is_null() {
        return false;
    }
    // SAFETY: `t` is valid.
    let tr = unsafe { &mut *t };
    if tr.over || tr.limit == 0 {
        return !tr.over;
    }
    let replace = i64::from(tr.n) == tr.limit;
    let probe = Kept {
        tid,
        cell: row.cast_mut(),
        stale,
    };
    if replace {
        // SAFETY: `tr.n > 0`, so `tr.kept[0]` is valid.
        if unsafe { kept_cmp(tr, &probe, &*tr.kept) } >= 0 {
            return true;
        }
    }
    let grow = !replace && tr.n == tr.cap;
    let cap = if grow {
        (tr.cap as usize).saturating_mul(2).max(16)
    } else {
        tr.cap as usize
    };
    let ncols = tr.ncols.max(0) as usize;
    let mut bytes = ncols * size_of::<CSiftCell>();
    for c in 0..ncols {
        // SAFETY: `c < ncols` within `row`.
        let rc = unsafe { &*row.add(c) };
        if !rc.isnull && !rc.s.is_null() {
            bytes = bytes.saturating_add(rc.slen as usize);
        }
    }
    let extra = allocation_growth(bytes).saturating_add(if grow {
        allocation_growth(cap.saturating_mul(size_of::<Kept>()))
    } else {
        0
    });
    if bytes > PG_MAX_ALLOC_SIZE || cap > PG_MAX_ALLOC_SIZE / size_of::<Kept>() {
        tr.over = true;
        return false;
    }
    // SAFETY: PG_TRY-guarded memory budget check.
    if unsafe { sift_f2e_pg_topk_mem_would_exceed(tr.mem_handle, extra) } {
        tr.over = true;
        return false;
    }
    if grow {
        // SAFETY: PG_TRY-guarded tracked allocation in `tr.mem_handle`.
        let next = unsafe {
            sift_f2e_pg_topk_mem_alloc(
                tr.mem_handle,
                cap * size_of::<Kept>(),
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        }
        .cast::<Kept>();
        if next.is_null() {
            tr.over = true;
            return false;
        }
        if !tr.kept.is_null() {
            if tr.n > 0 {
                // SAFETY: `tr.kept` and `next` are disjoint; copies `tr.n` entries.
                unsafe { ptr::copy_nonoverlapping(tr.kept, next, tr.n as usize) };
            }
            // SAFETY: frees old `tr.kept`.
            unsafe { host_free_ptr(tr.kept.cast::<c_void>()) };
        }
        tr.kept = next;
        tr.cap = cap as c_int;
    }
    // SAFETY: copies `row` into tracked allocation.
    let Some(copied) = (unsafe { kept_copy(tr, tid, row, bytes, stale) }) else {
        tr.over = true;
        return false;
    };
    if replace {
        // SAFETY: `tr.kept[0].cell` was allocated by `kept_copy`.
        unsafe { host_free_ptr((*tr.kept).cell.cast::<c_void>()) };
        // SAFETY: `tr.kept[0]` is valid.
        unsafe { *tr.kept = copied };
        // SAFETY: `tr.n > 0` within `tr.kept`.
        unsafe { kept_heap_sift_down(tr.kept, 0, tr.n as usize, tr) };
    } else {
        let idx = tr.n as usize;
        tr.n += 1;
        // SAFETY: `idx < tr.cap` within `tr.kept`.
        unsafe { kept_heap_push(tr.kept, idx, copied, tr) };
    }
    // SAFETY: PG_TRY-guarded pressure check.
    tr.over = unsafe { sift_f2e_pg_topk_mem_pressure(tr.mem_handle, true) } == SIFT_MEM_HARD;
    !tr.over
}

/// Checks whether `(tid, row)` can enter `SiftProjTopK` (`sift_proj_topk_accepts`).
///
/// # Safety
/// `t` and `row` must be valid pointers.
pub unsafe fn sift_proj_topk_accepts(
    t: *const SiftProjTopK,
    tid: u64,
    row: *const CSiftCell,
) -> bool {
    if t.is_null() || row.is_null() {
        return false;
    }
    // SAFETY: `t` is valid.
    let tr = unsafe { &*t };
    if tr.limit == 0 {
        return false;
    }
    if tr.limit < 0 || i64::from(tr.n) < tr.limit {
        return true;
    }
    let probe = Kept {
        tid,
        cell: row.cast_mut(),
        stale: false,
    };
    // SAFETY: `tr.n == tr.limit > 0`, so `tr.kept[0]` is valid.
    unsafe { kept_cmp(tr, &probe, &*tr.kept) < 0 }
}

/// Returns the current worst kept row when full, or null (`sift_proj_topk_worst`).
///
/// # Safety
/// `t` must be valid.
pub unsafe fn sift_proj_topk_worst(t: *const SiftProjTopK) -> *const CSiftCell {
    if t.is_null() {
        return ptr::null();
    }
    // SAFETY: `t` is valid.
    let tr = unsafe { &*t };
    if tr.limit > 0 && i64::from(tr.n) == tr.limit && !tr.kept.is_null() {
        // SAFETY: `tr.kept[0]` is valid.
        unsafe { (*tr.kept).cell }
    } else {
        ptr::null()
    }
}

/// Returns whether the last yielded row from `sift_proj_topk_stream` was stale (`sift_proj_topk_stale`).
///
/// # Safety
/// `t` must be valid.
pub unsafe fn sift_proj_topk_stale(t: *const SiftProjTopK) -> bool {
    if t.is_null() {
        return false;
    }
    // SAFETY: `t` is valid.
    let tr = unsafe { &*t };
    if tr.next > 0 && !tr.kept.is_null() {
        // SAFETY: `tr.next - 1 < tr.n` within `tr.kept`.
        unsafe { (*tr.kept.add((tr.next - 1) as usize)).stale }
    } else {
        false
    }
}

/// Yields the next sorted row from `SiftProjTopK` (`SiftProjStream::next`).
///
/// # Safety
/// `arg`, `tid`, and `row` must be valid pointers.
unsafe extern "C" fn topk_stream_next(
    arg: *mut c_void,
    tid: *mut u64,
    row: *mut *const CSiftCell,
) -> bool {
    let t = arg.cast::<SiftProjTopK>();
    if t.is_null() {
        return false;
    }
    // SAFETY: `t` is valid.
    let tr = unsafe { &mut *t };
    if tr.next >= tr.n || tr.kept.is_null() {
        return false;
    }
    // SAFETY: `tr.next < tr.n` within `tr.kept`.
    let k = unsafe { *tr.kept.add(tr.next as usize) };
    tr.next += 1;
    // SAFETY: `tid` and `row` are valid writable pointers.
    unsafe {
        *tid = k.tid;
        *row = k.cell;
    }
    true
}

/// Sorts the kept rows in place and returns a `SiftProjStream` over them (`sift_proj_topk_stream`).
///
/// # Safety
/// `t` must be valid.
pub unsafe fn sift_proj_topk_stream(t: *mut SiftProjTopK) -> CSiftProjStream {
    if !t.is_null() {
        // SAFETY: `t` is valid.
        let tr = unsafe { &mut *t };
        if !tr.sorted {
            if tr.n > 1 && !tr.kept.is_null() {
                let spec = tr.spec;
                let cols = tr.cols;
                // SAFETY: `tr.kept` holds `tr.n` valid `Kept` entries.
                let slice_kept = unsafe { slice::from_raw_parts_mut(tr.kept, tr.n as usize) };
                slice_kept.sort_unstable_by(|a, b| {
                    // SAFETY: `spec`, `cols`, `a.cell`, `b.cell` are valid.
                    let c = unsafe { proj_order_cmp(spec, cols, a.cell, b.cell) };
                    match c.cmp(&0) {
                        Ordering::Equal => a.tid.cmp(&b.tid),
                        ord => ord,
                    }
                });
            }
            tr.sorted = true;
        }
    }
    CSiftProjStream {
        next: Some(topk_stream_next),
        arg: t.cast::<c_void>(),
    }
}

/// Releases the memory tracker and frees `SiftProjTopK` (`sift_proj_topk_free`).
///
/// # Safety
/// `t` must be null or returned by `sift_proj_topk_new`.
pub unsafe fn sift_proj_topk_free(t: *mut SiftProjTopK) {
    if t.is_null() {
        return;
    }
    // SAFETY: `t` is non-null.
    let mem_handle = unsafe { (*t).mem_handle };
    if !mem_handle.is_null() {
        // SAFETY: ends and frees the PG `SiftMemTracker`.
        unsafe { sift_f2e_pg_topk_mem_end(mem_handle) };
    }
    // SAFETY: frees `t`.
    unsafe { host_free_ptr(t.cast::<c_void>()) };
}
