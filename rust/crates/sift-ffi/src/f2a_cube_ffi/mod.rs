//! Live C-ABI cutover for `src/col/f2/cube/` backed by `sift-f2-cube` and
//! `sift-ffi::f2a_cube_ffi`.
//!
//! All host allocations, BufFile I/O, and PG callbacks go through `SIFT_HOST_TRY`
//! shims (`sift_host_*` and `sift_f2a_*` in `src/col/f2/cube/f2a_cube_pg.c`) so
//! zero `siglongjmp` unwinds ever cross a Rust stack frame.

pub mod abi;
pub mod absorbed;
pub mod api_build;
pub mod api_core;
pub mod api_io;
pub mod assemble;
pub mod assemble_em;
pub mod build;
pub mod build_end;
pub mod build_l1;
pub mod build_member;
pub mod build_preagg;
pub mod build_run;
pub mod build_time;
pub mod cube;
pub mod cubewire;
pub mod dayblock;
pub mod dayblock_emit;
pub mod dayblock_sparse;
pub mod delta;
pub mod dim;
pub mod dirty;
pub mod dirty_sub;
pub mod emit;
pub mod emit_stream;
pub mod ent_month;
pub mod ent_month_day;
pub mod ent_month_part;
pub mod ent_month_read;
pub mod evict;
pub mod evict_l1;
pub mod extrema;
pub mod heap;
pub mod inspect_sql;
pub mod join;
pub mod join_coal;
pub mod kept;
pub mod mask;
pub mod merge;
pub mod merge_par;
pub mod mpost;
pub mod mpost_read;
pub mod native_v3;
pub mod native_v3_read;
pub mod object;
pub mod object_excl;
pub mod opt_stream;
pub mod overlay;
pub mod pair_ckpt;
pub mod pair_ckpt_cow;
pub mod pairmap;
pub mod part_contrib;
pub mod part_contrib_codec;
pub mod pool;
pub mod refresh;
pub mod repair_plan;
pub mod ring_io;
pub mod route;
pub mod route_api;
pub mod route_parts;
pub mod row_delta;
pub mod sdict;
#[cfg(feature = "testing")]
pub mod test_harness;
pub mod topk;
pub mod wire;

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::flip5_agg_exec::{sift_host_alloc_huge, sift_host_realloc_huge};

/// Writes an error status and message into `err` if non-null.
#[inline]
pub(crate) fn set_err(err: *mut SiftErrBuf, status: SiftStatus, msg: &str) -> SiftStatus {
    // SAFETY: `err` is null or points to a writable `SiftErrBuf`.
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.set(status, msg, "", "");
    }
    status
}

/// Writes an error status, message, and hint into `err` if non-null.
#[inline]
pub(crate) fn set_err_hint(
    err: *mut SiftErrBuf,
    status: SiftStatus,
    msg: &str,
    hint: &str,
) -> SiftStatus {
    // SAFETY: `err` is null or points to a writable `SiftErrBuf`.
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.set(status, msg, "", hint);
    }
    status
}

/// Allocates `bytes` (at least 1) in `cx` (or `CurrentMemoryContext` when null).
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
#[inline]
pub(crate) unsafe fn palloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: `sift_host_alloc` wraps PG allocation in `SIFT_HOST_TRY`.
    unsafe {
        sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 8, zero, eb.as_mut_ptr()).cast::<u8>()
    }
}

/// Allocates `bytes` (at least 1) in `CurrentMemoryContext`.
#[inline]
pub(crate) unsafe fn palloc(bytes: usize, zero: bool) -> *mut u8 {
    // SAFETY: null `cx` selects `CurrentMemoryContext`.
    unsafe { palloc_in(ptr::null_mut(), bytes, zero) }
}

/// Reallocates `p` (or allocates if null) to `new_bytes` (at least 1).
///
/// # Safety
/// `p` must be null or a pointer previously allocated in PG `MemoryContext`.
#[inline]
pub(crate) unsafe fn repalloc_or_alloc(p: *mut c_void, new_bytes: usize) -> *mut u8 {
    if p.is_null() {
        // SAFETY: allocates in `CurrentMemoryContext`.
        unsafe { palloc(new_bytes, false) }
    } else {
        let mut eb = SiftErrBuf::uninit_header();
        // SAFETY: `sift_host_realloc` wraps PG `repalloc` in `SIFT_HOST_TRY`.
        unsafe {
            sift_host_realloc(p, ptr::null_mut(), new_bytes.max(1), eb.as_mut_ptr()).cast::<u8>()
        }
    }
}

/// Reallocates `p` in `cx` (or allocates in `cx` when null).
///
/// # Safety
/// `cx` must be null or a valid `MemoryContext`; `p` must be null or a PG allocation.
#[inline]
pub(crate) unsafe fn regrow_in(cx: *mut HostMemCtx, p: *mut c_void, new_bytes: usize) -> *mut u8 {
    if p.is_null() {
        // SAFETY: allocates in `cx`.
        unsafe { palloc_in(cx, new_bytes, false) }
    } else {
        let mut eb = SiftErrBuf::uninit_header();
        // SAFETY: `sift_host_realloc` wraps PG `repalloc` in `SIFT_HOST_TRY`.
        unsafe {
            sift_host_realloc(p, ptr::null_mut(), new_bytes.max(1), eb.as_mut_ptr()).cast::<u8>()
        }
    }
}

/// Frees a PG `MemoryContext` pointer (no-op when null).
///
/// # Safety
/// `p` must be null or a valid PG `palloc` pointer.
#[inline]
pub(crate) unsafe fn pfree(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` is non-null and owned by PG `MemoryContext`.
        unsafe { sift_host_free(p) };
    }
}

/// Allocates `bytes` (huge-capable) in `CurrentMemoryContext`.
#[inline]
pub(crate) unsafe fn palloc_huge(bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: `sift_host_alloc_huge` wraps PG huge allocation in `SIFT_HOST_TRY`.
    unsafe {
        sift_host_alloc_huge(ptr::null_mut(), bytes.max(1), 8, zero, eb.as_mut_ptr()).cast::<u8>()
    }
}

/// Reallocates `p` (huge-capable) to `new_bytes`.
///
/// # Safety
/// `p` must be a valid PG `MemoryContext` allocation.
#[inline]
pub(crate) unsafe fn repalloc_huge(p: *mut c_void, new_bytes: usize) -> *mut u8 {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: `sift_host_realloc_huge` wraps PG `repalloc_huge` in `SIFT_HOST_TRY`.
    unsafe { sift_host_realloc_huge(p, new_bytes.max(1), eb.as_mut_ptr()).cast::<u8>() }
}

/// Aligns `v` up to a multiple of 8 (PostgreSQL `TYPEALIGN(8, v)`).
#[inline]
pub(crate) const fn align8_u64(v: u64) -> u64 {
    (v + 7) & !7
}

/// Allocates a NUL-terminated `StringInfoDataC` with `cap` bytes in `CurrentMemoryContext`.
///
/// # Safety
/// Must be called with a valid PG `CurrentMemoryContext`.
#[inline]
pub(crate) unsafe fn stringinfo_new(cap: usize) -> abi::StringInfoDataC {
    // SAFETY: allocates StringInfo buffer.
    let data = unsafe { palloc(cap, false) }.cast::<core::ffi::c_char>();
    if !data.is_null() {
        // SAFETY: NUL-terminates empty StringInfo.
        unsafe { *data = 0 };
    }
    abi::StringInfoDataC {
        data,
        len: 0,
        maxlen: cap as i32,
        cursor: 0,
    }
}

/// Returns a zeroed empty `SiftScopeWriteC`.
#[inline]
pub(crate) fn empty_write() -> abi::SiftScopeWriteC {
    // SAFETY: `SiftScopeWriteC` is C-ABI POD and all-zero is valid.
    unsafe { core::mem::zeroed() }
}

/// Returns a `SiftScopeWriteC` with `append`, `arg`, and initial `len`.
#[inline]
pub(crate) fn writer_with_append(
    append: *const c_void,
    arg: *mut c_void,
    len: u64,
) -> abi::SiftScopeWriteC {
    let mut wr = empty_write();
    wr.append = append;
    wr.arg = arg;
    wr.len = len;
    wr
}

/// Returns an append-only `SiftScopeWriteC` wired to `pool`.
#[inline]
pub(crate) fn pool_append_writer(pool: *mut abi::SiftScopePoolC) -> abi::SiftScopeWriteC {
    writer_with_append(
        // SAFETY: returns the static `sift_scpool_write_cb` C callback pointer.
        unsafe { abi::sift_f2a_scpool_write_cb_fn() },
        pool.cast::<c_void>(),
        0,
    )
}

/// Returns a `SiftScopeWriteC` wired to `pool` (optionally with borrow callback).
#[inline]
pub(crate) fn pool_writer(
    pool: *mut abi::SiftScopePoolC,
    with_borrow: bool,
) -> abi::SiftScopeWriteC {
    let mut wr = pool_append_writer(pool);
    // SAFETY: returns the static `sift_scpool_read` C callback pointer.
    wr.read = unsafe { abi::sift_f2a_scpool_read_fn() };
    if with_borrow {
        // SAFETY: returns the static `sift_scpool_borrow` C callback pointer.
        wr.borrow = unsafe { abi::sift_f2a_scpool_borrow_fn() };
    }
    wr
}

/// Invokes an FFI initializer writing `(out: *mut T, ok: *mut bool) -> SiftStatus`.
///
/// # Safety
/// `init_fn` must initialize `*out` whenever it returns `SiftStatus::Ok` with `*ok == true`.
#[inline]
pub(crate) unsafe fn read_init_opt<T>(
    init_fn: impl FnOnce(*mut T, *mut bool) -> SiftStatus,
) -> Result<Option<T>, SiftStatus> {
    let mut val = core::mem::MaybeUninit::<T>::zeroed();
    let mut ok = false;
    let st = init_fn(val.as_mut_ptr(), &mut ok);
    if !st.is_ok() {
        return Err(st);
    }
    if !ok {
        return Ok(None);
    }
    // SAFETY: `init_fn` initialized `val` when `ok` is true.
    Ok(Some(unsafe { val.assume_init() }))
}

/// Constructs a fresh `SiftScopePoolBudgetC` for `live_cx` and `limit`.
#[inline]
pub(crate) fn new_pool_budget(
    limit: usize,
    live_cx: *mut sift_abi::HostMemCtx,
) -> abi::SiftScopePoolBudgetC {
    abi::SiftScopePoolBudgetC {
        limit: limit as u64,
        used: 0,
        peak: 0,
        live_cx: live_cx.cast::<c_void>(),
    }
}

/// Lazily sorts `ptr[..n]` by `key` when `*unsorted` is true, clearing `*unsorted` and `*last`.
///
/// # Safety
/// `ptr` must be valid for `n` elements when `n > 1`.
#[inline]
pub(crate) unsafe fn sort_lazy_table<T, K: Ord>(
    ptr: *mut T,
    n: u32,
    unsorted: &mut bool,
    last: &mut u32,
    key: impl FnMut(&T) -> K,
) {
    if !*unsorted {
        return;
    }
    if n > 1 {
        // SAFETY: caller guarantees `ptr` spans `n` initialized entries.
        unsafe { core::slice::from_raw_parts_mut(ptr, n as usize) }.sort_unstable_by_key(key);
    }
    *unsorted = false;
    *last = 0;
}

/// Fallible lower-bound binary search over `0..hi`, returning the first `idx` where `!is_lt(idx)`.
#[inline]
pub(crate) fn lower_bound_u32(
    mut hi: u32,
    mut is_lt: impl FnMut(u32) -> Result<bool, SiftStatus>,
) -> Result<u32, SiftStatus> {
    let mut lo = 0u32;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if is_lt(mid)? {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

/// Reads L1 node `idx` from `m` via `sift_f2a_scope_node_at`.
///
/// # Safety
/// `m` and `err` must be valid.
#[inline]
pub(crate) unsafe fn scope_node_at_val(
    m: *const c_void,
    idx: u32,
    err: *mut SiftErrBuf,
) -> Result<abi::SiftScopeL1NodeC, SiftStatus> {
    let mut nd = abi::SiftScopeL1NodeC::default();
    // SAFETY: reads L1 node `idx`.
    let st = unsafe { abi::sift_f2a_scope_node_at(m, idx, &mut nd, err) };
    if st.is_ok() { Ok(nd) } else { Err(st) }
}

/// Returns `cached_ord` if not `u32::MAX`, otherwise resolves `root`'s ordinal in `m`.
///
/// # Safety
/// `m`, `root`, and `err` must be valid.
#[inline]
pub(crate) unsafe fn resolve_root_ord(
    m: *const abi::SiftScopeMetaC,
    root: *const abi::SiftScopeL2RootC,
    cached_ord: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    if cached_ord != u32::MAX {
        return Ok(cached_ord);
    }
    let mut ord = u32::MAX;
    // SAFETY: resolves ordinal of `root` in `m`.
    let st = unsafe { object::sift_rs_f2a_scope_root_ordinal(m, root, &mut ord, err) };
    if st.is_ok() { Ok(ord) } else { Err(st) }
}

/// Allocates and initializes `*ex` (`SiftKeyExclC`) if it is currently null.
///
/// # Safety
/// `ex` and `err` must be valid.
pub(crate) unsafe fn ensure_key_excl(
    ex: *mut *mut abi::SiftKeyExclC,
    shape: abi::SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ex` is valid.
    if !unsafe { (*ex).is_null() } {
        return SiftStatus::Ok;
    }
    // SAFETY: allocates zeroed `SiftKeyExclC`.
    let p = unsafe { palloc(core::mem::size_of::<abi::SiftKeyExclC>(), true) }
        .cast::<abi::SiftKeyExclC>();
    // SAFETY: initializes `all` cube.
    let st = unsafe { cube::scube_init_inner(&mut (*p).all, shape, err) };
    if !st.is_ok() {
        // SAFETY: frees `p`.
        unsafe { pfree(p.cast::<c_void>()) };
        return st;
    }
    // SAFETY: initializes month/day tables and stores `*ex`.
    unsafe {
        cube::sift_smonth_init(&mut (*p).months);
        dayblock::sift_sday_init(&mut (*p).days);
        *ex = p;
    }
    SiftStatus::Ok
}

/// Frees cube/year/month/day sub-tables and the owning allocation.
///
/// # Safety
/// All non-null pointers must be valid PG-allocated structures.
#[inline]
pub(crate) unsafe fn free_excl_tables(
    all: *mut abi::SiftScopeCubeAccC,
    years: Option<*mut abi::SiftScopeYearTableC>,
    months: *mut abi::SiftScopeMonthTableC,
    days: *mut abi::SiftScopeDayTableC,
    owner: *mut c_void,
) {
    // SAFETY: frees cube/time tables and owning struct.
    unsafe {
        cube::sift_scube_free(all);
        if let Some(y) = years {
            dayblock::sift_syear_free(y);
        }
        cube::sift_smonth_free(months);
        dayblock::sift_sday_free(days);
        pfree(owner);
    }
}

/// Creates a child exact-size `AllocSet` under `CurrentMemoryContext`.
///
/// # Safety
/// `name` must be a valid NUL-terminated string and `err` must be valid.
#[inline]
pub(crate) unsafe fn create_temp_mcxt(
    name: *const core::ffi::c_char,
    err: *mut SiftErrBuf,
) -> Result<*mut sift_abi::HostMemCtx, SiftStatus> {
    // SAFETY: gets current memory context.
    let caller_cx = unsafe { crate::flip5_agg_exec::sift_host_current_mcxt() };
    let mut cx = ptr::null_mut();
    // SAFETY: creates temporary child context.
    let st = unsafe { abi::sift_f2a_allocset_exact_create(caller_cx, name, &mut cx, err) };
    if st.is_ok() { Ok(cx) } else { Err(st) }
}

/// Reads a trailing POD `T` from the end of `sec`, returning `Ok(None)` if `sec` is null or too short.
///
/// # Safety
/// `sec` (when non-null) and `err` must be valid.
#[inline]
pub(crate) unsafe fn read_sec_tail_pod<T: Default>(
    sec: *const c_void,
    err: *mut SiftErrBuf,
) -> Result<Option<(u64, T)>, SiftStatus> {
    if sec.is_null() {
        return Ok(None);
    }
    // SAFETY: `sec` is valid.
    let slen = unsafe { abi::sift_f2a_section_len(sec) };
    let sz = core::mem::size_of::<T>() as u64;
    if slen < sz {
        return Ok(None);
    }
    // SAFETY: reads trailing POD struct from `sec`.
    let val: T = unsafe { read_pod(sec, slen - sz, err)? };
    Ok(Some((slen, val)))
}

/// Iterates selected rows of `r` with non-null timestamps, calling `on_row(row, ts)`.
///
/// # Safety
/// `r` must be valid and `sel` (when non-null) must hold at least `nsel` row indices `< r.n`.
#[inline]
pub(crate) unsafe fn for_each_timed_row(
    r: *const abi::SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    mut on_row: impl FnMut(u32, i64) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: `r` is valid.
    let rr = unsafe { &*r };
    if rr.time.is_null() {
        return SiftStatus::Ok;
    }
    for i in 0..nsel {
        let row = if sel.is_null() {
            i
        } else {
            // SAFETY: `i < nsel`.
            unsafe { *sel.add(i as usize) }
        };
        if !rr.time_null.is_null()
            // SAFETY: `row < rr.n`.
            && unsafe { *rr.time_null.add(row as usize) } != 0
        {
            continue;
        }
        // SAFETY: `row < rr.n`.
        let ts = unsafe { *rr.time.add(row as usize) };
        crate::try_status!(on_row(row, ts));
    }
    SiftStatus::Ok
}

/// Returns `st` on error, or copies `cb_err` into `*err` and returns `cb_st` when `!cb_st.is_ok()`.
///
/// # Safety
/// `err` must be null or valid for writes.
#[inline]
pub(crate) unsafe fn finish_cb_status(
    st: SiftStatus,
    cb_st: SiftStatus,
    cb_err: &SiftErrBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(st);
    if !cb_st.is_ok() {
        if !err.is_null() {
            // SAFETY: caller guarantees `err` is valid when non-null.
            unsafe { *err = *cb_err };
        }
        return cb_st;
    }
    SiftStatus::Ok
}

/// Stores `Ok(v)` into `*ok_out` and returns `SiftStatus::Ok`, or returns `Err(st)`.
///
/// # Safety
/// `ok_out` must be valid for writes when `res` is `Ok`.
#[inline]
pub(crate) unsafe fn write_ok_status(
    res: Result<bool, SiftStatus>,
    ok_out: *mut bool,
) -> SiftStatus {
    match res {
        Ok(ok) => {
            // SAFETY: caller guarantees `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Decodes `nrefs` delta-encoded `SiftScopeGranRefC` entries from `p[..len]`.
///
/// # Safety
/// `p` must be valid for `len` bytes when `len > 0`; `err` must be valid.
pub(crate) unsafe fn decode_gran_refs(
    p: *const core::ffi::c_char,
    len: u32,
    nrefs: u32,
    out: &mut [abi::SiftScopeGranRefC],
    err_msg: &str,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = wire::WireCurC::from_raw(p, len as usize);
    let mut prev = 0i64;
    for (idx, slot) in out.iter_mut().take(nrefs as usize).enumerate() {
        let g = c.get_var();
        let slice = (c.get_var() as u32).wrapping_sub(1);
        prev = if idx == 0 {
            wire::wire_unzig(g)
        } else {
            prev + wire::wire_unzig(g)
        };
        *slot = abi::SiftScopeGranRefC {
            global_granule_idx: prev as u32,
            slice_id: slice,
        };
    }
    if c.bad {
        return set_err(err, SiftStatus::ErrInvariant, err_msg);
    }
    SiftStatus::Ok
}

/// Reads element `idx` of a fixed-size POD array starting at `base` in `sec`.
///
/// # Safety
/// `sec` and `err` must be valid, and `T` must be safe to overwrite from raw bytes.
#[inline]
pub(crate) unsafe fn read_pod_at<T: Default>(
    sec: &abi::SiftScopeSectionC,
    base: u64,
    idx: u32,
    err: *mut SiftErrBuf,
) -> Result<T, SiftStatus> {
    // SAFETY: reads `idx`-th `T` from `sec`.
    unsafe {
        read_pod(
            ptr::from_ref(sec).cast::<c_void>(),
            base + u64::from(idx) * (core::mem::size_of::<T>() as u64),
            err,
        )
    }
}

/// Compares two C-ABI `const void *` pointers to `T` using `cmp_fn`, returning `-1 / 0 / 1`.
///
/// # Safety
/// `a` and `b` must point to valid `T`.
#[inline]
pub(crate) unsafe fn cmp_c_ptrs<T>(
    a: *const c_void,
    b: *const c_void,
    cmp_fn: impl FnOnce(&T, &T) -> core::cmp::Ordering,
) -> i32 {
    // SAFETY: caller guarantees `a` and `b` point to valid `T`.
    ord_i32(cmp_fn(unsafe { &*a.cast::<T>() }, unsafe {
        &*b.cast::<T>()
    }))
}

/// Converts a Rust `Ordering` to the `-1 / 0 / 1` C comparator convention.
#[inline]
pub(crate) const fn ord_i32(o: core::cmp::Ordering) -> i32 {
    o as i32
}

/// Appends `val` to a `regrow_in`-backed `(ptr, len, cap)` array in `mcxt`.
///
/// # Safety
/// `mcxt` must be valid, and `*ptr` must be null (when `*cap == 0`) or allocated in `mcxt`.
#[inline]
pub(crate) unsafe fn pg_vec_push_in<T>(
    mcxt: *mut sift_abi::HostMemCtx,
    ptr: &mut *mut T,
    len: &mut u32,
    cap: &mut u32,
    init_cap: u32,
    val: T,
) {
    if *len == *cap {
        let ncap = if *cap == 0 { init_cap } else { *cap * 2 };
        // SAFETY: grows backing array in `mcxt` to `ncap` elements.
        *ptr = unsafe {
            regrow_in(
                mcxt,
                (*ptr).cast::<c_void>(),
                (ncap as usize) * core::mem::size_of::<T>(),
            )
        }
        .cast::<T>();
        *cap = ncap;
    }
    // SAFETY: `*len < *cap`.
    unsafe { (*ptr).add(*len as usize).write(val) };
    *len += 1;
}

/// Appends `val` to a `repalloc_or_alloc`-backed `(ptr, len, cap)` array.
///
/// # Safety
/// `*ptr` must be null (when `*cap == 0`) or a valid allocation of `*cap` `T`s.
#[inline]
pub(crate) unsafe fn pg_vec_push<T>(
    ptr: &mut *mut T,
    len: &mut u32,
    cap: &mut u32,
    init_cap: u32,
    val: T,
) {
    if *len == *cap {
        let ncap = if *cap == 0 { init_cap } else { *cap * 2 };
        // SAFETY: grows backing array to `ncap` elements.
        *ptr = unsafe {
            repalloc_or_alloc(
                (*ptr).cast::<c_void>(),
                (ncap as usize) * core::mem::size_of::<T>(),
            )
        }
        .cast::<T>();
        *cap = ncap;
    }
    // SAFETY: `*len < *cap`.
    unsafe { (*ptr).add(*len as usize).write(val) };
    *len += 1;
}

/// Reorders `n` fixed-size records of `rec_size` bytes in `buf` according to `order`.
///
/// # Safety
/// `buf` must be valid for `n * rec_size` bytes and `order` must be a permutation of `0..n`.
pub(crate) unsafe fn permute_fixed_records(
    buf: *mut u8,
    n: usize,
    rec_size: usize,
    order: &[usize],
) {
    let mut tmp = vec![0u8; n * rec_size];
    for (dst_i, &src_i) in order.iter().enumerate() {
        // SAFETY: `src_i < n` and `dst_i < n`.
        unsafe {
            ptr::copy_nonoverlapping(
                buf.add(src_i * rec_size),
                tmp.as_mut_ptr().add(dst_i * rec_size),
                rec_size,
            );
        }
    }
    // SAFETY: copies sorted records back into `buf`.
    unsafe { ptr::copy_nonoverlapping(tmp.as_ptr(), buf, n * rec_size) };
}

/// Sorts and deduplicates `ptr[..n]` in place, returning the new unique length.
///
/// # Safety
/// `ptr` must be valid for `n` `i64` elements when `n > 0`.
#[inline]
pub(crate) unsafe fn sort_dedup_i64(ptr: *mut i64, n: u32) -> u32 {
    if n <= 1 {
        return n;
    }
    // SAFETY: `ptr` is valid for `n` elements.
    let s = unsafe { core::slice::from_raw_parts_mut(ptr, n as usize) };
    s.sort_unstable();
    let mut dst = 1usize;
    for idx in 1..s.len() {
        if s[idx] != s[dst - 1] {
            s[dst] = s[idx];
            dst += 1;
        }
    }
    dst as u32
}

/// Writes a standard 16-byte section footer `[count, flags]` + `pool_len`.
///
/// # Safety
/// `out` and `err` must be valid.
#[inline]
pub(crate) unsafe fn write_sec_footer_st(
    out: *mut abi::SiftScopeWriteC,
    cnt: u32,
    flags: u32,
    pool_len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let f: [u32; 2] = [cnt, flags];
    // SAFETY: writes footer count & flags.
    crate::try_status!(unsafe { write_pod_st(out.cast::<c_void>(), &f, err) });
    // SAFETY: writes pool byte length.
    unsafe { write_pod_st(out.cast::<c_void>(), &pool_len, err) }
}

/// Returns a zeroed empty `SiftScopeOwnersC`.
#[inline]
pub(crate) const fn empty_owners() -> abi::SiftScopeOwnersC {
    abi::SiftScopeOwnersC {
        pm: ptr::null(),
        pos: 0,
        end: 0,
    }
}

/// Reads one POD `T` into `out` from a section via `sift_f2a_bytes_read`.
///
/// # Safety
/// `sec` and `err` must be valid, and `T` must be safe to overwrite from raw bytes.
#[inline]
pub(crate) unsafe fn read_pod_into<T>(
    sec: *const c_void,
    off: u64,
    out: &mut T,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` is writable for `size_of::<T>()` bytes.
    unsafe {
        abi::sift_f2a_bytes_read(
            sec,
            off,
            core::mem::size_of::<T>() as u64,
            ptr::from_mut(out).cast::<c_void>(),
            err,
        )
    }
}

/// Writes one POD `T` to a scope writer via `sift_f2a_scope_write`.
///
/// # Safety
/// `out` and `err` must be valid.
#[inline]
pub(crate) unsafe fn write_pod_st<T>(
    out: *mut c_void,
    val: &T,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `val` is readable for `size_of::<T>()` bytes.
    unsafe {
        abi::sift_f2a_scope_write(
            out,
            ptr::from_ref(val).cast::<c_void>(),
            core::mem::size_of::<T>() as u64,
            err,
        )
    }
}

/// Writes a byte slice to a scope writer via `sift_f2a_scope_write`.
///
/// # Safety
/// `out` and `err` must be valid.
#[inline]
pub(crate) unsafe fn write_bytes_st(
    out: *mut c_void,
    bytes: &[u8],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `bytes` is readable for `bytes.len()` bytes.
    unsafe {
        abi::sift_f2a_scope_write(
            out,
            bytes.as_ptr().cast::<c_void>(),
            bytes.len() as u64,
            err,
        )
    }
}

/// Reads one POD `T` from a `SiftScopePool` into `out`.
///
/// # Safety
/// `pool_ptr` and `err` must be valid, and `T` must be safe to overwrite from raw bytes.
#[inline]
pub(crate) unsafe fn pool_read_into<T>(
    pool_ptr: *mut c_void,
    pos: u64,
    out: &mut T,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` is writable for `size_of::<T>()` bytes.
    unsafe {
        pool::sift_rs_f2a_scpool_read(
            pool_ptr,
            pos,
            core::mem::size_of::<T>() as u64,
            ptr::from_mut(out).cast::<c_void>(),
            err,
        )
    }
}

/// Returns a zeroed empty `SiftScopeSectionC`.
#[inline]
pub(crate) const fn empty_section() -> abi::SiftScopeSectionC {
    abi::SiftScopeSectionC {
        p: ptr::null(),
        len: 0,
        off: 0,
        read: ptr::null(),
        arg: ptr::null_mut(),
    }
}

/// Reads `len` bytes from a section via `sift_f2a_bytes_read`.
///
/// # Safety
/// `sec`, `dst`, and `err` must be valid for `len` bytes.
#[inline]
pub(crate) unsafe fn read_bytes(
    sec: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: guarded section byte read.
    let st = unsafe { abi::sift_f2a_bytes_read(sec, off, len, dst, err) };
    if st.is_ok() { Ok(()) } else { Err(st) }
}

/// Reads one POD `T` from a section via `sift_f2a_bytes_read`.
///
/// # Safety
/// `sec` and `err` must be valid, and `T` must be safe to overwrite from raw bytes.
#[inline]
pub(crate) unsafe fn read_pod<T: Default>(
    sec: *const c_void,
    off: u64,
    err: *mut SiftErrBuf,
) -> Result<T, SiftStatus> {
    let mut val = T::default();
    // SAFETY: `val` is writable for `size_of::<T>()` bytes.
    unsafe {
        read_bytes(
            sec,
            off,
            core::mem::size_of::<T>() as u64,
            ptr::from_mut(&mut val).cast::<c_void>(),
            err,
        )?;
    }
    Ok(val)
}

/// Opens a borrowed/allocated view over `sec[off..off+len]` via `sift_f2a_bytes_view`.
///
/// # Safety
/// `sec` and `err` must be valid.
#[inline]
pub(crate) unsafe fn bytes_view(
    sec: *const c_void,
    off: u64,
    len: u64,
    err: *mut SiftErrBuf,
) -> Result<(*mut core::ffi::c_char, *const core::ffi::c_char), SiftStatus> {
    let mut owned: *mut core::ffi::c_char = ptr::null_mut();
    let mut bytes: *const core::ffi::c_char = ptr::null();
    // SAFETY: guarded section byte view.
    let st = unsafe { abi::sift_f2a_bytes_view(sec, off, len, &mut owned, &mut bytes, err) };
    if st.is_ok() {
        Ok((owned, bytes))
    } else {
        Err(st)
    }
}
