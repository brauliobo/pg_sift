//! Shared ABI types, constants, and host wrappers for `f2::scope::store`.

use super::{chunk_cow, chunk_part_plan, chunk_planes_io, map_cells, scan_storage};

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::ffi_guard;

#[allow(unused_imports)]
pub use crate::abi::consts::MAX_ALLOC_SIZE;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub const SIFT_SCOPE_CHUNK_BYTES: usize = 64 * 1024;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_SCOPE_SECTIONS_CAP;
pub const SIFT_SCOPE_KEY_BLOCK: u64 = 256;

pub const SIFT_SCOPE_META_MAGIC: u32 = 0x5343_4D36;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_ENT_ROUTE_MAGIC;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_ENT_ROUTE_VER;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_SEC_FOOTER_OFF64;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_SMETA_DICT64;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_SMETA_TOPK_WIDE;
pub const SIFT_SEC_TOPK_BLOCKS: u16 = 2;

#[allow(unused_imports)]
pub use crate::f2::consts::SEC_SCOPE_DAYBLOCKS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_SCOPE_EXCL;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_SCOPE_HDR;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_SCOPE_L2_YEAR;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_SCOPE_MEMBER_KEYS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_SCOPE_MONTHMAP;
pub use crate::f2::scope::common::SEC_SCOPE_ENT_ROUTE;
pub use crate::f2::scope::common::SEC_SCOPE_L0_SLICE;
pub use crate::f2::scope::common::SEC_SCOPE_L1;
pub use crate::f2::scope::common::SEC_SCOPE_L2;
pub use crate::f2::scope::common::SEC_SCOPE_TOPK;
pub const SEC_SCOPE_COW_CHUNK: u16 = 1046;
pub const SEC_SCOPE_COW_EM: u16 = 1047;

#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_L1_REL_OFF;
pub use crate::f2::scope::common::SIFT_L2_HAS_MONTHMAP;
pub use crate::f2::scope::common::SIFT_L2_HAS_TOPK;
pub use crate::f2::scope::common::SIFT_L2_REL_OFF;

pub const SIFT_SCOPE_EXTENT_BIT: u64 = 1u64 << 63;

/// `#[repr(transparent)]` wrapper for C-ABI exported mutable globals shared with C.
#[repr(transparent)]
#[derive(Debug)]
pub struct CStaticCell<T>(core::cell::UnsafeCell<T>);

// SAFETY: PostgreSQL backends are single-threaded; C reads/writes the exported symbol directly.
unsafe impl<T> Sync for CStaticCell<T> {}

impl<T> CStaticCell<T> {
    pub const fn new(val: T) -> Self {
        Self(core::cell::UnsafeCell::new(val))
    }

    #[inline]
    pub const fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

pub use sift_abi::ffi::CRelFileLocator;

/// C ABI layout of `SiftScopeSection` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeSection {
    pub p: *const u8,
    pub len: u64,
    pub off: u64,
    pub read: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void)>,
    pub arg: *mut c_void,
}

/// C ABI layout of `ScopePlaneSpan` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopePlaneSpan {
    pub off: u32,
    pub nrec: u32,
    pub width: u32,
}

/// C ABI layout of `ScopeEmSpan` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopeEmSpan {
    pub raw_off: u64,
    pub blob_off: u64,
    pub cube_base: u64,
    pub raw_len: u32,
    pub blob_len: u32,
    pub encoded_len: u32,
    pub entries: u32,
}

/// C ABI layout of `SiftScopeEntityMonthEntry` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftScopeEntityMonthEntry {
    pub entity_id: i64,
    pub month_id: i32,
    pub cube_len: u32,
    pub cube_off: u64,
    pub is_excl: u8,
    pub day_mask_len: u8,
    pub pad: u16,
    pub part_slot: u32,
}

/// C ABI layout of `ScopeDeltaJournalHdr` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopeDeltaJournalHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub base_part_gen: u64,
    pub base_header_blk: u32,
    pub base_nbytes: u32,
    pub nkeys: u32,
    pub raw_len: u32,
    pub comp_len: u32,
    pub crc32c: u32,
    pub total_delta_bytes: u64,
    pub reserved: [u64; 2],
}

/// Converts a failed `SiftStatus` from a `SIFT_HOST_TRY` C callback into a
/// `SiftError` so `run_ffi` propagates the exact stashed PG error back out.
#[inline]
pub(crate) fn status_to_err(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        return Ok(());
    }
    Err(SiftError::from_err_buf(st, eb))
}

/// Runs a `SIFT_HOST_TRY` C hook that answers with one value through an out pointer.
#[inline]
pub(crate) fn host_out<T: Default>(
    hook: impl FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus,
) -> Result<T, SiftError> {
    let mut out = T::default();
    let mut eb = SiftErrBuf::zeroed();
    let st = hook(&mut out, &mut eb);
    status_to_err(st, &eb)?;
    Ok(out)
}

/// Allocates `bytes` (at least 1) in `CurrentMemoryContext` without `longjmp`.
#[inline]
pub(crate) fn host_palloc(bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` guards PG `palloc` inside `SIFT_HOST_TRY`.
    let ptr = unsafe {
        sift_host_alloc(
            ptr::null_mut::<HostMemCtx>(),
            ptr::null_mut(),
            bytes.max(1),
            8,
            zero,
            &mut eb,
        )
    };
    if ptr.is_null() {
        return Err(if eb.status != SiftStatus::Ok as u32 {
            SiftError::from_err_buf(SiftStatus::ErrOom, &eb)
        } else {
            SiftError::Oom {
                msg: format!("out of memory allocating {bytes} bytes"),
                hint: String::new(),
            }
        });
    }
    Ok(ptr)
}

/// Frees a pointer allocated via `host_palloc` / PG `palloc` (no-op on null).
///
/// # Safety
/// `p` must be null or a valid PG-allocated pointer.
#[inline]
pub(crate) unsafe fn host_pfree(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: forwarded to PG `pfree` via `sift_host_free`.
        unsafe { sift_host_free(p) };
    }
}

/// Runs a `SIFT_HOST_TRY`-guarded C hook with a stack-allocated `SiftErrBuf`.
#[inline]
pub(crate) fn call_eb(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let st = f(&mut eb);
    status_to_err(st, &eb)
}

/// Runs a `SIFT_HOST_TRY`-guarded C hook inside `ffi_guard!`.
#[inline]
pub(crate) fn run_eb(
    err: *mut SiftErrBuf,
    f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus,
) -> SiftStatus {
    ffi_guard!(err, { call_eb(f) })
}

/// Ensures `*buf` has at least `need` bytes in `mcxt` (or `CurrentMemoryContext` if null).
///
/// # Safety
/// `*buf` must be null or a valid allocation in `mcxt`.
pub(crate) unsafe fn host_grow_buf(
    mcxt: *mut HostMemCtx,
    buf: &mut *mut u8,
    cap: &mut usize,
    need: usize,
) -> Result<(), SiftError> {
    if need <= *cap {
        return Ok(());
    }
    let bytes = need.max(1);
    let mut eb = SiftErrBuf::zeroed();
    let new_ptr = if (*buf).is_null() {
        // SAFETY: guarded PG alloc inside `SIFT_HOST_TRY`.
        unsafe { sift_host_alloc(mcxt, ptr::null_mut(), bytes, 8, false, &mut eb) }
    } else {
        // SAFETY: guarded PG realloc inside `SIFT_HOST_TRY`.
        unsafe { sift_host_realloc((*buf).cast(), ptr::null_mut(), bytes, &mut eb) }
    };
    if new_ptr.is_null() {
        return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
    }
    *buf = new_ptr.cast::<u8>();
    *cap = need;
    Ok(())
}

/// Shared `SIFT_HOST_TRY` section read helper (`raw=true` calls chunk raw read).
pub(crate) fn section_read_bytes(
    obj: *const CSiftScopeSection,
    off: u64,
    dst: &mut [u8],
    raw: bool,
) -> Result<(), SiftError> {
    if dst.is_empty() {
        return Ok(());
    }
    call_eb(|eb| {
        if raw {
            // SAFETY: guarded raw callback read inside `SIFT_HOST_TRY`.
            unsafe {
                chunk_part_plan::sift_f2b_hook_chunk_raw_read(
                    obj,
                    off,
                    dst.len() as u64,
                    dst.as_mut_ptr().cast(),
                    eb,
                )
            }
        } else {
            // SAFETY: guarded section bytes read inside `SIFT_HOST_TRY`.
            unsafe {
                chunk_planes_io::sift_f2b_hook_bytes_read(
                    obj,
                    off,
                    dst.len() as u64,
                    dst.as_mut_ptr().cast(),
                    eb,
                )
            }
        }
    })
}

/// Writes `data` to `SiftScopeWrite *` via `sift_f2b_hook_scope_write`.
pub(crate) fn scope_write_bytes(out: *mut c_void, data: &[u8]) -> Result<(), SiftError> {
    if data.is_empty() {
        return Ok(());
    }
    call_eb(|eb| {
        // SAFETY: guarded scope write inside `SIFT_HOST_TRY`.
        unsafe {
            chunk_cow::sift_f2b_hook_scope_write(out, data.as_ptr().cast(), data.len() as u64, eb)
        }
    })
}

/// Writes a slice of plain `#[repr(C)]` items to `SiftScopeWrite *`.
pub(crate) fn scope_write_slice<T>(out: *mut c_void, items: &[T]) -> Result<(), SiftError> {
    if items.is_empty() {
        return Ok(());
    }
    call_eb(|eb| {
        // SAFETY: guarded scope write inside `SIFT_HOST_TRY`.
        unsafe {
            chunk_cow::sift_f2b_hook_scope_write(
                out,
                items.as_ptr().cast(),
                core::mem::size_of_val(items) as u64,
                eb,
            )
        }
    })
}

/// Reads `(len, has_mark, has_mark_reused, reference_reused)` from `SiftScopeWrite *`.
pub(crate) fn scope_write_meta(out: *const c_void) -> (u64, bool, bool, bool) {
    let (mut len, mut hm, mut hmr, mut rr) = (0u64, false, false, false);
    // SAFETY: reads `SiftScopeWrite` header metadata.
    unsafe { chunk_cow::sift_f2b_hook_write_meta(out, &mut len, &mut hm, &mut hmr, &mut rr) };
    (len, hm, hmr, rr)
}

/// Creates a temporary PG allocset context via `sift_f2b_hook_allocset_create`.
pub(crate) fn create_temp_allocset(
    name: &core::ffi::CStr,
) -> Result<(*mut HostMemCtx, *mut HostMemCtx), SiftError> {
    let (mut cx, mut out_cx) = (ptr::null_mut(), ptr::null_mut());
    call_eb(|eb| {
        // SAFETY: guarded `AllocSetContextCreate` inside `SIFT_HOST_TRY`.
        unsafe { map_cells::sift_f2b_hook_allocset_create(name.as_ptr(), &mut cx, &mut out_cx, eb) }
    })?;
    Ok((cx, out_cx))
}

/// Converts a nullable C pointer + count to a Rust slice.
///
/// # Safety
/// If `n > 0 && !p.is_null()`, `p` must point to `n` valid initialized `T`s.
#[inline]
pub(crate) unsafe fn c_slice<'a, T>(p: *const T, n: u32) -> &'a [T] {
    // SAFETY: caller guarantees `p` has `n` valid elements when non-null and `n > 0`.
    unsafe { crate::guard::opt_slice(p, n as usize) }
}

/// Marks `[old_off, old_off + len)` reused on `out` and advances `out->len` if accepted.
pub(crate) fn scope_write_try_mark_reused(
    out: *mut c_void,
    old_off: u64,
    len: u64,
    tag: u16,
) -> Result<bool, SiftError> {
    let mut ok = false;
    call_eb(|eb| {
        // SAFETY: guarded `mark_reused` inside `SIFT_HOST_TRY`.
        unsafe {
            chunk_planes_io::sift_f2b_hook_write_mark_reused(out, old_off, len, tag, &mut ok, eb)
        }
    })?;
    if ok {
        // SAFETY: advances `out->len` after accepted COW mark.
        unsafe { chunk_planes_io::sift_f2b_hook_write_add_len(out, len) };
    }
    Ok(ok)
}

#[repr(C)]
pub(crate) struct ScopePartsRelPrefix {
    pub(crate) _predicate: *mut c_void,
    pub(crate) rel: *mut c_void,
}

#[inline]
pub(crate) unsafe fn parts_rel(p: *const c_void) -> *mut c_void {
    if p.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `p` is a valid `SiftF2ScopeParts` whose 2nd pointer field is `Relation rel`.
        unsafe { (*p.cast::<ScopePartsRelPrefix>()).rel }
    }
}

#[repr(C)]
struct ScopeCursorRelPrefix {
    _input: *mut c_void,
    _file: *mut c_void,
    _cx: *mut c_void,
    rel: *mut c_void,
}

#[inline]
pub(crate) unsafe fn cursor_rel(s: *const c_void) -> *mut c_void {
    if s.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `s` is a valid `SiftScopeCursor` whose 4th pointer field is `Relation rel`.
        unsafe { (*s.cast::<ScopeCursorRelPrefix>()).rel }
    }
}

#[repr(C)]
struct ScopeFuseIndexPrefix {
    _heap: *mut c_void,
    index: *mut c_void,
}

#[inline]
pub(crate) unsafe fn fuse_index(fz: *const c_void) -> *mut c_void {
    if fz.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `fz` is a valid `SiftF2ScopeFuse` whose 2nd pointer field is `Relation index`.
        unsafe { (*fz.cast::<ScopeFuseIndexPrefix>()).index }
    }
}

#[inline]
pub(crate) unsafe fn storage_summaries(st: *const scan_storage::CSiftScopeStorage) -> *mut c_void {
    if st.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `st` is a valid `SiftScopeStorage`.
        unsafe { (*st).summaries }
    }
}

// Deduplicated domain structs.
#[allow(unused_imports)]
pub use crate::f2::storage::root::tail::prims::CScopeChunkExtent;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopeNewPart {
    pub part_gen: u64,
    pub ngranules: u32,
    pub _pad0: u32,
    pub part_id: u64,
    pub phys_first: u32,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopePartitionV3 {
    pub partition_id: u64,
    pub generation_runs_off: u64,
    pub generation_runs_count: u64,
    pub key_directory_off: u64,
    pub key_count: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftByteRange {
    pub off: u64,
    pub len: u32,
    pub dst_off: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct CSiftScopeMemberKey {
    pub member: i64,
    pub key: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftScopePartMapEntry {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}

/// Allocates `bytes` in `CurrentMemoryContext` via `sift_host_alloc`, recording errors in `err`.
///
/// # Safety
/// `err` must be null or valid for writes.
#[inline]
pub(crate) unsafe fn host_alloc_cur(bytes: usize, zero: bool, err: *mut SiftErrBuf) -> *mut c_void {
    // SAFETY: guarded PG allocation in `CurrentMemoryContext`.
    unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, zero, err) }
}

/// Creates a child `AllocSet` under `CurrentMemoryContext`.
///
/// # Safety
/// `err` must be null or valid for writes.
#[inline]
pub(crate) unsafe fn mcxt_create_child(
    name: &core::ffi::CStr,
    exact: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: fetches `CurrentMemoryContext` and creates a child context via `SIFT_HOST_TRY`.
    let parent = unsafe { super::pg_leaf::sift_host_current_mcxt() };
    let mut cx: *mut c_void = ptr::null_mut();
    let rs = unsafe {
        super::pg_host::sift_pg_mcxt_create(parent.cast(), name.as_ptr(), exact, &mut cx, err)
    };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(cx)
    }
}

/// Creates a child `AllocSet` under `CurrentMemoryContext` (using `pg_rs_call`) and switches to it,
/// returning `(new_cx, old_cx)`.
///
/// # Safety
/// `rel` must be null or a valid PG `Relation`.
#[inline]
pub(crate) unsafe fn mcxt_create_switch(
    rel: *mut c_void,
    name: &core::ffi::CStr,
    exact: bool,
) -> (*mut c_void, *mut c_void) {
    let mut cx: *mut c_void = ptr::null_mut();
    // SAFETY: creates child memory context and switches to it.
    let old = unsafe {
        let cur = super::pg_leaf::sift_host_current_mcxt();
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
            super::pg_host::sift_pg_mcxt_create(cur.cast(), name.as_ptr(), exact, &mut cx, eb)
        });
        super::pg_host::sift_pg_mcxt_switch(cx)
    };
    (cx, old)
}

/// Builds a `CSiftMeasMask` with the lowest `nb` measure bits set.
#[inline]
pub(crate) const fn meas_mask_low_bits(nb: u32) -> super::over_core::CSiftMeasMask {
    let w = if nb >= 128 {
        [u64::MAX, u64::MAX]
    } else if nb >= 64 {
        [u64::MAX, (1u64 << (nb - 64)) - 1]
    } else {
        [(1u64 << nb) - 1, 0]
    };
    super::over_core::CSiftMeasMask { w }
}

/// Allocates `bytes` (8-byte aligned) in `CurrentMemoryContext`, ignoring error details.
#[inline]
pub(crate) unsafe fn host_alloc_cur_a8(bytes: usize, zero: bool) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: guarded PG allocation in `CurrentMemoryContext`.
    unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 8, zero, &mut eb) }
}

/// Allocates `bytes` in `cx` via `sift_host_alloc`, recording errors in `err`.
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`; `err` must be null or writable.
#[inline]
pub(crate) unsafe fn host_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: guarded PG allocation in `cx`.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes, 0, zero, err) }
}

/// Merges two sorted `u16` slices without duplicates into `out`, returning the count written.
pub(crate) fn union_u16(a: &[u16], b: &[u16], out: &mut [u16]) -> u32 {
    let (mut i, mut j, mut k) = (0usize, 0usize, 0usize);
    let push = |out: &mut [u16], k: &mut usize, v: u16| {
        if *k < out.len() && (*k == 0 || out[*k - 1] != v) {
            out[*k] = v;
            *k += 1;
        }
    };
    while i < a.len() && j < b.len() && k < out.len() {
        let v = if a[i] < b[j] {
            i += 1;
            a[i - 1]
        } else if b[j] < a[i] {
            j += 1;
            b[j - 1]
        } else {
            i += 1;
            j += 1;
            a[i - 1]
        };
        push(out, &mut k, v);
    }
    for &x in &a[i..] {
        if k >= out.len() {
            break;
        }
        push(out, &mut k, x);
    }
    for &x in &b[j..] {
        if k >= out.len() {
            break;
        }
        push(out, &mut k, x);
    }
    k as u32
}

/// Begins a paired horizon read on `rel` and `summary` when they differ.
///
/// # Safety
/// `rel` and `summary` must be valid PG `Relation` handles.
pub(crate) unsafe fn horizon_begin_pair(rel: *mut c_void, summary: *mut c_void) {
    if summary != rel {
        // SAFETY: begins horizon read on `rel` and `summary`, rolling back `rel` on failure.
        unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
                let s1 = super::pg_host::sift_pg_horizon_vac_begin(rel, eb);
                if s1 != SiftStatus::Ok {
                    return s1;
                }
                let s2 = super::pg_host::sift_pg_horizon_vac_begin(summary, eb);
                if s2 != SiftStatus::Ok {
                    crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end(rel);
                    return s2;
                }
                SiftStatus::Ok
            });
        }
    }
}

/// Frees each non-null pointer in `ptrs` via `sift_host_free`.
///
/// # Safety
/// Every non-null pointer in `ptrs` must be a valid PG `palloc` pointer.
#[inline]
pub(crate) unsafe fn free_nonnull_ptrs(ptrs: &[*mut c_void]) {
    for &p in ptrs {
        if !p.is_null() {
            // SAFETY: caller guarantees `p` is a valid PG allocation.
            unsafe { sift_host_free(p) };
        }
    }
}
