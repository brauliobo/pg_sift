//! Live C-ABI FFI cutover for `src/col/f2/scope/`.
//!
//! All PostgreSQL runtime operations that can `ereport`/`longjmp` are invoked
//! strictly through `SIFT_HOST_TRY`-guarded C hooks in
//! `src/col/f2/scope/f2b_pg_hooks.c` so zero `longjmp` ever crosses a Rust
//! stack frame.

pub mod absorb_delta_rt;
pub mod absorb_ffi;
pub mod absorb_rt;
pub mod added_rows;
pub mod added_rt;
pub mod am_rt;
pub mod bridge_rt;
pub mod bridge_skip;
pub mod build_cur_bridge_ffi;
pub mod build_fused_rt;
pub mod build_par_rt;
pub mod build_rt;
pub mod cfg_hooks_ffi;
pub mod cfg_maps_ffi;
pub mod cfg_rt;
pub mod cfg_structs;
pub mod chunk_cow;
pub mod chunk_cow_plan;
pub mod chunk_em;
pub mod chunk_opt_pack;
pub mod chunk_pack;
pub mod chunk_pack_main;
pub mod chunk_pack_tail;
pub mod chunk_part;
pub mod chunk_part_pack;
pub mod chunk_part_plan;
pub mod chunk_planes_io;
pub mod chunk_tree_opt;
pub mod chunk_tree_read;
pub mod chunk_tree_types;
pub mod ckpt_diff_rt;
pub mod cow_ext_rt;
pub mod cow_packed_rt;
pub mod cow_root_ffi;
pub mod cow_root_rt;
pub mod cow_rt;
pub mod ctree_flip_ffi;
pub mod ctree_open_rt;
pub mod cur_rt;
pub mod cur_twohop_ffi;
pub mod delta_api;
pub mod delta_journal;
pub mod delta_range;
pub mod delta_rt;
pub mod delta_serve;
pub mod dim_infer_ffi;
pub mod dims_decode_rt;
pub mod dims_ent_slot_ffi;
pub mod dims_lin_rt;
pub mod dims_p1_ffi;
pub mod dims_rt;
pub mod dims_slot_ent_ffi;
pub mod dj_rt;
pub mod dv_rt;
pub mod ent_batch_ffi;
pub mod ent_cb_rt;
pub mod ent_rt;
pub mod flip_rt;
pub mod fuse_refresh_ffi;
pub mod fuse_rt;
pub mod handoff_exec_rt;
pub mod handoff_rt;
pub mod hooks_exec2_ffi;
pub mod hooks_exec_ffi;
pub mod hot_cache_ffi;
pub mod hot_cache_mvcc;
pub mod impact_members;
pub mod impact_rt;
pub mod impact_slice_ffi;
pub mod lineage_handoff_ffi;
pub mod lineage_remap_ffi;
pub mod lineage_rewrite_ffi;
pub mod lineage_rt;
pub mod list_cube_ffi;
pub mod list_cube_rt;
pub mod list_decode_rt;
pub mod list_lineage_ffi;
pub mod list_meas_exec_ffi;
pub mod list_meas_rt;
pub mod map_cells;
pub mod map_rows_ffi;
pub mod maps_rt;
pub mod mem_repl_rt;
pub mod mem_replace;
pub mod members_scan_rt;
pub mod misc_utils;
pub mod mm_count_rt;
pub mod mm_rt;
pub mod named_parts_ffi;
pub mod open_rt;
pub mod over_core;
pub mod over_delta_rt;
pub mod over_dv;
pub mod over_exec_ffi;
pub mod over_probe_cache;
pub mod over_rowset_ffi;
pub mod over_rt;
pub mod pack_open;
pub mod pack_par;
pub mod pack_par_opt;
pub mod pack_par_small;
pub mod pair_pages_rt;
pub mod pairs_probe_ffi;
pub mod pairs_rt;
pub mod pg_host;
pub mod pg_leaf;
pub mod pg_spill_rt;
pub mod plan_synopsis;
pub mod prebuilt_lineage_ffi;
pub mod query_rt;
pub mod refresh_budget;
pub mod refresh_exec_ffi;
pub mod refresh_main_rt;
pub mod refresh_parts_ffi;
pub mod refresh_rt;
pub mod route_members;
pub mod route_reader_ffi;
pub mod route_rt;
pub mod scan_rt;
pub mod scan_storage_ffi;
pub mod scope_caches;
pub mod scope_cfg_api;
pub mod scope_cow_api;
pub mod scope_io_api;
pub mod scope_lineage_api;
pub mod scope_open_ffi;
pub mod scope_open_rt;
pub mod scope_ops_api;
pub mod scope_state_extra_ffi;
pub mod scope_state_ffi;
pub mod scope_storage_api;
pub mod scope_structs;
pub mod sibling_preagg_ffi;
pub mod sibling_preagg_rt;
pub mod slot_meta_rt;
pub mod slot_rt;
pub mod spill_handoff;
pub mod spool;
pub mod stats_test_ffi;
pub mod storage_rt;
pub mod store_structs;
pub mod syn_rt;
pub mod tail_rt;
pub mod test_rt;
pub mod twohop_rt;
pub mod v3_rt;
pub mod w5a_structs;
pub mod w6_externs;
pub mod w6_structs;

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::ffi_guard;

pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub const MAX_ALLOC_SIZE: usize = 0x3fff_ffff;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub const SIFT_SCOPE_CHUNK_BYTES: usize = 64 * 1024;
pub const SIFT_SCOPE_SECTIONS_CAP: usize = 32;
pub const SIFT_SCOPE_KEY_BLOCK: u64 = 256;

pub const SIFT_SCOPE_META_MAGIC: u32 = 0x5343_4D36;
pub const SIFT_SMETA_TOPK_WIDE: u32 = 1 << 4;
pub const SIFT_SMETA_DICT64: u32 = 1 << 13;
pub const SIFT_ENT_ROUTE_MAGIC: u32 = 0x4552_5436;
pub const SIFT_ENT_ROUTE_VER: u16 = 1;
pub const SIFT_SEC_FOOTER_OFF64: u32 = 1;
pub const SIFT_SEC_TOPK_BLOCKS: u16 = 2;

pub const SEC_SCOPE_HDR: u16 = 1025;
pub const SEC_SCOPE_L0_SLICE: u16 = 1027;
pub const SEC_SCOPE_L1: u16 = 1028;
pub const SEC_SCOPE_TOPK: u16 = 1029;
pub const SEC_SCOPE_MONTHMAP: u16 = 1030;
pub const SEC_SCOPE_L2: u16 = 1031;
pub const SEC_SCOPE_ENT_ROUTE: u16 = 1033;
pub const SEC_SCOPE_MEMBER_KEYS: u16 = 1035;
pub const SEC_SCOPE_DAYBLOCKS: u16 = 1036;
pub const SEC_SCOPE_L2_YEAR: u16 = 1037;
pub const SEC_SCOPE_EXCL: u16 = 1038;
pub const SEC_SCOPE_COW_CHUNK: u16 = 1046;
pub const SEC_SCOPE_COW_EM: u16 = 1047;
pub const SEC_SCOPE_DELTA_JOURNAL: u16 = 1062;

pub const SIFT_L1_REL_OFF: u32 = 32;
pub const SIFT_L2_REL_OFF: u32 = 256;
pub const SIFT_L2_HAS_TOPK: u32 = 2;
pub const SIFT_L2_HAS_MONTHMAP: u32 = 4;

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
struct ScopePartsRelPrefix {
    _predicate: *mut c_void,
    rel: *mut c_void,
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
pub(crate) unsafe fn storage_summaries(
    st: *const scan_storage_ffi::CSiftScopeStorage,
) -> *mut c_void {
    if st.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `st` is a valid `SiftScopeStorage`.
        unsafe { (*st).summaries }
    }
}
