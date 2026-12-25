//! Live Rust engine for `SiftBlockSort` (`src/agg/order/bsort.h`), replacing
//! `src/agg/order/bsort.c` (736 LOC).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_planner::r3_order::{
    BSORT_EXACT_BLOCK, BSORT_INIT_ARENA, BSORT_INIT_ENTRIES, BSORT_K0_NULL_FLAG, BSORT_LEN_MASK,
    BSORT_TAPE_BYTES, bsort_bytes_cmp_slices, bsort_bytes_prefix_k0, bsort_clamp_budget, maxalign,
};

use crate::c_host::sift_host_buffile_close;

use super::bsort_merge::{
    bsort_heap_free_runs, bsort_merge_runs, bsort_spill_current_run, bsort_tape_close,
    bsort_try_prune_bound,
};
use super::bsort_sort::bsort_sort_in_memory;
use crate::r3_core_ffi::st_try;
use crate::r3_f1_ws_ffi::scan::check_status;

pub const SIFT_PAR_MAX_THREADS: usize = 256;

pub const BSORT_PHASE_GROW_RUN_BUFFER: u32 = 0;
pub const BSORT_PHASE_RUN_ROOM: u32 = 1;
pub const BSORT_PHASE_FINISH_RUN: u32 = 2;
pub const BSORT_PHASE_WRITE_RUN_RECORD: u32 = 3;
pub const BSORT_PHASE_SPILL_CURRENT_RUN: u32 = 4;
pub const BSORT_PHASE_ROW_BUFFER: u32 = 5;
pub const BSORT_PHASE_HEAP_INIT_RUNS: u32 = 6;
pub const BSORT_PHASE_MERGE_GROUP: u32 = 7;
pub const BSORT_PHASE_MATERIALIZE_RANDOM: u32 = 8;
pub const BSORT_PHASE_MERGE_RUNS: u32 = 9;
pub const BSORT_PHASE_READ_RANDOM_ROW: u32 = 10;

pub type SiftBsRawCmp = unsafe extern "C" fn(
    a: *const u8,
    alen: u32,
    ak0: u64,
    b: *const u8,
    blen: u32,
    bk0: u64,
    arg: *mut c_void,
) -> c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftBsStats {
    pub initial_runs: u64,
    pub peak_headers: u64,
    pub fan: u64,
    pub budget: u64,
    pub peak_bytes: u64,
    pub input_buffer: u64,
    pub run_comparisons: u64,
    pub merge_comparisons: u64,
    pub merge_rows: u64,
    pub run_bytes: u64,
    pub written: u64,
    pub read: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsEntry {
    pub k0: u64,
    pub off: u64,
    pub len_flags: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsRun {
    pub fileno: c_int,
    pub offset: i64,
    pub nrows: u64,
    pub bytes: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct BsTape {
    pub data: *mut HostBufFile,
    pub headers: *mut HostBufFile,
    pub nruns: u64,
}

impl Default for BsTape {
    fn default() -> Self {
        Self {
            data: ptr::null_mut(),
            headers: ptr::null_mut(),
            nruns: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct BsMergeRun {
    pub run: BsRun,
    pub buf: *mut u8,
    pub buf_cap: u32,
    pub buf_pos: u32,
    pub buf_len: u32,
    pub cur_k0: u64,
    pub cur_len_flags: u32,
    pub cur_row: *mut u8,
    pub cur_cap: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsRandPos {
    pub idx: u64,
    pub eof: bool,
    pub prev_fileno: c_int,
    pub prev_offset: i64,
    pub last_fileno: c_int,
    pub last_offset: i64,
    pub next_fileno: c_int,
    pub next_offset: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsRandHdr {
    pub prev_fileno: i32,
    pub len: u32,
    pub prev_offset: i64,
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftBlockSort {
    pub cx: *mut c_void,
    pub tuple_ctx: *mut c_void,
    pub budget: u64,
    pub run_rows: u32,
    pub stats: CSiftBsStats,
    pub bound: i64,
    pub random_access: bool,
    pub parallel_safe: bool,
    pub is_tuple: bool,
    pub finished: bool,

    pub raw_cmp: Option<SiftBsRawCmp>,
    pub raw_arg: *mut c_void,

    pub entries: *mut BsEntry,
    pub nrows: u64,
    pub entries_cap: u64,
    pub arena: *mut u8,
    pub arena_used: u64,
    pub arena_cap: u64,

    pub tape: BsTape,
    pub output: BsRun,
    pub row_bytes: u32,
    pub spilled_bytes: u64,
    pub total_rows: u64,

    pub mruns: *mut BsMergeRun,
    pub nmruns: u32,
    pub heap: *mut u32,
    pub heap_n: u32,
    pub heap_pop_pending: bool,
    pub heap_top_run: u32,
    pub emitted: u64,

    pub rand_file: *mut HostBufFile,
    pub rpos: BsRandPos,
    pub rmark: BsRandPos,

    pub out_buf: *mut u8,
    pub out_cap: u32,
}

pub(super) use super::order_host::{
    sift_apc_bsort_alloc, sift_apc_bsort_buffile_create, sift_apc_bsort_buffile_tell,
    sift_apc_bsort_clear_slot, sift_apc_bsort_ctx_delete, sift_apc_bsort_ctx_mem,
    sift_apc_bsort_ctx_new, sift_apc_bsort_par_run, sift_apc_bsort_par_threads,
    sift_apc_bsort_par_usable, sift_apc_bsort_pfree, sift_apc_bsort_phase_visit,
    sift_apc_bsort_put_slot_extract, sift_apc_bsort_store_slot, sift_apc_bsort_tuple_cmp,
    sift_apc_bsort_tuple_free, sift_apc_bsort_tuple_init,
};

#[inline]
pub(super) unsafe fn bsort_memory(s: &mut CSiftBlockSort) -> u64 {
    // SAFETY: `s.cx` is a valid PG MemoryContext.
    let used = unsafe { sift_apc_bsort_ctx_mem(s.cx) };
    if used > s.stats.peak_bytes {
        s.stats.peak_bytes = used;
    }
    used
}

#[inline]
pub(super) unsafe fn bsort_fits(s: &mut CSiftBlockSort, extra: u64) -> bool {
    let tape = if s.tape.data.is_null() {
        BSORT_TAPE_BYTES
    } else {
        0
    };
    // SAFETY: `s.cx` is valid.
    let used = unsafe { bsort_memory(s) };
    used.saturating_add(extra)
        .saturating_add(tape)
        .saturating_add(BSORT_EXACT_BLOCK)
        <= s.budget
}

#[inline]
pub(super) unsafe fn bsort_alloc_in_cx(
    s: &mut CSiftBlockSort,
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    let mut out: *mut c_void = ptr::null_mut();
    // SAFETY: `s.cx` is valid; C wrapper catches PG OOM inside `SIFT_HOST_TRY`.
    check_status(unsafe { sift_apc_bsort_alloc(s.cx, bytes, zero, &mut out, err) })?;
    // SAFETY: update peak bytes after allocation.
    let _ = unsafe { bsort_memory(s) };
    Ok(out.cast::<u8>())
}

#[inline]
pub(super) unsafe fn bsort_compare_rows(
    s: &mut CSiftBlockSort,
    a: *const u8,
    alen_flags: u32,
    ak0: u64,
    b: *const u8,
    blen_flags: u32,
    bk0: u64,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    if s.is_tuple {
        let mut c: c_int = 0;
        // SAFETY: `tuple_ctx` and row pointers are valid; comparator runs in `SIFT_HOST_TRY`.
        check_status(unsafe {
            sift_apc_bsort_tuple_cmp(
                s.tuple_ctx,
                a,
                ak0,
                (alen_flags & BSORT_K0_NULL_FLAG) != 0,
                b,
                bk0,
                (blen_flags & BSORT_K0_NULL_FLAG) != 0,
                &mut c,
                err,
            )
        })?;
        return Ok(c);
    }
    let Some(cmp) = s.raw_cmp else {
        return Ok(0);
    };
    // SAFETY: `raw_cmp` is a pure-C comparator over `a` and `b`.
    let c = unsafe {
        cmp(
            a,
            alen_flags & BSORT_LEN_MASK,
            ak0,
            b,
            blen_flags & BSORT_LEN_MASK,
            bk0,
            s.raw_arg,
        )
    };
    Ok(c)
}

unsafe fn grow_run_buffer(
    s: &mut CSiftBlockSort,
    old: *mut u8,
    used: usize,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_GROW_RUN_BUFFER) };
    // SAFETY: allocates new buffer in `s.cx`.
    let buf = unsafe { bsort_alloc_in_cx(s, bytes, false, err) }?;
    if !old.is_null() {
        if used > 0 {
            // SAFETY: `used <= bytes` and buffers do not overlap.
            unsafe { ptr::copy_nonoverlapping(old, buf, used) };
        }
        // SAFETY: frees old PG buffer.
        unsafe { sift_apc_bsort_pfree(old.cast::<c_void>()) };
    }
    Ok(buf)
}

unsafe fn run_room(
    s: &mut CSiftBlockSort,
    aligned: u64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_apc_bsort_phase_visit(BSORT_PHASE_RUN_ROOM) };
    if s.nrows > 0 && s.nrows >= u64::from(s.run_rows) {
        // SAFETY: spills current run when row cap reached.
        unsafe { bsort_spill_current_run(s, err) }?;
    }
    let (entries, arena) = loop {
        let mut extra = 0u64;
        let mut entries = s.entries_cap;
        let mut arena = s.arena_cap;
        if s.nrows == entries {
            entries = if entries != 0 {
                entries.saturating_mul(2)
            } else {
                BSORT_INIT_ENTRIES
            };
            extra = extra.saturating_add(entries.saturating_mul(size_of::<BsEntry>() as u64));
        }
        if s.arena_used.saturating_add(aligned) > arena {
            let grown = if s.nrows != 0 {
                arena.saturating_mul(2)
            } else {
                BSORT_INIT_ARENA
            };
            arena = s.arena_used.saturating_add(aligned).max(grown);
            extra = extra.saturating_add(arena);
        }
        if extra == 0 {
            return Ok(());
        }
        // SAFETY: checks memory fit.
        if s.nrows == 0 || unsafe { bsort_fits(s, extra) } {
            break (entries, arena);
        }
        // SAFETY: attempts in-memory Top-K compaction before spilling.
        if !unsafe { bsort_try_prune_bound(s, err) }? {
            // SAFETY: spills current run to disk tape.
            unsafe { bsort_spill_current_run(s, err) }?;
        }
    };
    if entries != s.entries_cap {
        // SAFETY: grows entries array.
        let next = unsafe {
            grow_run_buffer(
                s,
                s.entries.cast::<u8>(),
                (s.nrows as usize).saturating_mul(size_of::<BsEntry>()),
                (entries as usize).saturating_mul(size_of::<BsEntry>()),
                err,
            )
        }?;
        s.entries = next.cast::<BsEntry>();
        s.entries_cap = entries;
    }
    if arena != s.arena_cap {
        if s.nrows == 0 && !s.arena.is_null() {
            // SAFETY: frees empty arena before allocating a fresh one.
            unsafe { sift_apc_bsort_pfree(s.arena.cast::<c_void>()) };
            s.arena = ptr::null_mut();
        }
        // SAFETY: grows arena buffer.
        s.arena =
            unsafe { grow_run_buffer(s, s.arena, s.arena_used as usize, arena as usize, err) }?;
        s.arena_cap = arena;
    }
    Ok(())
}

pub(super) unsafe fn bsort_append_row(
    s: &mut CSiftBlockSort,
    k0: u64,
    len_flags: u32,
    data: *const u8,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let len = len_flags & BSORT_LEN_MASK;
    let aligned = maxalign(u64::from(len));
    if s.bound == 0 {
        return Ok(());
    }
    // SAFETY: ensures capacity in `entries` and `arena`.
    unsafe { run_room(s, aligned, err) }?;
    if len > 0 {
        // SAFETY: `arena_used + len <= arena_cap`.
        unsafe { ptr::copy_nonoverlapping(data, s.arena.add(s.arena_used as usize), len as usize) };
    }
    // SAFETY: `nrows < entries_cap`.
    unsafe {
        *s.entries.add(s.nrows as usize) = BsEntry {
            k0,
            off: s.arena_used,
            len_flags,
            pad: 0,
        };
    }
    s.nrows += 1;
    s.arena_used += aligned;
    if aligned as u32 > s.row_bytes {
        s.row_bytes = aligned as u32;
    }
    s.total_rows += 1;
    Ok(())
}

unsafe fn bsort_alloc_common(
    parent: *mut c_void,
    budget: u64,
    bound: i64,
    random_access: bool,
    parallel_safe: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftBlockSort, SiftStatus> {
    let mut cx: *mut c_void = ptr::null_mut();
    let mut run_rows: u32 = u32::MAX;
    // SAFETY: creates PG memory context inside `SIFT_HOST_TRY`.
    check_status(unsafe { sift_apc_bsort_ctx_new(parent, &mut cx, &mut run_rows, err) })?;
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: allocates zeroed `CSiftBlockSort` in `cx`.
    let st2 = unsafe { sift_apc_bsort_alloc(cx, size_of::<CSiftBlockSort>(), true, &mut raw, err) };
    if st2 != SiftStatus::Ok {
        // SAFETY: cleans up newly created context on OOM.
        unsafe { sift_apc_bsort_ctx_delete(cx) };
        return Err(st2);
    }
    let s = raw.cast::<CSiftBlockSort>();
    // SAFETY: `s` was just zero-allocated with size of `CSiftBlockSort`.
    let sr = unsafe { &mut *s };
    sr.cx = cx;
    sr.budget = bsort_clamp_budget(budget);
    sr.run_rows = run_rows;
    sr.bound = bound;
    sr.random_access = random_access;
    sr.parallel_safe = parallel_safe;
    Ok(s)
}

/// Pure-C raw byte comparator exported directly as `sift_bsort_bytes_cmp`.
///
/// # Safety
/// `a` must be readable for `alen` bytes and `b` for `blen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_bytes_cmp(
    a: *const u8,
    alen: u32,
    ak0: u64,
    b: *const u8,
    blen: u32,
    bk0: u64,
    _arg: *mut c_void,
) -> c_int {
    // SAFETY: caller guarantees `a` holds `alen as usize` readable elements when non-null.
    let sa = unsafe { crate::guard::opt_slice(a, alen as usize) };
    // SAFETY: caller guarantees `b` holds `blen as usize` readable elements when non-null.
    let sb = unsafe { crate::guard::opt_slice(b, blen as usize) };
    bsort_bytes_cmp_slices(sa, ak0, sb, bk0)
}

/// Begins a raw-byte `SiftBlockSort`.
///
/// # Safety
/// `parent`, `out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_bsort_begin_raw(
    parent: *mut c_void,
    budget: u64,
    bound: i64,
    random_access: bool,
    parallel_safe: bool,
    cmp: Option<SiftBsRawCmp>,
    cmp_arg: *mut c_void,
    out: *mut *mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates block sort in `parent`.
    match unsafe { bsort_alloc_common(parent, budget, bound, random_access, parallel_safe, err) } {
        Ok(s) => {
            // SAFETY: `s` is newly allocated.
            let sr = unsafe { &mut *s };
            sr.is_tuple = false;
            sr.raw_cmp = cmp;
            sr.raw_arg = cmp_arg;
            // SAFETY: `out` is writable.
            unsafe { *out = s };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Begins a tuple-mode `SiftBlockSort`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_bsort_begin_tuple(
    parent: *mut c_void,
    desc: *mut c_void,
    nkeys: c_int,
    attnos: *const i16,
    sortops: *const u32,
    collations: *const u32,
    nulls_first: *const bool,
    budget: u64,
    bound: i64,
    random_access: bool,
    out: *mut *mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates block sort in `parent`.
    let s = match unsafe { bsort_alloc_common(parent, budget, bound, random_access, false, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    // SAFETY: `s` is newly allocated.
    let sr = unsafe { &mut *s };
    sr.is_tuple = true;
    // SAFETY: initializes PG tuple comparator metadata inside `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_apc_bsort_tuple_init(
            sr.cx,
            desc,
            nkeys,
            attnos,
            sortops,
            collations,
            nulls_first,
            &mut sr.tuple_ctx,
            err,
        )
    };
    if st != SiftStatus::Ok {
        // SAFETY: deletes allocated memory context on error.
        unsafe { sift_apc_bsort_ctx_delete(sr.cx) };
        return st;
    }
    // SAFETY: `out` is writable.
    unsafe { *out = s };
    SiftStatus::Ok
}

/// Sets the Top-K bound on an unfinished `SiftBlockSort`.
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_set_bound(s: *mut CSiftBlockSort, bound: i64) {
    // SAFETY: `s` is valid.
    unsafe { (*s).bound = bound };
}

/// Appends a raw record to `SiftBlockSort`.
///
/// # Safety
/// `s`, `data` (if `len > 0`), and `err` must be valid.
pub(crate) unsafe fn sift_rs_bsort_put_raw(
    s: *mut CSiftBlockSort,
    k0: u64,
    data: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    // SAFETY: appends raw row.
    match unsafe { bsort_append_row(sr, k0, len & BSORT_LEN_MASK, data, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

/// Appends a byte-ordered record to `SiftBlockSort`.
///
/// # Safety
/// `s`, `data` (if `len > 0`), and `err` must be valid.
pub(crate) unsafe fn sift_rs_bsort_put_bytes(
    s: *mut CSiftBlockSort,
    data: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `data` holds `len as usize` readable elements when non-null.
    let bytes = unsafe { crate::guard::opt_slice(data, len as usize) };
    let k0 = bsort_bytes_prefix_k0(bytes);
    // SAFETY: forwards to raw put.
    unsafe { sift_rs_bsort_put_raw(s, k0, data, len, err) }
}

/// Appends a `TupleTableSlot` to a tuple-mode `SiftBlockSort`.
///
/// # Safety
/// `s`, `slot`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_bsort_put_slot(
    s: *mut CSiftBlockSort,
    slot: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    if sr.bound == 0 {
        return SiftStatus::Ok;
    }
    let mut k0 = 0u64;
    let mut flags = 0u32;
    let mut mt: *mut u8 = ptr::null_mut();
    let mut len = 0u32;
    // SAFETY: extracts `k0`/`flags` and copies MinimalTuple in `SIFT_HOST_TRY`.
    st_try!(unsafe {
        sift_apc_bsort_put_slot_extract(
            sr.tuple_ctx,
            sr.cx,
            slot,
            &mut k0,
            &mut flags,
            &mut mt,
            &mut len,
            err,
        )
    });
    // SAFETY: appends MinimalTuple bytes to arena.
    let res = unsafe { bsort_append_row(sr, k0, (len & BSORT_LEN_MASK) | flags, mt, err) };
    // SAFETY: frees temporary MinimalTuple copy.
    unsafe { sift_apc_bsort_pfree(mt.cast::<c_void>()) };
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => e,
    }
}

/// Finishes input and performs in-memory sort or external k-way merge.
///
/// # Safety
/// `s` and `err` must be valid.
pub(crate) unsafe fn sift_rs_bsort_finish(
    s: *mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    if sr.finished {
        return SiftStatus::Ok;
    }
    sr.finished = true;
    sr.emitted = 0;
    sr.rpos = BsRandPos::default();
    sr.rmark = BsRandPos::default();
    if sr.bound == 0 {
        sr.nrows = 0;
        sr.total_rows = 0;
        return SiftStatus::Ok;
    }
    if sr.tape.nruns == 0 {
        // SAFETY: sorts all rows in memory.
        if let Err(st) = unsafe { bsort_sort_in_memory(sr, err) } {
            return st;
        }
        if sr.bound > 0 && sr.nrows > (sr.bound as u64) {
            sr.nrows = sr.bound as u64;
        }
        sr.total_rows = sr.nrows;
        return SiftStatus::Ok;
    }
    if sr.nrows > 0 {
        // SAFETY: spills trailing run before merge.
        if let Err(st) = unsafe { bsort_spill_current_run(sr, err) } {
            return st;
        }
    }
    sr.stats.initial_runs = sr.tape.nruns;
    sr.stats.run_bytes = sr.spilled_bytes;
    sr.stats.budget = sr.budget;
    // SAFETY: updates peak memory.
    let _ = unsafe { bsort_memory(sr) };
    if !sr.entries.is_null() {
        // SAFETY: releases in-memory entry array before merge.
        unsafe { sift_apc_bsort_pfree(sr.entries.cast::<c_void>()) };
        sr.entries = ptr::null_mut();
        sr.entries_cap = 0;
    }
    if !sr.arena.is_null() {
        // SAFETY: releases in-memory arena before merge.
        unsafe { sift_apc_bsort_pfree(sr.arena.cast::<c_void>()) };
        sr.arena = ptr::null_mut();
        sr.arena_cap = 0;
        sr.arena_used = 0;
    }
    // SAFETY: merges all spilled runs.
    match unsafe { bsort_merge_runs(sr, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

/// Ends and frees a `SiftBlockSort`.
///
/// # Safety
/// `s` may be null or a valid `SiftBlockSort *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_end(s: *mut CSiftBlockSort) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` is non-null.
    let sr = unsafe { &mut *s };
    // SAFETY: frees merge buffers.
    unsafe { bsort_heap_free_runs(sr) };
    if !sr.tape.data.is_null() {
        // SAFETY: closes tape files.
        unsafe { bsort_tape_close(&mut sr.tape) };
    }
    if !sr.rand_file.is_null() {
        // SAFETY: closes random-access materialized file.
        unsafe { sift_host_buffile_close(sr.rand_file) };
    }
    if !sr.tuple_ctx.is_null() {
        // SAFETY: releases PG TupleDesc and comparator slots.
        unsafe { sift_apc_bsort_tuple_free(sr.tuple_ctx) };
    }
    let cx = sr.cx;
    // SAFETY: deletes owning memory context (which also frees `s`).
    unsafe { sift_apc_bsort_ctx_delete(cx) };
}

/// Returns pointer to `SiftBsStats` inside `s`.
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_stats(s: *const CSiftBlockSort) -> *const CSiftBsStats {
    // SAFETY: `s` is valid.
    unsafe { ptr::addr_of!((*s).stats) }
}

/// Returns whether `s` spilled any runs to disk.
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_spilled(s: *const CSiftBlockSort) -> bool {
    // SAFETY: `s` is valid.
    unsafe { (*s).tape.nruns > 0 }
}

/// Returns total row count in `s`.
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_nrows(s: *const CSiftBlockSort) -> u64 {
    // SAFETY: `s` is valid.
    unsafe { (*s).total_rows }
}

/// Returns total spilled bytes in `s`.
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_spilled_bytes(s: *const CSiftBlockSort) -> u64 {
    // SAFETY: `s` is valid.
    unsafe { (*s).spilled_bytes }
}
